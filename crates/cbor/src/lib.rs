//! Calimero's one CBOR codec: what apps store their values in, written by the SDK inside each
//! app and read by the host.
//!
//! - [`to_vec`] writes RFC 8949 core deterministic CBOR: shortest integers, lengths and
//!   floats, definite lengths, map entries sorted by their encoded keys, NaN refused. One
//!   value has one encoding, so replicas write the same rows and a content hash (the SDK's
//!   `Frozen`) is an address. These are the bytes the SDK wrote with ciborium before, to the
//!   byte (`tests/identity.rs`).
//! - [`from_slice`] reads the first item of a slice, as ciborium did: tags before a typed
//!   field skipped, byte strings readable as sequences, bytes after the item not read.
//! - [`Value`] is any item, and [`Tagged`] a value under a required tag.
//!
//! Spec: [Costs and limits](https://calimero-network.github.io/core/build/collections/#costs-and-limits)
//! (how values are stored).
//! Crate guide: [`crates/cbor/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/cbor/AGENTS.md).

mod de;
mod float;
mod ser;
mod tag;
mod value;

pub use tag::Tagged;
pub use value::Value;

use serde::de::DeserializeOwned;
use serde::Serialize;

/// How deep arrays, maps and tags may nest in what [`from_slice`] reads: deeper input is
/// refused ([`Error::TooDeep`]) before it can exhaust the stack.
pub const MAX_DEPTH: usize = 256;

/// The serde enum a tag travels as between a value and the codec: variant [`TAGGED`] is the
/// tuple `(tag number, item)`, [`UNTAGGED`] the item when no tag came.
const TAG_ENUM: &str = "@@TAG@@";
const TAGGED: &str = "@@TAGGED@@";
const UNTAGGED: &str = "@@UNTAGGED@@";

/// Why a value was not encoded or decoded.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A NaN, which has no one encoding: never stored.
    #[error("NaN cannot be stored")]
    Nan,
    /// Input that is not the CBOR expected there.
    #[error("CBOR at byte {offset}: {msg}")]
    Syntax { offset: usize, msg: String },
    /// Arrays, maps or tags nested past [`MAX_DEPTH`].
    #[error("CBOR nested deeper than {MAX_DEPTH}")]
    TooDeep,
    /// What a value's own `Serialize` or `Deserialize` refused.
    #[error("{0}")]
    Custom(String),
}

impl serde::ser::Error for Error {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        Self::Custom(msg.to_string())
    }
}

impl serde::de::Error for Error {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        Self::Custom(msg.to_string())
    }
}

/// `value` as deterministic CBOR.
///
/// # Errors
/// [`Error::Nan`] for a NaN anywhere in it; [`Error::Custom`] for what its `Serialize` refuses.
pub fn to_vec<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(64);
    value.serialize(ser::Encoder(&mut out))?;
    Ok(out)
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
    let magnitude = if n < 0 { n ^ !0 } else { n };
    u64::try_from(magnitude).is_ok()
}
