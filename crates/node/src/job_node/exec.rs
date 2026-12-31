//! One run on its own OS thread: the compute invocation over the run's files, and the signed
//! report of how it ended.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use calimero_app_engine_wasmtime::{ending_of, ComputeRun, Ending, Reason};
use calimero_app_host::{
    ComputeCaps, FileError, FileInfo, FileRead, FileWrite, Files, NewFile, Outcome, Progress,
    ReadError, Status, TrapKind, NO_SUCH_FILE,
};
use ring::digest::{Context, SHA256};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tracing::warn;

use super::runs::{hash_hex, Finished, OutputFile, Phase, Run};
use super::scratch::{Scratch, SlotReader};
use super::{locked, JobNode};
use crate::files::SegmentWriter;
use crate::job_wire::{
    sign_report, FailReason, OutputRef, Report, ReportStatus, ReportUsage, RunInput,
    MAX_REPORT_MESSAGE_BYTES,
};
use crate::usage::Run as Measured;

const INPUT_PREFIX: &str = "in-"; // an input's content: in-{index}
const OUTPUT_PREFIX: &str = "out-"; // a finished output: out-{index}
const PART_SUFFIX: &str = ".part"; // a file still being written
const THREAD_NAME: &str = "compute-run"; // name of a run's OS thread
const FINISHED: &str = "the file is finished"; // soft error of a write after finish
const CHANGED_ON_DISK: &str = "the input changed on disk"; // read error: the node's own disk altered an input
const READ_CHUNK: usize = 64 * 1024; // bytes an input is read and hashed by

/// How a run ended, as far as its leader is concerned.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Done,
    Failed(FailReason),
    /// This node could not serve the run: no outcome exists, and the leader runs it elsewhere.
    Lost,
}

/// Maps an outcome to what is reported, by what happened and never by its text. An input that
/// does not open during a run is the node's: the attempt is lost. A wall clock that ran out is
/// reported as failed with `Timeout`, so the usage it signs is charged; its leader ends the run
/// `timeout`, with no other attempt.
pub(super) fn classify(status: &Status) -> Verdict {
    if matches!(
        status,
        Status::Trap {
            kind: TrapKind::Timeout,
            ..
        }
    ) {
        return Verdict::Failed(FailReason::Timeout);
    }
    match ending_of(status) {
        Ending::Done => Verdict::Done,
        Ending::Lost => Verdict::Lost,
        Ending::Failed(reason) => Verdict::Failed(match reason {
            Reason::Fuel => FailReason::Fuel,
            Reason::Memory => FailReason::Memory,
            Reason::Trap => FailReason::Trap,
            Reason::AppError => FailReason::AppError,
            Reason::Cancelled => FailReason::Cancelled,
        }),
    }
}

/// A file in the scratch directory, an input or an output.
struct SealedFile {
    /// Hex file id: the hash of the segment list.
    id: String,
    /// Hex SHA-256 of each segment.
    segments: Vec<String>,
    size: u64,
    sha256: [u8; 32],
    path: PathBuf,
}

/// Whether `bytes` more output fit on the node's disk, counting them for the run if they do
/// ([`super::runs::Runs::take_room`]).
type Room = Arc<dyn Fn(u64) -> bool + Send + Sync>;

/// The files of one run: its inputs, opened by id and checked again as they are read, and the
/// outputs, cut into segments on disk as they are written.
struct JobFiles {
    dir: PathBuf,
    /// How the files lie in `dir`.
    slots: Scratch,
    inputs: Vec<SealedFile>,
    produced: Arc<Mutex<Vec<SealedFile>>>,
    writers: AtomicU64,
    room: Room,
}

impl Files for JobFiles {
    fn open(&self, id: &str) -> Result<Box<dyn FileRead>, FileError> {
        let Some(input) = self.inputs.iter().find(|i| i.id == id) else {
            return Err(FileError::Failed(NO_SUCH_FILE.to_owned()));
        };
        let file = File::open(&input.path).map_err(|_| FileError::Unavailable)?;
        Ok(Box::new(InputReader {
            file: self.slots.reader(file),
            hasher: Some(Context::new(&SHA256)),
            read: 0,
            size: input.size,
            sha256: input.sha256,
        }))
    }

    fn info(&self, id: &str) -> Option<FileInfo> {
        let input = self.inputs.iter().find(|i| i.id == id)?;
        Some(FileInfo {
            size: input.size,
            sha256: input.sha256.to_vec(),
            content_type: String::new(),
        })
    }

    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        let n = self.writers.fetch_add(1, Ordering::Relaxed);
        let part = self.dir.join(format!("w-{n}{PART_SUFFIX}"));
        Ok(Box::new(OutputWriter::open(
            part,
            &self.slots,
            &self.dir,
            OUTPUT_PREFIX,
            &self.produced,
            Arc::clone(&self.room),
        )?))
    }
}

struct InputReader {
    file: SlotReader,
    /// None once the end of the file was reached and its hash checked again.
    hasher: Option<Context>,
    read: u64,
    size: u64,
    sha256: [u8; 32],
}

impl FileRead for InputReader {
    fn read(&mut self, max: usize) -> Result<Vec<u8>, ReadError> {
        let Some(hasher) = self.hasher.as_mut() else {
            return Ok(Vec::new());
        };
        let mut buf = vec![0; max.clamp(1, READ_CHUNK)];
        let n = self
            .file
            .read(&mut buf)
            .map_err(|e| ReadError::Failed(e.to_string()))?;
        // An input was proved whole when it arrived: failing now is the node's own disk.
        let changed = || ReadError::Failed(CHANGED_ON_DISK.to_owned());
        if n == 0 {
            let hasher = self.hasher.take().ok_or_else(changed)?;
            if self.read != self.size || hasher.finish().as_ref() != self.sha256 {
                return Err(changed());
            }
            return Ok(Vec::new());
        }
        hasher.update(&buf[..n]);
        self.read += n as u64;
        buf.truncate(n);
        Ok(buf)
    }
}

struct OutputWriter {
    sealer: Option<SegmentWriter>,
    file: BufWriter<File>,
    slots: Scratch,
    /// The slot the next segment goes to.
    k: usize,
    part: PathBuf,
    dir: PathBuf,
    /// The finished file is `{prefix}{n}` in `dir`, `n` its place in `produced`.
    prefix: &'static str,
    produced: Arc<Mutex<Vec<SealedFile>>>,
    room: Room,
}

impl OutputWriter {
    fn open(
        part: PathBuf,
        slots: &Scratch,
        dir: &Path,
        prefix: &'static str,
        produced: &Arc<Mutex<Vec<SealedFile>>>,
        room: Room,
    ) -> Result<Self, FileError> {
        #[expect(clippy::disallowed_methods, reason = "a job node keeps no log")]
        let file = File::create(&part).map_err(|_| FileError::Unavailable)?;
        Ok(Self {
            sealer: Some(SegmentWriter::new()),
            file: BufWriter::new(file),
            slots: slots.clone(),
            k: 0,
            part,
            dir: dir.to_owned(),
            prefix,
            produced: Arc::clone(produced),
            room,
        })
    }

    /// Writes a segment, if the node has room for it: past the node's room the run ends lost
    /// (`Unavailable`), and its leader runs it on another node.
    fn put(&mut self, segment: &[u8]) -> Result<(), FileError> {
        if !(self.room)(segment.len() as u64) {
            return Err(FileError::Unavailable);
        }
        let slot = self.slots.seal(self.k, segment).map_err(failed)?;
        self.k += 1;
        self.file.write_all(&slot).map_err(failed)
    }
}

impl FileWrite for OutputWriter {
    fn write(&mut self, bytes: &[u8]) -> Result<(), FileError> {
        let sealer = self
            .sealer
            .as_mut()
            .ok_or_else(|| FileError::Failed(FINISHED.to_owned()))?;
        for segment in sealer.write(bytes).map_err(failed)? {
            self.put(&segment.bytes)?;
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<NewFile, FileError> {
        let sealer = self
            .sealer
            .take()
            .ok_or_else(|| FileError::Failed(FINISHED.to_owned()))?;
        let sealed = sealer.finish().map_err(failed)?;
        self.put(&sealed.last.bytes)?;
        self.file.flush().map_err(failed)?;
        let mut produced = locked(&self.produced);
        let path = self.dir.join(format!("{}{}", self.prefix, produced.len()));
        std::fs::rename(&self.part, &path).map_err(failed)?;
        let id = hex::encode(sealed.id);
        let segments: Vec<String> = sealed.segments.iter().map(hex::encode).collect();
        produced.push(SealedFile {
            id: id.clone(),
            segments,
            size: sealed.size,
            sha256: sealed.sha256,
            path,
        });
        // The segments stay on disk; the leader fetches them from here.
        Ok(NewFile {
            id,
            size: sealed.size,
            sha256: sealed.sha256.to_vec(),
            segments: Vec::new(),
            content_type: None,
        })
    }
}

fn failed(e: impl ToString) -> FileError {
    FileError::Failed(e.to_string())
}

/// Writes segment `k` of input `i` at its slot in the input's partial file in the run's directory.
pub(super) async fn store_segment(
    slots: &Scratch,
    dir: &Path,
    i: usize,
    k: usize,
    bytes: &[u8],
) -> std::io::Result<()> {
    let part = dir.join(format!("{INPUT_PREFIX}{i}{PART_SUFFIX}"));
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&part)
        .await?;
    file.seek(std::io::SeekFrom::Start(slots.slot_start(k)))
        .await?;
    file.write_all(&slots.seal(k, bytes)?).await?;
    file.flush().await
}

/// Moves input `i`, whole and proved, to the name the run reads it by.
pub(super) async fn finish_input(dir: &Path, i: usize) -> std::io::Result<()> {
    let part = dir.join(format!("{INPUT_PREFIX}{i}{PART_SUFFIX}"));
    tokio::fs::rename(&part, dir.join(format!("{INPUT_PREFIX}{i}"))).await
}

/// The partial file of input `i`.
pub(super) fn input_part(dir: &Path, i: usize) -> PathBuf {
    dir.join(format!("{INPUT_PREFIX}{i}{PART_SUFFIX}"))
}

/// Starts `run` on its own thread, once, when every input is in.
pub(super) fn start(job: &Arc<JobNode>, run: &Arc<Run>) {
    {
        let mut state = locked(&run.state);
        if !matches!(state.phase, Phase::Awaiting) {
            return;
        }
        state.phase = Phase::Running;
    }
    let (job_for_thread, run_for_thread) = (Arc::clone(job), Arc::clone(run));
    let spawned = std::thread::Builder::new()
        .name(THREAD_NAME.to_owned())
        .spawn(move || thread_main(&job_for_thread, &run_for_thread));
    if let Err(e) = spawned {
        warn!(error = %e, "cannot start a compute run's thread");
        run.end(Phase::Lost);
    }
}

/// Ends a run as lost if its thread leaves without ending it, a panic included.
struct EndGuard<'a>(&'a Run);

impl Drop for EndGuard<'_> {
    fn drop(&mut self) {
        if matches!(locked(&self.0.state).phase, Phase::Running) {
            self.0.end(Phase::Lost);
        }
    }
}

fn thread_main(job: &Arc<JobNode>, run: &Arc<Run>) {
    let _guard = EndGuard(run);
    let phase = execute(job, run).unwrap_or_else(|e| {
        warn!(error = %e, "a compute run could not be served");
        Phase::Lost
    });
    let keep_outputs = matches!(&phase, Phase::Done(f) if f.report.status == ReportStatus::Done);
    remove_files(&run.dir, keep_outputs);
    run.end(phase);
}

fn input_files(dir: &Path, inputs: &[RunInput]) -> eyre::Result<Vec<SealedFile>> {
    inputs
        .iter()
        .enumerate()
        .map(|(i, input)| {
            Ok(SealedFile {
                id: input.id.clone(),
                segments: input.segments.clone(),
                size: input.size,
                sha256: hash_hex(&input.sha256).ok_or_else(|| eyre::eyre!("a bad input hash"))?,
                path: dir.join(format!("{INPUT_PREFIX}{i}")),
            })
        })
        .collect()
}

fn execute(job: &Arc<JobNode>, run: &Arc<Run>) -> eyre::Result<Phase> {
    let a = &run.assignment;
    let seed = locked(&run.seed)
        .take()
        .ok_or_else(|| eyre::eyre!("the run's seed was already taken"))?;
    let produced = Arc::new(Mutex::new(Vec::new()));
    let files = JobFiles {
        dir: run.dir.clone(),
        slots: job.slots.clone(),
        inputs: input_files(&run.dir, &a.inputs)?,
        produced: Arc::clone(&produced),
        writers: AtomicU64::new(0),
        room: {
            let (job, run) = (Arc::clone(job), Arc::clone(run));
            Arc::new(move |bytes| job.runs.take_room(&run, bytes))
        },
    };
    let for_progress = Arc::clone(run);
    let progress: Progress = Arc::new(move |percent, step| {
        locked(&for_progress.state).progress = Some((percent, step.to_owned()));
    });
    let (outcome, measured) = job.engine.run_compute(
        &run.prepared,
        ComputeRun {
            app: a.app.clone(),
            run: a.run.clone(),
            owner: a.owner.clone(),
            method: a.method.clone(),
            args: a.args.clone(),
            caller: crate::types::host_caller(&a.caller),
            start_ts_ms: a.start_ts_ms,
            seed: *seed,
            inputs: a.inputs.iter().map(|i| i.id.clone()).collect(),
            caps: ComputeCaps {
                fuel: a.budget.fuel,
                memory_mib: a.budget.memory_mib,
                wall_secs: a.budget.wall_secs,
                result: String::new(),
            },
            keep_logs: false,
        },
        Arc::new(files),
        progress,
        Arc::clone(&run.cancel),
    )?;
    let produced = std::mem::take(&mut *locked(&produced));
    ending(job, run, outcome, measured, produced)
}

/// The signed ending of a run, or nothing to sign when the node could not serve it.
fn ending(
    job: &JobNode,
    run: &Run,
    outcome: Outcome,
    measured: Measured,
    produced: Vec<SealedFile>,
) -> eyre::Result<Phase> {
    let a = &run.assignment;
    let (status, reason) = match classify(&outcome.status) {
        Verdict::Lost => return Ok(Phase::Lost),
        Verdict::Done => (ReportStatus::Done, None),
        Verdict::Failed(reason) => (ReportStatus::Failed, Some(reason)),
    };
    let (result, kept) = match status {
        ReportStatus::Done => (outcome.result, produced),
        ReportStatus::Failed => (Vec::new(), Vec::new()),
    };
    // No log: the module's lines (`outcome.logs`) may hold user data, which neither Calimero nor
    // the operator may see, so they are dropped with the outcome and the report names none.
    #[allow(unused_mut, reason = "a test may name a log")]
    let mut report = Report {
        app: a.app.clone(),
        run: a.run.clone(),
        attempt: a.attempt,
        status,
        reason,
        message: failure_message(&outcome.status, reason),
        result,
        outputs: kept.iter().map(output_ref).collect(),
        log: None,
        usage: ReportUsage::measured(
            measured.cpu,
            outcome.usage.peak_memory,
            measured.wall,
            outcome.usage.fuel,
        ),
    };
    #[cfg(feature = "testing")]
    if job.log_named.load(Ordering::Relaxed) {
        let hash = "ab".repeat(crate::job_wire::SHA256_LEN);
        report.log = Some(OutputRef {
            id: hash.clone(),
            size: 1,
            sha256: hash.clone(),
            segments: vec![hash],
        });
    }
    let signature = sign_report(&job.job_key, &run.digest(), &report)?;
    #[cfg(feature = "testing")]
    let _prev = locked(&job.signed_usage).insert((a.run.clone(), a.attempt), report.usage);
    let bytes = kept.iter().map(|p| p.size).sum();
    let outputs = kept
        .into_iter()
        .map(|p| OutputFile { path: p.path })
        .collect();
    Ok(Phase::Done(Box::new(Finished {
        report,
        signature,
        outputs,
        bytes,
    })))
}

fn output_ref(p: &SealedFile) -> OutputRef {
    OutputRef {
        id: p.id.clone(),
        size: p.size,
        sha256: hex::encode(p.sha256),
        segments: p.segments.clone(),
    }
}

/// The text a failed report carries: the method's app error, or what a trap says.
fn failure_message(status: &Status, reason: Option<FailReason>) -> String {
    let text = match (status, reason) {
        (Status::AppError { code, message }, Some(FailReason::AppError)) => {
            format!("{code}: {message}")
        }
        (Status::Trap { detail, .. }, Some(FailReason::Trap)) => detail.clone(),
        _ => return String::new(),
    };
    text[..text.floor_char_boundary(MAX_REPORT_MESSAGE_BYTES)].to_owned()
}

/// Whether the file at `path` is `size` bytes hashing to `sha256`, read a chunk at a time:
/// checked once, when an input's last segment arrives.
pub(super) fn input_matches(slots: &Scratch, path: &Path, size: u64, sha256: &[u8; 32]) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut file = slots.reader(file);
    let mut hasher = Context::new(&SHA256);
    let mut read = 0u64;
    let mut buf = vec![0; READ_CHUNK];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                read += n as u64;
            }
            Err(_) => return false,
        }
    }
    read == size && hasher.finish().as_ref() == sha256
}

/// Ends a run that has not started because an input is not what its record declares: the leader
/// sent it, so the report is signed.
pub(super) fn fail_integrity(job: &JobNode, run: &Run) {
    let a = &run.assignment;
    let report = Report {
        app: a.app.clone(),
        run: a.run.clone(),
        attempt: a.attempt,
        status: ReportStatus::Failed,
        reason: Some(FailReason::Integrity),
        message: String::new(),
        result: Vec::new(),
        outputs: Vec::new(),
        log: None,
        usage: ReportUsage::default(),
    };
    let phase = match sign_report(&job.job_key, &run.digest(), &report) {
        Ok(signature) => Phase::Done(Box::new(Finished {
            report,
            signature,
            outputs: Vec::new(),
            bytes: 0,
        })),
        Err(e) => {
            warn!(error = %e, "cannot sign a report");
            Phase::Lost
        }
    };
    if run.end_awaiting(phase) {
        *locked(&run.seed) = None;
        remove_files(&run.dir, false);
    }
}

/// Deletes what a run leaves on disk: everything, or everything but its finished outputs.
fn remove_files(dir: &Path, keep_outputs: bool) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let finished = !name.ends_with(PART_SUFFIX);
        let keep = finished && keep_outputs && name.starts_with(OUTPUT_PREFIX);
        if !keep {
            if let Err(e) = std::fs::remove_file(entry.path()) {
                warn!(path = %entry.path().display(), error = %e, "cannot remove a run file");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use calimero_app_host::Prepared;

    use super::*;
    use crate::files::SEGMENT_BYTES;
    use crate::job_wire::sample_assignment;

    fn plain(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    /// An input of `len` bytes stored as `dir/in-0`, and the files that serve it.
    fn files(dir: &Path, len: usize) -> (JobFiles, Vec<u8>) {
        let data = plain(len);
        let mut writer = SegmentWriter::new();
        let _whole = writer.write(&data).unwrap();
        let sealed = writer.finish().unwrap();
        std::fs::write(dir.join("in-0"), &data).unwrap();
        let files = JobFiles {
            dir: dir.to_owned(),
            slots: Scratch::default(),
            inputs: vec![SealedFile {
                id: hex::encode(sealed.id),
                segments: sealed.segments.iter().map(hex::encode).collect(),
                size: sealed.size,
                sha256: sealed.sha256,
                path: dir.join("in-0"),
            }],
            produced: Arc::default(),
            writers: AtomicU64::new(0),
            room: Arc::new(|_| true),
        };
        (files, data)
    }

    fn id(files: &JobFiles) -> String {
        files.inputs[0].id.clone()
    }

    fn read_all(mut reader: Box<dyn FileRead>, piece: usize) -> Result<Vec<u8>, ReadError> {
        let mut out = Vec::new();
        loop {
            let chunk = reader.read(piece)?;
            if chunk.is_empty() {
                return Ok(out);
            }
            assert!(chunk.len() <= piece);
            out.extend(chunk);
        }
    }

    #[test]
    fn every_trap_kind_has_one_verdict_and_none_is_integrity() {
        let trap = |kind| Status::Trap {
            kind,
            detail: "words that mean nothing here".into(),
        };
        let cases = [
            (TrapKind::OutOfFuel, Verdict::Failed(FailReason::Fuel)),
            (TrapKind::OutOfMemory, Verdict::Failed(FailReason::Memory)),
            (TrapKind::Timeout, Verdict::Failed(FailReason::Timeout)),
            (TrapKind::Cancelled, Verdict::Failed(FailReason::Cancelled)),
            (TrapKind::Unavailable, Verdict::Lost),
            (TrapKind::StackOverflow, Verdict::Failed(FailReason::Trap)),
            (TrapKind::Fault, Verdict::Failed(FailReason::Trap)),
            (TrapKind::HostDenied, Verdict::Failed(FailReason::Trap)),
        ];
        for (kind, want) in cases {
            assert_eq!(classify(&trap(kind)), want, "{kind:?}");
        }
        assert_eq!(classify(&Status::Ok), Verdict::Done);
        let app_error = Status::AppError {
            code: "c".into(),
            message: "m".into(),
        };
        assert_eq!(classify(&app_error), Verdict::Failed(FailReason::AppError));
    }

    #[test]
    fn a_failure_message_is_the_app_error_or_the_trap_detail_cut_to_its_bound() {
        let app_error = Status::AppError {
            code: "Denied".into(),
            message: "no".into(),
        };
        let reason = Some(FailReason::AppError);
        assert_eq!(failure_message(&app_error, reason), "Denied: no");
        let trap = |detail: &str| Status::Trap {
            kind: TrapKind::HostDenied,
            detail: detail.to_owned(),
        };
        assert_eq!(
            failure_message(&trap("files.open: no"), Some(FailReason::Trap)),
            "files.open: no"
        );
        // A multi-byte character that straddles the bound is dropped whole.
        let long = format!("{}é", "x".repeat(MAX_REPORT_MESSAGE_BYTES - 1));
        let cut = failure_message(&trap(&long), Some(FailReason::Trap));
        assert_eq!(cut, "x".repeat(MAX_REPORT_MESSAGE_BYTES - 1));
        // Fuel, memory and the rest carry no text.
        let out_of_fuel = Status::Trap {
            kind: TrapKind::OutOfFuel,
            detail: "all fuel consumed".into(),
        };
        assert_eq!(failure_message(&out_of_fuel, Some(FailReason::Fuel)), "");
    }

    #[test]
    fn a_thread_that_leaves_a_running_run_ends_it_lost_and_leaves_an_ended_one_alone() {
        let prepared = Arc::new(Prepared {
            hash: String::new(),
            abi: Arc::default(),
            inner: Arc::new(()),
        });
        let seed = || zeroize::Zeroizing::new([0; 32]);
        let new = || {
            Run::new(
                sample_assignment(),
                Vec::new(),
                [0; 32],
                [0; 32],
                Arc::clone(&prepared),
                seed(),
                PathBuf::new(),
            )
        };
        let run = new();
        locked(&run.state).phase = Phase::Running;
        drop(EndGuard(&run));
        assert!(matches!(locked(&run.state).phase, Phase::Lost));
        assert!(*run.finished.borrow());

        let ended = new();
        locked(&ended.state).phase = Phase::Running;
        ended.end(Phase::Lost);
        let at = locked(&ended.state).ended;
        drop(EndGuard(&ended));
        assert_eq!(locked(&ended.state).ended, at);
    }

    #[test]
    fn an_input_reads_back_in_any_piece_size_and_reports_what_it_is() {
        let dir = tempfile::tempdir().unwrap();
        for len in [0, 1, READ_CHUNK, READ_CHUNK + 1, 3 * READ_CHUNK + 5] {
            let (files, data) = files(dir.path(), len);
            for piece in [7, 1000, READ_CHUNK, 1 << 20] {
                let read = read_all(files.open(&id(&files)).unwrap(), piece).unwrap();
                assert_eq!(read, data, "{len} in {piece}");
            }
            let info = files.info(&id(&files)).unwrap();
            assert_eq!(info.size, len as u64);
        }
        let (files, _) = files(dir.path(), 1);
        assert!(files.info("other").is_none());
    }

    #[test]
    fn a_file_that_is_not_an_input_does_not_open() {
        let dir = tempfile::tempdir().unwrap();
        let (files, _) = files(dir.path(), 10);
        assert_eq!(
            files.open("other").err(),
            Some(FileError::Failed(NO_SUCH_FILE.to_owned()))
        );
    }

    #[test]
    fn an_input_matches_only_the_file_it_was_declared_to_be() {
        let dir = tempfile::tempdir().unwrap();
        let len = 3 * READ_CHUNK + 5;
        let (files, data) = files(dir.path(), len);
        let input = &files.inputs[0];
        let (size, sha256) = (input.size, input.sha256);
        let probe = dir.path().join("probe");
        let matches = |bytes: &[u8], size: u64, sha256: &[u8; 32]| {
            std::fs::write(&probe, bytes).unwrap();
            input_matches(&Scratch::default(), &probe, size, sha256)
        };
        assert!(matches(&data, size, &sha256));
        assert!(!matches(&data, size, &[9; 32]));
        assert!(!matches(&data, size + 1, &sha256));
        let mut flipped = data.clone();
        flipped[data.len() / 2] ^= 1;
        assert!(!matches(&flipped, size, &sha256));
        assert!(!matches(&data[..data.len() - 1], size, &sha256));
        assert!(!input_matches(
            &Scratch::default(),
            &dir.path().join("none"),
            size,
            &sha256
        ));
    }

    #[test]
    fn segments_stored_in_any_order_make_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let (a, b) = (vec![1u8; SEGMENT_BYTES], vec![2u8; 100]);
        let plain = Scratch::default();
        rt.block_on(store_segment(&plain, dir.path(), 0, 1, &b))
            .unwrap();
        rt.block_on(store_segment(&plain, dir.path(), 0, 0, &a))
            .unwrap();
        let held = std::fs::read(input_part(dir.path(), 0)).unwrap();
        assert_eq!(held, [a, b].concat());
        rt.block_on(finish_input(dir.path(), 0)).unwrap();
        assert!(dir.path().join("in-0").exists());
    }

    /// A job node whose image opens no mero-kms disk for it seals each segment of its runs' files
    /// on disk: the disk holds no input or output as it is, and the run reads them whole.
    #[test]
    fn a_job_node_without_an_encrypted_disk_keeps_its_runs_files_sealed_on_disk() {
        use super::super::scratch::ScratchKey;
        let dir = tempfile::tempdir().unwrap();
        let slots = Scratch::sealed(ScratchKey::generate().unwrap());
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let data = plain(SEGMENT_BYTES + 3 * READ_CHUNK + 5);
        let mut writer = SegmentWriter::new();
        let _whole = writer.write(&data).unwrap();
        let sealed = writer.finish().unwrap();
        for (k, segment) in data.chunks(SEGMENT_BYTES).enumerate().rev() {
            rt.block_on(store_segment(&slots, dir.path(), 0, k, segment))
                .unwrap();
        }
        let part = input_part(dir.path(), 0);
        assert!(input_matches(&slots, &part, sealed.size, &sealed.sha256));
        assert!(!input_matches(
            &Scratch::default(),
            &part,
            sealed.size,
            &sealed.sha256
        ));
        rt.block_on(finish_input(dir.path(), 0)).unwrap();
        let on_disk = std::fs::read(dir.path().join("in-0")).unwrap();
        assert!(
            !on_disk.windows(64).any(|w| w == &data[..64]),
            "the input is sealed"
        );
        let files = JobFiles {
            dir: dir.path().to_owned(),
            slots: slots.clone(),
            inputs: vec![SealedFile {
                id: hex::encode(sealed.id),
                segments: sealed.segments.iter().map(hex::encode).collect(),
                size: sealed.size,
                sha256: sealed.sha256,
                path: dir.path().join("in-0"),
            }],
            produced: Arc::default(),
            writers: AtomicU64::new(0),
            room: Arc::new(|_| true),
        };
        assert_eq!(
            read_all(files.open(&id(&files)).unwrap(), 1 << 20).unwrap(),
            data
        );

        let out = plain(2 * READ_CHUNK + 1);
        let mut w = files.create().unwrap();
        w.write(&out).unwrap();
        let _new = w.finish().unwrap();
        let path = dir.path().join("out-0");
        let stored = std::fs::read(&path).unwrap();
        assert!(
            !stored.windows(64).any(|w| w == &out[..64]),
            "the output is sealed"
        );
        let mut back = Vec::new();
        let _n = slots
            .reader(File::open(&path).unwrap())
            .read_to_end(&mut back)
            .unwrap();
        assert_eq!(back, out);
    }

    #[test]
    fn an_input_that_changes_on_disk_during_a_run_is_never_the_leaders_doing() {
        let dir = tempfile::tempdir().unwrap();
        let (files, data) = files(dir.path(), 3 * READ_CHUNK + 5);
        let path = dir.path().join("in-0");
        let mut flipped = data.clone();
        flipped[data.len() / 2] ^= 1;
        std::fs::write(&path, flipped).unwrap();
        let e = read_all(files.open(&id(&files)).unwrap(), 1 << 20).unwrap_err();
        assert!(matches!(e, ReadError::Failed(_)), "{e:?}");
        // Put back as it was, the failure it caused is still the node's trouble.
        std::fs::write(&path, &data[..data.len() - READ_CHUNK]).unwrap();
        let e = read_all(files.open(&id(&files)).unwrap(), 1 << 20).unwrap_err();
        assert!(matches!(e, ReadError::Failed(_)), "{e:?}");
        std::fs::write(&path, &data).unwrap();
        assert!(read_all(files.open(&id(&files)).unwrap(), 1 << 20).is_ok());
    }

    #[test]
    fn an_input_stored_after_the_run_directory_is_gone_reports_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let e = rt
            .block_on(store_segment(&Scratch::default(), &gone, 0, 0, b"x"))
            .unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn a_disk_that_fails_is_the_nodes_trouble_and_not_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let (files, _) = files(dir.path(), 10);
        std::fs::remove_file(dir.path().join("in-0")).unwrap();
        assert_eq!(files.open(&id(&files)).err(), Some(FileError::Unavailable));
        std::fs::remove_dir_all(dir.path()).unwrap();
        assert_eq!(files.create().err(), Some(FileError::Unavailable));
    }

    #[test]
    fn outputs_are_their_segments_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (files, _) = files(dir.path(), 0);
        let mut made = Vec::new();
        for n in 0..2usize {
            let data = plain(2 * READ_CHUNK + n);
            let mut writer = files.create().unwrap();
            for piece in data.chunks(10_000) {
                writer.write(piece).unwrap();
            }
            made.push((writer.finish().unwrap(), data));
        }
        let produced = locked(&files.produced);
        assert_eq!(produced.len(), 2);
        for (i, (new, data)) in made.iter().enumerate() {
            let stored = std::fs::read(dir.path().join(format!("out-{i}"))).unwrap();
            assert_eq!(&stored, data);
            let stored_hash = calimero_identity::sha256(&stored);
            assert_eq!(new.id, hex::encode(crate::files::file_id(&[stored_hash])));
            assert_eq!(produced[i].segments, [hex::encode(stored_hash)]);
            assert_eq!((new.size, new.segments.len()), (data.len() as u64, 0));
            assert_eq!(produced[i].id, new.id);
        }
    }

    #[test]
    fn a_write_the_node_has_no_room_for_is_unavailable_and_ends_the_run_lost() {
        let dir = tempfile::tempdir().unwrap();
        let (mut files, _) = files(dir.path(), 0);
        let left = Arc::new(AtomicU64::new(SEGMENT_BYTES as u64));
        let room = Arc::clone(&left);
        files.room = Arc::new(move |bytes| {
            room.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |l| {
                l.checked_sub(bytes)
            })
            .is_ok()
        });
        let mut writer = files.create().unwrap();
        // A segment is written once the next byte shows it is not the last.
        writer.write(&plain(SEGMENT_BYTES + 1)).unwrap();
        assert_eq!(
            left.load(Ordering::Relaxed),
            0,
            "a whole segment was counted"
        );
        assert_eq!(
            writer.write(&plain(SEGMENT_BYTES)),
            Err(FileError::Unavailable),
            "the next one does not fit"
        );
    }

    #[test]
    fn a_writer_that_is_never_finished_leaves_no_output_and_its_part_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (files, _) = files(dir.path(), 4);
        let mut writer = files.create().unwrap();
        writer.write(&plain(100)).unwrap();
        drop(writer);
        assert!(files.produced.lock().unwrap().is_empty());
        let finished = files.create().unwrap().finish().unwrap();
        assert_eq!(finished.size, 0);

        remove_files(dir.path(), true);
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["out-0"]);
        remove_files(dir.path(), false);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
