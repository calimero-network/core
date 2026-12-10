//! [`Store`] in a compute component: its world has no `storage` import, so every access traps.

use super::{RangeCursor, Store};
use crate::error::StorageError;

/// The host's storage as a compute component sees it: none.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostStore;

/// A cursor that cannot exist: `range` traps first.
pub struct HostCursor;

fn denied() -> ! {
    core::arch::wasm32::unreachable()
}

impl RangeCursor for HostCursor {
    fn next(&mut self, _max: u32) -> Vec<(Vec<u8>, Vec<u8>)> {
        denied()
    }
}

impl Store for HostStore {
    type Range = HostCursor;

    fn get(&self, _k: &[u8]) -> Option<Vec<u8>> {
        denied()
    }

    fn put(&mut self, _k: &[u8], _v: &[u8]) -> Result<(), StorageError> {
        denied()
    }

    fn delete(&mut self, _k: &[u8]) -> Result<(), StorageError> {
        denied()
    }

    fn add(&mut self, _k: &[u8], _delta: i64) -> Result<(), StorageError> {
        denied()
    }

    fn range(&self, _start: &[u8], _end: &[u8], _reverse: bool) -> HostCursor {
        denied()
    }

    #[allow(deprecated)]
    fn search(
        &self,
        table: &str,
        text: &str,
        mode: crate::SearchMode,
        cursor: u32,
        limit: u32,
    ) -> Result<crate::search::RawPage, String> {
        crate::env::search_query(table, text, mode, cursor, limit)
    }
}
