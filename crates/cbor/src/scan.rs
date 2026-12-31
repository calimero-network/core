//! The byte strings under one tag, found while an item is read, so none of it is kept.

use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, VariantAccess, Visitor};

use crate::{de::Decoder, Error};

/// The `N`-byte strings directly under tag `tag` in the first CBOR item of `bytes`, in the order
/// they appear. What else that tag holds is read, not searched.
///
/// # Errors
/// Exactly when [`crate::from_slice`] refuses `bytes` as a [`crate::Value`].
pub fn tagged_bytes<const N: usize>(bytes: &[u8], tag: u64) -> Result<Vec<[u8; N]>, Error> {
    let mut found = Vec::new();
    Scan {
        tag,
        place: Place::Outside,
        found: &mut found,
    }
    .deserialize(&mut Decoder::new(bytes))?;
    Ok(found)
}

/// Where an item sits relative to the tag looked for.
#[derive(Clone, Copy)]
enum Place {
    Outside,
    /// The tag's own item.
    Directly,
    /// Within that item.
    Deeper,
}

/// Reads one item, adding what it finds to `found`.
struct Scan<'a, const N: usize> {
    tag: u64,
    place: Place,
    found: &'a mut Vec<[u8; N]>,
}

impl<const N: usize> Scan<'_, N> {
    /// The scan of an item at `place`.
    fn at(&mut self, place: Place) -> Scan<'_, N> {
        Scan {
            tag: self.tag,
            place,
            found: self.found,
        }
    }

    /// The scan of an item this array, map or other tag holds.
    fn child(&mut self) -> Scan<'_, N> {
        self.at(match self.place {
            Place::Outside => Place::Outside,
            Place::Directly | Place::Deeper => Place::Deeper,
        })
    }
}

impl<'de, const N: usize> DeserializeSeed<'de> for Scan<'_, N> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de, const N: usize> Visitor<'de> for Scan<'_, N> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a CBOR item")
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_i128<E: de::Error>(self, _: i128) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u128<E: de::Error>(self, v: u128) -> Result<(), E> {
        // `Value` refuses these too, and the two must refuse the same input.
        i128::try_from(v)
            .map(drop)
            .map_err(|_| E::custom("an integer past i128"))
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<(), E> {
        if let (Place::Directly, Ok(id)) = (self.place, v.try_into()) {
            self.found.push(id);
        }
        Ok(())
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: de::SeqAccess<'de>>(mut self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(self.child())?.is_some() {}
        Ok(())
    }

    fn visit_map<A: de::MapAccess<'de>>(mut self, mut map: A) -> Result<(), A::Error> {
        while map.next_key_seed(self.child())?.is_some() {
            map.next_value_seed(self.child())?;
        }
        Ok(())
    }

    fn visit_enum<A: de::EnumAccess<'de>>(self, data: A) -> Result<(), A::Error> {
        // `deserialize_any` gives an enum only for a tag that came, so the variant is known.
        let (IgnoredAny, tagged) = data.variant()?;
        tagged.tuple_variant(2, TagPair(self))
    }
}

/// A tag's number and item, the item read by the scan of the tag's own place.
struct TagPair<'a, const N: usize>(Scan<'a, N>);

impl<'de, const N: usize> Visitor<'de> for TagPair<'_, N> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a tag number and its item")
    }

    fn visit_seq<A: de::SeqAccess<'de>>(mut self, mut pair: A) -> Result<(), A::Error> {
        let number: Option<u64> = pair.next_element()?;
        let item = match self.0.place {
            Place::Outside if number == Some(self.0.tag) => self.0.at(Place::Directly),
            _ => self.0.child(),
        };
        pair.next_element_seed(item).map(drop)
    }
}
