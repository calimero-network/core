//! `UnorderedMap<K, V>`: keyed values at `(name, "m", key..)`, their count at `(name, "n")`.
//!
//! The store is ordered by key encoding, so besides point reads the map reads ranges,
//! prefixes, the first and last entries and pages in key order (v1's `SortedMap`).
//!
//! A value can also be a collection (`UnorderedMap<String, Vector<T>>`): `get` then answers
//! that key's collection, stored under its own keys (see [`MapValue`]).

use core::marker::PhantomData;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::collections::{Nestable, StateField};
use crate::commons::{add_count, collection_key, read_count, read_value, Entry, KeyPath};
use crate::encoding::key::{self, FromKey, KeyPart, ToKey};
use crate::encoding::value;
use crate::error::StorageError;
use crate::store::{DefaultStore, Store};
use crate::table::{FindOpts, Iter, Page, Progress};

use super::slots::decode_value;
pub use super::slots::MapValue;
use super::sorted::{self, without_bounds};

#[cfg(test)]
mod tests;

/// A map from tuple keys to CBOR values, ordered by key.
pub struct UnorderedMap<K: ToKey, V, S: Store = DefaultStore> {
    name: KeyPath,
    store: S,
    _types: PhantomData<fn() -> (K, V)>,
}

impl<K: ToKey, V, S: Store> StateField for UnorderedMap<K, V, S> {
    const KIND: &'static str = "unorderedMap";
}

impl<K: ToKey, V, S: Store + Default> UnorderedMap<K, V, S> {
    /// A map on the default store; the name is part of every key.
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_store(name, S::default())
    }
}

impl<K: ToKey, V, S: Store> UnorderedMap<K, V, S> {
    /// A map on a given store.
    pub fn with_store(name: impl Into<String>, store: S) -> Self {
        Self::at(KeyPath::root(name), store)
    }

    fn storage_key(&self, k: &K) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "m", &k.to_key())
    }

    fn base(&self) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "m", &[])
    }

    fn count_key(&self) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "n", &[])
    }
}

impl<K: ToKey, V: MapValue<S>, S: Store> UnorderedMap<K, V, S> {
    /// What `k` holds: `Option<V>` for a plain value; for a collection value, `k`'s
    /// collection (a handle that reads nothing until used; an absent key's is empty).
    pub fn get(&self, k: &K) -> Result<V::Get, StorageError> {
        V::get(&self.store, &self.name, &k.to_key())
    }

    /// Whether `k` holds a value, or a collection with anything in it (one cursor read).
    pub fn contains(&self, k: &K) -> Result<bool, StorageError> {
        V::contains(&self.store, &self.name, &k.to_key())
    }

    /// Remove `k`: a plain value is returned; a collection is removed whole, a batch at a
    /// time, and the answer is how many stored entries it had.
    pub fn remove(&mut self, k: &K) -> Result<V::Removed, StorageError> {
        V::remove(&mut self.store, &self.name, &k.to_key())
    }

    /// Whether no key holds anything: one read either way.
    pub fn is_empty(&self) -> Result<bool, StorageError> {
        V::is_empty(&self.store, &self.name)
    }

    /// Remove every entry (or every key's collection), a batch at a time; returns how many
    /// stored entries there were.
    pub fn clear(&mut self) -> Result<u64, StorageError> {
        V::clear(&mut self.store, &self.name)
    }
}

impl<K: ToKey + FromKey, V: MapValue<S>, S: Store> UnorderedMap<K, V, S> {
    /// Every key with its value (or its collection), in key order, through one cursor as the
    /// loop reaches it. For collection values it skips over each key's rows: two host calls
    /// per key, however large its collection.
    pub fn iter(&self) -> Iter<'_, (K, V::Item)> {
        V::entries(&self.store, &self.name)
    }

    /// Every key, in order.
    pub fn keys(&self) -> impl Iterator<Item = Result<K, StorageError>> + '_ {
        self.iter().map(|e| e.map(|(k, _)| k))
    }
}

impl<K: ToKey, V: Serialize + DeserializeOwned, S: Store> UnorderedMap<K, V, S> {
    /// The plain value at `k`.
    fn read(&self, k: &K) -> Result<Option<V>, StorageError> {
        read_value(&self.store, &self.storage_key(k)?)
    }

    /// Set the value at `k`, returning the value it replaces.
    pub fn insert(&mut self, k: &K, v: &V) -> Result<Option<V>, StorageError> {
        let key = self.storage_key(k)?;
        let bytes = value::to_vec(v)?;
        let old = read_value(&self.store, &key)?;
        self.store.put(&key, &bytes)?;
        if old.is_none() {
            self.store.add(&self.count_key()?, 1)?;
        }
        Ok(old)
    }

    /// The value at `k`, inserting `make()` first when there is none.
    pub fn get_or_insert_with(
        &mut self,
        k: &K,
        make: impl FnOnce() -> V,
    ) -> Result<V, StorageError> {
        if let Some(v) = self.read(k)? {
            return Ok(v);
        }
        // Absent, as just read: write it and count it, without reading it again.
        let v = make();
        self.store.put(&self.storage_key(k)?, &value::to_vec(&v)?)?;
        self.store.add(&self.count_key()?, 1)?;
        Ok(v)
    }

    /// Set every pair, as [`UnorderedMap::insert`] does; returns how many keys were new.
    pub fn extend<'e>(
        &mut self,
        entries: impl IntoIterator<Item = (&'e K, &'e V)>,
    ) -> Result<u64, StorageError>
    where
        K: 'e,
        V: 'e,
    {
        // A read and a write per pair, and one `add` for the new keys together (an
        // `insert` per pair adds one write per new key, against the run's write limit).
        let mut new = 0;
        let mut failed = None;
        for (k, v) in entries {
            let written = self
                .storage_key(k)
                .and_then(|key| Ok((key, value::to_vec(v)?)));
            match written {
                Ok((key, bytes)) => {
                    if self.store.get(&key).is_none() {
                        new += 1;
                    }
                    self.store.put(&key, &bytes)?;
                }
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        // The count covers what was written even when a pair failed to encode.
        let count = self.count_key()?;
        add_count(&mut self.store, &count, new)?;
        match failed {
            Some(e) => Err(e),
            None => Ok(new as u64),
        }
    }

    /// Set `k` to `f` of its value (`None` when absent): `Some` stores the result, `None`
    /// removes the key. Returns the new value.
    pub fn update(
        &mut self,
        k: &K,
        f: impl FnOnce(Option<V>) -> Option<V>,
    ) -> Result<Option<V>, StorageError> {
        // One read; the write and the count follow from what it found.
        let key = self.storage_key(k)?;
        let old: Option<V> = read_value(&self.store, &key)?;
        let existed = old.is_some();
        match f(old) {
            Some(v) => {
                self.store.put(&key, &value::to_vec(&v)?)?;
                if !existed {
                    self.store.add(&self.count_key()?, 1)?;
                }
                Ok(Some(v))
            }
            None => {
                if existed {
                    self.store.delete(&key)?;
                    self.store.add(&self.count_key()?, -1)?;
                }
                Ok(None)
            }
        }
    }

    /// Remove at most `max` entries, in key order, and the count by one `add`; `done` says
    /// whether the map is empty. Call it from a timer until `done` to clear a map too large
    /// for one run's 10,000 writes.
    pub fn clear_some(&mut self, max: u64) -> Result<Progress, StorageError> {
        let (base, count) = (self.base()?, self.count_key()?);
        sorted::clear_some(&mut self.store, &base, &count, max)
    }

    /// How many keys hold a value: one read of the stored count, never a scan. (A map of
    /// collections keeps no count: count its `keys()`.)
    pub fn len(&self) -> Result<u64, StorageError> {
        read_count(&self.store, &self.count_key()?, self.name.label())
    }
}

impl<K: ToKey + FromKey, V: Serialize + DeserializeOwned, S: Store> UnorderedMap<K, V, S> {
    /// A stored entry of the map whose keys start after `map_base`.
    fn decode(map_base: &[u8], entry: Entry) -> Result<(K, V), StorageError> {
        decode_value(map_base, entry)
    }

    /// Entries in key order (largest key first with `reverse`), one page of at most 1,000;
    /// `from` and `to` bound the keys (inclusive, exclusive) as key parts.
    pub fn page(&self, opts: FindOpts) -> Result<Page<(K, V)>, StorageError> {
        sorted::page(&self.store, &self.base()?, &[], &opts, Self::decode)
    }

    /// Entries with keys in `[start, end)`, in key order, one page at a time.
    pub fn range(&self, start: &K, end: &K, opts: FindOpts) -> Result<Page<(K, V)>, StorageError> {
        self.page(opts.from(start.to_key()).to(end.to_key()))
    }

    /// Entries whose key tuple starts with the whole parts `prefix`, in key order, one page
    /// at a time: with `(account, key)` keys, `prefix(&["alice".to_key_part()], ..)` is
    /// alice's entries. `from` and `to` are further parts after the prefix.
    pub fn prefix(&self, prefix: &[KeyPart], opts: FindOpts) -> Result<Page<(K, V)>, StorageError> {
        let under = key::encode(prefix);
        sorted::page(&self.store, &self.base()?, &under, &opts, Self::decode)
    }

    /// Entries whose key starts with `prefix` where its last part, a string or bytes, is a
    /// prefix of that part of the key: `starts_with(&["user:".to_key_part()], ..)` finds
    /// `"user:1"` and `"user:22"`. In key order, one page at a time; `from` and `to` do not
    /// apply.
    pub fn starts_with(
        &self,
        prefix: &[KeyPart],
        opts: FindOpts,
    ) -> Result<Page<(K, V)>, StorageError> {
        let under = key::encode_prefix(prefix);
        let opts = without_bounds(opts);
        sorted::page(&self.store, &self.base()?, &under, &opts, Self::decode)
    }

    /// [`UnorderedMap::page`] over every page from `opts` on (`from`, `to`, `reverse`).
    pub fn iter_with(&self, opts: FindOpts) -> Iter<'_, (K, V)> {
        sorted::iter(&self.store, self.base(), &[], &opts, Self::decode)
    }

    /// [`UnorderedMap::prefix`] over every page.
    pub fn prefix_iter(&self, prefix: &[KeyPart], opts: FindOpts) -> Iter<'_, (K, V)> {
        let under = key::encode(prefix);
        sorted::iter(&self.store, self.base(), &under, &opts, Self::decode)
    }

    /// [`UnorderedMap::starts_with`] over every page, through one cursor as the loop reaches it:
    /// one range open, then one host call per batch of `opts.limit` (1,000 unset), never
    /// more than walking its pages by `next` (each page opens a range of its own), and
    /// nothing read ahead of the batch. `from` and `to` do not apply.
    pub fn starts_with_iter(&self, prefix: &[KeyPart], opts: FindOpts) -> Iter<'_, (K, V)> {
        let under = key::encode_prefix(prefix);
        let opts = without_bounds(opts);
        sorted::iter(&self.store, self.base(), &under, &opts, Self::decode)
    }

    /// Keep only the entries `keep` accepts; returns how many were removed. One cursor reads
    /// every entry once, a rejected one is deleted as it is met, and the count takes one
    /// `add` at the end.
    pub fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) -> Result<u64, StorageError> {
        let map_base = self.base()?;
        let count = self.count_key()?;
        sorted::retain(&mut self.store, &map_base, &count, |entry| {
            let (k, v) = Self::decode(&map_base, entry)?;
            Ok(keep(&k, &v))
        })
    }

    /// Every value, in key order.
    pub fn values(&self) -> impl Iterator<Item = Result<V, StorageError>> + '_ {
        self.iter_with(FindOpts::default())
            .map(|e| e.map(|(_, v)| v))
    }

    /// The entry with the smallest key.
    pub fn first(&self) -> Result<Option<(K, V)>, StorageError> {
        // One entry through a cursor; a page would read one more to know of a next.
        self.iter_with(FindOpts::default().limit(1))
            .next()
            .transpose()
    }

    /// The entry with the largest key.
    pub fn last(&self) -> Result<Option<(K, V)>, StorageError> {
        self.iter_with(FindOpts::default().limit(1).reverse())
            .next()
            .transpose()
    }
}

impl<K: ToKey, V, S: Store> Nestable<S> for UnorderedMap<K, V, S> {
    fn at(path: KeyPath, store: S) -> Self {
        Self {
            name: path,
            store,
            _types: PhantomData,
        }
    }
}
