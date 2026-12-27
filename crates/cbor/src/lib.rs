//! Calimero's one CBOR codec: what apps store their values in, written by the SDK inside each
//! app and read by the host.
//!
//! - [`to_vec`] writes RFC 8949 core deterministic CBOR: shortest integers, lengths and
//!   floats, definite lengths, map entries sorted by their encoded keys, NaN refused. One
//!   value has one encoding, so replicas write the same rows and a content hash (the SDK's
//!   `Frozen`) is an address. These are the bytes the SDK wrote with ciborium before, to the
//!   byte (`crates/cbor/tests/identity/main.rs`).
//! - [`to_vec_in_order`] writes the same CBOR with maps in the value's own order, for bytes
//!   written once and stored as written (log entries).
//! - [`from_slice`] reads the first item of a slice, as ciborium did: tags before a typed
//!   field skipped, byte strings readable as sequences, bytes after the item not read.
//! - [`tagged_bytes`] finds the byte strings under one tag without keeping the item.
//! - [`Value`] is any item, and [`Tagged`] a value under a required tag.
//!
//! Spec: [Costs and limits](https://calimero-network.github.io/core/build/collections/#costs-and-limits)
//! (how values are stored).
//! Crate guide: [`crates/cbor/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/cbor/AGENTS.md).

mod de;
mod error;
mod float;
mod scan;
mod ser;
mod tag;
mod value;
mod wire;

pub use error::Error;
pub use scan::tagged_bytes;
pub use tag::Tagged;
pub use value::Value;

use serde::de::DeserializeOwned;
use serde::Serialize;

/// How deep arrays, maps and tags may nest in what [`from_slice`] reads: deeper input is
/// refused ([`Error::TooDeep`]) before it can exhaust the stack.
pub const MAX_DEPTH: usize = 256;

/// `value` as deterministic CBOR.
///
/// # Errors
/// [`Error::Nan`] for a NaN anywhere in it; [`Error::Custom`] for what its `Serialize` refuses.
pub fn to_vec<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, Error> {
    ser::encode(value, ser::Order::Sorted, 64)
}

/// `value` as CBOR with its maps in the order it gives them (a struct's fields as declared),
/// otherwise as [`to_vec`] writes it. For bytes written once and kept as written, a log entry:
/// faster, as no map is held to be sorted, but not one encoding per value (a `HashMap`'s
/// order varies), so never for a row replicas write each on their own, nor for a content hash.
///
/// # Errors
/// As [`to_vec`].
pub fn to_vec_in_order<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, Error> {
    ser::encode(value, ser::Order::AsGiven, 256)
}

/// The first CBOR item of `bytes`, as a `T`.
///
/// # Errors
/// When the item is not CBOR, is not a `T`, or nests past [`MAX_DEPTH`].
pub fn from_slice<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    T::deserialize(&mut de::Decoder::new(bytes))
}

/// Whether `n` is a CBOR integer without a big-number tag: from -2^64 to 2^64 - 1, what
/// `storage.add` keeps.
#[must_use]
pub fn fits_integer(n: i128) -> bool {
    u64::try_from(wire::magnitude(n).1).is_ok()
}
