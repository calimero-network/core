//! How the node writes what it stores: CBOR, through `calimero-cbor`, the codec apps store
//! their values in.
//!
//! - [`row`] for a row a replica writes on its own as it applies an entry (an app's head, an
//!   idempotency record, a blob record) and the system state's checkpoint: deterministic, so
//!   replicas that applied the same entries hold the same bytes, which their state digests
//!   compare.
//! - [`entry`] for a log entry: the leader writes it once and every replica keeps those bytes,
//!   so its maps stay in the order the entry gives them, unsorted.
//! - [`read`] for either.
//!
//! Spec: [Format versions](https://calimero-network.github.io/core/protocol/storage/#format-versions).

use serde::de::DeserializeOwned;
use serde::Serialize;

/// `value` as a row: deterministic CBOR.
///
/// # Errors
/// What [`calimero_cbor::to_vec`] refuses: a NaN, or what the value's `Serialize` refuses.
pub fn row<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, calimero_cbor::Error> {
    calimero_cbor::to_vec(value)
}

/// `value` as a log entry: CBOR, its maps in their own order.
///
/// # Errors
/// As [`row`].
pub fn entry<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, calimero_cbor::Error> {
    calimero_cbor::to_vec_in_order(value)
}

/// A row or entry back as a `T`.
///
/// # Errors
/// When `bytes` is not CBOR of a `T`.
pub fn read<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, calimero_cbor::Error> {
    calimero_cbor::from_slice(bytes)
}
