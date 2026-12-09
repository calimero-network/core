//! What the collections' tests share.

use std::cell::Cell;
use std::rc::Rc;

use crate::collections::{KeyPath, Nestable};
use crate::error::{RunLimit, StorageError};
use crate::store::{MemStore, Store, MAX_RUN_BYTES};

/// A collection of type `C` as the state field `name` of a fresh store, and the store, to
/// read its rows and costs back.
pub fn fresh<C: Nestable<MemStore>>(name: &str) -> (C, MemStore) {
    let store = MemStore::new();
    (C::at(KeyPath::root(name), store.clone()), store)
}

/// A [`MemStore`] that refuses one write, as the host refuses a write past the bytes a run
/// has left (`RunLimit`) while smaller writes after it still fit: nothing is written and the
/// run goes on.
#[derive(Clone)]
pub struct Refusing {
    store: MemStore,
    /// Writes left before the refused one; `None`: none is refused.
    until: Rc<Cell<Option<usize>>>,
}

impl Refusing {
    /// A refusing store over a fresh `MemStore`, and that `MemStore`, to read the rows back.
    pub fn new() -> (Self, MemStore) {
        let store = MemStore::new();
        let refusing = Self {
            store: store.clone(),
            until: Rc::new(Cell::new(None)),
        };
        (refusing, store)
    }

    /// Refuse the write after the next `ok` writes (`put`, `delete` or `add`).
    pub fn refuse_after(&self, ok: usize) {
        self.until.set(Some(ok));
    }

    /// `RunLimit` for the write to refuse, counting it down otherwise.
    fn check(&self) -> Result<(), StorageError> {
        match self.until.get() {
            Some(0) => {
                self.until.set(None);
                Err(StorageError::RunLimit {
                    limit: RunLimit::Bytes,
                    max: MAX_RUN_BYTES as u64,
                    attempted: MAX_RUN_BYTES as u64 + 1,
                })
            }
            Some(n) => {
                self.until.set(Some(n - 1));
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// A collection of type `C` as the state field `name` on this store.
    pub fn field<C: Nestable<Self>>(&self, name: &str) -> C {
        C::at(KeyPath::root(name), self.clone())
    }
}

impl Store for Refusing {
    type Range = <MemStore as Store>::Range;

    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.store.get(k)
    }

    fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), StorageError> {
        self.check()?;
        self.store.put(k, v)
    }

    fn delete(&mut self, k: &[u8]) -> Result<(), StorageError> {
        self.check()?;
        self.store.delete(k)
    }

    fn add(&mut self, k: &[u8], delta: i64) -> Result<(), StorageError> {
        self.check()?;
        self.store.add(k, delta)
    }

    fn range(&self, start: &[u8], end: &[u8], reverse: bool) -> Self::Range {
        self.store.range(start, end, reverse)
    }
}
