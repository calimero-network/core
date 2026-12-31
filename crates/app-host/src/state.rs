//! Read access to committed app state and the generation-prefixed key layout.

use std::collections::BTreeMap;
use std::ops::Bound;

/// A key and its value.
pub type KeyValue = (Vec<u8>, Vec<u8>);

/// Lower and upper bounds of a key range.
pub(crate) type KeyBounds<'k> = (Bound<&'k [u8]>, Bound<&'k [u8]>);

/// The generation every app uses: migrations are not enabled, so no rebuild allocates
/// another.
pub const GENERATION: u64 = 0;

/// The stored key of a key: 8-byte big-endian generation ‖ key.
#[must_use]
pub fn stored_key(generation: u64, key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + key.len());
    out.extend_from_slice(&generation.to_be_bytes());
    out.extend_from_slice(key);
    out
}

/// Why a [`StateView`] could not answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadFault {
    /// The read was to be from memory alone, and needs the disk.
    NotCached,
    /// The state could not be read, which the [`StateView`] logs.
    Failed,
}

/// The entries of a [`StateView::range`]; one that fails is the last.
pub type Entries<'s> = Box<dyn Iterator<Item = Result<KeyValue, ReadFault>> + 's>;

/// App state at one applied index. Keys are full stored keys, generation included.
/// A `cached` read answers [`ReadFault::NotCached`] rather than wait for the disk.
pub trait StateView: Send + Sync {
    /// The value stored under `key`.
    fn get(&self, key: &[u8], cached: bool) -> Result<Option<Vec<u8>>, ReadFault>;

    /// Entries in `[start, end)` in key order, or in reverse order when `reverse` is set.
    /// An empty `end` is unbounded. Implementations yield entries lazily.
    fn range<'s>(&'s self, start: &[u8], end: &[u8], reverse: bool, cached: bool) -> Entries<'s>;
}

impl StateView for BTreeMap<Vec<u8>, Vec<u8>> {
    fn get(&self, key: &[u8], _cached: bool) -> Result<Option<Vec<u8>>, ReadFault> {
        Ok(BTreeMap::get(self, key).cloned())
    }

    fn range<'s>(&'s self, start: &[u8], end: &[u8], reverse: bool, _cached: bool) -> Entries<'s> {
        let Some(bounds) = bounds(start, end) else {
            return Box::new(std::iter::empty());
        };
        let iter =
            BTreeMap::range::<[u8], _>(self, bounds).map(|(k, v)| Ok((k.clone(), v.clone())));
        if reverse {
            Box::new(iter.rev())
        } else {
            Box::new(iter)
        }
    }
}

/// `[start, end)` as range bounds, with an empty `end` unbounded; `None` when empty,
/// so `BTreeMap::range` never sees `start > end`.
pub(crate) fn bounds<'k>(start: &'k [u8], end: &'k [u8]) -> Option<KeyBounds<'k>> {
    if end.is_empty() {
        return Some((Bound::Included(start), Bound::Unbounded));
    }
    if start >= end {
        return None;
    }
    Some((Bound::Included(start), Bound::Excluded(end)))
}
