//! Unit tests of read sets: merging ranges, caps, cursor coverage and table ranges.

use super::*;

fn w(key: &[u8]) -> Write {
    Write {
        key: key.to_vec(),
        value: Some(b"v".to_vec()),
    }
}

#[test]
fn ranges_merge_and_bound_their_writes() {
    let mut set = ReadSet::default();
    set.range(b"b".to_vec(), b"d".to_vec());
    set.range(b"f".to_vec(), b"h".to_vec());
    set.range(b"d".to_vec(), b"e".to_vec());
    assert_eq!(
        set.ranges(),
        &[
            (b"b".to_vec(), b"e".to_vec()),
            (b"f".to_vec(), b"h".to_vec())
        ]
    );
    assert!(set.touches(&[w(b"b")]));
    assert!(set.touches(&[w(b"dz")]));
    assert!(!set.touches(&[w(b"e")]));
    assert!(!set.touches(&[w(b"a")]));
    assert!(!set.touches(&[w(b"h")]));
    set.range(b"a".to_vec(), Vec::new());
    assert_eq!(set.ranges(), &[(b"a".to_vec(), Vec::new())]);
    assert!(set.touches(&[w(b"zzz")]));
}

#[test]
fn a_set_over_its_caps_is_unbounded_not_cut() {
    let mut set = ReadSet::default();
    for i in 0..=MAX_READ_SET_KEYS {
        set.key(&(i as u32).to_be_bytes());
    }
    assert!(set.unbounded().is_some());
    assert!(set.touches(&[w(b"anything")]));

    let mut set = ReadSet::default();
    for i in 0..=MAX_READ_SET_RANGES as u32 {
        let start = (i * 4).to_be_bytes().to_vec();
        let end = (i * 4 + 1).to_be_bytes().to_vec();
        set.range(start, end);
    }
    assert!(set.unbounded().is_some());
}

#[test]
fn a_cursor_closed_early_covers_only_what_it_returned() {
    let mut set = ReadSet::default();
    CursorRead {
        start: b"a".to_vec(),
        end: b"z".to_vec(),
        reverse: false,
        last: Some(b"c".to_vec()),
        exhausted: false,
    }
    .close(&mut set);
    assert!(set.touches(&[w(b"c")]));
    assert!(!set.touches(&[w(b"d")]));

    let mut set = ReadSet::default();
    CursorRead {
        start: b"a".to_vec(),
        end: b"z".to_vec(),
        reverse: true,
        last: Some(b"x".to_vec()),
        exhausted: false,
    }
    .close(&mut set);
    assert!(set.touches(&[w(b"x")]));
    assert!(!set.touches(&[w(b"w")]));

    let mut set = ReadSet::default();
    CursorRead {
        start: b"a".to_vec(),
        end: b"z".to_vec(),
        reverse: false,
        last: None,
        exhausted: true,
    }
    .close(&mut set);
    assert!(set.touches(&[w(b"y")]));
}
