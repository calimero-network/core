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
/// Compute outputs one logged run may publish; the node holds their plaintext in memory.
pub const MAX_PUBLISHED_PER_RUN: usize = 16;
/// Plaintext bytes one logged run may publish across all its outputs (held in memory like new files).
pub const MAX_PUBLISHED_BYTES: u64 = 64 * 1024 * 1024;
/// The longest export grant a run may hand out, in seconds (ten minutes).
pub const MAX_EXPORT_GRANT_SECS: u32 = 600;
/// The longest content type a file carries, as a plain blob's (printable ASCII).
pub const MAX_CONTENT_TYPE_BYTES: usize = 127;
/// Public requests and makings private one logged run may record together.
pub const MAX_PUBLIC_CHANGES_PER_RUN: usize = 16;
/// Bytes one call, view or timer may read through `bytes.open`.
pub const MAX_RUN_READ_BYTES: u64 = 64 * 1024 * 1024;
/// Parts one streamed answer may name.
pub const MAX_STREAM_PARTS: usize = 1_024;

/// The soft errors of the `files` interface (the WIT `result<_, string>`), fixed so every
/// engine and SDK returns and matches the same strings.
pub const NO_SUCH_FILE: &str = "no such file";
pub const FILES_DISABLED: &str = "files are not enabled";
pub const FILE_TOO_MANY_OPEN: &str = "too many open files";
pub const FILE_TOO_LARGE: &str = "file too large";
pub const RUN_WROTE_TOO_MUCH: &str = "run wrote too much";
pub const RUN_PUBLISHED_TOO_MUCH: &str = "run published too much";
pub const FILE_FINISHED: &str = "file already finished";
pub const FILE_FAILED: &str = "file write failed";
pub const FILE_TOO_MANY_NEW: &str = "too many new files";
/// `runs.publish` of an id that is no output of one of this app's done runs.
pub const NOT_A_RUN_OUTPUT: &str = "NOT_A_RUN_OUTPUT";
/// The bytes of a file cannot be had now (a view's soft error; a logged run is aborted).
pub const FILE_UNAVAILABLE: &str = "file bytes are not available";
/// The reason of the trap a corrupt or truncated file ends the run with; never a soft error.
pub const FILE_CORRUPT: &str = "file failed its integrity check";
/// `runs.grant-export` with a TTL outside 1 to [`MAX_EXPORT_GRANT_SECS`].
pub const GRANT_TTL: &str = "an export grant lasts 1 to 600 seconds";
/// `runs.grant-export` in a run whose caller is no person or API key (a timer, `init`, another app).
pub const GRANT_NO_HOLDER: &str = "an export grant is for a person or an API key";
/// `runs.grant-export` by a release whose manifest does not declare `files.grants = export`.
pub const GRANTS_NOT_DECLARED: &str = "the release does not declare files.grants";
/// `runs.request-public` by a release whose manifest does not declare `files.grants` `public`.
pub const PUBLIC_NOT_DECLARED: &str = "the release does not declare public files";
/// `runs.make-private` where the cluster does not serve public files yet.
pub const PUBLIC_DISABLED: &str = "public files are not enabled";
/// More than [`MAX_PUBLIC_CHANGES_PER_RUN`] public requests and makings private in one run.
pub const PUBLIC_TOO_MANY: &str = "too many public changes";
/// A read of more than [`MAX_READ_CHUNK`] bytes in a call, view or timer.
pub const READ_TOO_LARGE: &str = "read too large";
/// A read that would take a call, view or timer past [`MAX_RUN_READ_BYTES`].
pub const RUN_READ_TOO_MUCH: &str = "run read too much";
/// `bytes.open` where the app's bytes egress is not declared and switched on.
pub const EGRESS_OFF: &str = "EGRESS_OFF";
pub const STREAM_NO_PARTS: &str = "a stream needs at least one part";
pub const STREAM_TOO_MANY_PARTS: &str = "too many stream parts";
pub const STREAM_BAD_RANGE: &str = "a stream range is empty, inverted or past the file";
pub const STREAM_TWICE: &str = "a view streams once";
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

/// A file a logged run asked to make public (`runs.request-public`) or made private
/// (`runs.make-private`), in the order the run asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicChange {
    pub id: String,
    /// `true` for a request, `false` for making it private.
    pub public: bool,
}

/// A compute output a logged run published: the plaintext, to be stored as a plain blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedFile {
    /// The sealed output it comes from.
    pub source: String,
    /// The plain blob's id: the hex SHA-256 of the plaintext.
    pub id: String,
    pub size: u64,
    pub bytes: Vec<u8>,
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
    /// The account that uploaded the file `id`; none for a file a run made or an unknown id.
    fn uploader(&self, _id: &str) -> Option<String> {
        None
    }
    /// Whether a call, view or timer may read file content through `bytes.open`; `Unavailable`
    /// when that cannot be told now (a logged run is then aborted and retried).
    fn bytes_readable(&self) -> Result<bool, FileError> {
        Ok(true)
    }
    /// The ref of the byte body the call being run carried; none for any other run.
    fn body(&self) -> Option<String> {
        None
    }
    /// The plaintext of `id` if it is an output of one of this app's done compute runs,
    /// else `NOT_A_RUN_OUTPUT`.
    fn publish(&self, _id: &str) -> Result<PublishedFile, FileError> {
        Err(FileError::Failed(NOT_A_RUN_OUTPUT.to_owned()))
    }
    /// A grant for `holder` (`account:<id>` or `key:<id>`) to export the file `id`, which
    /// the provider holds, for `ttl_secs`; a soft error when the release grants no exports.
    fn grant_export(&self, _id: &str, _holder: &str, _ttl_secs: u32) -> Result<String, String> {
        Err(GRANTS_NOT_DECLARED.to_owned())
    }
    /// Whether the running release declares `files.grants` `public` where the cluster serves
    /// public files: only then may a run ask that a file be made public.
    fn declares_public(&self) -> bool {
        false
    }
    /// Whether the cluster serves public files: only then may a run make a file private.
    fn public_enabled(&self) -> bool {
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
