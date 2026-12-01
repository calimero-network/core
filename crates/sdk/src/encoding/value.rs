//! Deterministic CBOR values (RFC 8949 core deterministic encoding), through
//! `calimero-cbor`: shortest integer and float forms, definite lengths, map keys sorted by
//! their encoded bytes, NaN refused.

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::error::StorageError;

/// Encode `value` as deterministic CBOR; NaN is refused.
pub fn to_vec<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, StorageError> {
    calimero_cbor::to_vec(value).map_err(|e| match e {
        calimero_cbor::Error::Nan => StorageError::Nan,
        e => StorageError::Encode(e.to_string()),
    })
}

/// Decode a CBOR value.
pub fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, StorageError> {
    calimero_cbor::from_slice(bytes).map_err(|e| StorageError::Decode(e.to_string()))
}

/// A shortest-form CBOR integer, as `storage.add` keeps it.
pub fn int_to_vec(n: i128) -> Result<Vec<u8>, StorageError> {
    if !calimero_cbor::fits_integer(n) {
        return Err(StorageError::Encode("integer out of range".into()));
    }
    to_vec(&n)
}

/// Read a CBOR integer written by [`int_to_vec`] or by the host's `storage.add`.
pub fn int_from_slice(bytes: &[u8]) -> Result<i128, StorageError> {
    match from_slice(bytes)? {
        calimero_cbor::Value::Integer(i) if calimero_cbor::fits_integer(i) => Ok(i),
        _ => Err(StorageError::Decode("not an integer".into())),
    }
}
