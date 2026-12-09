use super::*;
use crate::encoding::key::ToKeyPart;
use crate::store::MemStore;
use crate::test_support::{fresh, Refusing};

fn map() -> (UnorderedMap<String, u32, MemStore>, MemStore) {
    fresh("m")
}

fn keys(page: &Page<(String, u32)>) -> Vec<&str> {
    page.items.iter().map(|(k, _)| k.as_str()).collect()
}

#[test]
fn insert_get_remove_keep_the_count() {
    let (mut m, _) = map();
    assert_eq!(m.insert(&"a".into(), &1).unwrap(), None);
    assert_eq!(m.insert(&"a".into(), &2).unwrap(), Some(1));
    assert_eq!(m.insert(&"b".into(), &3).unwrap(), None);
    assert_eq!(m.len().unwrap(), 2);
    assert_eq!(m.get(&"a".into()).unwrap(), Some(2));
    assert_eq!(m.remove(&"a".into()).unwrap(), Some(2));
    assert_eq!(m.remove(&"a".into()).unwrap(), None);
    assert_eq!(m.len().unwrap(), 1);
    assert!(!m.contains(&"a".into()).unwrap());
    assert!(!m.is_empty().unwrap());
}

#[test]
fn the_count_is_kept_with_add() {
    let (mut m, store) = map();
    let _ = m.insert(&"a".into(), &1).unwrap();
    let _ = m.insert(&"b".into(), &1).unwrap();
    assert_eq!(store.op_counts(&m.count_key().unwrap()), (0, 2));
}

#[test]
fn ranges_prefixes_and_ends_read_in_key_order() {
    let (mut m, _) = map();
    for (i, k) in ["user:2", "b", "user:10", "a", "user:1", "z"]
        .iter()
        .enumerate()
    {
        let _ = m.insert(&(*k).into(), &(i as u32)).unwrap();
    }
    let all = m.page(FindOpts::default()).unwrap();
    assert_eq!(keys(&all), ["a", "b", "user:1", "user:10", "user:2", "z"]);
    let r = m
        .range(&"b".into(), &"user:2".into(), FindOpts::default())
        .unwrap();
    assert_eq!(keys(&r), ["b", "user:1", "user:10"]);
    let p = m
        .starts_with(&["user:".to_key_part()], FindOpts::default())
        .unwrap();
    assert_eq!(keys(&p), ["user:1", "user:10", "user:2"]);
    let p = m
        .starts_with(&["user:1".to_key_part()], FindOpts::default().reverse())
        .unwrap();
    assert_eq!(keys(&p), ["user:10", "user:1"]);
    let exact = m
        .prefix(&["user:1".to_key_part()], FindOpts::default())
        .unwrap();
    assert_eq!(keys(&exact), ["user:1"]);
    assert_eq!(m.first().unwrap().unwrap().0, "a");
    assert_eq!(m.last().unwrap().unwrap().0, "z");
}

#[test]
fn pages_follow_the_cursor() {
    let (mut m, _) = map();
    for i in 0..25u32 {
        let _ = m.insert(&format!("k{i:02}"), &i).unwrap();
    }
    let mut seen = Vec::new();
    let mut opts = FindOpts::default().limit(10);
    loop {
        let page = m.page(opts.clone()).unwrap();
        assert!(page.items.len() <= 10);
        seen.extend(page.items.into_iter().map(|(_, v)| v));
        match page.next {
            Some(next) => opts = opts.cursor(next),
            None => break,
        }
    }
    assert_eq!(seen, (0..25).collect::<Vec<_>>());
}

#[test]
fn a_page_is_at_most_a_thousand_entries() {
    let (mut m, store) = map();
    for i in 0..1_200u32 {
        let _ = m.insert(&format!("{i:05}"), &i).unwrap();
    }
    store.reset_pulled();
    let page = m.page(FindOpts::default().limit(5_000)).unwrap();
    assert_eq!(page.items.len(), 1_000);
    assert!(page.next.is_some());
    assert_eq!(store.pulled(), 1_001, "limit + 1 entries and no more");
}

#[test]
fn a_cursor_from_another_prefix_is_refused() {
    let (mut m, _) = map();
    for k in ["a1", "a2", "b1", "b2"] {
        let _ = m.insert(&k.into(), &0).unwrap();
    }
    let a = m
        .starts_with(&["a".to_key_part()], FindOpts::default().limit(1))
        .unwrap();
    let err = m
        .starts_with(
            &["b".to_key_part()],
            FindOpts::default().cursor(a.next.unwrap()),
        )
        .unwrap_err();
    assert_eq!(err, StorageError::BadCursor);
}

#[test]
fn clear_removes_every_entry_in_batches() {
    let (mut m, store) = map();
    let mut other: UnorderedMap<String, u32, MemStore> =
        UnorderedMap::with_store("m2", store.clone());
    let _ = other.insert(&"keep".into(), &1).unwrap();
    for i in 0..2_500u32 {
        let _ = m.insert(&format!("{i:05}"), &i).unwrap();
    }
    assert_eq!(m.clear().unwrap(), 2_500);
    assert_eq!(m.len().unwrap(), 0);
    assert!(m.first().unwrap().is_none());
    assert_eq!(other.get(&"keep".into()).unwrap(), Some(1));
    assert_eq!(store.len(), 2, "the other map's entry and count stay");
}

#[test]
fn tuple_keys_cover_nested_maps() {
    let store = MemStore::new();
    let mut m: UnorderedMap<(String, u64), String, MemStore> =
        UnorderedMap::with_store("nested", store);
    let _ = m.insert(&("alice".into(), 2), &"b".into()).unwrap();
    let _ = m.insert(&("alice".into(), 1), &"a".into()).unwrap();
    let _ = m.insert(&("alicea".into(), 1), &"x".into()).unwrap();
    let _ = m.insert(&("bob".into(), 1), &"c".into()).unwrap();
    let alice = m
        .prefix(&["alice".to_key_part()], FindOpts::default())
        .unwrap();
    assert_eq!(
        alice.items,
        [
            (("alice".into(), 1), "a".to_owned()),
            (("alice".into(), 2), "b".to_owned())
        ]
    );
}

/// The map's count against the entries it holds, after a write the store refused.
fn count_and_entries(m: &UnorderedMap<String, u32, Refusing>) -> (u64, u64) {
    (m.len().unwrap(), m.iter().count() as u64)
}

fn refused(result: Result<u64, StorageError>) {
    assert!(
        matches!(result, Err(StorageError::RunLimit { .. })),
        "{result:?}"
    );
}

#[test]
fn an_extend_cut_short_by_a_refused_write_counts_what_it_wrote() {
    let (store, _) = Refusing::new();
    let mut m: UnorderedMap<String, u32, Refusing> = store.field("m");
    let pairs: Vec<(String, u32)> = (0..4).map(|i| (format!("k{i}"), i)).collect();
    store.refuse_after(2);
    refused(m.extend(pairs.iter().map(|(k, v)| (k, v))));
    assert_eq!(count_and_entries(&m), (2, 2));
}

#[test]
fn a_retain_cut_short_by_a_refused_write_counts_what_it_removed() {
    let (store, _) = Refusing::new();
    let mut m: UnorderedMap<String, u32, Refusing> = store.field("m");
    for i in 0..5 {
        let _ = m.insert(&format!("k{i}"), &i).unwrap();
    }
    store.refuse_after(2);
    refused(m.retain(|_, _| false));
    assert_eq!(count_and_entries(&m), (3, 3));
}

#[test]
fn a_clear_some_cut_short_by_a_refused_write_counts_what_it_removed() {
    let (store, _) = Refusing::new();
    let mut m: UnorderedMap<String, u32, Refusing> = store.field("m");
    for i in 0..5 {
        let _ = m.insert(&format!("k{i}"), &i).unwrap();
    }
    store.refuse_after(2);
    refused(m.clear_some(10).map(|p| p.removed));
    assert_eq!(count_and_entries(&m), (3, 3));
}
