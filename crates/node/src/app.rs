//! An app group: the app's state, its recent events and, for an app the node
//! no longer runs, the state it left.
//!
//! An app is a `calimero:app` component on wasmtime ([`crate::component`]): the
//! leader runs a call against the applied state and appends the result as one
//! entry; every replica applies the result, and none re-executes.
//!
//! An app created before this release may be an SDK 0.12 core module, which ran
//! on wasmer ([`crate::types::Executor::Wasmer`]). This node has no wasmer: such
//! an app's state still opens, it is listed and it can be deleted, but it runs
//! nothing (`410 UNSUPPORTED_ENGINE`), and an entry of its format applies as a
//! no-op on every replica alike.

use std::collections::BTreeMap;
use std::sync::Arc;

use calimero_log::{Bytes, GroupState, Machine, StateTx};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch};

use crate::component::blobs::EgressState;
use crate::types::{AppId, EventRecord};

/// Idempotency retention's classes and floors (`crate::idempotency`).
pub use crate::idempotency::{IDEMPOTENCY_MIN_KEEP, IDEMPOTENCY_TTL_MS, NODE_KEY_PREFIX};

/// What a node without wasmer answers for an SDK 0.12 app: every call, view and
/// upgrade of one ([`crate::types::Executor::Wasmer`]).
pub const WASMER_GONE: &str = "this app is an SDK 0.12 (wasmer) app, which this node no longer runs; rebuild it with calimero-sdk and create it again";

/// Events kept for resuming subscriptions.
pub const EVENT_RING: usize = 10_000;
/// Bytes of events kept, as the leader stamps it into an entry; apply reads the app's own
/// (`RingBytes::budget`), so a log replays the same whatever this is.
pub const EVENT_RING_BYTES: u64 = 8 * 1024 * 1024;
/// The most stored bytes of events a stream reads from the ring at once.
pub(crate) const MAX_EVENTS_READ_BYTES: usize = 1024 * 1024;
/// The share of the ring's byte limit one entry may count, look through or drop (64 KiB of 8 MiB).
/// Every replica applies it, so another value needs a feature gate.
const EVENT_TRIM_SHARE: u64 = 128;

/// One storage write.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Write {
    pub key: Bytes,
    /// `None` deletes the key.
    pub value: Option<Bytes>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    #[default]
    Ok,
    /// The app refused the call; `error` holds its error value.
    AppError,
    /// The call trapped (out of gas, panic, unknown method).
    Trap,
}

impl Status {
    /// Whether an answer of this status carries what the app's code returned: a result, or an
    /// error with the fields it chose.
    #[must_use]
    pub(crate) const fn carries_app_data(&self) -> bool {
        matches!(self, Self::Ok | Self::AppError)
    }
}

/// What `apply` answers for a call.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub index: u64,
    pub status: Status,
    pub result: Value,
    pub error: Value,
    pub events: Vec<(String, Value)>,
    /// The entry was built on a state that was no longer current; nothing changed.
    #[serde(default)]
    pub conflict: bool,
}

/// Where an app's rows live in its group's state.
///
/// The app's own keys and the idempotency table are hidden rows (the key on
/// disk is an HMAC; see `calimero_log::store::hide`); the rest are the node's
/// bookkeeping.
pub(crate) mod rows {
    /// An SDK 0.12 app's storage (wasmer apps are gone: nothing writes it).
    #[cfg(test)]
    pub const KV: u8 = b'k';
    /// The [`super::Head`].
    pub const HEAD: &[u8] = b"h";
    /// Event `n`: `e ‖ n`.
    pub const EVENT: u8 = b'e';

    /// A component's storage (`crate::component`): its stored keys.
    pub const CKV: u8 = b'c';
    /// The node's own records of a component app, `calimero-collections` tables (actions, the
    /// xcall outbox and dead letters and compute runs; `crate::component::tables`): each row's hidden key
    /// is its tuple key, led by the table's name.
    pub const TABLES: u8 = b't';
    /// A component's idempotency records, by `caller|key`.
    pub const CIDEM: u8 = b'j';
    /// A component's idempotency keys per class in the order they were recorded:
    /// `q ‖ class ‖ n`.
    pub const CORDER: u8 = b'q';
    /// A component's blobs (`crate::component::blobs`): its record of each, by SHA-256.
    pub const CBLOB: u8 = b'b';
    /// A component's own secret values (`crate::component::InstanceSecrets`), one row:
    /// `s ‖ all`. Never in the app's storage: no run reads it, only the node's outbound gate.
    pub const CSECRET: u8 = b's';

    pub fn corder(class: u8, n: u64) -> Vec<u8> {
        let mut k = vec![CORDER, class];
        k.extend_from_slice(&n.to_be_bytes());
        k
    }

    pub fn event(n: u64) -> Vec<u8> {
        let mut k = vec![EVENT];
        k.extend_from_slice(&n.to_be_bytes());
        k
    }
}

/// An app's storage, read from its group's durable state.
#[derive(Clone, Default)]
pub struct KvView {
    state: Option<GroupState>,
}

impl KvView {
    /// The group's state these rows are read from (`None` before `attach`).
    #[must_use]
    pub(crate) const fn group(&self) -> Option<&GroupState> {
        self.state.as_ref()
    }
}

use crate::idempotency::Ring;

/// The event ring's byte limit, from the first entry that carries one
/// ([Events](https://calimero-network.github.io/core/protocol/reads/#events)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RingBytes {
    /// The limit the log set last.
    pub budget: u64,
    /// The stored bytes of the events from `counted_from` on.
    pub total: u64,
    /// The first event `total` counts; once `total` is over the budget, so is all before it.
    pub counted_from: u64,
    /// The first `node:` receipt that may still hold events; those before it hold none.
    pub receipts_from: u64,
    /// The entry of the last event dropped; none until one is dropped under this limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dropped: Option<u64>,
}

impl RingBytes {
    /// A ring that counts from `counted_from` on.
    const fn empty(budget: u64, counted_from: u64) -> Self {
        Self {
            budget,
            total: 0,
            counted_from,
            receipts_from: 0,
            last_dropped: None,
        }
    }

    /// The bytes one entry may count, look through or drop, so an old ring slows no single write.
    pub(crate) const fn step(&self) -> u64 {
        self.budget / EVENT_TRIM_SHARE + 1
    }
}

/// The one field of a stored [`EventRecord`] a drop needs.
#[derive(Deserialize)]
struct EventIndex {
    index: u64,
}

/// What an app's state machine keeps besides its storage: small, rewritten
/// with every entry.
///
/// `pending`, `timer_ticks` and `expiry` are an SDK 0.12 app's (its follow-ups,
/// timer ticks and idempotency rings): carried as they were so its state still
/// reads and writes the same, never acted on.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    bundle: Option<String>,
    initialized: bool,
    #[serde(default)]
    init_error: Option<Value>,
    last_index: u64,
    #[serde(default)]
    pending: BTreeMap<u64, Value>,
    #[serde(default)]
    next_pending: u64,
    #[serde(default)]
    timer_ticks: BTreeMap<String, u64>,
    #[serde(default)]
    events_first: u64,
    #[serde(default)]
    events_next: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ring_bytes: Option<RingBytes>,
    #[serde(default)]
    expiry: [Ring; 2],
    #[serde(default)]
    newest_ts_ms: u64,
    /// The executor the app's `init` entry chose. Absent in a state written
    /// before components existed: wasmer ([`AppState::executor`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    executor: Option<crate::types::Executor>,
    /// A component's host records; absent for an SDK 0.12 app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    component: Option<crate::component::ComponentHead>,
}

/// The bundle and compute component a state's head (its [`rows::HEAD`] row)
/// runs: what a backup of the state is restored onto (`crate::node::restore`).
pub(crate) fn backup_code(head: &[u8]) -> eyre::Result<(Option<String>, Option<String>)> {
    let head: Head = crate::stored::read(head)?;
    Ok((head.bundle, head.component.and_then(|c| c.compute_bundle)))
}

/// The row `key` of a backup as a restored app starts with it: its events stay behind (`None`),
/// as the new group's entries count from 1 again. The ring's places go on, so that no receipt of
/// before points at a new event. The ring gets the byte limit `budget` if the backup has none.
pub(crate) fn restored_row(
    key: &[u8],
    value: Vec<u8>,
    budget: Option<u64>,
) -> eyre::Result<Option<Vec<u8>>> {
    if key.first() == Some(&rows::EVENT) {
        return Ok(None);
    }
    if key != rows::HEAD {
        return Ok(Some(value));
    }
    let mut head: Head = crate::stored::read(&value)?;
    head.events_first = head.events_next;
    let empty = budget.map(|b| RingBytes::empty(b, head.events_next));
    head.ring_bytes = head.ring_bytes.or(empty).map(|ring| RingBytes {
        total: 0,
        counted_from: head.events_next,
        // Only a stream from before the first entry missed what stayed behind.
        last_dropped: Some(0),
        ..ring
    });
    Ok(Some(crate::stored::row(&head)?))
}

#[derive(Clone, Default)]
pub struct AppState {
    /// The app's group state, on disk.
    pub kv: KvView,
    pub bundle: Option<String>,
    pub initialized: bool,
    /// Why `init` failed, if it did (`{ status, error }`).
    pub init_error: Option<Value>,
    pub last_index: u64,
    pub(crate) events_first: u64,
    pub(crate) events_next: u64,
    pub(crate) ring_bytes: Option<RingBytes>,
    /// An SDK 0.12 app's rows of [`Head`], kept as they were.
    legacy: Legacy,
    /// The executor the `init` entry recorded; see [`Self::executor`].
    pub executor: Option<crate::types::Executor>,
    /// A component's host records and its storage in memory.
    pub component: crate::component::ComponentState,
}

/// The parts of [`Head`] only an SDK 0.12 app wrote.
#[derive(Clone, Debug, Default)]
struct Legacy {
    pending: BTreeMap<u64, Value>,
    next_pending: u64,
    timer_ticks: BTreeMap<String, u64>,
    expiry: [Ring; 2],
    newest_ts_ms: u64,
}

impl AppState {
    /// The executor the app's entries are applied with: the one its `init`
    /// recorded; wasmer for an app initialized before components existed;
    /// `None` before `init` applied.
    #[must_use]
    pub fn executor(&self) -> Option<crate::types::Executor> {
        self.executor.or_else(|| {
            (self.bundle.is_some() || self.initialized).then_some(crate::types::Executor::Wasmer)
        })
    }

    fn head(&self) -> Head {
        Head {
            bundle: self.bundle.clone(),
            initialized: self.initialized,
            init_error: self.init_error.clone(),
            last_index: self.last_index,
            pending: self.legacy.pending.clone(),
            next_pending: self.legacy.next_pending,
            timer_ticks: self.legacy.timer_ticks.clone(),
            events_first: self.events_first,
            events_next: self.events_next,
            ring_bytes: self.ring_bytes,
            expiry: self.legacy.expiry,
            newest_ts_ms: self.legacy.newest_ts_ms,
            executor: self.executor,
            component: (self.executor == Some(crate::types::Executor::Component))
                .then(|| self.component.head.clone()),
        }
    }

    fn set_head(&mut self, h: Head) {
        self.bundle = h.bundle;
        self.initialized = h.initialized;
        self.init_error = h.init_error;
        self.last_index = h.last_index;
        self.legacy = Legacy {
            pending: h.pending,
            next_pending: h.next_pending,
            timer_ticks: h.timer_ticks,
            expiry: h.expiry,
            newest_ts_ms: h.newest_ts_ms,
        };
        self.events_first = h.events_first;
        self.events_next = h.events_next;
        self.ring_bytes = h.ring_bytes;
        self.executor = h.executor;
        self.component.head = h.component.unwrap_or_default();
    }
}

/// What an event stream has not sent yet ([`AppMachine::events_since`]).
pub struct Unsent {
    pub events: Vec<EventRecord>,
    /// The ring position to go on from.
    pub next: u64,
    /// Some of them are gone.
    pub missing: bool,
}

/// Changes a slow watcher may fall behind by before it treats every watch as changed.
pub const CHANGES_BUFFER: usize = 1024;

/// What an applied entry changed in a component's storage, for watched views: the stored
/// keys its diff wrote (none: it still moved the index and clock a view reads), or `None`
/// for everything (a snapshot replaced the state, or a new bundle the code).
#[derive(Clone, Debug)]
pub struct Changed {
    /// The entry (`AppState::last_index` once it applied).
    pub index: u64,
    pub keys: Option<Vec<Vec<u8>>>,
    /// The entry changed what `files.info` answers for one of the app's files.
    pub blobs: bool,
}

pub struct AppMachine {
    pub app_id: AppId,
    pub state: AppState,
    /// Where the event ring ends once a batch committed: what an event stream waits on.
    events_tx: watch::Sender<u64>,
    /// Every applied change to a component's storage, while anyone watches.
    pub changes_tx: broadcast::Sender<Arc<Changed>>,
    /// The stored keys the entry being applied wrote, for its [`Changed`].
    pub changed_keys: Vec<Vec<u8>>,
    /// Where the segments an entry lists first are named to this node; none on a fork.
    pub(crate) newly_listed: Option<Arc<crate::node::NewlyListed>>,
    /// A component's last applied ticks with their outcome, for tests (feature
    /// `testing`: the Rooms cluster runner checks a tick step's `expect`). Not
    /// part of the state, and not in a production build.
    #[cfg(feature = "testing")]
    pub ticks: crate::component::Ticks,
    /// Idempotency floors and cap (tests scale them down).
    pub(crate) idem_limits: crate::idempotency::Limits,
}

impl AppMachine {
    #[must_use]
    pub fn new(app_id: AppId) -> Self {
        let (changes_tx, _) = broadcast::channel(CHANGES_BUFFER);
        Self {
            app_id,
            state: AppState::default(),
            events_tx: watch::Sender::new(0),
            changes_tx,
            changed_keys: Vec::new(),
            newly_listed: None,
            #[cfg(feature = "testing")]
            ticks: crate::component::Ticks::new(),
            idem_limits: crate::idempotency::Limits::default(),
        }
    }

    /// Append `rec` to the event ring, dropping the oldest past [`EVENT_RING`].
    pub(crate) fn push_event(&mut self, tx: &mut StateTx<'_>, rec: EventRecord) {
        match crate::stored::row(&rec) {
            Ok(v) => {
                if let Some(ring) = &mut self.state.ring_bytes {
                    ring.total += v.len() as u64;
                }
                tx.put(rows::event(self.state.events_next), v);
            }
            Err(e) => tx.fail(e),
        }
        self.state.events_next += 1;
        while self.state.events_next - self.state.events_first > EVENT_RING as u64 {
            let _bytes = self.drop_oldest_event(tx);
        }
    }

    /// Drop the oldest event and answer its stored bytes (0 while the ring has no byte limit).
    fn drop_oldest_event(&mut self, tx: &mut StateTx<'_>) -> u64 {
        let first = self.state.events_first;
        let row = tx.take(rows::event(first));
        let mut bytes = 0;
        if let Some(ring) = &mut self.state.ring_bytes {
            bytes = row.as_ref().map_or(0, |v| v.len() as u64);
            ring.last_dropped = row
                .and_then(|v| crate::stored::read::<EventIndex>(&v).ok())
                .map(|e| e.index);
            if first >= ring.counted_from {
                ring.total = ring.total.saturating_sub(bytes);
            }
        }
        self.state.events_first += 1;
        bytes
    }

    /// Take `budget` as the event ring's byte limit; [`Self::trim_events`] counts what is there.
    pub(crate) fn set_event_budget(&mut self, budget: u64) {
        let counted_from = self.state.events_next;
        (self.state.ring_bytes)
            .get_or_insert(RingBytes::empty(budget, counted_from))
            .budget = budget;
    }

    /// Count the ring from its newest uncounted event back, a step per entry and only until it is
    /// over: a whole old ring can be over 150 MB.
    fn count_events(&mut self, tx: &StateTx<'_>) {
        let Some(ring) = &mut self.state.ring_bytes else {
            return;
        };
        let mut read = 0;
        while ring.counted_from > self.state.events_first
            && ring.total <= ring.budget
            && read < ring.step()
        {
            ring.counted_from -= 1;
            let bytes = stored_len(tx, ring.counted_from);
            ring.total += bytes;
            read += bytes;
        }
    }

    /// The byte limit the leader stamps into its next entry: `None` once the app has it.
    #[must_use]
    pub(crate) fn event_budget_to_stamp(&self) -> Option<u64> {
        let held = self.state.ring_bytes.map(|r| r.budget);
        (held != Some(EVENT_RING_BYTES)).then_some(EVENT_RING_BYTES)
    }

    /// Drop the oldest events past the ring's byte limit, never the newest event nor one a live
    /// receipt points at. An entry, whose own events start at `added_from`, drops a step more
    /// than it added: a busy ring still shrinks, and the rest waits for the next entry.
    pub(crate) fn trim_events(&mut self, tx: &mut StateTx<'_>, now_ms: u64, added_from: u64) {
        let over = |s: &AppState| {
            s.events_next - s.events_first > 1 && s.ring_bytes.is_some_and(|r| r.total > r.budget)
        };
        self.count_events(tx);
        let Some(step) = self.state.ring_bytes.map(|r| r.step()) else {
            return;
        };
        if !over(&self.state) {
            return;
        }
        let held = self.oldest_held_event(tx, now_ms);
        let added: u64 = (added_from..self.state.events_next)
            .map(|n| stored_len(tx, n))
            .sum();
        let mut dropped = 0;
        while over(&self.state) && self.state.events_first < held && dropped < step + added {
            dropped += self.drop_oldest_event(tx);
        }
    }

    /// Whether the ring dropped an event of entry `from` or later. What it dropped before it had
    /// a byte limit is not known: the oldest kept event's entry then counts as cut.
    #[must_use]
    pub fn events_dropped_since(&self, from: u64) -> bool {
        if self.state.events_first == 0 {
            return false;
        }
        let oldest_kept = || {
            let state = self.state.kv.state.as_ref()?;
            let row = state.try_get(&rows::event(self.state.events_first)).ok()?;
            let event: EventRecord = crate::stored::read(&row?).ok()?;
            Some(event.index)
        };
        (self.state.ring_bytes.and_then(|r| r.last_dropped))
            .or_else(oldest_kept)
            .is_none_or(|last| from <= last)
    }

    /// Where the event ring ends, for an event stream to wait on.
    #[must_use]
    pub fn subscribe_events(&self) -> watch::Receiver<u64> {
        self.events_tx.subscribe()
    }

    fn tell_streams(&self) {
        let end = self.state.events_next;
        let _changed = self
            .events_tx
            .send_if_modified(|told| std::mem::replace(told, end) != end);
    }

    /// Have every event stream of this group look where its app is now.
    pub(crate) fn wake_streams(&self) {
        let _told = self.events_tx.send_replace(u64::MAX);
    }

    /// The next events, of at most `most` ring positions and `MAX_EVENTS_READ_BYTES`, of a stream
    /// that starts at entry `from` and has passed the ring's positions before `next`.
    #[must_use]
    pub fn events_since(&self, from: u64, next: u64, most: u32) -> Unsent {
        let (oldest, end) = (self.state.events_first, self.state.events_next);
        let first = next.max(oldest);
        let end = end.min(first.saturating_add(u64::from(most))).max(first);
        let (mut events, next_read) = self.read_ring(first, end, MAX_EVENTS_READ_BYTES);
        // An event that does not read back is missing as a dropped one is.
        let unread = (events.len() as u64) < next_read - first;
        events.retain(|e| e.index >= from);
        Unsent {
            events,
            next: next_read,
            missing: unread || (next < oldest && self.events_dropped_since(from)),
        }
    }

    /// The events kept, from entry `from` on.
    #[cfg(test)]
    pub(crate) fn events_from(&self, from: u64) -> Vec<EventRecord> {
        self.events_since(from, 0, u32::MAX).events
    }

    /// Where the last `count` events pushed sit in the ring, `(first, count)`, if it still holds
    /// them all; `None` for no events.
    pub(crate) fn ring_span(&self, count: usize) -> Option<(u64, u32)> {
        let (first, next) = (self.state.events_first, self.state.events_next);
        let n = u64::try_from(count)
            .ok()
            .filter(|n| *n > 0 && *n <= next - first)?;
        Some((next - n, u32::try_from(n).ok()?))
    }

    /// The events at ring positions `first` to `first + count` the ring still holds, in order,
    /// without any that does not read back.
    pub(crate) fn ring_events(&self, first: u64, count: u32) -> Vec<EventRecord> {
        let end = first.saturating_add(u64::from(count));
        self.read_ring(first, end, usize::MAX).0
    }

    /// [`Self::ring_events`] from `first` to before `end`, no more than `most_bytes` stored bytes of
    /// them but always one, and the position it read up to.
    fn read_ring(&self, first: u64, end: u64, most_bytes: usize) -> (Vec<EventRecord>, u64) {
        let (mut out, mut read_to, mut bytes) = (Vec::new(), end, 0);
        let Some(state) = &self.state.kv.state else {
            return (out, end);
        };
        let mut unread = None;
        let res = state.scan(&rows::event(first), |k, v| {
            let n = (k.strip_prefix(&[rows::EVENT]))
                .and_then(|n| <[u8; 8]>::try_from(n).ok())
                .map(u64::from_be_bytes);
            match n {
                Some(n) if n < end => {
                    if bytes > 0 && bytes + v.len() > most_bytes {
                        read_to = n;
                        return Ok(false);
                    }
                    bytes += v.len();
                    match crate::stored::read(v) {
                        Ok(event) => out.push(event),
                        Err(e) => unread = Some(e.into()),
                    }
                    Ok(true)
                }
                _ => Ok(false),
            }
        });
        if let Some(e) = res.err().or(unread) {
            // An event row's decode error quotes the app's event.
            let named = crate::log_safe::kind(e.as_ref());
            tracing::error!(app = %self.app_id, error_kind = %named, "reading events failed");
        }
        (out, read_to)
    }

    /// Whether `id` is a blob of this app (a sealed file included). An SDK 0.12
    /// app holds none: it runs nothing that could open one.
    #[must_use]
    pub fn holds_blob(&self, id: &[u8; 32]) -> bool {
        self.is_component() && self.state.component.blobs.records.contains_key(id)
    }

    /// Whether a sealed file of this app lists the segment with hex hash `hash`.
    #[must_use]
    pub fn holds_segment(&self, hash: &str) -> bool {
        self.is_component() && self.state.component.blobs.holds_segment(hash)
    }

    /// The segments the sealed files of this app list.
    pub fn listed_segments(&self) -> impl Iterator<Item = &String> {
        (self.is_component())
            .then(|| self.state.component.blobs.listed_segments())
            .into_iter()
            .flatten()
    }

    fn is_component(&self) -> bool {
        self.state.executor() == Some(crate::types::Executor::Component)
    }

    /// Whether `id` is one of a component app's sealed files, which only its code reads.
    #[must_use]
    pub fn is_sealed_file(&self, id: &[u8; 32]) -> bool {
        self.state.component.blobs.records.contains_key(id)
    }

    /// The app's bytes egress switch and, with `log`, its egress log, oldest first.
    #[must_use]
    pub fn bytes_egress(&self, log: bool) -> EgressState {
        let blobs = &self.state.component.blobs;
        EgressState {
            switch: blobs.egress.clone(),
            rows: if log {
                blobs.egress_log.rows.iter().cloned().collect()
            } else {
                Vec::new()
            },
            totals: blobs.egress_log.totals,
            export_rows: if log {
                blobs.export_log.rows.iter().cloned().collect()
            } else {
                Vec::new()
            },
            export_totals: blobs.export_log.totals,
        }
    }

    /// A sealed file's plaintext size and seal; `None` for anything else.
    #[must_use]
    pub fn file_record(&self, id: &[u8; 32]) -> Option<(u64, crate::component::blobs::FileSeal)> {
        let record = self.state.component.blobs.records.get(id)?;
        Some((record.size, record.file.clone()))
    }

    /// The app's blobs and what its storage holds besides. A component's storage
    /// is its own keyspace, in memory; its blobs are host records beside it. An
    /// SDK 0.12 app's is not read: it is reported empty.
    #[must_use]
    pub fn storage_stats(&self) -> StorageStats {
        if !self.is_component() {
            return StorageStats::default();
        }
        let kv = &self.state.component.kv;
        let (keys, bytes) = match self.records_on_disk().map(GroupState::records_count) {
            Some(held) => (
                u64::try_from(held.rows).unwrap_or(0),
                u64::try_from(held.bytes).unwrap_or(0),
            ),
            None => (
                kv.len() as u64,
                kv.iter().map(|(k, v)| (k.len() + v.len()) as u64).sum(),
            ),
        };
        let blobs = &self.state.component.blobs.records;
        StorageStats {
            keys,
            bytes,
            files: blobs
                .iter()
                .filter_map(|(id, r)| {
                    let seal = Some(&r.file).filter(|f| !f.log && f.leaves())?;
                    let sha256 = <[u8; 32]>::try_from(seal.sha256.0.as_slice());
                    Some((*id, r.size, sha256.ok()?))
                })
                .collect(),
            content_types: blobs
                .iter()
                .filter_map(|(id, r)| {
                    let t = r.file.content_type.clone()?;
                    Some((hex::encode(id), t))
                })
                .collect(),
            hidden_files: blobs
                .values()
                .filter(|r| !r.file.log && !r.file.leaves())
                .count() as u64,
            blob_bytes: blobs.values().map(|r| r.size).sum(),
        }
    }

    /// When the app last committed a write (Unix milliseconds, the entry's
    /// timestamp: [`crate::component::ComponentHead::last_write_ms`]); `None`
    /// before its first, and for an SDK 0.12 app.
    #[must_use]
    pub fn last_write_ms(&self) -> Option<u64> {
        let ms = self.state.component.head.last_write_ms;
        (self.is_component() && ms > 0).then_some(ms)
    }

    /// What applying an entry of an app this node does not run answers: nothing
    /// changes but the app's position in its log, the same on every replica.
    fn unsupported(index: u64) -> Vec<u8> {
        applied_bytes(
            index,
            &Applied {
                index,
                status: Status::AppError,
                result: Value::Null,
                error: Value::String(WASMER_GONE.into()),
                events: Vec::new(),
                conflict: false,
            },
        )
    }
}

/// The bytes event `n`'s row holds, as the batch leaves it.
fn stored_len(tx: &StateTx<'_>, n: u64) -> u64 {
    tx.get(&rows::event(n)).map_or(0, |v| v.len() as u64)
}

/// An applied entry's answer (an [`Applied`] or a component's) as bytes, never empty.
///
/// Both hold JSON values and plain fields, so they serialize; were one ever not to, its
/// caller is answered a fault that says why, logged here with the entry's index, rather
/// than empty bytes it reads as no answer at all, far from the cause.
pub(crate) fn applied_bytes<T: Serialize>(index: u64, answer: &T) -> Vec<u8> {
    serde_json::to_vec(answer).unwrap_or_else(|e| {
        tracing::error!(index, error = %e, "an applied entry's answer does not serialize: answered as a fault");
        // `Value`'s `Display` cannot fail.
        json!({
            "index": index,
            "status": "trap",
            "result": null,
            "error": { "kind": "Fault", "detail": format!("the answer does not serialize: {e}") },
            "events": [],
            "conflict": false,
        })
        .to_string()
        .into_bytes()
    })
}

impl Machine for AppMachine {
    fn attach(&mut self, state: GroupState) {
        // The tables read the group from here; `restore`, which follows, opens them again and
        // answers a table it cannot open (a row that does not read, another version).
        self.state.component.tables =
            crate::component::tables::AppTables::open(state.clone()).unwrap_or_default();
        self.state.kv.state = Some(state);
    }

    fn apply(&mut self, index: u64, command: &[u8], tx: &mut StateTx<'_>) -> Vec<u8> {
        use crate::types::Executor as Kind;
        // Each entry is applied with the executor the app's state names; before
        // `init`, the entry itself names it. An SDK 0.12 app's entries (its
        // state names wasmer, or, before its `init` applied, the entry is not a
        // component's) change nothing.
        let component = match self.state.executor() {
            Some(Kind::Component) => true,
            Some(Kind::Wasmer) => false,
            None => crate::component::ComponentCmd::is_component(command),
        };
        let blobs_before = self.state.component.blobs.visible_changes;
        let bundle_before = self.state.bundle.clone();
        self.changed_keys.clear();
        self.state.component.tables.forget_fault();
        let out = if component {
            self.apply_component(tx, index, command)
        } else {
            Self::unsupported(index)
        };
        // The rows the entry wrote to the node's tables join its batch; a row it could not
        // read or write fails it.
        self.state.component.tables.flush(tx);
        let keys = std::mem::take(&mut self.changed_keys);
        let listed = std::mem::take(&mut self.state.component.blobs.newly_listed);
        // Every entry that applies moves the index (and maybe the clock) a view reads, so
        // each one is sent, once, with the keys it wrote; a new bundle changes every view.
        if self.changes_tx.receiver_count() > 0 && !tx.failed() {
            let _receivers = self.changes_tx.send(Arc::new(Changed {
                index,
                keys: (self.state.bundle == bundle_before).then_some(keys),
                blobs: self.state.component.blobs.visible_changes != blobs_before,
            }));
        }
        if tx.failed() {
            // The group stops on this entry (`StateTx::fail`): it never applied.
            return out;
        }
        if let Some(node) = self.newly_listed.as_ref().filter(|_| !listed.is_empty()) {
            node.add(&self.app_id, listed);
        }
        self.state.last_index = index;
        match crate::stored::row(&self.state.head()) {
            Ok(h) => tx.put(rows::HEAD.to_vec(), h),
            Err(e) => tx.fail(e),
        }
        out
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        // A head that cannot be read is an error, never a fresh app's head.
        let raw = match self.state.kv.state.as_ref() {
            Some(s) => s.try_get(rows::HEAD)?,
            None => None,
        };
        let head = match raw {
            Some(raw) => crate::stored::read(&raw)?,
            None => Head::default(),
        };
        self.state.set_head(head);
        // A component's storage, in memory again from its rows.
        self.state.component.kv = crate::component::Kv::default();
        self.state.component.blobs = crate::component::blobs::BlobTable::default();
        self.state.component.tables = match self.state.kv.state.clone() {
            Some(state) => crate::component::tables::AppTables::open(state)?,
            None => crate::component::tables::AppTables::default(),
        };
        if self.is_component() {
            if let Some(state) = self.state.kv.state.clone() {
                self.state.component.load(&state)?;
            }
        }
        self.tell_streams();
        // Watched views may have read anything that changed.
        if self.changes_tx.receiver_count() > 0 {
            let _receivers = self.changes_tx.send(Arc::new(Changed {
                index: self.state.last_index,
                keys: None,
                blobs: true,
            }));
        }
        Ok(())
    }

    fn committed(&mut self) {
        self.state.component.tables.committed();
        self.tell_streams();
    }

    /// A copy that reads `state` (the group's rows with those of the calls in flight over them),
    /// for the leader to run the next call on before the ones ahead of it commit
    /// (`calimero_log::Group::propose_pipelined`). Its storage, blobs and records are shared
    /// until written (persistent maps, `Arc::make_mut`); its events and changes reach no
    /// subscriber.
    fn fork(&self, state: GroupState) -> Option<Self> {
        let (changes_tx, _) = broadcast::channel(1);
        let mut copy = Self {
            app_id: self.app_id.clone(),
            state: self.state.clone(),
            events_tx: watch::Sender::new(0),
            changes_tx,
            changed_keys: Vec::new(),
            newly_listed: None,
            #[cfg(feature = "testing")]
            ticks: crate::component::Ticks::new(),
            idem_limits: self.idem_limits,
        };
        copy.state.component.tables = self.state.component.tables.fork(state.clone());
        copy.state.kv.state = Some(state);
        Some(copy)
    }
}

/// What an app's storage holds.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStats {
    /// Keys the app wrote, private spaces and host rows included, but no blob marks.
    pub keys: u64,
    /// Their keys' and values' bytes, as the app sees them (before sealing).
    pub bytes: u64,
    /// A component's sealed files that may leave: id, plaintext size and plaintext SHA-256. A run's
    /// log and a run's held files are not among them.
    #[serde(skip)]
    pub files: Vec<([u8; 32], u64, [u8; 32])>,
    /// The content type of each file that has one, by hex id.
    #[serde(skip)]
    pub content_types: BTreeMap<String, String>,
    /// Sealed files held inside runs: in no list, but part of the app's file count.
    #[serde(skip)]
    pub hidden_files: u64,
    pub blob_bytes: u64,
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    struct Nowhere;

    impl calimero_log::Transport for Nowhere {
        fn send(
            &self,
            _t: calimero_log::NodeId,
            _a: String,
            _g: calimero_log::GroupId,
            _r: calimero_log::RpcRequest,
        ) -> calimero_log::BoxFuture<Result<calimero_log::RpcResponse, String>> {
            Box::pin(async { Err("no peers".into()) })
        }
    }

    /// An app machine over a fresh store, outside any running group.
    fn machine(dir: &tempfile::TempDir) -> (Arc<calimero_log::Engine>, AppMachine) {
        let engine = calimero_log::Engine::open(
            1,
            dir.path(),
            &[3; 32],
            Arc::new(Nowhere),
            calimero_log::Config {
                ordered_tags: crate::component::records::as_tested(),
                ..calimero_log::Config::default()
            },
        )
        .unwrap();
        let mut m = AppMachine::new("app".into());
        m.attach(engine.group_state(9));
        m.restore(&[]).unwrap();
        (engine, m)
    }

    fn apply(m: &mut AppMachine, index: u64, cmd: &Value) -> Applied {
        let state = m.state.kv.state.clone().unwrap();
        let mut tx = StateTx::new(&state);
        let out = m.apply(index, &serde_json::to_vec(cmd).unwrap(), &mut tx);
        tx.commit().unwrap();
        serde_json::from_slice(&out).unwrap()
    }

    /// An SDK 0.12 app's entries, as merod before this release logged them: its
    /// `init`, a call writing a key and an event, an upgrade.
    fn wasmer_entries() -> Vec<Value> {
        let outcome = serde_json::json!({
            "status": "ok",
            "diff": [{ "key": [97], "value": [49] }],
            "events": [["set", "a"]],
        });
        vec![
            serde_json::json!({ "op": "init", "bundle": "abc", "baseIndex": 0, "outcome": outcome }),
            serde_json::json!({ "op": "call", "method": "set", "args": null,
                "caller": { "kind": "account", "account": "acct" }, "idempotencyKey": "k",
                "tsMs": 1000, "baseIndex": 1, "outcome": outcome }),
            serde_json::json!({ "op": "upgrade", "bundle": "def", "baseIndex": 2, "outcome": outcome }),
            serde_json::json!({ "op": "done", "seqs": [0] }),
        ]
    }

    /// A node without wasmer applies an SDK 0.12 app's entries (a replica catching up
    /// on a log an older merod wrote) as no-ops: nothing is written but the app's
    /// position, every replica answers the same, and none panics.
    #[test]
    fn an_sdk_0_12_apps_entries_apply_as_no_ops() {
        let run = || {
            let dir = tempfile::tempdir().unwrap();
            let (engine, mut m) = machine(&dir);
            let answers: Vec<Applied> = wasmer_entries()
                .iter()
                .enumerate()
                .map(|(i, cmd)| apply(&mut m, i as u64 + 1, cmd))
                .collect();
            (engine, dir, m, answers)
        };
        let (_e1, _d1, m, answers) = run();
        for a in &answers {
            assert_eq!(a.status, Status::AppError);
            assert_eq!(a.error, Value::String(WASMER_GONE.into()));
            assert!(!a.conflict);
            assert!(a.events.is_empty());
        }
        assert_eq!(m.state.last_index, 4);
        assert_eq!(m.state.bundle, None, "no wasmer entry took effect");
        assert!(!m.state.initialized);
        assert!(m.events_from(0).is_empty());
        let mut keys = 0;
        m.state
            .kv
            .group()
            .unwrap()
            .scan_hidden(rows::KV, |_k, _v| {
                keys += 1;
                Ok(true)
            })
            .unwrap();
        assert_eq!(keys, 0, "the call's diff was not written");
        // A second replica fed the same entries answers alike.
        let (_e2, _d2, _m2, again) = run();
        assert_eq!(
            serde_json::to_value(&answers).unwrap(),
            serde_json::to_value(&again).unwrap()
        );
    }

    /// An entry that is no JSON at all applies the same way: never a panic.
    #[test]
    fn a_malformed_entry_applies_as_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        let (_engine, mut m) = machine(&dir);
        let state = m.state.kv.state.clone().unwrap();
        let mut tx = StateTx::new(&state);
        let out = m.apply(1, b"\xff not json", &mut tx);
        tx.commit().unwrap();
        let a: Applied = serde_json::from_slice(&out).unwrap();
        assert_eq!(a.status, Status::AppError);
        assert_eq!(m.state.last_index, 1);
    }

    /// An answer that did not serialize was sent as empty bytes, with
    /// nothing logged. It is now a fault that says why, readable as either `Applied`.
    #[test]
    fn an_answer_that_does_not_serialize_is_a_fault_never_empty_bytes() {
        // A map whose keys are not strings is not JSON.
        let unserializable: std::collections::BTreeMap<Vec<u8>, u8> = [(vec![1], 1)].into();
        assert!(serde_json::to_vec(&unserializable).is_err());
        let bytes = applied_bytes(9, &unserializable);
        let a: Applied = serde_json::from_slice(&bytes).unwrap();
        assert_eq!((a.index, a.status), (9, Status::Trap));
        assert_eq!(a.error["kind"], "Fault");
        let c: crate::component::Applied = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(c.status, Status::Trap);
        assert!(!c.conflict && !c.timeout);

        let fine = Applied {
            index: 3,
            status: Status::Ok,
            result: json!({ "x": 1 }),
            error: Value::Null,
            events: Vec::new(),
            conflict: false,
        };
        assert_eq!(applied_bytes(3, &fine), serde_json::to_vec(&fine).unwrap());
    }

    /// Only a trap carries nothing the app returned, so only its answer needs no egress row.
    #[test]
    fn only_a_trap_carries_no_app_data() {
        assert!(Status::Ok.carries_app_data());
        assert!(Status::AppError.carries_app_data());
        assert!(!Status::Trap.carries_app_data());
    }
}
