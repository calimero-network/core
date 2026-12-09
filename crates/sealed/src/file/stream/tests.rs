//! Tests of the stream record and reader.

use sha2::{Digest, Sha256};

use super::*;

fn plaintext(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn read_in(wire: &[u8], split: usize) -> EyreResult<(Vec<u8>, u64)> {
    let (mut reader, mut out) = (StreamReader::new(), Vec::new());
    for chunk in wire.chunks(split) {
        reader.push(chunk, &mut out)?;
    }
    let (size, _sha256) = reader.finish()?;
    Ok((out, size))
}

#[test]
fn a_stream_reads_back_whole_and_ranged_however_it_is_split() {
    let (a, b) = (plaintext(1000), plaintext(700));
    let wire = stream_wire(&[(&a, 0, 1000), (&b, 100, 200)]);
    let want = [a.clone(), b[100..300].to_vec()].concat();
    for split in [1, 7, 64, wire.len()] {
        assert_eq!(
            read_in(&wire, split).unwrap(),
            (want.clone(), 1200),
            "{split}"
        );
    }
}

#[test]
fn a_corrupted_segment_a_truncated_stream_and_a_bad_trailer_are_each_refused() {
    let a = plaintext(1000);
    let wire = stream_wire(&[(&a, 0, 1000)]);
    let head = wire.len() - 1000 - 32;
    let mut corrupt = wire.clone();
    corrupt[head + 5] ^= 1;
    let e = read_in(&corrupt, 100).unwrap_err().to_string();
    assert!(e.contains("not the one the stream lists"), "{e}");
    for cut in [3, head, head + 500, wire.len() - 1] {
        let e = read_in(&wire[..cut], 100).unwrap_err().to_string();
        assert!(e.contains("before its trailer"), "{cut}: {e}");
    }
    let mut trailer = wire.clone();
    *trailer.last_mut().unwrap() ^= 1;
    let e = read_in(&trailer, 100).unwrap_err().to_string();
    assert!(e.contains("trailer"), "{e}");
    let mut long = wire;
    long.push(0);
    let e = read_in(&long, 100).unwrap_err().to_string();
    assert!(e.contains("past its trailer"), "{e}");
}

#[test]
fn a_ranged_piece_is_covered_by_the_trailer_alone() {
    let a = plaintext(1000);
    let wire = stream_wire(&[(&a, 10, 20)]);
    let at = wire.len() - 32 - 20;
    let mut corrupt = wire;
    corrupt[at] ^= 1;
    let e = read_in(&corrupt, 100).unwrap_err().to_string();
    assert!(e.contains("trailer"), "{e}");
}

#[test]
fn a_record_that_does_not_add_up_is_refused() {
    let a = plaintext(100);
    let good = StreamPiece {
        segment: hex::encode(Sha256::digest(&a)),
        segment_len: 100,
        offset: 0,
        len: 100,
    };
    let bad_pieces = [
        StreamPiece {
            len: 0,
            ..good.clone()
        },
        StreamPiece {
            offset: 1,
            ..good.clone()
        },
        StreamPiece {
            offset: u64::MAX,
            ..good.clone()
        },
        StreamPiece {
            segment: "zz".into(),
            ..good.clone()
        },
        StreamPiece {
            segment_len: SEGMENT_BYTES as u64 + 1,
            ..good.clone()
        },
    ];
    for piece in bad_pieces {
        let head = StreamRecord {
            size: piece.len,
            pieces: vec![piece],
            manifest: None,
        }
        .head()
        .unwrap();
        assert!(StreamReader::new().push(&head, &mut Vec::new()).is_err());
    }
    for (size, pieces) in [(99, vec![good.clone()]), (0, Vec::new())] {
        let head = StreamRecord {
            size,
            pieces,
            manifest: None,
        }
        .head()
        .unwrap();
        assert!(StreamReader::new().push(&head, &mut Vec::new()).is_err());
    }
    let over = (MAX_STREAM_RECORD_BYTES as u32 + 1).to_be_bytes();
    assert!(StreamReader::new().push(&over, &mut Vec::new()).is_err());
}

const SEG: u64 = SEGMENT_BYTES as u64;

fn segments(n: usize) -> Vec<String> {
    (0..n).map(|k| format!("{k:064x}")).collect()
}

fn spans(pieces: &[StreamPiece]) -> Vec<(u64, u64, u64)> {
    pieces
        .iter()
        .map(|p| (p.segment_len, p.offset, p.len))
        .collect()
}

#[test]
fn a_whole_file_is_all_its_segments_and_a_range_only_what_it_covers() {
    let size = 2 * SEG + 10;
    let whole = pieces_of(size, &segments(3), None).unwrap();
    assert_eq!(spans(&whole), [(SEG, 0, SEG), (SEG, 0, SEG), (10, 0, 10)]);
    let inside = pieces_of(size, &segments(3), Some((5, 9))).unwrap();
    assert_eq!(spans(&inside), [(SEG, 5, 4)]);
    let across = pieces_of(size, &segments(3), Some((SEG - 3, 2 * SEG + 2))).unwrap();
    assert_eq!(
        across.iter().map(|p| (p.offset, p.len)).collect::<Vec<_>>(),
        [(SEG - 3, 3), (0, SEG), (0, 2)]
    );
    let last = pieces_of(size, &segments(3), Some((2 * SEG + 9, size))).unwrap();
    assert_eq!(spans(&last), [(10, 9, 1)]);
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
        assert!(
            pieces_of(size, &segments(2), Some(range)).is_err(),
            "{range:?}"
        );
    }
    assert!(pieces_of(size, &segments(1), None).is_err());
    assert!(pieces_of(size, &segments(3), None).is_err());
}

#[test]
fn an_empty_file_is_the_one_piece_of_its_empty_segment() {
    let empty = hex::encode(Sha256::digest([]));
    let pieces = pieces_of(0, std::slice::from_ref(&empty), None).unwrap();
    assert_eq!(spans(&pieces), [(0, 0, 0)]);
    assert_eq!(pieces[0].segment, empty);
    for (segments, range) in [
        (Vec::new(), None),
        (segments(2), None),
        (vec![empty], Some((0, 0))),
    ] {
        assert!(pieces_of(0, &segments, range).is_err());
    }
}

#[test]
fn an_empty_file_reads_back_empty_and_only_as_its_empty_segment() {
    let wire = stream_wire(&[(b"", 0, 0)]);
    for split in [1, 7, wire.len()] {
        assert_eq!(read_in(&wire, split).unwrap(), (Vec::new(), 0), "{split}");
    }
    let record = StreamRecord {
        size: 0,
        pieces: vec![StreamPiece {
            segment: hex::encode(Sha256::digest(b"x")),
            segment_len: 0,
            offset: 0,
            len: 0,
        }],
        manifest: None,
    };
    let mut lying = record.head().unwrap();
    lying.extend_from_slice(&Sha256::digest([]));
    let e = read_in(&lying, 100).unwrap_err().to_string();
    assert!(e.contains("not the one the stream lists"), "{e}");
}

#[test]
fn a_refusal_says_whether_the_record_or_the_bytes_failed() {
    let a = plaintext(1000);
    let wire = stream_wire(&[(&a, 0, 1000)]);
    let fault = |wire: &[u8]| {
        read_in(wire, 100)
            .unwrap_err()
            .downcast::<StreamFault>()
            .unwrap()
    };
    let head = wire.len() - 1000 - 32;
    let mut corrupt = wire.clone();
    corrupt[head + 5] ^= 1;
    assert!(matches!(fault(&corrupt), StreamFault::Tampered(_)));
    assert!(matches!(
        fault(&wire[..wire.len() - 1]),
        StreamFault::Tampered(_)
    ));
    let mut not_a_record = wire;
    not_a_record[4] = b'x';
    assert!(matches!(fault(&not_a_record), StreamFault::BadAnswer(_)));
}
