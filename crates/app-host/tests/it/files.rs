//! The host core's `files` policy, limits and outcome.

use std::sync::Arc;

use calimero_app_host::{
    Abi, FileError, FileInfo, FileRead, FileWrite, Files, HostCore, HostDenied, Invocation,
    InvocationKind, MemoryFiles, NewFile, NoRuns, ReadError, ReaderId, Status, StreamPart,
    TrapKind, WriterId, EGRESS_OFF, FILES_DISABLED, FILE_CORRUPT, FILE_FAILED, FILE_FINISHED,
    FILE_TOO_MANY_NEW, FILE_TOO_MANY_OPEN, FILE_UNAVAILABLE, JOIN_DUPLICATE, JOIN_NO_PARTS,
    JOIN_TOO_MANY_PARTS, MAX_JOIN_PARTS, MAX_NEW_FILES, MAX_OPEN_FILES, MAX_READ_CHUNK,
    MAX_RUN_FILE_BYTES, MAX_RUN_READ_BYTES, MAX_STREAM_PARTS, MAX_XCALL_REFS, NO_SUCH_FILE,
    READ_TOO_LARGE, RUN_READ_TOO_MUCH, RUN_WROTE_TOO_MUCH, STREAM_BAD_RANGE, STREAM_NO_PARTS,
    STREAM_TOO_MANY_PARTS, STREAM_TWICE, XCALL_BYTES_REFUSED, XCALL_DUPLICATE_REF,
    XCALL_TOO_MANY_REFS,
};

use crate::common::{
    blob_ref_to, compute_inv, compute_run, denied, empty_host, finish, finish_ok, inv,
};

/// A provider whose writers count bytes and keep none, so the size limits can be hit.
struct CountingFiles;

struct CountingWriter(u64);

impl FileWrite for CountingWriter {
    fn write(&mut self, bytes: &[u8]) -> Result<(), FileError> {
        self.0 += bytes.len() as u64;
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<NewFile, FileError> {
        // Files are named by their content; these stand for distinct ones.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(NewFile {
            id: format!("counted-{n}"),
            size: self.0,
            sha256: Vec::new(),
            segments: Vec::new(),
            content_type: None,
        })
    }
}

impl Files for CountingFiles {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Err(FileError::Failed(NO_SUCH_FILE.to_owned()))
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Ok(Box::new(CountingWriter(0)))
    }
}

/// A provider whose one file reads two bytes and then fails as the given error.
struct FailingFiles(ReadError);

struct FailingReader(Option<ReadError>, bool);

impl FileRead for FailingReader {
    fn read(&mut self, _max: usize) -> Result<Vec<u8>, ReadError> {
        if !self.1 {
            self.1 = true;
            return Ok(b"ab".to_vec());
        }
        Err(self.0.take().unwrap())
    }
}

impl Files for FailingFiles {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Ok(Box::new(FailingReader(Some(self.0.clone()), false)))
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Err(FileError::Failed(FILES_DISABLED.to_owned()))
    }
}

fn host(inv: Invocation, files: Arc<dyn Files>) -> HostCore {
    empty_host(&inv).with_files(files)
}

/// A compute run `"r"` that may read `inputs`.
fn run_host(files: Arc<dyn Files>, inputs: &[&str]) -> HostCore {
    host(compute_inv(compute_run("r", inputs)), files)
}

fn call_host(files: &MemoryFiles) -> HostCore {
    host(inv(InvocationKind::Call), Arc::new(files.clone()))
}

fn assert_unavailable(h: HostCore) {
    let trapped = Status::Trap {
        kind: TrapKind::HostDenied,
        detail: String::new(),
    };
    let out = finish(h, trapped);
    assert!(matches!(
        out.status,
        Status::Trap {
            kind: TrapKind::Unavailable,
            ..
        }
    ));
}

#[test]
fn writes_are_logged_kinds_only_and_a_file_opens_only_in_a_compute_run() {
    let files = MemoryFiles::default();
    let id = files.insert(b"hello");
    let writes = [
        InvocationKind::Call,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ];
    let no_writes = [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Migrate,
    ];
    let reads = [
        InvocationKind::Call,
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ];
    for kind in writes {
        let mut h = host(inv(kind), Arc::new(files.clone()));
        let w = h.files_create().unwrap().unwrap();
        h.writer_write(w, b"x").unwrap().unwrap();
        h.writer_finish(w).unwrap().unwrap();
    }
    let mut h = host(inv(InvocationKind::Timer), Arc::new(files.clone()));
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"x").unwrap().unwrap();
    h.writer_finish(w).unwrap().unwrap();
    for kind in no_writes {
        let mut h = host(inv(kind), Arc::new(files.clone()));
        denied(h.files_create());
    }
    for kind in reads {
        let mut h = host(inv(kind), Arc::new(files.clone()));
        assert!(h.files_info(&id).unwrap().is_some());
        let refused = h.files_open(&id).unwrap_err();
        assert!(
            refused.0.contains("only inside a compute run"),
            "{kind:?}: {refused:?}"
        );
    }
    let mut h = run_host(Arc::new(files.clone()), &[&id]);
    let r = h.files_open(&id).unwrap().unwrap();
    assert_eq!(h.reader_read(r, 10).unwrap().unwrap(), b"hello");
    let mut h = host(inv(InvocationKind::Migrate), Arc::new(files.clone()));
    denied(h.files_info(&id));
    denied(h.files_open(&id));
}

/// An attempt opens no file: each opening may wait on a disk or another node.
#[test]
fn an_attempt_opens_makes_and_joins_no_file() {
    let files = MemoryFiles::default();
    let id = files.insert(b"hello");
    let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut attempt = call_host(&files).with_attempt(far);
    denied(attempt.files_create());
    denied(attempt.files_join(std::slice::from_ref(&id)));
    denied(attempt.bytes_open(&id));
    let mut full = call_host(&files);
    full.files_create().unwrap().unwrap();
    full.files_join(std::slice::from_ref(&id)).unwrap().unwrap();
    full.bytes_open(&id).unwrap().unwrap();
}

#[test]
fn write_finish_then_read_back_in_chunks_to_the_end() {
    let files = MemoryFiles::default();
    let mut h = call_host(&files);
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"hello ").unwrap().unwrap();
    h.writer_write(w, b"world").unwrap().unwrap();
    let id = h.writer_finish(w).unwrap().unwrap();
    h.writer_close(w);
    let out = finish(h, Status::Ok);
    files.apply(&out.new_files);

    let mut h = run_host(Arc::new(files), &[&id]);
    let info = h.files_info(&id).unwrap().unwrap();
    assert_eq!(info.size, 11);
    let r = h.files_open(&id).unwrap().unwrap();
    assert_eq!(h.reader_read(r, 4).unwrap().unwrap(), b"hell");
    assert_eq!(h.reader_read(r, 100).unwrap().unwrap(), b"o world");
    assert!(h.reader_read(r, 4).unwrap().unwrap().is_empty());
}

#[test]
fn open_and_info_of_an_unknown_file() {
    let files = MemoryFiles::default();
    let h = call_host(&files);
    assert!(h.files_info("nope").unwrap().is_none());
    let mut h = run_host(Arc::new(files), &["nope"]);
    denied(h.files_open("nope"));
    assert_unavailable(h);
}

#[test]
fn an_unknown_handle_is_denied() {
    let files = MemoryFiles::default();
    let mut h = call_host(&files);
    denied(h.writer_write(WriterId(9), b"x"));
    denied(h.writer_finish(WriterId(9)));
    denied(h.reader_read(ReaderId(9), 1));
}

#[test]
fn read_chunks_are_clamped() {
    let files = MemoryFiles::default();
    let big = vec![1u8; MAX_READ_CHUNK as usize + 10];
    let id = files.insert(&big);
    let mut h = run_host(Arc::new(files), &[&id]);
    let r = h.files_open(&id).unwrap().unwrap();
    assert_eq!(
        h.reader_read(r, u32::MAX).unwrap().unwrap().len(),
        MAX_READ_CHUNK as usize
    );
}

#[test]
fn open_handles_are_capped_and_closing_frees_a_slot() {
    let files = MemoryFiles::default();
    let id = files.insert(b"x");
    let mut h = run_host(Arc::new(files), &[&id]);
    let mut readers = Vec::new();
    for _ in 0..MAX_OPEN_FILES / 2 {
        readers.push(h.files_open(&id).unwrap().unwrap());
        h.files_create().unwrap().unwrap();
    }
    assert_eq!(h.files_open(&id).unwrap().unwrap_err(), FILE_TOO_MANY_OPEN);
    assert_eq!(h.files_create().unwrap().unwrap_err(), FILE_TOO_MANY_OPEN);
    h.reader_close(readers[0]);
    assert!(h.files_create().unwrap().is_ok());
}

#[test]
fn a_run_over_the_run_cap_is_a_soft_error() {
    let mut h = host(inv(InvocationKind::Call), Arc::new(CountingFiles));
    let chunk = vec![0u8; 1024 * 1024];
    let per_file = 40; // MiB per file, so several files make a run
    let mut written = 0;
    let mut result = Ok(());
    while result.is_ok() {
        let w = h.files_create().unwrap().unwrap();
        for _ in 0..per_file {
            result = h.writer_write(w, &chunk).unwrap();
            if result.is_err() {
                break;
            }
            written += chunk.len() as u64;
        }
        h.writer_close(w);
    }
    assert_eq!(result.unwrap_err(), RUN_WROTE_TOO_MUCH);
    assert!(written <= MAX_RUN_FILE_BYTES);
    assert!(written + chunk.len() as u64 > MAX_RUN_FILE_BYTES);
}

#[test]
fn a_write_refused_for_the_run_cap_fails_the_writer_so_finish_seals_nothing() {
    let mut h = host(inv(InvocationKind::Call), Arc::new(CountingFiles));
    let chunk = vec![0u8; 1024 * 1024];
    let mut last = None;
    while last.is_none() {
        let w = h.files_create().unwrap().unwrap();
        for _ in 0..40 {
            if let Err(reason) = h.writer_write(w, &chunk).unwrap() {
                assert_eq!(reason, RUN_WROTE_TOO_MUCH);
                last = Some(w);
                break;
            }
        }
        if last.is_none() {
            h.writer_close(w);
        }
    }
    let w = last.unwrap();
    assert_eq!(h.writer_finish(w).unwrap().unwrap_err(), FILE_FAILED);
    let out = finish(h, Status::Ok);
    assert!(out.new_files.is_empty());
}

#[test]
fn finishing_twice_and_writing_after_finish_are_soft_errors() {
    let files = MemoryFiles::default();
    let mut h = call_host(&files);
    let w = h.files_create().unwrap().unwrap();
    h.writer_finish(w).unwrap().unwrap();
    assert_eq!(h.writer_finish(w).unwrap().unwrap_err(), FILE_FINISHED);
    assert_eq!(h.writer_write(w, b"x").unwrap().unwrap_err(), FILE_FINISHED);
    let out = finish(h, Status::Ok);
    assert_eq!(out.new_files.len(), 1);
}

#[test]
fn the_same_content_written_twice_is_one_file() {
    let files = MemoryFiles::default();
    let held = files.insert(b"held");
    let mut h = call_host(&files);
    let mut ids = Vec::new();
    for bytes in [&b"same"[..], b"same", b"held"] {
        let w = h.files_create().unwrap().unwrap();
        h.writer_write(w, bytes).unwrap().unwrap();
        ids.push(h.writer_finish(w).unwrap().unwrap());
    }
    assert_eq!(ids[0], ids[1]);
    assert_eq!(ids[2], held);
    // The app holds `held` already, and `same` is new once.
    let out = finish(h, Status::Ok);
    assert_eq!(out.new_files.len(), 1);
    assert_eq!(out.new_files[0].id, ids[0]);
}

#[test]
fn a_dropped_writer_leaves_no_file() {
    let files = MemoryFiles::default();
    let mut h = call_host(&files);
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"abandoned").unwrap().unwrap();
    h.writer_close(w);
    let out = finish(h, Status::Ok);
    assert!(out.new_files.is_empty());
}

#[test]
fn a_failing_run_drops_its_new_files() {
    let files = MemoryFiles::default();
    let statuses = [
        Status::AppError {
            code: "x".to_owned(),
            message: String::new(),
        },
        Status::Trap {
            kind: TrapKind::Fault,
            detail: String::new(),
        },
    ];
    for status in statuses {
        let mut h = call_host(&files);
        let w = h.files_create().unwrap().unwrap();
        h.writer_finish(w).unwrap().unwrap();
        let out = finish(h, status);
        assert!(out.new_files.is_empty());
    }
}

#[test]
fn the_outcome_carries_the_new_file_with_its_key_material() {
    let files = MemoryFiles::default();
    let mut h = call_host(&files);
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"abc").unwrap().unwrap();
    let id = h.writer_finish(w).unwrap().unwrap();
    let out = finish(h, Status::Ok);
    let file = &out.new_files[0];
    assert_eq!((file.id.as_str(), file.size), (id.as_str(), 3));
    assert_eq!(file.sha256.len(), 32);
}

#[test]
fn no_files_refuses_everything() {
    let make = |inv| empty_host(&inv);
    let mut h = make(inv(InvocationKind::Call));
    assert_eq!(h.files_create().unwrap().unwrap_err(), FILES_DISABLED);
    assert!(h.files_info("x").unwrap().is_none());
    let run = Invocation {
        compute: Some(compute_run("r", &["x"])),
        ..inv(InvocationKind::Action)
    };
    denied(make(run).files_open("x"));
}

#[test]
fn closing_a_writer_frees_a_slot() {
    let files = MemoryFiles::default();
    let mut h = call_host(&files);
    let writers: Vec<WriterId> = (0..MAX_OPEN_FILES)
        .map(|_| h.files_create().unwrap().unwrap())
        .collect();
    assert_eq!(h.files_create().unwrap().unwrap_err(), FILE_TOO_MANY_OPEN);
    h.writer_close(writers[0]);
    assert!(h.files_create().unwrap().is_ok());
}

#[test]
fn a_refused_oversized_write_does_not_count_toward_the_run_cap() {
    let mut h = host(inv(InvocationKind::Call), Arc::new(CountingFiles));
    let chunk = vec![0u8; 1024 * 1024];
    let first = h.files_create().unwrap().unwrap();
    for _ in 0..MAX_RUN_FILE_BYTES / (1024 * 1024) - 1 {
        h.writer_write(first, &chunk).unwrap().unwrap();
    }
    // Two MiB do not fit in the one MiB left: refused, and the writer fails.
    let two = vec![0u8; 2 * 1024 * 1024];
    assert_eq!(
        h.writer_write(first, &two).unwrap().unwrap_err(),
        RUN_WROTE_TOO_MUCH
    );
    for _ in 0..8 {
        assert_eq!(
            h.writer_write(first, &chunk).unwrap().unwrap_err(),
            FILE_FAILED
        );
    }
    // The refused write took none of the room: the last MiB is still there.
    let second = h.files_create().unwrap().unwrap();
    h.writer_write(second, &chunk).unwrap().unwrap();
    assert_eq!(
        h.writer_write(second, &chunk).unwrap().unwrap_err(),
        RUN_WROTE_TOO_MUCH
    );
}

/// Returns the whole rest of the file whatever `max` says.
struct OverReturning(Vec<u8>);

impl FileRead for OverReturning {
    fn read(&mut self, _max: usize) -> Result<Vec<u8>, ReadError> {
        Ok(std::mem::take(&mut self.0))
    }
}

struct OverReturningFiles(Vec<u8>);

impl Files for OverReturningFiles {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Ok(Box::new(OverReturning(self.0.clone())))
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Err(FileError::Failed(FILES_DISABLED.to_owned()))
    }
}

#[test]
fn a_provider_that_returns_more_than_max_is_truncated_and_the_rest_kept() {
    let data: Vec<u8> = (0..10).collect();
    let mut h = run_host(Arc::new(OverReturningFiles(data.clone())), &["f"]);
    let r = h.files_open("f").unwrap().unwrap();
    assert_eq!(h.reader_read(r, 4).unwrap().unwrap(), data[..4]);
    assert_eq!(h.reader_read(r, 4).unwrap().unwrap(), data[4..8]);
    assert_eq!(h.reader_read(r, 4).unwrap().unwrap(), data[8..]);
    assert!(h.reader_read(r, 4).unwrap().unwrap().is_empty());
}

#[test]
fn an_over_returning_provider_is_clamped_to_the_chunk_cap() {
    let data = vec![1u8; MAX_READ_CHUNK as usize + 5];
    let mut h = run_host(Arc::new(OverReturningFiles(data)), &["f"]);
    let r = h.files_open("f").unwrap().unwrap();
    assert_eq!(
        h.reader_read(r, u32::MAX).unwrap().unwrap().len(),
        MAX_READ_CHUNK as usize
    );
    assert_eq!(h.reader_read(r, u32::MAX).unwrap().unwrap().len(), 5);
}

#[test]
fn a_read_of_zero_still_makes_progress() {
    let files = MemoryFiles::default();
    let id = files.insert(b"abc");
    let mut h = run_host(Arc::new(files), &[&id]);
    let r = h.files_open(&id).unwrap().unwrap();
    assert_eq!(h.reader_read(r, 0).unwrap().unwrap(), b"a");
}

/// Fails the write or the finish with a fixed provider message.
struct Failing {
    on_write: bool,
}

const PROVIDER_ERROR: &str = "disk on fire";

struct FailingWriter(bool);

impl FileWrite for FailingWriter {
    fn write(&mut self, _bytes: &[u8]) -> Result<(), FileError> {
        if self.0 {
            return Err(FileError::Failed(PROVIDER_ERROR.to_owned()));
        }
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<NewFile, FileError> {
        Err(FileError::Failed(PROVIDER_ERROR.to_owned()))
    }
}

impl Files for Failing {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Err(FileError::Failed(NO_SUCH_FILE.to_owned()))
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Ok(Box::new(FailingWriter(self.on_write)))
    }
}

#[test]
fn a_provider_failure_in_write_is_passed_through_then_the_writer_is_failed() {
    let mut h = host(
        inv(InvocationKind::Call),
        Arc::new(Failing { on_write: true }),
    );
    let w = h.files_create().unwrap().unwrap();
    assert_eq!(
        h.writer_write(w, b"x").unwrap().unwrap_err(),
        PROVIDER_ERROR
    );
    assert_eq!(h.writer_write(w, b"x").unwrap().unwrap_err(), FILE_FAILED);
    assert_eq!(h.writer_finish(w).unwrap().unwrap_err(), FILE_FAILED);
    assert!(finish(h, Status::Ok).new_files.is_empty());
}

#[test]
fn a_provider_failure_in_finish_does_not_read_as_finished() {
    let mut h = host(
        inv(InvocationKind::Call),
        Arc::new(Failing { on_write: false }),
    );
    let w = h.files_create().unwrap().unwrap();
    assert_eq!(h.writer_finish(w).unwrap().unwrap_err(), PROVIDER_ERROR);
    assert_eq!(h.writer_finish(w).unwrap().unwrap_err(), FILE_FAILED);
    assert_eq!(h.writer_write(w, b"x").unwrap().unwrap_err(), FILE_FAILED);
    assert!(finish(h, Status::Ok).new_files.is_empty());
}

#[test]
fn files_info_answers_for_a_held_and_a_fresh_file_with_an_empty_content_type() {
    let files = MemoryFiles::default();
    let held = files.insert(b"hello");
    let mut h = call_host(&files);
    let info = h.files_info(&held).unwrap().unwrap();
    assert_eq!((info.size, info.content_type.as_str()), (5, ""));
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"fresh").unwrap().unwrap();
    let fresh = h.writer_finish(w).unwrap().unwrap();
    assert_eq!(h.files_info(&fresh).unwrap().unwrap().size, 5);
    assert!(h.files_info(&"0".repeat(64)).unwrap().is_none());
}

#[test]
fn a_blob_ref_to_a_file_may_be_stored_and_one_to_nothing_may_not() {
    let files = MemoryFiles::default();
    let held = files.insert(b"hello");
    let mut h = call_host(&files);
    h.storage_put(b"held", &blob_ref_to(&held))
        .unwrap()
        .unwrap();
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"fresh").unwrap().unwrap();
    let fresh = h.writer_finish(w).unwrap().unwrap();
    h.storage_put(b"fresh", &blob_ref_to(&fresh))
        .unwrap()
        .unwrap();
    denied(h.storage_put(b"none", &blob_ref_to(&"0".repeat(64))));
}

#[test]
fn a_corrupt_file_traps_the_run_and_any_other_read_failure_ends_it_unavailable() {
    let mut h = run_host(Arc::new(FailingFiles(ReadError::Corrupt)), &["f"]);
    let r = h.files_open("f").unwrap().unwrap();
    assert_eq!(h.reader_read(r, 10).unwrap().unwrap(), b"ab");
    let denied = h.reader_read(r, 10).unwrap_err();
    assert_eq!(denied, HostDenied(FILE_CORRUPT.to_owned()));

    for failure in [
        ReadError::Failed("flaky".to_owned()),
        ReadError::Unavailable,
    ] {
        let mut h = run_host(Arc::new(FailingFiles(failure)), &["f"]);
        let r = h.files_open("f").unwrap().unwrap();
        assert_eq!(h.reader_read(r, 10).unwrap().unwrap(), b"ab");
        assert_eq!(
            h.reader_read(r, 10).unwrap_err(),
            HostDenied(FILE_UNAVAILABLE.to_owned())
        );
        assert_unavailable(h);
    }
}

/// A provider that cannot get the bytes of any file now.
struct UnavailableFiles;

impl Files for UnavailableFiles {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Err(FileError::Unavailable)
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Err(FileError::Unavailable)
    }
}

#[test]
fn an_unavailable_file_aborts_a_logged_run_and_a_compute_run_as_unavailable() {
    for kind in [InvocationKind::Call, InvocationKind::Init] {
        let mut h = host(inv(kind), Arc::new(UnavailableFiles));
        denied(h.files_create());
        let trapped = Status::Trap {
            kind: TrapKind::HostDenied,
            detail: String::new(),
        };
        let out = finish(h, trapped);
        assert!(
            matches!(
                out.status,
                Status::Trap {
                    kind: TrapKind::Unavailable,
                    ..
                }
            ),
            "{kind:?}: {:?}",
            out.status
        );
    }
    let mut h = run_host(Arc::new(UnavailableFiles), &["f"]);
    denied(h.files_open("f"));
    assert_unavailable(h);
}

#[test]
fn new_files_are_capped_per_run() {
    let files = CountingFiles;
    let mut h = host(inv(InvocationKind::Call), Arc::new(files));
    for _ in 0..MAX_NEW_FILES {
        let w = h.files_create().unwrap().unwrap();
        h.writer_finish(w).unwrap().unwrap();
        h.writer_close(w);
    }
    let w = h.files_create().unwrap().unwrap();
    assert_eq!(h.writer_finish(w).unwrap().unwrap_err(), FILE_TOO_MANY_NEW);
}

/// A provider whose writers cannot hold the bytes now: on a write, or on the finish.
struct FullFiles {
    on_write: bool,
}

struct FullWriter(bool);

impl FileWrite for FullWriter {
    fn write(&mut self, _bytes: &[u8]) -> Result<(), FileError> {
        if self.0 {
            return Err(FileError::Unavailable);
        }
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<NewFile, FileError> {
        Err(FileError::Unavailable)
    }
}

impl Files for FullFiles {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Err(FileError::Failed(NO_SUCH_FILE.to_owned()))
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Ok(Box::new(FullWriter(self.on_write)))
    }
}

#[test]
fn a_write_the_node_cannot_hold_aborts_the_logged_run_as_unavailable() {
    for on_write in [true, false] {
        let mut h = host(inv(InvocationKind::Call), Arc::new(FullFiles { on_write }));
        let w = h.files_create().unwrap().unwrap();
        if on_write {
            denied(h.writer_write(w, b"x"));
        } else {
            h.writer_write(w, b"x").unwrap().unwrap();
            denied(h.writer_finish(w));
        }
        let trapped = Status::Trap {
            kind: TrapKind::HostDenied,
            detail: String::new(),
        };
        let out = finish(h, trapped);
        assert!(out.new_files.is_empty());
        assert!(
            matches!(
                out.status,
                Status::Trap {
                    kind: TrapKind::Unavailable,
                    ..
                }
            ),
            "on_write {on_write}: {:?}",
            out.status
        );
    }
}

/// A provider whose file hands out one byte per read.
struct TrickleFiles(Vec<u8>);

struct Trickle(std::collections::VecDeque<u8>);

impl FileRead for Trickle {
    fn read(&mut self, _max: usize) -> Result<Vec<u8>, ReadError> {
        Ok(self.0.pop_front().into_iter().collect())
    }
}

impl Files for TrickleFiles {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Ok(Box::new(Trickle(self.0.iter().copied().collect())))
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Err(FileError::Failed(FILES_DISABLED.to_owned()))
    }
}

#[test]
fn a_read_fills_to_max_whatever_the_provider_chunks() {
    let mut h = run_host(Arc::new(TrickleFiles(b"abcdefg".to_vec())), &["f"]);
    let r = h.files_open("f").unwrap().unwrap();
    assert_eq!(h.reader_read(r, 3).unwrap().unwrap(), b"abc");
    assert_eq!(h.reader_read(r, 3).unwrap().unwrap(), b"def");
    assert_eq!(h.reader_read(r, 3).unwrap().unwrap(), b"g");
    assert!(h.reader_read(r, 3).unwrap().unwrap().is_empty());
    assert!(h.reader_read(r, 3).unwrap().unwrap().is_empty());
}

#[test]
fn the_byte_body_is_known_to_a_call_and_to_no_other_run() {
    let files = MemoryFiles::default();
    let id = files.insert_body(b"the body");
    let kinds = [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Timer,
        InvocationKind::XcallDeliver,
        InvocationKind::Init,
    ];
    assert_eq!(
        host(inv(InvocationKind::Call), Arc::new(files.clone())).bytes_body(),
        Some(id)
    );
    for kind in kinds {
        assert_eq!(
            host(inv(kind), Arc::new(files.clone())).bytes_body(),
            None,
            "{kind:?}"
        );
    }
    assert_eq!(
        host(inv(InvocationKind::Call), Arc::new(MemoryFiles::default())).bytes_body(),
        None
    );
}

fn part(id: &str, range: Option<(u64, u64)>) -> StreamPart {
    StreamPart {
        id: id.to_owned(),
        range,
    }
}

fn view_host(files: &MemoryFiles) -> HostCore {
    host(inv(InvocationKind::View), Arc::new(files.clone()))
}

#[test]
fn a_view_streams_the_parts_it_names_and_only_an_ok_run_keeps_them() {
    let files = MemoryFiles::default();
    let (a, b) = (files.insert(b"hello"), files.insert(b"world!"));
    let parts = vec![part(&a, None), part(&b, Some((1, 4)))];
    let mut h = view_host(&files);
    assert_eq!(h.bytes_stream(&parts).unwrap(), Ok(()));
    assert_eq!(finish(h, Status::Ok).stream, parts);
    let mut h = view_host(&files);
    assert_eq!(h.bytes_stream(&parts).unwrap(), Ok(()));
    let failed = Status::AppError {
        code: "x".to_owned(),
        message: String::new(),
    };
    assert!(finish(h, failed).stream.is_empty());
}

#[test]
fn only_a_view_streams_and_only_once() {
    let files = MemoryFiles::default();
    let a = files.insert(b"hello");
    for kind in [
        InvocationKind::Call,
        InvocationKind::Action,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ] {
        denied(host(inv(kind), Arc::new(files.clone())).bytes_stream(&[part(&a, None)]));
    }
    denied(
        host(inv(InvocationKind::Timer), Arc::new(files.clone())).bytes_stream(&[part(&a, None)]),
    );
    let mut h = view_host(&files);
    assert_eq!(h.bytes_stream(&[part(&a, None)]).unwrap(), Ok(()));
    assert_eq!(
        h.bytes_stream(&[part(&a, None)]).unwrap(),
        Err(STREAM_TWICE.to_owned())
    );
}

#[test]
fn a_stream_of_no_parts_too_many_parts_a_ref_not_held_or_a_bad_range_is_a_soft_error() {
    let files = MemoryFiles::default();
    let a = files.insert(b"hello");
    let soft = |parts: Vec<StreamPart>, want: &str| {
        let mut h = view_host(&files);
        assert_eq!(h.bytes_stream(&parts).unwrap(), Err(want.to_owned()));
        assert!(finish(h, Status::Ok).stream.is_empty(), "{want}");
    };
    soft(Vec::new(), STREAM_NO_PARTS);
    soft(
        vec![part(&a, None); MAX_STREAM_PARTS + 1],
        STREAM_TOO_MANY_PARTS,
    );
    soft(vec![part(&"0".repeat(64), None)], NO_SUCH_FILE);
    soft(vec![part(&a, None), part("nonsense", None)], NO_SUCH_FILE);
    soft(vec![part(&a, Some((3, 3)))], STREAM_BAD_RANGE);
    soft(vec![part(&a, Some((4, 2)))], STREAM_BAD_RANGE);
    soft(vec![part(&a, Some((0, 6)))], STREAM_BAD_RANGE);
    soft(
        vec![part(&a, Some((u64::MAX - 1, u64::MAX)))],
        STREAM_BAD_RANGE,
    );
    let mut h = view_host(&files);
    assert_eq!(
        h.bytes_stream(&vec![part(&a, None); MAX_STREAM_PARTS])
            .unwrap(),
        Ok(())
    );
}

#[test]
fn bytes_open_reads_in_calls_views_and_timers_and_nowhere_else() {
    let files = MemoryFiles::default();
    let a = files.insert(b"hello");
    for run in [
        inv(InvocationKind::Call),
        inv(InvocationKind::View),
        inv(InvocationKind::Timer),
    ] {
        let mut h = host(run, Arc::new(files.clone()));
        let r = h.bytes_open(&a).unwrap().unwrap();
        assert_eq!(h.reader_read(r, 16).unwrap().unwrap(), b"hello");
        assert!(h.reader_read(r, 16).unwrap().unwrap().is_empty());
        assert_eq!(
            h.bytes_open(&"0".repeat(64)).unwrap().unwrap_err(),
            NO_SUCH_FILE
        );
    }
    for kind in [
        InvocationKind::Action,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
        InvocationKind::Migrate,
    ] {
        denied(host(inv(kind), Arc::new(files.clone())).bytes_open(&a));
    }
}

/// A provider whose app may not read file bytes: every other answer is its inner provider's.
struct Closed(MemoryFiles);

impl Files for Closed {
    fn open(&self, id: &str) -> Result<Box<dyn FileRead>, FileError> {
        self.0.open(id)
    }
    fn info(&self, id: &str) -> Option<FileInfo> {
        self.0.info(id)
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        self.0.create()
    }
    fn bytes_readable(&self, _id: &str) -> Result<bool, FileError> {
        Ok(false)
    }
}

#[test]
fn bytes_open_of_a_provider_that_refuses_content_is_a_typed_error_and_files_info_still_answers() {
    let files = MemoryFiles::default();
    let a = files.insert(b"hello");
    for run in [
        inv(InvocationKind::Call),
        inv(InvocationKind::View),
        inv(InvocationKind::Timer),
    ] {
        let mut h = host(run, Arc::new(Closed(files.clone())));
        assert_eq!(h.bytes_open(&a).unwrap().unwrap_err(), EGRESS_OFF);
        assert_eq!(h.files_info(&a).unwrap().unwrap().size, 5);
    }
}

#[test]
fn a_compute_run_reads_its_inputs_whatever_the_provider_says_of_app_code() {
    let files = MemoryFiles::default();
    let a = files.insert(b"hello");
    let mut h = run_host(Arc::new(Closed(files)), &[&a]);
    let r = h.files_open(&a).unwrap().unwrap();
    assert_eq!(h.reader_read(r, 16).unwrap().unwrap(), b"hello");
}

#[test]
fn a_read_past_a_megabyte_or_a_run_past_its_cap_is_a_typed_error_in_an_app_run() {
    let files = MemoryFiles::default();
    let a = files.insert(&vec![1; MAX_READ_CHUNK as usize]);
    let mut h = view_host(&files);
    let r = h.bytes_open(&a).unwrap().unwrap();
    assert_eq!(
        h.reader_read(r, MAX_READ_CHUNK + 1).unwrap().unwrap_err(),
        READ_TOO_LARGE
    );
    let mut h = view_host(&files);
    let mut taken = 0;
    while taken < MAX_RUN_READ_BYTES {
        let r = h.bytes_open(&a).unwrap().unwrap();
        taken += h.reader_read(r, MAX_READ_CHUNK).unwrap().unwrap().len() as u64;
        h.reader_close(r);
    }
    let r = h.bytes_open(&a).unwrap().unwrap();
    assert_eq!(
        h.reader_read(r, MAX_READ_CHUNK).unwrap().unwrap_err(),
        RUN_READ_TOO_MUCH
    );
}

#[test]
fn a_read_that_hits_an_unavailable_segment_aborts_a_logged_run_and_only_tells_a_view() {
    for logged in [inv(InvocationKind::Call), inv(InvocationKind::Timer)] {
        let kind = logged.kind;
        let mut h = host(logged, Arc::new(FailingFiles(ReadError::Unavailable)));
        let r = h.bytes_open("f").unwrap().unwrap();
        assert_eq!(h.reader_read(r, 10).unwrap().unwrap(), b"ab");
        assert_eq!(
            h.reader_read(r, 10).unwrap_err(),
            HostDenied(FILE_UNAVAILABLE.to_owned()),
            "{kind:?}"
        );
        assert_unavailable(h);
    }
    let mut h = host(
        inv(InvocationKind::View),
        Arc::new(FailingFiles(ReadError::Unavailable)),
    );
    let r = h.bytes_open("f").unwrap().unwrap();
    assert_eq!(h.reader_read(r, 10).unwrap().unwrap(), b"ab");
    assert_eq!(h.reader_read(r, 10).unwrap().unwrap_err(), FILE_UNAVAILABLE);
}

const LOAD: u64 = 16 * 1024 * 1024; // what the loading reader below reports per first read

struct Loading(bool);

impl FileRead for Loading {
    fn read(&mut self, _max: usize) -> Result<Vec<u8>, ReadError> {
        self.0 = false;
        Ok(vec![1])
    }
    fn next_load(&self) -> u64 {
        if self.0 {
            LOAD
        } else {
            0
        }
    }
}

struct LoadingFiles;

impl Files for LoadingFiles {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Ok(Box::new(Loading(true)))
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Err(FileError::Failed(FILES_DISABLED.to_owned()))
    }
}

#[test]
fn open_read_one_byte_close_pays_for_the_segment_it_loaded() {
    let mut h = host(inv(InvocationKind::View), Arc::new(LoadingFiles));
    let mut done = 0;
    loop {
        let r = h.bytes_open("f").unwrap().unwrap();
        match h.reader_read(r, 1).unwrap() {
            Ok(_) => done += 1,
            Err(e) => {
                assert_eq!(e, RUN_READ_TOO_MUCH);
                break;
            }
        }
        h.reader_close(r);
        assert!(done <= MAX_RUN_READ_BYTES / LOAD, "never refused");
    }
    assert!(done >= 1);
    assert!(h.take_host_fuel() >= done * LOAD);
}

/// Loads one segment of `loads` per read, and counts the fetches.
struct Segments(Vec<u64>, Arc<std::sync::atomic::AtomicUsize>);

impl FileRead for Segments {
    fn read(&mut self, _max: usize) -> Result<Vec<u8>, ReadError> {
        let _loaded = self.0.pop();
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(vec![1])
    }
    fn next_load(&self) -> u64 {
        self.0.last().copied().unwrap_or(0)
    }
}

struct SegmentFiles(Vec<u64>, Arc<std::sync::atomic::AtomicUsize>);

impl Files for SegmentFiles {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Ok(Box::new(Segments(self.0.clone(), self.1.clone())))
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Err(FileError::Failed(FILES_DISABLED.to_owned()))
    }
}

#[test]
fn a_sequential_read_just_under_the_budget_succeeds_and_a_segment_past_it_is_refused_unfetched() {
    let mib = 1024 * 1024;
    let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let loads = vec![mib, 16 * mib, 16 * mib, 16 * mib, 15 * mib];
    let mut h = host(
        inv(InvocationKind::View),
        Arc::new(SegmentFiles(loads, fetches.clone())),
    );
    let r = h.bytes_open("f").unwrap().unwrap();
    for _ in 0..4 {
        assert_eq!(h.reader_read(r, 1).unwrap().unwrap(), [1]);
    }
    let fuel = h.take_host_fuel();
    assert!(fuel >= 63 * mib, "{fuel}");
    // The loop of the segment that no longer fits: refused before any fetch.
    let before = fetches.load(std::sync::atomic::Ordering::SeqCst);
    let mut h = host(
        inv(InvocationKind::View),
        Arc::new(SegmentFiles(vec![16 * mib; 5], fetches.clone())),
    );
    let r = h.bytes_open("f").unwrap().unwrap();
    for _ in 0..4 {
        h.reader_read(r, 1).unwrap().unwrap();
    }
    assert_eq!(h.reader_read(r, 1).unwrap().unwrap_err(), RUN_READ_TOO_MUCH);
    assert_eq!(
        fetches.load(std::sync::atomic::Ordering::SeqCst),
        before + 4
    );
}

#[test]
fn removing_a_file_drops_it() {
    let files = MemoryFiles::default();
    let id = files.insert(b"gone");
    files.remove(&id);
    assert_eq!(files.get(&id), None);
}

/// `xcall.send-with-bytes` from a logged run: refs the app holds, each once, at most
/// `MAX_XCALL_REFS`, to a target the provider lets them reach; the xcall carries their ids.
/// A view sends none.
#[test]
fn an_xcall_carries_refs_the_app_holds_to_a_target_the_provider_allows() {
    let files = MemoryFiles::default();
    let held = files.insert(b"report");
    let other = files.insert(b"payroll");
    let send =
        |h: &mut HostCore, ids: &[String]| h.xcall_send_with_bytes("sql", "take", b"{}", ids);

    let mut h = call_host(&files);
    assert_eq!(
        send(&mut h, std::slice::from_ref(&held)),
        Ok(Err(XCALL_BYTES_REFUSED.to_owned())),
        "a target the provider does not allow"
    );
    files.send_to("sql");
    assert_eq!(
        send(&mut h, &["0".repeat(64)]),
        Ok(Err(NO_SUCH_FILE.to_owned()))
    );
    assert_eq!(
        send(&mut h, &[held.clone(), held.clone()]),
        Ok(Err(XCALL_DUPLICATE_REF.to_owned()))
    );
    let many: Vec<String> = (0..=MAX_XCALL_REFS).map(|n| format!("{n:064}")).collect();
    assert_eq!(send(&mut h, &many), Ok(Err(XCALL_TOO_MANY_REFS.to_owned())));
    // A file this run made is not held yet.
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"draft").unwrap().unwrap();
    let made = h.writer_finish(w).unwrap().unwrap();
    assert_eq!(send(&mut h, &[made]), Ok(Err(NO_SUCH_FILE.to_owned())));
    assert_eq!(send(&mut h, &[held.clone(), other.clone()]), Ok(Ok(())));
    let out = finish(h, Status::Ok);
    assert_eq!(out.xcalls.len(), 1, "only the send that passed is queued");
    assert_eq!(out.xcalls[0].refs, vec![held.clone(), other]);

    denied(send(
        &mut host(inv(InvocationKind::View), Arc::new(files.clone())),
        &[held],
    ));
}

/// `bytes.received` lists the refs an xcall delivered to the run and nothing in any other kind.
#[test]
fn the_refs_an_xcall_delivered_are_known_to_its_delivery_and_to_no_other_run() {
    let files = MemoryFiles::default();
    let id = files.insert_received(b"sent along");
    assert_eq!(
        host(inv(InvocationKind::XcallDeliver), Arc::new(files.clone())).bytes_received(),
        vec![id]
    );
    for kind in [
        InvocationKind::Call,
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Init,
    ] {
        assert!(
            host(inv(kind), Arc::new(files.clone()))
                .bytes_received()
                .is_empty(),
            "{kind:?}"
        );
    }
}

/// A call of the app's job delivery method also knows the refs its delivery carried; a call of
/// any other method knows none.
#[test]
fn the_ref_a_job_delivered_is_known_to_the_call_of_the_job_delivery_method_only() {
    let files = MemoryFiles::default();
    let id = files.insert_received(b"delivered");
    let abi = Abi::from_json(&serde_json::json!({
        "abiVersion": 1,
        "methods": {
            "onDelivered": { "kind": "call", "jobDelivery": true },
            "plain": { "kind": "call" },
        }
    }))
    .map(Arc::new)
    .unwrap();
    let call_of = |method: &str| {
        let inv = Invocation {
            method: method.into(),
            ..inv(InvocationKind::Call)
        };
        host(inv, Arc::new(files.clone())).with_compute(Arc::clone(&abi), Arc::new(NoRuns))
    };
    assert_eq!(call_of("onDelivered").bytes_received(), vec![id]);
    assert!(call_of("plain").bytes_received().is_empty());
}

fn join_host(files: &MemoryFiles) -> HostCore {
    call_host(files)
}

#[test]
fn a_join_makes_one_file_of_the_parts_in_order_and_consumes_them() {
    let files = MemoryFiles::default();
    let (a, b, c) = (
        files.insert(b"hello "),
        files.insert(b"big "),
        files.insert(b"world"),
    );
    let mut h = join_host(&files);
    let id = h
        .files_join(&[c.clone(), a.clone(), b.clone()])
        .unwrap()
        .unwrap();
    let info = h.files_info(&id).unwrap().unwrap();
    assert_eq!(info.size, 15);
    let out = finish_ok(h);
    files.apply(&out.new_files);
    files.consume(&out.joined);
    assert_eq!(files.get(&id).unwrap(), b"worldhello big ");
    assert!([&a, &b, &c].iter().all(|part| files.get(part).is_none()));
    assert_eq!(out.new_files.len(), 1);
    assert_eq!(out.joined.len(), 1);
    assert_eq!(out.joined[0].id, id);
    assert_eq!(out.joined[0].parts, vec![c, a, b]);
}

#[test]
fn a_join_a_failed_run_made_leaves_nothing() {
    let files = MemoryFiles::default();
    let a = files.insert(b"x");
    let mut h = join_host(&files);
    h.files_join(&[a]).unwrap().unwrap();
    let failed = Status::AppError {
        code: "x".to_owned(),
        message: String::new(),
    };
    let out = finish(h, failed);
    assert!(out.new_files.is_empty() && out.joined.is_empty());
}

#[test]
fn a_join_of_a_file_not_held_no_parts_too_many_or_a_repeat_is_a_soft_error() {
    let files = MemoryFiles::default();
    let a = files.insert(b"x");
    let soft = |parts: Vec<String>, want: &str| {
        let mut h = join_host(&files);
        assert_eq!(
            h.files_join(&parts).unwrap(),
            Err(want.to_owned()),
            "{want}"
        );
        let out = finish_ok(h);
        assert!(out.new_files.is_empty() && out.joined.is_empty(), "{want}");
    };
    soft(Vec::new(), JOIN_NO_PARTS);
    soft(vec![a.clone(), "0".repeat(64)], NO_SUCH_FILE);
    soft(vec![a.clone(), a.clone()], JOIN_DUPLICATE);
    soft(vec![a.clone(); MAX_JOIN_PARTS + 1], JOIN_TOO_MANY_PARTS);
    files.set_scoped(&a);
    soft(vec![a], NO_SUCH_FILE);
}

#[test]
fn a_join_of_the_most_parts_works() {
    let files = MemoryFiles::default();
    let parts: Vec<String> = (0..MAX_JOIN_PARTS)
        .map(|i| files.insert(format!("part {i}").as_bytes()))
        .collect();
    let mut h = join_host(&files);
    assert!(h.files_join(&parts).unwrap().is_ok());
}

#[test]
fn only_a_logged_write_joins() {
    let files = MemoryFiles::default();
    let a = files.insert(b"x");
    for kind in [InvocationKind::View, InvocationKind::Action] {
        denied(host(inv(kind), Arc::new(files.clone())).files_join(std::slice::from_ref(&a)));
    }
    denied(run_host(Arc::new(files.clone()), &[&a]).files_join(std::slice::from_ref(&a)));
    for kind in [
        InvocationKind::Call,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ] {
        let mut h = host(inv(kind), Arc::new(files.clone()));
        assert!(
            h.files_join(std::slice::from_ref(&a)).unwrap().is_ok(),
            "{kind:?}"
        );
    }
}

#[test]
fn a_part_joined_once_in_a_run_cannot_be_joined_again() {
    let files = MemoryFiles::default();
    let (a, b) = (files.insert(b"a"), files.insert(b"b"));
    let mut h = join_host(&files);
    h.files_join(&[a.clone(), b]).unwrap().unwrap();
    assert_eq!(h.files_join(&[a]).unwrap(), Err(NO_SUCH_FILE.to_owned()));
}
