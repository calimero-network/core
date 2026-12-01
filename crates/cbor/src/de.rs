//! The decoder: CBOR bytes to serde values, read straight from the slice.
//!
//! It reads what the SDK has always read with ciborium, the same way, so a stored value
//! decodes as it did: a typed field skips the tags before its item, a byte string reads as
//! a sequence of `u8` and an array as bytes, `null` and `undefined` are `None`, integers past
//! 64 bits come as tag 2 or 3 over at most 16 bytes, and only the first item is read (bytes
//! after it are not looked at). A tag reaches a generic [`crate::Value`] and
//! [`crate::Tagged`] through the enum [`crate::TAG_ENUM`]. Lengths are checked against what
//! is left before anything is allocated, and nesting stops at [`crate::MAX_DEPTH`].

use serde::de::{self, DeserializeSeed, IntoDeserializer, Visitor};

use crate::{float, Error, MAX_DEPTH, TAGGED, TAG_ENUM, UNTAGGED};

/// One item's head.
#[derive(Clone, Copy, Debug)]
enum Head {
    Uint(u64),
    Nint(u64),
    /// A byte string, `None` when indefinite (chunks follow until a break).
    Bytes(Option<u64>),
    Text(Option<u64>),
    Array(Option<u64>),
    Map(Option<u64>),
    Tag(u64),
    Float(f64),
    Bool(bool),
    /// `null` or `undefined`.
    Null,
    Break,
}

impl Head {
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

    fn take(&mut self, n: u64) -> Result<&'de [u8], Error> {
        let left = self.input.len() - self.pos;
        let Some(n) = usize::try_from(n).ok().filter(|n| *n <= left) else {
            return self.fail(format!("{n} bytes declared, {left} left"));
        };
        let out = &self.input[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    fn arg(&mut self, info: u8) -> Result<Option<u64>, Error> {
        Ok(Some(match info {
            0..=23 => u64::from(info),
            24 => u64::from(self.take(1)?[0]),
            25 => u64::from(u16::from_be_bytes(self.fixed()?)),
            26 => u64::from(u32::from_be_bytes(self.fixed()?)),
            27 => u64::from_be_bytes(self.fixed()?),
            31 => return Ok(None),
            _ => return self.fail("a reserved additional value"),
        }))
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N as u64)?);
        Ok(out)
    }

    /// The next head, consumed.
    fn head(&mut self) -> Result<Head, Error> {
        let Some(&byte) = self.input.get(self.pos) else {
            return self.fail("the input ends inside an item");
        };
        self.pos += 1;
        let (major, info) = (byte >> 5, byte & 0x1f);
        let definite = |me: &mut Self| match me.arg(info)? {
            Some(n) => Ok(n),
            None => me.fail("an indefinite length where none is allowed"),
        };
        Ok(match major {
            0 => Head::Uint(definite(self)?),
            1 => Head::Nint(definite(self)?),
            2 => Head::Bytes(self.arg(info)?),
            3 => Head::Text(self.arg(info)?),
            4 => Head::Array(self.arg(info)?),
            5 => Head::Map(self.arg(info)?),
            6 => Head::Tag(definite(self)?),
            _ => match info {
                20 => Head::Bool(false),
                21 => Head::Bool(true),
                22 | 23 => Head::Null,
                25 => Head::Float(float::f16_to_f64(u16::from_be_bytes(self.fixed()?))),
                26 => Head::Float(f32::from_be_bytes(self.fixed()?).into()),
                27 => Head::Float(f64::from_be_bytes(self.fixed()?)),
                31 => Head::Break,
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

    /// The bytes of a string of `len` (indefinite: its definite chunks of the same type).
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

    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        if self.depth >= MAX_DEPTH {
            return Err(Error::TooDeep);
        }
        self.depth += 1;
        let out = f(self);
        self.depth -= 1;
        out
    }

    /// An integer: its sign (negative?) and magnitude as CBOR holds it (a negative `n` is
    /// `-1 - n`), from a head already read, the tags before it skipped.
    fn integer(&mut self, head: Head) -> Result<(bool, u128), Error> {
        let mut head = head;
        loop {
            let negative = match head {
                Head::Uint(n) => return Ok((false, n.into())),
                Head::Nint(n) => return Ok((true, n.into())),
                Head::Tag(2) => false,
                Head::Tag(3) => true,
                Head::Tag(_) => {
                    head = self.head()?;
                    continue;
                }
                other => return self.fail(format!("expected an integer, found {}", other.what())),
            };
            return match self.head()? {
                Head::Bytes(len) => {
                    let bytes = self.chunks(len, false)?;
                    let digits = bytes.as_slice();
                    let digits =
                        &digits[digits.iter().position(|b| *b != 0).unwrap_or(digits.len())..];
                    if digits.len() > 16 {
                        return self.fail("an integer past 128 bits");
                    }
                    let mut raw = [0; 16];
                    raw[16 - digits.len()..].copy_from_slice(digits);
                    Ok((negative, u128::from_be_bytes(raw)))
                }
                other => self.fail(format!("a big integer over {}", other.what())),
            };
        }
    }

    fn signed(&mut self) -> Result<i128, Error> {
        let head = self.head()?;
        match self.integer(head)? {
            (false, raw) => i128::try_from(raw).or_else(|_| self.fail("an integer past i128")),
            (true, raw) => i128::try_from(raw)
                .map(|n| n ^ !0)
                .or_else(|_| self.fail("an integer past i128")),
        }
    }

    fn unsigned(&mut self) -> Result<u128, Error> {
        let head = self.head()?;
        match self.integer(head)? {
            (false, raw) => Ok(raw),
            (true, _) => self.fail("a negative integer where an unsigned one is expected"),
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

macro_rules! signed {
    ($($method:ident => $visit:ident: $ty:ty),*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            let n = self.signed()?;
            match <$ty>::try_from(n) {
                Ok(n) => visitor.$visit(n),
                Err(_) => self.fail(format!("{n} does not fit {}", stringify!($ty))),
            }
        }
    )*};
}

macro_rules! unsigned {
    ($($method:ident => $visit:ident: $ty:ty),*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            let n = self.unsigned()?;
            match <$ty>::try_from(n) {
                Ok(n) => visitor.$visit(n),
                Err(_) => self.fail(format!("{n} does not fit {}", stringify!($ty))),
            }
        }
    )*};
}

impl<'de> de::Deserializer<'de> for &mut Decoder<'de> {
    type Error = Error;

    signed!(
        deserialize_i8 => visit_i8: i8,
        deserialize_i16 => visit_i16: i16,
        deserialize_i32 => visit_i32: i32,
        deserialize_i64 => visit_i64: i64,
        deserialize_i128 => visit_i128: i128
    );

    unsigned!(
        deserialize_u8 => visit_u8: u8,
        deserialize_u16 => visit_u16: u16,
        deserialize_u32 => visit_u32: u32,
        deserialize_u64 => visit_u64: u64,
        deserialize_u128 => visit_u128: u128
    );

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.head()? {
            Head::Uint(n) => visitor.visit_u64(n),
            Head::Nint(n) => match i64::try_from(n) {
                Ok(n) => visitor.visit_i64(n ^ !0),
                Err(_) => visitor.visit_i128(i128::from(n) ^ !0),
            },
            Head::Bytes(len) => match self.chunks(len, false)? {
                Chunks::One(b) => visitor.visit_borrowed_bytes(b),
                Chunks::Many(v) => visitor.visit_byte_buf(v),
            },
            Head::Text(len) => match self.chunks(len, true)? {
                Chunks::One(b) => match std::str::from_utf8(b) {
                    Ok(s) => visitor.visit_borrowed_str(s),
                    Err(_) => self.fail("text that is not UTF-8"),
                },
                Chunks::Many(v) => match String::from_utf8(v) {
                    Ok(s) => visitor.visit_string(s),
                    Err(_) => self.fail("text that is not UTF-8"),
                },
            },
            Head::Array(len) => self.nested(|me| visitor.visit_seq(Items { de: me, left: len })),
            Head::Map(len) => self.nested(|me| visitor.visit_map(Items { de: me, left: len })),
            Head::Tag(tag) => {
                let big = matches!(self.peek()?, Head::Bytes(Some(n)) if n <= 16);
                match tag {
                    2 | 3 if big => match self.integer(Head::Tag(tag))? {
                        (false, raw) => visitor.visit_u128(raw),
                        (true, raw) => match i128::try_from(raw) {
                            Ok(n) => visitor.visit_i128(n ^ !0),
                            Err(_) => self.fail("an integer past i128"),
                        },
                    },
                    _ => self.nested(|me| {
                        visitor.visit_enum(TagAccess {
                            de: me,
                            tag: Some(tag),
                        })
                    }),
                }
            }
            Head::Float(f) => visitor.visit_f64(f),
            Head::Bool(b) => visitor.visit_bool(b),
            Head::Null => visitor.visit_none(),
            Head::Break => self.fail("a break outside an indefinite item"),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Bool(b) => visitor.visit_bool(b),
            other => self.fail(format!("expected a bool, found {}", other.what())),
        }
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_f64(visitor)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Float(f) => visitor.visit_f64(f),
            other => self.fail(format!("expected a float, found {}", other.what())),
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
            other => self.fail(format!("expected a character, found {}", other.what())),
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Text(len) => match self.chunks(len, true)? {
                Chunks::One(b) => match std::str::from_utf8(b) {
                    Ok(s) => visitor.visit_borrowed_str(s),
                    Err(_) => self.fail("text that is not UTF-8"),
                },
                Chunks::Many(v) => match String::from_utf8(v) {
                    Ok(s) => visitor.visit_string(s),
                    Err(_) => self.fail("text that is not UTF-8"),
                },
            },
            other => self.fail(format!("expected text, found {}", other.what())),
        }
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Bytes(len) => match self.chunks(len, false)? {
                Chunks::One(b) => visitor.visit_borrowed_bytes(b),
                Chunks::Many(v) => visitor.visit_byte_buf(v),
            },
            Head::Array(len) => self.nested(|me| visitor.visit_seq(Items { de: me, left: len })),
            other => self.fail(format!("expected bytes, found {}", other.what())),
        }
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if matches!(self.peek()?, Head::Null) {
            let _null = self.head()?;
            return visitor.visit_none();
        }
        visitor.visit_some(self)
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Null => visitor.visit_unit(),
            other => self.fail(format!("expected null, found {}", other.what())),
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

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Array(len) => self.nested(|me| visitor.visit_seq(Items { de: me, left: len })),
            Head::Bytes(len) => {
                let bytes = self.chunks(len, false)?;
                visitor.visit_seq(de::value::SeqDeserializer::<_, Error>::new(
                    bytes.as_slice().iter().copied(),
                ))
            }
            other => self.fail(format!("expected an array, found {}", other.what())),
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
            Head::Map(len) => self.nested(|me| visitor.visit_map(Items { de: me, left: len })),
            other => self.fail(format!("expected a map, found {}", other.what())),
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

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        if name == TAG_ENUM {
            let tag = match self.peek()? {
                Head::Tag(t) => {
                    let _tag = self.head()?;
                    Some(t)
                }
                _ => None,
            };
            return self.nested(|me| visitor.visit_enum(TagAccess { de: me, tag }));
        }
        loop {
            match self.peek()? {
                Head::Tag(_) => {
                    let _tag = self.head()?;
                }
                Head::Map(Some(1)) => {
                    let _map = self.head()?;
                    return self.nested(|me| {
                        visitor.visit_enum(VariantAccess {
                            de: me,
                            unit: false,
                        })
                    });
                }
                Head::Text(_) => {
                    return self
                        .nested(|me| visitor.visit_enum(VariantAccess { de: me, unit: true }));
                }
                other => return self.fail(format!("expected an enum, found {}", other.what())),
            }
        }
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.untagged()? {
            Head::Text(Some(n)) => match std::str::from_utf8(self.take(n)?) {
                Ok(s) => visitor.visit_borrowed_str(s),
                Err(_) => self.fail("text that is not UTF-8"),
            },
            Head::Bytes(Some(n)) => visitor.visit_borrowed_bytes(self.take(n)?),
            other => self.fail(format!("expected a name, found {}", other.what())),
        }
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_any(visitor)
    }

    fn is_human_readable(&self) -> bool {
        false
    }
}

/// The items of an array or the entries of a map: `left` of them, or until a break.
struct Items<'a, 'de> {
    de: &'a mut Decoder<'de>,
    left: Option<u64>,
}

impl Items<'_, '_> {
    /// Whether another item follows (consuming the break that ends an indefinite one).
    fn more(&mut self) -> Result<bool, Error> {
        match &mut self.left {
            Some(0) => Ok(false),
            Some(n) => {
                *n -= 1;
                Ok(true)
            }
            None => {
                if matches!(self.de.peek()?, Head::Break) {
                    let _break = self.de.head()?;
                    return Ok(false);
                }
                Ok(true)
            }
        }
    }
}

impl<'de> de::SeqAccess<'de> for Items<'_, 'de> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        if !self.more()? {
            return Ok(None);
        }
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        // A hint only: never more than the input could hold, so a forged length allocates
        // nothing past it.
        let left = self.de.input.len() - self.de.pos;
        self.left
            .and_then(|n| usize::try_from(n).ok())
            .map(|n| n.min(left))
    }
}

impl<'de> de::MapAccess<'de> for Items<'_, 'de> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        if !self.more()? {
            return Ok(None);
        }
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, Error> {
        seed.deserialize(&mut *self.de)
    }

    fn size_hint(&self) -> Option<usize> {
        let left = (self.de.input.len() - self.de.pos) / 2;
        self.left
            .and_then(|n| usize::try_from(n).ok())
            .map(|n| n.min(left))
    }
}

/// An enum's variant: its name (text), then its content, unless it is a unit variant.
struct VariantAccess<'a, 'de> {
    de: &'a mut Decoder<'de>,
    unit: bool,
}

impl<'de> de::EnumAccess<'de> for VariantAccess<'_, 'de> {
    type Error = Error;
    type Variant = Self;

    fn variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<(T::Value, Self), Error> {
        let name = seed.deserialize(&mut *self.de)?;
        Ok((name, self))
    }
}

impl<'de> de::VariantAccess<'de> for VariantAccess<'_, 'de> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        if self.unit {
            return Ok(());
        }
        de::Deserialize::deserialize(&mut *self.de)
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        seed.deserialize(&mut *self.de)
    }

    fn tuple_variant<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value, Error> {
        de::Deserializer::deserialize_seq(&mut *self.de, visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        de::Deserializer::deserialize_map(&mut *self.de, visitor)
    }
}

/// A tag, read as the enum [`TAG_ENUM`]: variant [`TAGGED`] is the tuple `(tag, item)`,
/// [`UNTAGGED`] the item alone (no tag came before it).
struct TagAccess<'a, 'de> {
    de: &'a mut Decoder<'de>,
    tag: Option<u64>,
}

impl<'de> de::EnumAccess<'de> for TagAccess<'_, 'de> {
    type Error = Error;
    type Variant = Self;

    fn variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<(T::Value, Self), Error> {
        let name = if self.tag.is_some() { TAGGED } else { UNTAGGED };
        let variant = seed.deserialize(name.into_deserializer())?;
        Ok((variant, self))
    }
}

impl<'de> de::VariantAccess<'de> for TagAccess<'_, 'de> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        self.de.fail("a tag holds an item")
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        seed.deserialize(&mut *self.de)
    }

    fn tuple_variant<V: Visitor<'de>>(self, _: usize, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_seq(TagItems {
            de: self.de,
            tag: self.tag,
            step: 0,
        })
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _: &'static [&'static str],
        _: V,
    ) -> Result<V::Value, Error> {
        self.de.fail("a tag is not a struct")
    }
}

/// A tag's two parts as a sequence: its number, then its item.
struct TagItems<'a, 'de> {
    de: &'a mut Decoder<'de>,
    tag: Option<u64>,
    step: u8,
}

impl<'de> de::SeqAccess<'de> for TagItems<'_, 'de> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        self.step += 1;
        match self.step {
            1 => {
                let tag: de::value::U64Deserializer<Error> =
                    self.tag.unwrap_or_default().into_deserializer();
                seed.deserialize(tag).map(Some)
            }
            2 => seed.deserialize(&mut *self.de).map(Some),
            _ => Ok(None),
        }
    }
}
