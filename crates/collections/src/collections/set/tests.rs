use super::*;
use crate::encoding::key::ToKeyPart;
use crate::store::MemStore;
use crate::test_support::{fresh, Refusing};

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

/// The set's count against the elements it holds, after a write the store refused.
fn count_and_elements(s: &Set<String, Refusing>) -> (u64, u64) {
    (s.len().unwrap(), s.iter().count() as u64)
}

fn refused(result: Result<u64, StorageError>) {
    assert!(
        matches!(result, Err(StorageError::RunLimit { .. })),
        "{result:?}"
    );
}

fn five(store: &Refusing) -> Set<String, Refusing> {
    let mut s: Set<String, Refusing> = store.field("s");
    for i in 0..5 {
        let _ = s.insert(&format!("e{i}")).unwrap();
    }
    s
}

#[test]
fn an_extend_cut_short_by_a_refused_write_counts_what_it_wrote() {
    let (store, _) = Refusing::new();
    let mut s: Set<String, Refusing> = store.field("s");
    let values: Vec<String> = (0..4).map(|i| format!("e{i}")).collect();
    store.refuse_after(2);
    refused(s.extend(&values));
    assert_eq!(count_and_elements(&s), (2, 2));
}

#[test]
fn a_retain_cut_short_by_a_refused_write_counts_what_it_removed() {
    let (store, _) = Refusing::new();
    let mut s = five(&store);
    store.refuse_after(2);
    refused(s.retain(|_| false));
    assert_eq!(count_and_elements(&s), (3, 3));
}

#[test]
fn a_clear_some_cut_short_by_a_refused_write_counts_what_it_removed() {
    let (store, _) = Refusing::new();
    let mut s = five(&store);
    store.refuse_after(2);
    refused(s.clear_some(10).map(|p| p.removed));
    assert_eq!(count_and_elements(&s), (3, 3));
}
