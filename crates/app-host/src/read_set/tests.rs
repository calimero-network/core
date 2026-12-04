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

#[test]
fn table_records_cover_the_table_and_nothing_else() {
    let (start, end) = table_records(0, "notes");
    let mut set = ReadSet::default();
    set.range(start.clone(), end);
    let mut record = start.clone();
    record.extend_from_slice(b"\x30key\x00\x00");
    assert!(set.touches_key(&record));
    let (other, _) = table_records(0, "notesx");
    assert!(!set.touches_key(&other));
    let (meta, _) = table_records(0, "notes");
    let mut index = meta[..meta.len() - 3].to_vec();
    index.extend_from_slice(&[b'i', 0x00, 0x00]);
    assert!(!set.touches_key(&index));
}

#[test]
fn a_table_name_with_a_nul_is_escaped_as_the_sdk_encodes_it() {
    let (start, end) = table_records(1, "a\0b");
    let mut want = 1u64.to_be_bytes().to_vec();
    want.extend_from_slice(&[
        0x30, b'a', 0x00, 0xFF, b'b', 0x00, 0x00, 0x30, b'r', 0x00, 0x00,
    ]);
    assert_eq!(start, want);
    let mut set = ReadSet::default();
    set.range(start.clone(), end);
    let mut record = start;
    record.extend_from_slice(&[0x30, b'k', 0x00, 0x00]);
    assert!(set.touches_key(&record));
    // Table "a"'s records end its name where "a\0b" escapes the nul.
    let (a, _) = table_records(1, "a");
    assert!(!set.touches_key(&a));
}
