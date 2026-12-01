//! A typed reference to one of the app's files, kept in state like any value.
//!
//! Files are an app's only bytes: a run makes one with [`crate::files`], or a client uploads one
//! (`POST /apps/{app}/files`) and passes its id to a method, which stores a [`BlobRef`]. The host
//! finds every `BlobRef` in stored values and keeps the file for as long as state refers to one
//! (host-tracked retention); a reference to a file the app does not hold traps `HostDenied`.
//!
//! Encoding (the TypeScript SDK must match): in stored CBOR a `BlobRef` is tag 51,739
//! (`0xCA1B`) around a 32-byte byte string, the file's id; in JSON (arguments, results, events)
//! it is the id, 64 lowercase hex digits.

use std::fmt;

use ciborium::tag::Required;
use ciborium::Value;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The CBOR tag of a `BlobRef` (the host's `BLOB_REF_TAG`).
pub const BLOB_REF_TAG: u64 = 0xCA1B;

/// A reference to one of the app's files: its id.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlobRef([u8; 32]);

impl BlobRef {
    /// The reference to blob `id` (64 lowercase hex digits, what an upload answers as `id`).
    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        if id.len() != 64 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        let mut out = [0_u8; 32];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(id.get(2 * i..2 * i + 2)?, 16).ok()?;
        }
        Some(Self(out))
    }

    /// The reference to the blob with this SHA-256.
    #[must_use]
    pub const fn from_sha256(sha256: [u8; 32]) -> Self {
        Self(sha256)
    }

    /// The blob's SHA-256.
    #[must_use]
    pub const fn sha256(&self) -> &[u8; 32] {
        &self.0
    }

    /// The blob id: 64 lowercase hex digits.
    #[must_use]
    pub fn id(&self) -> String {
        use std::fmt::Write as _;
        self.0.iter().fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    }
}

impl fmt::Debug for BlobRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BlobRef({})", self.id())
    }
}

impl fmt::Display for BlobRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.id())
    }
}

impl Serialize for BlobRef {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() {
            return s.serialize_str(&self.id());
        }
        Required::<Value, BLOB_REF_TAG>(Value::Bytes(self.0.to_vec())).serialize(s)
    }
}

impl<'de> Deserialize<'de> for BlobRef {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        if d.is_human_readable() {
            let id = String::deserialize(d)?;
            return Self::parse(&id).ok_or_else(|| D::Error::custom("not a blob id"));
        }
        let Required(value) = Required::<Value, BLOB_REF_TAG>::deserialize(d)?;
        match value {
            Value::Bytes(b) => <[u8; 32]>::try_from(b.as_slice())
                .map(Self)
                .map_err(|_| D::Error::custom("a BlobRef holds 32 bytes")),
            _ => Err(D::Error::custom("a BlobRef holds a byte string")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::value;

    #[test]
    fn a_ref_is_a_tagged_byte_string_in_cbor_and_hex_in_json() {
        let r = BlobRef::from_sha256([0xAB; 32]);
        let cbor = value::to_vec(&r).unwrap();
        assert_eq!(&cbor[..5], &[0xD9, 0xCA, 0x1B, 0x58, 0x20]);
        assert_eq!(value::from_slice::<BlobRef>(&cbor).unwrap(), r);
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(json, format!("\"{}\"", "ab".repeat(32)));
        assert_eq!(serde_json::from_str::<BlobRef>(&json).unwrap(), r);
        assert!(serde_json::from_str::<BlobRef>("\"AB\"").is_err());
    }
}
