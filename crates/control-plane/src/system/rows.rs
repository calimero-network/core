//! The system state's tables: what a system group (root, a tenant, a session group) keeps in
//! its group's store, as `calimero-collections`' tables, maps, sets and cells, written
//! through the batch of the entry that changes it. An app group's own records sit on the
//! same [`Store`] over its hidden rows ([`Store::hidden`], `calimero-node`'s `component::tables`).
//!
//! Spec: [The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables),
//! [An app group's tables](https://calimero-network.github.io/core/protocol/storage/#an-app-groups-tables)
//!
//! [`Store`] is the collections' store over the group's rows: an entry's writes stay in its
//! `pending` rows until the batch they are in commits (`calimero_log::Machine::committed`),
//! so a later read in the same entry or batch sees them; each entry hands its writes to the
//! batch (`Store::flush`) as it ends. A store with no group (`Store::default()`: tests, a
//! backup read whole, a copy) keeps every row in `pending`: the same code, over no rows.
//!
//! The store reaches its group only through [`GroupRows`] (the committed rows it reads) and
//! [`RowWrites`] (the batch it hands an entry's writes to): `calimero-log`'s `GroupState` and
//! `StateTx` on a node, [`MemGroup`] and [`MemTx`] in tests and fuzzing.
//!
//! Three shapes sit on it:
//!
//! - [`Rows`]: a collection that grows with the people a cluster serves (accounts, passkeys,
//!   sessions, activity, used proofs), a [`Table`] of `(key, value)` records with the
//!   indexes its [`Collection`] declares, read from the store when asked for, never held
//!   whole in memory;
//! - [`TrackedMap`] and [`TrackedSet`]: a field that grows with organizations, apps, invites
//!   or bundles, held decoded in memory (loaded when the machine opens) and stored as an
//!   [`calimero_collections::UnorderedMap`] or [`calimero_collections::Set`], one row per key:
//!   an entry rewrites only the keys it changed. A map's [`Layout`] may keep parts of a value
//!   in maps of their own ([`Whole`] keeps it in one row);
//! - [`Tracked`]: a fixed-size setting, held decoded, one [`calimero_collections::Cell`] row,
//!   rewritten when an entry took it mutably and its bytes changed.

use std::borrow::Borrow;
use std::collections::{btree_map, BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, PoisonError};

use calimero_collections::encoding::key::{self, FromKey, KeyPart, ToKey};
use calimero_collections::encoding::value;
use calimero_collections::store::{RangeCursor, MAX_SDK_KEY_BYTES};
use calimero_collections::table::FieldSet;
use calimero_collections::{FindOpts, Record, StorageError, Table};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tracing::{debug, error};

use crate::system::shard::{owner_hash, Family};

mod mem;

pub use mem::{MemGroup, MemTx};

/// The rows a store holds, `(key, value)`.
pub type RowPairs = Vec<(Vec<u8>, Vec<u8>)>;

/// What a scan hands each row to, `(key, value)`; `Ok(false)` ends the scan.
pub type RowVisitor<'f> = dyn FnMut(&[u8], &[u8]) -> eyre::Result<bool> + 'f;

/// What a [`Store`] reads of its group's committed rows.
pub trait GroupRows: Send + Sync {
    /// The group's id, for the log lines of a fault.
    fn group(&self) -> u64;

    /// Plain row `key`.
    ///
    /// # Errors
    /// A read the storage failed.
    fn try_get(&self, key: &[u8]) -> eyre::Result<Option<Vec<u8>>>;

    /// Hidden row `key` under `tag`.
    ///
    /// # Errors
    /// A read the storage failed.
    fn try_get_hidden(&self, tag: u8, key: &[u8]) -> eyre::Result<Option<Vec<u8>>>;

    /// The plain rows from `from` on, in key order, to `f` until it answers `false`.
    ///
    /// # Errors
    /// A read the storage failed, or what `f` answered.
    fn scan(&self, from: &[u8], f: &mut RowVisitor<'_>) -> eyre::Result<()>;

    /// Every hidden row under `tag`, in no order, to `f` until it answers `false`.
    ///
    /// # Errors
    /// A read the storage failed, or what `f` answered.
    fn scan_hidden(&self, tag: u8, f: &mut RowVisitor<'_>) -> eyre::Result<()>;
}

/// The batch a [`Store`] hands an entry's writes to.
pub trait RowWrites {
    fn put(&mut self, key: Vec<u8>, value: Vec<u8>);
    fn delete(&mut self, key: Vec<u8>);
    fn put_hidden(&mut self, tag: u8, key: &[u8], value: &[u8]);
    fn delete_hidden(&mut self, tag: u8, key: &[u8]);
    /// Stop the group on this entry: it cannot apply alike on every replica.
    fn fail(&mut self, why: &dyn std::fmt::Display);
}

/// A store over an app group's hidden rows ([`Store::hidden`]): the disk keeps no key in order,
/// so the keys are held here, and a range reads them in order and each row by its key.
#[derive(Clone)]
struct Hidden {
    /// The hidden-row tag every row of the store is under.
    tag: u8,
    /// Every key the store holds, its pending writes included.
    keys: imbl::OrdSet<Vec<u8>>,
    /// Each table the store keeps, with the version of its layout this release reads.
    versions: &'static [(&'static str, u32)],
    /// The tables whose version row the store holds.
    recorded: BTreeSet<&'static str>,
}

#[derive(Clone, Default)]
struct Inner {
    /// The group's rows; `None`: every row is in `pending`.
    state: Option<Arc<dyn GroupRows>>,
    /// Written since the batch began (`None`: deleted). Without a group, every row.
    pending: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    /// The keys of `pending` the batch has not been handed yet.
    dirty: BTreeSet<Vec<u8>>,
    /// The first read that failed since the machine last asked.
    fault: Option<String>,
    /// Rows read (each `get`, each row a cursor returned), for cost tests.
    reads: u64,
    /// Rows handed to batches, for cost tests.
    handed: u64,
    /// The rows are hidden rows of an app group (`None`: plain rows of a system group).
    hidden: Option<Hidden>,
    /// An entry is applying ([`Store::applying`]): the tables' read caches are neither read
    /// nor filled, so `apply` reads the rows themselves.
    applying: bool,
}

impl Inner {
    /// Up to `max` rows of `[from, end)`, in key order: `pending`'s over the group's.
    fn read_range(&mut self, from: &[u8], end: &[u8], max: usize) -> RowPairs {
        if let Some(h) = &self.hidden {
            let keys = h.keys.clone();
            let tag = h.tag;
            return self.read_hidden_range(&keys, tag, from, end, max);
        }
        let mut out = Vec::new();
        if max == 0 || from >= end {
            return out;
        }
        let mut ahead = self
            .pending
            .range::<[u8], _>((
                std::ops::Bound::Included(from),
                std::ops::Bound::Excluded(end),
            ))
            .peekable();
        let mut failed = None;
        if let Some(state) = &self.state {
            let r = state.scan(from, &mut |k, v| {
                if k >= end {
                    return Ok(false);
                }
                while let Some((pk, pv)) = ahead.next_if(|(pk, _)| pk.as_slice() < k) {
                    if let Some(pv) = pv {
                        out.push((pk.clone(), pv.clone()));
                        if out.len() >= max {
                            return Ok(false);
                        }
                    }
                }
                match ahead.next_if(|(pk, _)| pk.as_slice() == k) {
                    Some((_, Some(pv))) => out.push((k.to_vec(), pv.clone())),
                    Some((_, None)) => {}
                    None => out.push((k.to_vec(), v.to_vec())),
                }
                Ok(out.len() < max)
            });
            if let Err(e) = r {
                failed = Some(e);
            }
        }
        if out.len() < max {
            for (pk, pv) in ahead {
                if let Some(pv) = pv {
                    out.push((pk.clone(), pv.clone()));
                    if out.len() >= max {
                        break;
                    }
                }
            }
        }
        if let Some(e) = failed {
            self.fault(format_args!("a rows scan failed: {e}"));
        }
        self.reads += out.len() as u64;
        out
    }

    /// [`Inner::read_range`] over hidden rows: the keys of the range in order, each row read by
    /// its key.
    fn read_hidden_range(
        &mut self,
        keys: &imbl::OrdSet<Vec<u8>>,
        tag: u8,
        from: &[u8],
        end: &[u8],
        max: usize,
    ) -> RowPairs {
        let mut out = Vec::new();
        if max == 0 || from >= end {
            return out;
        }
        let range = keys.range::<_, [u8]>((
            std::ops::Bound::Included(from),
            std::ops::Bound::Excluded(end),
        ));
        for k in range {
            if out.len() >= max {
                break;
            }
            if let Some(v) = self.read_hidden(tag, k) {
                out.push((k.clone(), v));
            }
            if self.fault.is_some() {
                break;
            }
        }
        self.reads += out.len() as u64;
        out
    }

    /// The hidden row `k` as the store holds it: `pending`'s, else the group's.
    fn read_hidden(&mut self, tag: u8, k: &[u8]) -> Option<Vec<u8>> {
        if let Some(v) = self.pending.get(k) {
            return v.clone();
        }
        let state = self.state.as_ref()?;
        match state.try_get_hidden(tag, k) {
            Ok(v) => v,
            Err(e) => {
                self.fault(format_args!("a hidden row read failed: {e}"));
                None
            }
        }
    }

    fn fault(&mut self, why: impl std::fmt::Display) {
        let group = self.state.as_ref().map_or(0, |s| s.group());
        error!(group, "a stored row could not be read");
        debug!(group, error = %why, "stored row fault");
        if self.fault.is_none() {
            self.fault = Some(why.to_string());
        }
    }

    fn set(&mut self, k: &[u8], v: Option<Vec<u8>>) {
        if let Some(h) = &mut self.hidden {
            if v.is_some() {
                let _new = h.keys.insert(k.to_vec());
            } else {
                let _gone = h.keys.remove(k);
            }
        }
        if self.state.is_some() {
            let _new = self.dirty.insert(k.to_vec());
            let _prev = self.pending.insert(k.to_vec(), v);
        } else if let Some(v) = v {
            let _prev = self.pending.insert(k.to_vec(), Some(v));
        } else {
            let _gone = self.pending.remove(k);
        }
    }

    fn get(&mut self, k: &[u8]) -> Option<Vec<u8>> {
        self.reads += 1;
        if let Some(h) = &self.hidden {
            let tag = h.tag;
            return self.read_hidden(tag, k);
        }
        if let Some(v) = self.pending.get(k) {
            return v.clone();
        }
        let state = self.state.as_ref()?;
        match state.try_get(k) {
            Ok(v) => v,
            Err(e) => {
                self.fault(format_args!("a row read failed: {e}"));
                None
            }
        }
    }

    /// Write the version row of each table the dirty rows are in that has none yet.
    fn record_versions(&mut self) {
        let Some(h) = &self.hidden else {
            return;
        };
        let mut new = Vec::new();
        for (name, version) in h.versions {
            if h.recorded.contains(name) {
                continue;
            }
            let prefix = encoded(&[name_part(name)]);
            if self.dirty.iter().any(|k| k.starts_with(&prefix)) {
                new.push((*name, *version));
            }
        }
        for (name, version) in new {
            match value::to_vec(&version) {
                Ok(v) => self.set(&version_key(name), Some(v)),
                Err(e) => self.fault(format_args!("a table version does not encode: {e}")),
            }
            if let Some(h) = &mut self.hidden {
                let _new = h.recorded.insert(name);
            }
        }
    }
}

/// The row a table's layout version is kept in: `(table, "version")`.
#[must_use]
pub fn version_key(table: &str) -> Vec<u8> {
    encoded(&[name_part(table), KeyPart::Str("version".into())])
}

/// The collections' store over a group's rows (see the module doc). Cheap to clone:
/// every clone is the same store.
#[derive(Clone, Default)]
pub struct Store(Arc<Mutex<Inner>>);

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.lock().state.is_some() {
            "Store"
        } else {
            "MemoryStore"
        })
    }
}

impl Store {
    /// A store over `state`'s rows.
    #[must_use]
    pub fn new(state: Arc<dyn GroupRows>) -> Self {
        Self(Arc::new(Mutex::new(Inner {
            state: Some(state),
            ..Inner::default()
        })))
    }

    /// A store over `state`'s rows hidden under `tag` (an app group's), keeping the tables
    /// `versions` names: every key under `tag` is read into memory, and a table whose version
    /// row holds another version than `versions` gives is refused, by name.
    ///
    /// # Errors
    /// A row that does not read, or a table at another version.
    pub fn hidden(
        state: Arc<dyn GroupRows>,
        tag: u8,
        versions: &'static [(&'static str, u32)],
    ) -> eyre::Result<Self> {
        let mut keys = imbl::OrdSet::new();
        state.scan_hidden(tag, &mut |k, _| {
            let _new = keys.insert(k.to_vec());
            Ok(true)
        })?;
        let mut recorded = BTreeSet::new();
        for (name, version) in versions {
            let Some(raw) = state.try_get_hidden(tag, &version_key(name))? else {
                continue;
            };
            let found: u32 = value::from_slice(&raw)
                .map_err(|e| eyre::eyre!("the version row of table {name} does not decode: {e}"))?;
            if found != *version {
                eyre::bail!(
                    "the app group's table {name} is at version {found}, and this release reads \
                     version {version}"
                );
            }
            let _new = recorded.insert(*name);
        }
        Ok(Self(Arc::new(Mutex::new(Inner {
            state: Some(state),
            hidden: Some(Hidden {
                tag,
                keys,
                versions,
                recorded,
            }),
            ..Inner::default()
        }))))
    }

    /// A copy: the same rows, read from the same group, and nothing either writes reaches the
    /// other. Cheap for a hidden store (its keys are a persistent set).
    #[must_use]
    pub fn copy(&self) -> Self {
        let inner = self.lock();
        Self(Arc::new(Mutex::new(Inner {
            fault: None,
            reads: 0,
            handed: 0,
            ..inner.clone()
        })))
    }

    /// A copy that reads `state`, which holds every row this store handed to batches so far
    /// (the group's rows with those of the entries in flight over them).
    #[must_use]
    pub fn rebase(&self, state: Arc<dyn GroupRows>) -> Self {
        let inner = self.lock();
        debug_assert!(inner.dirty.is_empty(), "rows not handed over");
        Self(Arc::new(Mutex::new(Inner {
            state: Some(state),
            pending: BTreeMap::new(),
            dirty: BTreeSet::new(),
            fault: None,
            reads: 0,
            handed: 0,
            hidden: inner.hidden.clone(),
            applying: false,
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether it reads a group's rows (rather than holding every row itself).
    #[must_use]
    pub fn has_group(&self) -> bool {
        self.lock().state.is_some()
    }

    /// A row that could not be read or decoded: absent, logged (its words at debug; an
    /// apply's [`RowWrites::fail`] logs them as the stop reason) and kept.
    pub fn fault(&self, why: impl std::fmt::Display) {
        self.lock().fault(why);
    }

    /// The fault a read met since the last call, if any.
    pub fn take_fault(&self) -> Option<String> {
        self.lock().fault.take()
    }

    /// Hand the rows written since the last call to `tx`.
    pub fn flush(&self, tx: &mut dyn RowWrites) {
        let mut inner = self.lock();
        inner.record_versions();
        let dirty = std::mem::take(&mut inner.dirty);
        inner.handed += dirty.len() as u64;
        let tag = inner.hidden.as_ref().map(|h| h.tag);
        for k in dirty {
            match (inner.pending.get(&k), tag) {
                (Some(Some(v)), None) => tx.put(k, v.clone()),
                (_, None) => tx.delete(k),
                (Some(Some(v)), Some(tag)) => tx.put_hidden(tag, &k, v),
                (_, Some(tag)) => tx.delete_hidden(tag, &k),
            }
        }
    }

    /// The batch committed: what it wrote is the group's now.
    pub fn committed(&self) {
        let mut inner = self.lock();
        if inner.state.is_some() {
            debug_assert!(inner.dirty.is_empty(), "system rows not handed over");
            inner.pending.clear();
        }
    }

    /// Drop what was written and not committed: the group's rows are what it holds.
    pub fn reset(&self) {
        let mut inner = self.lock();
        if inner.state.is_some() {
            inner.pending.clear();
            inner.dirty.clear();
        }
        inner.fault = None;
    }

    /// Every row under the encoded `prefix`, in key order.
    #[must_use]
    pub fn rows_under(&self, prefix: &[u8]) -> RowPairs {
        let end = [prefix, &[0xFF]].concat();
        self.lock().read_range(prefix, &end, usize::MAX)
    }

    /// Up to `max` rows under the encoded `prefix` after the key `after` (from the first when
    /// none), in key order.
    #[must_use]
    pub fn rows_under_page(&self, prefix: &[u8], after: Option<&[u8]>, max: usize) -> RowPairs {
        let end = [prefix, &[0xFF]].concat();
        let from = after.map_or_else(|| prefix.to_vec(), |k| [k, &[0]].concat());
        self.lock().read_range(&from, &end, max)
    }

    /// Every row the store holds.
    #[must_use]
    pub fn all_rows(&self) -> RowPairs {
        self.lock().read_range(&[], &[0xFF; 2], usize::MAX)
    }

    /// Rows read so far: each point read and each row a cursor returned.
    #[must_use]
    pub fn reads(&self) -> u64 {
        self.lock().reads
    }

    /// Note whether an entry is applying: while one is, the tables' read caches
    /// ([`Collection::CACHED`]) are left alone, and `apply` reads the rows.
    pub fn applying(&self, applying: bool) {
        self.lock().applying = applying;
    }

    /// Whether a table may serve a read from its cache, and fill it: no entry is applying
    /// and no write waits for its batch to commit, so what the cache holds is what the
    /// group's committed rows hold.
    fn reads_cached(&self) -> bool {
        let inner = self.lock();
        !inner.applying && inner.pending.is_empty() && inner.dirty.is_empty()
    }

    /// Rows handed to batches so far.
    #[must_use]
    pub fn handed(&self) -> u64 {
        self.lock().handed
    }

    /// Put a row as it is (a snapshot's or a backup's).
    pub fn put_raw(&self, key: &[u8], value: &[u8]) {
        self.lock().set(key, Some(value.to_vec()));
    }
}

impl calimero_collections::Store for Store {
    type Range = Cursor;
    /// None: the host's limit is the apps'; what a command may name is held to its own.
    const KEY_LIMIT: usize = usize::MAX;

    fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        self.lock().get(k)
    }

    fn put(&mut self, k: &[u8], v: &[u8]) -> Result<(), StorageError> {
        self.lock().set(k, Some(v.to_vec()));
        Ok(())
    }

    fn delete(&mut self, k: &[u8]) -> Result<(), StorageError> {
        self.lock().set(k, None);
        Ok(())
    }

    /// A read and a write: one group applies one entry at a time.
    fn add(&mut self, k: &[u8], delta: i64) -> Result<(), StorageError> {
        let mut inner = self.lock();
        let current = match inner.get(k) {
            Some(bytes) => value::int_from_slice(&bytes)?,
            None => 0,
        };
        let sum = value::int_to_vec(current + i128::from(delta))?;
        inner.set(k, Some(sum));
        Ok(())
    }

    fn range(&self, start: &[u8], end: &[u8], reverse: bool) -> Cursor {
        Cursor {
            store: self.clone(),
            from: start.to_vec(),
            end: end.to_vec(),
            reverse,
            buf: None,
            done: false,
        }
    }
}

/// A read of a key range through [`Store`], a batch at a time from where the last ended.
pub struct Cursor {
    store: Store,
    from: Vec<u8>,
    end: Vec<u8>,
    reverse: bool,
    /// A reverse read's rows, read whole on the first batch, newest last.
    buf: Option<RowPairs>,
    done: bool,
}

impl RangeCursor for Cursor {
    fn next(&mut self, max: u32) -> RowPairs {
        if self.done {
            return Vec::new();
        }
        let max = max as usize;
        if self.reverse {
            let (from, end) = (&self.from, &self.end);
            let rows = self
                .buf
                .get_or_insert_with(|| self.store.lock().read_range(from, end, usize::MAX));
            let out: RowPairs = rows.drain(rows.len().saturating_sub(max)..).rev().collect();
            if out.is_empty() {
                self.done = true;
            }
            return out;
        }
        let out = self.store.lock().read_range(&self.from, &self.end, max);
        match out.last() {
            Some((k, _)) => self.from = [k.as_slice(), &[0x00]].concat(),
            None => self.done = true,
        }
        out
    }
}

/// The encoded key of `parts`.
pub(super) fn encoded(parts: &[KeyPart]) -> Vec<u8> {
    key::encode(parts)
}

/// A field's key path part.
fn name_part(name: &str) -> KeyPart {
    KeyPart::Str(name.to_owned())
}

/// A small field of the state: held decoded, one `Cell` row (`(name, "v")`), rewritten when
/// an entry took it mutably (through [`DerefMut`]) and its bytes changed.
///
/// Not `Clone`: `field.clone()` clones the value through [`Deref`], so a copy is the plain
/// value.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Tracked<T> {
    value: T,
    changed: bool,
}

impl<T> Tracked<T> {
    pub const fn new(value: T) -> Self {
        Self {
            value,
            changed: true,
        }
    }

    /// The value, by value.
    pub fn into_inner(self) -> T {
        self.value
    }

    /// The row a field named `name` is kept in.
    #[must_use]
    pub fn key(name: &str) -> Vec<u8> {
        encoded(&[name_part(name), KeyPart::Str("v".into())])
    }

    /// Write the field's row when it may have changed and its bytes did.
    pub fn flush(&mut self, name: &str, store: &mut Store)
    where
        T: Serialize,
    {
        if !std::mem::take(&mut self.changed) {
            return;
        }
        self.write(name, store);
    }

    /// Write the field's row if its bytes differ from the store's.
    pub fn write(&self, name: &str, store: &mut Store)
    where
        T: Serialize,
    {
        use calimero_collections::Store as _;
        let bytes = match value::to_vec(&self.value) {
            Ok(b) => b,
            Err(e) => {
                store.fault(format_args!("the system field {name} does not encode: {e}"));
                return;
            }
        };
        let key = Self::key(name);
        if store.get(&key).as_deref() != Some(&bytes[..]) {
            let _ = store.put(&key, &bytes);
        }
    }

    /// The field as `store` holds it, unchanged since.
    pub fn load(store: &Store, name: &str) -> Self
    where
        T: DeserializeOwned + Default,
    {
        use calimero_collections::Store as _;
        let value = store
            .get(&Self::key(name))
            .and_then(|b| decoded(store, name, &b))
            .unwrap_or_default();
        Self {
            value,
            changed: false,
        }
    }
}

/// A stored value decoded; one that does not decode is a fault.
fn decoded<T: DeserializeOwned>(store: &Store, what: &str, bytes: &[u8]) -> Option<T> {
    match value::from_slice(bytes) {
        Ok(v) => Some(v),
        Err(_) => {
            store.fault(format_args!("a system row of {what} does not decode"));
            None
        }
    }
}

/// A field compares with a plain value of its type.
impl<T: PartialEq> PartialEq<T> for Tracked<T> {
    fn eq(&self, other: &T) -> bool {
        self.value == *other
    }
}

impl<T> From<T> for Tracked<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T> Deref for Tracked<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Tracked<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.changed = true;
        &mut self.value
    }
}

impl<T: Serialize> Serialize for Tracked<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(s)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Tracked<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        T::deserialize(d).map(Self::new)
    }
}

/// How a [`TrackedMap`] keeps its entries in the store, under the field's name.
pub trait Layout<K, V> {
    /// Every entry the store holds.
    fn load(store: &Store, name: &str) -> BTreeMap<K, V>;
    /// Change `k`'s rows from `old` to `new` (`None`: absent), writing only what differs.
    fn write(store: &mut Store, name: &str, k: &K, old: Option<&V>, new: Option<&V>);
}

/// One row per entry: the field as an `UnorderedMap` (`(name, "m", key..)`, its count at
/// `(name, "n")`).
pub struct Whole;

impl<K: ToKey + FromKey + Ord, V: Serialize + DeserializeOwned> Layout<K, V> for Whole {
    fn load(store: &Store, name: &str) -> BTreeMap<K, V> {
        load_map(store, &[name_part(name)], name)
    }

    fn write(store: &mut Store, name: &str, k: &K, old: Option<&V>, new: Option<&V>) {
        write_entry(store, &[name_part(name)], name, &k.to_key(), old, new);
    }
}

/// Every entry of the map at `path` (`(path.., "m", key..)`).
pub fn load_map<K: FromKey + Ord, V: DeserializeOwned>(
    store: &Store,
    path: &[KeyPart],
    what: &str,
) -> BTreeMap<K, V> {
    let mut parts = path.to_vec();
    parts.push(KeyPart::Str("m".into()));
    let base = encoded(&parts);
    let mut out = BTreeMap::new();
    for (k, v) in store.rows_under(&base) {
        let key = k
            .strip_prefix(base.as_slice())
            .and_then(key::decode)
            .and_then(|parts| K::from_key(&parts));
        let Some(key) = key else {
            store.fault(format_args!("a key of {what} does not decode"));
            continue;
        };
        if let Some(v) = decoded(store, what, &v) {
            let _prev = out.insert(key, v);
        }
    }
    out
}

/// Change the entry `k` of the map at `path` from `old` to `new`: its row when the bytes
/// differ, its count when it comes or goes.
pub fn write_entry<V: Serialize>(
    store: &mut Store,
    path: &[KeyPart],
    what: &str,
    k: &[KeyPart],
    old: Option<&V>,
    new: Option<&V>,
) {
    use calimero_collections::Store as _;
    let enc = |v: &V| match value::to_vec(v) {
        Ok(b) => Some(b),
        Err(e) => {
            store.fault(format_args!("a system row of {what} does not encode: {e}"));
            None
        }
    };
    let (o, n) = (old.and_then(enc), new.and_then(enc));
    if o == n {
        return;
    }
    let mut parts = path.to_vec();
    parts.push(KeyPart::Str("m".into()));
    parts.extend_from_slice(k);
    let row = encoded(&parts);
    let _ = match &n {
        Some(b) => store.put(&row, b),
        None => store.delete(&row),
    };
    if o.is_none() != n.is_none() {
        let mut count = path.to_vec();
        count.push(KeyPart::Str("n".into()));
        let _ = store.add(&encoded(&count), if n.is_some() { 1 } else { -1 });
    }
}

/// A map field held decoded in memory and kept one row per key ([`Layout`]): an entry
/// rewrites only the keys it changed. Reads go through [`Deref`] to the map; every change
/// goes through the methods here, which note the key's value before it.
pub struct TrackedMap<K, V, L = Whole> {
    map: BTreeMap<K, V>,
    /// Each key changed since the last flush, with its value before.
    before: BTreeMap<K, Option<V>>,
    _layout: PhantomData<L>,
}

impl<K, V, L> Default for TrackedMap<K, V, L> {
    fn default() -> Self {
        Self {
            map: BTreeMap::new(),
            before: BTreeMap::new(),
            _layout: PhantomData,
        }
    }
}

impl<K: Clone, V: Clone, L> Clone for TrackedMap<K, V, L> {
    fn clone(&self) -> Self {
        Self::from(self.map.clone())
    }
}

impl<K: std::fmt::Debug, V: std::fmt::Debug, L> std::fmt::Debug for TrackedMap<K, V, L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.map.fmt(f)
    }
}

impl<K: PartialEq, V: PartialEq, L> PartialEq for TrackedMap<K, V, L> {
    fn eq(&self, other: &Self) -> bool {
        self.map == other.map
    }
}

impl<K: PartialEq, V: PartialEq, L> PartialEq<BTreeMap<K, V>> for TrackedMap<K, V, L> {
    fn eq(&self, other: &BTreeMap<K, V>) -> bool {
        self.map == *other
    }
}

impl<K, V, L> From<BTreeMap<K, V>> for TrackedMap<K, V, L> {
    fn from(map: BTreeMap<K, V>) -> Self {
        Self {
            map,
            before: BTreeMap::new(),
            _layout: PhantomData,
        }
    }
}

impl<K: Ord, V, L> FromIterator<(K, V)> for TrackedMap<K, V, L> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        Self::from(iter.into_iter().collect::<BTreeMap<K, V>>())
    }
}

impl<K, V, L> Deref for TrackedMap<K, V, L> {
    type Target = BTreeMap<K, V>;
    fn deref(&self) -> &BTreeMap<K, V> {
        &self.map
    }
}

impl<'a, K, V, L> IntoIterator for &'a TrackedMap<K, V, L> {
    type Item = (&'a K, &'a V);
    type IntoIter = btree_map::Iter<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

impl<K: Serialize, V: Serialize, L> Serialize for TrackedMap<K, V, L> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.map.serialize(s)
    }
}

impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de>, L> Deserialize<'de>
    for TrackedMap<K, V, L>
{
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        BTreeMap::deserialize(d).map(Self::from)
    }
}

impl<K: Ord + Clone, V: Clone, L> TrackedMap<K, V, L> {
    /// Note `k`'s value before its first change since the last flush.
    fn touch(&mut self, k: &K) {
        if !self.before.contains_key(k) {
            let _prev = self.before.insert(k.clone(), self.map.get(k).cloned());
        }
    }

    /// Note every key's value before it changes.
    fn touch_all(&mut self) {
        for (k, v) in &self.map {
            if !self.before.contains_key(k) {
                let _prev = self.before.insert(k.clone(), Some(v.clone()));
            }
        }
    }

    pub fn get_mut<Q>(&mut self, k: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let (key, _) = self.map.get_key_value(k)?;
        let key = key.clone();
        self.touch(&key);
        self.map.get_mut(k)
    }

    pub fn insert(&mut self, k: K, v: V) -> Option<V> {
        self.touch(&k);
        self.map.insert(k, v)
    }

    pub fn remove<Q>(&mut self, k: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let (key, _) = self.map.get_key_value(k)?;
        let key = key.clone();
        self.touch(&key);
        self.map.remove(k)
    }

    pub fn entry(&mut self, k: K) -> btree_map::Entry<'_, K, V> {
        self.touch(&k);
        self.map.entry(k)
    }

    pub fn values_mut(&mut self) -> btree_map::ValuesMut<'_, K, V> {
        self.touch_all();
        self.map.values_mut()
    }

    pub fn iter_mut(&mut self) -> btree_map::IterMut<'_, K, V> {
        self.touch_all();
        self.map.iter_mut()
    }

    /// Keep only the entries `f` answers `true` for: only those removed are noted.
    pub fn retain(&mut self, mut f: impl FnMut(&K, &V) -> bool) {
        let gone: Vec<K> = self
            .map
            .iter()
            .filter(|(k, v)| !f(k, v))
            .map(|(k, _)| k.clone())
            .collect();
        for k in gone {
            let _gone = self.remove(&k);
        }
    }

    pub fn clear(&mut self) {
        self.touch_all();
        self.map.clear();
    }

    pub fn append(&mut self, other: &mut BTreeMap<K, V>) {
        for (k, v) in std::mem::take(other) {
            let _prev = self.insert(k, v);
        }
    }

    pub fn pop_first(&mut self) -> Option<(K, V)> {
        let k = self.map.keys().next()?.clone();
        let v = self.remove(&k)?;
        Some((k, v))
    }

    /// Replace the whole map with `map`: the map it held.
    pub fn replace(&mut self, map: BTreeMap<K, V>) -> BTreeMap<K, V> {
        self.touch_all();
        let old = std::mem::replace(&mut self.map, map);
        let new: Vec<K> = self.map.keys().cloned().collect();
        for k in &new {
            if !self.before.contains_key(k) {
                let _prev = self.before.insert(k.clone(), old.get(k).cloned());
            }
        }
        old
    }

    /// The whole map to change as a plain map: every key is noted, so only those whose
    /// value changed are written.
    pub fn all_mut(&mut self) -> &mut BTreeMap<K, V> {
        self.touch_all();
        &mut self.map
    }

    /// The map, by value.
    pub fn into_inner(self) -> BTreeMap<K, V> {
        self.map
    }

    /// Each key changed since the last flush, with its value before.
    pub fn changes(&self) -> impl Iterator<Item = (&K, Option<&V>)> {
        self.before.iter().map(|(k, v)| (k, v.as_ref()))
    }

    /// Write the rows of the keys changed since the last flush.
    pub fn flush(&mut self, name: &str, store: &mut Store)
    where
        L: Layout<K, V>,
    {
        for (k, old) in std::mem::take(&mut self.before) {
            L::write(store, name, &k, old.as_ref(), self.map.get(&k));
        }
    }

    /// Write every entry's rows, as into an empty store.
    pub fn write_all(&self, name: &str, store: &mut Store)
    where
        L: Layout<K, V>,
    {
        for (k, v) in &self.map {
            L::write(store, name, k, None, Some(v));
        }
    }

    /// The map as `store` holds it, unchanged since.
    pub fn load(store: &Store, name: &str) -> Self
    where
        L: Layout<K, V>,
    {
        Self::from(L::load(store, name))
    }
}

impl<K: Ord + Clone, V: Clone, L> Extend<(K, V)> for TrackedMap<K, V, L> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        for (k, v) in iter {
            let _prev = self.insert(k, v);
        }
    }
}

/// A set field held decoded in memory and kept one row per element: a
/// `calimero_collections::Set` (`(name, "s", element..)` holding `null`, its count at
/// `(name, "n")`).
#[derive(Default)]
pub struct TrackedSet<K> {
    set: BTreeSet<K>,
    /// Each element changed since the last flush, with whether it was in before.
    before: BTreeMap<K, bool>,
}

impl<K: Clone> Clone for TrackedSet<K> {
    fn clone(&self) -> Self {
        Self::from(self.set.clone())
    }
}

impl<K: std::fmt::Debug> std::fmt::Debug for TrackedSet<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.set.fmt(f)
    }
}

impl<K: PartialEq> PartialEq for TrackedSet<K> {
    fn eq(&self, other: &Self) -> bool {
        self.set == other.set
    }
}

impl<K: PartialEq> PartialEq<BTreeSet<K>> for TrackedSet<K> {
    fn eq(&self, other: &BTreeSet<K>) -> bool {
        self.set == *other
    }
}

impl<K> From<BTreeSet<K>> for TrackedSet<K> {
    fn from(set: BTreeSet<K>) -> Self {
        Self {
            set,
            before: BTreeMap::new(),
        }
    }
}

impl<K: Ord> FromIterator<K> for TrackedSet<K> {
    fn from_iter<I: IntoIterator<Item = K>>(iter: I) -> Self {
        Self::from(iter.into_iter().collect::<BTreeSet<K>>())
    }
}

impl<K> Deref for TrackedSet<K> {
    type Target = BTreeSet<K>;
    fn deref(&self) -> &BTreeSet<K> {
        &self.set
    }
}

impl<'a, K> IntoIterator for &'a TrackedSet<K> {
    type Item = &'a K;
    type IntoIter = std::collections::btree_set::Iter<'a, K>;
    fn into_iter(self) -> Self::IntoIter {
        self.set.iter()
    }
}

impl<K: Serialize> Serialize for TrackedSet<K> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.set.serialize(s)
    }
}

impl<'de, K: Deserialize<'de> + Ord> Deserialize<'de> for TrackedSet<K> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        BTreeSet::deserialize(d).map(Self::from)
    }
}

/// What a set element's row holds: CBOR `null`.
const PRESENT: &[u8] = &[0xF6];

impl<K: Ord + Clone> TrackedSet<K> {
    fn touch(&mut self, k: &K) {
        if !self.before.contains_key(k) {
            let _prev = self.before.insert(k.clone(), self.set.contains(k));
        }
    }

    fn touch_all(&mut self) {
        for k in &self.set {
            if !self.before.contains_key(k) {
                let _prev = self.before.insert(k.clone(), true);
            }
        }
    }

    pub fn insert(&mut self, k: K) -> bool {
        self.touch(&k);
        self.set.insert(k)
    }

    pub fn remove<Q>(&mut self, k: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let Some(key) = self.set.get(k).cloned() else {
            return false;
        };
        self.touch(&key);
        self.set.remove(k)
    }

    /// Keep only the elements `f` answers `true` for: only those removed are noted.
    pub fn retain(&mut self, mut f: impl FnMut(&K) -> bool) {
        let gone: Vec<K> = self.set.iter().filter(|k| !f(k)).cloned().collect();
        for k in gone {
            let _gone = self.remove(&k);
        }
    }

    pub fn clear(&mut self) {
        self.touch_all();
        self.set.clear();
    }

    /// The set, by value.
    pub fn into_inner(self) -> BTreeSet<K> {
        self.set
    }

    fn row(name: &str, k: &K) -> Vec<u8>
    where
        K: ToKey,
    {
        let mut parts = vec![name_part(name), KeyPart::Str("s".into())];
        parts.extend(k.to_key());
        encoded(&parts)
    }

    fn write(store: &mut Store, name: &str, k: &K, was: bool, is: bool)
    where
        K: ToKey,
    {
        use calimero_collections::Store as _;
        if was == is {
            return;
        }
        let row = Self::row(name, k);
        let _ = if is {
            store.put(&row, PRESENT)
        } else {
            store.delete(&row)
        };
        let count = encoded(&[name_part(name), KeyPart::Str("n".into())]);
        let _ = store.add(&count, if is { 1 } else { -1 });
    }

    pub fn flush(&mut self, name: &str, store: &mut Store)
    where
        K: ToKey,
    {
        for (k, was) in std::mem::take(&mut self.before) {
            let is = self.set.contains(&k);
            Self::write(store, name, &k, was, is);
        }
    }

    pub fn write_all(&self, name: &str, store: &mut Store)
    where
        K: ToKey,
    {
        for k in &self.set {
            Self::write(store, name, k, false, true);
        }
    }

    pub fn load(store: &Store, name: &str) -> Self
    where
        K: ToKey + FromKey,
    {
        let base = encoded(&[name_part(name), KeyPart::Str("s".into())]);
        let mut set = BTreeSet::new();
        for (k, _) in store.rows_under(&base) {
            match k
                .strip_prefix(base.as_slice())
                .and_then(key::decode)
                .and_then(|parts| K::from_key(&parts))
            {
                Some(k) => {
                    let _new = set.insert(k);
                }
                None => store.fault(format_args!("an element of {name} does not decode")),
            }
        }
        Self::from(set)
    }
}

impl<K: Ord + Clone> Extend<K> for TrackedSet<K> {
    fn extend<I: IntoIterator<Item = K>>(&mut self, iter: I) {
        for k in iter {
            let _new = self.insert(k);
        }
    }
}

/// `skip_serializing_if` helpers for the state's fields.
pub mod skip {
    use std::collections::{BTreeMap, BTreeSet};
    use std::ops::Deref;

    use super::Tracked;

    pub fn empty_map<M: Deref<Target = BTreeMap<K, V>>, K, V>(m: &M) -> bool {
        m.is_empty()
    }
    pub fn empty_set<M: Deref<Target = BTreeSet<K>>, K>(m: &M) -> bool {
        m.is_empty()
    }
    pub fn none<T>(o: &Tracked<Option<T>>) -> bool {
        o.is_none()
    }
    pub fn zero(n: &Tracked<u64>) -> bool {
        **n == 0
    }
    pub fn not(b: &Tracked<bool>) -> bool {
        !**b
    }
}

/// One collection of the state kept as a table: its name, key, value and the indexes on its
/// values.
pub trait Collection {
    const NAME: &'static str;
    type Key: ToKey + FromKey + Ord + Clone + std::fmt::Debug + Serialize + DeserializeOwned;
    type Value: Clone + Serialize + DeserializeOwned;
    /// Indexes: a name and the value's fields ([`Collection::field`]) it orders records by.
    const INDEXES: &'static [FieldSet] = &[];
    /// The version of the table's layout (its key, value and indexes): a store that records
    /// versions ([`Store::hidden`]) refuses a table at another one.
    const VERSION: u32 = 1;
    /// The family a [range](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-at-scale.md#families-and-ranges)
    /// of which holds the table's rows, if any: each record's key is then led by the hash of
    /// its first part ([`lead`]), so a range of the family is a contiguous range of the table.
    /// An index that finds records by owner leads its entries the same way, with a field of
    /// its own (named `<field>#` by convention) that [`Collection::field`] answers with
    /// [`lead`].
    const FAMILY: Option<Family> = None;
    /// Whether [`Rows`] notes each key it writes, for [`Rows::take_touched`]: what a machine
    /// learns changed without diffing the table.
    const TRACKS_CHANGES: bool = false;
    /// How many decoded records [`Rows::get`] keeps for reads outside `apply` (0: none). A
    /// write drops its key's, a store opened again starts empty, and the cache is neither
    /// read nor filled while an entry applies or a batch waits to commit
    /// ([`Store::applying`]), so `apply` reads the rows and a read never sees a write that
    /// did not commit.
    const CACHED: usize = 0;

    /// The key part of `value`'s field `field`, one an index names.
    fn field(_value: &Self::Value, _field: &str) -> KeyPart {
        KeyPart::None
    }
}

/// The key part that leads the rows of `owner` in `family`: its [`owner_hash`].
#[must_use]
pub fn lead(family: Family, owner: &str) -> KeyPart {
    KeyPart::Int(i128::from(owner_hash(family, owner)))
}

/// The index prefix that finds `owner`'s records in an index led by its hash: `owner`'s
/// [`lead`], then `owner`.
#[must_use]
pub fn owned(family: Family, owner: &str) -> Vec<KeyPart> {
    vec![lead(family, owner), KeyPart::Str(owner.to_owned())]
}

/// `parts` led by the [`lead`] of their first part, a string, in `family`; as they are with
/// no family.
fn led(family: Option<Family>, mut parts: Vec<KeyPart>) -> Vec<KeyPart> {
    if let (Some(family), Some(KeyPart::Str(owner))) = (family, parts.first()) {
        let head = lead(family, owner);
        parts.insert(0, head);
    }
    parts
}

/// Whether `prefix` fits index `index` of `C` as to its lead: an index led by an owner's hash
/// (its first field named `<field>#`) is found by a prefix that starts with that hash
/// ([`owned`]), never by the owner alone, which would find nothing.
fn led_prefix<C: Collection>(index: &str, prefix: &[KeyPart]) -> bool {
    let led = C::INDEXES
        .iter()
        .find(|(name, _)| *name == index)
        .and_then(|(_, fields)| fields.first())
        .is_some_and(|f| f.ends_with('#'));
    !led || prefix.first().is_none_or(|p| matches!(p, KeyPart::Int(_)))
}

/// The message of a find on a led index without its lead ([`led_prefix`]).
fn unled<C: Collection>(index: &str) -> String {
    format!(
        "index {index} of {} is led by its owner's hash: find it with `rows::owned`",
        C::NAME
    )
}

/// A record of a [`Rows`] table: the key and its value, stored as `[key, value]`.
pub struct Row<C: Collection> {
    pub key: C::Key,
    pub value: C::Value,
}

impl<C: Collection> Serialize for Row<C> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        (&self.key, &self.value).serialize(s)
    }
}

impl<'de, C: Collection> Deserialize<'de> for Row<C> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let (key, value) = <(C::Key, C::Value)>::deserialize(d)?;
        Ok(Self { key, value })
    }
}

impl<C: Collection> Record for Row<C> {
    const KEY: &'static [&'static str] = &["key"];
    const UNIQUE: &'static [FieldSet] = &[];
    const INDEXES: &'static [FieldSet] = C::INDEXES;
    const COUNTS: &'static [FieldSet] = &[];

    fn key_parts(&self, fields: &[&str]) -> Vec<KeyPart> {
        let mut out = Vec::with_capacity(fields.len());
        for f in fields {
            if *f == "key" {
                out.extend(led(C::FAMILY, self.key.to_key()));
            } else {
                out.push(C::field(&self.value, f));
            }
        }
        out
    }
}

/// One collection of the state as a [`Table`] of [`Row`]s, read from the store when asked
/// for: `(name, "r", key..)` for a record, `(name, "i", index, fields.., key..)` for an index
/// entry, `(name, "n")` for the length.
pub struct Rows<C: Collection> {
    store: Store,
    table: Table<Row<C>, Store>,
    /// The keys written since [`Rows::take_touched`], as key parts, when the collection
    /// [tracks changes](Collection::TRACKS_CHANGES).
    touched: BTreeSet<Vec<KeyPart>>,
    /// Decoded records kept for reads outside `apply` ([`Collection::CACHED`]).
    cache: Mutex<ReadCache<Option<C::Value>>>,
}

/// A bounded cache of decoded records by their key parts, the least recently read dropped
/// first ([`Collection::CACHED`]).
struct ReadCache<V> {
    cap: usize,
    tick: u64,
    by_key: BTreeMap<Vec<KeyPart>, (V, u64)>,
    by_tick: BTreeMap<u64, Vec<KeyPart>>,
}

impl<V: Clone> ReadCache<V> {
    const fn new(cap: usize) -> Self {
        Self {
            cap,
            tick: 0,
            by_key: BTreeMap::new(),
            by_tick: BTreeMap::new(),
        }
    }

    fn get(&mut self, k: &[KeyPart]) -> Option<V> {
        let (v, at) = self.by_key.get_mut(k)?;
        let _old = self.by_tick.remove(at);
        self.tick += 1;
        *at = self.tick;
        let _prev = self.by_tick.insert(self.tick, k.to_vec());
        Some(v.clone())
    }

    fn put(&mut self, k: Vec<KeyPart>, v: V) {
        if self.cap == 0 {
            return;
        }
        self.drop_key(&k);
        while self.by_key.len() >= self.cap {
            let Some((_, oldest)) = self.by_tick.pop_first() else {
                break;
            };
            let _gone = self.by_key.remove(&oldest);
        }
        self.tick += 1;
        let _prev = self.by_tick.insert(self.tick, k.clone());
        let _prev = self.by_key.insert(k, (v, self.tick));
    }

    fn drop_key(&mut self, k: &[KeyPart]) {
        if let Some((_, at)) = self.by_key.remove(k) {
            let _gone = self.by_tick.remove(&at);
        }
    }

    fn len(&self) -> usize {
        self.by_key.len()
    }
}

impl<C: Collection> Default for Rows<C> {
    fn default() -> Self {
        Self::on(Store::default())
    }
}

/// A copy holds every row itself: it reads no group, so what it holds stays as it was.
impl<C: Collection> Clone for Rows<C> {
    fn clone(&self) -> Self {
        let copy = Self::default();
        self.copy_rows(&copy.store);
        copy
    }
}

impl<C: Collection> std::fmt::Debug for Rows<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Rows({}, {} entries)", C::NAME, self.len())
    }
}

impl<C: Collection> Rows<C> {
    /// The collection over `store`'s rows.
    pub fn over(store: Store) -> Self {
        Self::on(store)
    }

    fn on(store: Store) -> Self {
        Self {
            table: Table::with_store(C::NAME, store.clone()),
            store,
            touched: BTreeSet::new(),
            cache: Mutex::new(ReadCache::new(C::CACHED)),
        }
    }

    /// Read `store` from now on.
    pub fn attach(&mut self, store: Store) {
        *self = Self::on(store);
    }

    /// The encoded prefix of every row of the collection.
    fn prefix() -> Vec<u8> {
        encoded(&[name_part(C::NAME)])
    }

    /// Put every row of the collection into `out`, as they are.
    pub fn copy_rows(&self, out: &Store) {
        for (k, v) in self.store.rows_under(&Self::prefix()) {
            out.put_raw(&k, &v);
        }
    }

    /// A storage error met: a fault, read as absent.
    fn failed<T>(&self, r: Result<T, StorageError>) -> Option<T> {
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                self.store
                    .fault(format_args!("the table {} failed: {e}", C::NAME));
                None
            }
        }
    }

    #[must_use]
    pub fn get<Q>(&self, k: &Q) -> Option<C::Value>
    where
        C::Key: Borrow<Q>,
        Q: ToKey + ?Sized,
    {
        let parts = led(C::FAMILY, k.to_key());
        let cached = C::CACHED > 0 && self.store.reads_cached();
        if cached {
            let hit = self
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&parts);
            if let Some(v) = hit {
                return v;
            }
        }
        let v = self
            .failed(self.table.get(parts.as_slice()))
            .flatten()
            .map(|r| r.value);
        // Absent ids are kept too, so none longer than the ids in use.
        if cached && encoded(&parts).len() <= MAX_SDK_KEY_BYTES {
            self.cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .put(parts, v.clone());
        }
        v
    }

    /// How many decoded records the read cache holds ([`Collection::CACHED`]).
    #[must_use]
    pub fn cached(&self) -> usize {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    #[must_use]
    pub fn contains_key<Q>(&self, k: &Q) -> bool
    where
        C::Key: Borrow<Q>,
        Q: ToKey + ?Sized,
    {
        let parts = led(C::FAMILY, k.to_key());
        self.failed(self.table.contains(parts.as_slice()))
            .unwrap_or(false)
    }

    /// Note `parts` written: its cached record goes, and the collection notes it when it
    /// tracks changes.
    fn touch(&mut self, parts: Vec<KeyPart>) {
        if C::CACHED > 0 {
            self.cache
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .drop_key(&led(C::FAMILY, parts.clone()));
        }
        if C::TRACKS_CHANGES {
            let _new = self.touched.insert(parts);
        }
    }

    /// The keys written since the last call, in key order (none unless the collection
    /// [tracks changes](Collection::TRACKS_CHANGES)).
    pub fn take_touched(&mut self) -> Vec<C::Key> {
        std::mem::take(&mut self.touched)
            .iter()
            .filter_map(|parts| C::Key::from_key(parts))
            .collect()
    }

    /// Set `k` to `v`: whether `k` was new.
    pub fn insert(&mut self, k: C::Key, v: C::Value) -> bool {
        self.touch(k.to_key());
        let new = !self.contains_key(&k);
        let r = self.table.upsert(Row { key: k, value: v });
        let _ = self.failed(r.map_err(|e| match e {
            calimero_collections::TableError::Storage(s) => s,
            other => StorageError::Decode(other.to_string()),
        }));
        new
    }

    pub fn remove<Q>(&mut self, k: &Q) -> Option<C::Value>
    where
        C::Key: Borrow<Q>,
        Q: ToKey + ?Sized,
    {
        let old = self.get(k)?;
        self.touch(k.to_key());
        let parts = led(C::FAMILY, k.to_key());
        let removed = self.table.remove(parts.as_slice());
        let _ = self.failed(removed);
        Some(old)
    }

    /// `k`'s value to change in place: written back when the guard drops.
    pub fn get_mut<Q>(&mut self, k: &Q) -> Option<RowMut<'_, C>>
    where
        C::Key: Borrow<Q>,
        Q: ToKey + ToOwned<Owned = C::Key> + ?Sized,
    {
        let value = self.get(k)?;
        Some(RowMut {
            key: Some(k.to_owned()),
            value: Some(value),
            rows: self,
        })
    }

    /// `k`'s entry, to change or fill in.
    pub fn entry(&mut self, k: C::Key) -> Entry<'_, C> {
        Entry { key: k, rows: self }
    }

    /// How many entries there are: one read of the table's length.
    #[must_use]
    pub fn len(&self) -> usize {
        self.failed(self.table.len())
            .map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.failed(self.table.is_empty()).unwrap_or(true)
    }

    /// Every entry, in key order (a table led by its owners' hash ([`Collection::FAMILY`])
    /// holds them in hash order, and sorts them).
    pub fn iter(&self) -> std::vec::IntoIter<(C::Key, C::Value)> {
        let mut out = Vec::new();
        for r in self.table.iter() {
            match r {
                Ok(row) => out.push((row.key, row.value)),
                Err(e) => {
                    let _ = self.failed::<()>(Err(e));
                    break;
                }
            }
        }
        if C::FAMILY.is_some() {
            out.sort_by(|a, b| a.0.cmp(&b.0));
        }
        out.into_iter()
    }

    pub fn keys(&self) -> impl Iterator<Item = C::Key> {
        self.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl Iterator<Item = C::Value> {
        self.iter().map(|(_, v)| v)
    }

    /// The entries whose `index` fields start with `prefix` (whose further fields lie in
    /// `[from, to)` when given), in index order: a read of the index's entries under the
    /// prefix and of each record, nothing else.
    pub fn find(
        &self,
        index: &str,
        prefix: &[KeyPart],
        from: Option<Vec<KeyPart>>,
        to: Option<Vec<KeyPart>>,
    ) -> Vec<(C::Key, C::Value)> {
        debug_assert!(led_prefix::<C>(index, prefix), "{}", unled::<C>(index));
        let opts = FindOpts {
            from,
            to,
            ..FindOpts::default()
        };
        let mut out = Vec::new();
        for r in self.table.find_iter(index, prefix, opts) {
            match r {
                Ok(row) => out.push((row.key, row.value)),
                Err(e) => {
                    let _ = self.failed::<()>(Err(e));
                    break;
                }
            }
        }
        out
    }

    /// The first entry of `index` whose fields start with `prefix`: a read of one index entry
    /// and its record.
    #[must_use]
    pub fn first(&self, index: &str, prefix: &[KeyPart]) -> Option<(C::Key, C::Value)> {
        self.first_n(index, prefix, 1).into_iter().next()
    }

    /// The first `n` entries of `index` whose fields start with `prefix`, in index order: a
    /// read of at most `n` index entries and their records.
    #[must_use]
    pub fn first_n(&self, index: &str, prefix: &[KeyPart], n: u32) -> Vec<(C::Key, C::Value)> {
        debug_assert!(led_prefix::<C>(index, prefix), "{}", unled::<C>(index));
        let opts = FindOpts::default().limit(n);
        let page = self.failed(self.table.find(index, prefix, opts));
        let rows = page.map(|p| p.items).unwrap_or_default();
        rows.into_iter().map(|row| (row.key, row.value)).collect()
    }

    /// The entries whose keys start with the parts `prefix`, in key order: a read of that key
    /// range of the records, nothing else. A table led by its owners' hash
    /// ([`Collection::FAMILY`]) leads a non-empty `prefix` with its first part's.
    #[must_use]
    pub fn under(&self, prefix: &[KeyPart]) -> Vec<(C::Key, C::Value)> {
        let mut parts = vec![name_part(C::NAME), KeyPart::Str("r".into())];
        parts.extend(led(C::FAMILY, prefix.to_vec()));
        let mut out = Vec::new();
        for (_, v) in self.store.rows_under(&encoded(&parts)) {
            match value::from_slice::<Row<C>>(&v) {
                Ok(row) => out.push((row.key, row.value)),
                Err(_) => self
                    .store
                    .fault(format_args!("a row of table {} does not decode", C::NAME)),
            }
        }
        out
    }

    /// [`Rows::under`] a page at a time, until `keep` answers `false`: the rows past the last
    /// page it asked for are never read.
    pub fn under_while(&self, prefix: &[KeyPart], mut keep: impl FnMut(C::Key, C::Value) -> bool) {
        const PAGE: usize = 8;
        let mut parts = vec![name_part(C::NAME), KeyPart::Str("r".into())];
        parts.extend(led(C::FAMILY, prefix.to_vec()));
        let base = encoded(&parts);
        let mut after: Option<Vec<u8>> = None;
        loop {
            let page = self.store.rows_under_page(&base, after.as_deref(), PAGE);
            let full = page.len() == PAGE;
            for (k, v) in page {
                after = Some(k);
                match value::from_slice::<Row<C>>(&v) {
                    Ok(row) => {
                        if !keep(row.key, row.value) {
                            return;
                        }
                    }
                    Err(_) => self
                        .store
                        .fault(format_args!("a row of table {} does not decode", C::NAME)),
                }
            }
            if !full {
                return;
            }
        }
    }

    /// Up to `max` entries after key `after` (from the first when none, whether `after` is still
    /// there or not), in the table's order: a read of those records, nothing else.
    #[must_use]
    pub fn page_after(&self, after: Option<&C::Key>, max: usize) -> Vec<(C::Key, C::Value)> {
        let table = [name_part(C::NAME), KeyPart::Str("r".into())];
        let after = after.map(|k| encoded(&[&table[..], &led(C::FAMILY, k.to_key())].concat()));
        let rows = (self.store).rows_under_page(&encoded(&table), after.as_deref(), max);
        rows.iter()
            .filter_map(|(_, v)| match value::from_slice::<Row<C>>(v) {
                Ok(row) => Some((row.key, row.value)),
                Err(_) => {
                    (self.store).fault(format_args!("a row of table {} does not decode", C::NAME));
                    None
                }
            })
            .collect()
    }

    /// Whether any entry of `index` under `prefix` satisfies `f`, reading entries only until one
    /// does.
    pub fn any(
        &self,
        index: &str,
        prefix: &[KeyPart],
        mut f: impl FnMut(&C::Value) -> bool,
    ) -> bool {
        debug_assert!(led_prefix::<C>(index, prefix), "{}", unled::<C>(index));
        for r in self.table.find_iter(index, prefix, FindOpts::default()) {
            match r {
                Ok(row) if f(&row.value) => return true,
                Ok(_) => {}
                Err(e) => {
                    let _ = self.failed::<()>(Err(e));
                    return false;
                }
            }
        }
        false
    }

    /// Keep only the entries `f` answers `true` for.
    pub fn retain(&mut self, mut f: impl FnMut(&C::Key, &C::Value) -> bool) {
        let gone: Vec<C::Key> = self
            .iter()
            .filter(|(k, v)| !f(k, v))
            .map(|(k, _)| k)
            .collect();
        for k in gone {
            let _ = self.remove(&k);
        }
    }

    pub fn extend(&mut self, entries: impl IntoIterator<Item = (C::Key, C::Value)>) {
        for (k, v) in entries {
            let _ = self.insert(k, v);
        }
    }
}

impl<C: Collection> IntoIterator for &Rows<C> {
    type Item = (C::Key, C::Value);
    type IntoIter = std::vec::IntoIter<(C::Key, C::Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// A value of [`Rows`] being changed: written back as it drops.
pub struct RowMut<'a, C: Collection> {
    rows: &'a mut Rows<C>,
    key: Option<C::Key>,
    value: Option<C::Value>,
}

impl<C: Collection> Deref for RowMut<'_, C> {
    type Target = C::Value;
    fn deref(&self) -> &C::Value {
        self.value.as_ref().expect("held until dropped")
    }
}

impl<C: Collection> DerefMut for RowMut<'_, C> {
    fn deref_mut(&mut self) -> &mut C::Value {
        self.value.as_mut().expect("held until dropped")
    }
}

impl<C: Collection> Drop for RowMut<'_, C> {
    fn drop(&mut self) {
        if let (Some(k), Some(v)) = (self.key.take(), self.value.take()) {
            let _new = self.rows.insert(k, v);
        }
    }
}

/// [`Rows::entry`]: one key's entry, to fill in if absent.
pub struct Entry<'a, C: Collection> {
    rows: &'a mut Rows<C>,
    key: C::Key,
}

impl<'a, C: Collection> Entry<'a, C> {
    pub fn or_insert_with(self, f: impl FnOnce() -> C::Value) -> RowMut<'a, C> {
        let value = self.rows.get(&self.key).unwrap_or_else(f);
        RowMut {
            rows: self.rows,
            key: Some(self.key),
            value: Some(value),
        }
    }

    pub fn or_insert(self, v: C::Value) -> RowMut<'a, C> {
        self.or_insert_with(|| v)
    }

    pub fn or_default(self) -> RowMut<'a, C>
    where
        C::Value: Default,
    {
        self.or_insert_with(C::Value::default)
    }
}

impl<C: Collection> Serialize for Rows<C> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let all: Vec<_> = self.iter().collect();
        let mut m = s.serialize_map(Some(all.len()))?;
        for (k, v) in &all {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

impl<'de, C: Collection> Deserialize<'de> for Rows<C> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let all = BTreeMap::<C::Key, C::Value>::deserialize(d)?;
        let mut out = Self::default();
        out.extend(all);
        Ok(out)
    }
}

/// The store a state reads, as the state holds it: never copied (a copy of the state holds
/// what it read, and reads no group).
#[derive(Default)]
pub struct StoreSlot(pub Option<Store>);

impl Clone for StoreSlot {
    fn clone(&self) -> Self {
        Self(None)
    }
}

impl std::fmt::Debug for StoreSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "Store" } else { "NoStore" })
    }
}
