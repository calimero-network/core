//! The codec against the ciborium path the SDK used before it, on app-shaped values: the time
//! to encode (deterministically) and decode each, in nanoseconds.
//!
//! ```text
//! cargo bench -p calimero-cbor --bench codec
//! ```

#![allow(
    clippy::unwrap_used,
    clippy::print_stdout,
    reason = "a bench's panic and its table are its report"
)]

use std::collections::BTreeMap;
use std::time::Instant;

use serde::{Deserialize, Serialize};

/// The SDK's encoder before `calimero-cbor`: a ciborium tree, every map sorted by its encoded
/// keys, the tree written.
fn ciborium_canonical<T: Serialize>(value: &T) -> Vec<u8> {
    fn canonical(value: ciborium::Value) -> ciborium::Value {
        use ciborium::Value as V;
        match value {
            V::Array(items) => V::Array(items.into_iter().map(canonical).collect()),
            V::Tag(tag, inner) => V::Tag(tag, Box::new(canonical(*inner))),
            V::Map(entries) => {
                let mut keyed: Vec<_> = entries
                    .into_iter()
                    .map(|(k, v)| {
                        let k = canonical(k);
                        let mut encoded = Vec::new();
                        ciborium::into_writer(&k, &mut encoded).unwrap();
                        (encoded, k, canonical(v))
                    })
                    .collect();
                keyed.sort_by(|a, b| a.0.cmp(&b.0));
                V::Map(keyed.into_iter().map(|(_, k, v)| (k, v)).collect())
            }
            other => other,
        }
    }
    let mut out = Vec::new();
    ciborium::into_writer(
        &canonical(ciborium::Value::serialized(value).unwrap()),
        &mut out,
    )
    .unwrap();
    out
}

/// A small record, as most stored values are (a counter's owner, a flag, a short name).
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Small {
    owner: String,
    count: u64,
    done: bool,
}

/// A larger one: a forum post.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Post {
    id: u64,
    author: String,
    title: String,
    body: String,
    tags: Vec<String>,
    created_ms: u64,
    edited_ms: Option<u64>,
    votes: BTreeMap<String, i64>,
    score: f64,
    pinned: bool,
}

fn per_value_ns(n: usize, mut f: impl FnMut()) -> f64 {
    let rounds = 50;
    f();
    let t = Instant::now();
    for _ in 0..rounds {
        f();
    }
    t.elapsed().as_nanos() as f64 / (rounds * n) as f64
}

fn row<T: Serialize + for<'de> Deserialize<'de>>(name: &str, values: &[T]) {
    let n = values.len();
    let bytes: Vec<Vec<u8>> = values
        .iter()
        .map(|v| calimero_cbor::to_vec(v).unwrap())
        .collect();
    assert!(values
        .iter()
        .zip(&bytes)
        .all(|(v, b)| ciborium_canonical(v) == *b));
    let size = bytes.iter().map(Vec::len).sum::<usize>() / n;
    let old_enc = per_value_ns(n, || {
        values.iter().for_each(|v| drop(ciborium_canonical(v)))
    });
    let new_enc = per_value_ns(n, || {
        values
            .iter()
            .for_each(|v| drop(calimero_cbor::to_vec(v).unwrap()));
    });
    let old_dec = per_value_ns(n, || {
        bytes
            .iter()
            .for_each(|b| drop(ciborium::from_reader::<T, _>(b.as_slice()).unwrap()));
    });
    let new_dec = per_value_ns(n, || {
        bytes
            .iter()
            .for_each(|b| drop(calimero_cbor::from_slice::<T>(b).unwrap()));
    });
    println!("| {name} ({size} B) | {old_enc:.0} | {new_enc:.0} | {old_dec:.0} | {new_dec:.0} |");
}

fn main() {
    println!("| value | encode before ns | encode now ns | decode before ns | decode now ns |");
    println!("|---|---|---|---|---|");
    let small: Vec<Small> = (0..2000)
        .map(|i| Small {
            owner: format!("acc_{i:032x}"),
            count: i * 7,
            done: i % 2 == 0,
        })
        .collect();
    row("small record", &small);
    let posts: Vec<Post> = (0..500)
        .map(|i| Post {
            id: i,
            author: format!("acc_{:032x}", i * 7919),
            title: format!("Post number {i} about something"),
            body: "lorem ipsum dolor sit amet ".repeat((i % 20 + 1) as usize),
            tags: (0..i % 5).map(|t| format!("tag{t}")).collect(),
            created_ms: 1_790_000_000_000 + i,
            edited_ms: (i % 3 == 0).then_some(1_790_000_100_000 + i),
            votes: (0..i % 7)
                .map(|v| (format!("acc_{v:04}"), v as i64 - 3))
                .collect(),
            score: i as f64 / 4.0,
            pinned: i % 11 == 0,
        })
        .collect();
    row("forum post", &posts);
    let numbers: Vec<u64> = (0..5000).map(|i| i * 977).collect();
    row("integer", &numbers);
}
