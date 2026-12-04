//! Generates `tests/fixtures/stream-vectors.json`, the streamed-view answers mero-js tests its
//! reader against, and checks `StreamReader` accepts or refuses each as the file says.
//! `UPDATE_STREAM_VECTORS=1 cargo test -p calimero-client --test stream_vectors` rewrites the
//! file; without it the test fails while the committed file differs from what is built now.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::path::PathBuf;

use calimero_sealed::file::{stream_wire, StreamPiece, StreamReader, StreamRecord};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const UPDATE_VAR: &str = "UPDATE_STREAM_VECTORS"; // set to rewrite the committed file

struct Vector {
    name: &'static str,
    wire: Vec<u8>,
    /// The bytes a reader passes on and the stream's SHA-256, for an answer that is whole and true.
    plaintext: Option<Vec<u8>>,
}

fn valid() -> Vec<u8> {
    stream_wire(&[(b"hello ", 0, 6), (b"world", 0, 5), (b"abcdef", 1, 3)])
}

/// `wire` with the byte at `at` (counted from the end if negative) flipped.
fn flipped(mut wire: Vec<u8>, at: isize) -> Vec<u8> {
    let i = usize::try_from(at).unwrap_or_else(|_| wire.len() - at.unsigned_abs());
    wire[i] ^= 1;
    wire
}

/// A record whose pieces add up to less than the size it names.
fn size_mismatch() -> Vec<u8> {
    let record = StreamRecord {
        size: 3,
        pieces: vec![StreamPiece {
            segment: hex::encode(Sha256::digest(b"ab")),
            segment_len: 2,
            offset: 0,
            len: 2,
        }],
        manifest: None,
    };
    let mut wire = record.head().unwrap();
    wire.extend_from_slice(b"ab");
    wire.extend_from_slice(&Sha256::digest(b"ab"));
    wire
}

/// `wire` with its trailer made the SHA-256 of the bytes it now carries, so only a segment hash can refuse it.
fn retrailed(mut wire: Vec<u8>, body_start: usize) -> Vec<u8> {
    let end = wire.len() - 32;
    let trailer = Sha256::digest(&wire[body_start..end]);
    wire[end..].copy_from_slice(&trailer);
    wire
}

fn vectors() -> Vec<Vector> {
    let wire = valid();
    let body_start = wire.len() - 32 - "hello worldbcd".len();
    let mut extra = wire.clone();
    extra.push(0);
    vec![
        Vector {
            name: "valid",
            wire: wire.clone(),
            plaintext: Some(b"hello worldbcd".to_vec()),
        },
        Vector {
            name: "empty",
            wire: stream_wire(&[(b"", 0, 0)]),
            plaintext: Some(Vec::new()),
        },
        Vector {
            name: "bad_segment_hash",
            wire: retrailed(
                flipped(wire.clone(), isize::try_from(body_start).unwrap()),
                body_start,
            ),
            plaintext: None,
        },
        Vector {
            name: "bad_trailer",
            wire: flipped(wire.clone(), -1),
            plaintext: None,
        },
        Vector {
            name: "ranged_bytes_altered",
            wire: flipped(wire.clone(), -33),
            plaintext: None,
        },
        Vector {
            name: "no_trailer",
            wire: wire[..wire.len() - 32].to_vec(),
            plaintext: None,
        },
        Vector {
            name: "truncated_in_body",
            wire: wire[..body_start + 4].to_vec(),
            plaintext: None,
        },
        Vector {
            name: "truncated_in_record",
            wire: wire[..10].to_vec(),
            plaintext: None,
        },
        Vector {
            name: "record_size_mismatch",
            wire: size_mismatch(),
            plaintext: None,
        },
        Vector {
            name: "bytes_after_trailer",
            wire: extra,
            plaintext: None,
        },
    ]
}

impl Vector {
    fn json(&self) -> Value {
        let mut v = json!({ "name": self.name, "wire": hex::encode(&self.wire), "ok": self.plaintext.is_some() });
        if let Some(plain) = &self.plaintext {
            v["bytes"] = hex::encode(plain).into();
            v["sha256"] = hex::encode(Sha256::digest(plain)).into();
        }
        v
    }

    /// What a reader fed `wire` in pieces of `chunk` bytes passes on, or that it refused.
    fn read(&self, chunk: usize) -> Option<(Vec<u8>, [u8; 32])> {
        let (mut reader, mut out) = (StreamReader::new(), Vec::new());
        for piece in self.wire.chunks(chunk) {
            reader.push(piece, &mut out).ok()?;
        }
        let (size, sha) = reader.finish().ok()?;
        assert_eq!(size, out.len() as u64);
        Some((out, sha))
    }
}

#[test]
fn the_committed_file_is_what_core_produces() {
    let all: Vec<Value> = vectors().iter().map(Vector::json).collect();
    let mut text = serde_json::to_string_pretty(&json!({ "vectors": all })).unwrap();
    text.push('\n');
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stream-vectors.json");
    if std::env::var_os(UPDATE_VAR).is_some() {
        std::fs::write(&path, &text).unwrap();
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == text,
        "{} differs from what core produces; run `{UPDATE_VAR}=1 cargo test -p calimero-client --test stream_vectors` and refresh mero-js's copy",
        path.display()
    );
}

#[test]
fn the_reader_takes_the_true_answers_and_refuses_the_rest_however_they_arrive() {
    for v in vectors() {
        for chunk in [usize::MAX, 1, 7] {
            let read = v.read(chunk.min(v.wire.len().max(1)));
            match &v.plaintext {
                Some(plain) => {
                    let (out, sha) = read.unwrap_or_else(|| panic!("{} was refused", v.name));
                    assert_eq!(&out, plain, "{}", v.name);
                    assert_eq!(
                        sha.as_slice(),
                        Sha256::digest(plain).as_slice(),
                        "{}",
                        v.name
                    );
                }
                None => assert!(read.is_none(), "{} was taken", v.name),
            }
        }
    }
}
