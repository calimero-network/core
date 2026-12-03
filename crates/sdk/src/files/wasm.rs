//! The guest side of `files`: calls through the `calimero:app/files` import.

use crate::bindings::calimero::app::files;
use crate::files::FileInfo;

pub use files::{Reader, Writer};

pub fn create() -> Result<Writer, String> {
    files::create()
}

pub fn create_typed(content_type: &str) -> Result<Writer, String> {
    files::create_typed(content_type)
}

pub fn open(id: &str) -> Result<Reader, String> {
    files::open(id)
}

pub fn info(id: &str) -> Option<FileInfo> {
    files::info(id).map(|i| FileInfo {
        size: i.size,
        sha256: i.sha256,
        content_type: i.mime,
    })
}

/// The compute world has no `bytes` import: a compute run has no body.
#[cfg(calimero_compute)]
pub fn body() -> Option<String> {
    None
}

#[cfg(not(calimero_compute))]
pub fn body() -> Option<String> {
    crate::bindings::calimero::app::bytes::body()
}
