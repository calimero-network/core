//! A value under a required CBOR tag, for a type whose encoding is a tag (the SDK's blob
//! references, tag `0xCA1B` over the blob's SHA-256).

use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, Deserialize, Deserializer, Visitor};
use serde::ser::{Serialize, SerializeTupleVariant, Serializer};

use crate::{TAGGED, TAG_ENUM, UNTAGGED};

/// `T` under tag `TAG`: written as the tag, then `T`; read only when that tag comes first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tagged<T, const TAG: u64>(pub T);

impl<T: Serialize, const TAG: u64> Serialize for Tagged<T, TAG> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut t = s.serialize_tuple_variant(TAG_ENUM, 0, TAGGED, 2)?;
        t.serialize_field(&TAG)?;
        t.serialize_field(&self.0)?;
        t.end()
    }
}

impl<'de, T: Deserialize<'de>, const TAG: u64> Deserialize<'de> for Tagged<T, TAG> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_enum(TAG_ENUM, &[TAGGED, UNTAGGED], TaggedVisitor(PhantomData))
    }
}

struct TaggedVisitor<T, const TAG: u64>(PhantomData<T>);

impl<'de, T: Deserialize<'de>, const TAG: u64> Visitor<'de> for TaggedVisitor<T, TAG> {
    type Value = Tagged<T, TAG>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "an item under tag {TAG}")
    }

    fn visit_enum<A: de::EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        use de::VariantAccess as _;
        let (variant, access) = data.variant::<String>()?;
        if variant != TAGGED {
            return Err(de::Error::custom(format!(
                "expected tag {TAG}, found no tag"
            )));
        }
        access.tuple_variant(2, PairOf::<T, TAG>(PhantomData))
    }
}

struct PairOf<T, const TAG: u64>(PhantomData<T>);

impl<'de, T: Deserialize<'de>, const TAG: u64> Visitor<'de> for PairOf<T, TAG> {
    type Value = Tagged<T, TAG>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tag {TAG} and its item")
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let tag: u64 = seq
            .next_element()?
            .ok_or_else(|| de::Error::custom("a tag without its number"))?;
        if tag != TAG {
            return Err(de::Error::custom(format!(
                "expected tag {TAG}, found tag {tag}"
            )));
        }
        let item = seq
            .next_element()?
            .ok_or_else(|| de::Error::custom("a tag without its item"))?;
        Ok(Tagged(item))
    }
}
