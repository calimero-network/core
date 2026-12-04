//! An in-memory file store for tests: ids are the hex SHA-256 of the bytes, and a file is one
//! segment.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};

use super::{
    FileError, FileInfo, FileRead, FileWrite, Files, NewFile, NewSegment, PublishedFile, ReadError,
    GRANTS_NOT_DECLARED, NOT_A_RUN_OUTPUT, NO_SUCH_FILE, XCALL_BYTES_REFUSED,
};

/// Shared by every clone, so a test keeps a handle while the host core holds another.
#[derive(Clone, Default)]
pub struct MemoryFiles(Arc<Mutex<Store>>);

/// What a [`MemoryFiles`] holds.
#[derive(Default)]
struct Store {
    /// Plaintext by id.
    files: BTreeMap<String, Vec<u8>>,
    /// Ids that are outputs of a done compute run: what `publish` accepts.
    outputs: BTreeSet<String>,
    /// The account that uploaded each uploaded file.
    uploaders: BTreeMap<String, String>,
    /// The content type of each file a run made with one.
    content_types: BTreeMap<String, String>,
    /// The release declares `files.grants = export`.
    grants_exports: bool,
    /// The file the call's request body made.
    body: Option<String>,
    /// The app's bytes egress is off.
    egress_off: bool,
    /// The refs an xcall delivered to the run.
    received: Vec<String>,
    /// The targets the app may send byte refs to.
    send_to: BTreeSet<String>,
}

impl MemoryFiles {
    /// Stores `bytes` and returns the id.
    pub fn insert(&self, bytes: &[u8]) -> String {
        let id = hex::encode(Sha256::digest(bytes));
        let _ = self.store().files.insert(id.clone(), bytes.to_vec());
        id
    }

    /// [`Self::insert`] as a file `uploader` uploaded.
    pub fn insert_by(&self, bytes: &[u8], uploader: &str) -> String {
        let id = self.insert(bytes);
        let _ = self
            .store()
            .uploaders
            .insert(id.clone(), uploader.to_owned());
        id
    }

    /// Stores `bytes` as the byte body of the call: `body` answers its id.
    pub fn insert_body(&self, bytes: &[u8]) -> String {
        let id = self.insert(bytes);
        self.set_body(Some(&id));
        id
    }

    /// Makes `body` answer `id`, or nothing, from now on.
    pub fn set_body(&self, id: Option<&str>) {
        self.store().body = id.map(str::to_owned);
    }

    /// Drops the file `id`, as the node's collection does one nothing refers to.
    pub fn remove(&self, id: &str) {
        let mut store = self.store();
        let _ = store.files.remove(id);
        let _ = store.uploaders.remove(id);
    }

    /// Plays an app whose bytes egress is off (`false`): `bytes_readable` answers no. On by default.
    pub fn set_egress(&self, on: bool) {
        self.store().egress_off = !on;
    }

    /// Whether the app's bytes egress is on.
    #[must_use]
    pub fn egress_on(&self) -> bool {
        !self.store().egress_off
    }

    /// Stores `bytes` as a ref an xcall delivered to the run: `received` lists its id.
    pub fn insert_received(&self, bytes: &[u8]) -> String {
        let id = self.insert(bytes);
        self.store().received.push(id.clone());
        id
    }

    /// Lets the app send byte refs to `target` with `xcall.send-with-bytes`.
    pub fn send_to(&self, target: &str) {
        let _ = self.store().send_to.insert(target.to_owned());
    }

    /// Makes `id` an output of a done run: the only kind of file `publish` accepts.
    pub fn mark_output(&self, id: &str) {
        let _ = self.store().outputs.insert(id.to_owned());
    }

    /// Plays a release that declares `files.grants = export`: `grant_export` then answers
    /// `grant.<holder>.<id>.<ttl>` instead of refusing.
    pub fn grant_exports(&self) {
        self.store().grants_exports = true;
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<Vec<u8>> {
        self.store().files.get(id).cloned()
    }

    /// What the node does with an applied entry: keeps the new files.
    pub fn apply(&self, new_files: &[NewFile]) {
        let mut store = self.store();
        for file in new_files {
            let joined = file.segments.iter().flat_map(|s| s.bytes.clone()).collect();
            if store.files.insert(file.id.clone(), joined).is_none() {
                if let Some(content_type) = &file.content_type {
                    let _ = store
                        .content_types
                        .insert(file.id.clone(), content_type.clone());
                }
            }
        }
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Files for MemoryFiles {
    fn open(&self, id: &str) -> Result<Box<dyn FileRead>, FileError> {
        let bytes = self
            .get(id)
            .ok_or_else(|| FileError::Failed(NO_SUCH_FILE.to_owned()))?;
        Ok(Box::new(Reader { bytes, at: 0 }))
    }

    fn info(&self, id: &str) -> Option<FileInfo> {
        let store = self.store();
        let bytes = store.files.get(id)?;
        Some(FileInfo {
            size: bytes.len() as u64,
            sha256: Sha256::digest(bytes).to_vec(),
            content_type: store.content_types.get(id).cloned().unwrap_or_default(),
        })
    }

    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Ok(Box::new(Writer(Vec::new())))
    }

    fn uploader(&self, id: &str) -> Option<String> {
        self.store().uploaders.get(id).cloned()
    }

    fn publish(&self, id: &str) -> Result<PublishedFile, FileError> {
        let store = self.store();
        let bytes = store
            .files
            .get(id)
            .filter(|_| store.outputs.contains(id))
            .ok_or_else(|| FileError::Failed(NOT_A_RUN_OUTPUT.to_owned()))?;
        Ok(PublishedFile {
            source: id.to_owned(),
            id: hex::encode(Sha256::digest(bytes)),
            size: bytes.len() as u64,
            bytes: bytes.clone(),
        })
    }

    fn bytes_readable(&self, _id: &str) -> Result<bool, FileError> {
        Ok(self.egress_on())
    }

    fn body(&self) -> Option<String> {
        self.store().body.clone()
    }

    fn received(&self) -> Vec<String> {
        self.store().received.clone()
    }

    fn may_send_to(&self, target: &str) -> Result<(), String> {
        if self.store().send_to.contains(target) {
            Ok(())
        } else {
            Err(XCALL_BYTES_REFUSED.to_owned())
        }
    }

    fn grant_export(&self, id: &str, holder: &str, ttl_secs: u32) -> Result<String, String> {
        if !self.store().grants_exports {
            return Err(GRANTS_NOT_DECLARED.to_owned());
        }
        Ok(format!("grant.{holder}.{id}.{ttl_secs}"))
    }
}

/// Reads a file front to back, `max` bytes at a time.
struct Reader {
    bytes: Vec<u8>,
    at: usize,
}

impl FileRead for Reader {
    fn read(&mut self, max: usize) -> Result<Vec<u8>, ReadError> {
        let end = self.at.saturating_add(max).min(self.bytes.len());
        let chunk = self.bytes[self.at..end].to_vec();
        self.at = end;
        Ok(chunk)
    }

    fn next_load(&self) -> u64 {
        if self.at == 0 {
            self.bytes.len() as u64
        } else {
            0
        }
    }
}

/// Collects a file's bytes and names it by their SHA-256 when it finishes.
struct Writer(Vec<u8>);

impl FileWrite for Writer {
    fn write(&mut self, bytes: &[u8]) -> Result<(), FileError> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<NewFile, FileError> {
        let hash: [u8; 32] = Sha256::digest(&self.0).into();
        Ok(NewFile {
            id: hex::encode(hash),
            size: self.0.len() as u64,
            sha256: hash.to_vec(),
            segments: vec![NewSegment {
                hash,
                bytes: self.0,
            }],
            content_type: None,
        })
    }
}
