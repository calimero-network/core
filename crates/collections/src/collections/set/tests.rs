use super::*;
use crate::encoding::key::ToKeyPart;
use crate::store::MemStore;
use crate::test_support::fresh;

fn set() -> (Set<String, MemStore>, MemStore) {
    fresh("s")
}

#[test]
fn insert_remove_contains_len() {
    let (mut s, _) = set();
    assert!(s.insert(&"b".into()).unwrap());
    assert!(!s.insert(&"b".into()).unwrap());
    assert!(s.insert(&"a".into()).unwrap());
    assert_eq!(s.len().unwrap(), 2);
    assert!(s.contains(&"a".into()).unwrap());
    assert!(s.remove(&"a".into()).unwrap());
    assert!(!s.remove(&"a".into()).unwrap());
    assert_eq!(s.len().unwrap(), 1);
    assert!(!s.contains(&"a".into()).unwrap());
}

#[test]
fn len_is_one_read_and_the_count_is_kept_with_add() {
    let (mut s, store) = set();
    for i in 0..50 {
        let _ = s.insert(&format!("{i}")).unwrap();
    }
    store.reset_pulled();
    assert_eq!(s.len().unwrap(), 50);
    assert_eq!(store.pulled(), 0, "no scan");
    assert_eq!(store.op_counts(&s.count_key().unwrap()), (0, 50));
}

#[test]
fn ordered_reads() {
    let (mut s, _) = set();
    for v in ["banana", "apple", "cherry", "apricot"] {
        let _ = s.insert(&v.into()).unwrap();
    }
    assert_eq!(
        s.page(FindOpts::default()).unwrap().items,
        ["apple", "apricot", "banana", "cherry"]
    );
    assert_eq!(
        s.range(&"apricot".into(), &"cherry".into(), FindOpts::default())
            .unwrap()
            .items,
        ["apricot", "banana"]
    );
    assert_eq!(
        s.starts_with(&["ap".to_key_part()], FindOpts::default())
            .unwrap()
            .items,
        ["apple", "apricot"]
    );
    assert_eq!(s.first().unwrap().as_deref(), Some("apple"));
    assert_eq!(s.last().unwrap().as_deref(), Some("cherry"));
    let page = s.page(FindOpts::default().limit(3)).unwrap();
    let rest = s
        .page(FindOpts::default().cursor(page.next.unwrap()))
        .unwrap();
    assert_eq!(rest.items, ["cherry"]);
    assert!(rest.next.is_none());
}

#[test]
fn integer_elements_sort_numerically() {
    let mut s: Set<i64, MemStore> = Set::with_store("ints", MemStore::new());
    for v in [10, -3, 2, 1000] {
        let _ = s.insert(&v).unwrap();
    }
    assert_eq!(
        s.page(FindOpts::default()).unwrap().items,
        [-3, 2, 10, 1000]
    );
}

#[test]
fn clear_empties_the_set() {
    let (mut s, store) = set();
    for i in 0..1_500 {
        let _ = s.insert(&format!("{i:04}")).unwrap();
    }
    assert_eq!(s.clear().unwrap(), 1_500);
    assert_eq!(s.len().unwrap(), 0);
    assert!(s.first().unwrap().is_none());
    assert!(store.is_empty());
}
