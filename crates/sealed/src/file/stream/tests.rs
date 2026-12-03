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
