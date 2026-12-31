//! What a container holds in each slot (an [`UnorderedMap`](super::UnorderedMap) under a key,
//! a [`Vector`](super::Vector) at a position, a `PerUser` (in `calimero-sdk`) per account): a
//! plain value, stored as one CBOR entry, or a whole collection with its own keys.
//!
//! A collection in a slot lives at the container's path, then `"c"` and the slot's key as
//! one bytes part (`[key..]`, `[Int(position)]`, `[Str(account)]`), whatever the container.
//! A `Set`, a `Frozen` and a `Cell` have no slot to hold one: a set's elements are its keys,
//! a frozen value is its own content, and a cell is a single slot (`Cell<Vector<T>>` would be
//! the `Vector`).
//!
//! - A plain value (`V: Serialize + DeserializeOwned`) is stored at `(path.., "m", key..)`,
//!   the map's count at `(path.., "n")`, as maps always were. `get` answers `Option<V>`.
//! - A collection (`Vector`, `UnorderedMap`, `Set`, `Cell`, `Counter`, `Frozen`, `PerUser`,
//!   `Text`, `RichText`, `Table`) lives at the map's path, then `"c"` and the key's encoded
//!   tuple as one bytes part: `(path.., "c", encode(key), <its own keys>)`. `get` answers the
//!   collection itself, a handle that reads nothing until used, so a `Vector` per key costs
//!   what a state field's `Vector` costs: nothing is serialized whole.

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::collections::{Cell, Counter, Frozen, Nestable, Set, Text, UnorderedMap, Vector};
use crate::commons::{
    bounds, clear_prefix, collection_key, iter_entries, key_after, read_count, read_value, Entry,
    KeyPath, NESTED,
};
use crate::encoding::key::{self, FromKey, KeyPart, ToKey};
use crate::encoding::value;
use crate::error::StorageError;
use crate::store::{RangeCursor, Store};
use crate::table::{FindOpts, Iter, Record, Table};

#[cfg(test)]
mod tests;

/// A type an [`UnorderedMap`] can hold as its value: any serde value, or any collection.
///
/// The map's `get`, `contains`, `remove`, `is_empty`, `clear`, `iter` and `keys` work for
/// both and answer per kind ([`MapValue::Get`], [`MapValue::Removed`], [`MapValue::Item`]);
/// `insert`, `len`, `page`, `range` and the rest are for plain values.
pub trait MapValue<S: Store>: Sized {
    /// What `get` answers: `Option<V>` for a value, the collection itself for a collection.
    type Get;
    /// What `remove` answers: the value it held, or how many stored entries the collection had.
    type Removed;
    /// What `iter` yields beside each key: the value, or the collection.
    type Item;

    #[doc(hidden)]
    fn get(store: &S, path: &KeyPath, key: &[KeyPart]) -> Result<Self::Get, StorageError>;
    #[doc(hidden)]
    fn contains(store: &S, path: &KeyPath, key: &[KeyPart]) -> Result<bool, StorageError>;
    #[doc(hidden)]
    fn remove(
        store: &mut S,
        path: &KeyPath,
        key: &[KeyPart],
    ) -> Result<Self::Removed, StorageError>;
    #[doc(hidden)]
    fn is_empty(store: &S, path: &KeyPath) -> Result<bool, StorageError>;
    #[doc(hidden)]
    fn clear(store: &mut S, path: &KeyPath) -> Result<u64, StorageError>;
    #[doc(hidden)]
    fn entries<'a, K: FromKey + 'a>(store: &'a S, path: &KeyPath) -> Iter<'a, (K, Self::Item)>
    where
        Self: 'a;
}

// --- plain values ---------------------------------------------------------------------

/// A plain value's stored entry decoded, its key read after `map_base`.
pub fn decode_value<K: FromKey, V: DeserializeOwned>(
    map_base: &[u8],
    (k, v): Entry,
) -> Result<(K, V), StorageError> {
    let parts = key_after(&k, map_base)?;
    let key =
        K::from_key(&parts).ok_or_else(|| StorageError::Decode("a key of another type".into()))?;
    Ok((key, value::from_slice(&v)?))
}

impl<V: Serialize + DeserializeOwned, S: Store> MapValue<S> for V {
    type Get = Option<V>;
    type Removed = Option<V>;
    type Item = V;

    fn get(store: &S, path: &KeyPath, key: &[KeyPart]) -> Result<Option<V>, StorageError> {
        read_value(store, &collection_key(path, "m", key)?)
    }

    fn contains(store: &S, path: &KeyPath, key: &[KeyPart]) -> Result<bool, StorageError> {
        Ok(store.get(&collection_key(path, "m", key)?).is_some())
    }

    fn remove(store: &mut S, path: &KeyPath, key: &[KeyPart]) -> Result<Option<V>, StorageError> {
        let stored = collection_key(path, "m", key)?;
        let Some(bytes) = store.get(&stored) else {
            return Ok(None);
        };
        let old = value::from_slice(&bytes)?;
        store.delete(&stored)?;
        store.add(&collection_key(path, "n", &[])?, -1)?;
        Ok(Some(old))
    }

    fn is_empty(store: &S, path: &KeyPath) -> Result<bool, StorageError> {
        Ok(read_count(store, &collection_key(path, "n", &[])?, path.label())? == 0)
    }

    fn clear(store: &mut S, path: &KeyPath) -> Result<u64, StorageError> {
        let base = collection_key(path, "m", &[])?;
        let count = collection_key(path, "n", &[])?;
        let removed = clear_prefix(store, &base)?;
        store.delete(&count)?;
        Ok(removed)
    }

    fn entries<'a, K: FromKey + 'a>(store: &'a S, path: &KeyPath) -> Iter<'a, (K, V)>
    where
        V: 'a,
    {
        let base = match collection_key(path, "m", &[]) {
            Ok(b) => b,
            Err(e) => return Iter::failed(e),
        };
        let map_base = base.clone();
        iter_entries(store, &base, &FindOpts::default(), move |e| {
            decode_value(&map_base, e)
        })
    }
}

/// A type a [`Vector`] can hold at each position: any serde value, or any collection.
///
/// `get`, `pop`, `iter` and `clear` work for both and answer per kind; `push`, `set`,
/// `insert`, `remove` and the rest are for plain values, and `push_new` appends a collection.
pub trait VecElement<S: Store>: Sized {
    /// What `get` answers: `Option<T>`, or `Option<C>` (the collection at that position).
    type Get;
    /// What `pop` answers: the value, or how many stored entries the collection had.
    type Popped;
    /// What `iter` yields: the value, or the collection.
    type Item;

    #[doc(hidden)]
    fn get(store: &S, path: &KeyPath, index: u64) -> Result<Self::Get, StorageError>;
    #[doc(hidden)]
    fn pop(store: &mut S, path: &KeyPath) -> Result<Option<Self::Popped>, StorageError>;
    #[doc(hidden)]
    fn clear(store: &mut S, path: &KeyPath) -> Result<u64, StorageError>;
    #[doc(hidden)]
    fn entries<'a>(store: &'a S, path: &KeyPath) -> Iter<'a, Self::Item>
    where
        Self: 'a;
}

/// A type a `PerUser` (in `calimero-sdk`) can hold per account: any serde value, or any collection.
///
/// `get`, `get_for`, `contains_for`, `remove` and `iter` work for both and answer per kind;
/// `set`, `page` and `iter_with` are for plain values.
pub trait UserValue<S: Store>: Sized {
    /// What `get` answers: `Option<T>`, or the account's collection.
    type Get;
    /// What `remove` answers: the value, or how many stored entries the collection had.
    type Removed;
    /// What `iter` yields beside each account.
    type Item;

    #[doc(hidden)]
    fn get(store: &S, path: &KeyPath, account: &str) -> Result<Self::Get, StorageError>;
    #[doc(hidden)]
    fn contains(store: &S, path: &KeyPath, account: &str) -> Result<bool, StorageError>;
    #[doc(hidden)]
    fn remove(store: &mut S, path: &KeyPath, account: &str) -> Result<Self::Removed, StorageError>;
    #[doc(hidden)]
    fn entries<'a>(store: &'a S, path: &KeyPath) -> Iter<'a, (String, Self::Item)>
    where
        Self: 'a;
}

/// The key part of a vector position.
pub fn position(index: u64) -> KeyPart {
    KeyPart::Int(index.into())
}

/// The key part of an account.
pub fn account_part(account: &str) -> KeyPart {
    KeyPart::Str(account.into())
}

/// A stored `(account, value)` under `base`.
pub fn decode_account<T: DeserializeOwned>(
    base: &[u8],
    (k, v): Entry,
) -> Result<(String, T), StorageError> {
    match key_after(&k, base)?.as_slice() {
        [KeyPart::Str(account)] => Ok((account.clone(), value::from_slice(&v)?)),
        _ => Err(StorageError::Decode("not an account key".into())),
    }
}

impl<V: Serialize + DeserializeOwned, S: Store> VecElement<S> for V {
    type Get = Option<V>;
    type Popped = V;
    type Item = V;

    fn get(store: &S, path: &KeyPath, index: u64) -> Result<Option<V>, StorageError> {
        read_value(store, &collection_key(path, "e", &[position(index)])?)
    }

    fn pop(store: &mut S, path: &KeyPath) -> Result<Option<V>, StorageError> {
        let len_key = collection_key(path, "n", &[])?;
        let Some(last) = read_count(store, &len_key, path.label())?.checked_sub(1) else {
            return Ok(None);
        };
        let key = collection_key(path, "e", &[position(last)])?;
        let old = store
            .get(&key)
            .ok_or(StorageError::Dangling)
            .and_then(|b| value::from_slice(&b))?;
        store.delete(&key)?;
        store.add(&len_key, -1)?;
        Ok(Some(old))
    }

    fn clear(store: &mut S, path: &KeyPath) -> Result<u64, StorageError> {
        let base = collection_key(path, "e", &[])?;
        let len_key = collection_key(path, "n", &[])?;
        let removed = clear_prefix(store, &base)?;
        store.delete(&len_key)?;
        Ok(removed)
    }

    fn entries<'a>(store: &'a S, path: &KeyPath) -> Iter<'a, V>
    where
        V: 'a,
    {
        match collection_key(path, "e", &[]) {
            Ok(base) => iter_entries(store, &base, &FindOpts::default(), |(_, v)| {
                value::from_slice(&v)
            }),
            Err(e) => Iter::failed(e),
        }
    }
}

impl<V: Serialize + DeserializeOwned, S: Store> UserValue<S> for V {
    type Get = Option<V>;
    type Removed = Option<V>;
    type Item = V;

    fn get(store: &S, path: &KeyPath, account: &str) -> Result<Option<V>, StorageError> {
        read_value(store, &collection_key(path, "u", &[account_part(account)])?)
    }

    fn contains(store: &S, path: &KeyPath, account: &str) -> Result<bool, StorageError> {
        Ok(store
            .get(&collection_key(path, "u", &[account_part(account)])?)
            .is_some())
    }

    fn remove(store: &mut S, path: &KeyPath, account: &str) -> Result<Option<V>, StorageError> {
        let key = collection_key(path, "u", &[account_part(account)])?;
        let Some(bytes) = store.get(&key) else {
            return Ok(None);
        };
        let old = value::from_slice(&bytes)?;
        store.delete(&key)?;
        Ok(Some(old))
    }

    fn entries<'a>(store: &'a S, path: &KeyPath) -> Iter<'a, (String, V)>
    where
        V: 'a,
    {
        match collection_key(path, "u", &[]) {
            Ok(base) => {
                let under = base.clone();
                iter_entries(store, &base, &FindOpts::default(), move |e| {
                    decode_account(&under, e)
                })
            }
            Err(e) => Iter::failed(e),
        }
    }
}

// --- collections ----------------------------------------------------------------------

/// The encoded prefix every collection value's keys start with: `(path.., "c")`.
pub fn children(path: &KeyPath) -> Result<Vec<u8>, StorageError> {
    let mut parts = path.parts().to_vec();
    parts.push(KeyPart::Str(NESTED.into()));
    path.encode(&parts)
}

/// The path of the collection under `key`, refused (`KeyTooLong`) when its keys cannot fit.
pub fn child(path: &KeyPath, key: &[KeyPart]) -> Result<KeyPath, StorageError> {
    let child = path.child(key);
    let _fits = child.encode(child.parts())?;
    Ok(child)
}

/// The collection under `key`: a handle, nothing read.
pub fn collection_get<C: Nestable<S>, S: Store + Clone>(
    store: &S,
    path: &KeyPath,
    key: &[KeyPart],
) -> Result<C, StorageError> {
    Ok(C::at(child(path, key)?, store.clone()))
}

/// Whether a stored row under a collection's own prefix is bookkeeping rather than content: a
/// length or count at 0 (`(.., "n")`, a table's `(.., "c", name, ..)`), `Text`'s next id
/// (`(.., "i")`) or a table's mark that it keeps its length (`(.., "l")`), at the collection's
/// level or any collection's under it. The host keeps a row `storage.add` brought to 0, so an
/// emptied collection still has these.
pub fn is_bookkeeping(mut parts: &[KeyPart], stored: &[u8]) -> bool {
    let zero = || value::int_from_slice(stored).is_ok_and(|n| n == 0);
    // Down through the collections nested in this one: (.., "c", key-bytes, ..).
    while let [KeyPart::Str(kind), KeyPart::Bytes(_), rest @ ..] = parts {
        if kind != NESTED {
            break;
        }
        parts = rest;
    }
    match parts {
        [KeyPart::Str(kind)] if kind == "n" => zero(),
        [KeyPart::Str(kind)] if kind == "i" || kind == "l" => true,
        [KeyPart::Str(kind), KeyPart::Str(_), ..] if kind == "c" => zero(),
        _ => false,
    }
}

/// Whether the collection at the encoded `prefix` holds anything: its rows read in small
/// batches until one is content. Rows sort by kind, so a non-empty collection's first row is
/// content (or a count above 0) and one batch decides.
pub fn holds_anything<S: Store>(store: &S, prefix: &[u8]) -> Result<bool, StorageError> {
    let (start, end) = bounds(prefix);
    let mut cursor = store.range(&start, &end, false);
    loop {
        let batch = cursor.next(16);
        if batch.is_empty() {
            return Ok(false);
        }
        for (k, v) in batch {
            if !is_bookkeeping(&key_after(&k, prefix)?, &v) {
                return Ok(true);
            }
        }
    }
}

/// Whether the collection under `key` holds anything.
pub fn collection_contains<S: Store>(
    store: &S,
    path: &KeyPath,
    key: &[KeyPart],
) -> Result<bool, StorageError> {
    let under = child(path, key)?;
    holds_anything(store, &under.encode(under.parts())?)
}

/// Remove the collection under `key` whole, a batch at a time; how many rows it had.
pub fn collection_remove<S: Store>(
    store: &mut S,
    path: &KeyPath,
    key: &[KeyPart],
) -> Result<u64, StorageError> {
    let under = child(path, key)?;
    let prefix = under.encode(under.parts())?;
    clear_prefix(store, &prefix)
}

/// Whether no key's collection holds anything.
pub fn collection_is_empty<S: Store + Clone>(
    store: &S,
    path: &KeyPath,
) -> Result<bool, StorageError> {
    // The first key whose collection holds anything, if any.
    match collection_entries::<Vec<KeyPart>, Cell<(), S>, S>(store, path).next() {
        None => Ok(true),
        Some(entry) => entry.map(|_| false),
    }
}

/// Remove every key's collection, a batch at a time; how many rows they had.
pub fn collection_clear<S: Store>(store: &mut S, path: &KeyPath) -> Result<u64, StorageError> {
    let prefix = children(path)?;
    clear_prefix(store, &prefix)
}

/// The collection at position `index` of a vector of collections; `None` past the end.
pub fn collection_at<C: Nestable<S>, S: Store + Clone>(
    store: &S,
    path: &KeyPath,
    index: u64,
) -> Result<Option<C>, StorageError> {
    let len = read_count(store, &collection_key(path, "n", &[])?, path.label())?;
    if index >= len {
        return Ok(None);
    }
    collection_get(store, path, &[position(index)]).map(Some)
}

/// Remove the last collection of a vector of collections whole; how many rows it had.
pub fn collection_pop<S: Store>(
    store: &mut S,
    path: &KeyPath,
) -> Result<Option<u64>, StorageError> {
    let len_key = collection_key(path, "n", &[])?;
    let Some(last) = read_count(store, &len_key, path.label())?.checked_sub(1) else {
        return Ok(None);
    };
    let removed = collection_remove(store, path, &[position(last)])?;
    store.add(&len_key, -1)?;
    Ok(Some(removed))
}

/// Remove every collection of a vector of collections and its length; how many rows they had.
pub fn collection_truncate<S: Store>(store: &mut S, path: &KeyPath) -> Result<u64, StorageError> {
    let removed = collection_clear(store, path)?;
    store.delete(&collection_key(path, "n", &[])?)?;
    Ok(removed)
}

/// Every key whose collection holds anything, with that collection, in key order. It skips
/// over each key's rows: two host calls per key (a cursor opened past the last key, one entry
/// read), however many rows the key's collection has; a key whose collection was emptied
/// (only zero counts left) is skipped.
pub fn collection_entries<'a, K: FromKey + 'a, C: Nestable<S> + 'a, S: Store + Clone>(
    store: &'a S,
    path: &KeyPath,
) -> Iter<'a, (K, C)> {
    let all = match children(path) {
        Ok(c) => c,
        Err(e) => return Iter::failed(e),
    };
    let path = path.clone();
    let (mut start, end) = bounds(&all);
    let mut done = false;
    Iter::from_batches(move || {
        if done {
            return Ok(Vec::new());
        }
        loop {
            let Some((stored, first)) = store.range(&start, &end, false).next(1).into_iter().next()
            else {
                done = true;
                return Ok(Vec::new());
            };
            let parts = key_after(&stored, &all)?;
            let Some(KeyPart::Bytes(key_bytes)) = parts.first() else {
                return Err(StorageError::Decode("not a collection value's key".into()));
            };
            let key_parts = key::decode(key_bytes)
                .ok_or_else(|| StorageError::Decode("not a collection value's key".into()))?;
            let own = child(&path, &key_parts)?;
            let own_prefix = own.encode(own.parts())?;
            // Past every row of this key: its prefix, then 0xFF, which no tag reaches.
            start = [own_prefix.as_slice(), &[0xFF]].concat();
            let content = !is_bookkeeping(&key_after(&stored, &own_prefix)?, &first)
                || holds_anything(store, &own_prefix)?;
            if !content {
                continue;
            }
            let k = K::from_key(&key_parts)
                .ok_or_else(|| StorageError::Decode("a key of another type".into()))?;
            return Ok(vec![(k, C::at(own, store.clone()))]);
        }
    })
}

/// The collections of a vector of collections, positions `0..len`, in order. Reading them
/// reads only the length; each handle reads nothing until used.
pub fn collection_positions<'a, C: Nestable<S> + 'a, S: Store + Clone>(
    store: &'a S,
    path: &KeyPath,
) -> Iter<'a, C> {
    let path = path.clone();
    let mut next: Option<(u64, u64)> = None;
    Iter::from_batches(move || {
        let (from, len) = match next {
            Some(at) => at,
            None => {
                let len_key = collection_key(&path, "n", &[])?;
                (0, read_count(store, &len_key, path.label())?)
            }
        };
        let to = len.min(from + u64::from(crate::store::MAX_RANGE_BATCH));
        next = Some((to, len));
        (from..to)
            .map(|i| Ok(C::at(child(&path, &[position(i)])?, store.clone())))
            .collect()
    })
}

/// A collection as a map value, a vector element and a per-account value: `get` answers the
/// collection in that slot. Every body is one call to a `collection_*` function above, so
/// the macro only names the types; `calimero-sdk` invokes it for `List`, `PerUser` and
/// `RichText`.
#[doc(hidden)]
#[macro_export]
macro_rules! __collection_value {
    ($([$($gen:tt)*] $ty:ty),* $(,)?) => {$(
        impl<$($gen)*> $crate::collections::slots::MapValue<S> for $ty {
            type Get = Self;
            type Removed = u64;
            type Item = Self;

            fn get(store: &S, path: &$crate::commons::KeyPath, key: &[$crate::encoding::key::KeyPart]) -> Result<Self, $crate::error::StorageError> {
                $crate::collections::slots::collection_get(store, path, key)
            }

            fn contains(store: &S, path: &$crate::commons::KeyPath, key: &[$crate::encoding::key::KeyPart]) -> Result<bool, $crate::error::StorageError> {
                $crate::collections::slots::collection_contains(store, path, key)
            }

            fn remove(
                store: &mut S,
                path: &$crate::commons::KeyPath,
                key: &[$crate::encoding::key::KeyPart],
            ) -> Result<u64, $crate::error::StorageError> {
                $crate::collections::slots::collection_remove(store, path, key)
            }

            fn is_empty(store: &S, path: &$crate::commons::KeyPath) -> Result<bool, $crate::error::StorageError> {
                $crate::collections::slots::collection_is_empty(store, path)
            }

            fn clear(store: &mut S, path: &$crate::commons::KeyPath) -> Result<u64, $crate::error::StorageError> {
                $crate::collections::slots::collection_clear(store, path)
            }

            fn entries<'a, K: $crate::encoding::key::FromKey + 'a>(store: &'a S, path: &$crate::commons::KeyPath) -> $crate::table::Iter<'a, (K, Self)>
            where
                Self: 'a,
            {
                $crate::collections::slots::collection_entries(store, path)
            }
        }

        impl<$($gen)*> $crate::collections::slots::VecElement<S> for $ty {
            type Get = Option<Self>;
            type Popped = u64;
            type Item = Self;

            fn get(store: &S, path: &$crate::commons::KeyPath, index: u64) -> Result<Option<Self>, $crate::error::StorageError> {
                $crate::collections::slots::collection_at(store, path, index)
            }

            fn pop(store: &mut S, path: &$crate::commons::KeyPath) -> Result<Option<u64>, $crate::error::StorageError> {
                $crate::collections::slots::collection_pop(store, path)
            }

            fn clear(store: &mut S, path: &$crate::commons::KeyPath) -> Result<u64, $crate::error::StorageError> {
                $crate::collections::slots::collection_truncate(store, path)
            }

            fn entries<'a>(store: &'a S, path: &$crate::commons::KeyPath) -> $crate::table::Iter<'a, Self>
            where
                Self: 'a,
            {
                $crate::collections::slots::collection_positions(store, path)
            }
        }

        impl<$($gen)*> $crate::collections::slots::UserValue<S> for $ty {
            type Get = Self;
            type Removed = u64;
            type Item = Self;

            fn get(store: &S, path: &$crate::commons::KeyPath, account: &str) -> Result<Self, $crate::error::StorageError> {
                $crate::collections::slots::collection_get(store, path, &[$crate::collections::slots::account_part(account)])
            }

            fn contains(store: &S, path: &$crate::commons::KeyPath, account: &str) -> Result<bool, $crate::error::StorageError> {
                $crate::collections::slots::collection_contains(store, path, &[$crate::collections::slots::account_part(account)])
            }

            fn remove(store: &mut S, path: &$crate::commons::KeyPath, account: &str) -> Result<u64, $crate::error::StorageError> {
                $crate::collections::slots::collection_remove(store, path, &[$crate::collections::slots::account_part(account)])
            }

            fn entries<'a>(store: &'a S, path: &$crate::commons::KeyPath) -> $crate::table::Iter<'a, (String, Self)>
            where
                Self: 'a,
            {
                $crate::collections::slots::collection_entries(store, path)
            }
        }
    )*};
}

crate::__collection_value! {
    [T, S: Store + Clone] Vector<T, S>,
    [K2: ToKey, V2, S: Store + Clone] UnorderedMap<K2, V2, S>,
    [T: ToKey, S: Store + Clone] Set<T, S>,
    [T, S: Store + Clone] Cell<T, S>,
    [S: Store + Clone] Counter<S>,
    [T, H, S: Store + Clone] Frozen<T, H, S>,
    [S: Store + Clone] Text<S>,
    [T: Record, S: Store + Clone] Table<T, S>,
}
