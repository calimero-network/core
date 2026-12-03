//! What the identity tests encode: random CBOR items, and an app's typed value built from
//! a seed, so a failure replays.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A seeded xorshift, so a failure replays.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A random item: every major type, integers of every width, floats of every width,
/// infinities, tags, text and integer map keys, nesting up to `depth`.
pub fn random(rng: &mut Rng, depth: u32) -> ciborium::Value {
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

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Plain,
    Pinned(u32),
    Moved { from: String, at_ms: u64 },
    Pair(i8, Option<bool>),
}

/// An app's value with what serde gives a type: fields renamed, options, nested maps with
/// text and integer keys, enums of each shape, floats, bytes, tuples, units.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Post {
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
pub mod serde_bytes_like {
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

pub fn post(rng: &mut Rng, i: u64) -> Post {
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
