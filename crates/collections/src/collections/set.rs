//! `Set<T>`: elements at `(name, "s", element..)`, each holding CBOR `null`, and their count at
//! `(name, "n")` (v1's `UnorderedSet`, and `SortedSet` through its ordered reads).

use core::marker::PhantomData;

use crate::collections::{Nestable, StateField};
use crate::commons::{
    add_count, clear_prefix, collection_key, key_after, read_count, Entry, KeyPath,
};
use crate::encoding::key::{self, FromKey, KeyPart, ToKey};
use crate::error::StorageError;
use crate::store::{DefaultStore, Store};
use crate::table::{FindOpts, Iter, Page, Progress};

use super::sorted::{self, without_bounds};

#[cfg(test)]
mod tests;

/// CBOR `null`: what every element's key holds.
const PRESENT: &[u8] = &[0xF6];

/// A set of key-encodable elements, ordered by their key encoding.
pub struct Set<T: ToKey, S: Store = DefaultStore> {
    name: KeyPath,
    store: S,
    _type: PhantomData<fn() -> T>,
}

impl<T: ToKey, S: Store> StateField for Set<T, S> {
    const KIND: &'static str = "set";
}

impl<T: ToKey, S: Store + Default> Set<T, S> {
    /// A set on the default store.
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_store(name, S::default())
    }
}

impl<T: ToKey, S: Store> Set<T, S> {
    /// A set on a given store.
    pub fn with_store(name: impl Into<String>, store: S) -> Self {
        Self::at(KeyPath::root(name), store)
    }

    fn storage_key(&self, v: &T) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "s", &v.to_key())
    }

    fn base(&self) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "s", &[])
    }

    fn count_key(&self) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "n", &[])
    }

    /// Add `v`; `true` when it was not there yet.
    pub fn insert(&mut self, v: &T) -> Result<bool, StorageError> {
        let key = self.storage_key(v)?;
        if self.store.get(&key).is_some() {
            return Ok(false);
        }
        self.store.put(&key, PRESENT)?;
        self.store.add(&self.count_key()?, 1)?;
        Ok(true)
    }

    /// Remove `v`; `true` when it was there.
    pub fn remove(&mut self, v: &T) -> Result<bool, StorageError> {
        let key = self.storage_key(v)?;
        if self.store.get(&key).is_none() {
            return Ok(false);
        }
        self.store.delete(&key)?;
        self.store.add(&self.count_key()?, -1)?;
        Ok(true)
    }

    /// Whether `v` is in the set.
    pub fn contains(&self, v: &T) -> Result<bool, StorageError> {
        Ok(self.store.get(&self.storage_key(v)?).is_some())
    }

    /// How many elements there are: one read of the stored count, never a scan.
    pub fn len(&self) -> Result<u64, StorageError> {
        read_count(&self.store, &self.count_key()?, self.name.label())
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> Result<bool, StorageError> {
        Ok(self.len()? == 0)
    }

    /// Remove at most `max` elements, in order, and the count by one `add`; `done` says
    /// whether the set is empty (see [`UnorderedMap::clear_some`](super::UnorderedMap::clear_some)).
    pub fn clear_some(&mut self, max: u64) -> Result<Progress, StorageError> {
        let (base, count) = (self.base()?, self.count_key()?);
        sorted::clear_some(&mut self.store, &base, &count, max)
    }

    /// Insert every value; returns how many were new.
    pub fn extend<'v>(
        &mut self,
        values: impl IntoIterator<Item = &'v T>,
    ) -> Result<u64, StorageError>
    where
        T: 'v,
    {
        // A read per value, a write per new one, and one `add` for them together.
        let mut new = 0;
        for v in values {
            let key = match self.storage_key(v) {
                Ok(key) => key,
                Err(e) => {
                    // The count covers what was written before the value failed.
                    let count = self.count_key()?;
                    add_count(&mut self.store, &count, new)?;
                    return Err(e);
                }
            };
            if self.store.get(&key).is_none() {
                self.store.put(&key, PRESENT)?;
                new += 1;
            }
        }
        let count = self.count_key()?;
        add_count(&mut self.store, &count, new)?;
        Ok(new as u64)
    }

    /// Remove every element, a batch at a time; returns how many there were.
    pub fn clear(&mut self) -> Result<u64, StorageError> {
        let base = self.base()?;
        let count = self.count_key()?;
        let removed = clear_prefix(&mut self.store, &base)?;
        self.store.delete(&count)?;
        Ok(removed)
    }
}

impl<T: ToKey + FromKey, S: Store> Set<T, S> {
    /// A stored element of the set whose keys start after `set_base`.
    fn decode(set_base: &[u8], (k, _): Entry) -> Result<T, StorageError> {
        T::from_key(&key_after(&k, set_base)?)
            .ok_or_else(|| StorageError::Decode("an element of another type".into()))
    }

    /// Elements in order (largest first with `reverse`), one page of at most 1,000; `from`
    /// and `to` bound them (inclusive, exclusive) as key parts.
    pub fn page(&self, opts: FindOpts) -> Result<Page<T>, StorageError> {
        sorted::page(&self.store, &self.base()?, &[], &opts, Self::decode)
    }

    /// Elements in `[start, end)`, in order, one page at a time.
    pub fn range(&self, start: &T, end: &T, opts: FindOpts) -> Result<Page<T>, StorageError> {
        self.page(opts.from(start.to_key()).to(end.to_key()))
    }

    /// Elements whose tuple starts with the whole parts `prefix`, in order, one page at a time.
    pub fn prefix(&self, prefix: &[KeyPart], opts: FindOpts) -> Result<Page<T>, StorageError> {
        let under = key::encode(prefix);
        sorted::page(&self.store, &self.base()?, &under, &opts, Self::decode)
    }

    /// Elements starting with `prefix`, whose last string or bytes part matches as a prefix
    /// of that part: `starts_with(&["ap".to_key_part()], ..)` finds `"apple"` and `"apricot"`.
    /// In order, one page at a time; `from` and `to` do not apply.
    pub fn starts_with(&self, prefix: &[KeyPart], opts: FindOpts) -> Result<Page<T>, StorageError> {
        let under = key::encode_prefix(prefix);
        let opts = without_bounds(opts);
        sorted::page(&self.store, &self.base()?, &under, &opts, Self::decode)
    }

    /// Every element in order, a page at a time as the loop reaches it.
    pub fn iter(&self) -> Iter<'_, T> {
        self.iter_with(FindOpts::default())
    }

    /// [`Set::page`] over every page from `opts` on (`from`, `to`, `reverse`).
    pub fn iter_with(&self, opts: FindOpts) -> Iter<'_, T> {
        sorted::iter(&self.store, self.base(), &[], &opts, Self::decode)
    }

    /// [`Set::prefix`] over every page.
    pub fn prefix_iter(&self, prefix: &[KeyPart], opts: FindOpts) -> Iter<'_, T> {
        let under = key::encode(prefix);
        sorted::iter(&self.store, self.base(), &under, &opts, Self::decode)
    }

    /// [`Set::starts_with`] over every page, through one cursor as the loop reaches it:
    /// one range open, then one host call per batch of `opts.limit` (1,000 unset), never
    /// more than walking its pages by `next` (each page opens a range of its own), and
    /// nothing read ahead of the batch. `from` and `to` do not apply.
    pub fn starts_with_iter(&self, prefix: &[KeyPart], opts: FindOpts) -> Iter<'_, T> {
        let under = key::encode_prefix(prefix);
        let opts = without_bounds(opts);
        sorted::iter(&self.store, self.base(), &under, &opts, Self::decode)
    }

    /// Keep only the elements `keep` accepts; returns how many were removed. One cursor
    /// reads every element once, a rejected one is deleted as it is met, and the count takes
    /// one `add` at the end.
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) -> Result<u64, StorageError> {
        let set_base = self.base()?;
        let count = self.count_key()?;
        sorted::retain(&mut self.store, &set_base, &count, |entry| {
            Ok(keep(&Self::decode(&set_base, entry)?))
        })
    }

    /// The smallest element.
    pub fn first(&self) -> Result<Option<T>, StorageError> {
        // One entry through a cursor; a page would read one more to know of a next.
        self.iter_with(FindOpts::default().limit(1))
            .next()
            .transpose()
    }

    /// The largest element.
    pub fn last(&self) -> Result<Option<T>, StorageError> {
        self.iter_with(FindOpts::default().limit(1).reverse())
            .next()
            .transpose()
    }
}

impl<T: ToKey, S: Store> Nestable<S> for Set<T, S> {
    fn at(path: KeyPath, store: S) -> Self {
        Self {
            name: path,
            store,
            _type: PhantomData,
        }
    }
}
