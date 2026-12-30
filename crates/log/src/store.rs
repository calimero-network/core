//! Durable storage for every group's log, metadata and state.
//!
//! One RocksDB database per node holds all groups, opened with the column and
//! table options `calimero-store` uses (compression, bloom filters,
//! one bounded block cache), in four column families:
//!
//! | Column | Key | Holds |
//! | --- | --- | --- |
//! | `log` | `group ‖ index` | Raft entries |
//! | `meta` | `group ‖ name` | vote, committed, purged, applied, generation, snapshot, sizes, replaced |
//! | `state` | `group ‖ generation ‖ machine key` | the state machines |
//! | `blobs` | `name` | content kept outside every log |
//!
//! Values are stored as they are (store formats 2 and 3). The data directory is on a
//! disk the TD encrypts itself: mero-tee's LUKS2 volume with `hmac-sha256`
//! integrity, keyed by mero-kms under the signed release policy and opened
//! inside the TD, which merod requires in production (`--kms-disk-evidence`).
//! Sealing every value under the storage key as well (format 1 and before)
//! encrypted the same bytes twice, and is no longer read ([`crate::format`]).
//! What leaves this disk is still sealed here: a snapshot file's frames, and the
//! rows in them, under the storage key (`Db::seal_state`), so any node of the
//! cluster opens it and a backup copied elsewhere stays sealed. The format row
//! stays sealed too, so a store opened under another key is refused at once.
//! A machine's private keys can be hidden ([`hide`]): the row is keyed by an
//! HMAC of the key, and the key itself travels inside the value.
//! Under a tag the node keeps in order they lie by the key itself ([`crate::records`]).
//!
//! RocksDB takes concurrent writers (one write batch per apply, per group), so
//! groups never queue behind one another; synced writes share one WAL sync, and so do the
//! appends that wait for one (`flush`).

#![allow(
    clippy::result_large_err,
    reason = "openraft's trait signatures fix these error types"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::ops::{Bound, RangeBounds};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use openraft::storage::{IOFlushed, RaftLogStorage};
use openraft::{LogState, OptionalSend, RaftLogReader};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use rocksdb::{
    BoundColumnFamily, Cache, ColumnFamilyDescriptor, DBCompressionType, DBWithThreadMode,
    MultiThreaded, Range, ReadOptions, WriteBatch, WriteOptions,
};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::digest::{Installed, INSTALLED_META};
use crate::records::{ordered_key, portable_bytes, split_ordered, Count, COUNT_META, ORDERED};
use crate::sizes::{row_change, LogBytesAt, StateBytesAt, Tally, LOG_BYTES_META, STATE_BYTES_META};
use crate::types::{Entry, GroupId, LogId, StorageError, TypeConfig, Vote};

/// The most log bytes a purge or a truncation reads to know the log's size after it: openraft
/// waits for both in the group's core, where votes and heartbeats wait behind them.
pub(crate) const CUT_READ_BYTES: u64 = 4 << 20;

/// Seals and opens values with one key.
pub struct Sealer {
    key: LessSafeKey,
    rng: SystemRandom,
}

impl Sealer {
    #[must_use]
    pub fn new(key: &[u8; 32]) -> Self {
        let unbound = UnboundKey::new(&AES_256_GCM, key).expect("32-byte key is valid for AES-256");
        Self {
            key: LessSafeKey::new(unbound),
            rng: SystemRandom::new(),
        }
    }

    pub fn seal(&self, aad: &[u8], plain: &[u8]) -> eyre::Result<Vec<u8>> {
        let mut nonce = [0_u8; NONCE_LEN];
        self.rng
            .fill(&mut nonce)
            .map_err(|_| eyre::eyre!("no randomness"))?;
        let mut buf = plain.to_vec();
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad),
                &mut buf,
            )
            .map_err(|_| eyre::eyre!("seal failed"))?;
        let mut out = nonce.to_vec();
        out.extend_from_slice(&buf);
        Ok(out)
    }

    pub fn open(&self, aad: &[u8], sealed: &[u8]) -> eyre::Result<Vec<u8>> {
        if sealed.len() < NONCE_LEN {
            eyre::bail!("sealed value too short");
        }
        let (nonce, body) = sealed.split_at(NONCE_LEN);
        let nonce =
            Nonce::try_assume_unique_for_key(nonce).map_err(|_| eyre::eyre!("bad nonce"))?;
        let mut buf = body.to_vec();
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(aad), &mut buf)
            .map_err(|_| eyre::eyre!("value failed authentication"))?;
        Ok(plain.to_vec())
    }
}

/// A key derived from the storage key for one purpose.
pub(crate) fn derive(storage_key: &[u8; 32], label: &str) -> [u8; 32] {
    let tag = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, storage_key),
        label.as_bytes(),
    );
    let mut out = [0; 32];
    out.copy_from_slice(&tag.as_ref()[..32]);
    out
}

/// The tag of a hidden key's row: `tag ‖ HMAC(group ‖ tag ‖ key)`.
pub const HIDDEN_LEN: usize = 33;

/// Where in the state a hidden key's row lives (see the module docs).
#[must_use]
pub fn hide(hider: &hmac::Key, group: GroupId, tag: u8, key: &[u8]) -> Vec<u8> {
    let mut msg = group.to_be_bytes().to_vec();
    msg.push(tag);
    msg.extend_from_slice(key);
    let mac = hmac::sign(hider, &msg);
    let mut out = Vec::with_capacity(HIDDEN_LEN);
    out.push(tag);
    out.extend_from_slice(&mac.as_ref()[..32]);
    out
}

/// A hidden row's value: the key it stands for, then the value.
pub(crate) fn wrap_hidden(key: &[u8], value: &[u8]) -> Vec<u8> {
    let len = u32::try_from(key.len()).unwrap_or(u32::MAX);
    let mut out = len.to_be_bytes().to_vec();
    out.extend_from_slice(key);
    out.extend_from_slice(value);
    out
}

/// The `(key, value)` a hidden row's value holds.
#[must_use]
pub fn unwrap_hidden(raw: &[u8]) -> Option<(&[u8], &[u8])> {
    let len = usize::try_from(u32::from_be_bytes(raw.get(..4)?.try_into().ok()?)).ok()?;
    let key = raw.get(4..4 + len)?;
    Some((key, &raw[4 + len..]))
}

/// The node's column families.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Column {
    Log,
    Meta,
    State,
    Blobs,
}

impl Column {
    const ALL: [Self; 4] = [Self::Log, Self::Meta, Self::State, Self::Blobs];

    const fn name(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Meta => "meta",
            Self::State => "state",
            Self::Blobs => "blobs",
        }
    }
}

/// The block cache every column family shares: what state reads are served
/// from before disk, bounded whatever the state's size. The default of
/// [`MemoryBudget::block_cache_bytes`].
pub const BLOCK_CACHE_BYTES: usize = 128 * 1024 * 1024;

/// The meta row of a group's current state generation.
pub(crate) const GENERATION_META: &str = "generation";

/// The most every column family's memtables hold together before RocksDB flushes
/// (`db_write_buffer_size`, a write-buffer manager over the whole database). The
/// default of [`MemoryBudget::write_buffer_bytes`].
pub const WRITE_BUFFER_BYTES: usize = 256 * 1024 * 1024;

/// The write-ahead log's cap (`max_total_wal_size`): past it RocksDB flushes the
/// memtables its oldest file covers and deletes that file. The default of
/// [`MemoryBudget::max_wal_bytes`].
pub const MAX_WAL_BYTES: u64 = 256 * 1024 * 1024;

/// What the node's database may use for its own caches and its write-ahead log, shared
/// by every group the node holds (they all live in one database). Set from `merod`
/// (`--block-cache-mib`, `--write-buffer-mib`, `--max-wal-mib`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryBudget {
    /// The block cache's capacity ([`BLOCK_CACHE_BYTES`] by default).
    pub block_cache_bytes: usize,
    /// The memtables' cap ([`WRITE_BUFFER_BYTES`] by default).
    pub write_buffer_bytes: usize,
    /// The write-ahead log's cap on disk ([`MAX_WAL_BYTES`] by default).
    pub max_wal_bytes: u64,
}

impl Default for MemoryBudget {
    fn default() -> Self {
        Self {
            block_cache_bytes: BLOCK_CACHE_BYTES,
            write_buffer_bytes: WRITE_BUFFER_BYTES,
            max_wal_bytes: MAX_WAL_BYTES,
        }
    }
}

/// What the database holds in memory now ([`Db::memory`]), from RocksDB's own
/// properties, and its write-ahead log on disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DbMemory {
    /// The block cache's use (`rocksdb.block-cache-usage`), at most its capacity.
    pub block_cache_bytes: u64,
    /// Of it, the blocks pinned (`rocksdb.block-cache-pinned-usage`): L0's index and
    /// filter blocks, and blocks an open iterator holds.
    pub block_cache_pinned_bytes: u64,
    /// Every column family's memtables (`rocksdb.cur-size-all-mem-tables`).
    pub memtable_bytes: u64,
    /// The table readers' memory outside the block cache
    /// (`rocksdb.estimate-table-readers-mem`).
    pub table_readers_bytes: u64,
    /// The write-ahead log files' size, the part of the disk the memtables are replayed from.
    pub wal_bytes: u64,
}

/// What [`crate::Engine::applied_entries`] read.
#[derive(Clone, Debug)]
pub enum LogRead {
    /// In order and without a hole. `applied` is the last entry applied here: where `entries` end
    /// before it, there are more to read.
    Entries { entries: Vec<Entry>, applied: u64 },
    /// Nothing is applied here, or not as far as `after`: whether anything newer is, is not known.
    Behind,
    /// The entry after `after` is not here, or the state here did not come from it.
    Cut,
}

/// Values of the `blobs` column from this size up go to blob files, out of the LSM tree.
const MIN_BLOB_FILE_BYTES: u64 = 64 * 1024;

pub(crate) type Rocks = DBWithThreadMode<MultiThreaded>;

/// Writes staged for one atomic batch.
#[derive(Default)]
pub(crate) struct Transaction {
    /// Ranges to delete (the end excluded), before `ops`.
    ranges: Vec<(Column, Vec<u8>, Vec<u8>)>,
    ops: Vec<(Column, Vec<u8>, Option<Vec<u8>>)>,
}

impl Transaction {
    pub(crate) fn raw_put(&mut self, col: Column, key: Vec<u8>, value: Vec<u8>) {
        self.ops.push((col, key, Some(value)));
    }

    pub(crate) fn raw_delete(&mut self, col: Column, key: Vec<u8>) {
        self.ops.push((col, key, None));
    }

    fn is_empty(&self) -> bool {
        self.ops.is_empty() && self.ranges.is_empty()
    }
}

/// The group id of the node's own `meta` rows (`Engine::put_node_meta`). The
/// node numbers its groups from 1 upwards, so no group ever takes it.
pub(crate) const NODE_ROWS: GroupId = GroupId::MAX;

/// Key prefix of a segment's row in the `blobs` column.
const SEGMENT_BLOB: &str = "seg.";
/// Key prefix of a segment's empty index row in the `meta` column; no group id starts with it.
const SEGMENT_INDEX: &[u8] = b"seg/";

/// The tags in a sealed row's AAD: a node row's (`meta`), a snapshot row's (`state`).
const TAG_META: u8 = 2;
const TAG_STATE: u8 = 3;

fn group_prefix(group: GroupId) -> [u8; 8] {
    group.to_be_bytes()
}

/// The first key past every key of `group` (exclusive upper bound).
fn group_end(group: GroupId) -> Vec<u8> {
    match group.checked_add(1) {
        Some(next) => next.to_be_bytes().to_vec(),
        None => vec![0xff; 9],
    }
}

pub(crate) fn log_key(group: GroupId, index: u64) -> Vec<u8> {
    let mut k = group_prefix(group).to_vec();
    k.extend_from_slice(&index.to_be_bytes());
    k
}

fn segment_index_key(hash: &str) -> Vec<u8> {
    [SEGMENT_INDEX, hash.as_bytes()].concat()
}

/// The node row that says this node left `group`.
fn left_row(group: GroupId) -> String {
    format!("left/{group}")
}

pub(crate) fn meta_key(group: GroupId, name: &str) -> Vec<u8> {
    let mut k = group_prefix(group).to_vec();
    k.extend_from_slice(name.as_bytes());
    k
}

pub(crate) fn state_prefix(group: GroupId, generation: u32) -> Vec<u8> {
    let mut k = group_prefix(group).to_vec();
    k.extend_from_slice(&generation.to_be_bytes());
    k
}

/// A row tag as printed: the character when it is a printable ASCII one, else its hex.
fn tag_name(b: u8) -> String {
    if b.is_ascii_graphic() {
        char::from(b).to_string()
    } else {
        format!("{b:#04x}")
    }
}

pub(crate) fn state_key(group: GroupId, generation: u32, key: &[u8]) -> Vec<u8> {
    let mut k = state_prefix(group, generation);
    k.extend_from_slice(key);
    k
}

/// The AAD of a row. A state row is bound to its group and machine key but not
/// its generation, so a snapshot moves sealed rows to the next one unopened.
fn aad(tag: u8, group: Option<GroupId>, key: &[u8]) -> Vec<u8> {
    let mut a = vec![b'c', b'l', tag];
    if let Some(g) = group {
        a.extend_from_slice(&g.to_be_bytes());
    }
    a.extend_from_slice(key);
    a
}

/// Opens snapshot files and the state rows in them, with the storage key alone.
pub(crate) struct SnapshotKeys {
    pub(crate) frames: Sealer,
    rows: Sealer,
}

impl SnapshotKeys {
    pub(crate) fn new(storage_key: &[u8; 32]) -> Self {
        Self {
            frames: Sealer::new(&derive(storage_key, "calimero.log.snapshot.v1")),
            rows: Sealer::new(storage_key),
        }
    }

    /// Seal a state row for a snapshot file.
    pub(crate) fn seal_row(
        &self,
        group: GroupId,
        key: &[u8],
        plain: &[u8],
    ) -> eyre::Result<Vec<u8>> {
        self.rows.seal(&aad(TAG_STATE, Some(group), key), plain)
    }

    pub(crate) fn open_row(
        &self,
        group: GroupId,
        key: &[u8],
        sealed: &[u8],
    ) -> eyre::Result<Vec<u8>> {
        self.rows.open(&aad(TAG_STATE, Some(group), key), sealed)
    }
}

/// The node's database, shared by all groups.
/// [`Db::summary`]: sizes are as stored (sealed).
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreSummary {
    pub groups: std::collections::BTreeMap<GroupId, GroupSummary>,
    pub blobs: u64,
    pub blob_bytes: u64,
    pub snapshots: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupSummary {
    pub log_entries: u64,
    pub log_bytes: u64,
    pub state_rows: u64,
    pub state_bytes: u64,
    /// The state rows by their key's first byte (an app group's row tag: `c` its keys,
    /// `j` and `q` idempotency, `e` events, `t` tables), as `[rows, bytes]`.
    pub state_by_tag: std::collections::BTreeMap<String, [u64; 2]>,
    /// The metadata rows' names (vote, applied index, membership, ...).
    pub meta: Vec<String>,
}

pub struct Db {
    pub(crate) db: Rocks,
    /// Seals the rows of a snapshot file, and the format row; stored rows are not.
    sealer: Sealer,
    /// Seals snapshot files (see [`crate::machine`]): every node of the
    /// cluster shares the storage key, so a follower opens what a leader built.
    pub(crate) snapshot_sealer: Sealer,
    pub(crate) hider: hmac::Key,
    /// The tags whose rows lie in the order of their keys ([`crate::records`]).
    pub(crate) ordered_tags: &'static [u8],
    pub(crate) snapshot_dir: PathBuf,
    /// Who reads which snapshot file ([`crate::leases`]).
    pub(crate) leases: crate::leases::Leases,
    /// A place for each snapshot file being sealed for a follower ([`crate::leases::MAX_SEALS`]).
    pub(crate) seals: Arc<tokio::sync::Semaphore>,
    /// What a test says [`Db::free_bytes`] reads.
    #[cfg(test)]
    pub(crate) free: std::sync::Mutex<Option<std::io::Result<u64>>>,
    /// The appends that wait for a sync ([`crate::flush`]).
    flushes: Arc<crate::flush::Flushes>,
    /// Groups whose unsynced writes (the commit index, applied batches) are
    /// dropped, as a crash before they reached the disk would (feature `testing`).
    #[cfg(feature = "testing")]
    pub(crate) losing: std::sync::RwLock<std::collections::HashSet<GroupId>>,
    /// The directory it was opened in, which names it to [`crate::testing`].
    #[cfg(feature = "testing")]
    pub(crate) dir: PathBuf,
    /// RocksDB's write path, as a write waits for it (feature `testing`):
    /// every write holds it shared, and a synced write slowed by
    /// [`crate::testing::slow_synced_writes`] holds it alone for its delay,
    /// as a slow fsync holds RocksDB's write group, which every later write
    /// of the node (synced or not) joins or queues behind.
    #[cfg(feature = "testing")]
    write_path: std::sync::RwLock<()>,
    /// Set when the engine shuts down, so a held apply gives up instead of keeping the store open
    /// (feature `testing`).
    #[cfg(feature = "testing")]
    pub(crate) stopping: std::sync::atomic::AtomicBool,
    /// Last field, so it is set after RocksDB has closed and released its lock.
    pub(crate) closed: Closed,
}

/// Set when dropped; see [`Db::closed`].
pub(crate) struct Closed(pub(crate) Arc<AtomicBool>);

impl Drop for Closed {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Groups whose applies are held back, by the directory their node opened
/// (feature `testing`; see [`crate::testing::hold_apply`]).
#[cfg(feature = "testing")]
pub(crate) static HELD: std::sync::Mutex<Vec<(PathBuf, GroupId)>> =
    std::sync::Mutex::new(Vec::new());

/// Groups whose votes are held back, by the directory their node opened
/// (feature `testing`; see [`crate::testing::hold_votes`]).
#[cfg(feature = "testing")]
pub(crate) static HELD_VOTES: std::sync::Mutex<Vec<(PathBuf, GroupId)>> =
    std::sync::Mutex::new(Vec::new());

/// Groups whose apply is waiting at a hold now, by the directory their node opened
/// (feature `testing`; see [`crate::testing::apply_waiting`]).
#[cfg(feature = "testing")]
pub(crate) static APPLY_WAITING: std::sync::Mutex<Vec<(PathBuf, GroupId)>> =
    std::sync::Mutex::new(Vec::new());

/// Applied batches that fail to commit, as a disk error would: `(dir, group,
/// how many more)` (feature `testing`; see [`crate::testing::fail_applies`]).
#[cfg(feature = "testing")]
pub(crate) static FAILING: std::sync::Mutex<Vec<(PathBuf, GroupId, u32)>> =
    std::sync::Mutex::new(Vec::new());

/// Snapshot builds held at a point, by the directory their node opened
/// (feature `testing`; see [`crate::testing::hold_build`]).
#[cfg(feature = "testing")]
pub(crate) static HELD_BUILDS: std::sync::Mutex<Vec<crate::testing::HeldBuild>> =
    std::sync::Mutex::new(Vec::new());

/// Groups whose next replace fails (see [`crate::testing::fail_replace`]).
#[cfg(feature = "testing")]
pub(crate) static FAILING_REPLACES: std::sync::Mutex<Vec<(PathBuf, GroupId)>> =
    std::sync::Mutex::new(Vec::new());

/// Groups whose state reads fail, by the directory their node opened
/// (feature `testing`; see [`crate::testing::fail_state_reads`]).
#[cfg(feature = "testing")]
pub(crate) static FAILING_READS: std::sync::Mutex<Vec<(PathBuf, GroupId)>> =
    std::sync::Mutex::new(Vec::new());

/// Requests a group's Raft core never answers, by the directory their node opened
/// (feature `testing`; see [`crate::testing::lose_answers`]).
#[cfg(feature = "testing")]
pub(crate) static LOSING: std::sync::Mutex<Vec<(PathBuf, GroupId, crate::testing::Asked)>> =
    std::sync::Mutex::new(Vec::new());

/// Groups whose messages a node refuses, by the directory it opened
/// (feature `testing`; see [`crate::testing::cut_off`]).
#[cfg(feature = "testing")]
pub(crate) static CUT_OFF: std::sync::Mutex<Vec<(PathBuf, GroupId)>> =
    std::sync::Mutex::new(Vec::new());

/// Nodes that go on leading a group they were voted out of, by the directory they opened
/// (feature `testing`; see [`crate::testing::lead_after_removal`]).
#[cfg(feature = "testing")]
pub(crate) static LEADS_AFTER_REMOVAL: std::sync::Mutex<Vec<PathBuf>> =
    std::sync::Mutex::new(Vec::new());

/// Groups whose synced writes take longer, by the directory their node opened
/// (feature `testing`; see [`crate::testing::slow_synced_writes`]).
#[cfg(feature = "testing")]
pub(crate) static SLOW_SYNCS: std::sync::Mutex<Vec<(PathBuf, GroupId, std::time::Duration)>> =
    std::sync::Mutex::new(Vec::new());

/// The slowed synced writes waiting now, by node directory and group, each
/// with its own number (feature `testing`; see
/// [`crate::testing::synced_write_waiting`]).
#[cfg(feature = "testing")]
pub(crate) static SYNCS_WAITING: std::sync::Mutex<Vec<(PathBuf, GroupId, u64)>> =
    std::sync::Mutex::new(Vec::new());

/// The writes queued now behind a slowed synced write holding the write path, by node
/// directory (feature `testing`; see [`crate::testing::writes_queued`]).
#[cfg(feature = "testing")]
pub(crate) static WRITES_QUEUED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// The stores whose [`Db::sync`] fails, by directory (feature `testing`; see
/// [`crate::testing::fail_syncs`]).
#[cfg(feature = "testing")]
pub(crate) static FAILING_SYNCS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// How far each open store's write-ahead log is synced: its directory, the log's newest file
/// and the bytes of it (feature `testing`; see [`crate::testing::lose_unsynced_log`]).
#[cfg(feature = "testing")]
pub(crate) static SYNCED_TO: std::sync::Mutex<Vec<(PathBuf, PathBuf, u64)>> =
    std::sync::Mutex::new(Vec::new());

/// The number the next slowed synced write takes (feature `testing`).
#[cfg(feature = "testing")]
static NEXT_SLOWED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// How long installing a snapshot takes longer, by the directory the node opened (feature
/// `testing`; see [`crate::testing::slow_installs`]).
#[cfg(feature = "testing")]
pub(crate) static INSTALL_DELAYS: std::sync::Mutex<Vec<(PathBuf, std::time::Duration)>> =
    std::sync::Mutex::new(Vec::new());

/// How long closing a store waits first, by the directory it was opened in
/// (feature `testing`; see [`crate::testing::slow_close`]).
#[cfg(feature = "testing")]
pub(crate) static CLOSE_DELAYS: std::sync::Mutex<Vec<(PathBuf, std::time::Duration)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(feature = "testing")]
impl Drop for Db {
    fn drop(&mut self) {
        let delay = CLOSE_DELAYS
            .lock()
            .ok()
            .and_then(|d| d.iter().find(|(dir, _)| *dir == self.dir).map(|(_, t)| *t));
        if let Some(delay) = delay {
            std::thread::sleep(delay);
        }
    }
}

impl Db {
    /// Open (or create) the database under `dir`: the store in `dir/store`,
    /// snapshot files in `dir/snapshots`.
    pub fn open(dir: &Path, key: &[u8; 32]) -> eyre::Result<Arc<Self>> {
        Self::open_with(dir, key, MemoryBudget::default(), &[])
    }

    /// [`Db::open`], with the memory its caches may use and the tags whose rows it keeps in the
    /// order of their keys ([`crate::Config::ordered_tags`]).
    pub fn open_with(
        dir: &Path,
        key: &[u8; 32],
        budget: MemoryBudget,
        ordered_tags: &'static [u8],
    ) -> eyre::Result<Arc<Self>> {
        if ordered_tags.iter().any(|t| [ORDERED, u8::MAX].contains(t)) {
            eyre::bail!("the tags {ORDERED} and {} cannot be kept in order", u8::MAX);
        }
        std::fs::create_dir_all(dir)?;
        let snapshot_dir = dir.join("snapshots");
        std::fs::create_dir_all(&snapshot_dir)?;
        let cache = Cache::new_lru_cache(budget.block_cache_bytes);
        let table = crate::tuning::table_options(&cache);
        let mut options = crate::tuning::column_options(&table)?;
        options.create_if_missing(true);
        options.create_missing_column_families(true);
        options.set_max_open_files(256);
        options.set_max_total_wal_size(budget.max_wal_bytes);
        options.set_db_write_buffer_size(budget.write_buffer_bytes);
        let descriptors = Column::ALL
            .iter()
            .map(|c| {
                let mut column = if matches!(c, Column::State) && !ordered_tags.is_empty() {
                    crate::tuning::column_options(&crate::tuning::ordered_table_options(&cache))?
                } else {
                    crate::tuning::column_options(&table)?
                };
                if matches!(c, Column::Blobs) {
                    // Compaction then moves pointers, not 16 MiB values, and sealed bytes
                    // are not compressed again.
                    column.set_enable_blob_files(true);
                    column.set_min_blob_size(MIN_BLOB_FILE_BYTES);
                    column.set_blob_compression_type(DBCompressionType::None);
                    column.set_enable_blob_gc(true);
                }
                Ok(ColumnFamilyDescriptor::new(c.name(), column))
            })
            .collect::<eyre::Result<Vec<_>>>()?;
        let db = Rocks::open_cf_descriptors(&options, store_path(dir), descriptors)?;
        #[cfg(feature = "testing")]
        if let Ok(mut synced) = SYNCED_TO.lock() {
            synced.retain(|(d, _, _)| d != dir);
        }
        Ok(Arc::new(Self {
            db,
            sealer: Sealer::new(key),
            snapshot_sealer: Sealer::new(&derive(key, "calimero.log.snapshot.v1")),
            hider: hmac::Key::new(
                hmac::HMAC_SHA256,
                &derive(key, crate::machine::HIDDEN_KEYS_LABEL),
            ),
            ordered_tags,
            snapshot_dir,
            leases: crate::leases::Leases::default(),
            seals: Arc::new(tokio::sync::Semaphore::new(crate::leases::MAX_SEALS)),
            #[cfg(test)]
            free: std::sync::Mutex::default(),
            flushes: Arc::default(),
            #[cfg(feature = "testing")]
            losing: std::sync::RwLock::default(),
            #[cfg(feature = "testing")]
            dir: dir.to_owned(),
            #[cfg(feature = "testing")]
            write_path: std::sync::RwLock::default(),
            #[cfg(feature = "testing")]
            stopping: std::sync::atomic::AtomicBool::default(),
            closed: Closed(Arc::default()),
        }))
    }

    /// Whether `group`'s applies are held back on this node (feature `testing`).
    #[cfg(feature = "testing")]
    #[must_use]
    pub(crate) fn apply_held(&self, group: GroupId) -> bool {
        HELD.lock()
            .map(|h| h.iter().any(|(d, g)| *g == group && *d == self.dir))
            .unwrap_or(false)
    }

    /// Wait while `group`'s votes are held back on this node, or until it stops.
    #[cfg(feature = "testing")]
    async fn wait_while_votes_held(&self, group: GroupId) {
        let held = || {
            (HELD_VOTES.lock()).is_ok_and(|h| h.iter().any(|(d, g)| *g == group && *d == self.dir))
        };
        while held() && !self.stopping.load(std::sync::atomic::Ordering::Acquire) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// Wait while `group`'s applies are held back on this node (feature `testing`),
    /// showing in [`crate::testing::apply_waiting`] meanwhile. Returns true when the node
    /// stopped meanwhile: a stopped node's held apply must not outlive it, or it keeps the
    /// store and its lock for the restart that follows.
    #[cfg(feature = "testing")]
    pub(crate) async fn wait_while_apply_held(&self, group: GroupId) -> bool {
        if !self.apply_held(group) {
            return false;
        }
        if let Ok(mut w) = APPLY_WAITING.lock() {
            w.push((self.dir.clone(), group));
        }
        while self.apply_held(group) && !self.stopping.load(Ordering::Acquire) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        if let Ok(mut w) = APPLY_WAITING.lock() {
            if let Some(i) = w.iter().position(|(d, g)| *g == group && *d == self.dir) {
                let _left = w.swap_remove(i);
            }
        }
        self.stopping.load(Ordering::Acquire)
    }

    /// Whether `group`'s next applied batch on this node fails to commit
    /// (feature `testing`): counts one failure down.
    #[cfg(feature = "testing")]
    pub(crate) fn apply_fails(&self, group: GroupId) -> bool {
        let Ok(mut f) = FAILING.lock() else {
            return false;
        };
        let Some(i) = f.iter().position(|(d, g, _)| *g == group && *d == self.dir) else {
            return false;
        };
        f[i].2 -= 1;
        if f[i].2 == 0 {
            let _done = f.remove(i);
        }
        true
    }

    /// Never returns if the answer to `asked` of `group`'s Raft core on this node is to be
    /// lost (feature `testing`).
    #[cfg(feature = "testing")]
    pub(crate) async fn lose(&self, group: GroupId, asked: crate::testing::Asked) {
        let lost = LOSING.lock().is_ok_and(|l| {
            l.iter()
                .any(|(d, g, a)| *g == group && *a == asked && *d == self.dir)
        });
        if lost {
            std::future::pending::<()>().await;
        }
    }

    /// Whether a replace of `group`'s state fails now ([`crate::testing::fail_replace`]).
    #[cfg(feature = "testing")]
    pub(crate) fn replace_fails(&self, group: GroupId) -> bool {
        FAILING_REPLACES.lock().is_ok_and(|mut f| {
            let i = f.iter().position(|(d, g)| *g == group && *d == self.dir);
            i.map(|i| f.remove(i)).is_some()
        })
    }

    /// The free space of the disk that holds the snapshot files.
    pub(crate) fn free_bytes(&self) -> std::io::Result<u64> {
        #[cfg(test)]
        if let Some(said) = self.free.lock().unwrap().take() {
            return said;
        }
        let disk = rustix::fs::statvfs(&self.snapshot_dir)?;
        Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
    }

    /// Wait here while a build of `group` is held at `at` on this node
    /// (feature `testing`; see [`crate::testing::hold_build`]). Blocks the
    /// calling thread, as the build itself does.
    #[cfg(feature = "testing")]
    pub(crate) fn pause_build(&self, group: GroupId, at: crate::testing::BuildPoint) {
        loop {
            let held = HELD_BUILDS
                .lock()
                .map(|mut h| {
                    h.iter_mut()
                        .find(|b| b.group == group && b.at == at && b.dir == self.dir)
                        .map(|b| b.waiting = true)
                        .is_some()
                })
                .unwrap_or(false);
            // With the node's directory gone its test has ended, whose runtime waits for this thread.
            if !held || !self.dir.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// A synced write of `group`: durable when it returns. One slowed by
    /// [`crate::testing::slow_synced_writes`] (feature `testing`) first waits
    /// its delay, or until healed, holding the node's write path as a slow
    /// fsync would, and shows in [`crate::testing::synced_write_waiting`]
    /// meanwhile. Blocks the calling thread.
    fn synced_write(&self, group: GroupId, tx: &Transaction) -> eyre::Result<()> {
        let started = std::time::Instant::now();
        #[cfg(feature = "testing")]
        let written = if self.slowed(&[group]).is_some() {
            let _path = (self.write_path.write()).unwrap_or_else(PoisonError::into_inner);
            self.wait_slowed(&[group]);
            self.write_batch(tx, true)
        } else {
            self.write(tx, true)
        };
        #[cfg(not(feature = "testing"))]
        let written = {
            let _ = group;
            self.write(tx, true)
        };
        crate::timings::SYNCED_WRITE.observe(started.elapsed());
        written
    }

    /// Make every write before it durable: one fsync of the write-ahead log, for appends of
    /// `groups` ([`crate::flush`]) or a restart of one ([`crate::Group`]). One slowed waits as
    /// [`Db::synced_write`] does, but beside the write path: RocksDB takes writes while it syncs.
    /// Blocks the calling thread.
    pub(crate) fn sync(&self, groups: &[GroupId]) -> eyre::Result<()> {
        let started = std::time::Instant::now();
        #[cfg(feature = "testing")]
        let covers = crate::testing::newest_wal(&self.dir);
        #[cfg(feature = "testing")]
        {
            self.wait_slowed(groups);
            let failing = FAILING_SYNCS.lock().is_ok_and(|f| f.contains(&self.dir));
            eyre::ensure!(!failing, "the disk does not sync (testing)");
        }
        #[cfg(not(feature = "testing"))]
        let _ = groups;
        let synced = self.db.flush_wal(true).map_err(Into::into);
        crate::timings::WAL_SYNC.observe(started.elapsed());
        #[cfg(feature = "testing")]
        if synced.is_ok() {
            self.note_synced(covers);
        }
        synced
    }

    /// Wait as long as a test has this node's installs take. Blocks the calling thread.
    #[cfg(feature = "testing")]
    pub(crate) fn wait_installing(&self) {
        let delays = INSTALL_DELAYS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let delay = delays.iter().find(|(d, _)| *d == self.dir).map(|(_, t)| *t);
        drop(delays);
        std::thread::sleep(delay.unwrap_or_default());
    }

    /// Whether a test has this node refuse `group`'s messages.
    #[cfg(feature = "testing")]
    pub(crate) fn cut_off(&self, group: GroupId) -> bool {
        CUT_OFF
            .lock()
            .is_ok_and(|c| c.iter().any(|(d, g)| *g == group && *d == self.dir))
    }

    /// When a leader voted out of its group steps down here.
    #[cfg(feature = "testing")]
    pub(crate) fn removed_leader_step_down(&self) -> openraft::StepDownPolicy {
        let leads = LEADS_AFTER_REMOVAL
            .lock()
            .is_ok_and(|l| l.contains(&self.dir));
        if leads {
            return openraft::StepDownPolicy::Never;
        }
        openraft::Config::default().removed_leader_step_down
    }

    /// Note that a sync covered the write-ahead log's newest file this far (feature `testing`).
    #[cfg(feature = "testing")]
    fn note_synced(&self, covers: Option<(PathBuf, u64)>) {
        // After a crash (`Engine::lose_unsynced_writes`) nothing reaches the disk any more.
        let crashed = self.losing.read().map(|l| !l.is_empty()).unwrap_or(false);
        let (Some((file, bytes)), Ok(mut synced), false) = (covers, SYNCED_TO.lock(), crashed)
        else {
            return;
        };
        match synced.iter_mut().find(|(d, _, _)| *d == self.dir) {
            Some(s) if (&s.1, s.2) < (&file, bytes) => (s.1, s.2) = (file, bytes),
            Some(_) => {}
            None => synced.push((self.dir.clone(), file, bytes)),
        }
    }

    /// The first of `groups` whose syncs are slowed, and by how much (feature `testing`).
    #[cfg(feature = "testing")]
    fn slowed(&self, groups: &[GroupId]) -> Option<(GroupId, std::time::Duration)> {
        let slow = SLOW_SYNCS.lock().ok()?;
        slow.iter()
            .find(|(d, g, _)| groups.contains(g) && *d == self.dir)
            .map(|(_, g, delay)| (*g, *delay))
    }

    /// Wait as long as [`crate::testing::slow_synced_writes`] slows a sync of `groups`, or until
    /// healed (feature `testing`).
    #[cfg(feature = "testing")]
    fn wait_slowed(&self, groups: &[GroupId]) {
        let Some((group, delay)) = self.slowed(groups) else {
            return;
        };
        let started = std::time::Instant::now();
        let n = NEXT_SLOWED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Ok(mut w) = SYNCS_WAITING.lock() {
            w.push((self.dir.clone(), group, n));
        }
        while self.slowed(groups).is_some() {
            let left = delay.saturating_sub(started.elapsed());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(std::time::Duration::from_millis(1)));
        }
        if let Ok(mut w) = SYNCS_WAITING.lock() {
            w.retain(|(_, _, m)| *m != n);
        }
    }

    /// Take RocksDB's write path for a write (feature `testing`): shared, so it
    /// waits only while a slowed synced write holds it, and shows in
    /// [`crate::testing::writes_queued`] meanwhile.
    #[cfg(feature = "testing")]
    fn join_write_path(&self) -> std::sync::RwLockReadGuard<'_, ()> {
        if let Ok(path) = self.write_path.try_read() {
            return path;
        }
        if let Ok(mut q) = WRITES_QUEUED.lock() {
            q.push(self.dir.clone());
        }
        let path = self
            .write_path
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if let Ok(mut q) = WRITES_QUEUED.lock() {
            if let Some(i) = q.iter().position(|d| *d == self.dir) {
                let _left = q.swap_remove(i);
            }
        }
        path
    }

    /// Whether `group`'s unsynced writes are being dropped (feature `testing`).
    #[must_use]
    pub(crate) fn losing_unsynced(&self, group: GroupId) -> bool {
        #[cfg(feature = "testing")]
        {
            self.losing
                .read()
                .map(|l| l.contains(&group))
                .unwrap_or(false)
        }
        #[cfg(not(feature = "testing"))]
        {
            let _ = group;
            false
        }
    }

    /// What the database holds in memory now: its block cache, memtables and table
    /// readers, from RocksDB's properties (0 for one it does not answer).
    #[must_use]
    pub fn memory(&self) -> DbMemory {
        // Of any column of ours, which share one cache: the database's default column has another.
        let cache = |p: &str| -> u64 {
            let state = self.cf(Column::State).ok();
            let value = state.and_then(|cf| self.db.property_int_value_cf(&cf, p).ok().flatten());
            value.unwrap_or(0)
        };
        let per_column = |p: &str| -> u64 {
            Column::ALL
                .iter()
                .filter_map(|c| self.cf(*c).ok())
                .filter_map(|cf| self.db.property_int_value_cf(&cf, p).ok().flatten())
                .sum()
        };
        DbMemory {
            block_cache_bytes: cache("rocksdb.block-cache-usage"),
            block_cache_pinned_bytes: cache("rocksdb.block-cache-pinned-usage"),
            memtable_bytes: per_column("rocksdb.cur-size-all-mem-tables"),
            table_readers_bytes: per_column("rocksdb.estimate-table-readers-mem"),
            wal_bytes: self.wal_bytes(),
        }
    }

    /// RocksDB has no property for the WAL's size, so sum its `.log` files.
    fn wal_bytes(&self) -> u64 {
        std::fs::read_dir(self.db.path())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "log"))
            .filter_map(|e| e.metadata().ok())
            .map(|m| m.len())
            .sum()
    }

    /// The disk `group`'s rows take in the log, meta and state columns, from the
    /// table files alone: rows still in a memtable count once flushed.
    #[must_use]
    pub fn group_disk_bytes(&self, group: GroupId) -> u64 {
        let (lo, hi) = (group_prefix(group), group_end(group));
        [Column::Log, Column::Meta, Column::State]
            .into_iter()
            .filter_map(|c| self.cf(c).ok())
            .flat_map(|cf| {
                self.db
                    .get_approximate_sizes_cf(&cf, &[Range::new(&lo, &hi)])
            })
            .sum()
    }

    pub(crate) fn cf(&self, col: Column) -> eyre::Result<Arc<BoundColumnFamily<'_>>> {
        self.db
            .cf_handle(col.name())
            .ok_or_else(|| eyre::eyre!("missing column family {}", col.name()))
    }

    fn raw_get(&self, col: Column, key: &[u8]) -> eyre::Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .get_pinned_cf(&self.cf(col)?, key)?
            .map(|v| v.to_vec()))
    }

    fn write(&self, tx: &Transaction, synced: bool) -> eyre::Result<()> {
        #[cfg(feature = "testing")]
        let _path = self.join_write_path();
        self.write_batch(tx, synced)
    }

    fn write_batch(&self, tx: &Transaction, synced: bool) -> eyre::Result<()> {
        let mut batch = WriteBatch::default();
        for (col, lo, hi) in &tx.ranges {
            batch.delete_range_cf(&self.cf(*col)?, lo, hi);
        }
        for (col, key, value) in &tx.ops {
            let cf = self.cf(*col)?;
            match value {
                Some(v) => batch.put_cf(&cf, key, v),
                None => batch.delete_cf(&cf, key),
            }
        }
        let mut opts = WriteOptions::default();
        // RocksDB syncs concurrent writers' batches with one WAL sync.
        opts.set_sync(synced);
        self.db.write_opt(batch, &opts)?;
        #[cfg(feature = "testing")]
        if synced {
            self.note_synced(crate::testing::newest_wal(&self.dir));
        }
        Ok(())
    }

    fn delete_range(&self, col: Column, lo: &[u8], hi: &[u8]) -> eyre::Result<()> {
        self.delete_ranges(&[(col, lo, hi)])
    }

    /// Delete every range of `ranges` in one batch: all of them or none.
    fn delete_ranges(&self, ranges: &[(Column, &[u8], &[u8])]) -> eyre::Result<()> {
        let tx = Transaction {
            ranges: ranges
                .iter()
                .map(|(col, lo, hi)| (*col, lo.to_vec(), hi.to_vec()))
                .collect(),
            ..Transaction::default()
        };
        self.write(&tx, false)
    }

    /// A node row ([`NODE_ROWS`]): sealed, as every one is (see [`Db::stage_meta`]).
    pub(crate) fn put_sealed_meta<T: Serialize>(&self, name: &str, value: &T) -> eyre::Result<()> {
        self.put_meta(NODE_ROWS, name, value)
    }

    /// A node row written by [`Db::put_sealed_meta`]; an error when it does not open
    /// (the store was sealed under another key, or is damaged).
    pub(crate) fn get_sealed_meta<T: DeserializeOwned>(
        &self,
        name: &str,
    ) -> eyre::Result<Option<T>> {
        self.get_meta(NODE_ROWS, name)
    }

    /// Whether node row `name` exists, without opening it.
    pub(crate) fn has_sealed_meta(&self, name: &str) -> eyre::Result<bool> {
        Ok(self
            .raw_get(Column::Meta, &meta_key(NODE_ROWS, name))?
            .is_some())
    }

    /// Stage `value` as group metadata `name`.
    pub(crate) fn stage_meta<T: Serialize>(
        &self,
        tx: &mut Transaction,
        group: GroupId,
        name: &str,
        value: &T,
    ) -> eyre::Result<()> {
        let key = meta_key(group, name);
        let plain = calimero_cbor::to_vec(value)?;
        // The node's own rows (its format, its rollback counter) stay sealed: they open
        // only under its key, which is how a store opened under another key is refused.
        let value = if group == NODE_ROWS {
            self.sealer.seal(&aad(TAG_META, None, &key), &plain)?
        } else {
            plain
        };
        tx.raw_put(Column::Meta, key, value);
        Ok(())
    }

    /// Stage the removal of group metadata `name`.
    pub(crate) fn stage_drop_meta(&self, tx: &mut Transaction, group: GroupId, name: &str) {
        tx.raw_delete(Column::Meta, meta_key(group, name));
    }

    /// Write group metadata `name`, synced (votes must survive power loss).
    pub fn put_meta<T: Serialize>(
        &self,
        group: GroupId,
        name: &str,
        value: &T,
    ) -> eyre::Result<()> {
        let mut tx = Transaction::default();
        self.stage_meta(&mut tx, group, name, value)?;
        self.synced_write(group, &tx)
    }

    /// Remove group metadata `name`, synced; nothing if there is none.
    pub(crate) fn delete_meta(&self, group: GroupId, name: &str) -> eyre::Result<()> {
        let mut tx = Transaction::default();
        self.stage_drop_meta(&mut tx, group, name);
        self.synced_write(group, &tx)
    }

    pub fn get_meta<T: DeserializeOwned>(
        &self,
        group: GroupId,
        name: &str,
    ) -> eyre::Result<Option<T>> {
        let key = meta_key(group, name);
        let Some(stored) = self.raw_get(Column::Meta, &key)? else {
            return Ok(None);
        };
        let plain = if group == NODE_ROWS {
            self.sealer.open(&aad(TAG_META, None, &key), &stored)?
        } else {
            stored
        };
        Ok(Some(calimero_cbor::from_slice(&plain)?))
    }

    /// Store a blob (content kept outside every log, e.g. a WASM bundle).
    pub fn put_blob(&self, name: &str, bytes: &[u8]) -> eyre::Result<()> {
        let mut tx = Transaction::default();
        tx.raw_put(Column::Blobs, name.as_bytes().to_vec(), bytes.to_vec());
        self.write(&tx, true)
    }

    /// Store a file segment under `seg.<hash>` and, in the same batch, its empty index row
    /// `seg/<hash>` in `meta`, so segments can be listed without reading a byte of them.
    pub fn put_segment(&self, hash: &str, bytes: &[u8]) -> eyre::Result<()> {
        let mut tx = Transaction::default();
        tx.raw_put(
            Column::Blobs,
            format!("{SEGMENT_BLOB}{hash}").into_bytes(),
            bytes.to_vec(),
        );
        tx.raw_put(Column::Meta, segment_index_key(hash), Vec::new());
        self.write(&tx, true)
    }

    /// Whether a segment is stored, from its index row alone.
    pub fn has_segment(&self, hash: &str) -> eyre::Result<bool> {
        Ok(self
            .raw_get(Column::Meta, &segment_index_key(hash))?
            .is_some())
    }

    /// Delete a segment and its index row; nothing if there is none.
    pub fn delete_segment(&self, hash: &str) -> eyre::Result<()> {
        let mut tx = Transaction::default();
        tx.raw_delete(Column::Blobs, format!("{SEGMENT_BLOB}{hash}").into_bytes());
        tx.raw_delete(Column::Meta, segment_index_key(hash));
        self.write(&tx, true)
    }

    /// Read a segment stored with [`Db::put_segment`].
    pub fn get_segment(&self, hash: &str) -> eyre::Result<Option<Vec<u8>>> {
        self.get_blob(&format!("{SEGMENT_BLOB}{hash}"))
    }

    /// The hash of every segment stored here, from the index rows alone.
    pub fn list_segments(&self) -> eyre::Result<Vec<String>> {
        let mut out = Vec::new();
        self.scan(Column::Meta, SEGMENT_INDEX, |k, _| {
            let Some(hash) = k.strip_prefix(SEGMENT_INDEX) else {
                return Ok(false);
            };
            out.push(String::from_utf8_lossy(hash).into_owned());
            Ok(true)
        })?;
        Ok(out)
    }

    /// Delete a blob stored with [`Db::put_blob`]; nothing if there is none.
    pub fn delete_blob(&self, name: &str) -> eyre::Result<()> {
        let mut tx = Transaction::default();
        tx.raw_delete(Column::Blobs, name.as_bytes().to_vec());
        self.write(&tx, true)
    }

    /// Read a blob stored with [`Db::put_blob`].
    pub fn get_blob(&self, name: &str) -> eyre::Result<Option<Vec<u8>>> {
        self.raw_get(Column::Blobs, name.as_bytes())
    }

    /// The bytes of `group`'s log entries in `indexes`, as stored; `None` once more than
    /// [`CUT_READ_BYTES`] of them are read.
    fn log_range_bytes(
        &self,
        group: GroupId,
        indexes: std::ops::RangeInclusive<u64>,
    ) -> eyre::Result<Option<u64>> {
        let (mut bytes, end) = (0, log_key(group, *indexes.end()));
        self.scan(Column::Log, &log_key(group, *indexes.start()), |k, v| {
            let within = k <= end.as_slice();
            if within {
                bytes += v.len() as u64;
            }
            Ok(within && bytes <= CUT_READ_BYTES)
        })?;
        Ok((bytes <= CUT_READ_BYTES).then_some(bytes))
    }

    /// The row a size is kept in; one that does not decode counts as missing.
    pub(crate) fn size_row<T: DeserializeOwned>(
        &self,
        group: GroupId,
        name: &str,
    ) -> eyre::Result<Option<T>> {
        let stored = self.raw_get(Column::Meta, &meta_key(group, name))?;
        Ok(stored.and_then(|row| calimero_cbor::from_slice(&row).ok()))
    }

    /// The bytes of `group`'s state rows (keys and values, as stored), without reading them;
    /// `None` while they are being counted, as after an upgrade from a release that does not.
    pub fn state_bytes(&self, group: GroupId) -> eyre::Result<Option<u64>> {
        Ok(self
            .size_row::<StateBytesAt>(group, STATE_BYTES_META)?
            .map(|at| at.bytes))
    }

    /// The bytes of `group`'s log entries as stored, as [`Db::state_bytes`] answers them.
    pub fn log_bytes(&self, group: GroupId) -> eyre::Result<Option<u64>> {
        Ok(self
            .size_row::<LogBytesAt>(group, LOG_BYTES_META)?
            .map(|at| at.bytes))
    }

    /// The entries `lo..=hi_incl` that fit in `max_bytes` as stored, and the first one always.
    fn range(
        &self,
        group: GroupId,
        lo: u64,
        hi_incl: u64,
        max_bytes: usize,
    ) -> eyre::Result<Vec<Entry>> {
        let mut out = Vec::new();
        let mut bytes = 0_usize;
        let end = log_key(group, hi_incl);
        self.scan(Column::Log, &log_key(group, lo), |k, v| {
            if k > end.as_slice() {
                return Ok(false);
            }
            bytes = bytes.saturating_add(v.len());
            if bytes > max_bytes && !out.is_empty() {
                return Ok(false);
            }
            out.push(calimero_cbor::from_slice(v)?);
            Ok(true)
        })?;
        Ok(out)
    }

    /// See [`crate::Engine::applied_entries`].
    pub(crate) fn applied_entries(
        &self,
        group: GroupId,
        after: Option<u64>,
        max_bytes: usize,
    ) -> eyre::Result<LogRead> {
        self.applied_entries_with(group, after, max_bytes, &|| {})
    }

    /// [`Self::applied_entries`], with `between` run between any two of its reads.
    fn applied_entries_with(
        &self,
        group: GroupId,
        after: Option<u64>,
        max_bytes: usize,
        between: &dyn Fn(),
    ) -> eyre::Result<LogRead> {
        let first = after.map_or(0, |at| at.saturating_add(1));
        let Some(applied) = crate::machine::last_applied(self, group)? else {
            return Ok(LogRead::Behind);
        };
        between();
        let entries = if applied.index >= first {
            // Under a snapshot just installed may lie entries never applied: the log is the applied
            // one only if it holds the last applied entry.
            let last = self.range(group, applied.index, applied.index, 0)?;
            between();
            let entries = self.range(group, first, applied.index, max_bytes)?;
            between();
            let whole = (entries.iter().zip(first..)).all(|(e, at)| e.log_id.index == at);
            if entries.is_empty() || !whole || last.iter().all(|e| e.log_id != applied) {
                return Ok(LogRead::Cut);
            }
            entries
        } else if after == Some(applied.index) {
            Vec::new()
        } else {
            return Ok(LogRead::Behind);
        };
        // Asked last, the generation first: a state put in place since did not come from them.
        let generation = load_generation(self, group)?;
        between();
        let from = self.get_meta::<Installed>(group, INSTALLED_META)?;
        let from = from.filter(|from| from.generation == generation);
        if from.is_none_or(|from| from.index > after.unwrap_or(0)) {
            return Ok(LogRead::Cut);
        }
        let applied = applied.index;
        Ok(LogRead::Entries { entries, applied })
    }

    fn last(&self, group: GroupId) -> eyre::Result<Option<Entry>> {
        let mut it = self.db.raw_iterator_cf(&self.cf(Column::Log)?);
        // The largest key below the next group's first: this group's last entry.
        it.seek_for_prev(group_end(group));
        while it.valid() {
            let Some(k) = it.key() else { break };
            if !k.starts_with(&group_prefix(group)) {
                if k >= group_end(group).as_slice() {
                    it.prev();
                    continue;
                }
                return Ok(None);
            }
            let v = it.value().unwrap_or_default();
            return Ok(Some(calimero_cbor::from_slice(v)?));
        }
        it.status()?;
        Ok(None)
    }

    /// Visit the rows of `col` from `from` on, in key order, until `f` answers
    /// `false` or the column ends.
    pub(crate) fn scan(
        &self,
        col: Column,
        from: &[u8],
        mut f: impl FnMut(&[u8], &[u8]) -> eyre::Result<bool>,
    ) -> eyre::Result<()> {
        let mut it = self.db.raw_iterator_cf(&self.cf(col)?);
        it.seek(from);
        while it.valid() {
            let (Some(k), Some(v)) = (it.key(), it.value()) else {
                break;
            };
            if !f(k, v)? {
                return Ok(());
            }
            it.next();
        }
        it.status()?;
        Ok(())
    }

    /// What the store holds, from the raw keys alone (no row is opened):
    /// per group, its log entries, state rows and metadata names, and the
    /// blobs.
    pub fn summary(&self) -> eyre::Result<StoreSummary> {
        let mut out = StoreSummary::default();
        let group_of = |k: &[u8]| -> Option<GroupId> {
            Some(GroupId::from_be_bytes(k.get(..8)?.try_into().ok()?))
        };
        self.scan(Column::Log, &[], |k, v| {
            if let Some(g) = group_of(k) {
                let e = out.groups.entry(g).or_default();
                e.log_entries += 1;
                e.log_bytes += v.len() as u64;
            }
            Ok(true)
        })?;
        self.scan(Column::State, &[], |k, v| {
            if let Some(g) = group_of(k) {
                let e = out.groups.entry(g).or_default();
                e.state_rows += 1;
                // Past the group and its generation.
                let row = k.get(12..).unwrap_or_default();
                let bytes = portable_bytes(row, v);
                e.state_bytes += bytes;
                let tag = split_ordered(row).map(|(tag, _)| tag);
                let tag = tag.or_else(|| row.first().copied());
                let tag = tag.map_or_else(String::new, tag_name);
                let t = e.state_by_tag.entry(tag).or_default();
                t[0] += 1;
                t[1] += bytes;
            }
            Ok(true)
        })?;
        self.scan(Column::Meta, &[], |k, _| {
            if k.starts_with(SEGMENT_INDEX) {
                return Ok(true);
            }
            if let Some(g) = group_of(k) {
                let name = String::from_utf8_lossy(&k[8..]).into_owned();
                out.groups.entry(g).or_default().meta.push(name);
            }
            Ok(true)
        })?;
        self.scan(Column::Blobs, &[], |_, v| {
            out.blobs += 1;
            out.blob_bytes += v.len() as u64;
            Ok(true)
        })?;
        for entry in std::fs::read_dir(&self.snapshot_dir)?.flatten() {
            out.snapshots
                .push(entry.file_name().to_string_lossy().into_owned());
        }
        out.snapshots.sort();
        Ok(out)
    }

    /// Move every column's rows from memory to table files.
    #[cfg(test)]
    pub(crate) fn flush(&self) {
        for col in Column::ALL {
            self.db.flush_cf(&self.cf(col).unwrap()).unwrap();
        }
    }

    /// Whether the store holds no row in any column (new, or created and never written).
    pub(crate) fn is_empty(&self) -> eyre::Result<bool> {
        for col in Column::ALL {
            let mut it = self.db.raw_iterator_cf(&self.cf(col)?);
            it.seek_to_first();
            if it.valid() {
                return Ok(false);
            }
            it.status()?;
        }
        Ok(true)
    }

    /// [`Db::scan`] over a consistent point-in-time view of the column, whose rows push none
    /// out of the block cache.
    pub(crate) fn scan_uncached(
        &self,
        col: Column,
        from: &[u8],
        mut f: impl FnMut(&[u8], &[u8]) -> eyre::Result<bool>,
    ) -> eyre::Result<()> {
        let mut opts = ReadOptions::default();
        opts.fill_cache(false);
        let snapshot = self.db.snapshot();
        opts.set_snapshot(&snapshot);
        let mut it = self.db.raw_iterator_cf_opt(&self.cf(col)?, opts);
        it.seek(from);
        while it.valid() {
            let (Some(k), Some(v)) = (it.key(), it.value()) else {
                break;
            };
            if !f(k, v)? {
                return Ok(());
            }
            it.next();
        }
        it.status()?;
        Ok(())
    }

    /// Fails for a group whose reads a test makes fail.
    #[cfg_attr(not(feature = "testing"), allow(clippy::unused_self))]
    pub(crate) fn readable(
        &self,
        #[cfg_attr(not(feature = "testing"), allow(unused_variables))] group: GroupId,
    ) -> eyre::Result<()> {
        #[cfg(feature = "testing")]
        if FAILING_READS
            .lock()
            .is_ok_and(|f| f.iter().any(|(d, g)| *g == group && *d == self.dir))
        {
            eyre::bail!("state read failed (injected by a test)");
        }
        Ok(())
    }

    /// One row of a group's state, opened.
    pub(crate) fn get_state(
        &self,
        group: GroupId,
        generation: u32,
        key: &[u8],
    ) -> eyre::Result<Option<Vec<u8>>> {
        self.readable(group)?;
        self.raw_get(Column::State, &state_key(group, generation, key))
    }

    /// Stage a state row (`None` deletes it).
    pub(crate) fn stage_state(
        &self,
        tx: &mut Transaction,
        group: GroupId,
        generation: u32,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> eyre::Result<()> {
        let full = state_key(group, generation, key);
        match value {
            Some(v) => {
                tx.raw_put(Column::State, full, v.to_vec());
                Ok(())
            }
            None => {
                tx.raw_delete(Column::State, full);
                Ok(())
            }
        }
    }

    /// Seal a state row of `group` for a snapshot file, bound to its group and
    /// machine key (the shape every release's snapshot carries).
    pub(crate) fn seal_state(
        &self,
        group: GroupId,
        key: &[u8],
        plain: &[u8],
    ) -> eyre::Result<Vec<u8>> {
        self.sealer.seal(&aad(TAG_STATE, Some(group), key), plain)
    }

    /// Visit a group generation's state rows from `from` (a machine key) on:
    /// `(machine key, opened value)`.
    pub(crate) fn scan_state(
        &self,
        group: GroupId,
        generation: u32,
        from: &[u8],
        mut f: impl FnMut(&[u8], &[u8]) -> eyre::Result<bool>,
    ) -> eyre::Result<()> {
        let prefix = state_prefix(group, generation);
        self.scan(
            Column::State,
            &state_key(group, generation, from),
            |k, v| {
                let Some(key) = k.strip_prefix(prefix.as_slice()) else {
                    return Ok(false);
                };
                f(key, v)
            },
        )
    }

    /// Open a sealed state row of `group` (a snapshot's).
    pub(crate) fn open_state(
        &self,
        group: GroupId,
        key: &[u8],
        sealed: &[u8],
    ) -> eyre::Result<Vec<u8>> {
        self.sealer.open(&aad(TAG_STATE, Some(group), key), sealed)
    }

    /// Delete group metadata `name`.
    pub(crate) fn drop_meta(&self, group: GroupId, name: &str) -> eyre::Result<()> {
        let mut tx = Transaction::default();
        tx.raw_delete(Column::Meta, meta_key(group, name));
        self.write(&tx, true)
    }

    /// Delete every row of one generation of a group's state.
    pub(crate) fn drop_generation(&self, group: GroupId, generation: u32) -> eyre::Result<()> {
        let hi = match generation.checked_add(1) {
            Some(g) => state_prefix(group, g),
            None => group_end(group),
        };
        self.delete_range(Column::State, &state_prefix(group, generation), &hi)
    }

    /// Delete every generation of a group's state but `keep`.
    pub(crate) fn drop_other_generations(&self, group: GroupId, keep: u32) -> eyre::Result<()> {
        self.delete_range(
            Column::State,
            &group_prefix(group),
            &state_prefix(group, keep),
        )?;
        if let Some(next) = keep.checked_add(1) {
            self.delete_range(Column::State, &state_prefix(group, next), &group_end(group))?;
        }
        Ok(())
    }

    /// Write a staged batch atomically.
    pub(crate) fn commit(&self, tx: &Transaction, synced: bool) -> eyre::Result<()> {
        if tx.is_empty() {
            return Ok(());
        }
        self.write(tx, synced)
    }

    /// Remember, synced and past [`Self::drop_group`], that this node left `group`.
    pub(crate) fn mark_left(&self, group: GroupId) -> eyre::Result<()> {
        self.put_sealed_meta(&left_row(group), &true)
    }

    pub(crate) fn has_left(&self, group: GroupId) -> eyre::Result<bool> {
        self.has_sealed_meta(&left_row(group))
    }

    /// The groups with rows on this disk, one seek each.
    pub(crate) fn groups(&self) -> eyre::Result<BTreeSet<GroupId>> {
        let mut found = BTreeSet::new();
        let mut it = self.db.raw_iterator_cf(&self.cf(Column::Meta)?);
        it.seek_to_first();
        while let Some(prefix) = it.key().and_then(|k| k.first_chunk::<8>()) {
            let group = GroupId::from_be_bytes(*prefix);
            if group != NODE_ROWS && !prefix.starts_with(SEGMENT_INDEX) {
                let _new = found.insert(group);
            }
            it.seek(group_end(group));
        }
        it.status()?;
        Ok(found)
    }

    /// Delete everything of a group (used when a group is removed from this node).
    pub fn drop_group(&self, group: GroupId) -> eyre::Result<()> {
        let lo = group_prefix(group);
        let hi = group_end(group);
        // One batch: a crash keeps the whole group or none of it.
        self.delete_ranges(&[
            (Column::Log, lo.as_slice(), hi.as_slice()),
            (Column::Meta, lo.as_slice(), hi.as_slice()),
            (Column::State, lo.as_slice(), hi.as_slice()),
        ])?;
        let prefix = format!("g{group}-");
        for entry in std::fs::read_dir(&self.snapshot_dir)?.filter_map(Result::ok) {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                self.leases.retire(&entry.path());
            }
        }
        Ok(())
    }
}

/// What the storage benches read off a store they write to directly.
#[cfg(feature = "testing")]
impl Db {
    /// `group`'s state at generation 0, for a store no engine runs on.
    #[must_use]
    pub fn bench_state(self: &Arc<Self>, group: GroupId) -> GroupState {
        GroupState::new(Arc::clone(self), group, 0)
    }

    /// Flush the memtables and wait for the background compactions the flush set off.
    pub fn bench_settle(&self) -> eyre::Result<()> {
        let mut wait = rocksdb::WaitForCompactOptions::default();
        wait.set_flush(true);
        Ok(self.db.wait_for_compact(&wait)?)
    }

    /// Rewrite every level of the `state` column into the bottommost one.
    pub fn bench_compact_state(&self) -> eyre::Result<()> {
        let mut opts = rocksdb::CompactOptions::default();
        opts.set_bottommost_level_compaction(rocksdb::BottommostLevelCompaction::Force);
        self.db.compact_range_cf_opt(
            &self.cf(Column::State)?,
            None::<&[u8]>,
            None::<&[u8]>,
            &opts,
        );
        Ok(())
    }

    /// The `state` column's SST bytes by LSM level.
    pub fn bench_state_levels(&self) -> eyre::Result<BTreeMap<i32, u64>> {
        let mut levels = BTreeMap::new();
        for f in self.db.live_files()? {
            if f.column_family_name == Column::State.name() {
                *levels.entry(f.level).or_default() += f.size as u64;
            }
        }
        Ok(levels)
    }
}

/// A group's state, read through the database.
///
/// Cheap to clone; every clone reads the generation the group is on now, so a
/// snapshot install is seen by all at once.
#[derive(Clone)]
pub struct GroupState {
    pub(crate) db: Arc<Db>,
    pub(crate) group: GroupId,
    pub(crate) generation: Arc<AtomicU32>,
    pub(crate) flags: Arc<GroupFlags>,
    /// The rows a speculative copy of the machine wrote ahead of the log (a pipelined
    /// proposal's, [`crate::Group::propose_pipelined`]), read before the database. `None`
    /// for the group's own state.
    pub(crate) overlay: Option<Arc<Overlay>>,
}

/// The node's futures hold about twenty of them by value, and a debug build's request handlers
/// come close to a worker's 2 MiB stack.
const _: () = assert!(std::mem::size_of::<GroupState>() <= 40);

/// The locks and flags every copy of a group's [`GroupState`] shares.
#[derive(Default)]
pub(crate) struct GroupFlags {
    /// Held while the snapshot a group serves is recorded, and while an
    /// install or a replace switches the generation and records (or drops)
    /// it: see [`GroupState::lock_snapshot_record`].
    pub(crate) snapshot_record: Mutex<()>,
    /// Held while a snapshot file of the group is written, so whoever else needs one waits for
    /// it instead of writing its own.
    pub(crate) sealing: Arc<tokio::sync::Mutex<()>>,
    pub(crate) seal_retry: crate::leases::SealRetry,
    /// Wakes the seals that wait their turn: the group has a new file.
    pub(crate) file_recorded: tokio::sync::Notify,
    /// Another node leads the group: this one keeps no snapshot file at rest.
    pub(crate) led_elsewhere: AtomicBool,
    /// The index of the snapshot openraft last heard of: it cuts the log no further.
    pub(crate) reported: AtomicU64,
    /// A follower is sent no file that covers less, while one can be sealed.
    pub(crate) fresh_from: crate::leases::FreshFrom,
    /// Set (under the snapshot-record lock and the applied-state write lock)
    /// when the engine removes the group: a snapshot build still running then
    /// writes and records nothing more for it.
    pub(crate) removed: AtomicBool,
    /// Since when this node has known no leader of the group ([`crate::Group::leaderless_for`]).
    pub(crate) leaderless: Mutex<Option<tokio::time::Instant>>,
    /// How many ordered rows the applied state holds ([`crate::records`]).
    records: Mutex<Count>,
    /// Asks the group's supervisor to count a size that is not known ([`crate::sizes`]).
    pub(crate) recount: tokio::sync::Notify,
    /// Holds an install up before it takes the state's place (`Group::hold_switch`).
    #[cfg(feature = "testing")]
    pub(crate) switch: Mutex<()>,
    /// Set while memory does not hold the disk's state: [`GroupState::begin_install`].
    pub(crate) installing: AtomicBool,
}

impl GroupFlags {
    pub(crate) fn records(&self) -> Count {
        *self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set_records(&self, count: Count) {
        *self.records.lock().unwrap_or_else(PoisonError::into_inner) = count;
    }

    /// How long the group has had no leader here, now that it has one or not (`led`).
    pub(crate) fn leaderless_for(&self, led: bool) -> std::time::Duration {
        let mut since = (self.leaderless.lock()).unwrap_or_else(PoisonError::into_inner);
        if led {
            *since = None;
            return std::time::Duration::ZERO;
        }
        since
            .get_or_insert_with(tokio::time::Instant::now)
            .elapsed()
    }

    pub(crate) fn count_leaderless_anew(&self) {
        *(self.leaderless.lock()).unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Rows written ahead of the log, by key: `None` deletes. A persistent map, so a copy that
/// reads it, or one that adds an entry's rows, costs O(1) and shares the rest.
pub type Overlay = imbl::OrdMap<Vec<u8>, Option<Vec<u8>>>;

/// The rows one batch wrote, by key: `None` deletes.
pub(crate) type Staged = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

impl GroupState {
    pub(crate) fn new(db: Arc<Db>, group: GroupId, generation: u32) -> Self {
        Self {
            db,
            group,
            generation: Arc::new(AtomicU32::new(generation)),
            flags: Arc::default(),
            overlay: None,
        }
    }

    /// Says that the applied state is being read from the disk ([`crate::Group::installing`]),
    /// until [`Self::end_install`]: never called after a read that failed half way.
    pub(crate) fn begin_install(&self) {
        self.flags.installing.store(true, Ordering::Release);
    }

    pub(crate) fn end_install(&self) {
        self.flags.installing.store(false, Ordering::Release);
    }

    /// This state with `overlay`'s rows over it: what a speculative copy of the machine reads.
    #[must_use]
    pub(crate) fn with_overlay(&self, overlay: Arc<Overlay>) -> Self {
        Self {
            overlay: Some(overlay),
            ..self.clone()
        }
    }

    /// One row: the overlay's if it holds the key, else the database's.
    fn read(&self, key: &[u8]) -> eyre::Result<Option<Vec<u8>>> {
        if let Some(v) = self.overlay.as_ref().and_then(|o| o.get(key)) {
            return Ok(v.clone());
        }
        self.db.get_state(self.group, self.generation(), key)
    }

    #[must_use]
    pub const fn group(&self) -> GroupId {
        self.group
    }

    /// Hold off every other change to the snapshot this group serves, and
    /// every generation switch (an install, a replace), while the guard
    /// lives. Taken before the group's applied-state lock, never while it is
    /// held, so the two cannot deadlock. It guards no data, so a holder that
    /// panicked leaves nothing torn: a poisoned lock is taken all the same.
    pub(crate) fn lock_snapshot_record(&self) -> MutexGuard<'_, ()> {
        self.flags
            .snapshot_record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    /// One row, or the storage fault that kept it from being read. Anything
    /// that decides state (a machine's `restore`) reads with this, never
    /// [`GroupState::get`].
    pub fn try_get(&self, key: &[u8]) -> eyre::Result<Option<Vec<u8>>> {
        self.read(key)
    }

    /// One row, for a reader that only answers (a view, a route). A storage
    /// fault reads as absent and is logged; nothing applied may read this way
    /// (an apply reads through its [`StateTx`], which fails the batch instead).
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        match self.read(key) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(group = self.group, error = %e, "state read failed");
                None
            }
        }
    }

    /// The row a hidden key stands for (see [`hide`]).
    #[must_use]
    pub fn get_hidden(&self, tag: u8, key: &[u8]) -> Option<Vec<u8>> {
        if self.orders(tag) {
            return self.get(&ordered_key(tag, key));
        }
        let raw = self.get(&hide(&self.db.hider, self.group, tag, key))?;
        let (k, v) = unwrap_hidden(&raw)?;
        (k == key).then(|| v.to_vec())
    }

    /// The row a hidden key stands for, or the fault that kept it from being read (a storage
    /// fault, a row that is not a hidden row's shape). Anything that decides state reads a
    /// hidden row with this, never [`GroupState::get_hidden`].
    pub fn try_get_hidden(&self, tag: u8, key: &[u8]) -> eyre::Result<Option<Vec<u8>>> {
        if self.orders(tag) {
            return self.read(&ordered_key(tag, key));
        }
        let Some(raw) = self.read(&hide(&self.db.hider, self.group, tag, key))? else {
            return Ok(None);
        };
        let Some((k, v)) = unwrap_hidden(&raw) else {
            eyre::bail!(
                "group {}: a hidden row under tag {tag} is malformed",
                self.group
            );
        };
        Ok((k == key).then(|| v.to_vec()))
    }

    /// Visit rows from `from` on, `(key, value)`, until `f` answers `false`.
    pub fn scan(
        &self,
        from: &[u8],
        mut f: impl FnMut(&[u8], &[u8]) -> eyre::Result<bool>,
    ) -> eyre::Result<()> {
        let Some(overlay) = &self.overlay else {
            return self.db.scan_state(self.group, self.generation(), from, f);
        };
        // The database's rows and the overlay's, merged in key order; the overlay's win.
        let mut ahead = overlay
            .range::<_, [u8]>((std::ops::Bound::Included(from), std::ops::Bound::Unbounded))
            .peekable();
        let mut stopped = false;
        self.db
            .scan_state(self.group, self.generation(), from, |k, v| {
                while let Some((ok, ov)) = ahead.next_if(|(ok, _)| ok.as_slice() < k) {
                    if let Some(ov) = ov {
                        if !f(ok, ov)? {
                            stopped = true;
                            return Ok(false);
                        }
                    }
                }
                let go = match ahead.next_if(|(ok, _)| ok.as_slice() == k) {
                    Some((_, Some(ov))) => f(k, ov)?,
                    Some((_, None)) => true,
                    None => f(k, v)?,
                };
                stopped = !go;
                Ok(go)
            })?;
        if stopped {
            return Ok(());
        }
        for (ok, ov) in ahead {
            if let Some(ov) = ov {
                if !f(ok, ov)? {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Visit every row hidden under `tag`: `(key, value)` as they were written, in no order
    /// to rely on.
    pub fn scan_hidden(
        &self,
        tag: u8,
        mut f: impl FnMut(&[u8], &[u8]) -> eyre::Result<bool>,
    ) -> eyre::Result<()> {
        if self.orders(tag) {
            return self.scan(&[ORDERED, tag], |k, value| match split_ordered(k) {
                Some((t, key)) if t == tag => f(key, value),
                _ => Ok(false),
            });
        }
        self.scan(&[tag], |k, raw| {
            if k.first() != Some(&tag) {
                return Ok(false);
            }
            match unwrap_hidden(raw) {
                Some((key, value)) => f(key, value),
                None => Err(eyre::eyre!(
                    "group {}: a hidden row under tag {tag} is malformed",
                    self.group
                )),
            }
        })
    }
}

/// The writes one batch of applied entries makes to its group's state, read
/// back by later entries of the batch. Committed with the applied index, in
/// one write.
///
/// A read that fails (a storage fault, a hidden row that is malformed) reads
/// as absent *and fails the batch* ([`StateTx::fail`]): the group stops on that
/// entry rather than apply it differently from the other replicas.
pub struct StateTx<'a> {
    state: &'a GroupState,
    staged: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    /// The first fault recorded; set through `&self` too, by a read.
    error: Mutex<Option<String>>,
    /// Whether the store could not read a row.
    unreadable: AtomicBool,
    /// How the batch's writes so far move the group's state digest
    /// ([`crate::digest`]): each row it writes less the row that write replaces.
    delta: crate::digest::StateDigest,
    /// How they move its size, counted beside the digest.
    grown: i64,
    /// How they move its count of ordered rows.
    records: Count,
    /// The state's digest before the batch ([`StateTx::digest`]).
    base: crate::digest::StateDigest,
}

impl<'a> StateTx<'a> {
    #[must_use]
    pub fn new(state: &'a GroupState) -> Self {
        Self {
            state,
            staged: BTreeMap::new(),
            error: Mutex::new(None),
            unreadable: AtomicBool::new(false),
            delta: crate::digest::StateDigest::default(),
            grown: 0,
            records: Count::default(),
            base: crate::digest::StateDigest::default(),
        }
    }

    /// A batch over a state whose digest is `base`, so [`StateTx::digest`] answers the
    /// state's digest as the batch leaves it.
    #[must_use]
    pub(crate) fn at(state: &'a GroupState, base: crate::digest::StateDigest) -> Self {
        Self {
            base,
            ..Self::new(state)
        }
    }

    /// The state's digest as this batch leaves it so far ([`crate::digest`]): what the
    /// group's applied state will read once the entries before the one applying now commit.
    /// A machine compares it with the digest a pipelined entry was built on
    /// ([`crate::Group::propose_pipelined`]); a batch made outside a running group
    /// ([`StateTx::new`]) starts from the empty digest.
    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        self.base.plus(self.delta).to_bytes()
    }

    /// The writes so far, and the state's digest as they leave it.
    pub(crate) fn into_staged(self) -> (Staged, crate::digest::StateDigest, bool) {
        let failed = self.failed();
        (self.staged, self.base.plus(self.delta), failed)
    }

    /// How this batch's writes so far move the group's state digest.
    #[must_use]
    pub(crate) const fn digest_delta(&self) -> crate::digest::StateDigest {
        self.delta
    }

    /// How this batch's writes so far move the group's state size.
    pub(crate) const fn size_change(&self) -> i64 {
        self.grown
    }

    /// The group's ordered rows once this batch commits.
    pub(crate) fn records(&self) -> Count {
        self.state.records_count().plus(self.records)
    }

    /// Row `key` as this batch left it, for the digest of a write that replaces
    /// it. A row that cannot be read fails the batch: a digest taken over a row
    /// guessed absent would differ from the other replicas' for no fault of the
    /// state.
    fn replaced(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        if let Some(v) = self.staged.get(key) {
            return v.clone();
        }
        match self.state.read(key) {
            Ok(v) => v,
            Err(e) => {
                self.fail(format_args!("state read failed: {e}"));
                self.unreadable.store(true, Ordering::Relaxed);
                None
            }
        }
    }

    /// The group's committed state, without this batch's writes.
    #[must_use]
    pub const fn committed(&self) -> &GroupState {
        self.state
    }

    /// One row, as this batch left it. A storage fault fails the batch (see
    /// [`StateTx`]) and reads as absent.
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        match self.staged.get(key) {
            Some(v) => v.clone(),
            None => match self.state.read(key) {
                Ok(v) => v,
                Err(e) => {
                    self.fail(format_args!("state read failed: {e}"));
                    self.unreadable.store(true, Ordering::Relaxed);
                    None
                }
            },
        }
    }

    pub fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        let _old = self.set(key, Some(value));
    }

    /// Write or delete a stored row, and answer what it held.
    fn set(&mut self, key: Vec<u8>, value: Option<Vec<u8>>) -> Option<Vec<u8>> {
        let old = self.replaced(&key);
        let (was, now) = (old.as_deref(), value.as_deref());
        if let Some((tag, inner)) = split_ordered(&key) {
            // Counted as the hidden row it stands for, as every replica counts it.
            let at = self.hidden(tag, inner);
            let was_row = was.map(|v| wrap_hidden(inner, v));
            let now_row = now.map(|v| wrap_hidden(inner, v));
            let (was_row, now_row) = (was_row.as_deref(), now_row.as_deref());
            self.delta = self.delta.replace(&at, was_row, now_row);
            self.grown += row_change(&at, was_row, now_row);
            self.records = self.records.plus(Count::change(inner, was, now));
        } else {
            self.delta = self.delta.replace(&key, was, now);
            self.grown += row_change(&key, was, now);
        }
        let _prev = self.staged.insert(key, value);
        old
    }

    pub fn delete(&mut self, key: Vec<u8>) {
        let _old = self.take(key);
    }

    /// Delete a row and answer what it held, which a delete reads anyway for the digest.
    pub fn take(&mut self, key: Vec<u8>) -> Option<Vec<u8>> {
        self.set(key, None)
    }

    fn hidden(&self, tag: u8, key: &[u8]) -> Vec<u8> {
        hide(&self.state.db.hider, self.state.group, tag, key)
    }

    /// The row a hidden key stands for (see [`hide`]). A row that is not a
    /// hidden row's shape fails the batch, as a storage fault does.
    #[must_use]
    pub fn get_hidden(&self, tag: u8, key: &[u8]) -> Option<Vec<u8>> {
        if self.state.orders(tag) {
            return self.get(&ordered_key(tag, key));
        }
        let raw = self.get(&self.hidden(tag, key))?;
        self.unhide(tag, key, &raw)
    }

    fn unhide(&self, tag: u8, key: &[u8], raw: &[u8]) -> Option<Vec<u8>> {
        let Some((k, v)) = unwrap_hidden(raw) else {
            self.fail(format_args!("a hidden row under tag {tag} is malformed"));
            return None;
        };
        (k == key).then(|| v.to_vec())
    }

    /// Write (or, without a value, delete) the row a hidden key stands for, and answer the
    /// value it held.
    pub fn replace_hidden(&mut self, tag: u8, key: &[u8], value: Option<&[u8]>) -> Option<Vec<u8>> {
        let old = self.set_hidden(tag, key, value)?;
        if self.state.orders(tag) {
            return Some(old);
        }
        self.unhide(tag, key, &old)
    }

    pub fn put_hidden(&mut self, tag: u8, key: &[u8], value: &[u8]) {
        let _old = self.set_hidden(tag, key, Some(value));
    }

    pub fn delete_hidden(&mut self, tag: u8, key: &[u8]) {
        let _old = self.set_hidden(tag, key, None);
    }

    /// Write or delete the row `key` stands for; answers the row it replaced, as stored.
    fn set_hidden(&mut self, tag: u8, key: &[u8], value: Option<&[u8]>) -> Option<Vec<u8>> {
        if self.state.orders(tag) {
            return self.set(ordered_key(tag, key), value.map(<[u8]>::to_vec));
        }
        self.set(self.hidden(tag, key), value.map(|v| wrap_hidden(key, v)))
    }

    /// Record a fault: the batch then fails to commit, which stops the
    /// group's Raft core where it is (the entries after it are not applied).
    /// A machine calls it for a row it read but cannot decode, as a read does
    /// for a storage fault: a replica that cannot read what the others read
    /// stops instead of applying differently.
    ///
    /// `why` is logged at ERROR and becomes the group's stop reason, both of which
    /// the operator reads: it names the fault in the node's words (a row family, an
    /// index, a JSON error's category), never the row's or entry's contents.
    pub fn fail(&self, why: impl std::fmt::Display) {
        let mut error = self.error.lock().unwrap_or_else(PoisonError::into_inner);
        if error.is_none() {
            tracing::error!(group = self.state.group, error = %why, "this batch fails");
            *error = Some(why.to_string());
        }
    }

    /// Whether a fault was recorded ([`StateTx::fail`]).
    #[must_use]
    pub fn failed(&self) -> bool {
        self.error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Whether a row could not be read from the store.
    pub(crate) fn store_failed(&self) -> bool {
        self.unreadable.load(Ordering::Relaxed)
    }

    /// Write the batch now, outside any group's apply: for tools and tests
    /// working on a group that is not running. A running group commits its
    /// batches itself, with the index they bring it to.
    ///
    /// The group's stored state digest and size no longer describe its rows, which
    /// changed outside the log: they are dropped, and taken again from the rows
    /// when the group next opens.
    pub fn commit(self) -> eyre::Result<()> {
        self.commit_synced(true)
    }

    /// [`StateTx::commit`] without waiting for the disk to sync it: for a test that applies
    /// entries one batch at a time to a store its temp dir throws away. A synced write per
    /// entry made a unit test of a thousand entries wait on the disk a thousand times, which
    /// took over a minute on a machine whose other jobs wrote too.
    #[cfg(feature = "testing")]
    pub fn commit_unsynced(self) -> eyre::Result<()> {
        self.commit_synced(false)
    }

    fn commit_synced(self, synced: bool) -> eyre::Result<()> {
        let db = Arc::clone(&self.state.db);
        let group = self.state.group;
        let (flags, records) = (Arc::clone(&self.state.flags), self.records());
        let mut tx = Transaction::default();
        self.into_batch(&mut tx)?;
        db.stage_drop_meta(&mut tx, group, crate::machine::DIGEST_META);
        db.stage_drop_meta(&mut tx, group, STATE_BYTES_META);
        db.stage_drop_meta(&mut tx, group, COUNT_META);
        db.commit(&tx, synced)?;
        flags.set_records(records);
        Ok(())
    }

    /// Stage the writes into `tx`, or answer the fault recorded.
    pub(crate) fn into_batch(self, tx: &mut Transaction) -> eyre::Result<()> {
        if let Some(e) = self
            .error
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
        {
            eyre::bail!("the batch failed: {e}");
        }
        for (k, v) in self.staged {
            self.state.db.stage_state(
                tx,
                self.state.group,
                self.state.generation(),
                &k,
                v.as_deref(),
            )?;
        }
        Ok(())
    }
}

pub(crate) fn io(e: impl std::fmt::Display) -> StorageError {
    std::io::Error::other(e.to_string())
}

/// Run `f`, which waits on the disk (a synced write, a snapshot file), on
/// tokio's blocking pool and wait for it there. Every group of a node shares
/// the async workers: a slow fsync run on one of them would hold up the other
/// groups' heartbeats and elections for as long as it takes. The caller still
/// awaits `f`, so what openraft relies on (an append durable before its
/// callback, a vote before the reply) holds as before.
pub(crate) async fn off_workers<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, StorageError> + Send + 'static,
) -> Result<T, StorageError> {
    tokio::task::spawn_blocking(f).await.map_err(io)?
}

/// Run `f`, which may wait on the disk or on a lock held across a disk write, from
/// sync code reached from an async task, without holding the task's async worker:
/// on a worker of a multi-threaded runtime through `block_in_place`, which hands
/// the worker's other tasks to another thread first; anywhere else (the blocking
/// pool, a plain thread, a current-thread runtime) inline. The caller still waits
/// for `f`, as [`off_workers`]' callers do.
pub(crate) fn wait_off_workers<R>(f: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// One group's view of the log storage.
#[derive(Clone)]
pub struct LogStore {
    state: GroupState,
    group: GroupId,
    db: Arc<Db>,
    /// Shared by every handle, and held while the entries change.
    size: Arc<Mutex<LogSize>>,
    measured: Arc<Mutex<Measured>>,
}

/// The bytes of applied entries measured ahead of a cut ([`LogStore::measure`]), by the last
/// index of each stretch: its first index and its bytes.
type Measured = BTreeMap<u64, (u64, u64)>;

/// The bytes of a log's entries and its ends as the disk holds them ([`LogBytesAt`]).
#[derive(Clone, Copy)]
pub(crate) struct LogSize {
    pub(crate) tally: Tally,
    last: Option<LogId>,
    purged: Option<LogId>,
}

impl LogSize {
    /// The first index the log may hold.
    fn first(&self) -> u64 {
        self.purged.map_or(0, |p| p.index.saturating_add(1))
    }
}

impl LogStore {
    /// The log of the group `state` is of, as the disk holds it.
    pub fn open(state: &GroupState) -> eyre::Result<Self> {
        let (db, group) = (Arc::clone(&state.db), state.group);
        let last = db.last(group)?.map(|e| e.log_id);
        let purged = db.get_meta(group, "purged")?;
        let row: Option<LogBytesAt> = db.size_row(group, LOG_BYTES_META)?;
        let tally = match row {
            Some(r) if r.last == last && r.purged == purged => Tally::of(r.bytes),
            _ if last.is_none() => Tally::of(0),
            _ => Tally::default(),
        };
        let size = LogSize {
            tally,
            last,
            purged,
        };
        let log = Self {
            state: state.clone(),
            group,
            db,
            size: Arc::new(Mutex::new(size)),
            measured: Arc::default(),
        };
        // A row that does not describe this log is replaced, or dropped until it is counted.
        if row.map(|r| r.bytes) != tally.known() {
            log.write(Transaction::default(), &mut log.lock_size(), size)?;
        }
        Ok(log)
    }

    #[cfg(all(test, feature = "testing"))]
    pub(crate) const fn state(&self) -> &GroupState {
        &self.state
    }

    /// Hold off every change to the log and its size while the guard lives. A holder that
    /// panicked changed neither, so a poisoned lock is taken all the same.
    pub(crate) fn lock_size(&self) -> MutexGuard<'_, LogSize> {
        self.size.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Write a change to the log, unsynced, with the size it leaves the log at.
    fn write(&self, mut tx: Transaction, size: &mut LogSize, after: LogSize) -> eyre::Result<()> {
        let after = LogSize {
            tally: after.tally.checked("log", &self.state),
            ..after
        };
        let LogSize {
            tally,
            last,
            purged,
        } = after;
        match tally.known() {
            Some(bytes) => {
                let row = LogBytesAt {
                    last,
                    purged,
                    bytes,
                };
                self.db
                    .stage_meta(&mut tx, self.group, LOG_BYTES_META, &row)?;
            }
            None => self.db.stage_drop_meta(&mut tx, self.group, LOG_BYTES_META),
        }
        self.db.write(&tx, false)?;
        *size = after;
        Ok(())
    }

    /// Write `entries` unsynced: readable once it returns, durable at the next [`Db::sync`]
    /// (or any synced write after it).
    fn put_entries(&self, entries: &[Entry]) -> eyre::Result<()> {
        let mut size = self.lock_size();
        let mut tx = Transaction::default();
        let mut added = 0_i64;
        for e in entries {
            let row = calimero_cbor::to_vec_in_order(e)?;
            added = added.saturating_add(i64::try_from(row.len())?);
            tx.raw_put(Column::Log, log_key(self.group, e.log_id.index), row);
        }
        let after = LogSize {
            tally: size.tally.plus(added),
            last: entries.last().map(|e| e.log_id).or(size.last),
            ..*size
        };
        self.write(tx, &mut size, after)
    }

    /// Delete the entries after `last` (`None`: all).
    fn drop_after(&self, last: Option<LogId>) -> eyre::Result<()> {
        let from = last.map_or(0, |l| l.index + 1);
        let mut size = self.lock_size();
        let gone = self.db.log_range_bytes(self.group, from..=u64::MAX)?;
        let end = group_end(self.group);
        let tx = Transaction {
            ranges: vec![(Column::Log, log_key(self.group, from), end)],
            ..Transaction::default()
        };
        let after = LogSize {
            tally: size.tally.less(gone, &self.state),
            last: last.filter(|l| size.purged.is_none_or(|p| l.index > p.index)),
            ..*size
        };
        self.write(tx, &mut size, after)
    }

    fn lock_measured(&self) -> MutexGuard<'_, Measured> {
        self.measured.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Read the bytes of the entries through `through`, all applied, before they are cut: the
    /// cut holds off appends, so it reads few itself. Stretches, since openraft may put a cut off
    /// and make it at an earlier index than the last one asked for.
    pub(crate) fn measure(&self, through: u64) -> eyre::Result<()> {
        let (known, first) = {
            let size = self.lock_size();
            (size.tally.known().is_some(), size.first())
        };
        let before = {
            let measured = self.lock_measured();
            measured
                .range(..=through)
                .next_back()
                .map(|(last, _)| *last)
        };
        let from = before.map_or(first, |last| (last + 1).max(first));
        // An unknown size stays unknown: its count reads the log.
        if !known || from > through {
            return Ok(());
        }
        let (mut bytes, end) = (0, log_key(self.group, through));
        let (col, start) = (Column::Log, log_key(self.group, from));
        self.db.scan_uncached(col, &start, |k, v| {
            let within = k <= end.as_slice();
            if within {
                bytes += v.len() as u64;
            }
            Ok(within)
        })?;
        let _same = self.lock_measured().insert(through, (from, bytes));
        Ok(())
    }

    /// The bytes of the entries from `first` through `through`, if they were measured; those
    /// measured up to there are forgotten.
    fn take_measured(&self, first: u64, through: u64) -> Option<u64> {
        let mut measured = self.lock_measured();
        let later = measured.split_off(&through.saturating_add(1));
        let gone = std::mem::replace(&mut *measured, later);
        let (mut bytes, mut last) = (0, through);
        loop {
            let (from, of) = gone.get(&last)?;
            bytes += of;
            if *from <= first {
                return (*from == first).then_some(bytes);
            }
            last = from - 1;
        }
    }

    /// Delete the entries through `through`. Of those that go and those that stay, the fewer are
    /// read here (those that stay alone say the size, known before or not); what a cut measured
    /// before stands in where that is too much.
    fn drop_through(&self, through: LogId) -> eyre::Result<()> {
        let mut size = self.lock_size();
        let next = through.index.saturating_add(1);
        let first = size.first();
        let measured = self.take_measured(first, through.index);
        let last = size.last.map_or(0, |l| l.index);
        let stay = last.saturating_sub(through.index);
        let go = through.index.min(last).saturating_add(1);
        let tally = if stay <= go.saturating_sub(first) {
            match self.db.log_range_bytes(self.group, next..=u64::MAX)? {
                Some(left) => size.tally.reset(left),
                None => size.tally.less(measured, &self.state),
            }
        } else {
            let gone = match measured {
                Some(bytes) => Some(bytes),
                None => self.db.log_range_bytes(self.group, 0..=through.index)?,
            };
            size.tally.less(gone, &self.state)
        };
        let (start, end) = (log_key(self.group, 0), log_key(self.group, next));
        let tx = Transaction {
            ranges: vec![(Column::Log, start, end)],
            ..Transaction::default()
        };
        let after = LogSize {
            tally,
            last: size.last.filter(|l| l.index > through.index),
            purged: Some(through),
        };
        self.write(tx, &mut size, after)
    }

    /// Count a log whose size is not known, as [`crate::sizes::count_state`] does a state:
    /// appends go on meanwhile.
    pub(crate) fn count(&self, stop: &dyn Fn() -> bool) -> eyre::Result<()> {
        let size = self.lock_size();
        if size.tally.known().is_some() {
            return Ok(());
        }
        let then = size.tally;
        let prefix = group_prefix(self.group);
        let mut guard = Some(size);
        let mut counted = 0_u64;
        let began = Instant::now();
        tracing::info!(group = self.group, "counting the log's size");
        self.db.scan_uncached(Column::Log, &prefix, |k, v| {
            // The view is pinned: let appends continue.
            drop(guard.take());
            #[cfg(feature = "testing")]
            self.db
                .pause_build(self.group, crate::testing::BuildPoint::Count);
            if stop() || !k.starts_with(&prefix) {
                return Ok(false);
            }
            counted += v.len() as u64;
            Ok(true)
        })?;
        drop(guard);
        let mut size = self.lock_size();
        if stop() {
            return Ok(());
        }
        // Set anew since: a purge counted what it left.
        let Some(tally) = size.tally.settled(counted, then) else {
            return Ok(());
        };
        let after = LogSize { tally, ..*size };
        self.write(Transaction::default(), &mut size, after)?;
        tracing::info!(
            group = self.group,
            bytes = tally.known(),
            seconds = began.elapsed().as_secs_f32(),
            "the log's size was counted from its entries"
        );
        Ok(())
    }
}

impl RaftLogReader<TypeConfig> for LogStore {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<Entry>, StorageError> {
        let lo = match range.start_bound() {
            Bound::Included(x) => *x,
            Bound::Excluded(x) => x + 1,
            Bound::Unbounded => 0,
        };
        let hi = match range.end_bound() {
            Bound::Included(x) => *x,
            Bound::Excluded(0) => return Ok(Vec::new()),
            Bound::Excluded(x) => x - 1,
            Bound::Unbounded => u64::MAX,
        };
        if hi < lo {
            return Ok(Vec::new());
        }
        self.db.range(self.group, lo, hi, usize::MAX).map_err(io)
    }

    /// What one append to a follower carries ([`crate::MAX_APPEND_BYTES`]).
    async fn limited_get_log_entries(
        &mut self,
        start: u64,
        end: u64,
    ) -> Result<Vec<Entry>, StorageError> {
        let Some(last) = end.checked_sub(1) else {
            return Ok(Vec::new());
        };
        self.db
            .range(self.group, start, last, crate::MAX_APPEND_BYTES)
            .map_err(io)
    }

    async fn read_vote(&mut self) -> Result<Option<Vote>, StorageError> {
        self.db.get_meta(self.group, "vote").map_err(io)
    }
}

impl RaftLogStorage<TypeConfig> for LogStore {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, StorageError> {
        let purged: Option<LogId> = self.db.get_meta(self.group, "purged").map_err(io)?;
        let last = self.db.last(self.group).map_err(io)?.map(|e| e.log_id);
        Ok(LogState {
            last_purged_log_id: purged,
            last_log_id: last.or(purged),
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &Vote) -> Result<(), StorageError> {
        #[cfg(feature = "testing")]
        self.db.wait_while_votes_held(self.group).await;
        let (db, group, vote) = (Arc::clone(&self.db), self.group, *vote);
        off_workers(move || db.put_meta(group, "vote", &vote).map_err(io)).await
    }

    async fn save_committed(&mut self, committed: Option<LogId>) -> Result<(), StorageError> {
        // Not synced: losing it only means re-learning the commit index. On
        // start openraft raises a record below the applied index to it and
        // replays the log up to one above it; the leader sends the rest.
        // Tests: `a_lost_or_older_commit_index_is_learned_again`,
        // `an_in_memory_machine_applies_each_entry_once_after_losing_its_commit_index`.
        //
        // Unsynced, it still waits for RocksDB's write path: a write that
        // arrives while another group's synced write is in its fsync joins
        // that write group or queues behind it, so it too runs off the workers.
        // Regression: `a_slow_disk_under_one_group_does_not_stall_the_others`.
        if self.db.losing_unsynced(self.group) {
            return Ok(());
        }
        let (db, group) = (Arc::clone(&self.db), self.group);
        off_workers(move || {
            let mut tx = Transaction::default();
            db.stage_meta(&mut tx, group, "committed", &committed)
                .and_then(|()| db.commit(&tx, false))
                .map_err(io)
        })
        .await
    }

    async fn read_committed(&mut self) -> Result<Option<LogId>, StorageError> {
        Ok(self
            .db
            .get_meta::<Option<LogId>>(self.group, "committed")
            .map_err(io)?
            .flatten())
    }

    async fn append<I>(
        &mut self,
        entries: I,
        callback: IOFlushed<TypeConfig>,
    ) -> Result<(), StorageError>
    where
        I: IntoIterator<Item = Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let entries: Vec<Entry> = entries.into_iter().collect();
        let log = self.clone();
        // Written unsynced first: readable when this returns, as openraft needs to
        // replicate them, so a leader sends its entries while its own fsync runs.
        let written = off_workers(move || log.put_entries(&entries).map_err(io)).await;
        if let Err(e) = written {
            callback.io_completed(Err(io(&e)));
            return Err(e);
        }
        // Then synced, and only then the callback: openraft counts the entries as this
        // node's (a leader's own vote toward their commit, a follower's answer) only once
        // they are on the disk. The appends of every group share the fsync (`crate::flush`).
        // Tests: `an_append_is_acknowledged_only_once_synced`,
        // `a_slow_disk_under_one_group_does_not_stall_the_others`.
        let db = Arc::clone(&self.db);
        self.db
            .flushes
            .once_synced(self.group, callback, move |groups| db.sync(groups));
        Ok(())
    }

    async fn truncate_after(&mut self, last: Option<LogId>) -> Result<(), StorageError> {
        let log = self.clone();
        off_workers(move || log.drop_after(last).map_err(io)).await
    }

    async fn purge(&mut self, log_id: LogId) -> Result<(), StorageError> {
        let log = self.clone();
        off_workers(move || {
            log.db.put_meta(log.group, "purged", &log_id).map_err(io)?;
            log.drop_through(log_id).map_err(io)
        })
        .await
    }
}

/// The generation of a group's state in use.
pub(crate) fn load_generation(db: &Db, group: GroupId) -> eyre::Result<u32> {
    Ok(db.get_meta::<u32>(group, GENERATION_META)?.unwrap_or(0))
}

/// How the data-dir paths are laid out.
#[must_use]
pub fn store_path(dir: &Path) -> PathBuf {
    dir.join("store")
}

#[cfg(test)]
mod known_answers {
    use super::*;

    const KEY: [u8; 32] = [0x42; 32];

    fn vector(name: &str) -> Vec<u8> {
        let text = include_str!("../fixtures/known_answers.txt");
        let hex = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
            .unwrap_or_else(|| panic!("no vector {name}"));
        hex::decode(hex.trim()).unwrap()
    }

    #[test]
    fn the_keys_derived_from_the_storage_key_are_unchanged() {
        assert_eq!(
            derive(&KEY, "calimero.log.snapshot.v1").to_vec(),
            vector("snapshot_key")
        );
        assert_eq!(
            derive(&KEY, "calimero.log.hidden-keys.v1").to_vec(),
            vector("hider_key")
        );
    }

    #[test]
    fn a_hidden_rows_place_is_unchanged() {
        let hider = hmac::Key::new(
            hmac::HMAC_SHA256,
            &derive(&KEY, "calimero.log.hidden-keys.v1"),
        );
        assert_eq!(hide(&hider, 7, 3, b"app-key"), vector("hidden_row"));
    }

    #[test]
    fn a_row_sealed_before_still_opens() {
        let sealer = Sealer::new(&KEY);
        assert_eq!(
            sealer.open(b"calimero.kat", &vector("sealed_row")).unwrap(),
            b"sealed-under-aes-256-gcm"
        );
        assert!(
            sealer.open(b"other aad", &vector("sealed_row")).is_err(),
            "the aad is bound"
        );
    }
}

#[cfg(test)]
mod node_rows {
    use super::*;

    /// The node's rollback counter lives in the store itself: it survives a
    /// restart, stays sealed (node rows do; other rows are stored as they are), and
    /// no group's rows touch it.
    #[test]
    fn a_node_row_survives_a_reopen_and_opens_only_under_its_key() {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = Db::open(dir.path(), &[1; 32]).unwrap();
            db.put_meta(NODE_ROWS, "rollback", &7_u64).unwrap();
            db.put_meta(1, "rollback", &1_u64).unwrap();
        }
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        assert_eq!(db.get_meta::<u64>(NODE_ROWS, "rollback").unwrap(), Some(7));
        assert_eq!(db.get_meta::<u64>(1, "rollback").unwrap(), Some(1));
        drop(db);
        let other = Db::open(dir.path(), &[2; 32]).unwrap();
        assert!(other.get_meta::<u64>(NODE_ROWS, "rollback").is_err());
    }
}

#[cfg(test)]
mod append_size {
    use openraft::impls::leader_id_adv::LeaderId;
    use openraft::RaftLogReader;

    use super::*;
    use crate::types::Bytes;
    use crate::MAX_APPEND_BYTES;

    fn entry(index: u64, bytes: usize) -> Entry {
        let leader = LeaderId {
            term: 1,
            node_id: 1,
        };
        Entry {
            log_id: LogId::new(leader, index),
            payload: openraft::EntryPayload::Normal(Bytes(vec![7; bytes])),
        }
    }

    fn applied(db: &Db, at: LogId) {
        let membership = crate::types::StoredMembership::default();
        let row = serde_json::json!({ "last_applied": at, "membership": membership });
        db.put_meta(1, "applied", &row).unwrap();
        came_from(db, 0, 0);
    }

    fn came_from(db: &Db, index: u64, generation: u32) {
        let from = Installed::new(index, generation);
        db.put_meta(1, INSTALLED_META, &from).unwrap();
    }

    /// The indexes [`Db::applied_entries`] answers; `None` for a cut.
    fn read(db: &Db, after: impl Into<Option<u64>>, max_bytes: usize) -> Option<Vec<u64>> {
        indexes(&db.applied_entries(1, after.into(), max_bytes).unwrap())
    }

    fn indexes(read: &LogRead) -> Option<Vec<u64>> {
        match read {
            LogRead::Entries { entries, .. } => {
                Some(entries.iter().map(|e| e.log_id.index).collect())
            }
            LogRead::Cut => None,
            LogRead::Behind => panic!("not applied here"),
        }
    }

    /// A group whose log has the entries `0..=6`, of which 6 is not applied.
    fn applied_through_5(dir: &Path) -> (Arc<Db>, LogStore) {
        let db = Db::open(dir, &[1; 32]).unwrap();
        let entries: Vec<_> = (0..=6).map(|i| entry(i, 100)).collect();
        let log = LogStore::open(&GroupState::new(Arc::clone(&db), 1, 0)).unwrap();
        log.put_entries(&entries).unwrap();
        applied(&db, entries[5].log_id);
        (db, log)
    }

    /// Read back from the file RocksDB keeps its options in.
    #[test]
    fn table_files_reach_the_disk_as_they_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let _db = Db::open(dir.path(), &[7; 32]).unwrap();
        let options = std::fs::read_dir(store_path(dir.path()))
            .unwrap()
            .map(|f| f.unwrap().path())
            .find(|f| {
                f.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("OPTIONS-")
            })
            .unwrap();
        let options = std::fs::read_to_string(options).unwrap();
        let set = |line: &str| options.lines().any(|l| l.trim() == line);
        assert!(set("bytes_per_sync=8388608"));
        assert!(set("strict_bytes_per_sync=true"), "a bound, not a hint");
    }

    #[tokio::test]
    async fn a_new_groups_log_is_read_from_its_first_entry_until_that_is_cut() {
        let dir = tempfile::tempdir().unwrap();
        let (db, mut log) = applied_through_5(dir.path());
        assert_eq!(read(&db, None, usize::MAX), Some(vec![0, 1, 2, 3, 4, 5]));
        assert_eq!(read(&db, 0, usize::MAX), Some(vec![1, 2, 3, 4, 5]));
        log.purge(entry(0, 0).log_id).await.unwrap();
        assert_eq!(read(&db, None, usize::MAX), None, "the first is cut");
        assert_eq!(read(&db, 0, usize::MAX), Some(vec![1, 2, 3, 4, 5]));
    }

    #[test]
    fn entries_a_state_did_not_come_from_are_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _log) = applied_through_5(dir.path());
        for (from, whole) in [(0, true), (1, false), (3, false)] {
            came_from(&db, from, 0);
            assert_eq!(read(&db, None, usize::MAX).is_some(), whole, "{from}");
            assert!(read(&db, from, usize::MAX).is_some(), "{from}");
        }
        assert_eq!(read(&db, 2, usize::MAX), None);
        came_from(&db, 6, 0);
        assert_eq!(read(&db, 5, usize::MAX), None, "nor is there nothing newer");
        came_from(&db, 0, 1);
        for after in [None, Some(0), Some(2), Some(5)] {
            assert_eq!(read(&db, after, usize::MAX), None, "of another generation");
        }
        db.drop_meta(1, INSTALLED_META).unwrap();
        for after in [None, Some(0), Some(2), Some(5)] {
            assert_eq!(read(&db, after, usize::MAX), None, "not known");
        }
    }

    #[test]
    fn a_replica_that_is_behind_does_not_say_that_nothing_is_newer() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _log) = applied_through_5(dir.path());
        let read = |after| db.applied_entries(1, after, usize::MAX).unwrap();
        let nothing_newer =
            |read| matches!(read, LogRead::Entries { entries, applied: 5 } if entries.is_empty());
        assert!(nothing_newer(read(Some(5))));
        assert!(matches!(read(Some(6)), LogRead::Behind));
        db.drop_group(1).unwrap();
        for after in [None, Some(0), Some(5)] {
            assert!(matches!(read(after), LogRead::Behind), "{after:?}");
        }
    }

    #[test]
    fn a_page_of_a_log_says_that_there_is_more() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _log) = applied_through_5(dir.path());
        let (mut after, mut pages) = (None, Vec::new());
        loop {
            let read = db.applied_entries(1, after, 1).unwrap();
            let LogRead::Entries { entries, applied } = read else {
                panic!("{read:?}");
            };
            assert_eq!(applied, 5);
            after = entries.last().map(|e| e.log_id.index);
            pages.push(entries.len());
            if after == Some(applied) {
                break;
            }
        }
        assert_eq!(pages, [1; 6]);
    }

    /// What may happen to a group's log and state while it is read.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Meanwhile {
        Cut,
        Installed,
        Replaced,
    }

    impl Meanwhile {
        fn run(self, db: &Db, log: &LogStore) {
            let switch = |from: u64| {
                let mut tx = Transaction::default();
                db.stage_meta(&mut tx, 1, "generation", &1_u32).unwrap();
                let from = Installed::new(from, 1);
                db.stage_meta(&mut tx, 1, INSTALLED_META, &from).unwrap();
                db.commit(&tx, true).unwrap();
            };
            match self {
                Self::Cut => log.drop_through(entry(4, 0).log_id).unwrap(),
                Self::Installed => {
                    let membership = crate::types::StoredMembership::default();
                    let at = entry(9, 0).log_id;
                    let row = serde_json::json!({ "last_applied": at, "membership": membership });
                    db.put_meta(1, "applied", &row).unwrap();
                    switch(9);
                    log.drop_through(at).unwrap();
                }
                Self::Replaced => switch(6),
            }
        }
    }

    #[test]
    fn a_cut_or_another_state_between_two_reads_leaves_no_wrong_answer() {
        for change in [Meanwhile::Cut, Meanwhile::Installed, Meanwhile::Replaced] {
            for (after, whole) in [(None, 0..6), (Some(2), 3..6), (Some(5), 6..6)] {
                let mut steps = 0;
                for at in 1.. {
                    let dir = tempfile::tempdir().unwrap();
                    let (db, log) = applied_through_5(dir.path());
                    let step = std::cell::Cell::new(0);
                    let between = || {
                        step.set(step.get() + 1);
                        if step.get() == at {
                            change.run(&db, &log);
                        }
                    };
                    let read = db.applied_entries_with(1, after, usize::MAX, &between);
                    if step.get() < at {
                        break;
                    }
                    steps = at;
                    let got = indexes(&read.unwrap());
                    let cut = change == Meanwhile::Cut;
                    let right = got
                        .as_ref()
                        .is_none_or(|got| cut && got.iter().copied().eq(whole.clone()));
                    assert!(right, "{change:?} at {at}, after {after:?}: {got:?}");
                }
                assert_eq!(steps, if after == Some(5) { 2 } else { 4 });
            }
        }
    }

    #[tokio::test]
    async fn the_applied_entries_are_read_in_pages_and_without_a_hole() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        let entries: Vec<_> = (1..=6).map(|i| entry(i, 100)).collect();
        let mut log = LogStore::open(&GroupState::new(Arc::clone(&db), 1, 0)).unwrap();
        log.put_entries(&entries).unwrap();
        applied(&db, entries[4].log_id);
        let one = calimero_cbor::to_vec(&entries[0]).unwrap().len();
        assert_eq!(
            read(&db, 0, usize::MAX),
            Some(vec![1, 2, 3, 4, 5]),
            "6 is not applied"
        );
        assert_eq!(
            read(&db, 1, 2 * one),
            Some(vec![2, 3]),
            "exactly at the limit"
        );
        assert_eq!(read(&db, 1, 2 * one - 1), Some(vec![2]));
        assert_eq!(read(&db, 1, one - 1), Some(vec![2]), "the first one always");
        assert_eq!(read(&db, 5, usize::MAX), Some(vec![]));

        log.purge(entries[1].log_id).await.unwrap();
        assert_eq!(read(&db, 1, usize::MAX), None);
        assert_eq!(read(&db, 2, usize::MAX), Some(vec![3, 4, 5]));
        let mut hole = Transaction::default();
        hole.raw_delete(Column::Log, log_key(1, 4).to_vec());
        db.write(&hole, true).unwrap();
        assert_eq!(read(&db, 2, usize::MAX), None);
    }

    /// The snapshot was installed, and what lay in the log is not purged yet: never applied.
    #[test]
    fn a_log_under_a_snapshot_just_installed_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        let log = LogStore::open(&GroupState::new(Arc::clone(&db), 1, 0)).unwrap();
        let entries: Vec<_> = (1..=6).map(|i| entry(i, 100)).collect();
        log.put_entries(&entries).unwrap();
        let newer = LeaderId {
            term: 2,
            node_id: 2,
        };
        applied(&db, LogId::new(newer, 9));
        assert_eq!(read(&db, 3, usize::MAX), None);
        applied(&db, LogId::new(newer, 5));
        assert_eq!(read(&db, 3, usize::MAX), None);
        applied(&db, entries[4].log_id);
        assert_eq!(read(&db, 3, usize::MAX), Some(vec![4, 5]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_during_cuts_has_no_hole() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        let mut log = LogStore::open(&GroupState::new(Arc::clone(&db), 1, 0)).unwrap();
        let entries: Vec<_> = (1..=400).map(|i| entry(i, 100)).collect();
        log.put_entries(&entries).unwrap();
        applied(&db, entries[399].log_id);
        let cuts = tokio::spawn(async move {
            for e in &entries[..300] {
                log.purge(e.log_id).await.unwrap();
            }
        });
        let (mut whole, mut cut) = (0, 0);
        while !cuts.is_finished() || cut == 0 {
            for after in [100, 200, 300] {
                match read(&db, after, usize::MAX) {
                    Some(got) => {
                        assert!(got.into_iter().eq(after + 1..=400));
                        whole += 1;
                    }
                    None => cut += 1,
                }
            }
        }
        cuts.await.unwrap();
        assert!(whole > 0);
        assert_eq!(read(&db, 299, usize::MAX), None);
        assert!(read(&db, 300, usize::MAX).is_some());
    }

    #[tokio::test]
    async fn an_append_carries_what_fits_and_a_larger_entry_goes_alone() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        let quarter = MAX_APPEND_BYTES / 4;
        let sizes = [
            1,
            MAX_APPEND_BYTES + 1,
            quarter,
            quarter,
            quarter,
            quarter,
            1,
        ];
        let entries: Vec<_> = (1..).zip(sizes).map(|(i, n)| entry(i, n)).collect();
        let mut log = LogStore::open(&GroupState::new(db, 1, 0)).unwrap();
        log.put_entries(&entries).unwrap();
        let mut carried = Vec::new();
        let mut next = 1;
        while next < 8 {
            let got = log.limited_get_log_entries(next, 8).await.unwrap();
            assert_eq!(got[0].log_id.index, next);
            next += got.len() as u64;
            carried.push(got.len());
        }
        assert_eq!(carried, [1, 1, 3, 2]);
        assert_eq!(log.try_get_log_entries(1..8).await.unwrap().len(), 7);
        assert!(log.limited_get_log_entries(3, 3).await.unwrap().is_empty());
    }
}

#[cfg(test)]
mod segments {
    use super::*;

    const A: &str = "aa";
    const B: &str = "bb";

    #[test]
    fn a_segment_and_its_index_row_are_written_and_deleted_together() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        db.put_blob("plain", b"blob").unwrap();
        db.put_segment(B, b"two").unwrap();
        db.put_segment(A, b"one").unwrap();
        assert_eq!(db.get_segment(A).unwrap().as_deref(), Some(&b"one"[..]));
        assert_eq!(db.list_segments().unwrap(), vec![A, B]);
        assert_eq!(db.summary().unwrap().blobs, 3);
        assert!(
            db.summary().unwrap().groups.is_empty(),
            "no group sees the index"
        );
        db.delete_segment(A).unwrap();
        assert_eq!(db.get_segment(A).unwrap(), None);
        assert_eq!(db.list_segments().unwrap(), vec![B]);
        db.delete_segment(A).unwrap();
        assert_eq!(db.get_blob("plain").unwrap().as_deref(), Some(&b"blob"[..]));
    }

    #[test]
    fn the_index_lists_no_node_or_group_row() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        db.put_meta(NODE_ROWS, "rollback", &7_u64).unwrap();
        db.put_meta(1, "vote", &1_u64).unwrap();
        assert!(db.list_segments().unwrap().is_empty());
        db.put_segment(A, b"x").unwrap();
        assert_eq!(db.list_segments().unwrap(), vec![A]);
    }
}

#[cfg(test)]
mod blob_files {
    use super::*;

    const LARGE: usize = 128 * 1024;

    fn blob_files(db: &Db, col: Column) -> u64 {
        db.db.flush_cf(&db.cf(col).unwrap()).unwrap();
        db.db
            .property_int_value_cf(&db.cf(col).unwrap(), "rocksdb.num-blob-files")
            .unwrap()
            .unwrap()
    }

    #[test]
    fn only_the_blobs_column_keeps_large_values_in_blob_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        db.put_segment("aa", &vec![7; LARGE]).unwrap();
        let mut tx = Transaction::default();
        tx.raw_put(Column::State, b"k".to_vec(), vec![7; LARGE]);
        db.write(&tx, true).unwrap();
        assert!(blob_files(&db, Column::Blobs) > 0);
        assert_eq!(blob_files(&db, Column::State), 0);
        assert_eq!(db.get_segment("aa").unwrap().unwrap(), vec![7; LARGE]);
    }

    #[test]
    fn a_store_written_without_blob_files_still_reads_its_blobs() {
        let dir = tempfile::tempdir().unwrap();
        {
            let cache = Cache::new_lru_cache(BLOCK_CACHE_BYTES);
            let table = crate::tuning::table_options(&cache);
            let mut options = crate::tuning::column_options(&table).unwrap();
            options.create_if_missing(true);
            options.create_missing_column_families(true);
            let descriptors = Column::ALL.iter().map(|c| {
                ColumnFamilyDescriptor::new(
                    c.name(),
                    crate::tuning::column_options(&table).unwrap(),
                )
            });
            let old =
                Rocks::open_cf_descriptors(&options, store_path(dir.path()), descriptors).unwrap();
            let cf = old.cf_handle(Column::Blobs.name()).unwrap();
            old.put_cf(&cf, b"old", vec![9; LARGE]).unwrap();
            old.flush_cf(&cf).unwrap();
        }
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        assert_eq!(db.get_blob("old").unwrap().unwrap(), vec![9; LARGE]);
    }
}

#[cfg(test)]
mod apply_reads {
    use super::*;

    fn state(dir: &tempfile::TempDir) -> GroupState {
        GroupState::new(Db::open(dir.path(), &[1; 32]).unwrap(), 5, 0)
    }

    /// A read that failed inside an apply read as absent and
    /// the batch committed. It now fails the batch.
    #[test]
    fn a_read_fault_fails_the_batch_instead_of_reading_absent() {
        let dir = tempfile::tempdir().unwrap();
        let state = state(&dir);
        let mut tx = StateTx::new(&state);
        tx.put(b"k".to_vec(), b"v".to_vec());
        tx.commit().unwrap();
        crate::testing::fail_state_reads(dir.path(), 5);
        let tx = StateTx::new(&state);
        let read = tx.get(b"k");
        crate::testing::heal_state_reads(dir.path(), 5);
        assert_eq!(read, None);
        assert!(tx.failed(), "the batch goes on as if the row were absent");
        assert!(tx.commit().is_err());
        // A row this batch wrote is read back without touching the disk.
        let mut tx = StateTx::new(&state);
        tx.put(b"k".to_vec(), b"w".to_vec());
        assert_eq!(tx.get(b"k").as_deref(), Some(&b"w"[..]));
        assert!(!tx.failed());
    }

    /// A row under a hidden key that is not a hidden row's shape is unreadable
    /// too: inside an apply it fails the batch, and a scan reports it.
    #[test]
    fn a_malformed_hidden_row_fails_the_batch_and_the_scan() {
        let dir = tempfile::tempdir().unwrap();
        let state = state(&dir);
        let mut tx = StateTx::new(&state);
        let row = tx.hidden(7, b"key");
        tx.put(row, b"\xff".to_vec());
        tx.commit().unwrap();
        let tx = StateTx::new(&state);
        assert_eq!(tx.get_hidden(7, b"key"), None);
        assert!(
            tx.failed(),
            "a malformed row reads as absent and the batch goes on"
        );
        assert!(state.scan_hidden(7, |_k, _v| Ok(true)).is_err());
        // An absent row is no fault.
        let tx = StateTx::new(&state);
        assert_eq!(tx.get_hidden(7, b"other"), None);
        assert!(!tx.failed());
    }
}

#[cfg(test)]
mod disk_gauges {
    use super::*;

    /// `rows` rows of 256 bytes that do not compress away.
    fn write(db: &Arc<Db>, group: GroupId, rows: u32) {
        let state = GroupState::new(Arc::clone(db), group, 0);
        let mut tx = StateTx::new(&state);
        for i in 0..rows {
            let value = ring::digest::digest(&ring::digest::SHA256, &i.to_be_bytes());
            tx.put(i.to_be_bytes().to_vec(), value.as_ref().repeat(8));
        }
        tx.commit().unwrap();
    }

    #[test]
    fn a_groups_disk_bytes_are_its_own_and_follow_what_it_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        write(&db, 5, 4000);
        write(&db, 7, 1000);
        db.flush();
        let (big, small) = (db.group_disk_bytes(5), db.group_disk_bytes(7));
        assert!(small > 0, "{small}");
        assert!((3 * small..=5 * small).contains(&big), "{big} vs {small}");
        assert_eq!(db.group_disk_bytes(6), 0, "between the two, no rows");
        assert_eq!(db.group_disk_bytes(8), 0, "past both, no rows");
    }

    #[test]
    fn a_dropped_group_frees_its_bytes_once_compacted_and_not_its_neighbours() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        write(&db, 5, 1000);
        write(&db, 6, 1000);
        db.flush();
        let (kept, dropped) = (db.group_disk_bytes(6), db.group_disk_bytes(5));
        db.drop_group(5).unwrap();
        db.flush();
        let cf = db.cf(Column::State).unwrap();
        db.db.compact_range_cf(&cf, None::<&[u8]>, None::<&[u8]>);
        let left = db.group_disk_bytes(5);
        assert!(
            left < dropped / 10,
            "{left} of {dropped} left once compacted"
        );
        let after = db.group_disk_bytes(6);
        assert!((kept / 2..=kept * 2).contains(&after), "{kept} -> {after}");
    }

    #[test]
    fn the_wal_grows_with_writes() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[1; 32]).unwrap();
        let before = db.memory().wal_bytes;
        write(&db, 5, 1000);
        let after = db.memory().wal_bytes;
        assert!(after >= before + 256 * 1000, "{before} -> {after}");
    }

    #[test]
    fn the_wal_is_retired_past_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let budget = MemoryBudget {
            max_wal_bytes: 1024 * 1024,
            ..MemoryBudget::default()
        };
        let db = Db::open_with(dir.path(), &[1; 32], budget, &[]).unwrap();
        let mut written = 0;
        for group in 0..20 {
            write(&db, group, 1000);
            written += 256 * 1000;
        }
        // The flush that retires a file runs in the background.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while db.memory().wal_bytes > written / 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "the WAL kept {} of {written} bytes written",
                db.memory().wal_bytes
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
