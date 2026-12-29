//! Unit tests of finding `BlobRef`s in stored values and parsing blob ids.

use calimero_cbor::{Value, MAX_DEPTH};
use rand::{RngExt, SeedableRng};
use rand_chacha::ChaCha20Rng;

use super::*;

fn tagged(id: [u8; 32]) -> Vec<u8> {
    calimero_cbor::to_vec(&Value::Map(vec![(
        Value::Text("file".into()),
        Value::Tag(BLOB_REF_TAG, Box::new(Value::Bytes(id.to_vec()))),
    )]))
    .unwrap()
}

#[test]
fn a_tagged_reference_is_found_and_plain_bytes_are_not() {
    assert_eq!(blob_refs(&tagged([7; 32])), vec![[7; 32]]);
    let plain = calimero_cbor::to_vec(&Value::Bytes(vec![7; 32])).unwrap();
    assert!(blob_refs(&plain).is_empty());
    assert!(blob_refs(b"\xD9\xCA\x1B\x58\x20 not cbor").is_empty());
}

#[test]
fn blob_ids_are_lowercase_hex() {
    let id = "ab".repeat(32);
    assert_eq!(parse_blob_id(&id), Some([0xAB; 32]));
    assert_eq!(parse_blob_id(&"AB".repeat(32)), None);
    assert_eq!(parse_blob_id("ab"), None);
}

/// The reference [`blob_refs`] is held to: the whole value decoded, then walked.
fn by_tree(value: &[u8]) -> Option<Vec<[u8; 32]>> {
    fn collect(value: &Value, out: &mut Vec<[u8; 32]>) {
        match value {
            Value::Tag(BLOB_REF_TAG, inner) => {
                if let Value::Bytes(b) = inner.as_ref() {
                    if let Ok(id) = <[u8; 32]>::try_from(b.as_slice()) {
                        out.push(id);
                    }
                }
            }
            Value::Tag(_, inner) => collect(inner, out),
            Value::Array(items) => items.iter().for_each(|v| collect(v, out)),
            Value::Map(entries) => entries.iter().for_each(|(k, v)| {
                collect(k, out);
                collect(v, out);
            }),
            _ => {}
        }
    }
    let mut out = Vec::new();
    collect(&calimero_cbor::from_slice(value).ok()?, &mut out);
    Some(out)
}

/// Asserts `value` gives what the reference gives, and returns it (`None`: not CBOR). The
/// reader is also asked directly, as `blob_refs` skips a value without [`REF_HEAD`].
fn same_as_tree(value: &[u8]) -> Option<Vec<[u8; 32]>> {
    let want = by_tree(value);
    let read = calimero_cbor::tagged_bytes(value, BLOB_REF_TAG).ok();
    assert_eq!(read, want, "{value:02x?}");
    let headed = value.windows(REF_HEAD.len()).any(|w| w == REF_HEAD);
    let refs = want.clone().filter(|_| headed).unwrap_or_default();
    assert_eq!(blob_refs(value), refs, "{value:02x?}");
    want
}

/// `parts` one after another.
fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// A bare reference to `id`, repeated 32 times.
fn reference(id: u8) -> Vec<u8> {
    cat(&[&REF_HEAD, &[id; 32]])
}

#[test]
fn references_are_found_where_the_whole_value_has_them() {
    let (a, b) = (reference(1), reference(2));
    let found = |value: &[u8], ids: &[u8]| {
        let want = ids.iter().map(|id| [*id; 32]).collect();
        assert_eq!(same_as_tree(value), Some(want), "{value:02x?}");
    };
    found(&cat(&[&[0x83], &a, &b, &a]), &[1, 2, 1]);
    found(&cat(&[&[0x9f, 0x81], &b, &a, &[0xff]]), &[2, 1]);
    found(&cat(&[&[0xa2], &b, &a, &[0x01], &b]), &[2, 1, 2]);
    found(&cat(&[&[0xbf], &a, &b, &[0xff]]), &[1, 2]);
    found(&cat(&[&[0xc1, 0xd8, 0x20], &a]), &[1]);
    // Bytes after the first item are not read, whole or damaged.
    found(&cat(&[&a, &b]), &[1]);
    found(&cat(&[&a, &[0xff]]), &[1]);
    // An id in chunks is one id; beside a headed one, `blob_refs` reaches it too.
    let chunked = cat(&[
        &[0xd9, 0xca, 0x1b, 0x5f, 0x50],
        &[3; 16],
        &[0x50],
        &[3; 16],
        &[0xff],
    ]);
    found(&cat(&[&[0x82], &chunked, &a]), &[3, 1]);
    // The tag over a longer head is the same tag.
    let long = cat(&[&[0xda, 0, 0, 0xca, 0x1b, 0x58, 0x20], &[4; 32]]);
    found(&cat(&[&[0x82], &long, &a]), &[4, 1]);
}

#[test]
fn what_only_looks_like_a_reference_is_none() {
    let a = reference(1);
    let none = |value: &[u8]| assert_eq!(same_as_tree(value), Some(vec![]), "{value:02x?}");
    // An id of another length, or another item, under the tag.
    for len in [0_u8, 31, 33] {
        let id = vec![1; usize::from(len)];
        none(&cat(&[&[0xd9, 0xca, 0x1b, 0x58, len], &id]));
    }
    none(b"\xd9\xca\x1b\x05");
    // Under the tag but not directly: in an array, a map, another tag, or the tag again.
    none(&cat(&[&[0xd9, 0xca, 0x1b, 0x81], &a]));
    none(&cat(&[&[0xd9, 0xca, 0x1b, 0xa1], &a, &a]));
    none(&cat(&[&[0xd9, 0xca, 0x1b, 0xc1], &a]));
    none(&cat(&[&[0xd9, 0xca, 0x1b], &a]));
    // The head inside a byte string, and (its bytes are not UTF-8) refused inside text.
    none(&cat(&[&[0x58, 37], &a]));
    assert_eq!(same_as_tree(&cat(&[&[0x78, 37], &a])), None);
}

/// Damage anywhere in the item answers no reference, even one read before it.
#[test]
fn a_damaged_value_refers_to_nothing() {
    let a = reference(1);
    let whole = cat(&[&[0x82], &a, &a]);
    for cut in 0..whole.len() {
        assert_eq!(same_as_tree(&whole[..cut]), None, "cut at {cut}");
    }
    let past_i128 = cat(&[&[0xc2, 0x50], &[0xff; 16]]);
    for bad in [&[0xff][..], &[0x1c], &[0xe0], &[0x61, 0xff], &past_i128] {
        assert_eq!(same_as_tree(&cat(&[&[0x82], &a, bad])), None);
        // Also in what the tag holds, which is searched for nothing.
        let under = cat(&[&[0x82], &a, &[0xd9, 0xca, 0x1b, 0x81], bad]);
        assert_eq!(same_as_tree(&under), None);
    }
}

#[test]
fn nesting_is_refused_at_the_same_depth() {
    let a = reference(1);
    for open in [&[0x81][..], &[0xc1], &[0xa1, 0x00]] {
        let nested = |n: usize| cat(&[&open.repeat(n), &a]);
        // The reference's own tag is the last level.
        assert_eq!(same_as_tree(&nested(MAX_DEPTH - 1)), Some(vec![[1; 32]]));
        assert_eq!(same_as_tree(&nested(MAX_DEPTH)), None);
    }
}

/// Appends a random item to `out`, in every form the decoder reads: indefinite lengths,
/// big integers past `i128`, references whole, in chunks and of a wrong length.
fn random_item(rng: &mut ChaCha20Rng, depth: u32, out: &mut Vec<u8>) {
    let kinds = if depth == 0 { 10 } else { 16 };
    let few = rng.random_range(0..4_u8);
    match rng.random_range(0..kinds) {
        0 => out.push(rng.random_range(0..24)),
        1 => out.extend([0x39, rng.random(), rng.random()]),
        2 => out.extend([0xfb, 0x3f, 0xf8, 0, 0, 0, 0, 0, 0]),
        3 => out.extend([0xf4_u8, 0xf5, 0xf6, 0xf7].get(usize::from(few))),
        4 => out.extend([0x62, 0xc3, 0xa9]),
        5 => out.extend([0x7f, 0x61, b'x', 0xff]),
        6 => {
            let len = rng.random_range(1..=17_u8);
            out.extend([0xc2 + few % 2, 0x40 + len]);
            out.extend((0..len).map(|_| rng.random::<u8>()));
        }
        7 => out.extend(cat(&[&[0x58, 37], &reference(few)])),
        8 => out.extend(reference(few)),
        9 => {
            let half = rng.random_range(15..=17_u8);
            out.extend([0xd9, 0xca, 0x1b, 0x5f, 0x50]);
            out.extend([few; 16]);
            out.push(0x40 + half);
            out.extend(vec![few; usize::from(half)]);
            out.push(0xff);
        }
        kind @ 10..=13 => {
            let map = kind % 2 == 1;
            let endless = kind >= 12;
            let major = if map { 0xa0 } else { 0x80 };
            out.push(major + if endless { 31 } else { few });
            for _ in 0..few * (1 + u8::from(map)) {
                random_item(rng, depth - 1, out);
            }
            out.extend(endless.then_some(0xff));
        }
        14 => {
            out.extend([0xd9, 0xca, 0x1b]);
            random_item(rng, depth - 1, out);
        }
        _ => {
            out.push(0xc0 + few);
            random_item(rng, depth - 1, out);
        }
    }
}

#[test]
fn random_and_damaged_values_read_as_the_whole_value_does() {
    let mut rng = ChaCha20Rng::seed_from_u64(7);
    let (mut held, mut refused) = (0, 0);
    for _ in 0..100_000 {
        let mut value = vec![0x82];
        random_item(&mut rng, 5, &mut value);
        random_item(&mut rng, 5, &mut value);
        for damaged in [false, true] {
            if damaged {
                let at = rng.random_range(0..value.len());
                match rng.random_range(0..3) {
                    0 => value[at] = rng.random(),
                    1 => value.truncate(at),
                    _ => value.insert(at, rng.random()),
                }
            }
            match same_as_tree(&value) {
                Some(refs) => held += usize::from(!refs.is_empty()),
                None => refused += 1,
            }
        }
    }
    assert!(held > 20_000 && refused > 20_000, "{held} {refused}");
}
