//! The host core's `files` policy, limits and outcome.

use std::sync::Arc;

use calimero_app_host::{
    BlobHost, BlobInfo, FileError, FileInfo, FileRead, FileWrite, Files, HostCore, HostDenied,
    Invocation, InvocationKind, MemoryFiles, NewFile, ReadError, ReaderId, Status, StreamPart,
    TrapKind, WriterId, EGRESS_OFF, FILES_DISABLED, FILE_CORRUPT, FILE_FAILED, FILE_FINISHED,
    FILE_TOO_MANY_NEW, FILE_TOO_MANY_OPEN, FILE_UNAVAILABLE, MAX_NEW_FILES, MAX_OPEN_FILES,
    MAX_PUBLISHED_BYTES, MAX_PUBLISHED_PER_RUN, MAX_READ_CHUNK, MAX_RUN_FILE_BYTES,
    MAX_RUN_READ_BYTES, MAX_STREAM_PARTS, MAX_XCALL_REFS, NOT_A_RUN_OUTPUT, NO_SUCH_FILE,
    READ_TOO_LARGE, RUN_PUBLISHED_TOO_MUCH, RUN_READ_TOO_MUCH, RUN_WROTE_TOO_MUCH,
    STREAM_BAD_RANGE, STREAM_NO_PARTS, STREAM_TOO_MANY_PARTS, STREAM_TWICE, XCALL_BYTES_REFUSED,
    XCALL_DUPLICATE_REF, XCALL_REF_SCOPED, XCALL_TOO_MANY_REFS,
};

use crate::common::{blob_ref_to, compute_inv, compute_run, denied, empty_host, finish, inv};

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
fn blobs_info_answers_for_a_file_with_an_empty_mime() {
    let files = MemoryFiles::default();
    let held = files.insert(b"hello");
    let mut h = call_host(&files);
    let info = h.blobs_info(&held).unwrap().unwrap();
    assert_eq!((info.size, info.mime.as_str()), (5, ""));
    assert_eq!(info.sha256, h.files_info(&held).unwrap().unwrap().sha256);
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"fresh").unwrap().unwrap();
    let fresh = h.writer_finish(w).unwrap().unwrap();
    assert_eq!(h.blobs_info(&fresh).unwrap().unwrap().size, 5);
    assert_eq!(h.files_info(&fresh).unwrap().unwrap().size, 5);
    assert!(h.blobs_info(&"0".repeat(64)).unwrap().is_none());
}

/// A blob store that knows every id, so only the file rule can refuse a grant.
struct AnyBlob;

impl BlobHost for AnyBlob {
    fn info(&self, _id: &[u8; 32]) -> Option<BlobInfo> {
        Some(BlobInfo {
            size: 1,
            sha256: Vec::new(),
            mime: String::new(),
        })
    }

    fn grant(&self, _id: &[u8; 32], _expires_ms: u64) -> String {
        "grant".to_owned()
    }
}

#[test]
fn blobs_grant_refuses_a_sealed_file_but_not_a_blob() {
    let files = MemoryFiles::default();
    let held = files.insert(b"hello");
    let mut h = call_host(&files).with_blobs(Arc::new(AnyBlob));
    denied(h.blobs_grant(&held, 60));
    let w = h.files_create().unwrap().unwrap();
    let fresh = h.writer_finish(w).unwrap().unwrap();
    denied(h.blobs_grant(&fresh, 60));
    assert_eq!(h.blobs_grant(&"1".repeat(64), 60).unwrap(), "grant");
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

fn plain_blob_id(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

#[test]
fn publish_is_a_logged_write_only() {
    let files = MemoryFiles::default();
    let id = files.insert(b"report");
    files.mark_output(&id);
    for kind in [
        InvocationKind::Call,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ] {
        let mut h = host(inv(kind), Arc::new(files.clone()));
        assert_eq!(
            h.compute_publish(&id).unwrap().unwrap(),
            plain_blob_id(b"report")
        );
    }
    let mut h = host(inv(InvocationKind::Timer), Arc::new(files.clone()));
    assert!(h.compute_publish(&id).unwrap().is_ok());
    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Migrate,
    ] {
        let mut h = host(inv(kind), Arc::new(files.clone()));
        denied(h.compute_publish(&id));
    }
    let mut run = inv(InvocationKind::Action);
    run.compute = Some(compute_run("r", &[&id]));
    let mut h = host(run, Arc::new(files));
    denied(h.compute_publish(&id));
}

#[test]
fn a_published_file_reaches_the_outcome_with_its_bytes_only_when_the_run_is_ok() {
    let files = MemoryFiles::default();
    let id = files.insert(b"report");
    files.mark_output(&id);
    let mut h = call_host(&files);
    let blob = h.compute_publish(&id).unwrap().unwrap();
    let out = finish(h, Status::Ok);
    assert_eq!(out.published.len(), 1);
    let published = &out.published[0];
    assert_eq!(
        (
            published.source.as_str(),
            published.id.as_str(),
            published.size
        ),
        (id.as_str(), blob.as_str(), 6)
    );
    assert_eq!(published.bytes, b"report");

    let mut h = call_host(&files);
    h.compute_publish(&id).unwrap().unwrap();
    let trapped = Status::Trap {
        kind: TrapKind::Fault,
        detail: String::new(),
    };
    assert!(finish(h, trapped).published.is_empty());
}

#[test]
fn publishing_the_same_file_twice_answers_the_same_blob_and_records_one() {
    let files = MemoryFiles::default();
    let id = files.insert(b"report");
    files.mark_output(&id);
    let mut h = call_host(&files);
    let first = h.compute_publish(&id).unwrap().unwrap();
    assert_eq!(h.compute_publish(&id).unwrap().unwrap(), first);
    assert_eq!(finish(h, Status::Ok).published.len(), 1);
}

#[test]
fn a_file_the_store_does_not_call_an_output_is_a_soft_error_and_records_nothing() {
    let files = MemoryFiles::default();
    let uploaded = files.insert(b"secret");
    let mut h = call_host(&files);
    assert_eq!(
        h.compute_publish(&uploaded).unwrap().unwrap_err(),
        NOT_A_RUN_OUTPUT
    );
    assert_eq!(
        h.compute_publish("nope").unwrap().unwrap_err(),
        NOT_A_RUN_OUTPUT
    );
    let w = h.files_create().unwrap().unwrap();
    h.writer_write(w, b"made here").unwrap().unwrap();
    let made = h.writer_finish(w).unwrap().unwrap();
    assert_eq!(
        h.compute_publish(&made).unwrap().unwrap_err(),
        NOT_A_RUN_OUTPUT
    );
    assert!(finish(h, Status::Ok).published.is_empty());
}

#[test]
fn a_run_may_publish_a_bounded_number_of_files() {
    let files = MemoryFiles::default();
    let mut h = call_host(&files);
    for n in 0..=MAX_PUBLISHED_PER_RUN {
        let id = files.insert(format!("file {n}").as_bytes());
        files.mark_output(&id);
        let answer = h.compute_publish(&id).unwrap();
        assert_eq!(answer.is_ok(), n < MAX_PUBLISHED_PER_RUN, "{n}");
    }
}

#[test]
fn the_uploader_of_a_file_is_known_to_the_app_and_not_to_a_compute_run() {
    let files = MemoryFiles::default();
    let uploaded = files.insert_by(b"theirs", "bob");
    let made = files.insert(b"made by a call");
    for kind in [
        InvocationKind::Call,
        InvocationKind::View,
        InvocationKind::Action,
    ] {
        let h = host(inv(kind), Arc::new(files.clone()));
        assert_eq!(
            h.files_uploader(&uploaded).unwrap(),
            Some("bob".to_owned()),
            "{kind:?}"
        );
        assert_eq!(h.files_uploader(&made).unwrap(), None);
        assert_eq!(h.files_uploader("nope").unwrap(), None);
    }
    denied(host(inv(InvocationKind::Migrate), Arc::new(files.clone())).files_uploader(&uploaded));
    let mut run = inv(InvocationKind::Action);
    run.compute = Some(compute_run("r", &[&uploaded]));
    denied(host(run, Arc::new(files)).files_uploader(&uploaded));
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

#[test]
fn a_run_may_publish_a_bounded_number_of_bytes() {
    let files = MemoryFiles::default();
    let big = |n: u8| {
        let id = files.insert(&vec![n; (MAX_PUBLISHED_BYTES / 2 + 1) as usize]);
        files.mark_output(&id);
        id
    };
    let (first, second) = (big(1), big(2));
    let mut h = call_host(&files);
    assert!(h.compute_publish(&first).unwrap().is_ok());
    assert_eq!(
        h.compute_publish(&second).unwrap().unwrap_err(),
        RUN_PUBLISHED_TOO_MUCH
    );
    assert_eq!(finish(h, Status::Ok).published.len(), 1);
}

/// A store whose sealed files are named by their ciphertext, so a published plain blob's id is
/// no file's id.
struct SealedNames(MemoryFiles);

impl Files for SealedNames {
    fn open(&self, id: &str) -> Result<Box<dyn FileRead>, FileError> {
        self.0.open(id)
    }
    fn info(&self, id: &str) -> Option<FileInfo> {
        (id == "sealed-name").then(|| FileInfo {
            size: 6,
            sha256: Vec::new(),
            content_type: String::new(),
        })
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        self.0.create()
    }
    fn publish(&self, id: &str) -> Result<calimero_app_host::PublishedFile, FileError> {
        let plain = b"report".to_vec();
        Ok(calimero_app_host::PublishedFile {
            source: id.to_owned(),
            id: plain_blob_id(&plain),
            size: plain.len() as u64,
            bytes: plain,
        })
    }
}

#[test]
fn a_published_blob_may_be_stored_in_the_run_that_published_it() {
    let mut h = host(
        inv(InvocationKind::Call),
        Arc::new(SealedNames(MemoryFiles::default())),
    );
    denied(h.storage_put(b"early", &blob_ref_to(&plain_blob_id(b"report"))));
    let blob = h.compute_publish("sealed-name").unwrap().unwrap();
    h.storage_put(b"published", &blob_ref_to(&blob))
        .unwrap()
        .unwrap();
}

/// A store that cannot get a file's bytes now.
struct UnavailablePublish;

impl Files for UnavailablePublish {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Err(FileError::Unavailable)
    }
    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Err(FileError::Unavailable)
    }
    fn publish(&self, _id: &str) -> Result<calimero_app_host::PublishedFile, FileError> {
        Err(FileError::Unavailable)
    }
}

#[test]
fn a_publish_the_node_cannot_serve_aborts_the_logged_run_as_unavailable() {
    let mut h = host(inv(InvocationKind::Call), Arc::new(UnavailablePublish));
    denied(h.compute_publish("f"));
    let trapped = Status::Trap {
        kind: TrapKind::HostDenied,
        detail: String::new(),
    };
    assert!(matches!(
        finish(h, trapped).status,
        Status::Trap {
            kind: TrapKind::Unavailable,
            ..
        }
    ));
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
fn removing_a_file_forgets_its_uploader() {
    let files = MemoryFiles::default();
    let id = files.insert_by(b"gone", "ada");
    assert_eq!(files.uploader(&id).as_deref(), Some("ada"));
    files.remove(&id);
    assert_eq!(files.get(&id), None);
    assert_eq!(files.uploader(&id), None);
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

/// A provider that will not let the file `.1` go with an xcall.
struct Unsendable(MemoryFiles, String);

impl Files for Unsendable {
    fn open(&self, id: &str) -> Result<Box<dyn FileRead>, FileError> {
        self.0.open(id)
    }
    fn info(&self, id: &str) -> Option<FileInfo> {
        self.0.info(id)
    }
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        self.0.create()
    }
    fn may_send_to(&self, target: &str) -> Result<(), String> {
        self.0.may_send_to(target)
    }
    fn may_send_ref(&self, id: &str) -> Result<(), String> {
        (id != self.1)
            .then_some(())
            .ok_or_else(|| XCALL_REF_SCOPED.to_owned())
    }
}

#[test]
fn a_ref_the_provider_will_not_send_refuses_the_whole_send() {
    let files = MemoryFiles::default();
    let (plain, scoped) = (files.insert(b"report"), files.insert(b"draft"));
    files.send_to("sql");
    let mut h = host(
        inv(InvocationKind::Call),
        Arc::new(Unsendable(files, scoped.clone())),
    );
    assert_eq!(
        h.xcall_send_with_bytes("sql", "take", b"{}", &[plain.clone(), scoped]),
        Ok(Err(XCALL_REF_SCOPED.to_owned()))
    );
    assert_eq!(
        h.xcall_send_with_bytes("sql", "take", b"{}", &[plain]),
        Ok(Ok(()))
    );
    assert_eq!(
        finish(h, Status::Ok).xcalls.len(),
        1,
        "only the send that passed"
    );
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
