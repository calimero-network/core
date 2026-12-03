//! Unit tests of finding `BlobRef`s in stored values and parsing blob ids.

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
