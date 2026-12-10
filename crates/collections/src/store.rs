//! The ordered key-value store tables and collections run on: the host's in an app
//! (`calimero_sdk::HostStore`), the system group's in the node, [`MemStore`] in tests.

use crate::error::StorageError;
#[allow(deprecated)]
use crate::search::{RawPage, SearchMode};

mod mem;

pub use mem::MemStore;

/// The store a collection of this crate uses when none is named: an in-memory one.
/// `calimero-sdk` names the host's instead.
pub type DefaultStore = MemStore;

/// The longest key the host accepts
/// ([Limits](https://calimero-network.github.io/core/protocol/limits/)).
pub const MAX_KEY_BYTES: usize = 1024;
/// The longest key the SDK builds: one under the host's limit, so the bounds it derives
/// (`last ++ 0x00` for a cursor, `prefix ++ 0xFF` for a range) always fit.
pub const MAX_SDK_KEY_BYTES: usize = MAX_KEY_BYTES - 1;
/// The most entries the host returns for one cursor read.
pub const MAX_RANGE_BATCH: u32 = 1000;
/// The most writes (`put`, `delete`, `add`) the host allows one run (its `MAX_WRITES`).
pub const MAX_RUN_WRITES: usize = 10_000;
/// The most bytes the host lets one run write (its `MAX_RUN_BYTES`): the key and value of
/// every `put` and `add` and the key of every `delete`.
pub const MAX_RUN_BYTES: usize = 1024 * 1024;

/// A forward or reverse read of a key range, a batch at a time.
pub trait RangeCursor {
    /// Up to `max` (at most [`MAX_RANGE_BATCH`]) further entries; empty at the end.
    fn next(&mut self, max: u32) -> Vec<(Vec<u8>, Vec<u8>)>;
}

/// Ordered key-value storage, one-to-one with the `calimero:app/storage` interface.
pub trait Store {
    /// The cursor type [`Store::range`] opens.
    type Range: RangeCursor;

    /// The value at `k`.
    fn get(&self, k: &[u8]) -> Option<Vec<u8>>;
    /// Set `k` to `v`. A write past the run's limits is [`StorageError::RunLimit`] and
    /// writes nothing.
    fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), StorageError>;
    /// Remove `k`; limits as [`Store::put`].
    fn delete(&mut self, k: &[u8]) -> Result<(), StorageError>;
    /// Add `delta` to the CBOR integer at `k` (absent is 0) without reading it, so two runs
    /// that add to one key do not conflict; limits as [`Store::put`].
    fn add(&mut self, k: &[u8], delta: i64) -> Result<(), StorageError>;
    /// Open a cursor over `[start, end)`, newest-first when `reverse`.
    fn range(&self, start: &[u8], end: &[u8], reverse: bool) -> Self::Range;

    /// A page of the host's full-text index of the state field `table` (the
    /// `calimero:app/search` interface, [`crate::Table::search`]). A store with no index
    /// answers that the table declares no search fields.
    ///
    /// # Errors
    /// The host's refusal, as its message.
    #[allow(deprecated)]
    fn search(
        &self,
        table: &str,
        _text: &str,
        _mode: SearchMode,
        _cursor: u32,
        _limit: u32,
    ) -> Result<RawPage, String> {
        Err(format!("table {table:?} declares no search fields"))
    }
}

/// Refuse a key over [`MAX_SDK_KEY_BYTES`], with a clear error before the host call.
pub fn check_key(key: &[u8]) -> Result<(), StorageError> {
    if key.len() > MAX_SDK_KEY_BYTES {
        return Err(StorageError::KeyTooLong {
            len: key.len(),
            max: MAX_SDK_KEY_BYTES,
        });
    }
    Ok(())
}
