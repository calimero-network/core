//! `Cell<T>`: one value at `(name, "v")` (v1's `LwwRegister`; the log orders every write).

use core::marker::PhantomData;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::collections::{Nestable, StateField};
use crate::commons::{collection_key, read_value, KeyPath};
use crate::encoding::value;
use crate::error::StorageError;
use crate::store::{DefaultStore, Store};

#[cfg(test)]
mod tests;

/// One optional value: a later `set` replaces an earlier one.
pub struct Cell<T, S: Store = DefaultStore> {
    name: KeyPath,
    store: S,
    _type: PhantomData<fn() -> T>,
}

impl<T, S: Store> StateField for Cell<T, S> {
    const KIND: &'static str = "cell";
}

impl<T: Serialize + DeserializeOwned, S: Store + Default> Cell<T, S> {
    /// A cell on the default store.
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_store(name, S::default())
    }
}

impl<T: Serialize + DeserializeOwned, S: Store> Cell<T, S> {
    /// A cell on a given store.
    pub fn with_store(name: impl Into<String>, store: S) -> Self {
        Self::at(KeyPath::on::<S>(name), store)
    }

    fn storage_key(&self) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "v", &[])
    }

    /// The value; `None` before the first `set` and after `clear`.
    pub fn get(&self) -> Result<Option<T>, StorageError> {
        read_value(&self.store, &self.storage_key()?)
    }

    /// Set the value.
    pub fn set(&mut self, v: &T) -> Result<(), StorageError> {
        let key = self.storage_key()?;
        self.store.put(&key, &value::to_vec(v)?)?;
        Ok(())
    }

    /// Whether a value is set.
    pub fn is_set(&self) -> Result<bool, StorageError> {
        Ok(self.store.get(&self.storage_key()?).is_some())
    }

    /// The value, or `T::default()` when none is set (nothing is written).
    pub fn get_or_default(&self) -> Result<T, StorageError>
    where
        T: Default,
    {
        Ok(self.get()?.unwrap_or_default())
    }

    /// Set the value, returning the one it replaces.
    pub fn replace(&mut self, v: &T) -> Result<Option<T>, StorageError> {
        let old = self.get()?;
        self.set(v)?;
        Ok(old)
    }

    /// Remove the value, returning it.
    pub fn take(&mut self) -> Result<Option<T>, StorageError> {
        let old = self.get()?;
        if old.is_some() {
            self.clear()?;
        }
        Ok(old)
    }

    /// Set the value to `f` of the current one (`None` when unset), returning the new value.
    pub fn update(&mut self, f: impl FnOnce(Option<T>) -> T) -> Result<T, StorageError> {
        let v = f(self.get()?);
        self.set(&v)?;
        Ok(v)
    }

    /// Remove the value.
    pub fn clear(&mut self) -> Result<(), StorageError> {
        let key = self.storage_key()?;
        self.store.delete(&key)?;
        Ok(())
    }
}

impl<T, S: Store> Nestable<S> for Cell<T, S> {
    fn at(path: KeyPath, store: S) -> Self {
        Self {
            name: path,
            store,
            _type: PhantomData,
        }
    }
}
