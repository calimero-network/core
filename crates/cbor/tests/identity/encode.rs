//! The encoder writes the reference's bytes, and what it writes reads back.

use std::collections::HashMap;

use calimero_cbor::{from_slice, to_vec, to_vec_in_order, Error, Value};

use crate::fixtures::{post, random, Post, Rng};
use crate::reference::reference;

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
