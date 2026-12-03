//! The decoder reads what ciborium read, and refuses what it cannot trust.

use calimero_cbor::{from_slice, to_vec, Error, Value, MAX_DEPTH};
use serde::Deserialize;

use crate::fixtures::{random, Rng};
use crate::reference::reference;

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
