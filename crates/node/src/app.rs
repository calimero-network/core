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

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use calimero_log::{Bytes, GroupState, Machine, StateTx};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::component::blobs::EgressState;
use crate::types::{AppId, EventRecord};

/// Idempotency retention's classes and floors (`crate::idempotency`).
pub use crate::idempotency::{IDEMPOTENCY_MIN_KEEP, IDEMPOTENCY_TTL_MS, NODE_KEY_PREFIX};

/// What a node without wasmer answers for an SDK 0.12 app: every call, view and
/// upgrade of one ([`crate::types::Executor::Wasmer`]).
pub const WASMER_GONE: &str = "this app is an SDK 0.12 (wasmer) app, which this node no longer runs; rebuild it with calimero-sdk and create it again";

/// Events kept for resuming subscriptions.
pub const EVENT_RING: usize = 10_000;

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
    /// xcall outbox and dead letters, compute and pipeline runs, step items, proofs, reports,
    /// job attestations and the step cache; `crate::component::tables`): each row's hidden key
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
    /// A pipeline run's scope, the runs that hold it (`crate::component::run_scope`), keyed by
    /// the run id. Never in a backup or a recovery file.
    pub const CRUNSCOPE: u8 = b'r';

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

#[derive(Clone, Default)]
pub struct AppState {
    /// The app's group state, on disk.
    pub kv: KvView,
    pub bundle: Option<String>,
    pub initialized: bool,
    /// Why `init` failed, if it did (`{ status, error }`).
    pub init_error: Option<Value>,
    pub last_index: u64,
    events_first: u64,
    events_next: u64,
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
        self.executor = h.executor;
        self.component.head = h.component.unwrap_or_default();
    }
}

/// Entities touched per entry, kept in memory for search to catch up from.
pub const TOUCHED_RING: usize = 4096;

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
    /// The entry changed what `blobs_info` answers for one of the app's blobs.
    pub blobs: bool,
}

pub struct AppMachine {
    pub app_id: AppId,
    pub state: AppState,
    pub events_tx: broadcast::Sender<EventRecord>,
    /// Every applied change to a component's storage, while anyone watches.
    pub changes_tx: broadcast::Sender<Arc<Changed>>,
    /// The stored keys the entry being applied wrote, for its [`Changed`].
    pub changed_keys: Vec<Vec<u8>>,
    /// `(index, record keys)` of recent entries that touched any; empty after a
    /// restart or a snapshot, which makes search rebuild instead.
    pub touched: VecDeque<(u64, Vec<String>)>,
    /// The first index `touched` is complete from.
    pub touched_since: u64,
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
        let (events_tx, _) = broadcast::channel(1024);
        let (changes_tx, _) = broadcast::channel(CHANGES_BUFFER);
        Self {
            app_id,
            state: AppState::default(),
            events_tx,
            changes_tx,
            changed_keys: Vec::new(),
            touched: VecDeque::new(),
            touched_since: u64::MAX,
            #[cfg(feature = "testing")]
            ticks: crate::component::Ticks::new(),
            idem_limits: crate::idempotency::Limits::default(),
        }
    }

    /// Append `rec` to the event ring, dropping the oldest past [`EVENT_RING`],
    /// and hand it to live subscribers.
    pub(crate) fn push_event(&mut self, tx: &mut StateTx<'_>, rec: EventRecord) {
        match crate::stored::row(&rec) {
            Ok(v) => tx.put(rows::event(self.state.events_next), v),
            Err(e) => tx.fail(e),
        }
        self.state.events_next += 1;
        while self.state.events_next - self.state.events_first > EVENT_RING as u64 {
            tx.delete(rows::event(self.state.events_first));
            self.state.events_first += 1;
        }
        let _receivers = self.events_tx.send(rec);
    }

    /// The events kept for resuming subscriptions, from entry `from` on.
    #[must_use]
    pub fn events_from(&self, from: u64) -> Vec<EventRecord> {
        let mut out = Vec::new();
        let Some(state) = &self.state.kv.state else {
            return out;
        };
        let res = state.scan(&rows::event(self.state.events_first), |k, v| {
            if k.first() != Some(&rows::EVENT) {
                return Ok(false);
            }
            let rec: EventRecord = crate::stored::read(v)?;
            if rec.index >= from {
                out.push(rec);
            }
            Ok(true)
        });
        if let Err(e) = res {
            // An event row's decode error quotes the app's event.
            let named = crate::log_safe::kind(e.as_ref());
            tracing::error!(app = %self.app_id, error_kind = %named, "reading events failed");
        }
        out
    }

    /// Keep what entry `index` touched for search to catch up from (`TOUCHED_RING`
    /// entries): a component's record keys (hex).
    pub(crate) fn note_touched(&mut self, index: u64, touched: Vec<String>) {
        if touched.is_empty() {
            if self.touched_since == u64::MAX {
                self.touched_since = index;
            }
            return;
        }
        if self.touched_since == u64::MAX {
            self.touched_since = index;
        }
        self.touched.push_back((index, touched));
        if self.touched.len() > TOUCHED_RING {
            if let Some((i, _)) = self.touched.pop_front() {
                self.touched_since = i + 1;
            }
        }
    }

    /// The record keys touched by entries after `index`, or `None` when this
    /// replica does not know them all (search then rebuilds).
    #[must_use]
    pub fn touched_after(&self, index: u64) -> Option<Vec<String>> {
        if index + 1 < self.touched_since {
            return None;
        }
        let mut out = Vec::new();
        for (i, ids) in &self.touched {
            if *i > index {
                out.extend(ids.iter().cloned());
            }
        }
        Some(out)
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
    #[must_use]
    pub fn listed_segments(&self) -> Vec<String> {
        if !self.is_component() {
            return Vec::new();
        }
        self.state
            .component
            .blobs
            .listed_segments()
            .cloned()
            .collect()
    }

    /// How many sealed files `uploader` uploaded, and their plaintext bytes.
    #[must_use]
    pub fn uploaded_by(&self, uploader: &str) -> (usize, u64) {
        let mine = (self.state.component.blobs.records.values()).filter(|r| {
            r.file
                .as_ref()
                .is_some_and(|f| f.uploader.as_deref() == Some(uploader))
        });
        mine.fold((0, 0), |(n, bytes), r| {
            (n + 1, bytes.saturating_add(r.size))
        })
    }

    /// The account that uploaded the sealed file `id`; none for a file a call or a run made.
    #[must_use]
    pub fn file_uploader(&self, id: &[u8; 32]) -> Option<String> {
        let record = self.state.component.blobs.records.get(id)?;
        record.file.as_ref()?.uploader.clone()
    }

    /// A component app's blob `id` as a download judges it: whether it is a published
    /// output (served only through a grant) and its revocation count; `None` if not held.
    #[must_use]
    pub fn blob_standing(&self, id: &[u8; 32]) -> Option<(bool, u32)> {
        let record = self.state.component.blobs.records.get(id)?;
        self.is_component()
            .then_some((record.charged, record.epoch))
    }

    fn is_component(&self) -> bool {
        self.state.executor() == Some(crate::types::Executor::Component)
    }

    /// Whether `id` is one of a component app's sealed files, which only its code reads.
    #[must_use]
    pub fn is_sealed_file(&self, id: &[u8; 32]) -> bool {
        self.state
            .component
            .blobs
            .records
            .get(id)
            .is_some_and(|r| r.file.is_some())
    }

    /// The app's bytes egress switch and, with `log`, its egress log, oldest first.
    #[must_use]
    pub fn bytes_egress(&self, log: bool) -> EgressState {
        let blobs = &self.state.component.blobs;
        EgressState {
            switch: blobs.egress.clone(),
            rows: if log {
                blobs.egress_log.iter().cloned().collect()
            } else {
                Vec::new()
            },
            totals: blobs.egress_totals,
        }
    }

    /// A sealed file's plaintext size and seal; `None` for anything else.
    #[must_use]
    pub fn file_record(&self, id: &[u8; 32]) -> Option<(u64, crate::component::blobs::FileSeal)> {
        let record = self.state.component.blobs.records.get(id)?;
        Some((record.size, record.file.clone()?))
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
        let blobs = &self.state.component.blobs.records;
        StorageStats {
            keys: kv.len() as u64,
            bytes: kv.iter().map(|(k, v)| (k.len() + v.len()) as u64).sum(),
            blobs: blobs
                .iter()
                .filter(|(_, r)| r.file.is_none())
                .map(|(id, r)| (*id, r.size))
                .collect(),
            files: blobs
                .iter()
                .filter_map(|(id, r)| {
                    let seal = r.file.as_ref().filter(|f| !f.log && f.leaves())?;
                    let sha256 = <[u8; 32]>::try_from(seal.sha256.0.as_slice());
                    Some((*id, r.size, sha256.ok()?))
                })
                .collect(),
            public: blobs
                .iter()
                .filter_map(|(id, r)| {
                    let seal = r.file.as_ref()?;
                    let public = seal.public.as_ref()?;
                    Some(PublicRow {
                        id: hex::encode(id),
                        size: r.size,
                        content_type: seal.content_type.clone(),
                        uploader: seal.uploader.clone(),
                        requested_ms: public.requested_ms,
                        approved_by: public.approved_by.clone(),
                        approved_ms: public.approved_ms,
                    })
                })
                .collect(),
            content_types: blobs
                .iter()
                .filter_map(|(id, r)| {
                    let t = r.file.as_ref()?.content_type.clone()?;
                    Some((hex::encode(id), t))
                })
                .collect(),
            hidden_files: blobs
                .values()
                .filter(|r| r.file.as_ref().is_some_and(|f| !f.log && !f.leaves()))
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
        // What search knows to catch up from is gone with the old state.
        self.touched.clear();
        self.touched_since = u64::MAX;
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
    }

    /// A copy that reads `state` (the group's rows with those of the calls in flight over them),
    /// for the leader to run the next call on before the ones ahead of it commit
    /// (`calimero_log::Group::propose_pipelined`). Its storage, blobs and records are shared
    /// until written (persistent maps, `Arc::make_mut`); its events and changes reach no
    /// subscriber, and it keeps no search ring.
    fn fork(&self, state: GroupState) -> Option<Self> {
        let (events_tx, _) = broadcast::channel(1);
        let (changes_tx, _) = broadcast::channel(1);
        let mut copy = Self {
            app_id: self.app_id.clone(),
            state: self.state.clone(),
            events_tx,
            changes_tx,
            changed_keys: Vec::new(),
            touched: VecDeque::new(),
            touched_since: u64::MAX,
            #[cfg(feature = "testing")]
            ticks: crate::component::Ticks::new(),
            idem_limits: self.idem_limits,
        };
        copy.state.component.tables = self.state.component.tables.fork(state.clone());
        copy.state.kv.state = Some(state);
        Some(copy)
    }
}

/// A file a run asked to make public, as its owner and admins list it
/// ([Public files](https://calimero-network.github.io/core/protocol/blobs/#public-files)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicRow {
    pub id: String,
    pub size: u64,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub uploader: Option<String>,
    pub requested_ms: u64,
    #[serde(default)]
    pub approved_by: Option<String>,
    #[serde(default)]
    pub approved_ms: Option<u64>,
}

/// What an app's storage holds.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStats {
    /// Keys the app wrote, private spaces and host rows included, but no blob marks.
    pub keys: u64,
    /// Their keys' and values' bytes, as the app sees them (before sealing).
    pub bytes: u64,
    #[serde(skip)]
    pub blobs: Vec<([u8; 32], u64)>,
    /// A component's sealed files that may leave: id, plaintext size and plaintext SHA-256. A run's
    /// log and a pipeline run's held files are not among them.
    #[serde(skip)]
    pub files: Vec<([u8; 32], u64, [u8; 32])>,
    /// The files a run asked to make public, pending or approved.
    #[serde(skip)]
    pub public: Vec<PublicRow>,
    /// The content type of each file that has one, by hex id.
    #[serde(skip)]
    pub content_types: BTreeMap<String, String>,
    /// Sealed files held inside pipeline runs: in no list, but part of the app's file count.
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
            calimero_log::Config::default(),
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
}
