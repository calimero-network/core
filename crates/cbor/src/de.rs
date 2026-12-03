//! The decoder: CBOR bytes to serde values, read straight from the slice.
//!
//! It reads what the SDK has always read with ciborium, the same way, so a stored value
//! decodes as it did: a typed field skips the tags before its item, a byte string reads as
//! a sequence of `u8` and an array as bytes, `null` and `undefined` are `None`, integers past
//! 64 bits come as tag 2 or 3 over at most 16 bytes, and only the first item is read (bytes
//! after it are not looked at). A tag reaches [`crate::Value`] and [`crate::Tagged`] as the
//! enum [`crate::tag`] describes.
//!
//! The input is untrusted: a length is checked against what is left before anything is
//! taken or allocated, and nesting stops at [`MAX_DEPTH`].
//!
//! ```text
//! bytes ──head()──▶ Head ──Deserializer::deserialize_*──▶ visitor
//!                    │                                        ▲
//!                    ├─ Array / Map ─▶ Items (SeqAccess, MapAccess)
//!                    ├─ enum        ─▶ VariantAccess
//!                    └─ Tag         ─▶ TagAccess ─▶ TagItems (number, item)
//! ```

use serde::de::{self, Visitor};

use crate::tag::TAG_ENUM;
use crate::wire::{self, BIGNUM, BIGNUM_MAX_BYTES, INDEFINITE, NEG_BIGNUM};
use crate::{float, Error, MAX_DEPTH};

mod access;

use access::{Items, TagAccess, VariantAccess};

/// One item's head: its major type and argument, decoded.
#[derive(Clone, Copy, Debug)]
enum Head {
    Uint(u64),
    /// A negative integer, `-1 - n`.
    Nint(u64),
    /// A byte string of a length, `None` when indefinite (chunks follow until a break).
    Bytes(Option<u64>),
    Text(Option<u64>),
    Array(Option<u64>),
    Map(Option<u64>),
    Tag(u64),
    Float(f64),
    Bool(bool),
    /// `null` or `undefined`.
    Null,
    /// The end of an indefinite item.
    Break,
}

impl Head {
    /// What it is, for an error.
    fn what(self) -> &'static str {
        match self {
            Self::Uint(_) | Self::Nint(_) => "an integer",
            Self::Bytes(_) => "a byte string",
            Self::Text(_) => "a text string",
            Self::Array(_) => "an array",
            Self::Map(_) => "a map",
            Self::Tag(_) => "a tag",
            Self::Float(_) => "a float",
            Self::Bool(_) => "a bool",
            Self::Null => "null",
            Self::Break => "a break",
        }
    }
}

/// A string's bytes: borrowed from the input, or gathered from an indefinite string's chunks.
enum Chunks<'de> {
    One(&'de [u8]),
    Many(Vec<u8>),
}

impl Chunks<'_> {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::One(b) => b,
            Self::Many(v) => v,
        }
    }
}

/// The serde deserializer over one slice.
pub(crate) struct Decoder<'de> {
    input: &'de [u8],
    pos: usize,
    depth: usize,
}

impl<'de> Decoder<'de> {
    pub(crate) fn new(input: &'de [u8]) -> Self {
        Self {
            input,
            pos: 0,
            depth: 0,
        }
    }

    fn fail<T>(&self, msg: impl Into<String>) -> Result<T, Error> {
        Err(Error::Syntax {
            offset: self.pos,
            msg: msg.into(),
        })
    }

    /// The error for `found` where `wanted` should be.
    fn expected<T>(&self, wanted: &str, found: Head) -> Result<T, Error> {
        self.fail(format!("expected {wanted}, found {}", found.what()))
    }

    /// The bytes not yet read.
    fn left(&self) -> usize {
        self.input.len() - self.pos
    }

    /// The next `n` bytes, refused when fewer are left.
    fn take(&mut self, n: u64) -> Result<&'de [u8], Error> {
        let left = self.left();
        let Some(n) = usize::try_from(n).ok().filter(|n| *n <= left) else {
            return self.fail(format!("{n} bytes declared, {left} left"));
        };
        let out = &self.input[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N as u64)?);
        Ok(out)
    }

    /// A head's argument from its additional value: `None` for an indefinite length.
    fn arg(&mut self, info: u8) -> Result<Option<u64>, Error> {
        Ok(Some(match info {
            0..=23 => u64::from(info),
            24 => u64::from(u8::from_be_bytes(self.fixed()?)),
            25 => u64::from(u16::from_be_bytes(self.fixed()?)),
            26 => u64::from(u32::from_be_bytes(self.fixed()?)),
            27 => u64::from_be_bytes(self.fixed()?),
            INDEFINITE => return Ok(None),
            _ => return self.fail("a reserved additional value"),
        }))
    }

    /// An argument that must be definite (an integer or a tag number).
    fn definite(&mut self, info: u8) -> Result<u64, Error> {
        match self.arg(info)? {
            Some(n) => Ok(n),
            None => self.fail("an indefinite length where none is allowed"),
        }
    }

    /// The next head, consumed.
    fn head(&mut self) -> Result<Head, Error> {
        let [byte] = self
            .fixed()
            .or_else(|_| self.fail("the input ends inside an item"))?;
        let (major, info) = (byte >> 5, byte & 0x1f);
        Ok(match major {
            wire::UINT => Head::Uint(self.definite(info)?),
            wire::NINT => Head::Nint(self.definite(info)?),
            wire::BYTES => Head::Bytes(self.arg(info)?),
            wire::TEXT => Head::Text(self.arg(info)?),
            wire::ARRAY => Head::Array(self.arg(info)?),
            wire::MAP => Head::Map(self.arg(info)?),
            wire::TAG => Head::Tag(self.definite(info)?),
            _ => match info {
                20 => Head::Bool(false),
                21 => Head::Bool(true),
                22 | 23 => Head::Null,
                25 => Head::Float(float::f16_to_f64(u16::from_be_bytes(self.fixed()?))),
                26 => Head::Float(f32::from_be_bytes(self.fixed()?).into()),
                27 => Head::Float(f64::from_be_bytes(self.fixed()?)),
                INDEFINITE => Head::Break,
                _ => return self.fail("a simple value this decoder does not know"),
            },
        })
    }

    /// The next head, not consumed.
    fn peek(&mut self) -> Result<Head, Error> {
        let at = self.pos;
        let head = self.head();
        self.pos = at;
        head
    }

    /// The next head that is not a tag: the tags before it are skipped.
    fn untagged(&mut self) -> Result<Head, Error> {
        loop {
            match self.head()? {
                Head::Tag(_) => {}
                head => return Ok(head),
            }
        }
    }

    /// The bytes of a string of `len`; an indefinite one is its definite chunks of the same
    /// type (text or not), up to the break.
    fn chunks(&mut self, len: Option<u64>, text: bool) -> Result<Chunks<'de>, Error> {
        if let Some(n) = len {
            return Ok(Chunks::One(self.take(n)?));
        }
        let mut out = Vec::new();
        loop {
            match (self.head()?, text) {
                (Head::Break, _) => return Ok(Chunks::Many(out)),
                (Head::Bytes(Some(n)), false) | (Head::Text(Some(n)), true) => {
                    out.extend_from_slice(self.take(n)?);
                }
                (head, _) => {
                    return self.fail(format!("{} inside an indefinite string", head.what()));
                }
            }
        }
    }

    /// `f` one level deeper, refused past [`MAX_DEPTH`].
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        if self.depth >= MAX_DEPTH {
            return Err(Error::TooDeep);
        }
        self.depth += 1;
        let out = f(self);
        self.depth -= 1;
        out
    }

    /// A byte string of `len`, to `visitor`: borrowed when it is one chunk.
    fn visit_bytes<V: Visitor<'de>>(
        &mut self,
        len: Option<u64>,
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self.chunks(len, false)? {
            Chunks::One(b) => visitor.visit_borrowed_bytes(b),
            Chunks::Many(v) => visitor.visit_byte_buf(v),
        }
    }

    /// A text string of `len`, to `visitor`: borrowed when it is one chunk.
    fn visit_text<V: Visitor<'de>>(
        &mut self,
        len: Option<u64>,
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self.chunks(len, true)? {
            Chunks::One(b) => match std::str::from_utf8(b) {
                Ok(s) => visitor.visit_borrowed_str(s),
                Err(_) => self.fail("text that is not UTF-8"),
            },
            Chunks::Many(v) => match String::from_utf8(v) {
                Ok(s) => visitor.visit_string(s),
                Err(_) => self.fail("text that is not UTF-8"),
            },
        }
    }

    /// An array of `len` items, to `visitor`, one level deeper.
    fn visit_array<V: Visitor<'de>>(
        &mut self,
        len: Option<u64>,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.nested(|me| visitor.visit_seq(Items::new(me, len)))
    }

    /// A map of `len` entries, to `visitor`, one level deeper.
    fn visit_map<V: Visitor<'de>>(
        &mut self,
        len: Option<u64>,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.nested(|me| visitor.visit_map(Items::new(me, len)))
    }

    /// An integer as its sign and magnitude ([`wire::magnitude`]), from a head already read:
    /// a plain integer, or a big number (tag 2 or 3), the other tags before it skipped.
    fn integer(&mut self, mut head: Head) -> Result<(bool, u128), Error> {
        let negative = loop {
            match head {
                Head::Uint(n) => return Ok((false, n.into())),
                Head::Nint(n) => return Ok((true, n.into())),
                Head::Tag(BIGNUM) => break false,
                Head::Tag(NEG_BIGNUM) => break true,
                Head::Tag(_) => head = self.head()?,
                other => return self.expected("an integer", other),
            }
        };
        let len = match self.head()? {
            Head::Bytes(len) => len,
            other => return self.fail(format!("a big integer over {}", other.what())),
        };
        let bytes = self.chunks(len, false)?;
        let digits = bytes.as_slice();
        let digits = &digits[digits.iter().position(|b| *b != 0).unwrap_or(digits.len())..];
        if digits.len() as u64 > BIGNUM_MAX_BYTES {
            return self.fail("an integer past 128 bits");
        }
        let mut raw = [0; 16];
        raw[16 - digits.len()..].copy_from_slice(digits);
        Ok((negative, u128::from_be_bytes(raw)))
    }

    /// The next item as a signed integer.
    fn signed(&mut self) -> Result<i128, Error> {
        let head = self.head()?;
        let (negative, magnitude) = self.integer(head)?;
        match wire::signed(negative, magnitude) {
            Some(n) => Ok(n),
            None => self.fail("an integer past i128"),
        }
    }

    /// The next item as an unsigned integer.
    fn unsigned(&mut self) -> Result<u128, Error> {
        let head = self.head()?;
        match self.integer(head)? {
            (false, magnitude) => Ok(magnitude),
            (true, _) => self.fail("a negative integer where an unsigned one is expected"),
        }
    }
}

/// `deserialize_*` for each integer width: read it wide (`$read`), then narrow it.
macro_rules! integers {
    ($read:ident: $($method:ident => $visit:ident: $ty:ty),*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            let n = self.$read()?;
            match <$ty>::try_from(n) {
                Ok(n) => visitor.$visit(n),
                Err(_) => self.fail(format!("{n} does not fit {}", stringify!($ty))),
            }
        }
    )*};
}

impl<'de> de::Deserializer<'de> for &mut Decoder<'de> {
    type Error = Error;

    integers!(signed:
        deserialize_i8 => visit_i8: i8,
        deserialize_i16 => visit_i16: i16,
        deserialize_i32 => visit_i32: i32,
        deserialize_i64 => visit_i64: i64,
        deserialize_i128 => visit_i128: i128
    );

    integers!(unsigned:
        deserialize_u8 => visit_u8: u8,
        deserialize_u16 => visit_u16: u16,
        deserialize_u32 => visit_u32: u32,
        deserialize_u64 => visit_u64: u64,
        deserialize_u128 => visit_u128: u128
    );

    /// Whatever comes, as it is: the path [`crate::Value`] reads by.
    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.head()? {
            Head::Uint(n) => visitor.visit_u64(n),
            Head::Nint(n) => match i64::try_from(n) {
                Ok(n) => visitor.visit_i64(!n),
                Err(_) => visitor.visit_i128(!i128::from(n)),
            },
            Head::Bytes(len) => self.visit_bytes(len, visitor),
            Head::Text(len) => self.visit_text(len, visitor),
            Head::Array(len) => self.visit_array(len, visitor),
            Head::Map(len) => self.visit_map(len, visitor),
            // A big number up to 128 bits is an integer; any other tag is the tag enum.
            Head::Tag(tag @ (BIGNUM | NEG_BIGNUM)) if matches!(self.peek()?, Head::Bytes(Some(n)) if n <= BIGNUM_MAX_BYTES) => {
                match self.integer(Head::Tag(tag))? {
                    (false, magnitude) => visitor.visit_u128(magnitude),
                    (true, magnitude) => match wire::signed(true, magnitude) {
                        Some(n) => visitor.visit_i128(n),
                        None => self.fail("an integer past i128"),
                    },
                }
            }
            Head::Tag(tag) => self.nested(|me| visitor.visit_enum(TagAccess::new(me, Some(tag)))),
            Head::Float(f) => visitor.visit_f64(f),
            Head::Bool(b) => visitor.visit_bool(b),
            Head::Null => visitor.visit_none(),
            Head::Break => self.fail("a break outside an indefinite item"),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Bool(b) => visitor.visit_bool(b),
            other => self.expected("a bool", other),
        }
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_f64(visitor)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Float(f) => visitor.visit_f64(f),
            other => self.expected("a float", other),
        }
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Text(Some(n)) if n <= 4 => {
                let bytes = self.take(n)?;
                let mut chars = std::str::from_utf8(bytes)
                    .ok()
                    .into_iter()
                    .flat_map(str::chars);
                match (chars.next(), chars.next()) {
                    (Some(c), None) => visitor.visit_char(c),
                    _ => self.fail("expected one character"),
                }
            }
            other => self.expected("a character", other),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Text(len) => self.visit_text(len, visitor),
            other => self.expected("text", other),
        }
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_str(visitor)
    }

    /// A byte string, or an array (of `u8`, the visitor decides).
    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Bytes(len) => self.visit_bytes(len, visitor),
            Head::Array(len) => self.visit_array(len, visitor),
            other => self.expected("bytes", other),
        }
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if matches!(self.peek()?, Head::Null) {
            self.head()?;
            return visitor.visit_none();
        }
        visitor.visit_some(self)
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Null => visitor.visit_unit(),
            other => self.expected("null", other),
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    /// An array, or a byte string read as a sequence of `u8`.
    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Array(len) => self.visit_array(len, visitor),
            Head::Bytes(len) => {
                let bytes = self.chunks(len, false)?;
                visitor.visit_seq(de::value::SeqDeserializer::<_, Error>::new(
                    bytes.as_slice().iter().copied(),
                ))
            }
            other => self.expected("an array", other),
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Map(len) => self.visit_map(len, visitor),
            other => self.expected("a map", other),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_map(visitor)
    }

    /// The tag enum (an optional tag before an item), or a Rust enum: a unit variant is its
    /// name, any other a one-entry map from its name, the tags before either skipped.
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        if name == TAG_ENUM {
            let tag = match self.peek()? {
                Head::Tag(t) => {
                    self.head()?;
                    Some(t)
                }
                _ => None,
            };
            return self.nested(|me| visitor.visit_enum(TagAccess::new(me, tag)));
        }
        loop {
            match self.peek()? {
                Head::Tag(_) => {
                    self.head()?;
                }
                Head::Map(Some(1)) => {
                    self.head()?;
                    return self.nested(|me| visitor.visit_enum(VariantAccess::with_content(me)));
                }
                Head::Text(_) => {
                    return self.nested(|me| visitor.visit_enum(VariantAccess::unit(me)));
                }
                other => return self.expected("an enum", other),
            }
        }
    }

    /// A field or variant name: definite text or bytes, borrowed.
    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Text(Some(n)) => match std::str::from_utf8(self.take(n)?) {
                Ok(s) => visitor.visit_borrowed_str(s),
                Err(_) => self.fail("text that is not UTF-8"),
            },
            Head::Bytes(Some(n)) => visitor.visit_borrowed_bytes(self.take(n)?),
            other => self.expected("a name", other),
        }
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_any(visitor)
    }

    fn is_human_readable(&self) -> bool {
        false
    }
}
