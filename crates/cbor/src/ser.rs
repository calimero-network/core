//! The encoder: serde values to CBOR, written straight into one output buffer.
//!
//! RFC 8949 core deterministic encoding, as the SDK has always stored values: integers,
//! lengths and floats in their shortest form, definite lengths only, map entries sorted by
//! their encoded keys (byte-wise), and NaN refused. With [`Order::AsGiven`], maps keep the
//! order the value gives them instead, for bytes written once and stored as written.
//!
//! How serde's data model maps to CBOR:
//!
//! | serde                         | CBOR                                          |
//! |-------------------------------|-----------------------------------------------|
//! | bool, integers, floats        | major 7 simple, major 0/1 (tag 2/3 past 64 bits), shortest float |
//! | `str`, `char`, unit variant   | text string (a unit variant is its name)      |
//! | bytes                         | byte string                                   |
//! | `None`, `()`, unit struct     | `null`                                        |
//! | seq, tuple, tuple struct      | array                                         |
//! | map, struct                   | map (a struct's keys are its field names)     |
//! | newtype/tuple/struct variant  | `{ name: content }`, a one-entry map          |
//! | the `@@TAGGED@@` variant      | a tag head, then the item ([`crate::tag`])    |

use serde::ser::{self, Serialize};

use crate::tag::{TAGGED, TAG_ENUM};
use crate::wire::{self, ARRAY, BIGNUM, BYTES, F16, F32, F64, FALSE, MAP, NEG_BIGNUM, NINT};
use crate::wire::{NULL, TAG, TEXT, TRUE, UINT};
use crate::{float, Error};

mod compound;

use compound::{Map, Seq, Variant};

/// The order a map's entries are written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Order {
    /// Sorted by their encoded keys: one encoding per value.
    Sorted,
    /// As the value gives them (a struct's fields as declared).
    AsGiven,
}

/// `value` encoded into a new buffer of `capacity`.
pub(crate) fn encode<T: Serialize + ?Sized>(
    value: &T,
    order: Order,
    capacity: usize,
) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(capacity);
    write(&mut out, order, value)?;
    Ok(out)
}

/// `value` encoded onto the end of `out`.
fn write<T: Serialize + ?Sized>(out: &mut Vec<u8>, order: Order, value: &T) -> Result<(), Error> {
    value.serialize(Encoder { out, order })
}

/// An item's head: `major` with argument `n`, in its shortest form.
fn head(out: &mut Vec<u8>, major: u8, n: u64) {
    let m = major << 5;
    match n {
        0..=23 => out.push(m | n as u8),
        24..=0xff => out.extend_from_slice(&[m | 24, n as u8]),
        0x100..=0xffff => {
            out.push(m | 25);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        0x1_0000..=0xffff_ffff => {
            out.push(m | 26);
            out.extend_from_slice(&(n as u32).to_be_bytes());
        }
        _ => {
            out.push(m | 27);
            out.extend_from_slice(&n.to_be_bytes());
        }
    }
}

/// An integer from its sign and magnitude ([`wire::magnitude`]): a plain head when it fits
/// 64 bits, else tag 2 or 3 over its big-endian bytes, leading zeros dropped.
fn integer(out: &mut Vec<u8>, negative: bool, magnitude: u128) {
    if let Ok(n) = u64::try_from(magnitude) {
        head(out, if negative { NINT } else { UINT }, n);
        return;
    }
    let digits = magnitude.to_be_bytes();
    let start = digits.iter().position(|b| *b != 0).unwrap_or(digits.len());
    head(out, TAG, if negative { NEG_BIGNUM } else { BIGNUM });
    bytes(out, BYTES, &digits[start..]);
}

/// `v` in the shortest of the three float widths that holds it exactly.
fn float(out: &mut Vec<u8>, v: f64) -> Result<(), Error> {
    if v.is_nan() {
        return Err(Error::Nan);
    }
    if let Some(h) = float::f16_exact(v) {
        out.push(F16);
        out.extend_from_slice(&h.to_be_bytes());
    } else if f64::from(v as f32).to_bits() == v.to_bits() {
        out.push(F32);
        out.extend_from_slice(&(v as f32).to_be_bytes());
    } else {
        out.push(F64);
        out.extend_from_slice(&v.to_be_bytes());
    }
    Ok(())
}

/// A byte or text string (`major`) holding `b`.
fn bytes(out: &mut Vec<u8>, major: u8, b: &[u8]) {
    head(out, major, b.len() as u64);
    out.extend_from_slice(b);
}

fn text(out: &mut Vec<u8>, s: &str) {
    bytes(out, TEXT, s.as_bytes());
}

/// The start of an enum variant with content: a one-entry map and the variant's name. The
/// content follows as the entry's value.
fn variant_key(out: &mut Vec<u8>, variant: &str) {
    head(out, MAP, 1);
    text(out, variant);
}

/// The serde serializer, writing into `out`.
struct Encoder<'a> {
    out: &'a mut Vec<u8>,
    order: Order,
}

impl<'a> ser::Serializer for Encoder<'a> {
    type Ok = ();
    type Error = Error;
    type SerializeSeq = Seq<'a>;
    type SerializeTuple = Seq<'a>;
    type SerializeTupleStruct = Seq<'a>;
    type SerializeTupleVariant = Variant<'a>;
    type SerializeMap = Map<'a>;
    type SerializeStruct = Map<'a>;
    type SerializeStructVariant = Map<'a>;

    fn serialize_bool(self, v: bool) -> Result<(), Error> {
        self.out.push(if v { TRUE } else { FALSE });
        Ok(())
    }

    fn serialize_i8(self, v: i8) -> Result<(), Error> {
        self.serialize_i128(v.into())
    }

    fn serialize_i16(self, v: i16) -> Result<(), Error> {
        self.serialize_i128(v.into())
    }

    fn serialize_i32(self, v: i32) -> Result<(), Error> {
        self.serialize_i128(v.into())
    }

    fn serialize_i64(self, v: i64) -> Result<(), Error> {
        self.serialize_i128(v.into())
    }

    fn serialize_i128(self, v: i128) -> Result<(), Error> {
        let (negative, magnitude) = wire::magnitude(v);
        integer(self.out, negative, magnitude);
        Ok(())
    }

    fn serialize_u8(self, v: u8) -> Result<(), Error> {
        self.serialize_u64(v.into())
    }

    fn serialize_u16(self, v: u16) -> Result<(), Error> {
        self.serialize_u64(v.into())
    }

    fn serialize_u32(self, v: u32) -> Result<(), Error> {
        self.serialize_u64(v.into())
    }

    fn serialize_u64(self, v: u64) -> Result<(), Error> {
        head(self.out, UINT, v);
        Ok(())
    }

    fn serialize_u128(self, v: u128) -> Result<(), Error> {
        integer(self.out, false, v);
        Ok(())
    }

    fn serialize_f32(self, v: f32) -> Result<(), Error> {
        float(self.out, v.into())
    }

    fn serialize_f64(self, v: f64) -> Result<(), Error> {
        float(self.out, v)
    }

    fn serialize_char(self, v: char) -> Result<(), Error> {
        text(self.out, v.encode_utf8(&mut [0; 4]));
        Ok(())
    }

    fn serialize_str(self, v: &str) -> Result<(), Error> {
        text(self.out, v);
        Ok(())
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<(), Error> {
        bytes(self.out, BYTES, v);
        Ok(())
    }

    fn serialize_none(self) -> Result<(), Error> {
        self.out.push(NULL);
        Ok(())
    }

    fn serialize_some<T: Serialize + ?Sized>(self, v: &T) -> Result<(), Error> {
        v.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), Error> {
        self.serialize_none()
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<(), Error> {
        self.serialize_none()
    }

    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<(), Error> {
        text(self.out, variant);
        Ok(())
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        v: &T,
    ) -> Result<(), Error> {
        v.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        v: &T,
    ) -> Result<(), Error> {
        variant_key(self.out, variant);
        v.serialize(self)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Seq<'a>, Error> {
        Ok(Seq::new(self.out, self.order, len))
    }

    fn serialize_tuple(self, len: usize) -> Result<Seq<'a>, Error> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(self, _: &'static str, len: usize) -> Result<Seq<'a>, Error> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_variant(
        self,
        name: &'static str,
        _: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Variant<'a>, Error> {
        if (name, variant) == (TAG_ENUM, TAGGED) {
            return Ok(Variant::tag(self.out, self.order));
        }
        variant_key(self.out, variant);
        head(self.out, ARRAY, len as u64);
        Ok(Variant::fields(self.out, self.order))
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Map<'a>, Error> {
        Ok(Map::new(self.out, self.order, len))
    }

    fn serialize_struct(self, _: &'static str, len: usize) -> Result<Map<'a>, Error> {
        self.serialize_map(Some(len))
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Map<'a>, Error> {
        variant_key(self.out, variant);
        self.serialize_map(Some(len))
    }

    fn is_human_readable(&self) -> bool {
        false
    }
}
