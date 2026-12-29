//! Helpers tables and collections share: checked keys, paged reads, counts and clears.
//!
//! `#[doc(hidden)]` at the crate root: `calimero-sdk`'s own collections (`List`, `PerUser`)
//! use these too, so a change here is a change to them.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::de::DeserializeOwned;

use crate::encoding::key::{self, KeyPart};
use crate::encoding::value;
use crate::error::StorageError;
use crate::store::{check_key_within, RangeCursor, Store, MAX_RANGE_BATCH, MAX_SDK_KEY_BYTES};
use crate::table::{FindOpts, Iter, DEFAULT_LIMIT, MAX_LIMIT};

/// One key-value entry read from the store.
pub type Entry = (Vec<u8>, Vec<u8>);

/// Where a collection's keys start.
///
/// A state field's collection starts at its name, `(name)`, so its keys are
/// `(name, kind, rest..)` as they always were. A collection that is the value of a map
/// (`UnorderedMap<K, Vector<T>>`) starts at the map's path, then `"c"` and its key encoded as
/// one bytes part: `(name, "c", key)`, and so on for each level.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyPath {
    label: String,
    parts: Vec<KeyPart>,
    /// The longest key under this path: its store's [`Store::KEY_LIMIT`].
    limit: usize,
}

impl KeyPath {
    /// A state field's path: its name.
    pub fn root(name: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            parts: vec![KeyPart::Str(name.clone())],
            label: name,
            limit: MAX_SDK_KEY_BYTES,
        }
    }

    /// A state field's path on a store of type `S`.
    pub fn on<S: Store>(name: impl Into<String>) -> Self {
        Self {
            limit: S::KEY_LIMIT,
            ..Self::root(name)
        }
    }

    /// `parts`, a key under this path, encoded; refused over the store's limit.
    pub fn encode(&self, parts: &[KeyPart]) -> Result<Vec<u8>, StorageError> {
        let encoded = key::encode(parts);
        check_key_within(&encoded, self.limit)?;
        Ok(encoded)
    }

    /// The path of the collection nested under the key `key` here.
    pub fn child(&self, key: &[KeyPart]) -> Self {
        let mut parts = self.parts.clone();
        parts.push(KeyPart::Str(NESTED.into()));
        parts.push(KeyPart::Bytes(key::encode(key)));
        Self {
            label: self.label.clone(),
            parts,
            limit: self.limit,
        }
    }

    /// The state field this path starts at, for error messages.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The key parts every key of the collection starts with.
    pub fn parts(&self) -> &[KeyPart] {
        &self.parts
    }

    /// Whether this is a nested collection's path rather than a state field's.
    pub fn is_nested(&self) -> bool {
        self.parts.len() > 1
    }
}

/// The kind part under which a map of collections keeps each key's collection.
pub const NESTED: &str = "c";

/// The key `(path.., kind, rest..)` of a collection, checked.
pub fn collection_key(
    path: &KeyPath,
    kind: &str,
    rest: &[KeyPart],
) -> Result<Vec<u8>, StorageError> {
    let mut parts = path.parts().to_vec();
    parts.push(KeyPart::Str(kind.into()));
    parts.extend_from_slice(rest);
    path.encode(&parts)
}

/// The range covering every key that starts with `prefix`: tags never reach `0xFF`.
pub fn bounds(prefix: &[u8]) -> (Vec<u8>, Vec<u8>) {
    (prefix.to_vec(), [prefix, &[0xFF]].concat())
}

/// The value stored at `key`, decoded; `None` when there is none.
pub fn read_value<S: Store, T: DeserializeOwned>(
    store: &S,
    key: &[u8],
) -> Result<Option<T>, StorageError> {
    store
        .get(key)
        .map(|bytes| value::from_slice(&bytes))
        .transpose()
}

/// Move the count at `key` by `delta` with one `Store::add`; nothing, not even a write, when
/// `delta` is 0.
pub fn add_count<S: Store>(store: &mut S, key: &[u8], delta: i64) -> Result<(), StorageError> {
    if delta != 0 {
        store.add(key, delta)?;
    }
    Ok(())
}

/// Run `step` on each item until one fails: the sum of what the steps before it answered,
/// and the failure.
///
/// A bulk write uses it to move its count by what it did even when a write is refused
/// (`RunLimit`) partway: the host wrote nothing for the refused write and kept the ones
/// before it, so the count must cover exactly those.
pub fn until_failure<I>(
    items: impl IntoIterator<Item = I>,
    mut step: impl FnMut(I) -> Result<u64, StorageError>,
) -> (u64, Option<StorageError>) {
    let mut done = 0;
    for item in items {
        match step(item) {
            Ok(n) => done += n,
            Err(e) => return (done, Some(e)),
        }
    }
    (done, None)
}

/// A count of `n` stored entries as a positive count change.
pub fn added_delta(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A number of stored entries as a negative count change: a run removes far fewer than
/// `i64::MAX`.
pub fn removed_delta(n: u64) -> i64 {
    -i64::try_from(n).unwrap_or(i64::MAX)
}

/// Every entry a cursor reads, pulled [`MAX_RANGE_BATCH`] at a time as the loop reaches it:
/// one host call per batch, none ahead of the loop, and none once it stops.
///
/// It holds the cursor, not the store, so the loop may write to the store as it goes; the
/// cursor still reads the state as of its first batch.
pub struct Entries<C> {
    cursor: C,
    batch: std::vec::IntoIter<Entry>,
    done: bool,
}

impl<C: RangeCursor> Iterator for Entries<C> {
    type Item = Entry;

    fn next(&mut self) -> Option<Entry> {
        loop {
            if let Some(entry) = self.batch.next() {
                return Some(entry);
            }
            if self.done {
                return None;
            }
            let batch = self.cursor.next(MAX_RANGE_BATCH);
            self.done = batch.is_empty();
            self.batch = batch.into_iter();
        }
    }
}

/// Every entry `cursor` reads; see [`Entries`].
pub fn entries<C: RangeCursor>(cursor: C) -> Entries<C> {
    Entries {
        cursor,
        batch: Vec::new().into_iter(),
        done: false,
    }
}

/// Every entry under the encoded `base`, in key order, through one cursor.
pub fn scan<S: Store>(store: &S, base: &[u8]) -> Entries<S::Range> {
    let (start, end) = bounds(base);
    entries(store.range(&start, &end, false))
}

/// The non-negative count at `key` (absent is 0), as `Store::add` keeps it; `name` names it
/// in the error.
pub fn read_count<S: Store>(store: &S, key: &[u8], name: &str) -> Result<u64, StorageError> {
    let n = match store.get(key) {
        Some(bytes) => value::int_from_slice(&bytes)?,
        None => 0,
    };
    u64::try_from(n).map_err(|_| StorageError::BadCounter(name.into()))
}

/// Delete every key under `prefix`, a batch of at most [`MAX_RANGE_BATCH`] at a time, and
/// return how many there were.
pub fn clear_prefix<S: Store>(store: &mut S, prefix: &[u8]) -> Result<u64, StorageError> {
    // With no cap, `delete_some` stops only on an empty batch, so the extra read it makes
    // after reaching a cap never happens.
    let (removed, done) = delete_some(store, prefix, u64::MAX);
    done.map(|_| removed)
}

/// Delete at most `max` keys under `prefix`, in key order, a batch at a time; returns how
/// many were deleted, and whether none is left or the delete that failed (those before it
/// stay deleted, and are counted).
pub fn delete_some<S: Store>(
    store: &mut S,
    prefix: &[u8],
    max: u64,
) -> (u64, Result<bool, StorageError>) {
    let (start, end) = bounds(prefix);
    let mut removed = 0;
    while removed < max {
        // A fresh cursor per batch: the previous batch is gone, so this one starts after it.
        let want = (max - removed).min(u64::from(MAX_RANGE_BATCH)) as u32;
        let batch = store.range(&start, &end, false).next(want);
        if batch.is_empty() {
            return (removed, Ok(true));
        }
        for (k, _) in batch {
            if let Err(e) = store.delete(&k) {
                return (removed, Err(e));
            }
            removed += 1;
        }
    }
    (
        removed,
        Ok(store.range(&start, &end, false).next(1).is_empty()),
    )
}

/// Read up to `limit + 1` entries under the encoded `base` and cut the page at `limit`.
///
/// `from` and `to` are further parts after `base`; the cursor is the base64url of the last
/// key of the previous page and must lie under `base`.
pub fn read_page<S: Store>(
    store: &S,
    base: &[u8],
    opts: &FindOpts,
) -> Result<(Vec<Entry>, Option<String>), StorageError> {
    let limit = opts.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT) as usize;
    if limit == 0 {
        check_key_within(base, S::KEY_LIMIT)?;
        return Ok((Vec::new(), None));
    }
    let (start, end) = read_bounds::<S>(base, opts)?;
    let mut cursor = store.range(&start, &end, opts.reverse);
    let mut entries = Vec::with_capacity(limit + 1);
    while entries.len() <= limit {
        let want = (limit + 1 - entries.len()).min(MAX_RANGE_BATCH as usize);
        let batch = cursor.next(want as u32);
        if batch.is_empty() {
            break;
        }
        entries.extend(batch);
    }
    let next = if entries.len() > limit {
        entries.truncate(limit);
        entries.last().map(|(k, _)| URL_SAFE_NO_PAD.encode(k))
    } else {
        None
    };
    Ok((entries, next))
}

/// The `[start, end)` a read under `base` covers with `opts`' `from`, `to` and `cursor`.
fn read_bounds<S: Store>(base: &[u8], opts: &FindOpts) -> Result<(Vec<u8>, Vec<u8>), StorageError> {
    check_key_within(base, S::KEY_LIMIT)?;
    let (mut start, mut end) = bounds(base);
    if let Some(from) = &opts.from {
        start = [base, &key::encode(from)].concat();
        check_key_within(&start, S::KEY_LIMIT)?;
    }
    if let Some(to) = &opts.to {
        end = [base, &key::encode(to)].concat();
        check_key_within(&end, S::KEY_LIMIT)?;
    }
    if let Some(cursor) = &opts.cursor {
        let last = URL_SAFE_NO_PAD
            .decode(cursor)
            .map_err(|_| StorageError::BadCursor)?;
        if last.len() > S::KEY_LIMIT || !last.starts_with(base) {
            return Err(StorageError::BadCursor);
        }
        if opts.reverse {
            end = last;
        } else {
            // The smallest key after `last`.
            start = [last.as_slice(), &[0x00]].concat();
        }
    }
    Ok((start, end))
}

/// Every entry under `base` within `opts`' bounds, decoded, through one cursor: one range
/// open, then one host call per batch of `opts.limit` (1,000 unset), with no entry read
/// twice and none read ahead of the batch.
pub fn iter_entries<'a, S: Store, T: 'a>(
    store: &'a S,
    base: &[u8],
    opts: &FindOpts,
    mut decode: impl FnMut(Entry) -> Result<T, StorageError> + 'a,
) -> Iter<'a, T> {
    let batch = opts
        .limit
        .unwrap_or(MAX_RANGE_BATCH)
        .clamp(1, MAX_RANGE_BATCH);
    let (start, end) = match read_bounds::<S>(base, opts) {
        Ok(b) => b,
        Err(e) => return Iter::failed(e),
    };
    let reverse = opts.reverse;
    let mut cursor: Option<S::Range> = None;
    Iter::from_batches(move || {
        let cursor = cursor.get_or_insert_with(|| store.range(&start, &end, reverse));
        cursor.next(batch).into_iter().map(&mut decode).collect()
    })
}

/// The parts of a stored key after its `base` bytes; `Decode` when they are not a key.
pub fn key_after(stored: &[u8], base: &[u8]) -> Result<Vec<KeyPart>, StorageError> {
    stored
        .strip_prefix(base)
        .and_then(key::decode)
        .ok_or_else(|| StorageError::Decode("not a key of this collection".into()))
}
