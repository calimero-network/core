//! The encoder: serde values to deterministic CBOR, written straight to bytes.
//!
//! RFC 8949 core deterministic encoding, as the SDK has always stored values: integers,
//! lengths and floats in their shortest form, definite lengths only, map entries sorted by
//! their encoded keys (byte-wise), and NaN refused. In order (`to_vec_in_order`), maps keep the
//! order the value gives them, for bytes written once and stored as written (log entries). A struct is a map of its field names; an
//! enum's unit variant is its name, any other variant a one-entry map from its name.

use serde::ser::{self, Serialize};

use crate::{float, Error, TAGGED, TAG_ENUM};

/// `major` with argument `n` in its shortest form.
pub(crate) fn head(out: &mut Vec<u8>, major: u8, n: u64) {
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

/// `v` in the shortest of the three float widths that holds it exactly.
fn float(out: &mut Vec<u8>, v: f64) -> Result<(), Error> {
    if v.is_nan() {
        return Err(Error::Nan);
    }
    if let Some(h) = float::f16_exact(v) {
        out.push(0xf9);
        out.extend_from_slice(&h.to_be_bytes());
    } else if f64::from(v as f32).to_bits() == v.to_bits() {
        out.push(0xfa);
        out.extend_from_slice(&(v as f32).to_be_bytes());
    } else {
        out.push(0xfb);
        out.extend_from_slice(&v.to_be_bytes());
    }
    Ok(())
}

/// An integer past 64 bits: tag 2 (positive) or 3 (negative) over its big-endian bytes,
/// leading zeros dropped.
fn big(out: &mut Vec<u8>, tag: u64, raw: u128) {
    let bytes = raw.to_be_bytes();
    let start = bytes.iter().position(|b| *b != 0).unwrap_or(bytes.len());
    head(out, 6, tag);
    head(out, 2, (bytes.len() - start) as u64);
    out.extend_from_slice(&bytes[start..]);
}

fn text(out: &mut Vec<u8>, s: &str) {
    head(out, 3, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

/// `v` encoded on its own, for a map key or entry to be sorted, or a tag number.
fn encoded<T: Serialize + ?Sized>(v: &T, sorted: bool) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    v.serialize(Encoder {
        out: &mut out,
        sorted,
    })?;
    Ok(out)
}

/// The serde serializer, writing into a buffer: maps sorted by their encoded keys
/// (deterministic), or in the order the value gives them.
pub(crate) struct Encoder<'a> {
    pub(crate) out: &'a mut Vec<u8>,
    pub(crate) sorted: bool,
}

/// A sequence: its items written in place, or held to count them when its length is unknown.
pub(crate) struct Seq<'a> {
    out: &'a mut Vec<u8>,
    sorted: bool,
    held: Option<(Vec<u8>, u64)>,
}

/// A map or struct. Sorted, or of unknown length: its entries held, each encoded, then
/// written (sorted when asked). In order with a known length: written in place.
pub(crate) struct Map<'a> {
    out: &'a mut Vec<u8>,
    sorted: bool,
    /// The entries held, `None` when written in place.
    held: Option<Vec<(Vec<u8>, Vec<u8>)>>,
    key: Option<Vec<u8>>,
}

/// A tuple variant: a tag (`TAG_ENUM`'s `TAGGED`, whose first field is the tag number) or an
/// enum's variant, written as an array under its name.
pub(crate) struct Variant<'a> {
    out: &'a mut Vec<u8>,
    sorted: bool,
    tag_number_next: bool,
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
        self.out.push(if v { 0xf5 } else { 0xf4 });
        Ok(())
    }

    fn serialize_i8(self, v: i8) -> Result<(), Error> {
        self.serialize_i64(v.into())
    }

    fn serialize_i16(self, v: i16) -> Result<(), Error> {
        self.serialize_i64(v.into())
    }

    fn serialize_i32(self, v: i32) -> Result<(), Error> {
        self.serialize_i64(v.into())
    }

    fn serialize_i64(self, v: i64) -> Result<(), Error> {
        if v < 0 {
            head(self.out, 1, v as u64 ^ !0);
        } else {
            head(self.out, 0, v as u64);
        }
        Ok(())
    }

    fn serialize_i128(self, v: i128) -> Result<(), Error> {
        let (negative, raw) = if v < 0 {
            (true, v as u128 ^ !0)
        } else {
            (false, v as u128)
        };
        match (u64::try_from(raw), negative) {
            (Ok(n), false) => head(self.out, 0, n),
            (Ok(n), true) => head(self.out, 1, n),
            (Err(_), false) => big(self.out, 2, raw),
            (Err(_), true) => big(self.out, 3, raw),
        }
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
        head(self.out, 0, v);
        Ok(())
    }

    fn serialize_u128(self, v: u128) -> Result<(), Error> {
        match u64::try_from(v) {
            Ok(n) => head(self.out, 0, n),
            Err(_) => big(self.out, 2, v),
        }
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
        head(self.out, 2, v.len() as u64);
        self.out.extend_from_slice(v);
        Ok(())
    }

    fn serialize_none(self) -> Result<(), Error> {
        self.out.push(0xf6);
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
        head(self.out, 5, 1);
        text(self.out, variant);
        v.serialize(self)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Seq<'a>, Error> {
        match len {
            Some(n) => {
                head(self.out, 4, n as u64);
                Ok(Seq {
                    out: self.out,
                    sorted: self.sorted,
                    held: None,
                })
            }
            None => Ok(Seq {
                out: self.out,
                sorted: self.sorted,
                held: Some((Vec::new(), 0)),
            }),
        }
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
            return Ok(Variant {
                out: self.out,
                sorted: self.sorted,
                tag_number_next: true,
            });
        }
        head(self.out, 5, 1);
        text(self.out, variant);
        head(self.out, 4, len as u64);
        Ok(Variant {
            out: self.out,
            sorted: self.sorted,
            tag_number_next: false,
        })
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Map<'a>, Error> {
        let held = match (self.sorted, len) {
            (false, Some(n)) => {
                head(self.out, 5, n as u64);
                None
            }
            (_, n) => Some(Vec::with_capacity(n.unwrap_or(0))),
        };
        Ok(Map {
            out: self.out,
            sorted: self.sorted,
            held,
            key: None,
        })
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
        head(self.out, 5, 1);
        text(self.out, variant);
        self.serialize_map(Some(len))
    }

    fn is_human_readable(&self) -> bool {
        false
    }
}

impl Seq<'_> {
    fn item<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Error> {
        match &mut self.held {
            Some((buf, n)) => {
                *n += 1;
                v.serialize(Encoder {
                    out: buf,
                    sorted: self.sorted,
                })
            }
            None => v.serialize(Encoder {
                out: self.out,
                sorted: self.sorted,
            }),
        }
    }

    fn finish(self) -> Result<(), Error> {
        if let Some((buf, n)) = self.held {
            head(self.out, 4, n);
            self.out.extend_from_slice(&buf);
        }
        Ok(())
    }
}

impl ser::SerializeSeq for Seq<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Error> {
        self.item(v)
    }

    fn end(self) -> Result<(), Error> {
        self.finish()
    }
}

impl ser::SerializeTuple for Seq<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Error> {
        self.item(v)
    }

    fn end(self) -> Result<(), Error> {
        self.finish()
    }
}

impl ser::SerializeTupleStruct for Seq<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Error> {
        self.item(v)
    }

    fn end(self) -> Result<(), Error> {
        self.finish()
    }
}

impl ser::SerializeTupleVariant for Variant<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Error> {
        if self.tag_number_next {
            // The tag number, an unsigned integer: its head under major type 6.
            self.tag_number_next = false;
            let mut n = encoded(v, self.sorted)?;
            if n.first().is_none_or(|b| b >> 5 != 0) {
                return Err(Error::Custom("a tag number is an unsigned integer".into()));
            }
            n[0] = (n[0] & 0x1f) | (6 << 5);
            self.out.extend_from_slice(&n);
            return Ok(());
        }
        v.serialize(Encoder {
            out: self.out,
            sorted: self.sorted,
        })
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}

impl Map<'_> {
    /// One entry, its key already encoded.
    fn entry<T: Serialize + ?Sized>(&mut self, key: Vec<u8>, v: &T) -> Result<(), Error> {
        match &mut self.held {
            Some(entries) => entries.push((key, encoded(v, self.sorted)?)),
            None => {
                self.out.extend_from_slice(&key);
                v.serialize(Encoder {
                    out: self.out,
                    sorted: self.sorted,
                })?;
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<(), Error> {
        let Some(mut entries) = self.held else {
            return Ok(());
        };
        if self.sorted {
            entries.sort_by(|a, b| a.0.cmp(&b.0));
        }
        head(self.out, 5, entries.len() as u64);
        for (k, v) in &entries {
            self.out.extend_from_slice(k);
            self.out.extend_from_slice(v);
        }
        Ok(())
    }
}

impl ser::SerializeMap for Map<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, k: &T) -> Result<(), Error> {
        self.key = Some(encoded(k, self.sorted)?);
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Error> {
        let k = self
            .key
            .take()
            .ok_or_else(|| Error::Custom("a map value before its key".into()))?;
        self.entry(k, v)
    }

    fn end(self) -> Result<(), Error> {
        self.finish()
    }
}

impl ser::SerializeStruct for Map<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        k: &'static str,
        v: &T,
    ) -> Result<(), Error> {
        let mut key = Vec::with_capacity(k.len() + 2);
        text(&mut key, k);
        self.entry(key, v)
    }

    fn end(self) -> Result<(), Error> {
        self.finish()
    }
}

impl ser::SerializeStructVariant for Map<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        k: &'static str,
        v: &T,
    ) -> Result<(), Error> {
        ser::SerializeStruct::serialize_field(self, k, v)
    }

    fn end(self) -> Result<(), Error> {
        self.finish()
    }
}
