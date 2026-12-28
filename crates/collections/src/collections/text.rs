//! `Text`: a Fugue sequence of characters over the store (v1's `FugueText`).
//!
//! Tree-Fugue, Algorithm 1 of Weidner, Gentle and Kleppmann, *The Art of the Fugue*
//! (arXiv 2305.00583), as v1's `calimero-storage` (0.x, since removed) implemented it. One
//! leader applies every edit, so there is no merge; Fugue is here for what editors send: an
//! edit typed against a view that is no longer current. Every character has a stable id,
//! an insert names the id of the character it follows, and a delete names ids, so an edit
//! lands where its author meant even after others edited around it, and two runs typed
//! after the same character never interleave.
//!
//! Applied one at a time, a Fugue insert puts the new characters right after the one it
//! names, tombstones included (the right child of a node without one, else the newest left
//! child of its successor: both are the next place in document order). So the document is a
//! sequence with tombstones, and it is stored as one:
//!
//! - runs of characters with consecutive ids, one row each, in a counted B+ tree that finds a
//!   run by id or by live index in O(log runs) host calls (`text/runs.rs`);
//! - `(name, "n")` is the number of live characters, kept with `Store::add`;
//! - `(name, "i")` is the next id, shared with `RichText`'s marks and the tree's nodes.
//!
//! An edit that would pass a run's limits (`MAX_RUN_WRITES`, `MAX_RUN_BYTES`) is refused
//! with `EditTooLarge` before any write.

use crate::collections::{Nestable, StateField};
use crate::commons::{clear_prefix, collection_key, read_count, KeyPath};
use crate::encoding::key::KeyPart;
use crate::error::StorageError;
use crate::store::{DefaultStore, Store, MAX_RUN_BYTES, MAX_RUN_WRITES};

mod runs;

pub use runs::Run;
use runs::{Doc, LINK, NODE, ROOT, RUN};

#[cfg(test)]
mod tests;

/// The live length.
const LEN: &str = "n";
/// The next id.
const NEXT: &str = "i";
/// What the host charges for the value `Store::add` leaves at most: a CBOR integer.
const ADD_VALUE_BYTES: usize = 9;

/// An edit, applied to a `Doc`.
pub enum Edit<'e> {
    InsertAfter(Option<u64>, &'e str),
    Insert(u64, &'e str),
    DeleteIds(&'e [u64]),
    Delete(u64, u64),
}

/// What an edit answers.
pub enum Done {
    Ids(Vec<u64>),
    Count(u64),
}

impl Done {
    fn ids(self) -> Vec<u64> {
        match self {
            Done::Ids(ids) => ids,
            Done::Count(_) => Vec::new(),
        }
    }

    fn count(self) -> u64 {
        match self {
            Done::Count(n) => n,
            Done::Ids(ids) => ids.len() as u64,
        }
    }
}

enum Write {
    Put(Vec<u8>, Vec<u8>),
    Add(Vec<u8>, i64),
}

/// The writes an edit needs, counted as the host counts them, made only once they fit.
#[derive(Default)]
pub struct Plan {
    writes: Vec<Write>,
    bytes: usize,
}

impl Plan {
    fn put(&mut self, k: Vec<u8>, v: Vec<u8>) {
        self.bytes += k.len() + v.len();
        self.writes.push(Write::Put(k, v));
    }

    fn add(&mut self, k: Vec<u8>, delta: i64) {
        self.bytes += k.len() + ADD_VALUE_BYTES;
        self.writes.push(Write::Add(k, delta));
    }

    fn fits(&self) -> bool {
        self.writes.len() <= MAX_RUN_WRITES && self.bytes <= MAX_RUN_BYTES
    }

    /// `EditTooLarge` unless the writes fit one run.
    fn check(&self) -> Result<(), StorageError> {
        if self.fits() {
            return Ok(());
        }
        Err(StorageError::EditTooLarge {
            writes: self.writes.len(),
            bytes: self.bytes,
        })
    }

    fn apply<S: Store>(self, store: &mut S) -> Result<(), StorageError> {
        for write in self.writes {
            match write {
                Write::Put(k, v) => store.put(&k, &v)?,
                Write::Add(k, delta) => store.add(&k, delta)?,
            }
        }
        Ok(())
    }
}

/// The key `(path.., kind)` or `(path.., kind, id)`.
fn key(path: &KeyPath, kind: &str, id: Option<u64>) -> Result<Vec<u8>, StorageError> {
    match id {
        None => collection_key(path, kind, &[]),
        Some(id) => collection_key(path, kind, &[KeyPart::Int(id.into())]),
    }
}

/// A Fugue text; see the module docs.
pub struct Text<S: Store = DefaultStore> {
    /// Where its keys start.
    pub name: KeyPath,
    /// The store it reads and writes.
    pub store: S,
}

impl<S: Store> StateField for Text<S> {
    const KIND: &'static str = "text";
}

impl<S: Store + Default> Text<S> {
    /// A text on the default store.
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_store(name, S::default())
    }
}

impl<S: Store> Text<S> {
    /// A text on a given store.
    pub fn with_store(name: impl Into<String>, store: S) -> Self {
        Self::at(KeyPath::on::<S>(name), store)
    }

    /// Reserve `n` fresh ids; returns the first.
    pub fn mint(&mut self, n: u64) -> Result<u64, StorageError> {
        let key = key(&self.name, NEXT, None)?;
        let first = read_count(&self.store, &key, self.name.label())?;
        let delta = i64::try_from(n).map_err(|_| StorageError::Encode("too many ids".into()))?;
        self.store.add(&key, delta)?;
        Ok(first)
    }

    /// Apply `edit`: the rows it touches are read into a [`Doc`], changed there, and written
    /// once they are known to fit one run.
    fn edit(&mut self, edit: &Edit<'_>) -> Result<Done, StorageError> {
        let mut doc = Doc::open(&self.name, &self.store);
        let done = doc.edit(edit)?;
        let plan = doc.plan()?;
        plan.check()?;
        plan.apply(&mut self.store)?;
        Ok(done)
    }

    /// The number of live characters: one read of the stored count.
    pub fn len(&self) -> Result<u64, StorageError> {
        read_count(&self.store, &key(&self.name, LEN, None)?, self.name.label())
    }

    /// Whether the text has no live characters.
    pub fn is_empty(&self) -> Result<bool, StorageError> {
        Ok(self.len()? == 0)
    }

    /// The text as a string.
    pub fn read(&self) -> Result<String, StorageError> {
        Ok(self.chars()?.into_iter().map(|(_, c)| c).collect())
    }

    /// The live characters with their ids, in order: what an editor anchors its edits to.
    pub fn chars(&self) -> Result<Vec<(u64, char)>, StorageError> {
        let mut out = Vec::new();
        for (start, run) in self.sequence()? {
            for (id, cell) in (start..).zip(run.cells) {
                if let Some(ch) = cell {
                    out.push((id, ch));
                }
            }
        }
        Ok(out)
    }

    /// Every run in document order, deleted characters included.
    pub fn sequence(&self) -> Result<Vec<(u64, Run)>, StorageError> {
        runs::sequence(&self.name, &self.store)
    }

    /// `first` and `last` in document order (either may come first), and the id of the
    /// character after the later one; `UnknownId` when either never existed.
    pub fn ordered(&self, first: u64, last: u64) -> Result<(u64, u64, Option<u64>), StorageError> {
        Doc::open(&self.name, &self.store).ordered(first, last)
    }

    /// Insert `text` right after the character `after` (`None`: at the start), returning the
    /// new characters' ids in order. `after` may be deleted: the text still lands where it
    /// stood. `UnknownId` when there is no such character.
    pub fn insert_after(
        &mut self,
        after: Option<u64>,
        text: &str,
    ) -> Result<Vec<u64>, StorageError> {
        Ok(self.edit(&Edit::InsertAfter(after, text))?.ids())
    }

    /// Insert `text` before the live character at `index` (`index == len` appends), returning
    /// the new ids; `OutOfBounds` past the end.
    pub fn insert(&mut self, index: u64, text: &str) -> Result<Vec<u64>, StorageError> {
        Ok(self.edit(&Edit::Insert(index, text))?.ids())
    }

    /// Delete the characters `ids` names; ids already deleted are skipped. Returns how many
    /// were live; `UnknownId` (and nothing deleted) when one never existed.
    pub fn delete_ids(&mut self, ids: &[u64]) -> Result<u64, StorageError> {
        Ok(self.edit(&Edit::DeleteIds(ids))?.count())
    }

    /// Delete up to `count` live characters from `index`; returns how many it deleted.
    pub fn delete(&mut self, index: u64, count: u64) -> Result<u64, StorageError> {
        Ok(self.edit(&Edit::Delete(index, count))?.count())
    }

    /// The id of the live character at `index`.
    pub fn id_at(&self, index: u64) -> Result<Option<u64>, StorageError> {
        Doc::open(&self.name, &self.store).id_at(index)
    }

    /// How many live characters precede the character `id` (deleted or not): where it is,
    /// or was, in the text. `None` when there is no such character.
    pub fn index_of(&self, id: u64) -> Result<Option<u64>, StorageError> {
        Doc::open(&self.name, &self.store).index_of(id)
    }

    /// Remove every character, tombstones included, a batch at a time. Ids are not reused.
    pub fn clear(&mut self) -> Result<(), StorageError> {
        for kind in [RUN, LINK, NODE] {
            let base = key(&self.name, kind, None)?;
            let _removed = clear_prefix(&mut self.store, &base)?;
        }
        for kind in [ROOT, LEN] {
            self.store.delete(&key(&self.name, kind, None)?)?;
        }
        Ok(())
    }
}

impl<S: Store> Nestable<S> for Text<S> {
    fn at(path: KeyPath, store: S) -> Self {
        Self { name: path, store }
    }
}
