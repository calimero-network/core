use super::*;
use crate::encoding::key::KeyPart;
use crate::store::MemStore;
use crate::test_support::fresh;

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
