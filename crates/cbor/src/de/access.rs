//! serde's access types over the decoder: how a visitor walks an array or map, an enum's
//! variant, and a tag.

use serde::de::{self, DeserializeSeed, IntoDeserializer, Visitor};

use super::{Decoder, Head};
use crate::tag::{TAGGED, UNTAGGED};
use crate::Error;

/// The items of an array or the entries of a map: `left` of them, or until a break.
pub(super) struct Items<'a, 'de> {
    de: &'a mut Decoder<'de>,
    left: Option<u64>,
}

impl<'a, 'de> Items<'a, 'de> {
    pub(super) fn new(de: &'a mut Decoder<'de>, left: Option<u64>) -> Self {
        Self { de, left }
    }

    /// Whether another item follows (consuming the break that ends an indefinite one).
    fn more(&mut self) -> Result<bool, Error> {
        match &mut self.left {
            Some(0) => Ok(false),
            Some(n) => {
                *n -= 1;
                Ok(true)
            }
            None if matches!(self.de.peek()?, Head::Break) => {
                self.de.head()?;
                Ok(false)
            }
            None => Ok(true),
        }
    }

    /// The next item, unless none is left.
    fn next<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Error> {
        if !self.more()? {
            return Ok(None);
        }
        seed.deserialize(&mut *self.de).map(Some)
    }

    /// A size hint for `left`, never more than the input could hold at `min_bytes` an item,
    /// so a forged length allocates nothing past the input.
    fn capped(&self, min_bytes: usize) -> Option<usize> {
        let most = self.de.left() / min_bytes;
        self.left
            .and_then(|n| usize::try_from(n).ok())
            .map(|n| n.min(most))
    }
}

impl<'de> de::SeqAccess<'de> for Items<'_, 'de> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        self.next(seed)
    }

    fn size_hint(&self) -> Option<usize> {
        self.capped(1)
    }
}

impl<'de> de::MapAccess<'de> for Items<'_, 'de> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        self.next(seed)
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<T::Value, Error> {
        seed.deserialize(&mut *self.de)
    }

    fn size_hint(&self) -> Option<usize> {
        // A key and a value: at least two bytes an entry.
        self.capped(2)
    }
}

/// A Rust enum's variant: its name (text), then its content, unless it is a unit variant.
pub(super) struct VariantAccess<'a, 'de> {
    de: &'a mut Decoder<'de>,
    unit: bool,
}

impl<'a, 'de> VariantAccess<'a, 'de> {
    /// A unit variant: the name alone.
    pub(super) fn unit(de: &'a mut Decoder<'de>) -> Self {
        Self { de, unit: true }
    }

    /// A variant with content: the name, then the content (the map head already read).
    pub(super) fn with_content(de: &'a mut Decoder<'de>) -> Self {
        Self { de, unit: false }
    }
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

/// A tag, read as the tag enum: variant [`TAGGED`] is the tuple `(tag, item)`, [`UNTAGGED`]
/// the item alone (no tag came before it).
pub(super) struct TagAccess<'a, 'de> {
    de: &'a mut Decoder<'de>,
    tag: Option<u64>,
}

impl<'a, 'de> TagAccess<'a, 'de> {
    /// The tag already read (`None`: no tag), its item next in `de`.
    pub(super) fn new(de: &'a mut Decoder<'de>, tag: Option<u64>) -> Self {
        Self { de, tag }
    }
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
    /// How many parts were given.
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
                let number: de::value::U64Deserializer<Error> =
                    self.tag.unwrap_or_default().into_deserializer();
                seed.deserialize(number).map(Some)
            }
            2 => seed.deserialize(&mut *self.de).map(Some),
            _ => Ok(None),
        }
    }
}
