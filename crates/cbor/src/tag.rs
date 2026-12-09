//! CBOR tags across serde, which has no notion of them.
//!
//! A tag travels between a value and the codec as a serde enum, ciborium's convention:
//!
//! ```text
//! enum "@@TAG@@" {
//!     "@@TAGGED@@"(tag_number, item)   // a tag came before the item
//!     "@@UNTAGGED@@"(item)             // no tag came
//! }
//! ```
//!
//! The encoder recognises the `@@TAGGED@@` tuple variant and writes a tag head instead of a
//! map; the decoder hands a tag to [`Value`](crate::Value) and [`Tagged`] as this enum.
//! [`serialize_tag`] and [`read_tag`] are the two halves both types share.

use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, Deserialize, Deserializer, EnumAccess, SeqAccess, VariantAccess, Visitor};
use serde::ser::{Serialize, SerializeTupleVariant, Serializer};

/// The serde enum a tag travels as.
pub(crate) const TAG_ENUM: &str = "@@TAG@@";
/// Its variant for a tag and its item: the tuple `(tag number, item)`.
pub(crate) const TAGGED: &str = "@@TAGGED@@";
/// Its variant for an item with no tag before it.
pub(crate) const UNTAGGED: &str = "@@UNTAGGED@@";

/// `T` under tag `TAG`: written as the tag, then `T`; read only when that tag comes first.
/// The SDK's blob references are `Tagged<_, 0xCA1B>` over the blob's SHA-256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tagged<T, const TAG: u64>(pub T);

impl<T: Serialize, const TAG: u64> Serialize for Tagged<T, TAG> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serialize_tag(s, TAG, &self.0)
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

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        match read_tag(data)? {
            (Some(tag), item) if tag == TAG => Ok(Tagged(item)),
            (Some(tag), _) => Err(de::Error::custom(format!(
                "expected tag {TAG}, found tag {tag}"
            ))),
            (None, _) => Err(de::Error::custom(format!(
                "expected tag {TAG}, found no tag"
            ))),
        }
    }
}

/// Writes `item` under tag `tag`, as the `@@TAGGED@@` variant.
pub(crate) fn serialize_tag<S: Serializer, T: Serialize + ?Sized>(
    s: S,
    tag: u64,
    item: &T,
) -> Result<S::Ok, S::Error> {
    let mut t = s.serialize_tuple_variant(TAG_ENUM, 0, TAGGED, 2)?;
    t.serialize_field(&tag)?;
    t.serialize_field(item)?;
    t.end()
}

/// Reads the tag enum: the tag number when one came, and the item.
pub(crate) fn read_tag<'de, A, T>(data: A) -> Result<(Option<u64>, T), A::Error>
where
    A: EnumAccess<'de>,
    T: Deserialize<'de>,
{
    let (variant, access) = data.variant::<String>()?;
    match variant.as_str() {
        TAGGED => {
            let (tag, item) = access.tuple_variant(2, PairVisitor(PhantomData))?;
            Ok((Some(tag), item))
        }
        UNTAGGED => Ok((None, access.newtype_variant()?)),
        other => Err(de::Error::custom(format!(
            "an enum `{other}` is not a CBOR tag"
        ))),
    }
}

/// The `@@TAGGED@@` tuple: a tag number and its item.
struct PairVisitor<T>(PhantomData<T>);

impl<'de, T: Deserialize<'de>> Visitor<'de> for PairVisitor<T> {
    type Value = (u64, T);

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a tag number and its item")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(u64, T), A::Error> {
        let tag = seq
            .next_element()?
            .ok_or_else(|| de::Error::custom("a tag without its number"))?;
        let item = seq
            .next_element()?
            .ok_or_else(|| de::Error::custom("a tag without its item"))?;
        Ok((tag, item))
    }
}
