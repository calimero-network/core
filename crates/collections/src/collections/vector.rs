//! `Vector<T>`: elements at `(name, "e", position)` for positions `0..len`, the length at
//! `(name, "n")` (v1's `Vector`).

use core::marker::PhantomData;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::collections::{Nestable, StateField};
use crate::commons::{
    add_count, collection_key, encode, entries, iter_entries, read_count, read_page, read_value,
    removed_delta, Entries, KeyPath,
};
use crate::encoding::value;
use crate::error::StorageError;
use crate::store::{DefaultStore, Store};
use crate::table::{FindOpts, Iter, Page, Progress};

use super::slots::{position, VecElement};

#[cfg(test)]
mod tests;

/// A list of values by position; it grows and shrinks at the end.
pub struct Vector<T, S: Store = DefaultStore> {
    name: KeyPath,
    store: S,
    _type: PhantomData<fn() -> T>,
}

impl<T, S: Store> StateField for Vector<T, S> {
    const KIND: &'static str = "vector";
}

impl<T, S: Store + Default> Vector<T, S> {
    /// A vector on the default store.
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_store(name, S::default())
    }
}

impl<T, S: Store> Vector<T, S> {
    /// A vector on a given store.
    pub fn with_store(name: impl Into<String>, store: S) -> Self {
        Self::at(KeyPath::root(name), store)
    }

    fn storage_key(&self, index: u64) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "e", &[position(index)])
    }

    fn base(&self) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "e", &[])
    }

    fn len_key(&self) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "n", &[])
    }

    /// How many elements there are: one read of the stored length.
    pub fn len(&self) -> Result<u64, StorageError> {
        read_count(&self.store, &self.len_key()?, self.name.label())
    }

    /// Whether the vector is empty.
    pub fn is_empty(&self) -> Result<bool, StorageError> {
        Ok(self.len()? == 0)
    }
}

impl<T: VecElement<S>, S: Store> Vector<T, S> {
    /// The element at `index` (`Option<T>`), or for a vector of collections the collection
    /// at `index` (`Option<C>`, a handle that reads nothing until used); `None` past the end.
    pub fn get(&self, index: u64) -> Result<T::Get, StorageError> {
        T::get(&self.store, &self.name, index)
    }

    /// Remove the last element and return it; for a vector of collections, remove the last
    /// collection whole and answer how many stored entries it had.
    pub fn pop(&mut self) -> Result<Option<T::Popped>, StorageError> {
        T::pop(&mut self.store, &self.name)
    }

    /// Every element (or collection) in position order, through one cursor as the loop
    /// reaches it; a vector of collections reads only its length.
    pub fn iter(&self) -> Iter<'_, T::Item> {
        T::entries(&self.store, &self.name)
    }

    /// Remove every element (or collection), a batch at a time; returns how many stored
    /// entries there were.
    pub fn clear(&mut self) -> Result<u64, StorageError> {
        T::clear(&mut self.store, &self.name)
    }
}

impl<C: Nestable<S>, S: Store + Clone> Vector<C, S> {
    /// For a vector of collections: append an empty collection and return its position and
    /// the collection. One write (the length); the collection writes as it is filled.
    pub fn push_new(&mut self) -> Result<(u64, C), StorageError> {
        let index = self.len()?;
        let path = self.name.child(&[position(index)]);
        let _fits = encode(path.parts())?;
        self.store.add(&self.len_key()?, 1)?;
        Ok((index, C::at(path, self.store.clone())))
    }
}

impl<T: Serialize + DeserializeOwned, S: Store> Vector<T, S> {
    /// The plain element at `index`; `None` past the end.
    fn read(&self, index: u64) -> Result<Option<T>, StorageError> {
        read_value(&self.store, &self.storage_key(index)?)
    }

    /// Append `v`; returns its position.
    pub fn push(&mut self, v: &T) -> Result<u64, StorageError> {
        let index = self.len()?;
        let key = self.storage_key(index)?;
        self.store.put(&key, &value::to_vec(v)?)?;
        self.store.add(&self.len_key()?, 1)?;
        Ok(index)
    }

    /// Replace the element at `index`, returning the old one; `OutOfBounds` past the end.
    /// One read and one write: positions are dense, so a missing element is past the end
    /// (the length is read only to name it in the error).
    pub fn set(&mut self, index: u64, v: &T) -> Result<T, StorageError> {
        let key = self.storage_key(index)?;
        let old = self.read_at(&key, index)?;
        self.store.put(&key, &value::to_vec(v)?)?;
        Ok(old)
    }

    /// The element stored at `key`, position `index`; `OutOfBounds` when there is none.
    fn read_at(&self, key: &[u8], index: u64) -> Result<T, StorageError> {
        match self.store.get(key) {
            Some(bytes) => value::from_slice(&bytes),
            None => Err(StorageError::OutOfBounds {
                index,
                len: self.len()?,
            }),
        }
    }

    /// The stored elements at positions `[from, to)`, through one cursor.
    fn positions(
        &self,
        from: u64,
        to: u64,
        reverse: bool,
    ) -> Result<Entries<S::Range>, StorageError> {
        let (start, end) = (self.storage_key(from)?, self.storage_key(to)?);
        Ok(entries(self.store.range(&start, &end, reverse)))
    }

    /// Elements in position order (last first with `reverse`), one page of at most 1,000;
    /// `from` and `to` take positions as `KeyPart::Int`.
    pub fn page(&self, opts: FindOpts) -> Result<Page<T>, StorageError> {
        let (entries, next) = read_page(&self.store, &self.base()?, &opts)?;
        let items = entries
            .iter()
            .map(|(_, bytes)| value::from_slice(bytes))
            .collect::<Result<_, _>>()?;
        Ok(Page { items, next })
    }

    /// [`Vector::page`] over every page from `opts` on: `.reverse()` walks from the end,
    /// `.from(vec![KeyPart::Int(i)])` starts at position `i`.
    pub fn iter_with(&self, opts: FindOpts) -> Iter<'_, T> {
        match self.base() {
            Ok(base) => iter_entries(&self.store, &base, &opts, |(_, v)| value::from_slice(&v)),
            Err(e) => Iter::failed(e),
        }
    }

    /// The first element.
    pub fn first(&self) -> Result<Option<T>, StorageError> {
        self.read(0)
    }

    /// The last element.
    pub fn last(&self) -> Result<Option<T>, StorageError> {
        match self.len()?.checked_sub(1) {
            Some(last) => self.read(last),
            None => Ok(None),
        }
    }

    /// Append every value in order; returns how many were appended. One read of the length
    /// and one `add` for the whole batch, plus a write per value (`push` in a loop adds
    /// one more write per value, against the run's write limit).
    pub fn extend<'v>(
        &mut self,
        values: impl IntoIterator<Item = &'v T>,
    ) -> Result<u64, StorageError>
    where
        T: 'v,
    {
        let start = self.len()?;
        let mut n = 0;
        let mut failed = None;
        for v in values {
            let written = self
                .storage_key(start + n)
                .and_then(|key| Ok((key, value::to_vec(v)?)));
            match written {
                Ok((key, bytes)) => {
                    self.store.put(&key, &bytes)?;
                    n += 1;
                }
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        // The length covers what was written even when a value failed to encode.
        let len_key = self.len_key()?;
        add_count(&mut self.store, &len_key, n as i64)?;
        match failed {
            Some(e) => Err(e),
            None => Ok(n),
        }
    }

    /// Remove the element at `index` and return it, moving the last element into its place:
    /// at most three reads and three writes whatever the length; `OutOfBounds` past the end.
    pub fn swap_remove(&mut self, index: u64) -> Result<T, StorageError> {
        let len = self.len()?;
        if index >= len {
            return Err(StorageError::OutOfBounds { index, len });
        }
        let key = self.storage_key(index)?;
        let removed = self.read_at(&key, index)?;
        let last = len - 1;
        if index != last {
            let last_key = self.storage_key(last)?;
            let bytes = self.store.get(&last_key).ok_or(StorageError::Dangling)?;
            self.store.put(&key, &bytes)?;
            self.store.delete(&last_key)?;
        } else {
            self.store.delete(&key)?;
        }
        self.store.add(&self.len_key()?, -1)?;
        Ok(removed)
    }

    /// Remove at most `max` elements from the end (a delete each and one `add`); `done` says
    /// whether the vector is empty. Call it from a timer until `done` to clear a vector too
    /// large for one run's 10,000 writes.
    pub fn clear_some(&mut self, max: u64) -> Result<Progress, StorageError> {
        let len = self.len()?;
        let removed = self.truncate(len.saturating_sub(max))?;
        Ok(Progress {
            removed,
            done: removed == len,
        })
    }

    /// Keep the first `len` elements and remove the rest, last first; returns how many were
    /// removed. A delete per removed element and one `add`; nothing happens when the vector
    /// is not longer than `len`.
    pub fn truncate(&mut self, len: u64) -> Result<u64, StorageError> {
        let have = self.len()?;
        for index in (len..have).rev() {
            self.store.delete(&self.storage_key(index)?)?;
        }
        let removed = have.saturating_sub(len);
        let len_key = self.len_key()?;
        add_count(&mut self.store, &len_key, removed_delta(removed))?;
        Ok(removed)
    }

    /// Set the element at `index` to `f` of it, returning the new value: one read and one
    /// write; `OutOfBounds` past the end.
    pub fn update(&mut self, index: u64, f: impl FnOnce(T) -> T) -> Result<T, StorageError> {
        let key = self.storage_key(index)?;
        let new = f(self.read_at(&key, index)?);
        self.store.put(&key, &value::to_vec(&new)?)?;
        Ok(new)
    }

    /// Swap the elements at `a` and `b`: two reads and two writes; `OutOfBounds` when either
    /// is past the end.
    pub fn swap(&mut self, a: u64, b: u64) -> Result<(), StorageError> {
        let key_a = self.storage_key(a)?;
        let key_b = self.storage_key(b)?;
        let (Some(at_a), Some(at_b)) = (self.store.get(&key_a), self.store.get(&key_b)) else {
            let len = self.len()?;
            let index = if a >= len { a } else { b };
            return Err(StorageError::OutOfBounds { index, len });
        };
        if a != b {
            self.store.put(&key_a, &at_b)?;
            self.store.put(&key_b, &at_a)?;
        }
        Ok(())
    }

    /// Insert `v` at `index`, moving every later element one place up: the tail is read
    /// through one cursor (a host call per 1,000) and each element written once, so it
    /// costs a write per element after `index`. `index == len` pushes; `OutOfBounds` past
    /// that.
    pub fn insert(&mut self, index: u64, v: &T) -> Result<(), StorageError> {
        let len = self.len()?;
        if index > len {
            return Err(StorageError::OutOfBounds { index, len });
        }
        let bytes = value::to_vec(v)?;
        // Last first: each write lands above every position not yet read.
        let mut to = len;
        for (_, moved) in self.positions(index, len, true)? {
            self.store.put(&self.storage_key(to)?, &moved)?;
            to -= 1;
        }
        if to != index {
            return Err(StorageError::Dangling);
        }
        self.store.put(&self.storage_key(index)?, &bytes)?;
        self.store.add(&self.len_key()?, 1)?;
        Ok(())
    }

    /// Remove and return the element at `index`, moving every later element one place
    /// down: the tail is read through one cursor and each element written once, so it costs
    /// a write per element after `index` ([`Vector::swap_remove`] costs three);
    /// `OutOfBounds` past the end.
    pub fn remove(&mut self, index: u64) -> Result<T, StorageError> {
        let len = self.len()?;
        if index >= len {
            return Err(StorageError::OutOfBounds { index, len });
        }
        // First first: each write lands below every position not yet read.
        let mut removed = None;
        for (at, (_, bytes)) in (index..).zip(self.positions(index, len, false)?) {
            if at == index {
                removed = Some(value::from_slice(&bytes)?);
            } else {
                self.store.put(&self.storage_key(at - 1)?, &bytes)?;
            }
        }
        let removed = removed.ok_or(StorageError::Dangling)?;
        self.store.delete(&self.storage_key(len - 1)?)?;
        self.store.add(&self.len_key()?, -1)?;
        Ok(removed)
    }

    /// Keep only the elements `keep` accepts, in order, and return how many were removed.
    /// Every element is read once through one cursor; a kept element is written only when
    /// it moves down, a removed one costs a delete, and the length one `add`.
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) -> Result<u64, StorageError> {
        let len = self.len()?;
        let mut kept = 0;
        for (read, (_, bytes)) in (0..).zip(self.positions(0, len, false)?) {
            if keep(&value::from_slice(&bytes)?) {
                if kept != read {
                    self.store.put(&self.storage_key(kept)?, &bytes)?;
                }
                kept += 1;
            }
        }
        for index in kept..len {
            self.store.delete(&self.storage_key(index)?)?;
        }
        let removed = len - kept;
        let len_key = self.len_key()?;
        add_count(&mut self.store, &len_key, removed_delta(removed))?;
        Ok(removed)
    }

    /// Whether any element equals `v`: a scan through one cursor that stops at the first.
    pub fn contains(&self, v: &T) -> Result<bool, StorageError>
    where
        T: PartialEq,
    {
        for item in self.iter_with(FindOpts::default()) {
            if item? == *v {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl<T, S: Store> Nestable<S> for Vector<T, S> {
    fn at(path: KeyPath, store: S) -> Self {
        Self {
            name: path,
            store,
            _type: PhantomData,
        }
    }
}
