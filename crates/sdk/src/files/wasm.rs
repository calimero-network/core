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

/// The compute world has no `bytes` import: it opens its inputs through `files`.
#[cfg(calimero_compute)]
pub fn open(id: &str) -> Result<Reader, String> {
    files::open(id)
}

#[cfg(not(calimero_compute))]
pub fn open(id: &str) -> Result<Reader, String> {
    crate::bindings::calimero::app::bytes::open(id)
}

#[cfg(calimero_compute)]
pub fn stream(_parts: &[crate::files::StreamPart]) -> Result<(), String> {
    Err("a compute run answers no stream".to_owned())
}

#[cfg(not(calimero_compute))]
pub fn stream(parts: &[crate::files::StreamPart]) -> Result<(), String> {
    use crate::bindings::calimero::app::bytes;
    let parts: Vec<_> = parts
        .iter()
        .map(|p| bytes::StreamPart {
            id: p.file.id(),
            range: p.range.as_ref().map(|r| bytes::ByteRange {
                start: r.start,
                end: r.end,
            }),
        })
        .collect();
    bytes::answer_stream(&parts)
}

pub fn join(parts: &[String]) -> Result<String, String> {
    files::join(parts)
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

#[cfg(calimero_compute)]
pub fn received() -> Vec<String> {
    Vec::new()
}

#[cfg(not(calimero_compute))]
pub fn body() -> Option<String> {
    crate::bindings::calimero::app::bytes::body()
}

#[cfg(not(calimero_compute))]
pub fn received() -> Vec<String> {
    crate::bindings::calimero::app::bytes::received()
}
