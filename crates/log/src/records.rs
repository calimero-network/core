//! Rows kept in the order of their keys, for a machine that reads them from the disk.
//!
//! A hidden row ([`crate::store::hide`]) lies where an HMAC of its key puts it, so a range of
//! keys is not a range of rows. A tag named in [`crate::Config::ordered_tags`] is stored as
//! `ORDERED ‖ tag ‖ key` with the value alone instead, and read through a [`RecordsView`].
//! Only the `state` column holds that shape: a state digest, a state size, a snapshot file and
//! a backup carry each row as the hidden row it stands for, so replicas that store their rows
//! differently agree.
//!
//! Spec: [Records on disk](https://calimero-network.github.io/core/protocol/storage/#records-on-disk)

use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use eyre::Result as EyreResult;
use rocksdb::{
    DBRawIteratorWithThreadMode, ErrorKind, ReadOptions, ReadTier, SnapshotWithThreadMode,
};
use serde::{Deserialize, Serialize};

use crate::sizes::row_bytes;
use crate::store::{
    hide, meta_key, state_key, state_prefix, unwrap_hidden, wrap_hidden, Column, Db, GroupState,
    Overlay, Rocks, Transaction, GENERATION_META, HIDDEN_LEN,
};
use crate::types::GroupId;

/// The first byte of an ordered row's key; no machine's tag.
pub(crate) const ORDERED: u8 = 1;

/// The meta row of a group's [`Count`].
pub(crate) const COUNT_META: &str = "records";

/// Rows a conversion moves in one batch, by their bytes.
const CONVERT_BATCH_BYTES: usize = 4 * 1024 * 1024;

/// How many ordered rows a group holds, and the bytes of their keys and values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Count {
    pub rows: i64,
    pub bytes: i64,
}

impl Count {
    pub(crate) fn plus(self, more: Self) -> Self {
        Self {
            rows: self.rows + more.rows,
            bytes: self.bytes + more.bytes,
        }
    }

    /// What replacing `old` with `new` under `key` changes.
    pub(crate) fn change(key: &[u8], old: Option<&[u8]>, new: Option<&[u8]>) -> Self {
        let of = |v: Option<&[u8]>| {
            v.map_or_else(Self::default, |v| Self {
                rows: 1,
                bytes: i64::try_from(key.len() + v.len()).unwrap_or(i64::MAX),
            })
        };
        let (old, new) = (of(old), of(new));
        Self {
            rows: new.rows - old.rows,
            bytes: new.bytes - old.bytes,
        }
    }
}

/// A group's [`Count`] and the applied index it was taken at.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct CountAt {
    pub index: u64,
    pub count: Count,
}

/// Where the ordered row of `key` lies in its group's state.
pub(crate) fn ordered_key(tag: u8, key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + key.len());
    out.extend_from_slice(&[ORDERED, tag]);
    out.extend_from_slice(key);
    out
}

/// The tag and key of an ordered row, from where it lies.
pub(crate) fn split_ordered(stored: &[u8]) -> Option<(u8, &[u8])> {
    match stored {
        [ORDERED, tag, key @ ..] => Some((*tag, key)),
        _ => None,
    }
}

impl Db {
    pub(crate) fn is_ordered(&self, tag: u8) -> bool {
        self.ordered_tags.contains(&tag)
    }

    /// A stored row as digests, sizes and snapshot files carry it.
    pub(crate) fn portable<'r>(
        &self,
        group: GroupId,
        key: &'r [u8],
        value: &'r [u8],
    ) -> (Cow<'r, [u8]>, Cow<'r, [u8]>) {
        match split_ordered(key) {
            Some((tag, key)) => (
                hide(&self.hider, group, tag, key).into(),
                wrap_hidden(key, value).into(),
            ),
            None => (key.into(), value.into()),
        }
    }

    /// Stage a row a snapshot file or a backup carries, in the shape this node stores it.
    pub(crate) fn stage_portable(
        &self,
        tx: &mut Transaction,
        (group, generation): (GroupId, u32),
        key: &[u8],
        value: &[u8],
        count: &mut Count,
    ) -> EyreResult<()> {
        if let Some((tag, inner, value)) = self.orders(group, key, value) {
            *count = count.plus(Count::change(inner, None, Some(value)));
            let at = ordered_key(tag, inner);
            return self.stage_state(tx, group, generation, &at, Some(value));
        }
        self.stage_state(tx, group, generation, key, Some(value))
    }

    /// The tag, key and value of a hidden row this node keeps in order.
    fn orders<'r>(
        &self,
        group: GroupId,
        key: &[u8],
        value: &'r [u8],
    ) -> Option<(u8, &'r [u8], &'r [u8])> {
        let tag = *key.first().filter(|t| self.is_ordered(**t))?;
        if key.len() != HIDDEN_LEN {
            return None;
        }
        let (inner, value) = unwrap_hidden(value)?;
        (hide(&self.hider, group, tag, inner) == key).then_some((tag, inner, value))
    }

    /// Bring the rows of a group's state to the shape this node stores them in, after
    /// [`crate::Config::ordered_tags`] changed. Each batch moves its rows whole, so one a crash
    /// cut short is taken up at the next open.
    pub(crate) fn settle_records(&self, group: GroupId, generation: u32) -> EyreResult<()> {
        for tag in self.ordered_tags {
            self.convert(group, generation, &[*tag])?;
        }
        let mut next = Some(0);
        while let Some(tag) = self.ordered_tag_from(group, generation, next)? {
            if !self.is_ordered(tag) {
                self.convert(group, generation, &[ORDERED, tag])?;
            }
            next = tag.checked_add(1);
        }
        Ok(())
    }

    /// The first tag from `tag` on that a group holds ordered rows under.
    fn ordered_tag_from(
        &self,
        group: GroupId,
        generation: u32,
        tag: Option<u8>,
    ) -> EyreResult<Option<u8>> {
        let Some(tag) = tag else {
            return Ok(None);
        };
        let prefix = state_prefix(group, generation);
        let mut found = None;
        self.scan_uncached(
            Column::State,
            &state_key(group, generation, &[ORDERED, tag]),
            |stored, _| {
                let key = stored.strip_prefix(prefix.as_slice());
                found = key.and_then(split_ordered).map(|(tag, _)| tag);
                Ok(false)
            },
        )?;
        Ok(found)
    }

    fn convert(&self, group: GroupId, generation: u32, from: &[u8]) -> EyreResult<()> {
        let prefix = state_prefix(group, generation);
        let (mut tx, mut pending, mut moved) = (Transaction::default(), 0_usize, 0_u64);
        self.scan_uncached(
            Column::State,
            &state_key(group, generation, from),
            |stored, value| {
                let Some(key) = stored
                    .strip_prefix(prefix.as_slice())
                    .filter(|k| k.starts_with(from))
                else {
                    return Ok(false);
                };
                if moved == 0 {
                    self.stage_drop_meta(&mut tx, group, COUNT_META);
                }
                if split_ordered(key).is_some() {
                    let (at, row) = self.portable(group, key, value);
                    self.stage_state(&mut tx, group, generation, &at, Some(&row))?;
                } else {
                    let Some((tag, inner, value)) = self.orders(group, key, value) else {
                        eyre::bail!("group {group}: a hidden row does not read");
                    };
                    let at = ordered_key(tag, inner);
                    self.stage_state(&mut tx, group, generation, &at, Some(value))?;
                }
                self.stage_state(&mut tx, group, generation, key, None)?;
                moved += 1;
                pending += stored.len() + value.len();
                if pending >= CONVERT_BATCH_BYTES {
                    self.commit(&std::mem::take(&mut tx), false)?;
                    pending = 0;
                }
                Ok(true)
            },
        )?;
        if moved > 0 {
            self.commit(&tx, false)?;
            tracing::info!(
                group,
                rows = moved,
                ordered = from.first() != Some(&ORDERED),
                "the state's records were brought to the shape this node stores"
            );
        }
        Ok(())
    }

    /// Count a group's ordered rows, for a count that is missing or of another index.
    pub(crate) fn count_records(&self, group: GroupId, generation: u32) -> EyreResult<Count> {
        let mut count = Count::default();
        let prefix = state_key(group, generation, &[ORDERED]);
        self.scan_uncached(Column::State, &prefix, |stored, value| {
            if !stored.starts_with(&prefix) {
                return Ok(false);
            }
            count = count.plus(Count::change(
                &stored[prefix.len() + 1..],
                None,
                Some(value),
            ));
            Ok(true)
        })?;
        Ok(count)
    }
}

/// The bytes a stored row counts for in its state's size.
pub(crate) fn portable_bytes(key: &[u8], value: &[u8]) -> u64 {
    match split_ordered(key) {
        // `tag ‖ HMAC`, and the key's length and the key before the value.
        Some((_, inner)) => {
            row_bytes(&[], value) + (HIDDEN_LEN + size_of::<u32>() + inner.len()) as u64
        }
        None => row_bytes(key, value),
    }
}

/// Why a [`RecordsView`] could not answer.
#[derive(Debug, thiserror::Error)]
pub enum RecordsError {
    /// The read was to be from memory alone, and needs the disk.
    #[error("the record is not in memory")]
    NotCached,
    #[error("a record could not be read: {0}")]
    Failed(String),
}

impl From<rocksdb::Error> for RecordsError {
    fn from(e: rocksdb::Error) -> Self {
        match e.kind() {
            ErrorKind::Incomplete => Self::NotCached,
            _ => Self::Failed(e.to_string()),
        }
    }
}

type Row = (Vec<u8>, Vec<u8>);

/// A group's records under one ordered tag as they were when the view was taken: the rows of
/// the calls in flight over the disk's. It holds back the space of rows replaced since, so it
/// lives no longer than the run that reads it.
pub struct RecordsView {
    /// Borrows from `db`: declared first, so dropped first.
    disk: SnapshotWithThreadMode<'static, Rocks>,
    db: Arc<Db>,
    group: GroupId,
    /// `group ‖ generation`, or why the view answers nothing.
    prefix: Result<Vec<u8>, String>,
    tag: u8,
    ahead: Option<Arc<Overlay>>,
}

impl fmt::Debug for RecordsView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordsView")
            .field("group", &self.group)
            .finish_non_exhaustive()
    }
}

impl GroupState {
    /// Whether this node keeps the rows under `tag` in the order of their keys.
    #[must_use]
    pub fn orders(&self, tag: u8) -> bool {
        self.db.is_ordered(tag)
    }

    /// How many ordered rows the group holds, as of its last applied batch: this node's own
    /// figure (0 where it keeps none), so nothing an apply decides may rest on it.
    #[must_use]
    pub fn records_count(&self) -> Count {
        self.flags.records()
    }

    /// The rows under the ordered `tag` as they are now, whatever is written later. Taken under
    /// the applied state's lock, they are those of the applied index read with them.
    #[must_use]
    pub fn records(&self, tag: u8) -> RecordsView {
        let disk = self.db.db.snapshot();
        // SAFETY: the snapshot borrows the database `db` keeps open, and is dropped before it.
        let disk = unsafe {
            std::mem::transmute::<
                SnapshotWithThreadMode<'_, Rocks>,
                SnapshotWithThreadMode<'static, Rocks>,
            >(disk)
        };
        RecordsView {
            prefix: self.prefix_in(&disk).map_err(|e| e.to_string()),
            disk,
            db: Arc::clone(&self.db),
            group: self.group,
            tag,
            ahead: self.overlay.clone(),
        }
    }

    /// Where the group's state lies in `disk`. A group without a state there has no records to
    /// answer with, which is not an empty state.
    fn prefix_in(&self, disk: &SnapshotWithThreadMode<'_, Rocks>) -> EyreResult<Vec<u8>> {
        if self.flags.removed.load(Ordering::Acquire) {
            eyre::bail!("the group was removed");
        }
        let key = meta_key(self.group, GENERATION_META);
        let stored = disk.get_cf(&self.db.cf(Column::Meta)?, key)?;
        let generation = stored.map(|g| calimero_cbor::from_slice(&g)).transpose()?;
        Ok(state_prefix(self.group, generation.unwrap_or(0)))
    }
}

impl RecordsView {
    fn options(cached: bool) -> ReadOptions {
        let mut opts = ReadOptions::default();
        if cached {
            opts.set_read_tier(ReadTier::BlockCache);
        }
        opts
    }

    /// The value of `key`. `cached` reads memory alone, and answers
    /// [`RecordsError::NotCached`] rather than wait for the disk.
    pub fn get(&self, key: &[u8], cached: bool) -> Result<Option<Vec<u8>>, RecordsError> {
        let row = ordered_key(self.tag, key);
        if let Some(v) = self.ahead.as_ref().and_then(|a| a.get(&row)) {
            return Ok(v.clone());
        }
        let prefix = self.prefix()?;
        let column = self.column()?;
        let at = [prefix, &row].concat();
        Ok(self.disk.get_cf_opt(&column, at, Self::options(cached))?)
    }

    fn prefix(&self) -> Result<&[u8], RecordsError> {
        let prefix = self.prefix.as_deref();
        let prefix = prefix.map_err(|e| RecordsError::Failed(e.clone()))?;
        (self.db.readable(self.group)).map_err(|e| RecordsError::Failed(e.to_string()))?;
        Ok(prefix)
    }

    fn column(&self) -> Result<Arc<rocksdb::BoundColumnFamily<'_>>, RecordsError> {
        self.db
            .cf(Column::State)
            .map_err(|e| RecordsError::Failed(e.to_string()))
    }

    /// The rows of `[start, end)` in key order, or its reverse; an empty `end` is unbounded.
    pub fn range(
        &self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
        cached: bool,
    ) -> Result<RecordsRange<'_>, RecordsError> {
        let prefix = self.prefix()?;
        let lower = ordered_key(self.tag, start);
        let upper = if end.is_empty() {
            vec![ORDERED, self.tag + 1]
        } else {
            ordered_key(self.tag, end)
        };
        let ahead: Box<dyn Iterator<Item = _>> = match &self.ahead {
            Some(a) if lower < upper => {
                let rows = a.range(lower.clone()..upper.clone());
                if reverse {
                    Box::new(rows.rev())
                } else {
                    Box::new(rows)
                }
            }
            _ => Box::new(std::iter::empty()),
        };
        let mut opts = Self::options(cached);
        opts.set_iterate_lower_bound([prefix, &lower].concat());
        opts.set_iterate_upper_bound([prefix, &upper.max(lower)].concat());
        let mut disk = self.disk.raw_iterator_cf_opt(&self.column()?, opts);
        if reverse {
            disk.seek_to_last();
        } else {
            disk.seek_to_first();
        }
        Ok(RecordsRange {
            ahead: ahead.peekable(),
            disk,
            skip: prefix.len(),
            reverse,
            failed: false,
        })
    }
}

type Ahead<'v> = Box<dyn Iterator<Item = (&'v Vec<u8>, &'v Option<Vec<u8>>)> + 'v>;

/// The rows of a [`RecordsView::range`]. A read that fails is its last item.
pub struct RecordsRange<'v> {
    ahead: std::iter::Peekable<Ahead<'v>>,
    disk: DBRawIteratorWithThreadMode<'v, Rocks>,
    skip: usize,
    reverse: bool,
    failed: bool,
}

impl RecordsRange<'_> {
    fn step(&mut self) {
        if self.reverse {
            self.disk.prev();
        } else {
            self.disk.next();
        }
    }
}

impl Iterator for RecordsRange<'_> {
    type Item = Result<Row, RecordsError>;

    fn next(&mut self) -> Option<Self::Item> {
        use std::cmp::Ordering;

        // `ORDERED ‖ tag`.
        const TAG: usize = 2;
        while !self.failed {
            let on_disk = self.disk.item().map(|(k, v)| (&k[self.skip..], v));
            if on_disk.is_none() {
                // A range that stopped early is no shorter range.
                if let Err(e) = self.disk.status() {
                    self.failed = true;
                    return Some(Err(e.into()));
                }
            }
            let order = match (self.ahead.peek(), on_disk) {
                (None, None) => return None,
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (Some((a, _)), Some((d, _))) if self.reverse => d.cmp(a.as_slice()),
                (Some((a, _)), Some((d, _))) => a.as_slice().cmp(d),
            };
            if order == Ordering::Greater {
                let row = on_disk.map(|(k, v)| (k[TAG..].to_vec(), v.to_vec()));
                self.step();
                return row.map(Ok);
            }
            if order == Ordering::Equal {
                self.step();
            }
            if let Some((k, Some(v))) = self.ahead.next() {
                return Some(Ok((k[TAG..].to_vec(), v.clone())));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
