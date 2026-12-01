//! The codec against the encoder the SDK stored every value with before it (ciborium, its
//! value tree canonicalised): the same bytes for every value, and the same reading of them.
//! A difference here would move a `Frozen` address or a state digest.
#![allow(clippy::unwrap_used, reason = "a test's panic is its report")]

use std::collections::{BTreeMap, HashMap};

use calimero_cbor::{from_slice, to_vec, to_vec_in_order, Error, Tagged, Value, MAX_DEPTH};
use serde::{Deserialize, Serialize};

/// The SDK's encoder before this crate, as it was: serialize into a ciborium tree, sort every
/// map by its encoded keys, write the tree.
fn reference<T: Serialize + ?Sized>(value: &T) -> Option<Vec<u8>> {
    fn canonical(value: ciborium::Value) -> Option<ciborium::Value> {
        use ciborium::Value as V;
        Some(match value {
            V::Float(f) if f.is_nan() => return None,
            V::Array(items) => V::Array(items.into_iter().map(canonical).collect::<Option<_>>()?),
            V::Tag(tag, inner) => V::Tag(tag, Box::new(canonical(*inner)?)),
            V::Map(entries) => {
                let mut keyed = Vec::new();
                for (k, v) in entries {
                    let k = canonical(k)?;
                    let mut encoded = Vec::new();
                    ciborium::into_writer(&k, &mut encoded).ok()?;
                    keyed.push((encoded, k, canonical(v)?));
                }
                keyed.sort_by(|a, b| a.0.cmp(&b.0));
                V::Map(keyed.into_iter().map(|(_, k, v)| (k, v)).collect())
            }
            other => other,
        })
    }
    let tree = canonical(ciborium::Value::serialized(value).ok()?)?;
    let mut out = Vec::new();
    ciborium::into_writer(&tree, &mut out).ok()?;
    Some(out)
}

/// A seeded xorshift, so a failure replays.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A random item: every major type, integers of every width, floats of every width,
/// infinities, tags, text and integer map keys, nesting up to `depth`.
fn random(rng: &mut Rng, depth: u32) -> ciborium::Value {
    use ciborium::Value as V;
    let kinds = if depth == 0 { 7 } else { 10 };
    match rng.below(kinds) {
        0 => V::Integer((rng.next() >> rng.below(64)).into()),
        1 => V::Integer(
            (-i128::from(rng.next() >> rng.below(64)) - 1)
                .try_into()
                .unwrap(),
        ),
        2 => V::Float(match rng.below(5) {
            0 => rng.below(4000) as f64 / 8.0,
            1 => f64::from(rng.below(1 << 20) as f32 / 7.0),
            2 => rng.next() as f64 / 3.0,
            3 => -f64::from(f32::MIN_POSITIVE) * rng.below(100) as f64,
            _ => [f64::INFINITY, f64::NEG_INFINITY, -0.0, 6.0e-8, 65504.0][rng.below(5) as usize],
        }),
        3 => V::Text(format!("t{}é", rng.below(100_000))),
        4 => V::Bytes((0..rng.below(40)).map(|_| rng.next() as u8).collect()),
        5 => V::Bool(rng.below(2) == 0),
        6 => V::Null,
        7 => V::Array((0..rng.below(5)).map(|_| random(rng, depth - 1)).collect()),
        8 => V::Map(
            (0..rng.below(5))
                .map(|_| {
                    let key = if rng.below(3) == 0 {
                        V::Integer(rng.below(1000).into())
                    } else {
                        V::Text(format!("k{}", rng.below(50)))
                    };
                    (key, random(rng, depth - 1))
                })
                .collect(),
        ),
        _ => V::Tag(rng.below(60_000), Box::new(random(rng, depth - 1))),
    }
}

/// 50,000 random items: the codec writes the reference's bytes for each, reads them back to
/// the same item, and writes that again unchanged.
#[test]
fn random_values_encode_to_the_references_bytes_and_read_back() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for i in 0..50_000 {
        let item = random(&mut rng, 4);
        let want = reference(&item).unwrap();
        assert_eq!(to_vec(&item).unwrap(), want, "item {i}: {item:?}");
        let ours: Value = from_slice(&want).unwrap();
        assert_eq!(to_vec(&ours).unwrap(), want, "item {i} read back: {ours:?}");
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Kind {
    Plain,
    Pinned(u32),
    Moved { from: String, at_ms: u64 },
    Pair(i8, Option<bool>),
}

/// An app's value with what serde gives a type: fields renamed, options, nested maps with
/// text and integer keys, enums of each shape, floats, bytes, tuples, units.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Post {
    id: u64,
    author: String,
    body: String,
    tags: Vec<String>,
    edited_ms: Option<u64>,
    votes: BTreeMap<String, i64>,
    by_hour: BTreeMap<u32, u16>,
    score: f64,
    ratio: f32,
    kind: Kind,
    raw: serde_bytes_like::Bytes,
    pair: (i32, String),
    nothing: (),
    deep: Vec<Option<Vec<Kind>>>,
}

/// A byte string field (what `serde_bytes` does), without the crate.
mod serde_bytes_like {
    #[derive(Clone, Debug, PartialEq)]
    pub struct Bytes(pub Vec<u8>);

    impl serde::Serialize for Bytes {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_bytes(&self.0)
        }
    }

    impl<'de> serde::Deserialize<'de> for Bytes {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl serde::de::Visitor<'_> for V {
                type Value = Bytes;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("bytes")
                }
                fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Bytes, E> {
                    Ok(Bytes(v.to_vec()))
                }
            }
            d.deserialize_bytes(V)
        }
    }
}

fn post(rng: &mut Rng, i: u64) -> Post {
    let kinds = [
        Kind::Plain,
        Kind::Pinned(rng.below(9) as u32),
        Kind::Moved {
            from: format!("room{i}"),
            at_ms: rng.next(),
        },
        Kind::Pair(
            -(rng.below(100) as i8),
            (!i.is_multiple_of(3)).then_some(i.is_multiple_of(2)),
        ),
    ];
    Post {
        id: i,
        author: format!("acc_{:032x}", rng.next()),
        body: "lorem ipsum ".repeat(rng.below(30) as usize),
        tags: (0..rng.below(5)).map(|t| format!("tag{t}")).collect(),
        edited_ms: i.is_multiple_of(3).then(|| rng.next()),
        votes: (0..rng.below(6))
            .map(|v| (format!("acc{v}"), v as i64 - 3))
            .collect(),
        by_hour: (0..rng.below(6))
            .map(|h| (h as u32 * 300, rng.next() as u16))
            .collect(),
        score: [0.5, 1.0 / 3.0, -2.25, 1e300, 0.0][rng.below(5) as usize],
        ratio: [0.25_f32, 0.1, 3.0][rng.below(3) as usize],
        kind: kinds[rng.below(4) as usize].clone(),
        raw: serde_bytes_like::Bytes((0..rng.below(20)).map(|b| b as u8).collect()),
        pair: (-(rng.below(1000) as i32), String::new()),
        nothing: (),
        deep: vec![None, Some(vec![kinds[0].clone(), kinds[1].clone()])],
    }
}

/// Typed values: the reference's bytes, and both decoders read them to the same value.
#[test]
fn typed_values_encode_to_the_references_bytes_and_read_back() {
    let mut rng = Rng(7);
    for i in 0..5_000 {
        let p = post(&mut rng, i);
        let want = reference(&p).unwrap();
        assert_eq!(to_vec(&p).unwrap(), want, "post {i}");
        assert_eq!(from_slice::<Post>(&want).unwrap(), p, "post {i}");
        assert_eq!(
            ciborium::from_reader::<Post, _>(want.as_slice()).unwrap(),
            p
        );
    }
}

/// A `HashMap`'s entries come in any order; the bytes do not depend on it.
#[test]
fn a_hash_maps_bytes_do_not_depend_on_its_order() {
    let mut a = HashMap::new();
    let mut b = HashMap::new();
    for k in 0..200 {
        let _ = a.insert(format!("key{k}"), k);
    }
    for k in (0..200).rev() {
        let _ = b.insert(format!("key{k}"), k);
    }
    assert_eq!(to_vec(&a).unwrap(), to_vec(&b).unwrap());
    assert_eq!(to_vec(&a).unwrap(), reference(&a).unwrap());
}

/// A NaN is refused, anywhere in a value, as before.
#[test]
fn a_nan_is_refused() {
    assert!(matches!(to_vec(&f64::NAN), Err(Error::Nan)));
    assert!(matches!(to_vec(&vec![1.0, f64::NAN]), Err(Error::Nan)));
    assert!(reference(&vec![1.0, f64::NAN]).is_none());
}

/// A required tag: written as the reference writes ciborium's, read only under its number.
#[test]
fn a_tagged_value_is_the_tag_then_the_item() {
    let blob = Tagged::<Value, 0xCA1B>(Value::Bytes(vec![7; 32]));
    let want = reference(&ciborium::tag::Required::<ciborium::Value, 0xCA1B>(
        ciborium::Value::Bytes(vec![7; 32]),
    ))
    .unwrap();
    assert_eq!(to_vec(&blob).unwrap(), want);
    assert_eq!(from_slice::<Tagged<Value, 0xCA1B>>(&want).unwrap(), blob);
    assert!(
        from_slice::<Tagged<Value, 0xCA1C>>(&want).is_err(),
        "another tag"
    );
    assert!(
        from_slice::<Tagged<Value, 0xCA1B>>(&to_vec(&Value::Bytes(vec![7; 32])).unwrap()).is_err(),
        "no tag"
    );
    // A field of another type reads the item and skips the tag, as ciborium did.
    let mut plain = from_slice::<Vec<u8>>(&want).unwrap();
    plain.retain(|b| *b == 7);
    assert_eq!(plain.len(), 32);
}

/// What other writers may have stored still reads as it did with ciborium: indefinite lengths,
/// `undefined`, big integers, tags before a typed field, a byte string as a `Vec<u8>`, and
/// bytes after the item.
#[test]
fn what_ciborium_read_reads_the_same() {
    #[derive(Deserialize, Debug, PartialEq)]
    struct S {
        a: Option<u64>,
        b: Vec<u8>,
        c: String,
        d: i128,
    }
    // {"a": undefined, "b": h'0102' (indefinite, two chunks), "c": "x" "y" (indefinite),
    //  "d": tag 3 over h'01 00..' (= -2^64 - 1)} as an indefinite map, then trailing bytes.
    let mut bytes = vec![
        0xbf, 0x61, b'a', 0xf7, 0x61, b'b', 0x5f, 0x41, 1, 0x41, 2, 0xff,
    ];
    bytes.extend_from_slice(&[0x61, b'c', 0x7f, 0x61, b'x', 0x61, b'y', 0xff]);
    bytes.extend_from_slice(&[0x61, b'd', 0xc3, 0x49, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0xff]);
    bytes.extend_from_slice(&[0x01, 0x02]);
    let want = S {
        a: None,
        b: vec![1, 2],
        c: "xy".into(),
        d: -(1 << 64) - 1,
    };
    assert_eq!(from_slice::<S>(&bytes).unwrap(), want);
    assert_eq!(
        ciborium::from_reader::<S, _>(bytes.as_slice()).unwrap(),
        want
    );
    // A tag before a typed field is skipped.
    assert_eq!(from_slice::<u64>(&[0xd8, 0x20, 0x05]).unwrap(), 5);
    // A half-width float reads as the f64 it is.
    assert_eq!(from_slice::<f64>(&[0xf9, 0x3e, 0x00]).unwrap(), 1.5);
}

/// Input from outside never panics, allocates past itself or recurses without bound: a
/// truncated item, a length past the input, deep nesting.
#[test]
fn malformed_input_is_refused_not_trusted() {
    assert!(from_slice::<Value>(&[]).is_err());
    assert!(from_slice::<Value>(&[0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_err());
    assert!(from_slice::<Value>(&[0x9b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_err());
    assert!(
        from_slice::<Value>(&[0x1c]).is_err(),
        "a reserved additional value"
    );
    assert!(from_slice::<Value>(&[0xff]).is_err(), "a lone break");
    assert!(
        from_slice::<Value>(&[0x7f, 0x41, 0x00, 0xff]).is_err(),
        "bytes inside text"
    );
    let deep = vec![0x81; MAX_DEPTH + 1];
    assert!(matches!(from_slice::<Value>(&deep), Err(Error::TooDeep)));
    let mut ok = vec![0x81; MAX_DEPTH - 1];
    ok.push(0x00);
    assert!(from_slice::<Value>(&ok).is_ok());
}

/// Valid items with a byte changed, cut short or extended: the codec never panics, and where
/// both it and ciborium read an item, it is the same item.
#[test]
fn corrupted_input_reads_as_ciborium_reads_it_or_not_at_all() {
    let mut rng = Rng(42);
    for _ in 0..20_000 {
        let mut bytes = reference(&random(&mut rng, 3)).unwrap();
        match rng.below(3) {
            0 if !bytes.is_empty() => {
                let at = rng.below(bytes.len() as u64) as usize;
                bytes[at] = rng.next() as u8;
            }
            1 => bytes.truncate(rng.below(bytes.len() as u64 + 1) as usize),
            _ => bytes.push(rng.next() as u8),
        }
        let ours = from_slice::<Value>(&bytes);
        let theirs = ciborium::from_reader::<ciborium::Value, _>(bytes.as_slice());
        if let (Ok(ours), Ok(theirs)) = (ours, theirs) {
            if let Some(want) = reference(&theirs) {
                // NaN aside (which neither writes), the same item.
                assert_eq!(to_vec(&ours).ok(), Some(want), "{bytes:02x?}");
            }
        }
    }
}

/// In order, the same items in the value's own order: each reads back to the value, and
/// sorted again is the deterministic encoding.
#[test]
fn in_order_bytes_hold_the_same_value() {
    let mut rng = Rng(11);
    for i in 0..5_000 {
        let p = post(&mut rng, i);
        let bytes = to_vec_in_order(&p).unwrap();
        assert_eq!(from_slice::<Post>(&bytes).unwrap(), p, "post {i}");
        let item: Value = from_slice(&bytes).unwrap();
        assert_eq!(to_vec(&item).unwrap(), to_vec(&p).unwrap(), "post {i}");
    }
}
