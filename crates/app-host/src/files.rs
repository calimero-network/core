//! The files a run can read and create, behind the node's encrypted store.
//! The host core talks only to [`Files`]; the node provides it.

#[cfg(feature = "testing")]
mod memory;

#[cfg(feature = "testing")]
pub use memory::MemoryFiles;

/// Open files (readers and writers) one run may hold at once.
pub const MAX_OPEN_FILES: usize = 16;
/// Bytes of one file: a compute run may write that much, a logged run is held to its own cap.
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Bytes one run may write across all its files; the node holds a logged run's new files in
/// memory until its entry is proposed.
pub const MAX_RUN_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Bytes a compute run may write across all its files; a job node keeps them on disk, not in
/// memory.
pub const MAX_COMPUTE_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Bytes one `read` returns at most; a larger `max` is clamped.
pub const MAX_READ_CHUNK: u32 = 1024 * 1024;
/// Files one run may finish.
pub const MAX_NEW_FILES: usize = 1_000;
/// The longest content type a file carries (printable ASCII).
pub const MAX_CONTENT_TYPE_BYTES: usize = 127;
/// Bytes one call, view or timer may read through `bytes.open`.
pub const MAX_RUN_READ_BYTES: u64 = 64 * 1024 * 1024;
/// Parts one streamed answer may name.
pub const MAX_STREAM_PARTS: usize = 1_024;
/// Files one `files.join` may name.
pub const MAX_JOIN_PARTS: usize = 1_024;

/// The soft errors of the `files` interface (the WIT `result<_, string>`), fixed so every
/// engine and SDK returns and matches the same strings.
pub const NO_SUCH_FILE: &str = "no such file";
pub const FILES_DISABLED: &str = "files are not enabled";
pub const FILE_TOO_MANY_OPEN: &str = "too many open files";
pub const FILE_TOO_LARGE: &str = "file too large";
pub const RUN_WROTE_TOO_MUCH: &str = "run wrote too much";
pub const FILE_FINISHED: &str = "file already finished";
pub const FILE_FAILED: &str = "file write failed";
pub const FILE_TOO_MANY_NEW: &str = "too many new files";
/// `xcall.send-with-bytes` to a target the provider does not let the app's bytes reach.
pub const XCALL_BYTES_REFUSED: &str = "these bytes cannot be sent to that app";
/// The bytes of a file cannot be had now (a view's soft error; a logged run is aborted).
pub const FILE_UNAVAILABLE: &str = "file bytes are not available";
/// The reason of the trap a corrupt or truncated file ends the run with; never a soft error.
pub const FILE_CORRUPT: &str = "file failed its integrity check";
/// A read of more than [`MAX_READ_CHUNK`] bytes in a call, view or timer.
pub const READ_TOO_LARGE: &str = "read too large";
/// A read that would take a call, view or timer past [`MAX_RUN_READ_BYTES`].
pub const RUN_READ_TOO_MUCH: &str = "run read too much";
/// The most JSON a public view's value may be on the node's public route (`MAX_PUSHED_ANSWER_BYTES`).
pub const MAX_PUBLIC_VALUE_BYTES: usize = 64 * 1024;
/// The most base64url a byte-body call's args header may be on the node (`MAX_ARGS_HEADER_BYTES`).
pub const MAX_ARGS_HEADER_BYTES: usize = 8 * 1024;
/// `bytes.open` where the app's bytes egress is not declared and switched on.
pub const EGRESS_OFF: &str = "EGRESS_OFF";
pub const STREAM_NO_PARTS: &str = "a stream needs at least one part";
pub const STREAM_TOO_MANY_PARTS: &str = "too many stream parts";
pub const STREAM_BAD_RANGE: &str = "a stream range is empty, inverted or past the file";
pub const STREAM_TWICE: &str = "a view streams once";
pub const JOIN_NO_PARTS: &str = "a join needs at least one part";
pub const JOIN_TOO_MANY_PARTS: &str = "too many join parts";
pub const JOIN_DUPLICATE: &str = "a file may be joined once";
/// A part that is not whole segments (every part but the last must be), or is empty.
pub const JOIN_BAD_PART: &str = "a join part must be whole segments, the last one excepted";
/// `files.create-typed` with an empty content type, one over [`MAX_CONTENT_TYPE_BYTES`], or
/// one that is not printable ASCII.
pub const BAD_CONTENT_TYPE: &str = "malformed content type";

/// Whether `content_type` may label a file: 1 to [`MAX_CONTENT_TYPE_BYTES`] bytes of printable
/// ASCII.
#[must_use]
pub fn is_content_type(content_type: &str) -> bool {
    !content_type.is_empty()
        && content_type.len() <= MAX_CONTENT_TYPE_BYTES
        && content_type.bytes().all(|b| (0x20..0x7f).contains(&b))
}

/// One part of a streamed answer: a file the app holds and, optionally, the byte range
/// `start..end` of it to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamPart {
    pub id: String,
    pub range: Option<(u64, u64)>,
}

/// A file's size, SHA-256 and content type, as the app's mark records them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub size: u64,
    pub sha256: Vec<u8>,
    /// Empty for a file made without one.
    pub content_type: String,
}

/// One segment of a finished file: its SHA-256, and its bytes unless the provider stored them
/// itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSegment {
    pub hash: [u8; 32],
    pub bytes: Vec<u8>,
}

/// A file a run finished: its id is the hash of its segment list, and the node keeps the
/// segments' bytes in memory until the entry that marks it is proposed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewFile {
    pub id: String,
    pub size: u64,
    pub sha256: Vec<u8>,
    pub segments: Vec<NewSegment>,
    /// What `files.create-typed` named; the host core sets it, a provider leaves it none.
    pub content_type: Option<String>,
}

/// A file made by `files.join`: the new file's id and the files it consumed, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Joined {
    pub id: String,
    pub parts: Vec<String>,
}

/// Why a file could not be opened or created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileError {
    /// The guest is told (the WIT `result<_, string>`).
    Failed(String),
    /// The node cannot serve the file now. A logged run is aborted and retried (never a
    /// choice the guest makes, which would be logged); a view gets `FILE_UNAVAILABLE`.
    Unavailable,
}

/// Why a read failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The guest is told (the WIT `result<_, string>`).
    Failed(String),
    /// A segment of the file is held by no reachable node: a logged run is aborted and
    /// retried, a view gets `FILE_UNAVAILABLE`.
    Unavailable,
    /// The stored bytes are altered or cut short: the run traps, so no guest can ignore it.
    Corrupt,
}

/// Plaintext of one file, read front to back.
pub trait FileRead: Send {
    /// Up to `max` bytes (the host core truncates a longer answer); an empty vector is the
    /// end of the file, and only after the whole file proved authentic.
    fn read(&mut self, max: usize) -> Result<Vec<u8>, ReadError>;
    /// Bytes of storage the next read loads, charged to the run before it does.
    fn next_load(&self) -> u64 {
        0
    }
}

/// A file being written.
pub trait FileWrite: Send {
    fn write(&mut self, bytes: &[u8]) -> Result<(), FileError>;
    fn finish(self: Box<Self>) -> Result<NewFile, FileError>;
}

/// The node's file store, as one run sees it.
pub trait Files: Send + Sync {
    /// Opens a file the app marks; `NO_SUCH_FILE` for any other id.
    fn open(&self, id: &str) -> Result<Box<dyn FileRead>, FileError>;
    fn info(&self, id: &str) -> Option<FileInfo>;
    fn create(&self) -> Result<Box<dyn FileWrite>, FileError>;
    /// One new file made of the app's files `parts` (distinct, in order), reading no byte
    /// into the guest. The file is [`NewFile`] with no segment bytes: it lists the parts'
    /// segments, which stay where they are.
    fn join(&self, _parts: &[String]) -> Result<NewFile, FileError> {
        Err(FileError::Failed(FILES_DISABLED.to_owned()))
    }
    /// Whether a call, view or timer may read the content of file `id` through `bytes.open`;
    /// `Unavailable` when that cannot be told now (a logged run is then aborted and retried).
    fn bytes_readable(&self, _id: &str) -> Result<bool, FileError> {
        Ok(true)
    }
    /// The ref of the byte body the call being run carried; none for any other run.
    fn body(&self) -> Option<String> {
        None
    }
    /// The refs the xcall delivered to this run carried; none for any other run.
    fn received(&self) -> Vec<String> {
        Vec::new()
    }
    /// Whether the app may send byte refs to `target` with an xcall (`xcall.send-with-bytes`): a
    /// soft error when it may not ([`XCALL_BYTES_REFUSED`] by default).
    fn may_send_to(&self, _target: &str) -> Result<(), String> {
        Err(XCALL_BYTES_REFUSED.to_owned())
    }
    /// Whether file `id` is scoped to one run, which no job may take as input.
    fn scoped(&self, _id: &str) -> bool {
        false
    }
}

/// The provider of a node that has no file store: nothing exists and nothing can be made.
pub struct NoFiles;

impl Files for NoFiles {
    fn open(&self, _id: &str) -> Result<Box<dyn FileRead>, FileError> {
        Err(FileError::Failed(NO_SUCH_FILE.to_owned()))
    }

    fn info(&self, _id: &str) -> Option<FileInfo> {
        None
    }

    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Err(FileError::Failed(FILES_DISABLED.to_owned()))
    }
}
