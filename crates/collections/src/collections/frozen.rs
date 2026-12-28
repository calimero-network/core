//! `Frozen<T>`: write-once values at `(name, "f", hash)`, under the SHA-256 of their content
//! (v1's `FrozenStorage`).

use core::marker::PhantomData;

use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::collections::{Nestable, StateField};
use crate::commons::{
    collection_key, iter_entries, key_after, read_page, read_value, Entry, KeyPath,
};
use crate::encoding::key::KeyPart;
use crate::encoding::value;
use crate::error::StorageError;
use crate::store::{DefaultStore, Store};
use crate::table::{FindOpts, Iter, Page};

#[cfg(test)]
mod tests;

/// How a [`Frozen`] addresses a value: the 32 bytes it is stored under.
pub trait ContentHash<T> {
    /// The address of `value`.
    fn hash(value: &T) -> Result<[u8; 32], StorageError>;
}

/// The default address: SHA-256 of the value's deterministic CBOR, the bytes it is stored as.
pub struct CborSha256;

impl<T: Serialize> ContentHash<T> for CborSha256 {
    fn hash(value: &T) -> Result<[u8; 32], StorageError> {
        Ok(Sha256::digest(value::to_vec(value)?).into())
    }
}

/// Immutable values under their content hash: nothing changes or removes one, and inserting
/// the same content again stores nothing. Hashes travel as 64 lowercase hex digits.
pub struct Frozen<T, H = CborSha256, S: Store = DefaultStore> {
    name: KeyPath,
    store: S,
    _types: PhantomData<fn() -> (T, H)>,
}

impl<T, H, S: Store> StateField for Frozen<T, H, S> {
    const KIND: &'static str = "frozen";
}

impl<T: Serialize + DeserializeOwned, H: ContentHash<T>, S: Store + Default> Frozen<T, H, S> {
    /// A frozen store on the default store.
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_store(name, S::default())
    }
}

impl<T: Serialize + DeserializeOwned, H: ContentHash<T>, S: Store> Frozen<T, H, S> {
    /// A frozen store on a given store.
    pub fn with_store(name: impl Into<String>, store: S) -> Self {
        Self::at(KeyPath::on::<S>(name), store)
    }

    fn storage_key(&self, hash: [u8; 32]) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "f", &[KeyPart::Bytes(hash.to_vec())])
    }

    /// The hex address `value` has, or would have, here.
    pub fn hash_of(value: &T) -> Result<String, StorageError> {
        Ok(to_hex(&H::hash(value)?))
    }

    /// Store `value` under its hash; returns the hash and whether the value was new.
    pub fn insert(&mut self, value: &T) -> Result<(String, bool), StorageError> {
        let hash = H::hash(value)?;
        let key = self.storage_key(hash)?;
        let fresh = self.store.get(&key).is_none();
        if fresh {
            self.store.put(&key, &value::to_vec(value)?)?;
        }
        Ok((to_hex(&hash), fresh))
    }

    /// The value under the hex `hash` (either case); `None` when there is none or `hash` is
    /// not 64 hex digits.
    pub fn get(&self, hash: &str) -> Result<Option<T>, StorageError> {
        let Some(hash) = from_hex(hash) else {
            return Ok(None);
        };
        read_value(&self.store, &self.storage_key(hash)?)
    }

    /// Whether a value is stored under the hex `hash`.
    pub fn contains(&self, hash: &str) -> Result<bool, StorageError> {
        let Some(hash) = from_hex(hash) else {
            return Ok(false);
        };
        Ok(self.store.get(&self.storage_key(hash)?).is_some())
    }
}

impl<T: DeserializeOwned, H, S: Store> Frozen<T, H, S> {
    /// Every value as `(hex hash, value)`, in hash order, one page of at most 1,000.
    pub fn page(&self, opts: FindOpts) -> Result<Page<(String, T)>, StorageError> {
        let base = collection_key(&self.name, "f", &[])?;
        let (entries, next) = read_page(&self.store, &base, &opts)?;
        let items = entries
            .into_iter()
            .map(|e| decode_hashed(&base, e))
            .collect::<Result<_, StorageError>>()?;
        Ok(Page { items, next })
    }

    /// Every value, in hash order, through one cursor as the loop reaches it.
    pub fn iter(&self) -> Iter<'_, (String, T)> {
        match collection_key(&self.name, "f", &[]) {
            Ok(base) => {
                let under = base.clone();
                iter_entries(&self.store, &base, &FindOpts::default(), move |e| {
                    decode_hashed(&under, e)
                })
            }
            Err(e) => Iter::failed(e),
        }
    }
}

/// A stored `(hex hash, value)` under `base`.
fn decode_hashed<T: DeserializeOwned>(
    base: &[u8],
    (k, v): Entry,
) -> Result<(String, T), StorageError> {
    match key_after(&k, base)?.as_slice() {
        [KeyPart::Bytes(hash)] if hash.len() == 32 => Ok((to_hex(hash), value::from_slice(&v)?)),
        _ => Err(StorageError::Decode("not a content hash".into())),
    }
}

/// 64 lowercase hex digits.
fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The 32 bytes of 64 hex digits (either case); `None` for anything else.
fn from_hex(text: &str) -> Option<[u8; 32]> {
    let text = text.as_bytes();
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (byte, pair) in out.iter_mut().zip(text.as_chunks::<2>().0) {
        let pair = core::str::from_utf8(pair).ok()?;
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

impl<T, H, S: Store> Nestable<S> for Frozen<T, H, S> {
    fn at(path: KeyPath, store: S) -> Self {
        Self {
            name: path,
            store,
            _types: PhantomData,
        }
    }
}
