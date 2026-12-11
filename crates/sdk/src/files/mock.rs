//! A thread-local in-memory file store, for tests on the host target. A finished file is
//! visible at once: the host shows it only after the run commits, and has soft errors the
//! host core owns, which the guest-facing SDK does not depend on; `testing::TestApp` has them.

use std::cell::RefCell;
use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::files::FileInfo;

const NO_SUCH_FILE: &str = "no such file";

thread_local! {
    static FILES: RefCell<BTreeMap<String, Vec<u8>>> = const { RefCell::new(BTreeMap::new()) };
    static WRITE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many `write` calls reached the store on this thread: what a guest pays per host call.
#[cfg(test)]
pub fn write_calls() -> usize {
    WRITE_CALLS.with(std::cell::Cell::get)
}

pub struct Writer(Vec<u8>);

pub struct Reader {
    bytes: Vec<u8>,
    at: usize,
}

pub fn create() -> Result<Writer, String> {
    Ok(Writer(Vec::new()))
}

pub fn create_typed(_content_type: &str) -> Result<Writer, String> {
    create()
}

pub fn open(id: &str) -> Result<Reader, String> {
    let bytes = FILES.with(|f| f.borrow().get(id).cloned());
    bytes
        .map(|bytes| Reader { bytes, at: 0 })
        .ok_or_else(|| NO_SUCH_FILE.to_owned())
}

/// Concatenates the parts into one file and drops them, as a committed join does.
pub fn join(parts: &[String]) -> Result<String, String> {
    let distinct: std::collections::BTreeSet<_> = parts.iter().collect();
    if parts.is_empty() || distinct.len() != parts.len() {
        return Err("a join needs distinct parts".to_owned());
    }
    FILES.with(|f| {
        let mut files = f.borrow_mut();
        let mut all = Vec::new();
        for id in parts {
            all.extend_from_slice(files.get(id).ok_or_else(|| NO_SUCH_FILE.to_owned())?);
        }
        let id = hex::encode(Sha256::digest(&all));
        for part in parts {
            let _gone = files.remove(part);
        }
        let _made = files.insert(id.clone(), all);
        Ok(id)
    })
}

pub fn stream(_parts: &[crate::files::StreamPart]) -> Result<(), String> {
    Ok(())
}

pub fn body() -> Option<String> {
    None
}

pub fn received() -> Vec<String> {
    Vec::new()
}

pub fn info(id: &str) -> Option<FileInfo> {
    FILES.with(|f| {
        f.borrow().get(id).map(|bytes| FileInfo {
            size: bytes.len() as u64,
            sha256: Sha256::digest(bytes).to_vec(),
            content_type: String::new(),
        })
    })
}

impl Writer {
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        WRITE_CALLS.with(|c| c.set(c.get() + 1));
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    pub fn finish(self) -> Result<String, String> {
        let id = hex::encode(Sha256::digest(&self.0));
        FILES.with(|f| f.borrow_mut().insert(id.clone(), self.0));
        Ok(id)
    }
}

impl Reader {
    pub fn read(&mut self, max: u32) -> Result<Vec<u8>, String> {
        let end = self
            .at
            .saturating_add(max.max(1) as usize)
            .min(self.bytes.len());
        let chunk = self.bytes[self.at..end].to_vec();
        self.at = end;
        Ok(chunk)
    }
}
