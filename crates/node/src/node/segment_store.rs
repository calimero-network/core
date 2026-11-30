//! Where this node keeps the segments of sealed files.
//!
//! Spec: [Records and segments](https://calimero-network.github.io/core/protocol/blobs/#records-and-segments)
//!
//! Every write, read, listing and delete of a segment goes through [`SegmentStore`]
//! ([`Node::segment_store`]); `crates/node/clippy.toml` disallows the `Engine` segment methods
//! anywhere else, so a store other than this node's own disk sees every segment the node keeps.
//! A segment is named by the SHA-256 of its bytes, and a caller that reads one checks it
//! ([`Node::local_segment`]) whatever store answered. Stores in an external bucket are designed
//! in <https://github.com/calimero-network/core/issues/5606>.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;

use calimero_log::Engine;
use eyre::Result as EyreResult;

use super::{off_workers, Node};

/// The segments this node keeps, by the hex SHA-256 of their bytes.
///
/// A write is durable before it answers, and runs off the async workers itself, so a caller on
/// a worker, in a run or on a blocking thread calls it alike.
pub(crate) trait SegmentStore: Send + Sync {
    /// Keeps `bytes` as segment `hash`; keeping one already kept replaces it.
    fn put(&self, hash: &str, bytes: &[u8]) -> EyreResult<()>;

    /// Segment `hash`'s bytes, or none if it is not kept here.
    fn get(&self, hash: &str) -> EyreResult<Option<Vec<u8>>>;

    /// Deletes segment `hash`; nothing if it is not kept here.
    fn delete(&self, hash: &str) -> EyreResult<()>;

    /// Deletes each of `hashes`, in one move off the workers; answers those that failed.
    fn delete_each(&self, hashes: &[&str]) -> Vec<(String, eyre::Report)>;

    /// The hash of every segment kept here.
    fn list(&self) -> EyreResult<Vec<String>>;
}

/// Segments in this node's store: the `blobs` column under `seg.<hash>`, with an index row in
/// `meta` ([`Engine::put_segment`]). Writes run off the async workers, as [`super::disk::Disk`]
/// runs the node's other writes; reads stay inline, as the store's other reads do.
pub(crate) struct LocalSegments {
    engine: Arc<Engine>,
}

impl LocalSegments {
    pub(crate) const fn new(engine: Arc<Engine>) -> Self {
        Self { engine }
    }
}

impl SegmentStore for LocalSegments {
    fn put(&self, hash: &str, bytes: &[u8]) -> EyreResult<()> {
        off_workers(|| self.engine.put_segment(hash, bytes))
    }

    fn get(&self, hash: &str) -> EyreResult<Option<Vec<u8>>> {
        self.engine.get_segment(hash)
    }

    fn delete(&self, hash: &str) -> EyreResult<()> {
        off_workers(|| self.engine.delete_segment(hash))
    }

    fn delete_each(&self, hashes: &[&str]) -> Vec<(String, eyre::Report)> {
        off_workers(|| {
            let mut failed = Vec::new();
            for hash in hashes {
                if let Err(e) = self.engine.delete_segment(hash) {
                    failed.push(((*hash).to_owned(), e));
                }
            }
            failed
        })
    }

    fn list(&self) -> EyreResult<Vec<String>> {
        self.engine.list_segments()
    }
}

impl Node {
    /// Where this node keeps the segments of sealed files.
    pub(crate) fn segment_store(&self) -> &Arc<dyn SegmentStore> {
        &self.segment_store
    }
}
