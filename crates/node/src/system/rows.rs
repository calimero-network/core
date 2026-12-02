//! The system state's rows: what a system group (root, a tenant, a session group) keeps in
//! its group's store, written through the batch of the entry that changes it.
//!
//! Spec: [The system group's rows](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-rows)
//!
//! The collections that grow with the people a cluster serves (accounts, passkeys, sessions,
//! activity, used proofs) are [`Rows`]: one row per entry, keyed by the map's key, read from the
//! store when asked for, never held whole in memory. The other, small fields of
//! [`super::SystemState`] are [`Tracked`]: decoded in memory (loaded when the machine opens), one
//! row each, rewritten only when an entry took it mutably and its bytes changed.
//!
//! Key layout (the machine's key space in the `state` column):
//!
//! | Key | Holds |
//! | --- | --- |
//! | `f/<field>` | a small field of the state (`stored::row` CBOR) |
//! | `n/<collection>` | how many rows the collection holds (`u64`) |
//! | `r/<collection>/<key>` | one entry of a collection: the map's value (a set's: `null`) |
//!
//! A key is its string's UTF-8 bytes, or a `u64` big-endian, so rows scan in the map's order.
//!
//! An entry's writes stay in each collection's `pending` map (decoded) until the batch they
//! are in commits ([`calimero_log::Machine::committed`]), so a later read in the same entry or
//! batch sees them; each entry hands its writes to the batch (`Rows::flush`) as it ends. A
//! state made without a store (`SystemState::default()`: tests, a backup read whole, a copy)
//! keeps everything in `pending`: the same code, over an empty store.

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, PoisonError};

use calimero_log::{GroupState, StateTx};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tracing::{debug, error};

/// A small field's row key.
#[must_use]
pub fn field_key(field: &str) -> Vec<u8> {
    let mut k = b"f/".to_vec();
    k.extend_from_slice(field.as_bytes());
    k
}

/// A collection's count row key.
fn count_key(collection: &str) -> Vec<u8> {
    let mut k = b"n/".to_vec();
    k.extend_from_slice(collection.as_bytes());
    k
}

/// The prefix of a collection's entry rows.
fn rows_prefix(collection: &str) -> Vec<u8> {
    let mut k = b"r/".to_vec();
    k.extend_from_slice(collection.as_bytes());
    k.push(b'/');
    k
}

/// A key as row bytes, in the order of the key's `Ord`.
pub trait KeyBytes {
    fn key_bytes(&self) -> Vec<u8>;
}

impl KeyBytes for str {
    fn key_bytes(&self) -> Vec<u8> {
        self.as_bytes().to_vec()
    }
}

impl KeyBytes for String {
    fn key_bytes(&self) -> Vec<u8> {
        self.as_bytes().to_vec()
    }
}

impl KeyBytes for u64 {
    fn key_bytes(&self) -> Vec<u8> {
        self.to_be_bytes().to_vec()
    }
}

/// A collection's key: written as [`KeyBytes`], read back from them.
pub trait RowKey: KeyBytes + Ord + Clone + std::fmt::Debug {
    fn from_key_bytes(bytes: &[u8]) -> Option<Self>;
}

impl RowKey for String {
    fn from_key_bytes(bytes: &[u8]) -> Option<Self> {
        String::from_utf8(bytes.to_vec()).ok()
    }
}

impl RowKey for u64 {
    fn from_key_bytes(bytes: &[u8]) -> Option<Self> {
        Some(Self::from_be_bytes(bytes.try_into().ok()?))
    }
}

/// One collection of the state: its name (the rows' key prefix), key and value.
pub trait Collection {
    const NAME: &'static str;
    type Key: RowKey;
    type Value: Clone + Serialize + DeserializeOwned;
}

/// Where a state's rows are read from: its group's store, and the first fault a read met
/// since the machine last asked (`Store::take_fault`), which fails the entry applying.
#[derive(Clone)]
pub struct Store {
    state: GroupState,
    fault: Arc<Mutex<Option<String>>>,
}

impl Store {
    #[must_use]
    pub fn new(state: GroupState) -> Self {
        Self {
            state,
            fault: Arc::default(),
        }
    }

    /// One row; a storage fault reads as absent, logged and kept for the apply to fail on.
    pub(crate) fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        match self.state.try_get(key) {
            Ok(v) => v,
            Err(e) => {
                self.fault(format_args!("a system row read failed: {e}"));
                None
            }
        }
    }

    /// A row that could not be read, or is not this release's shape: absent, logged (its
    /// words at debug; an apply's `StateTx::fail` logs them as the stop reason) and kept.
    fn fault(&self, why: impl std::fmt::Display) {
        error!(group = self.state.group(), "a system row could not be read");
        debug!(group = self.state.group(), error = %why, "system row fault");
        let mut f = self.fault.lock().unwrap_or_else(PoisonError::into_inner);
        if f.is_none() {
            *f = Some(why.to_string());
        }
    }

    /// The fault a read met since the last call, if any.
    pub(crate) fn take_fault(&self) -> Option<String> {
        self.fault
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Every row from `start` on that starts with `prefix`, `(key past the prefix, value)`,
    /// until `f` answers `false`.
    fn scan(&self, prefix: &[u8], start: &[u8], mut f: impl FnMut(&[u8], &[u8]) -> bool) {
        let r = self.state.scan(start, |k, v| {
            Ok(match k.strip_prefix(prefix) {
                Some(rest) => f(rest, v),
                None => false,
            })
        });
        if let Err(e) = r {
            self.fault(format_args!("a system rows scan failed: {e}"));
        }
    }

    /// A row's value, decoded; one that does not decode is a fault.
    fn decode<T: DeserializeOwned>(&self, what: &str, bytes: &[u8]) -> Option<T> {
        match crate::stored::read(bytes) {
            Ok(v) => Some(v),
            Err(e) => {
                self.fault(format_args!(
                    "a system row of {what} does not decode: {}",
                    crate::log_safe::cbor(&e)
                ));
                None
            }
        }
    }

    /// A small field's row, or its default when it has none.
    pub(crate) fn field<T: DeserializeOwned + Default>(&self, name: &str) -> T {
        self.get(&field_key(name))
            .and_then(|b| self.decode(name, &b))
            .unwrap_or_default()
    }
}

/// A row to write: its value (`None` deletes it).
fn encoded<T: Serialize + ?Sized>(tx: &StateTx<'_>, what: &str, value: &T) -> Option<Vec<u8>> {
    match crate::stored::row(value) {
        Ok(b) => Some(b),
        Err(e) => {
            tx.fail(format_args!(
                "a system row of {what} does not encode: {}",
                crate::log_safe::cbor(&e)
            ));
            None
        }
    }
}

/// A small field of the state: held decoded, its row rewritten when an entry took it mutably
/// (through [`DerefMut`]) and its bytes changed (`Tracked::flush`).
///
/// Not `Clone`: `field.clone()` clones the value through [`Deref`], so a copy is the plain
/// value, as it was before fields were tracked.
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

    /// Write the field's row when it may have changed and its bytes did.
    pub(crate) fn flush(&mut self, name: &str, tx: &mut StateTx<'_>)
    where
        T: Serialize,
    {
        if !std::mem::take(&mut self.changed) {
            return;
        }
        let Some(bytes) = encoded(tx, name, &self.value) else {
            return;
        };
        let key = field_key(name);
        if tx.get(&key).as_deref() != Some(&bytes[..]) {
            tx.put(key, bytes);
        }
    }

    /// The field as `store` holds it, unchanged since.
    pub(crate) fn load(store: &Store, name: &str) -> Self
    where
        T: DeserializeOwned + Default,
    {
        Self {
            value: store.field(name),
            changed: false,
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

/// `skip_serializing_if` helpers for [`Tracked`] fields.
pub mod skip {
    use super::Tracked;
    use std::collections::{BTreeMap, BTreeSet};

    pub fn empty_map<K, V>(m: &Tracked<BTreeMap<K, V>>) -> bool {
        m.is_empty()
    }
    pub fn empty_set<K>(m: &Tracked<BTreeSet<K>>) -> bool {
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

/// One collection of the state as rows: an entry's writes in `pending` until its batch
/// commits, everything else in the group's store.
pub struct Rows<C: Collection> {
    store: Option<Store>,
    /// Written since the batch began (`None`: removed), decoded. Without a store, the whole
    /// collection.
    pending: BTreeMap<C::Key, Option<C::Value>>,
    /// The keys of `pending` the batch has not been handed yet.
    dirty: BTreeSet<C::Key>,
    len: u64,
    len_dirty: bool,
    _c: PhantomData<C>,
}

impl<C: Collection> Default for Rows<C> {
    fn default() -> Self {
        Self {
            store: None,
            pending: BTreeMap::new(),
            dirty: BTreeSet::new(),
            len: 0,
            len_dirty: false,
            _c: PhantomData,
        }
    }
}

/// A copy holds every entry itself: it reads no store, so what it holds stays as it was.
impl<C: Collection> Clone for Rows<C> {
    fn clone(&self) -> Self {
        let mut out = Self::default();
        for (k, v) in self.iter() {
            out.pending.insert(k, Some(v));
        }
        out.len = self.len;
        out
    }
}

impl<C: Collection> std::fmt::Debug for Rows<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Rows({}, {} entries)", C::NAME, self.len)
    }
}

impl<C: Collection> Rows<C> {
    fn row_key<Q: KeyBytes + ?Sized>(k: &Q) -> Vec<u8> {
        let mut key = rows_prefix(C::NAME);
        key.extend_from_slice(&k.key_bytes());
        key
    }

    /// Read from `store` from now on, holding nothing of its own.
    pub(crate) fn attach(&mut self, store: Store) {
        self.len = store.field_like(&count_key(C::NAME), C::NAME);
        self.store = Some(store);
        self.pending.clear();
        self.dirty.clear();
        self.len_dirty = false;
    }

    /// The batch committed: what it wrote is the store's now.
    pub(crate) fn committed(&mut self) {
        if self.store.is_some() {
            debug_assert!(self.dirty.is_empty(), "rows of {} not handed over", C::NAME);
            self.pending.clear();
        }
    }

    /// Hand the entry's writes to its batch.
    pub(crate) fn flush(&mut self, tx: &mut StateTx<'_>) {
        for k in std::mem::take(&mut self.dirty) {
            let key = Self::row_key(&k);
            match self.pending.get(&k) {
                Some(Some(v)) => {
                    if let Some(b) = encoded(tx, C::NAME, v) {
                        tx.put(key, b);
                    }
                }
                _ => tx.delete(key),
            }
        }
        if std::mem::take(&mut self.len_dirty) {
            if let Some(b) = encoded(tx, C::NAME, &self.len) {
                tx.put(count_key(C::NAME), b);
            }
        }
    }

    fn stored<Q: KeyBytes + ?Sized>(&self, k: &Q) -> Option<Vec<u8>> {
        self.store.as_ref()?.get(&Self::row_key(k))
    }

    #[must_use]
    pub fn get<Q>(&self, k: &Q) -> Option<C::Value>
    where
        C::Key: Borrow<Q>,
        Q: Ord + KeyBytes + ?Sized,
    {
        if let Some(v) = self.pending.get(k) {
            return v.clone();
        }
        let store = self.store.as_ref()?;
        let bytes = self.stored(k)?;
        store.decode(C::NAME, &bytes)
    }

    #[must_use]
    pub fn contains_key<Q>(&self, k: &Q) -> bool
    where
        C::Key: Borrow<Q>,
        Q: Ord + KeyBytes + ?Sized,
    {
        match self.pending.get(k) {
            Some(v) => v.is_some(),
            None => self.stored(k).is_some(),
        }
    }

    /// Set `k` to `v`: whether `k` was new.
    pub fn insert(&mut self, k: C::Key, v: C::Value) -> bool {
        let new = !self.contains_key(&k);
        if new {
            self.len += 1;
            self.len_dirty = true;
        }
        let _ = self.dirty.insert(k.clone());
        let _ = self.pending.insert(k, Some(v));
        new
    }

    pub fn remove<Q>(&mut self, k: &Q) -> Option<C::Value>
    where
        C::Key: Borrow<Q>,
        Q: Ord + KeyBytes + ToOwned<Owned = C::Key> + ?Sized,
    {
        let old = self.get(k)?;
        self.len = self.len.saturating_sub(1);
        self.len_dirty = true;
        let k = k.to_owned();
        let _ = self.dirty.insert(k.clone());
        let _ = self.pending.insert(k, None);
        Some(old)
    }

    /// `k`'s value to change in place: written back when the guard drops.
    pub fn get_mut<Q>(&mut self, k: &Q) -> Option<RowMut<'_, C>>
    where
        C::Key: Borrow<Q>,
        Q: Ord + KeyBytes + ToOwned<Owned = C::Key> + ?Sized,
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

    /// How many entries there are.
    #[must_use]
    pub fn len(&self) -> usize {
        usize::try_from(self.len).unwrap_or(usize::MAX)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Every entry from `from` on (all of them when `None`), in key order, until `f` answers
    /// `false`.
    pub fn scan_from(&self, from: Option<&C::Key>, mut f: impl FnMut(C::Key, C::Value) -> bool) {
        use std::ops::Bound;
        let lower = from.map_or(Bound::Unbounded, Bound::Included);
        let mut ahead = self.pending.range((lower, Bound::Unbounded)).peekable();
        let mut go = true;
        if let Some(store) = &self.store {
            let prefix = rows_prefix(C::NAME);
            let start = from.map_or_else(|| prefix.clone(), Self::row_key);
            store.scan(&prefix, &start, |rest, v| {
                let Some(k) = C::Key::from_key_bytes(rest) else {
                    store.fault(format_args!("a key of {} does not decode", C::NAME));
                    return true;
                };
                while let Some((pk, pv)) = ahead.next_if(|(pk, _)| *pk < &k) {
                    if let Some(pv) = pv {
                        if !f(pk.clone(), pv.clone()) {
                            go = false;
                            return false;
                        }
                    }
                }
                let next = match ahead.next_if(|(pk, _)| *pk == &k) {
                    Some((_, Some(pv))) => f(k, pv.clone()),
                    Some((_, None)) => true,
                    None => match store.decode::<C::Value>(C::NAME, v) {
                        Some(v) => f(k, v),
                        None => true,
                    },
                };
                go = next;
                next
            });
        }
        if !go {
            return;
        }
        for (pk, pv) in ahead {
            if let Some(pv) = pv {
                if !f(pk.clone(), pv.clone()) {
                    return;
                }
            }
        }
    }

    /// Every entry, in key order.
    pub fn iter(&self) -> std::vec::IntoIter<(C::Key, C::Value)> {
        let mut out = Vec::new();
        self.scan_from(None, |k, v| {
            out.push((k, v));
            true
        });
        out.into_iter()
    }

    pub fn keys(&self) -> impl Iterator<Item = C::Key> {
        self.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl Iterator<Item = C::Value> {
        self.iter().map(|(_, v)| v)
    }

    /// The entries with keys up to and including `to`, in key order.
    pub fn up_to(&self, to: &C::Key) -> Vec<(C::Key, C::Value)> {
        let mut out = Vec::new();
        self.scan_from(None, |k, v| {
            if &k > to {
                return false;
            }
            out.push((k, v));
            true
        });
        out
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

    /// Take `key`'s row (as [`rows_of`] writes it) into a state held in memory: whether it
    /// was one of this collection's.
    pub(crate) fn take_row(&mut self, key: &[u8], value: &[u8]) -> eyre::Result<bool> {
        if key == count_key(C::NAME) {
            return Ok(true);
        }
        let Some(k) = key.strip_prefix(&rows_prefix(C::NAME)[..]) else {
            return Ok(false);
        };
        let k = C::Key::from_key_bytes(k)
            .ok_or_else(|| eyre::eyre!("a key of {} does not decode", C::NAME))?;
        let _new = self.insert(k, crate::stored::read(value)?);
        Ok(true)
    }

    /// Serialize as a map of every entry.
    fn serialize_map<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error>
    where
        C::Key: Serialize,
    {
        use serde::ser::SerializeMap;
        let all: Vec<_> = self.iter().collect();
        let mut m = s.serialize_map(Some(all.len()))?;
        for (k, v) in &all {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

impl Store {
    /// A count row's value, or 0.
    fn field_like(&self, key: &[u8], what: &str) -> u64 {
        self.get(key)
            .and_then(|b| self.decode(what, &b))
            .unwrap_or_default()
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

impl<C: Collection> Serialize for Rows<C>
where
    C::Key: Serialize,
    C::Value: Serialize,
{
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.serialize_map(s)
    }
}

impl<'de, C: Collection> Deserialize<'de> for Rows<C>
where
    C::Key: Deserialize<'de>,
    C::Value: Deserialize<'de>,
{
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let all = BTreeMap::<C::Key, C::Value>::deserialize(d)?;
        let mut out = Self::default();
        out.extend(all);
        Ok(out)
    }
}

/// A set as rows: [`Rows`] whose values are `()`.
pub struct RowSet<C: Collection<Value = ()>>(Rows<C>);

impl<C: Collection<Value = ()>> Default for RowSet<C> {
    fn default() -> Self {
        Self(Rows::default())
    }
}

impl<C: Collection<Value = ()>> Clone for RowSet<C> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<C: Collection<Value = ()>> std::fmt::Debug for RowSet<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl<C: Collection<Value = ()>> RowSet<C> {
    pub(crate) fn attach(&mut self, store: Store) {
        self.0.attach(store);
    }

    pub(crate) fn committed(&mut self) {
        self.0.committed();
    }

    pub(crate) fn flush(&mut self, tx: &mut StateTx<'_>) {
        self.0.flush(tx);
    }

    pub(crate) fn take_row(&mut self, key: &[u8], value: &[u8]) -> eyre::Result<bool> {
        self.0.take_row(key, value)
    }

    #[must_use]
    pub fn contains<Q>(&self, k: &Q) -> bool
    where
        C::Key: Borrow<Q>,
        Q: Ord + KeyBytes + ?Sized,
    {
        self.0.contains_key(k)
    }

    /// Add `k`: whether it was new.
    pub fn insert(&mut self, k: C::Key) -> bool {
        self.0.insert(k, ())
    }

    /// Take `k` out: whether it was there.
    pub fn remove<Q>(&mut self, k: &Q) -> bool
    where
        C::Key: Borrow<Q>,
        Q: Ord + KeyBytes + ToOwned<Owned = C::Key> + ?Sized,
    {
        self.0.remove(k).is_some()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = C::Key> {
        self.0.keys()
    }

    pub fn extend(&mut self, keys: impl IntoIterator<Item = C::Key>) {
        for k in keys {
            let _ = self.insert(k);
        }
    }
}

impl<C: Collection<Value = ()>> Serialize for RowSet<C>
where
    C::Key: Serialize,
{
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let all: Vec<_> = self.iter().collect();
        let mut seq = s.serialize_seq(Some(all.len()))?;
        for k in &all {
            seq.serialize_element(k)?;
        }
        seq.end()
    }
}

impl<'de, C: Collection<Value = ()>> Deserialize<'de> for RowSet<C>
where
    C::Key: Deserialize<'de>,
{
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let all = BTreeSet::<C::Key>::deserialize(d)?;
        let mut out = Self::default();
        out.extend(all);
        Ok(out)
    }
}

impl<C: Collection<Value = ()>> RowSet<C> {
    pub(crate) const fn rows(&self) -> &Rows<C> {
        &self.0
    }
}

/// The store a state reads, as the state holds it: never copied (a copy of the state holds
/// what it read, and reads no store).
#[derive(Default)]
pub struct StoreSlot(pub(crate) Option<Store>);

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

/// Rows as a store holds them: `(key, value)`.
pub type RowPairs = Vec<(Vec<u8>, Vec<u8>)>;

/// Every row of a collection as it is written, `(row key, value)`, its count row last.
pub(crate) fn rows_of<C: Collection>(
    rows: &Rows<C>,
    out: &mut RowPairs,
) -> Result<(), calimero_cbor::Error> {
    let mut err = None;
    rows.scan_from(None, |k, v| match crate::stored::row(&v) {
        Ok(b) => {
            out.push((Rows::<C>::row_key(&k), b));
            true
        }
        Err(e) => {
            err = Some(e);
            false
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    out.push((count_key(C::NAME), crate::stored::row(&rows.len)?));
    Ok(())
}
