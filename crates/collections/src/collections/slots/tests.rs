use super::*;
use crate::store::MemStore;

#[test]
fn a_state_fields_keys_do_not_move() {
    // A top-level collection's path is its name alone, so its keys are what they were.
    let store = MemStore::new();
    let mut v: Vector<u32, MemStore> = Vector::with_store("v", store.clone());
    let _ = v.push(&7).unwrap();
    for parts in [
        vec![
            KeyPart::Str("v".into()),
            KeyPart::Str("e".into()),
            KeyPart::Int(0),
        ],
        vec![KeyPart::Str("v".into()), KeyPart::Str("n".into())],
    ] {
        assert!(store.get(&key::encode(&parts)).is_some(), "{parts:?}");
    }
    let mut m: UnorderedMap<String, u32, MemStore> = UnorderedMap::with_store("m", store.clone());
    let _ = m.insert(&"k".into(), &1).unwrap();
    let at = key::encode(&[
        KeyPart::Str("m".into()),
        KeyPart::Str("m".into()),
        KeyPart::Str("k".into()),
    ]);
    assert!(
        store.get(&at).is_some(),
        "a plain value stays at (name, \"m\", key)"
    );
}

#[test]
fn a_vector_per_key_is_its_own_vector() {
    let store = MemStore::new();
    let feeds: UnorderedMap<String, Vector<u32, MemStore>, MemStore> =
        UnorderedMap::with_store("feeds", store.clone());
    let mut ann = feeds.get(&"ann".into()).unwrap();
    let mut bo = feeds.get(&"bo".into()).unwrap();
    let _ = ann.extend(&[1, 2, 3]).unwrap();
    let _ = bo.push(&9).unwrap();
    assert_eq!(ann.len().unwrap(), 3);
    assert_eq!(bo.len().unwrap(), 1);
    let read: Vec<u32> = feeds
        .get(&"ann".into())
        .unwrap()
        .iter()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(read, [1, 2, 3]);
    assert!(feeds.get(&"cy".into()).unwrap().is_empty().unwrap());
    // Pushing one element writes its row and its length, nothing else.
    let writes = store.writes();
    let _ = ann.push(&4).unwrap();
    assert_eq!(store.writes() - writes, 2);
}

#[test]
fn keys_skip_over_each_collections_rows() {
    let store = MemStore::new();
    let mut tags: UnorderedMap<String, Set<u32, MemStore>, MemStore> =
        UnorderedMap::with_store("tags", store.clone());
    assert!(tags.is_empty().unwrap());
    for (k, n) in [("b", 1_500u32), ("a", 3), ("c", 1)] {
        let values: Vec<u32> = (0..n).collect();
        let _ = tags.get(&k.into()).unwrap().extend(&values).unwrap();
    }
    store.reset_calls();
    let keys: Vec<String> = tags.keys().collect::<Result<_, _>>().unwrap();
    assert_eq!(keys, ["a", "b", "c"]);
    // Two calls per key and two for the end, not a read of b's 1,500 rows.
    assert_eq!(store.calls(), 8);
    assert!(tags.contains(&"b".into()).unwrap());
    assert!(!tags.contains(&"z".into()).unwrap());
    assert_eq!(tags.remove(&"b".into()).unwrap(), 1_501);
    assert!(!tags.contains(&"b".into()).unwrap());
    let sizes: Vec<(String, u64)> = tags
        .iter()
        .map(|e| e.and_then(|(k, set)| Ok((k, set.len()?))))
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(sizes, [("a".to_string(), 3), ("c".to_string(), 1)]);
    assert_eq!(tags.clear().unwrap(), 4 + 2);
    assert!(tags.is_empty().unwrap());
}

#[test]
fn maps_of_maps_go_more_than_one_level_and_keep_neighbours_apart() {
    let store = MemStore::new();
    type Card = UnorderedMap<String, String, MemStore>;
    type Board = UnorderedMap<u32, Card, MemStore>;
    let boards: UnorderedMap<String, Board, MemStore> =
        UnorderedMap::with_store("boards", store.clone());
    let mut cell: Cell<u32, MemStore> = Cell::with_store("boards2", store.clone());
    cell.set(&1).unwrap();
    let mut card = boards.get(&"team".into()).unwrap().get(&7).unwrap();
    let _ = card.insert(&"title".into(), &"ship it".into()).unwrap();
    let mut other = boards.get(&"team".into()).unwrap().get(&8).unwrap();
    let _ = other.insert(&"title".into(), &"later".into()).unwrap();
    let team = boards.get(&"team".into()).unwrap();
    let ids: Vec<u32> = team.keys().collect::<Result<_, _>>().unwrap();
    assert_eq!(ids, [7, 8]);
    assert_eq!(
        team.get(&7)
            .unwrap()
            .get(&"title".into())
            .unwrap()
            .as_deref(),
        Some("ship it")
    );
    assert_eq!(
        card.len().unwrap(),
        1,
        "the innermost map keeps its own count"
    );
    assert_eq!(
        cell.get().unwrap(),
        Some(1),
        "the neighbouring field is untouched"
    );
}

#[test]
fn counters_and_texts_are_values_too() {
    let store = MemStore::new();
    let mut visits: UnorderedMap<String, Counter<MemStore>, MemStore> =
        UnorderedMap::with_store("visits", store.clone());
    let mut home = visits.get(&"home".into()).unwrap();
    home.add(2).unwrap();
    assert_eq!(visits.get(&"home".into()).unwrap().get().unwrap(), 2);
    assert_eq!(visits.get(&"about".into()).unwrap().get().unwrap(), 0);
    assert_eq!(visits.remove(&"home".into()).unwrap(), 1);
    let docs: UnorderedMap<u32, Text<MemStore>, MemStore> = UnorderedMap::with_store("docs", store);
    let mut one = docs.get(&1).unwrap();
    let _ids = one.insert(0, "hello").unwrap();
    assert_eq!(docs.get(&1).unwrap().read().unwrap(), "hello");
}

#[test]
fn a_vector_of_collections_pushes_pops_and_iterates() {
    let store = MemStore::new();
    let mut rounds: Vector<Set<String, MemStore>, MemStore> =
        Vector::with_store("rounds", store.clone());
    let (first, mut one) = rounds.push_new().unwrap();
    assert_eq!(first, 0);
    let _ = one.extend(&["ann".to_string(), "bo".to_string()]).unwrap();
    let (_, mut two) = rounds.push_new().unwrap();
    let _ = two.insert(&"cy".into()).unwrap();
    assert_eq!(rounds.len().unwrap(), 2);
    assert!(rounds
        .get(0)
        .unwrap()
        .unwrap()
        .contains(&"bo".into())
        .unwrap());
    assert!(rounds.get(2).unwrap().is_none(), "past the end");
    let sizes: Vec<u64> = rounds
        .iter()
        .map(|r| r.and_then(|set| set.len()))
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(sizes, [2, 1]);
    // Popping the last set removes its element and its count.
    assert_eq!(rounds.pop().unwrap(), Some(2));
    assert_eq!(rounds.len().unwrap(), 1);
    let (again, fresh) = rounds.push_new().unwrap();
    assert_eq!(again, 1);
    assert!(
        fresh.is_empty().unwrap(),
        "a position is empty again after a pop"
    );
    assert!(rounds.clear().unwrap() > 0);
    assert!(rounds.is_empty().unwrap());
    assert!(store.is_empty());
}

#[test]
fn a_vector_of_vectors() {
    let grid: Vector<Vector<u8, MemStore>, MemStore> = Vector::with_store("grid", MemStore::new());
    let mut grid = grid;
    for row in 0..3u8 {
        let (_, mut cells) = grid.push_new().unwrap();
        let _ = cells.extend(&[row, row + 1]).unwrap();
    }
    let rows: Vec<Vec<u8>> = grid
        .iter()
        .map(|r| r.and_then(|row| row.iter().collect()))
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows, [vec![0, 1], vec![1, 2], vec![2, 3]]);
}

#[test]
fn an_emptied_collection_no_longer_counts_as_a_key() {
    let store = MemStore::new();
    let mut lists: UnorderedMap<String, Vector<u32, MemStore>, MemStore> =
        UnorderedMap::with_store("lists", store.clone());
    let tags: UnorderedMap<String, UnorderedMap<String, u32, MemStore>, MemStore> =
        UnorderedMap::with_store("tags", store);
    let mut ann = lists.get(&"ann".into()).unwrap();
    let _ = ann.push(&1).unwrap();
    let _ = ann.pop().unwrap();
    let mut bo = tags.get(&"bo".into()).unwrap();
    let _ = bo.insert(&"n".into(), &0).unwrap();
    let _ = bo.remove(&"n".into()).unwrap();
    // Their length and count rows are 0 now, which is not content.
    assert!(!lists.contains(&"ann".into()).unwrap());
    assert!(lists.is_empty().unwrap());
    assert_eq!(lists.keys().count(), 0);
    assert!(!tags.contains(&"bo".into()).unwrap());
    // A user key named "n" holding 0 is content, not a count.
    let _ = bo.insert(&"n".into(), &0).unwrap();
    assert!(tags.contains(&"bo".into()).unwrap());
    assert_eq!(tags.keys().count(), 1);
    // Removing the emptied key still clears its leftover rows.
    let _ = lists.get(&"cy".into()).unwrap().push(&2).unwrap();
    let keys: Vec<String> = lists.keys().collect::<Result<_, _>>().unwrap();
    assert_eq!(keys, ["cy"]);
    assert_eq!(lists.remove(&"ann".into()).unwrap(), 1);
}

#[test]
fn a_key_too_long_for_its_rows_is_refused() {
    let feeds: UnorderedMap<String, Vector<u32, MemStore>, MemStore> =
        UnorderedMap::with_store("feeds", MemStore::new());
    let long = "x".repeat(1_100);
    assert!(matches!(
        feeds.get(&long),
        Err(StorageError::KeyTooLong { .. })
    ));
}
