//! The reference the codec is held to: the SDK's encoder before `calimero-cbor`, rebuilt from
//! ciborium. Shared by `crates/cbor/tests/identity/main.rs` and `crates/cbor/benches/codec.rs`.

use serde::Serialize;

/// The SDK's encoder before this crate, as it was: serialize into a ciborium tree, sort every
/// map by its encoded keys, write the tree.
pub fn reference<T: Serialize + ?Sized>(value: &T) -> Option<Vec<u8>> {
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
