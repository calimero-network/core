//! The CBOR wire vocabulary the encoder and decoder share (RFC 8949, section 3).
//!
//! Every item starts with one byte: a 3-bit major type and a 5-bit additional value.
//!
//! ```text
//!   7   6   5   4   3   2   1   0
//! +-----------+-------------------+
//! |   major   | additional value  |  0..=23  the argument itself
//! +-----------+-------------------+  24..=27 the argument follows in 1, 2, 4 or 8 bytes
//!                                    31      indefinite length (or a break, in major 7)
//! ```

/// An unsigned integer `n`.
pub(crate) const UINT: u8 = 0;
/// A negative integer `-1 - n`.
pub(crate) const NINT: u8 = 1;
/// A byte string of `n` bytes.
pub(crate) const BYTES: u8 = 2;
/// A UTF-8 text string of `n` bytes.
pub(crate) const TEXT: u8 = 3;
/// An array of `n` items.
pub(crate) const ARRAY: u8 = 4;
/// A map of `n` key-value pairs.
pub(crate) const MAP: u8 = 5;
/// Tag `n`, then the one item it applies to.
pub(crate) const TAG: u8 = 6;

/// Tag 2: a positive integer past 64 bits, as a big-endian byte string.
pub(crate) const BIGNUM: u64 = 2;
/// Tag 3: a negative integer past 64 bits, its magnitude `-1 - n` as a big-endian byte string.
pub(crate) const NEG_BIGNUM: u64 = 3;
/// The most bytes a big integer may hold here: 128 bits.
pub(crate) const BIGNUM_MAX_BYTES: u64 = 16;

/// The additional value that marks an indefinite length.
pub(crate) const INDEFINITE: u8 = 31;

/// Whole bytes of major type 7: simple values, floats and the break.
pub(crate) const FALSE: u8 = 0xf4;
pub(crate) const TRUE: u8 = 0xf5;
pub(crate) const NULL: u8 = 0xf6;
pub(crate) const F16: u8 = 0xf9;
pub(crate) const F32: u8 = 0xfa;
pub(crate) const F64: u8 = 0xfb;

/// `n` as CBOR holds it: whether it is negative, and its magnitude (`n`, or `-1 - n` when
/// negative, which is `!n` in two's complement).
pub(crate) fn magnitude(n: i128) -> (bool, u128) {
    let negative = n < 0;
    let m = if negative { !n } else { n };
    (negative, m.unsigned_abs())
}

/// The integer a sign and magnitude stand for, `None` past `i128`.
pub(crate) fn signed(negative: bool, magnitude: u128) -> Option<i128> {
    let m = i128::try_from(magnitude).ok()?;
    Some(if negative { !m } else { m })
}
