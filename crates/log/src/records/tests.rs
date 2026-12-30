use std::path::Path;

use super::*;
use crate::digest::StateDigest;
use crate::format::{marked, settle, Settled, STORE_FORMAT};
use crate::store::StateTx;

const GROUP: GroupId = 7;
const TAG: u8 = b'c';
const OTHER: u8 = b'j';
const ORDER: &[u8] = &[TAG];

fn db(dir: &Path, ordered: &'static [u8]) -> Arc<Db> {
    Db::open_with(
        dir,
        &[1; 32],
        crate::store::MemoryBudget::default(),
        ordered,
    )
    .unwrap()
}

fn state(db: &Arc<Db>) -> GroupState {
    GroupState::new(Arc::clone(db), GROUP, 0)
}

fn write(state: &GroupState, rows: &[(&str, Option<&str>)]) -> ([u8; 32], i64) {
    let mut tx = StateTx::new(state);
    for (k, v) in rows {
        let _old = tx.replace_hidden(TAG, k.as_bytes(), v.map(str::as_bytes));
    }
    let moved = (tx.digest(), tx.size_change());
    tx.commit().unwrap();
    moved
}

fn read(view: &RecordsView, (start, end): (&str, &str), reverse: bool) -> Vec<String> {
    view.range(start.as_bytes(), end.as_bytes(), reverse, false)
        .unwrap()
        .map(|row| {
            let (k, v) = row.unwrap();
            format!(
                "{}={}",
                String::from_utf8(k).unwrap(),
                String::from_utf8(v).unwrap()
            )
        })
        .collect()
}

fn stored(db: &Db) -> Vec<Vec<u8>> {
    let mut keys = Vec::new();
    db.scan_state(GROUP, 0, &[], |k, _| {
        keys.push(k.to_vec());
        Ok(true)
    })
    .unwrap();
    keys
}

/// Replicas compare digests and sizes whichever way each stores its rows.
#[test]
fn a_write_moves_the_digest_and_size_the_same_in_either_shape() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (hidden, ordered) = (state(&db(a.path(), &[])), state(&db(b.path(), ORDER)));
    for rows in [
        &[("a", Some("1")), ("b", Some("22")), ("", Some("empty"))][..],
        &[("a", Some("333")), ("b", None), ("never", None)][..],
    ] {
        assert_eq!(write(&hidden, rows), write(&ordered, rows));
    }
    let sum = |s: &GroupState| {
        let (mut digest, mut bytes) = (StateDigest::default(), 0);
        s.db.scan_state(GROUP, 0, &[], |k, v| {
            bytes += portable_bytes(k, v);
            let (k, v) = s.db.portable(GROUP, k, v);
            assert_eq!(crate::sizes::row_bytes(&k, &v), portable_bytes(&k, &v));
            digest = digest.plus(StateDigest::of_row(&k, &v));
            Ok(true)
        })
        .unwrap();
        (digest.to_bytes(), bytes)
    };
    assert_eq!(sum(&hidden), sum(&ordered));
    assert_eq!(ordered.records_count(), Count { rows: 2, bytes: 9 });
}

#[test]
fn a_view_reads_ranges_both_ways_and_no_later_write() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&db(dir.path(), ORDER));
    let _ = write(
        &state,
        &[("a", Some("1")), ("b", Some("2")), ("c", Some("3"))],
    );
    let mut tx = StateTx::new(&state);
    tx.put_hidden(OTHER, b"bb", b"another tag's");
    tx.commit().unwrap();
    let view = state.records(TAG);
    let _ = write(
        &state,
        &[("a", None), ("b", Some("later")), ("d", Some("4"))],
    );

    assert_eq!(read(&view, ("", ""), false), ["a=1", "b=2", "c=3"]);
    assert_eq!(read(&view, ("", ""), true), ["c=3", "b=2", "a=1"]);
    assert_eq!(read(&view, ("a", "c"), true), ["b=2", "a=1"]);
    assert_eq!(read(&view, ("b", "b"), false), [""; 0]);
    assert_eq!(read(&view, ("c", "a"), false), [""; 0]);
    assert_eq!(view.get(b"b", false).unwrap(), Some(b"2".to_vec()));
    assert_eq!(view.get(b"d", false).unwrap(), None);
    assert_eq!(
        read(&state.records(TAG), ("", ""), false),
        ["b=later", "c=3", "d=4"]
    );
}

#[test]
fn a_view_reads_the_rows_of_the_calls_in_flight_over_the_disk() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&db(dir.path(), ORDER));
    let _ = write(
        &state,
        &[("b", Some("2")), ("c", Some("3")), ("d", Some("4"))],
    );
    let ahead: Overlay = [
        ("a", Some("new")),
        ("c", None),
        ("d", Some("changed")),
        ("e", None),
    ]
    .into_iter()
    .map(|(k, v)| {
        (
            ordered_key(TAG, k.as_bytes()),
            v.map(|v| v.as_bytes().to_vec()),
        )
    })
    .collect();
    let view = state.with_overlay(Arc::new(ahead)).records(TAG);

    assert_eq!(read(&view, ("", ""), false), ["a=new", "b=2", "d=changed"]);
    assert_eq!(read(&view, ("", ""), true), ["d=changed", "b=2", "a=new"]);
    assert_eq!(read(&view, ("b", "d"), false), ["b=2"]);
    assert_eq!(view.get(b"c", false).unwrap(), None);
    assert_eq!(view.get(b"d", false).unwrap(), Some(b"changed".to_vec()));
}

/// A run on an async worker reads memory alone, and learns that it must leave the worker.
#[test]
fn a_read_from_memory_alone_says_when_it_needs_the_disk() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = db(dir.path(), ORDER);
        let _ = write(&state(&db), &[("a", Some("1"))]);
        db.flush();
    }
    let state = state(&db(dir.path(), ORDER));
    let view = state.records(TAG);
    assert!(matches!(view.get(b"a", true), Err(RecordsError::NotCached)));
    let first = view.range(b"", b"", false, true).unwrap().next();
    assert!(matches!(first, Some(Err(RecordsError::NotCached))));

    assert_eq!(view.get(b"a", false).unwrap(), Some(b"1".to_vec()));
    assert_eq!(view.get(b"a", true).unwrap(), Some(b"1".to_vec()));
}

#[cfg(feature = "testing")]
#[test]
fn a_failed_read_is_never_an_absent_record() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&db(dir.path(), ORDER));
    let _ = write(&state, &[("a", Some("1"))]);
    let view = state.records(TAG);
    crate::testing::fail_state_reads(dir.path(), GROUP);
    let (got, ranged) = (
        view.get(b"a", false),
        view.range(b"", b"", false, false).err(),
    );
    crate::testing::heal_state_reads(dir.path(), GROUP);
    assert!(matches!(got, Err(RecordsError::Failed(_))), "{got:?}");
    assert!(matches!(ranged, Some(RecordsError::Failed(_))));
}

/// The setting can be turned on over a state stored without it, and off again.
#[test]
fn a_state_is_brought_to_the_other_shape_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let rows = [("a", Some("1")), ("b", Some("2"))];
    let as_hidden = {
        let db = db(dir.path(), &[]);
        assert_eq!(settle(&db).unwrap(), Settled::Created);
        let _ = write(&state(&db), &rows);
        stored(&db)
    };
    {
        let db = db(dir.path(), ORDER);
        assert_eq!(settle(&db).unwrap(), Settled::Raised);
        assert_eq!(marked(&db).unwrap(), Some(STORE_FORMAT));
        db.settle_records(GROUP, 0).unwrap();
        assert_eq!(
            stored(&db),
            [ordered_key(TAG, b"a"), ordered_key(TAG, b"b")]
        );
        assert_eq!(
            read(&state(&db).records(TAG), ("", ""), false),
            ["a=1", "b=2"]
        );
        assert_eq!(
            db.count_records(GROUP, 0).unwrap(),
            Count { rows: 2, bytes: 4 }
        );
    }
    let db = db(dir.path(), &[]);
    db.settle_records(GROUP, 0).unwrap();
    assert_eq!(stored(&db), as_hidden);
    assert_eq!(
        settle(&db).unwrap(),
        Settled::Current,
        "read by this release"
    );
    assert_eq!(
        marked(&db).unwrap(),
        Some(STORE_FORMAT),
        "and by none before it"
    );
}

/// What a crash left half converted is finished at the next open.
#[test]
fn a_conversion_cut_short_is_taken_up_again() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = db(dir.path(), &[]);
        let _ = write(&state(&db), &[("a", Some("1"))]);
    }
    let db = db(dir.path(), ORDER);
    let _ = write(&state(&db), &[("b", Some("2"))]);
    assert_eq!(stored(&db).len(), 2);
    db.settle_records(GROUP, 0).unwrap();
    assert_eq!(
        read(&state(&db).records(TAG), ("", ""), false),
        ["a=1", "b=2"]
    );
}

/// A tag taken off the list, with others still on it, goes back to hidden rows; a state larger
/// than one batch moves whole; and no count from before is kept.
#[test]
fn a_change_of_the_tags_moves_every_row_and_drops_the_count() {
    const OTHERS: &[u8] = &[OTHER];
    let dir = tempfile::tempdir().unwrap();
    let value = "v".repeat(CONVERT_BATCH_BYTES / 4);
    let keys = ["a", "b", "c", "d", "e", "f"];
    let as_hidden = {
        let db = db(dir.path(), &[]);
        let _ = write(&state(&db), &keys.map(|k| (k, Some(value.as_str()))));
        stored(&db)
    };
    let stale = CountAt {
        index: 0,
        count: Count { rows: 9, bytes: 9 },
    };
    for (tags, held) in [(ORDER, None), (OTHERS, Some(&as_hidden))] {
        let db = db(dir.path(), tags);
        db.put_meta(GROUP, COUNT_META, &stale).unwrap();
        db.settle_records(GROUP, 0).unwrap();
        assert_eq!(stored(&db).len(), keys.len());
        assert!(held.is_none_or(|h| *h == stored(&db)));
        assert_eq!(state(&db).get_hidden(TAG, b"f").unwrap().len(), value.len());
        assert!(db.get_meta::<CountAt>(GROUP, COUNT_META).unwrap().is_none());
    }
}

#[test]
fn a_tag_that_cannot_be_ordered_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    for tags in [&[TAG, ORDERED][..], &[u8::MAX]] {
        let budget = crate::store::MemoryBudget::default();
        assert!(Db::open_with(dir.path(), &[1; 32], budget, tags).is_err());
    }
}

/// A view of a group that was removed fails rather than read as an app with no records.
#[test]
fn a_view_of_a_removed_group_fails_every_read() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&db(dir.path(), ORDER));
    let _ = write(&state, &[("a", Some("1"))]);
    let fails = || {
        let view = state.records(TAG);
        matches!(view.get(b"a", false), Err(RecordsError::Failed(_)))
            && view.range(b"", b"", false, false).is_err()
    };
    assert!(!fails());
    state.flags.removed.store(true, Ordering::Release);
    assert!(fails());
}

/// A view reads the generation its own snapshot holds, whatever the group switched to since.
#[test]
fn a_view_reads_the_generation_of_its_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let db = db(dir.path(), ORDER);
    let _ = write(&state(&db), &[("a", Some("1"))]);
    let switching = GroupState::new(Arc::clone(&db), GROUP, 1);
    let _ = write(&switching, &[("b", Some("2"))]);
    assert_eq!(read(&switching.records(TAG), ("", ""), false), ["a=1"]);
    db.put_meta(GROUP, GENERATION_META, &1_u32).unwrap();
    assert_eq!(read(&state(&db).records(TAG), ("", ""), false), ["b=2"]);
}

/// Scanning a state for a snapshot leaves the records people read in the cache.
#[test]
fn a_whole_scan_does_not_fill_the_cache() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = db(dir.path(), ORDER);
        let value = "v".repeat(64 * 1024);
        let _ = write(&state(&db), &[("a", Some(&value)), ("b", Some(&value))]);
        db.flush();
    }
    let db = db(dir.path(), ORDER);
    db.count_records(GROUP, 0).unwrap();
    let state = state(&db);
    assert!(matches!(
        state.records(TAG).get(b"a", true),
        Err(RecordsError::NotCached)
    ));
}
