//! Tests of the streamed answer: its pieces, load limits and time limits.

use super::*;

const SEG: u64 = SEGMENT_BYTES as u64;

fn segments(n: usize) -> Vec<String> {
    (0..n).map(|k| format!("{k:064x}")).collect()
}

fn spans(pieces: &[StreamPiece]) -> Vec<(String, u64, u64)> {
    let name = |p: &StreamPiece| p.segment.trim_start_matches('0').to_owned();
    pieces.iter().map(|p| (name(p), p.offset, p.len)).collect()
}

#[test]
fn a_whole_file_is_all_its_segments_and_a_range_only_what_it_covers() {
    let size = 2 * SEG + 10;
    let whole = pieces_of(size, &segments(3), None).unwrap();
    assert_eq!(
        whole
            .iter()
            .map(|p| (p.segment_len, p.offset, p.len))
            .collect::<Vec<_>>(),
        [(SEG, 0, SEG), (SEG, 0, SEG), (10, 0, 10)]
    );
    let inside = pieces_of(size, &segments(3), Some((5, 9))).unwrap();
    assert_eq!(spans(&inside), [(String::new(), 5, 4)]);
    let across = pieces_of(size, &segments(3), Some((SEG - 3, 2 * SEG + 2))).unwrap();
    assert_eq!(
        across.iter().map(|p| (p.offset, p.len)).collect::<Vec<_>>(),
        [(SEG - 3, 3), (0, SEG), (0, 2)]
    );
    let last = pieces_of(size, &segments(3), Some((2 * SEG + 9, size))).unwrap();
    assert_eq!(
        last.iter()
            .map(|p| (p.segment_len, p.offset, p.len))
            .collect::<Vec<_>>(),
        [(10, 9, 1)]
    );
}

#[test]
fn an_empty_inverted_or_outside_range_and_a_record_that_does_not_fit_are_refused() {
    let size = SEG + 1;
    for range in [
        (3, 3),
        (4, 3),
        (0, size + 1),
        (size, size + 1),
        (u64::MAX - 1, u64::MAX),
    ] {
        let e = pieces_of(size, &segments(2), Some(range)).unwrap_err();
        assert_eq!(e.status, 500, "{range:?}");
    }
    assert!(pieces_of(size, &segments(1), None).is_err());
    assert!(pieces_of(size, &segments(3), None).is_err());
}

fn piece(segment: usize, len: u64) -> StreamPiece {
    StreamPiece {
        segment: format!("{segment:064x}"),
        segment_len: SEG,
        offset: 0,
        len,
    }
}

#[test]
fn an_answer_loading_far_more_than_it_sends_is_refused_and_ordinary_ones_are_served() {
    let sparse: Vec<_> = (0..1024).map(|k| piece(k, 1)).collect();
    let e = excess_loads(&sparse, 1024).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (422, "STREAM_TOO_SPARSE"));
    let few: Vec<_> = (0..4).map(|k| piece(k, 1)).collect();
    excess_loads(&few, 4).expect("within the slack");
    let whole: Vec<_> = (0..1024).map(|k| piece(k, SEG)).collect();
    assert_eq!(
        excess_loads(&whole, 1024 * SEG).unwrap(),
        0,
        "a large object sends what it loads"
    );
    let one_segment: Vec<_> = (0..1024).map(|k| piece(0, 1 + k)).collect();
    excess_loads(&one_segment, 1).expect("many ranges of one segment load it once");
    excess_loads(&[piece(0, 1)], 1).expect("a range inside one segment");
}

#[test]
fn ranges_alternating_between_two_segments_are_charged_for_every_load() {
    let alternating: Vec<_> = (0..1024).map(|k| piece(k % 2, 1)).collect();
    let e = excess_loads(&alternating, 1024).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (422, "STREAM_TOO_SPARSE"));
    let few: Vec<_> = (0..4).map(|k| piece(k % 2, 1)).collect();
    excess_loads(&few, 4).expect("a few reloads are within the slack");
    let runs: Vec<_> = (0..1024).map(|k| piece(k / 512, 1)).collect();
    excess_loads(&runs, 1024).expect("two runs load two segments");
}

#[test]
fn a_segment_of_a_scoped_file_is_cut_when_its_scope_is_gone_and_others_are_not() {
    let seal: FileSeal = serde_json::from_value(serde_json::json!({
        "sha256": "", "segments": ["aa"], "scope": "run"
    }))
    .unwrap();
    let scoped = Scoped::from([("aa".to_owned(), Arc::new(seal))]);
    assert!(scope_cut(&scoped, "aa", |_| true));
    assert!(!scope_cut(&scoped, "aa", |_| false));
    assert!(!scope_cut(&scoped, "bb", |_| true), "a file with no scope");
}

#[test]
fn no_stream_holds_its_slot_longer_than_the_cap_however_large_it_is() {
    assert_eq!(deadline_for(0), DEADLINE_FLOOR);
    assert_eq!(
        deadline_for(MIN_RATE),
        DEADLINE_FLOOR + Duration::from_secs(1)
    );
    assert_eq!(deadline_for(16 << 30), DEADLINE_CAP);
    assert_eq!(deadline_for(u64::MAX), DEADLINE_CAP);
}
