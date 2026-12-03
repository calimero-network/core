//! A required tag, written and read as ciborium's `tag::Required`.

use calimero_cbor::{from_slice, to_vec, Tagged, Value};

use crate::reference::reference;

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
