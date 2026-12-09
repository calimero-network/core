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
