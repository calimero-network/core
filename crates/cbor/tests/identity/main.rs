//! The codec against the encoder the SDK stored every value with before it (ciborium, its
//! value tree canonicalised): the same bytes for every value, and the same reading of them.
//! A difference here would move a `Frozen` address or a state digest.
//!
//! - `encode`: random items, typed values, map order, NaN, in-order bytes.
//! - `decode`: what ciborium read, malformed and corrupted input.
//! - `tagged`: a required tag.
#![allow(clippy::unwrap_used, reason = "a test's panic is its report")]

#[path = "../harness/reference.rs"]
mod reference;

mod decode;
mod encode;
mod fixtures;
mod tagged;
