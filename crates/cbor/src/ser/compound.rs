//! The encoder's compound serializers: arrays, maps (and structs), tuple variants and tags.
//!
//! An item with a known length is written in place behind its head. One whose length is
//! not known until it ends, or a map that must be sorted, is held encoded and written by
//! `finish`:
//!
//! ```text
//! sorted map:  key₁ value₁ ─┐
//!              key₂ value₂ ─┼─ each entry encoded on its own,
//!              key₃ value₃ ─┘  sorted by the key's bytes, then written behind the map head
//! ```

use serde::ser::{self, Serialize};

use super::{encode, head, text, write, Order};
use crate::wire::{ARRAY, MAP, TAG, UINT};
use crate::Error;

/// Items held until their count is known.
struct Held {
    bytes: Vec<u8>,
    count: u64,
}

/// An array (a seq, tuple or tuple struct).
pub(crate) struct Seq<'a> {
    out: &'a mut Vec<u8>,
    order: Order,
    /// `None` when the length was given and the items go straight into `out`.
    held: Option<Held>,
}

impl<'a> Seq<'a> {
    pub(super) fn new(out: &'a mut Vec<u8>, order: Order, len: Option<usize>) -> Self {
        let held = match len {
            Some(n) => {
                head(out, ARRAY, n as u64);
                None
            }
            None => Some(Held {
                bytes: Vec::new(),
                count: 0,
            }),
        };
        Self { out, order, held }
    }

    fn item<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Error> {
        let out = match &mut self.held {
            Some(held) => {
                held.count += 1;
                &mut held.bytes
            }
            None => &mut *self.out,
        };
        write(out, self.order, v)
    }

    fn finish(self) -> Result<(), Error> {
        if let Some(held) = self.held {
            head(self.out, ARRAY, held.count);
            self.out.extend_from_slice(&held.bytes);
        }
        Ok(())
    }
}

/// serde's three sequence traits, all an array.
macro_rules! impl_seq {
    ($($trait:ident::$method:ident),*) => {$(
        impl ser::$trait for Seq<'_> {
            type Ok = ();
            type Error = Error;

            fn $method<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Error> {
                self.item(v)
            }

            fn end(self) -> Result<(), Error> {
                self.finish()
            }
        }
    )*};
}

impl_seq!(
    SerializeSeq::serialize_element,
    SerializeTuple::serialize_element,
    SerializeTupleStruct::serialize_field
);

/// A map, struct or struct variant's content.
pub(crate) struct Map<'a> {
    out: &'a mut Vec<u8>,
    order: Order,
    /// The entries, each encoded, until `finish`; `None` when written in place (in order,
    /// with a known length).
    held: Option<Vec<(Vec<u8>, Vec<u8>)>>,
    /// A key given by `serialize_key`, waiting for its value.
    key: Option<Vec<u8>>,
}

impl<'a> Map<'a> {
    pub(super) fn new(out: &'a mut Vec<u8>, order: Order, len: Option<usize>) -> Self {
        let held = match (order, len) {
            (Order::AsGiven, Some(n)) => {
                head(out, MAP, n as u64);
                None
            }
            (_, n) => Some(Vec::with_capacity(n.unwrap_or(0))),
        };
        Self {
            out,
            order,
            held,
            key: None,
        }
    }

    /// One entry, its key already encoded.
    fn entry<T: Serialize + ?Sized>(&mut self, key: Vec<u8>, v: &T) -> Result<(), Error> {
        match &mut self.held {
            Some(entries) => entries.push((key, encode(v, self.order, 0)?)),
            None => {
                self.out.extend_from_slice(&key);
                write(self.out, self.order, v)?;
            }
        }
        Ok(())
    }

    /// One struct field: its name is its key.
    fn field<T: Serialize + ?Sized>(&mut self, name: &str, v: &T) -> Result<(), Error> {
        let mut key = Vec::with_capacity(name.len() + 2);
        text(&mut key, name);
        self.entry(key, v)
    }

    fn finish(self) -> Result<(), Error> {
        let Some(mut entries) = self.held else {
            return Ok(());
        };
        if self.order == Order::Sorted {
            entries.sort_by(|a, b| a.0.cmp(&b.0));
        }
        head(self.out, MAP, entries.len() as u64);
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
        self.key = Some(encode(k, self.order, 0)?);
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

/// serde's two struct traits, both a map keyed by field name.
macro_rules! impl_struct {
    ($($trait:ident),*) => {$(
        impl ser::$trait for Map<'_> {
            type Ok = ();
            type Error = Error;

            fn serialize_field<T: Serialize + ?Sized>(
                &mut self,
                name: &'static str,
                v: &T,
            ) -> Result<(), Error> {
                self.field(name, v)
            }

            fn end(self) -> Result<(), Error> {
                self.finish()
            }
        }
    )*};
}

impl_struct!(SerializeStruct, SerializeStructVariant);

/// A tuple variant's fields, written in place behind the array head the encoder wrote; or a
/// tag (the `@@TAGGED@@` variant), whose first field is the tag number.
pub(crate) struct Variant<'a> {
    out: &'a mut Vec<u8>,
    order: Order,
    /// Whether the next field is a tag number, to be written as a tag head.
    tag_number_next: bool,
}

impl<'a> Variant<'a> {
    pub(super) fn fields(out: &'a mut Vec<u8>, order: Order) -> Self {
        Self {
            out,
            order,
            tag_number_next: false,
        }
    }

    pub(super) fn tag(out: &'a mut Vec<u8>, order: Order) -> Self {
        Self {
            out,
            order,
            tag_number_next: true,
        }
    }
}

impl ser::SerializeTupleVariant for Variant<'_> {
    type Ok = ();
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Error> {
        if !self.tag_number_next {
            return write(self.out, self.order, v);
        }
        // The tag number encodes as an unsigned integer; the same head under major type 6
        // is the tag.
        self.tag_number_next = false;
        let mut n = encode(v, self.order, 9)?;
        match n.first_mut() {
            Some(first) if *first >> 5 == UINT => *first = (*first & 0x1f) | (TAG << 5),
            _ => return Err(Error::Custom("a tag number is an unsigned integer".into())),
        }
        self.out.extend_from_slice(&n);
        Ok(())
    }

    fn end(self) -> Result<(), Error> {
        Ok(())
    }
}
