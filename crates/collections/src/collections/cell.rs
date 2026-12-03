//! `Cell<T>`: one value at `(name, "v")` (v1's `LwwRegister`; the log orders every write).

use core::marker::PhantomData;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::collections::StateField;
use crate::commons::{collection_key, KeyPath};
use crate::encoding::value;
use crate::error::StorageError;
use crate::store::{DefaultStore, Store};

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
        Self {
            name: KeyPath::root(name),
            store,
            _type: PhantomData,
        }
    }

    fn storage_key(&self) -> Result<Vec<u8>, StorageError> {
        collection_key(&self.name, "v", &[])
    }

    /// The value; `None` before the first `set` and after `clear`.
    pub fn get(&self) -> Result<Option<T>, StorageError> {
        self.store
            .get(&self.storage_key()?)
            .map(|bytes| value::from_slice(&bytes))
            .transpose()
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

impl<T, S: Store> crate::collections::Nestable<S> for Cell<T, S> {
    fn at(path: KeyPath, store: S) -> Self {
        Self {
            name: path,
            store,
            _type: PhantomData,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemStore;

    #[test]
    fn get_set_clear() {
        let store = MemStore::new();
        let mut c: Cell<String, MemStore> = Cell::with_store("c", store.clone());
        assert_eq!(c.get().unwrap(), None);
        c.set(&"one".into()).unwrap();
        c.set(&"two".into()).unwrap();
        assert_eq!(c.get().unwrap().as_deref(), Some("two"));
        assert_eq!(store.len(), 1);
        c.clear().unwrap();
        assert_eq!(c.get().unwrap(), None);
        assert!(store.is_empty());
    }

    #[test]
    fn two_cells_do_not_share_a_key() {
        let store = MemStore::new();
        let mut a: Cell<u32, MemStore> = Cell::with_store("a", store.clone());
        let b: Cell<u32, MemStore> = Cell::with_store("b", store);
        a.set(&1).unwrap();
        assert_eq!(b.get().unwrap(), None);
    }
}
