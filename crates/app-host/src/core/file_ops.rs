//! `files.*`, `writer.*` and `reader.*`: handles, limits and the run's new files.
//!
//! A logged run creates sealed files and finishes them; only a compute run opens one and
//! reads its bytes. A provider's failure is the guest's soft error in a logged run, but
//! ends a compute run (and any run the node cannot serve now) `Unavailable`, so it is
//! retried rather than logged as the app's choice.
//! Spec: [Blobs](https://calimero-network.github.io/core/protocol/blobs/).

use std::collections::{BTreeMap, BTreeSet};

use super::HostCore;
use crate::files::{
    is_content_type, FileError, FileInfo, FileRead, FileWrite, Joined, NewFile, ReadError,
    StreamPart, BAD_CONTENT_TYPE, EGRESS_OFF, FILE_CORRUPT, FILE_FAILED, FILE_FINISHED,
    FILE_TOO_LARGE, FILE_TOO_MANY_NEW, FILE_TOO_MANY_OPEN, FILE_UNAVAILABLE, JOIN_DUPLICATE,
    JOIN_NO_PARTS, JOIN_TOO_MANY_PARTS, MAX_COMPUTE_FILE_BYTES, MAX_FILE_BYTES, MAX_JOIN_PARTS,
    MAX_NEW_FILES, MAX_OPEN_FILES, MAX_READ_CHUNK, MAX_RUN_FILE_BYTES, MAX_RUN_READ_BYTES,
    MAX_STREAM_PARTS, NO_SUCH_FILE, READ_TOO_LARGE, RUN_READ_TOO_MUCH, RUN_WROTE_TOO_MUCH,
    STREAM_BAD_RANGE, STREAM_NO_PARTS, STREAM_TOO_MANY_PARTS, STREAM_TWICE,
};
use crate::fuel::FUEL_HOST_CALL;
use crate::read_set::ReadSet;
use crate::types::{HostDenied, InvocationKind};

/// A file writer handed to the guest; the WIT `writer` resource maps onto it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WriterId(pub u32);

/// A file reader handed to the guest; the WIT `reader` resource maps onto it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReaderId(pub u32);

/// Where a writer's bytes go, and whether it still takes any.
enum Sink {
    /// Takes bytes until `finish`.
    Open(Box<dyn FileWrite>),
    /// Sealed; a further write answers `"file already finished"`.
    Finished,
    /// The provider failed a write or the finish; nothing more is accepted.
    Failed,
}

/// A writer the guest holds open.
struct Writer {
    sink: Sink,
    bytes: u64,
    /// What `files.create-typed` named.
    content_type: Option<String>,
}

struct Reader {
    source: Box<dyn FileRead>,
    /// The provider answered an empty read: the file ended and proved authentic.
    ended: bool,
    /// A provider failure met after some bytes were gathered; answered by the next read.
    failed: Option<ReadError>,
    /// What the provider returned beyond the last `max`, served first on the next read.
    pending: Vec<u8>,
}

/// What a run holds open and has done to files.
#[derive(Default)]
pub(crate) struct FileTable {
    readers: BTreeMap<u32, Reader>,
    writers: BTreeMap<u32, Writer>,
    next: u32,
    written: u64,
    created: Vec<NewFile>,
    /// The files among `created` made by `files.join`.
    joined: Vec<Joined>,
    /// What `bytes.open` readers returned so far.
    read: u64,
    /// The parts the view streams; none until it does.
    stream: Option<Vec<StreamPart>>,
    /// A logged run lost a file to node load: it ends as a timeout, not logged.
    unavailable: bool,
}

impl FileTable {
    pub(crate) fn unavailable(&self) -> bool {
        self.unavailable
    }

    pub(crate) fn take_stream(&mut self) -> Vec<StreamPart> {
        self.stream.take().unwrap_or_default()
    }

    pub(crate) fn into_outputs(self) -> (Vec<NewFile>, Vec<Joined>) {
        (self.created, self.joined)
    }

    fn open_count(&self) -> usize {
        self.readers.len() + self.writers.len()
    }

    fn next_id(&mut self) -> Result<u32, HostDenied> {
        let id = self.next;
        self.next = id
            .checked_add(1)
            .ok_or_else(|| HostDenied::new("file ids exhausted"))?;
        Ok(id)
    }
}

impl HostCore {
    /// Opens a writer. Logged writes only.
    pub fn files_create(&mut self) -> Result<Result<WriterId, String>, HostDenied> {
        self.create_writer("files.create", None)
    }

    /// Opens a writer whose file carries `content_type` (1 to 127 bytes of printable ASCII,
    /// else the soft [`BAD_CONTENT_TYPE`]). Logged writes and compute runs only.
    pub fn files_create_typed(
        &mut self,
        content_type: &str,
    ) -> Result<Result<WriterId, String>, HostDenied> {
        self.burn_bytes(content_type.len());
        self.may_write_files("files.create-typed")?;
        if !is_content_type(content_type) {
            return Ok(Err(BAD_CONTENT_TYPE.to_owned()));
        }
        self.create_writer("files.create-typed", Some(content_type.to_owned()))
    }

    fn create_writer(
        &mut self,
        what: &str,
        content_type: Option<String>,
    ) -> Result<Result<WriterId, String>, HostDenied> {
        self.may_write_files(what)?;
        if self.files.open_count() >= MAX_OPEN_FILES {
            return Ok(Err(FILE_TOO_MANY_OPEN.to_owned()));
        }
        self.begin_heavy_call()?;
        let sink = match self.provider.create() {
            Ok(sink) => sink,
            Err(error) => return self.file_error(error).map(Err),
        };
        let id = self.files.next_id()?;
        let _ = self.files.writers.insert(
            id,
            Writer {
                sink: Sink::Open(sink),
                bytes: 0,
                content_type,
            },
        );
        Ok(Ok(WriterId(id)))
    }

    /// Appends `bytes` to an open writer, within [`MAX_FILE_BYTES`](crate::MAX_FILE_BYTES)
    /// per file and the run's cap ([`MAX_RUN_FILE_BYTES`](crate::MAX_RUN_FILE_BYTES), or
    /// [`MAX_COMPUTE_FILE_BYTES`](crate::MAX_COMPUTE_FILE_BYTES) in a compute run). A refused
    /// or failed write leaves the writer failed, so no truncated file is ever sealed.
    pub fn writer_write(
        &mut self,
        id: WriterId,
        bytes: &[u8],
    ) -> Result<Result<(), String>, HostDenied> {
        self.burn_bytes(bytes.len());
        self.may_write_files("files.write")?;
        let len = bytes.len() as u64;
        let written = self.files.written;
        let compute = self.is_compute();
        let Some(writer) = self.files.writers.get_mut(&id.0) else {
            return Err(HostDenied::new("unknown writer"));
        };
        let sink = match &mut writer.sink {
            Sink::Open(sink) => sink,
            Sink::Finished => return Ok(Err(FILE_FINISHED.to_owned())),
            Sink::Failed => return Ok(Err(FILE_FAILED.to_owned())),
        };
        let run_limit = if compute {
            MAX_COMPUTE_FILE_BYTES
        } else {
            MAX_RUN_FILE_BYTES
        };
        let refused = if writer.bytes.saturating_add(len) > MAX_FILE_BYTES {
            Some(FILE_TOO_LARGE)
        } else if written.saturating_add(len) > run_limit {
            Some(RUN_WROTE_TOO_MUCH)
        } else {
            None
        };
        if let Some(reason) = refused {
            // A file missing bytes must not be sealable.
            writer.sink = Sink::Failed;
            return Ok(Err(reason.to_owned()));
        }
        if let Err(error) = sink.write(bytes) {
            if matches!(error, FileError::Failed(_)) {
                writer.sink = Sink::Failed;
            }
            return self.file_error(error).map(Err);
        }
        writer.bytes += len;
        self.files.written += len;
        Ok(Ok(()))
    }

    /// Seals the file and returns its id; the file reaches the outcome only if the run ends `Ok`.
    pub fn writer_finish(&mut self, id: WriterId) -> Result<Result<String, String>, HostDenied> {
        self.may_write_files("files.finish")?;
        if self.files.created.len() >= MAX_NEW_FILES {
            return Ok(Err(FILE_TOO_MANY_NEW.to_owned()));
        }
        let compute = self.is_compute();
        let Some(writer) = self.files.writers.get_mut(&id.0) else {
            return Err(HostDenied::new("unknown writer"));
        };
        let sink = match std::mem::replace(&mut writer.sink, Sink::Finished) {
            Sink::Open(sink) => sink,
            Sink::Finished => return Ok(Err(FILE_FINISHED.to_owned())),
            Sink::Failed => {
                writer.sink = Sink::Failed;
                return Ok(Err(FILE_FAILED.to_owned()));
            }
        };
        let content_type = writer.content_type.take();
        match sink.finish() {
            Ok(mut file) => {
                file.content_type = content_type;
                let id = file.id.clone();
                // A file is named by its content: one this run made already, or (outside a
                // compute run, whose outputs are each reported) one the app holds, is that file.
                let known = self.files.created.iter().any(|f| f.id == id)
                    || (!compute && self.provider.info(&id).is_some());
                if !known {
                    self.files.created.push(file);
                }
                Ok(Ok(id))
            }
            Err(error) => {
                if matches!(error, FileError::Failed(_)) {
                    writer.sink = Sink::Failed;
                }
                self.file_error(error).map(Err)
            }
        }
    }

    /// Makes one file of the app's files `parts`, in order, without reading a byte into the guest;
    /// they are consumed by the entry that commits it. Logged writes only.
    pub fn files_join(&mut self, parts: &[String]) -> Result<Result<String, String>, HostDenied> {
        self.burn_bytes(parts.iter().map(String::len).sum());
        if !self.is_logged_write() {
            return Err(self.denied("files.join"));
        }
        if parts.is_empty() {
            return Ok(Err(JOIN_NO_PARTS.to_owned()));
        }
        if parts.len() > MAX_JOIN_PARTS {
            return Ok(Err(JOIN_TOO_MANY_PARTS.to_owned()));
        }
        if self.files.created.len() >= MAX_NEW_FILES {
            return Ok(Err(FILE_TOO_MANY_NEW.to_owned()));
        }
        if parts.iter().collect::<BTreeSet<_>>().len() != parts.len() {
            return Ok(Err(JOIN_DUPLICATE.to_owned()));
        }
        let consumed = |id: &String| self.files.joined.iter().any(|j| j.parts.contains(id));
        let mut total = 0u64;
        for id in parts {
            let held = (!consumed(id) && !self.provider.scoped(id))
                .then(|| self.provider.info(id))
                .flatten();
            let Some(info) = held else {
                return Ok(Err(NO_SUCH_FILE.to_owned()));
            };
            total = total.saturating_add(info.size);
        }
        if total > MAX_FILE_BYTES {
            return Ok(Err(FILE_TOO_LARGE.to_owned()));
        }
        // The node hashes the whole content once to name the file, as a read would.
        self.burn_bytes(usize::try_from(total).unwrap_or(usize::MAX));
        self.begin_heavy_call()?;
        let file = match self.provider.join(parts) {
            Ok(file) => file,
            Err(error) => return self.file_error(error).map(Err),
        };
        let id = file.id.clone();
        self.files.created.push(file);
        self.files.joined.push(Joined {
            id: id.clone(),
            parts: parts.to_vec(),
        });
        Ok(Ok(id))
    }

    /// Drops a writer (the WIT resource's destructor); an unfinished one leaves no file.
    pub fn writer_close(&mut self, id: WriterId) {
        // A resource's drop is not wrapped by the engine: its base is owed here.
        self.burn(FUEL_HOST_CALL);
        let _ = self.files.writers.remove(&id.0);
    }

    /// Opens a file the app marks. A compute run only.
    pub fn files_open(&mut self, id: &str) -> Result<Result<ReaderId, String>, HostDenied> {
        self.burn_bytes(id.len());
        self.may_read_files("files.open", Some(id))?;
        if !self.is_compute() {
            return Err(HostDenied::new(
                "files.open: a sealed file is readable only inside a compute run",
            ));
        }
        self.open_reader(id)
    }

    /// Opens a file the app holds, in a call, a view or a timer.
    pub fn bytes_open(&mut self, id: &str) -> Result<Result<ReaderId, String>, HostDenied> {
        self.burn_bytes(id.len());
        if !matches!(
            self.inv.kind,
            InvocationKind::Call | InvocationKind::View | InvocationKind::Timer
        ) {
            return Err(self.denied("bytes.open"));
        }
        self.begin_heavy_call()?;
        match self.provider.bytes_readable(id) {
            Ok(true) => self.open_reader(id),
            Ok(false) => Ok(Err(EGRESS_OFF.to_owned())),
            Err(_) if self.is_logged_write() => Err(self.unavailable()),
            Err(_) => Ok(Err(FILE_UNAVAILABLE.to_owned())),
        }
    }

    /// Answers the view with the concatenation of `parts` instead of a value, for the node to
    /// send. Views only, once, and every ref must be a file the app holds.
    pub fn bytes_stream(&mut self, parts: &[StreamPart]) -> Result<Result<(), String>, HostDenied> {
        self.burn_bytes(parts.iter().map(|p| p.id.len()).sum());
        if self.inv.kind != InvocationKind::View {
            return Err(self.denied("bytes.stream"));
        }
        if self.files.stream.is_some() {
            return Ok(Err(STREAM_TWICE.to_owned()));
        }
        if parts.is_empty() {
            return Ok(Err(STREAM_NO_PARTS.to_owned()));
        }
        if parts.len() > MAX_STREAM_PARTS {
            return Ok(Err(STREAM_TOO_MANY_PARTS.to_owned()));
        }
        let mut total = 0u64;
        for part in parts {
            let Some(info) = self.provider.info(&part.id) else {
                return Ok(Err(NO_SUCH_FILE.to_owned()));
            };
            let (start, end) = part.range.unwrap_or((0, info.size));
            let len = end
                .checked_sub(start)
                .filter(|len| *len > 0 && end <= info.size);
            let Some(len) = len else {
                return Ok(Err(STREAM_BAD_RANGE.to_owned()));
            };
            let Some(sum) = total.checked_add(len) else {
                return Ok(Err(STREAM_BAD_RANGE.to_owned()));
            };
            total = sum;
        }
        self.note(ReadSet::blobs);
        self.files.stream = Some(parts.to_vec());
        Ok(Ok(()))
    }

    fn open_reader(&mut self, id: &str) -> Result<Result<ReaderId, String>, HostDenied> {
        if self.files.open_count() >= MAX_OPEN_FILES {
            return Ok(Err(FILE_TOO_MANY_OPEN.to_owned()));
        }
        self.begin_heavy_call()?;
        let source = match self.provider.open(id) {
            Ok(source) => source,
            Err(error) => return self.file_error(error).map(Err),
        };
        let id = self.files.next_id()?;
        let _ = self.files.readers.insert(
            id,
            Reader {
                source,
                ended: false,
                failed: None,
                pending: Vec::new(),
            },
        );
        Ok(Ok(ReaderId(id)))
    }

    /// `max` bytes (clamped to `1..=MAX_READ_CHUNK`) or what is left of the file, however the
    /// provider chunks it; an empty vector is always the end of the file.
    pub fn reader_read(
        &mut self,
        id: ReaderId,
        max: u32,
    ) -> Result<Result<Vec<u8>, String>, HostDenied> {
        self.may_read_files("files.read", None)?;
        let compute = self.is_compute();
        let logged = self.is_logged_write();
        if !self.files.readers.contains_key(&id.0) {
            return Err(HostDenied::new("unknown reader"));
        }
        if !compute {
            if max > MAX_READ_CHUNK {
                return Ok(Err(READ_TOO_LARGE.to_owned()));
            }
            if self.files.read.saturating_add(u64::from(max.max(1))) > MAX_RUN_READ_BYTES {
                return Ok(Err(RUN_READ_TOO_MUCH.to_owned()));
            }
        }
        let max = max.clamp(1, MAX_READ_CHUNK) as usize;
        let mut out = {
            let Some(reader) = self.files.readers.get_mut(&id.0) else {
                return Err(HostDenied::new("unknown reader"));
            };
            let take = max.min(reader.pending.len());
            let rest = reader.pending.split_off(take);
            std::mem::replace(&mut reader.pending, rest)
        };
        loop {
            let Some(reader) = self.files.readers.get(&id.0) else {
                return Err(HostDenied::new("unknown reader"));
            };
            if out.len() >= max || reader.ended {
                break;
            }
            if !compute && !self.charge_load(id) {
                return Ok(Err(RUN_READ_TOO_MUCH.to_owned()));
            }
            let Some(reader) = self.files.readers.get_mut(&id.0) else {
                return Err(HostDenied::new("unknown reader"));
            };
            let failure = match reader.failed.take() {
                Some(failure) => failure,
                None => match reader.source.read(max - out.len()) {
                    Ok(mut chunk) => {
                        if chunk.is_empty() {
                            reader.ended = true;
                        }
                        let room = max - out.len();
                        if chunk.len() > room {
                            reader.pending = chunk.split_off(room);
                        }
                        out.append(&mut chunk);
                        continue;
                    }
                    Err(failure) => failure,
                },
            };
            if !out.is_empty() {
                reader.failed = Some(failure);
                break;
            }
            return match failure {
                ReadError::Failed(_) | ReadError::Unavailable if compute || logged => {
                    Err(self.unavailable())
                }
                ReadError::Unavailable => Ok(Err(FILE_UNAVAILABLE.to_owned())),
                ReadError::Failed(reason) => Ok(Err(reason)),
                ReadError::Corrupt => Err(HostDenied::new(FILE_CORRUPT)),
            };
        }
        self.burn_bytes(out.len());
        Ok(Ok(out))
    }

    /// Charges the segment the reader's next read loads, before it is fetched, to the run's read
    /// budget and fuel; false when it would pass the budget.
    fn charge_load(&mut self, id: ReaderId) -> bool {
        let Some(reader) = self.files.readers.get(&id.0) else {
            return true;
        };
        let load = reader.source.next_load();
        let read = self.files.read.saturating_add(load);
        if read > MAX_RUN_READ_BYTES {
            return false;
        }
        self.files.read = read;
        self.burn_bytes(usize::try_from(load).unwrap_or(usize::MAX));
        true
    }

    /// Drops a reader (the WIT resource's destructor).
    pub fn reader_close(&mut self, id: ReaderId) {
        // A resource's drop is not wrapped by the engine: its base is owed here.
        self.burn(FUEL_HOST_CALL);
        let _ = self.files.readers.remove(&id.0);
    }

    pub fn files_info(&self, id: &str) -> Result<Option<FileInfo>, HostDenied> {
        self.note(ReadSet::blobs);
        self.burn_bytes(id.len());
        self.may_read_files("files.info", Some(id))?;
        Ok(self.file_info(id))
    }

    /// The ref of the byte body of the call being run; none in every other kind of run.
    pub fn bytes_body(&self) -> Option<String> {
        (self.inv.kind == InvocationKind::Call)
            .then(|| self.provider.body())
            .flatten()
    }

    /// The refs an xcall or a job's delivery carried to the run, as the host reports them; none
    /// in any other run.
    pub fn bytes_received(&self) -> Vec<String> {
        let job_delivery = self.inv.kind == InvocationKind::Call
            && (self.abi.methods.get(&self.inv.method)).is_some_and(|m| m.job_delivery);
        if self.inv.kind == InvocationKind::XcallDeliver || job_delivery {
            self.provider.received()
        } else {
            Vec::new()
        }
    }

    /// A file's metadata: one the provider holds or this run finished.
    pub(super) fn file_info(&self, id: &str) -> Option<FileInfo> {
        match self.files.created.iter().find(|f| f.id == id) {
            Some(f) => Some(FileInfo {
                size: f.size,
                sha256: f.sha256.clone(),
                content_type: f.content_type.clone().unwrap_or_default(),
            }),
            None => self.provider.info(id),
        }
    }

    /// What a provider's [`FileError`] becomes: the provider's reason as the guest's soft
    /// error in a logged run; in a compute run, or when the node cannot serve the bytes
    /// now, the run ends `Unavailable` ([`Self::unavailable`]).
    fn file_error(&mut self, error: FileError) -> Result<String, HostDenied> {
        match error {
            FileError::Failed(reason) if !self.is_compute() => Ok(reason),
            FileError::Failed(_) | FileError::Unavailable => Err(self.unavailable()),
        }
    }

    /// The run could not be served: it ends `Unavailable` and is retried, never the app's fault.
    fn unavailable(&mut self) -> HostDenied {
        self.files.unavailable = true;
        HostDenied::new(FILE_UNAVAILABLE)
    }

    fn may_write_files(&self, what: &str) -> Result<(), HostDenied> {
        if !self.is_logged_write() && !self.is_compute() {
            return Err(self.denied(what));
        }
        Ok(())
    }

    /// Every kind but migrate may ask a file's info; a compute run only the files it was given.
    /// `id` is none for a read, which works on a handle that was already checked at `open`.
    fn may_read_files(&self, what: &str, id: Option<&str>) -> Result<(), HostDenied> {
        if self.inv.kind == InvocationKind::Migrate {
            return Err(self.denied(what));
        }
        if let Some(run) = &self.inv.compute {
            if id.is_some_and(|id| !run.inputs.iter().any(|input| input == id)) {
                return Err(HostDenied::new(format!("{what}: not an input of this run")));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
