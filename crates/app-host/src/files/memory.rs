//! An in-memory file store for tests: ids are the hex SHA-256 of the bytes, and a file is one
//! segment.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sha2::{Digest, Sha256};

use super::{
    FileError, FileInfo, FileRead, FileWrite, Files, NewFile, NewSegment, PublishedFile, ReadError,
    GRANTS_NOT_DECLARED, NOT_A_RUN_OUTPUT, NO_SUCH_FILE,
};

/// Shared by every clone, so a test keeps a handle while the host core holds another.
#[derive(Clone, Default)]
pub struct MemoryFiles(
    Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    Arc<Mutex<BTreeSet<String>>>,
    Arc<Mutex<BTreeMap<String, String>>>,
    Arc<AtomicBool>,
    Arc<AtomicBool>,
    Arc<Mutex<BTreeMap<String, String>>>,
    Arc<Mutex<Option<String>>>,
);

impl MemoryFiles {
    /// Stores `bytes` and returns the id.
    pub fn insert(&self, bytes: &[u8]) -> String {
        let id = hex::encode(Sha256::digest(bytes));
        let _ = self.lock().insert(id.clone(), bytes.to_vec());
        id
    }

    /// [`Self::insert`] as a file `uploader` uploaded.
    pub fn insert_by(&self, bytes: &[u8], uploader: &str) -> String {
        let id = self.insert(bytes);
        let _prev = self
            .2
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.clone(), uploader.to_owned());
        id
    }

    /// Stores `bytes` as the byte body of the call: `body` answers its id.
    pub fn insert_body(&self, bytes: &[u8]) -> String {
        let id = self.insert(bytes);
        *self.6.lock().unwrap_or_else(PoisonError::into_inner) = Some(id.clone());
        id
    }

    /// Makes `id` an output of a done run: the only kind of file `publish` accepts.
    pub fn mark_output(&self, id: &str) {
        let _ = self
            .1
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned());
    }

    /// Plays a release that declares `files.grants = export`: `grant_export` then answers
    /// `grant.<holder>.<id>.<ttl>` instead of refusing.
    pub fn grant_exports(&self) {
        self.3.store(true, Ordering::Relaxed);
    }

    /// Plays a release that declares `files.grants` `public` on a cluster that serves public
    /// files: `runs.request-public` and `runs.make-private` then record instead of refusing.
    pub fn declare_public(&self) {
        self.4.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<Vec<u8>> {
        self.lock().get(id).cloned()
    }

    /// What the node does with an applied entry: keeps the new files.
    pub fn apply(&self, new_files: &[NewFile]) {
        let mut files = self.lock();
        let mut types = self.5.lock().unwrap_or_else(PoisonError::into_inner);
        for file in new_files {
            let joined = file.segments.iter().flat_map(|s| s.bytes.clone()).collect();
            if files.insert(file.id.clone(), joined).is_none() {
                if let Some(content_type) = &file.content_type {
                    let _ = types.insert(file.id.clone(), content_type.clone());
                }
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Vec<u8>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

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

struct Writer(Vec<u8>);

impl FileWrite for Writer {
    fn write(&mut self, bytes: &[u8]) -> Result<(), FileError> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<NewFile, FileError> {
        let sha256 = Sha256::digest(&self.0).to_vec();
        Ok(NewFile {
            id: hex::encode(&sha256),
            size: self.0.len() as u64,
            segments: vec![NewSegment {
                hash: Sha256::digest(&self.0).into(),
                bytes: self.0,
            }],
            sha256,
            content_type: None,
        })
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
        let bytes = self.get(id)?;
        let content_type = (self.5.lock().unwrap_or_else(PoisonError::into_inner))
            .get(id)
            .cloned()
            .unwrap_or_default();
        Some(FileInfo {
            size: bytes.len() as u64,
            sha256: Sha256::digest(&bytes).to_vec(),
            content_type,
        })
    }

    fn create(&self) -> Result<Box<dyn FileWrite>, FileError> {
        Ok(Box::new(Writer(Vec::new())))
    }

    fn declares_public(&self) -> bool {
        self.4.load(Ordering::Relaxed)
    }

    fn public_enabled(&self) -> bool {
        self.4.load(Ordering::Relaxed)
    }

    fn uploader(&self, id: &str) -> Option<String> {
        self.2
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    fn body(&self) -> Option<String> {
        self.6
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn grant_export(&self, id: &str, holder: &str, ttl_secs: u32) -> Result<String, String> {
        if !self.3.load(Ordering::Relaxed) {
            return Err(GRANTS_NOT_DECLARED.to_owned());
        }
        Ok(format!("grant.{holder}.{id}.{ttl_secs}"))
    }

    fn publish(&self, id: &str) -> Result<PublishedFile, FileError> {
        let is_output = self
            .1
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(id);
        let bytes = self
            .get(id)
            .filter(|_| is_output)
            .ok_or_else(|| FileError::Failed(NOT_A_RUN_OUTPUT.to_owned()))?;
        Ok(PublishedFile {
            source: id.to_owned(),
            id: hex::encode(Sha256::digest(&bytes)),
            size: bytes.len() as u64,
            bytes,
        })
    }
}
