use super::*;
use crate::encoding::key::KeyPart;
use crate::store::MemStore;
use crate::test_support::{fresh, Refusing};

fn vector() -> (Vector<String, MemStore>, MemStore) {
    fresh("v")
}

#[test]
fn push_get_set_pop() {
    let (mut v, _) = vector();
    assert_eq!(v.pop().unwrap(), None);
    assert_eq!(v.push(&"a".into()).unwrap(), 0);
    assert_eq!(v.push(&"b".into()).unwrap(), 1);
    assert_eq!(v.len().unwrap(), 2);
    assert_eq!(v.get(1).unwrap().as_deref(), Some("b"));
    assert_eq!(v.get(2).unwrap(), None);
    assert_eq!(v.set(0, &"A".into()).unwrap(), "a");
    assert_eq!(
        v.set(2, &"c".into()).unwrap_err(),
        StorageError::OutOfBounds { index: 2, len: 2 }
    );
    assert_eq!(v.pop().unwrap().as_deref(), Some("b"));
    assert_eq!(v.len().unwrap(), 1);
    assert_eq!(v.push(&"c".into()).unwrap(), 1);
    assert_eq!(v.page(FindOpts::default()).unwrap().items, ["A", "c"]);
}

#[test]
fn positions_sort_numerically_past_nine() {
    let (mut v, _) = vector();
    for i in 0..12 {
        let _ = v.push(&format!("{i}")).unwrap();
    }
    let items = v.page(FindOpts::default()).unwrap().items;
    assert_eq!(items[10], "10");
    let tail = v
        .page(FindOpts::default().from(vec![KeyPart::Int(9)]))
        .unwrap()
        .items;
    assert_eq!(tail, ["9", "10", "11"]);
    let back = v.page(FindOpts::default().reverse().limit(2)).unwrap();
    assert_eq!(back.items, ["11", "10"]);
}

#[test]
fn the_length_is_kept_with_add_and_clear_resets_it() {
    let (mut v, store) = vector();
    for i in 0..1_100 {
        let _ = v.push(&format!("{i}")).unwrap();
    }
    assert_eq!(store.op_counts(&v.len_key().unwrap()), (0, 1_100));
    assert_eq!(v.clear().unwrap(), 1_100);
    assert_eq!(v.len().unwrap(), 0);
    assert!(store.is_empty());
    assert_eq!(v.push(&"again".into()).unwrap(), 0);
}

/// The vector's length against the elements it holds, after a write the store refused.
fn len_and_elements(v: &Vector<String, Refusing>) -> (u64, u64) {
    (
        v.len().unwrap(),
        v.iter_with(FindOpts::default()).count() as u64,
    )
}

fn refused(result: Result<u64, StorageError>) {
    assert!(
        matches!(result, Err(StorageError::RunLimit { .. })),
        "{result:?}"
    );
}

fn five(store: &Refusing) -> Vector<String, Refusing> {
    let mut v: Vector<String, Refusing> = store.field("v");
    for i in 0..5 {
        let _ = v.push(&format!("e{i}")).unwrap();
    }
    v
}

#[test]
fn an_extend_cut_short_by_a_refused_write_counts_what_it_wrote() {
    let (store, _) = Refusing::new();
    let mut v: Vector<String, Refusing> = store.field("v");
    let values: Vec<String> = (0..4).map(|i| format!("e{i}")).collect();
    store.refuse_after(2);
    refused(v.extend(&values));
    assert_eq!(len_and_elements(&v), (2, 2));
}

#[test]
fn a_truncate_cut_short_by_a_refused_write_counts_what_it_removed() {
    let (store, _) = Refusing::new();
    let mut v = five(&store);
    store.refuse_after(2);
    refused(v.truncate(1));
    assert_eq!(len_and_elements(&v), (3, 3));
}

#[test]
fn a_clear_some_cut_short_by_a_refused_write_counts_what_it_removed() {
    let (store, _) = Refusing::new();
    let mut v = five(&store);
    store.refuse_after(2);
    refused(v.clear_some(10).map(|p| p.removed));
    assert_eq!(len_and_elements(&v), (3, 3));
}
