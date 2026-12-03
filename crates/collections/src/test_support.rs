//! What the collections' tests share.

use crate::collections::{KeyPath, Nestable};
use crate::store::MemStore;

/// A collection of type `C` as the state field `name` of a fresh store, and the store, to
/// read its rows and costs back.
pub fn fresh<C: Nestable<MemStore>>(name: &str) -> (C, MemStore) {
    let store = MemStore::new();
    (C::at(KeyPath::root(name), store.clone()), store)
}
