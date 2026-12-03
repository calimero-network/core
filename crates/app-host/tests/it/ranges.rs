//! Range cursors: lazy batches over the overlay and the committed state, as of their opening.

use std::collections::BTreeMap;

use calimero_app_host::{
    stored_key, HostCore, InvocationKind, KeyValue, GENERATION, MAX_RANGE_BATCH,
    MAX_RANGE_BATCH_BYTES,
};

use crate::common::{base, core_for, inv};

#[test]
fn range_sees_overlay_writes_and_deletes() {
    let state = base(&[(b"a", b"1"), (b"b", b"2"), (b"c", b"3")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"bb", b"9").unwrap().unwrap();
    host.storage_delete(b"c").unwrap().unwrap();

    let cursor = host.range_open(b"a", b"d", false).unwrap();
    let first = host.range_next(cursor, 2).unwrap();
    assert_eq!(
        first,
        vec![
            (b"a".to_vec(), b"1".to_vec()),
            (b"b".to_vec(), b"2".to_vec())
        ]
    );
    let second = host.range_next(cursor, 2).unwrap();
    assert_eq!(second, vec![(b"bb".to_vec(), b"9".to_vec())]);
    assert!(host.range_next(cursor, 2).unwrap().is_empty());

    let back = host.range_open(b"", b"", true).unwrap();
    let keys: Vec<_> = host
        .range_next(back, 10)
        .unwrap()
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(keys, vec![b"bb".to_vec(), b"b".to_vec(), b"a".to_vec()]);
}

#[test]
fn range_ignores_writes_made_between_batches() {
    let state = base(&[(b"a", b"1"), (b"c", b"3"), (b"e", b"5")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    assert_eq!(host.range_next(cursor, 1).unwrap().len(), 1);
    host.storage_put(b"b", b"2").unwrap().unwrap();
    host.storage_delete(b"c").unwrap().unwrap();
    let keys: Vec<_> = host
        .range_next(cursor, 10)
        .unwrap()
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    // The cursor reads the state as of its opening.
    assert_eq!(keys, vec![b"c".to_vec(), b"e".to_vec()]);
    assert_eq!(host.storage_get(b"c"), Ok(None));
}

#[test]
fn range_is_lazy() {
    let state: BTreeMap<Vec<u8>, Vec<u8>> = (0u32..100_000)
        .map(|i| (stored_key(GENERATION, &i.to_be_bytes()), b"v".to_vec()))
        .collect();
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    assert_eq!(host.range_next(cursor, 10).unwrap().len(), 10);
    assert!(host.peak_buffered() <= 10, "{}", host.peak_buffered());
    let big = host.range_next(cursor, 5_000).unwrap();
    assert_eq!(big.len(), 1_000, "max is capped at 1,000");
}

/// 1,000 values of about 1 MiB each made one `range_next` gather
/// about 1 GiB on the host before the guest (64 MiB) saw any of it. A batch now stops at
/// `MAX_RANGE_BATCH_BYTES`, and the next one carries on where it stopped.
#[test]
fn a_range_batch_stops_at_its_byte_cap_and_the_next_carries_on() {
    const VALUE: usize = 1024 * 1024;
    const ENTRIES: u32 = 20;
    let state: BTreeMap<Vec<u8>, Vec<u8>> = (0..ENTRIES)
        .map(|i| (stored_key(GENERATION, &i.to_be_bytes()), vec![b'v'; VALUE]))
        .collect();
    let inv = inv(InvocationKind::View);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    let mut seen = Vec::new();
    let mut batches = 0;
    loop {
        let batch = host.range_next(cursor, MAX_RANGE_BATCH).unwrap();
        if batch.is_empty() {
            break;
        }
        batches += 1;
        let bytes: usize = batch.iter().map(|(k, v)| k.len() + v.len()).sum();
        assert!(bytes <= MAX_RANGE_BATCH_BYTES, "a batch of {bytes} bytes");
        seen.extend(batch.into_iter().map(|(k, _)| k));
    }
    let want: Vec<Vec<u8>> = (0..ENTRIES).map(|i| i.to_be_bytes().to_vec()).collect();
    assert_eq!(seen, want, "every entry once, in order");
    assert!(batches > 1, "{batches}");
    assert!(
        host.peak_buffered_bytes() <= MAX_RANGE_BATCH_BYTES + VALUE + 64,
        "{}",
        host.peak_buffered_bytes()
    );
}

/// An entry larger than the cap on its own still comes back, alone, so the cursor moves on.
#[test]
fn an_entry_past_the_byte_cap_comes_back_alone() {
    let big = vec![b'b'; MAX_RANGE_BATCH_BYTES + 1];
    let state: BTreeMap<Vec<u8>, Vec<u8>> = [
        (stored_key(GENERATION, b"a"), big.clone()),
        (stored_key(GENERATION, b"b"), b"small".to_vec()),
    ]
    .into_iter()
    .collect();
    let inv = inv(InvocationKind::View);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    let first = host.range_next(cursor, 10).unwrap();
    assert_eq!(first, vec![(b"a".to_vec(), big)]);
    let second = host.range_next(cursor, 10).unwrap();
    assert_eq!(second, vec![(b"b".to_vec(), b"small".to_vec())]);
    assert!(host.range_next(cursor, 10).unwrap().is_empty());
}

#[test]
fn reverse_range_ignores_writes_between_batches() {
    let state = base(&[(b"a", b"a"), (b"c", b"c"), (b"e", b"e"), (b"g", b"g")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", true).unwrap();
    assert_eq!(
        keys(host.range_next(cursor, 1).unwrap()),
        vec![b"g".to_vec()]
    );
    host.storage_delete(b"e").unwrap().unwrap();
    host.storage_put(b"f", b"F").unwrap().unwrap();
    host.storage_put(b"d", b"D").unwrap().unwrap();
    host.storage_put(b"h", b"H").unwrap().unwrap();
    assert_eq!(
        keys(host.range_next(cursor, 2).unwrap()),
        vec![b"e".to_vec(), b"c".to_vec()]
    );
    host.storage_put(b"a", b"A2").unwrap().unwrap();
    assert_eq!(
        host.range_next(cursor, 10).unwrap(),
        vec![(b"a".to_vec(), b"a".to_vec())]
    );
}

#[test]
fn forward_range_keeps_a_key_deleted_after_opening() {
    let state = base(&[(b"a", b"a"), (b"b", b"b"), (b"c", b"c")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    assert_eq!(
        keys(host.range_next(cursor, 1).unwrap()),
        vec![b"a".to_vec()]
    );
    host.storage_delete(b"b").unwrap().unwrap();
    assert_eq!(
        keys(host.range_next(cursor, 1).unwrap()),
        vec![b"b".to_vec()]
    );
    assert_eq!(
        keys(host.range_next(cursor, 1).unwrap()),
        vec![b"c".to_vec()]
    );
    assert!(host.range_next(cursor, 1).unwrap().is_empty());
}

#[test]
fn tombstones_empty_ranges_and_max_zero() {
    let state = base(&[(b"a", b"a"), (b"b", b"b"), (b"c", b"c"), (b"d", b"d")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    for key in [b"a", b"b", b"c"] {
        host.storage_delete(key).unwrap().unwrap();
    }
    let cursor = host.range_open(b"", b"", false).unwrap();
    assert!(host.range_next(cursor, 0).unwrap().is_empty());
    assert_eq!(
        keys(host.range_next(cursor, 1).unwrap()),
        vec![b"d".to_vec()]
    );
    let inverted = host.range_open(b"z", b"a", false).unwrap();
    assert!(host.range_next(inverted, 10).unwrap().is_empty());
    let empty = host.range_open(b"a", b"a", true).unwrap();
    assert!(host.range_next(empty, 10).unwrap().is_empty());
}

#[test]
fn range_stops_at_the_next_generation() {
    let mut state = base(&[(b"\xff\xff\xff\xff\xff\xff\xff\xff\xff", b"v")]);
    state.insert(stored_key(1, b""), b"g1".to_vec());
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let forward = host.range_open(b"", b"", false).unwrap();
    assert_eq!(host.range_next(forward, 10).unwrap().len(), 1);
    let reverse = host.range_open(b"", b"", true).unwrap();
    assert_eq!(host.range_next(reverse, 10).unwrap().len(), 1);
}

#[test]
fn scan_does_not_see_its_own_forward_moves() {
    let state = index(0..50);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let seen = scan_and_move(&mut host, false, 1_000);
    assert_eq!(seen.len(), 50);
    assert!(seen.values().all(|&n| n == 1), "{seen:?}");
}

#[test]
fn reverse_scan_does_not_see_its_own_backward_moves() {
    let state = index(1_000..1_050);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let seen = scan_and_move(&mut host, true, -1_000);
    assert_eq!(seen.len(), 50);
    assert!(seen.values().all(|&n| n == 1), "{seen:?}");
}

#[test]
fn reads_after_a_scan_see_its_writes() {
    let state = index(0..50);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let _ = scan_and_move(&mut host, false, 1_000);
    assert_eq!(host.storage_get(&index_key(0)), Ok(None));
    assert_eq!(
        host.storage_get(&index_key(1_000)),
        Ok(Some(0u32.to_be_bytes().to_vec()))
    );
    let after = host.range_open(b"i", b"j", false).unwrap();
    let positions: Vec<u32> = keys(host.range_next(after, 100).unwrap())
        .iter()
        .map(|key| position(key))
        .collect();
    assert_eq!(positions, (1_000..1_050).collect::<Vec<_>>());
}

#[test]
fn a_cursor_sees_writes_made_before_it_opened() {
    let state = base(&[(b"b", b"1")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"a", b"0").unwrap().unwrap();
    host.storage_delete(b"b").unwrap().unwrap();
    let cursor = host.range_open(b"", b"", false).unwrap();
    host.storage_put(b"c", b"2").unwrap().unwrap();
    host.storage_put(b"a", b"9").unwrap().unwrap();
    assert_eq!(
        host.range_next(cursor, 10).unwrap(),
        vec![(b"a".to_vec(), b"0".to_vec())]
    );
}

#[test]
fn cursor_sees_value_as_of_open_after_overwrite() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"k", b"1").unwrap().unwrap();
    let cursor = host.range_open(b"", b"", false).unwrap();
    host.storage_put(b"k", b"2").unwrap().unwrap();
    assert_eq!(
        host.range_next(cursor, 10).unwrap(),
        vec![(b"k".to_vec(), b"1".to_vec())]
    );
    assert_eq!(host.storage_get(b"k"), Ok(Some(b"2".to_vec())));
}

#[test]
fn cursor_sees_key_as_of_open_after_delete() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"k", b"1").unwrap().unwrap();
    let cursor = host.range_open(b"", b"", false).unwrap();
    host.storage_delete(b"k").unwrap().unwrap();
    assert_eq!(
        host.range_next(cursor, 10).unwrap(),
        vec![(b"k".to_vec(), b"1".to_vec())]
    );
    assert_eq!(host.storage_get(b"k"), Ok(None));
}

#[test]
fn cursor_sees_committed_value_overwritten_after_open() {
    let state = base(&[(b"k", b"committed")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    host.storage_put(b"k", b"new").unwrap().unwrap();
    host.storage_put(b"k", b"newer").unwrap().unwrap();
    assert_eq!(
        host.range_next(cursor, 10).unwrap(),
        vec![(b"k".to_vec(), b"committed".to_vec())]
    );
}

#[test]
fn single_entry_batches_merge_puts_and_tombstones() {
    let state = base(&[(b"b", b"B"), (b"d", b"D"), (b"f", b"F"), (b"h", b"H")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"a", b"a").unwrap().unwrap(); // before every committed key
    host.storage_delete(b"d").unwrap().unwrap(); // hides a committed key
    host.storage_put(b"e", b"e").unwrap().unwrap(); // between committed keys
    host.storage_put(b"f", b"F2").unwrap().unwrap(); // overwrites a committed key
    host.storage_delete(b"g").unwrap().unwrap(); // tombstone with no committed key
    host.storage_put(b"z", b"z").unwrap().unwrap(); // after every committed key
    let expected: Vec<KeyValue> = [
        (b"a", &b"a"[..]),
        (b"b", b"B"),
        (b"e", b"e"),
        (b"f", b"F2"),
        (b"h", b"H"),
        (b"z", b"z"),
    ]
    .iter()
    .map(|(k, v)| (k.to_vec(), v.to_vec()))
    .collect();
    assert_eq!(drain_one_by_one(&mut host, false), expected);
    let mut reversed = expected;
    reversed.reverse();
    assert_eq!(drain_one_by_one(&mut host, true), reversed);
}

fn keys(batch: Vec<KeyValue>) -> Vec<Vec<u8>> {
    batch.into_iter().map(|(k, _)| k).collect()
}

/// The index key of record `id` at position `pos`: `"i" ‖ pos (u32 BE)`; the value is `id`.
fn index_key(pos: u32) -> Vec<u8> {
    let mut key = b"i".to_vec();
    key.extend(pos.to_be_bytes());
    key
}

fn position(key: &[u8]) -> u32 {
    u32::from_be_bytes(key[1..5].try_into().unwrap())
}

/// Scans the index in batches of 7, moving every yielded record by `shift` positions (an
/// update that moves its index key) and returns how often each record id was yielded.
fn scan_and_move(host: &mut HostCore, reverse: bool, shift: i64) -> BTreeMap<Vec<u8>, u32> {
    let cursor = host.range_open(b"i", b"j", reverse).unwrap();
    let mut seen = BTreeMap::new();
    for _ in 0..1_000 {
        let batch = host.range_next(cursor, 7).unwrap();
        if batch.is_empty() {
            return seen;
        }
        for (key, id) in batch {
            *seen.entry(id.clone()).or_insert(0) += 1;
            let moved = u32::try_from(i64::from(position(&key)) + shift).unwrap();
            host.storage_delete(&key).unwrap().unwrap();
            host.storage_put(&index_key(moved), &id).unwrap().unwrap();
        }
    }
    panic!("the scan did not end");
}

fn index(positions: std::ops::Range<u32>) -> BTreeMap<Vec<u8>, Vec<u8>> {
    positions
        .map(|pos| {
            (
                stored_key(GENERATION, &index_key(pos)),
                pos.to_be_bytes().to_vec(),
            )
        })
        .collect()
}

/// Drains a cursor one entry at a time.
fn drain_one_by_one(host: &mut HostCore, reverse: bool) -> Vec<KeyValue> {
    let cursor = host.range_open(b"", b"", reverse).unwrap();
    let mut all = Vec::new();
    loop {
        let batch = host.range_next(cursor, 1).unwrap();
        assert!(batch.len() <= 1);
        let Some(entry) = batch.into_iter().next() else {
            return all;
        };
        all.push(entry);
    }
}
