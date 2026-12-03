//! Compute runs: what a run may touch and what it reports.

use std::collections::BTreeMap;

use std::sync::Arc;

use std::sync::Mutex;

use calimero_app_host::{
    Audience, Caller, Directory, Event, FileError, FileInfo, FileRead, FileWrite, Files, HostCore,
    HostDenied, HttpRequest, InvalidInvocation, Invocation, InvocationKind, MemoryFiles, NewFile,
    OrgRole, ReadError, Status, TrapKind, Usage, FILE_CORRUPT, FILE_FAILED, FILE_TOO_LARGE,
    FILE_UNAVAILABLE, GRANTS_NOT_DECLARED, GRANT_NO_HOLDER, GRANT_TTL, MAX_COMPUTE_FILE_BYTES,
    MAX_COMPUTE_RESULT_BYTES, MAX_EXPORT_GRANT_SECS, MAX_FILE_BYTES, MAX_PROGRESS_STEP_BYTES,
    MAX_RUN_FILE_BYTES, NO_SUCH_FILE, RUN_WROTE_TOO_MUCH,
};

use crate::common::{base, blob_ref_to, compute_run, core_for, denied, empty_host, NoDirectory};

fn run_inv(kind: InvocationKind, inputs: &[&str]) -> Invocation {
    Invocation {
        kind,
        method: "digest".to_owned(),
        args: Vec::new(),
        caller: Caller::System,
        entry_ts_ms: 1_234_000,
        id_term: 0,
        id_seq: 0,
        seed: [9; 32],
        timer: None,
        compute: (kind == InvocationKind::Action).then(|| compute_run("run-1", inputs)),
    }
}

/// A host over state holding `k = v`, so a denied read would have something to find.
fn host(inv: Invocation, files: &MemoryFiles) -> HostCore {
    core_for(&base(&[(b"k", b"v")]), &inv).with_files(Arc::new(files.clone()))
}

fn run(inputs: &[&str], files: &MemoryFiles) -> HostCore {
    host(run_inv(InvocationKind::Action, inputs), files)
}

fn bytes(host: &mut HostCore) -> [u8; 8] {
    let mut out = [0u8; 8];
    host.random_fill(&mut out);
    out
}

#[test]
fn only_an_action_carries_a_run_and_a_plain_action_has_none() {
    let make = |inv| HostCore::new("app", Arc::new(base(&[])), 0, inv, Arc::new(NoDirectory));
    let mut action = run_inv(InvocationKind::Action, &[]);
    action.compute = None;
    assert!(make(action).is_ok());
    let mut call = run_inv(InvocationKind::Call, &[]);
    call.compute = Some(compute_run("r", &[]));
    assert_eq!(make(call).err(), Some(InvalidInvocation::RunOutsideAction));
}

#[test]
fn a_run_has_no_state_events_ids_or_actions() {
    let files = MemoryFiles::default();
    let mut h = run(&[], &files);
    denied(h.storage_get(b"k"));
    denied(h.storage_put(b"k", b"v"));
    denied(h.storage_delete(b"k"));
    denied(h.storage_add(b"k", 1));
    denied(h.range_open(b"", b"", false));
    denied(h.unique_id());
    denied(h.start_action("m", b""));
    denied(h.xcall_send("a", "m", b""));
    denied(h.emit(Event {
        name: "e".to_owned(),
        data: Vec::new(),
        audience: Audience::All,
    }));
}

#[test]
fn a_run_reads_only_its_inputs() {
    let files = MemoryFiles::default();
    let given = files.insert(b"given");
    let other = files.insert(b"other");
    let mut h = run(&[&given], &files);
    assert_eq!(h.files_info(&given).unwrap().unwrap().size, 5);
    let r = h.files_open(&given).unwrap().unwrap();
    assert_eq!(h.reader_read(r, 10).unwrap().unwrap(), b"given");
    denied(h.files_info(&other));
    denied(h.files_open(&other));
    denied(h.files_open("nothing"));
}

#[test]
fn a_run_has_no_network_xcall_or_action_host() {
    let files = MemoryFiles::default();
    let mut h = run(&[], &files);
    denied(h.xcall_call("other", "m", b""));
    denied(h.xcall_view("other", "m", b""));
    denied(h.xcall_batch(&[]));
    denied(h.action_key());
    denied(h.http_send(&HttpRequest {
        method: "GET".to_owned(),
        url: "https://example.com".to_owned(),
        headers: Vec::new(),
        body: Vec::new(),
    }));
}

#[test]
fn a_result_method_may_store_an_output_of_the_run_and_nothing_else() {
    let files = MemoryFiles::default();
    let mut h = run(&[], &files);
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"out").unwrap().unwrap();
    let output = h.writer_finish(w).unwrap().unwrap();
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.new_files.len(), 1);

    // The node keeps the outputs when the run's final entry is applied; the result method
    // is a call over that store.
    let mut result = host(run_inv(InvocationKind::Call, &[]), &MemoryFiles::default());
    denied(result.storage_put(b"out", &blob_ref_to(&output)));
    files.apply(&out.new_files);
    let mut result = host(run_inv(InvocationKind::Call, &[]), &files);
    result
        .storage_put(b"out", &blob_ref_to(&output))
        .unwrap()
        .unwrap();
    denied(result.storage_put(b"none", &blob_ref_to(&"0".repeat(64))));
}

#[test]
fn a_run_creates_outputs_up_to_the_compute_cap_not_the_logged_one() {
    let files = MemoryFiles::default();
    let mut h = run(&[], &files);
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"out").unwrap().unwrap();
    let id = h.writer_finish(w).unwrap().unwrap();
    let out = h.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.new_files.len(), 1);
    assert_eq!(out.new_files[0].id, id);

    let mut h = run(&[], &files);
    let w = h.files_create().unwrap().unwrap();
    let piece = vec![0u8; 1024 * 1024];
    let mut written = 0u64;
    let mut files_made = 0;
    // 40 MiB per file, so the 64 MiB logged-run cap would end this at the second file.
    while written < MAX_RUN_FILE_BYTES * 2 {
        let w = if written == 0 {
            w
        } else {
            h.files_create().unwrap().unwrap()
        };
        for _ in 0..40 {
            h.writer_write(w, &piece).unwrap().unwrap();
            written += piece.len() as u64;
        }
        let _ = h.writer_finish(w).unwrap().unwrap();
        files_made += 1;
    }
    assert!(files_made >= 3);
}

#[test]
fn clock_and_randomness_come_from_the_start_entry_and_the_seed() {
    let files = MemoryFiles::default();
    let mut a = run(&[], &files);
    let mut b = run(&[], &files);
    assert_eq!(a.wall_ms(), 1_234_000);
    assert_eq!(a.monotonic_ns(), 1_234_000 * 1_000_000);
    assert_eq!(bytes(&mut a), bytes(&mut b));

    let mut other = run_inv(InvocationKind::Action, &[]);
    other.seed = [10; 32];
    let mut c = host(other, &files);
    assert_ne!(bytes(&mut a), bytes(&mut c));
}

#[test]
fn run_id_inputs_and_progress() {
    let files = MemoryFiles::default();
    let seen: Arc<Mutex<Vec<(u8, String)>>> = Arc::default();
    let sink = Arc::clone(&seen);
    let mut h = run(&["f1", "f2"], &files).with_progress(Arc::new(move |p, s| {
        sink.lock().unwrap().push((p, s.to_owned()))
    }));
    assert_eq!(h.compute_run_id().as_deref(), Some("run-1"));
    assert_eq!(h.compute_inputs(), ["f1", "f2"]);
    h.compute_progress(10, "reading").unwrap();
    h.compute_progress(250, &"é".repeat(MAX_PROGRESS_STEP_BYTES))
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0], (10, "reading".to_owned()));
    assert_eq!(seen[1].0, 100);
    assert_eq!(seen[1].1.len(), MAX_PROGRESS_STEP_BYTES);
    assert!(seen[1].1.chars().all(|c| c == 'é'));

    let call = host(run_inv(InvocationKind::Call, &[]), &files);
    assert_eq!(call.compute_run_id(), None);
    assert!(call.compute_inputs().is_empty());
    let mut call = call;
    denied(call.compute_progress(1, "x"));
}

#[test]
fn a_result_over_the_cap_ends_the_run_denied() {
    let files = MemoryFiles::default();
    let ok = run(&[], &files).finish(
        Status::Ok,
        vec![1; MAX_COMPUTE_RESULT_BYTES],
        Usage::default(),
    );
    assert_eq!(ok.status, Status::Ok);
    assert_eq!(ok.result.len(), MAX_COMPUTE_RESULT_BYTES);

    let mut h = run(&[], &files);
    let w = h.files_create().unwrap().unwrap();
    let _ = h.writer_finish(w).unwrap().unwrap();
    let big = h.finish(
        Status::Ok,
        vec![1; MAX_COMPUTE_RESULT_BYTES + 1],
        Usage::default(),
    );
    assert_eq!(
        big.status,
        Status::Trap {
            kind: TrapKind::HostDenied,
            detail: "result too large".to_owned()
        }
    );
    assert!(big.result.is_empty() && big.new_files.is_empty());

    let call = host(run_inv(InvocationKind::Call, &[]), &files).finish(
        Status::Ok,
        vec![1; MAX_COMPUTE_RESULT_BYTES + 1],
        Usage::default(),
    );
    assert_eq!(call.status, Status::Ok);
}

/// A provider whose every operation fails the way the test chose.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Break {
    Open,
    Read,
    Create,
    Write,
    Finish,
    OpenUnavailable,
}

struct BrokenFiles(Break);

struct BrokenReader;

impl FileRead for BrokenReader {
    fn read(&mut self, _max: usize) -> Result<Vec<u8>, ReadError> {
        Err(ReadError::Failed("disk on fire".to_owned()))
    }
}

struct BrokenWriter(Break);

impl FileWrite for BrokenWriter {
    fn write(&mut self, _bytes: &[u8]) -> Result<(), FileError> {
        if self.0 == Break::Write {
            return Err(FileError::Failed("disk on fire".to_owned()));
        }
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<NewFile, FileError> {
        Err(FileError::Failed("disk on fire".to_owned()))
    }
}

impl Files for BrokenFiles {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        match self.0 {
            Break::Open => Err(FileError::Failed("disk on fire".to_owned())),
            Break::OpenUnavailable => Err(FileError::Unavailable),
            _ => Ok(Box::new(BrokenReader)),
        }
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        match self.0 {
            Break::Create => Err(FileError::Failed("disk on fire".to_owned())),
            other => Ok(Box::new(BrokenWriter(other))),
        }
    }
}

fn unavailable(out: &calimero_app_host::Outcome) -> bool {
    matches!(
        &out.status,
        Status::Trap { kind: TrapKind::Unavailable, detail } if detail == FILE_UNAVAILABLE
    )
}

#[test]
fn a_provider_failure_in_a_compute_run_is_a_trap_never_a_soft_error() {
    for broken in [
        Break::Open,
        Break::OpenUnavailable,
        Break::Read,
        Break::Create,
        Break::Write,
        Break::Finish,
    ] {
        let mut h = empty_host(&run_inv(InvocationKind::Action, &["in"]))
            .with_files(Arc::new(BrokenFiles(broken)));
        match broken {
            Break::Open | Break::OpenUnavailable => denied(h.files_open("in")),
            Break::Read => {
                let r = h.files_open("in").unwrap().unwrap();
                denied(h.reader_read(r, 10));
            }
            Break::Create => denied(h.files_create()),
            Break::Write => {
                let w = h.files_create().unwrap().unwrap();
                denied(h.writer_write(w, b"x"));
            }
            Break::Finish => {
                let w = h.files_create().unwrap().unwrap();
                h.writer_write(w, b"x").unwrap().unwrap();
                denied(h.writer_finish(w));
            }
        }
        let out = h.finish(Status::Ok, Vec::new(), Usage::default());
        assert!(unavailable(&out), "{:?}", out.status);
    }
}

#[test]
fn a_corrupt_input_is_still_an_integrity_denial_not_unavailable() {
    struct Corrupt;
    struct CorruptReader;
    impl FileRead for CorruptReader {
        fn read(&mut self, _max: usize) -> Result<Vec<u8>, ReadError> {
            Err(ReadError::Corrupt)
        }
    }
    impl Files for Corrupt {
        fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
            Ok(Box::new(CorruptReader))
        }
        fn info(&self, _id: &str) -> Option<FileInfo> {
            None
        }
        fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
            Err(FileError::Unavailable)
        }
    }
    let mut h = empty_host(&run_inv(InvocationKind::Action, &["in"])).with_files(Arc::new(Corrupt));
    let r = h.files_open("in").unwrap().unwrap();
    assert_eq!(
        h.reader_read(r, 1).unwrap_err(),
        HostDenied(FILE_CORRUPT.to_owned())
    );
}

#[test]
fn an_app_error_counts_against_the_result_cap() {
    let files = MemoryFiles::default();
    let small = Status::AppError {
        code: "C".to_owned(),
        message: "m".to_owned(),
    };
    let out = run(&[], &files).finish(small.clone(), Vec::new(), Usage::default());
    assert_eq!(out.status, small);
    let big = Status::AppError {
        code: "C".to_owned(),
        message: "m".repeat(MAX_COMPUTE_RESULT_BYTES),
    };
    let out = run(&[], &files).finish(big.clone(), Vec::new(), Usage::default());
    assert_eq!(
        out.status,
        Status::Trap {
            kind: TrapKind::HostDenied,
            detail: "result too large".to_owned()
        }
    );
    let call = host(run_inv(InvocationKind::Call, &[]), &files).finish(
        big.clone(),
        Vec::new(),
        Usage::default(),
    );
    assert_eq!(call.status, big);
}

#[test]
fn an_empty_file_id_names_no_input() {
    let files = MemoryFiles::default();
    let mut h = run(&["a"], &files);
    denied(h.files_open(""));
    denied(h.files_info(""));
}

/// A directory that fails the test when asked anything.
struct LiveDirectory;

impl Directory for LiveDirectory {
    fn org(&self) -> Option<String> {
        panic!("a compute run consulted the directory");
    }
    fn app_owner(&self) -> String {
        panic!("a compute run consulted the directory");
    }
    fn org_role(&self, _account: &str) -> Option<OrgRole> {
        panic!("a compute run consulted the directory");
    }
    fn in_team(&self, _account: &str, _team: &str) -> bool {
        panic!("a compute run consulted the directory");
    }
    fn team_exists(&self, _team: &str) -> bool {
        panic!("a compute run consulted the directory");
    }
    fn orgs_of(&self, _account: &str) -> Vec<(String, OrgRole)> {
        panic!("a compute run consulted the directory");
    }
}

#[test]
fn a_compute_run_sees_a_constant_context() {
    let h = HostCore::new(
        "app",
        Arc::new(BTreeMap::<Vec<u8>, Vec<u8>>::new()),
        77,
        run_inv(InvocationKind::Action, &[]),
        Arc::new(LiveDirectory),
    )
    .unwrap();
    assert_eq!(h.org(), None);
    assert_eq!(h.org_role("alice"), None);
    assert_eq!(h.org_role_strict("alice").unwrap(), None);
    assert!(h.orgs_of("alice").is_empty());
    assert!(!h.in_team("alice", "t"));
    assert_eq!(h.applied_index(), 0);
    assert_eq!(h.app_owner(), "owner");
}

/// A provider that keeps nothing, so a run can "write" gigabytes.
struct Sink;

struct SinkWriter(u64);

impl FileWrite for SinkWriter {
    fn write(&mut self, bytes: &[u8]) -> Result<(), FileError> {
        self.0 += bytes.len() as u64;
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<NewFile, FileError> {
        Ok(NewFile {
            id: format!("sink-{}", self.0),
            size: self.0,
            sha256: Vec::new(),
            segments: Vec::new(),
            content_type: None,
        })
    }
}

impl Files for Sink {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Err(FileError::Failed("none".to_owned()))
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Ok(Box::new(SinkWriter(0)))
    }
}

fn sink_run() -> HostCore {
    empty_host(&run_inv(InvocationKind::Action, &[])).with_files(Arc::new(Sink))
}

#[test]
fn a_compute_run_writes_one_file_of_a_hundred_mib() {
    let mut h = sink_run();
    let w = h.files_create().unwrap().unwrap();
    let piece = vec![0u8; 1024 * 1024];
    for _ in 0..100 {
        h.writer_write(w, &piece).unwrap().unwrap();
    }
    assert!(h.writer_finish(w).unwrap().is_ok());
}

#[test]
fn a_file_over_the_per_file_cap_is_a_soft_error_and_writing_stops_there() {
    let mut h = sink_run();
    let w = h.files_create().unwrap().unwrap();
    let chunk = vec![0u8; 1024 * 1024];
    for _ in 0..MAX_FILE_BYTES / chunk.len() as u64 {
        h.writer_write(w, &chunk).unwrap().unwrap();
    }
    assert_eq!(
        h.writer_write(w, b"x").unwrap().unwrap_err(),
        FILE_TOO_LARGE
    );
    assert_eq!(h.writer_finish(w).unwrap().unwrap_err(), FILE_FAILED);
    assert_eq!(h.writer_write(w, b"x").unwrap().unwrap_err(), FILE_FAILED);
}

#[test]
fn a_compute_run_stops_at_two_gib_of_output() {
    let mut h = empty_host(&run_inv(InvocationKind::Action, &[])).with_files(Arc::new(Sink));
    let piece = vec![0u8; 1024 * 1024];
    let per_file = MAX_FILE_BYTES / piece.len() as u64;
    let mut written = 0u64;
    while written < MAX_COMPUTE_FILE_BYTES {
        let w = h.files_create().unwrap().unwrap();
        for _ in 0..per_file {
            if written >= MAX_COMPUTE_FILE_BYTES {
                break;
            }
            h.writer_write(w, &piece).unwrap().unwrap();
            written += piece.len() as u64;
        }
        let _ = h.writer_finish(w).unwrap();
        h.writer_close(w);
    }
    let w = h.files_create().unwrap().unwrap();
    assert_eq!(
        h.writer_write(w, b"x").unwrap().unwrap_err(),
        RUN_WROTE_TOO_MUCH
    );
}

/// An export grant is bound to the run's caller, a person or an API key, and only a release
/// that declares `files.grants` mints one: a caller who is neither, a TTL out of range, a file
/// the app does not hold and an undeclared release each answer their soft error, and an
/// action (a compute run included) is denied.
#[test]
fn an_export_grant_is_bound_to_the_runs_caller() {
    let files = MemoryFiles::default();
    let id = files.insert(b"report");
    let as_caller = |kind, caller| {
        let mut i = run_inv(kind, &[]);
        i.caller = caller;
        host(i, &files)
    };
    let person = || as_caller(InvocationKind::View, Caller::Account("alice".to_owned()));
    assert_eq!(
        person().files_grant_export(&id, 60).unwrap(),
        Err(GRANTS_NOT_DECLARED.to_owned()),
        "a release that declares no grants mints none"
    );
    files.grant_exports();
    assert_eq!(
        person().files_grant_export(&id, 60).unwrap(),
        Ok(format!("grant.account:alice.{id}.60"))
    );
    let key = Caller::ApiKey {
        key_id: "k1".to_owned(),
        account: "alice".to_owned(),
    };
    assert_eq!(
        as_caller(InvocationKind::Call, key)
            .files_grant_export(&id, MAX_EXPORT_GRANT_SECS)
            .unwrap(),
        Ok(format!("grant.key:k1.{id}.{MAX_EXPORT_GRANT_SECS}"))
    );
    for ttl in [0, MAX_EXPORT_GRANT_SECS + 1] {
        assert_eq!(
            person().files_grant_export(&id, ttl).unwrap(),
            Err(GRANT_TTL.to_owned())
        );
    }
    assert_eq!(
        person().files_grant_export(&"00".repeat(32), 60).unwrap(),
        Err(NO_SUCH_FILE.to_owned())
    );
    for caller in [
        Caller::System,
        Caller::Public,
        Caller::App("other".to_owned()),
    ] {
        assert_eq!(
            as_caller(InvocationKind::Call, caller)
                .files_grant_export(&id, 60)
                .unwrap(),
            Err(GRANT_NO_HOLDER.to_owned())
        );
    }
    denied(run(&[&id], &files).files_grant_export(&id, 60));
}
