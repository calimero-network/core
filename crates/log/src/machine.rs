//! Adapter between openraft's state machine trait and a group's [`Machine`].
//!
//! A machine's state lives in the database ([`GroupState`]); an applied batch
//! commits its writes together with the applied index, so a restart resumes
//! where it stopped instead of replaying the log. A machine that keeps its
//! state in memory ([`Machine::IN_MEMORY`]) is checkpointed with every snapshot
//! instead, and resumes from the last one.
//!
//! Snapshots are files of sealed frames, streamed from a consistent view of
//! the database and never held whole in memory. Installing one writes the next
//! generation of the group's state and switches to it in one batch, so a crash
//! mid-install leaves the previous state intact.

#![allow(
    clippy::result_large_err,
    reason = "openraft's trait signatures fix these error types"
)]

use std::io::{BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LockResult, RwLock, RwLockReadGuard, TryLockError};
use std::time::Instant;

use futures_util::{Stream, StreamExt};
use openraft::storage::{EntryResponder, RaftStateMachine};
use openraft::{EntryPayload, OptionalSend, RaftSnapshotBuilder};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::digest::{DigestAt, Installed, Recorded, StateDigest, DIGEST_EVERY, INSTALLED_META};
use crate::leases::{SnapshotLease, SEAL_RESERVE_BYTES};
use crate::records::{Count, CountAt, COUNT_META};
use crate::sizes::{
    row_bytes, settle_state, stage_state_bytes, StateBytesAt, Tally, STATE_BYTES_META,
};
use crate::steady_file::SteadyFile;
use crate::store::{
    load_generation, off_workers, wait_off_workers, Column, Db, GroupState, StateTx, Transaction,
    GENERATION_META,
};
use crate::types::{
    Bytes, Entry, GroupId, LogId, SnapshotMeta, StorageError, StoredMembership, TypeConfig,
};

/// A snapshot file and the id its frames are sealed under (`frame_aad`), which travels with
/// the file to a node that installs it.
#[derive(Debug)]
pub struct SnapshotFile {
    pub(crate) id: String,
    pub(crate) path: SnapshotLease,
}

/// A group's snapshot as openraft hands it around.
pub enum SnapshotData {
    File(SnapshotFile),
    /// The group's record has no file here, or one too old to send. Never "no snapshot", which
    /// stops a leader's core when a follower needs one: the network has the file sealed first
    /// (`Pending::seal`).
    Pending(Pending),
}

/// A snapshot whose file is still to be sealed.
pub struct Pending {
    state: GroupState,
    /// What the file has to cover.
    through: u64,
    build: Box<dyn FnOnce() -> eyre::Result<()> + Send>,
}

impl Pending {
    /// Seal the file, or wait for the one being sealed; the group then serves it. Given up on
    /// while it waits its turn, it seals nothing; once begun, a seal runs to its end.
    pub(crate) async fn seal(self) -> eyre::Result<()> {
        let state = self.state.clone();
        self.seal_or_wait().await?;
        let index = served(&state.db, state.group)?.map_or(0, |(r, _)| index_of(&r.meta));
        state.flags.fresh_from.sealed(index);
        Ok(())
    }

    async fn seal_or_wait(self) -> eyre::Result<()> {
        let flags = Arc::clone(&self.state.flags);
        let (turn, place) = loop {
            eyre::ensure!(!self.waits_to_retry(), "the last seal failed just now");
            // Listened for before the look, so a file recorded in between is not missed.
            let recorded = flags.file_recorded.notified();
            tokio::pin!(recorded);
            let _first = recorded.as_mut().enable();
            if self.is_sealed()? {
                return Ok(());
            }
            let place = tokio::select! {
                place = Arc::clone(&self.state.db.seals).acquire_owned() => place?,
                () = recorded => continue,
            };
            if let Ok(turn) = Arc::clone(&flags.sealing).try_lock_owned() {
                break (turn, place);
            }
            // Never one while waiting for the other: a build of this group needs the turn, and
            // other groups the place.
            drop(place);
            drop(flags.sealing.lock().await);
        };
        if self.is_sealed()? {
            return Ok(());
        }
        // Again: the seal before this one may have failed while this one waited for its place.
        eyre::ensure!(!self.waits_to_retry(), "the last seal failed just now");
        tokio::task::spawn_blocking(move || {
            let _held = (turn, place);
            let sealed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(self.build))
                .unwrap_or_else(|p| {
                    eyre::bail!("the seal panicked: {}", panic_message(p.as_ref()))
                });
            flags.seal_retry.note(sealed.is_err());
            sealed
        })
        .await?
    }

    /// Whether a seal of the group failed so lately that none is tried yet.
    pub(crate) fn waits_to_retry(&self) -> bool {
        self.state.flags.seal_retry.waits()
    }

    fn is_sealed(&self) -> eyre::Result<bool> {
        let there = served(&self.state.db, self.state.group)?;
        Ok(there.is_some_and(|(r, f)| f.is_some() && index_of(&r.meta) >= self.through))
    }
}

fn index_of(meta: &SnapshotMeta) -> u64 {
    meta.last_log_id.map_or(0, |l| l.index)
}

/// A snapshot with its meta.
pub type Snapshot = openraft::alias::SnapshotOf<TypeConfig, SnapshotData>;

/// What a group replicates. The engine calls `apply` on every node, in log
/// order, with the committed command bytes; the output goes back to the writer.
pub trait Machine: Send + Sync + 'static {
    /// The machine keeps its state in memory: it is persisted only with
    /// snapshots ([`Machine::snapshot`]), and a restart replays the log from
    /// the last one. Otherwise the state is the group's [`GroupState`].
    const IN_MEMORY: bool = false;

    /// The group's durable state, handed over once before anything else.
    fn attach(&mut self, _state: GroupState) {}

    /// Apply one committed command, writing through `state`. Must not fail: a
    /// command that cannot be applied is recorded as a failure inside the
    /// machine's own output.
    fn apply(&mut self, index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8>;

    /// The batch of the entries applied since the last call committed: their writes are the
    /// group's rows now, and the batch's [`StateTx`] is gone. A machine that keeps an entry's
    /// writes in memory for the later entries of its batch to read (the node's system machine)
    /// lets them go here. A batch that fails to commit is never followed by this, but by
    /// [`Machine::restore`].
    fn committed(&mut self) {}

    /// An in-memory machine's whole state. Unused otherwise.
    ///
    /// An error fails the snapshot build (or the import that checkpoints it), which
    /// stops the group where it happened: a checkpoint or snapshot of no bytes would
    /// otherwise be served to lagging nodes and learners, and fail on them instead,
    /// far from the cause.
    fn snapshot(&self) -> eyre::Result<Vec<u8>> {
        Ok(Vec::new())
    }

    /// An in-memory machine: replace the whole state with `data`, or with the
    /// state it starts with when `data` is empty (its group stopped before its
    /// first checkpoint). Otherwise `data` is empty and the machine re-reads
    /// everything it holds from its [`GroupState`] (after a restart, a snapshot
    /// install, or its group's Raft core stopping, when what it applied in
    /// memory may be ahead of the disk).
    fn restore(&mut self, data: &[u8]) -> eyre::Result<()>;

    /// A copy of this machine that reads `state` (the group's state with the rows of entries
    /// not yet committed over it), for building and applying entries ahead of the log
    /// ([`crate::Group::propose_pipelined`]). Applying to it must change nothing the group's
    /// own machine or its readers see: no events to subscribers, no shared counters. `None`:
    /// the machine does not pipeline, and `propose_pipelined` proposes one at a time.
    fn fork(&self, _state: GroupState) -> Option<Self>
    where
        Self: Sized,
    {
        None
    }
}

/// The applied state of a group, shared between the Raft core and readers.
pub struct Applied<M> {
    pub machine: M,
    pub last_applied: Option<LogId>,
    /// When this node applied it, unless it did so before it started or took it from a snapshot.
    pub(crate) applied_at: Option<Instant>,
    pub membership: StoredMembership,
    /// The digest of a disk machine's state rows at `last_applied`
    /// ([`crate::digest`]); the empty digest for an in-memory machine.
    pub digest: StateDigest,
    /// The bytes of the state's rows ([`crate::sizes`]); an in-memory machine's are its
    /// checkpoint's, which the disk alone keeps.
    pub(crate) size: Tally,
    /// Its digests at the latest indexes that are multiples of
    /// [`crate::digest::DIGEST_EVERY`] this node applied, oldest first.
    pub recorded: Recorded,
    /// From which index on a disk machine's state came from its entries ([`Installed`]), when known.
    pub(crate) installed: Option<Installed>,
}

impl<M> Applied<M> {
    #[must_use]
    pub fn applied_index(&self) -> u64 {
        self.last_applied.map_or(0, |l| l.index)
    }

    pub(crate) fn digest_at(&self) -> DigestAt {
        DigestAt {
            index: self.applied_index(),
            digest: self.digest,
        }
    }
}

pub type Shared<M> = Arc<RwLock<Applied<M>>>;

/// Read a group's applied state from async code, without holding an async worker
/// while it waits. An apply holds the write lock while its batch commits, so no
/// reader sees a state the disk does not hold, and that commit queues behind any
/// other write's fsync (RocksDB writes in groups): a reader that waited for the
/// lock on a worker stopped the worker, every group's heartbeats with it, for as
/// long as the disk took. A free lock is taken at once; a held one is waited for
/// through [`wait_off_workers`]. Regression:
/// `a_state_read_waiting_for_an_apply_behind_the_disk_leaves_the_worker_free`.
pub(crate) fn read_applied<M>(
    shared: &RwLock<Applied<M>>,
) -> LockResult<RwLockReadGuard<'_, Applied<M>>> {
    match shared.try_read() {
        Ok(st) => Ok(st),
        Err(TryLockError::Poisoned(p)) => Err(p),
        Err(TryLockError::WouldBlock) => wait_off_workers(|| shared.read()),
    }
}

/// Where a group stands, committed with the state it describes.
#[derive(Clone, Default, Serialize, Deserialize)]
struct AppliedMeta {
    last_applied: Option<LogId>,
    membership: StoredMembership,
}

/// The last entry `group`'s stored state holds.
pub(crate) fn last_applied(db: &Db, group: GroupId) -> eyre::Result<Option<LogId>> {
    let applied: Option<AppliedMeta> = db.get_meta(group, "applied")?;
    Ok(applied.and_then(|a| a.last_applied))
}

/// The snapshot a group can serve, the id its frames are sealed under, and the file that
/// holds it.
#[derive(Clone, Serialize, Deserialize)]
struct SnapshotRecord {
    meta: SnapshotMeta,
    id: String,
    file: String,
    /// The bytes of the state's rows it holds. `None` in a record of a release without it,
    /// which in turn reads past the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    /// The digest the node kept of that state as it applied, which the rows of the file should sum
    /// to. `None` where it kept none, and in a record of a release without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    digest: Option<StateDigest>,
}

/// The group meta row the state digest at the applied index lives in
/// ([`DigestAt`]), committed with every batch that moves it.
pub(crate) const DIGEST_META: &str = "digest";

/// The `meta` row there from a replace until its state is handed on ([`crate::Group::hand_on_replaced`]).
pub(crate) const REPLACED_META: &str = "replaced";

/// Where the state `generation` came from, as recorded. One that a release without the row left
/// came from here on: it lies at or after any snapshot that release installed, and after a state that
/// it put in place. One nothing was applied to yet is built from the group's first entry, unless it
/// was put in place. With `changed` its rows may not be the ones that were proven.
fn load_installed(
    db: &Db,
    group: GroupId,
    generation: u32,
    applied: Option<LogId>,
    changed: bool,
) -> eyre::Result<Installed> {
    let row = db.get_meta::<Installed>(group, INSTALLED_META)?;
    let from = match row.filter(|from| from.generation == generation) {
        Some(from) if changed && from.proven.is_some() => Installed::new(from.index, generation),
        Some(from) => return Ok(from),
        None => {
            let applied = applied.map_or(0, |at| at.index.max(1));
            let index = applied + u64::from(row.is_some());
            Installed::new(index.max(u64::from(generation > 0)), generation)
        }
    };
    let mut tx = Transaction::default();
    db.stage_meta(&mut tx, group, INSTALLED_META, &from)?;
    db.commit(&tx, false)?;
    Ok(from)
}

/// The digest and size of a group generation's state rows, taken from all of them: for a
/// state whose stored digest is missing or stale.
fn totals_of_rows(db: &Db, group: GroupId, generation: u32) -> eyre::Result<(StateDigest, u64)> {
    let (mut d, mut bytes) = (StateDigest::default(), 0);
    db.scan_state(group, generation, &[], |k, v| {
        let (k, v) = db.portable(group, k, v);
        d = d.plus(StateDigest::of_row(&k, &v));
        bytes += row_bytes(&k, &v);
        Ok(true)
    })?;
    Ok((d, bytes))
}

/// Stage how many ordered rows a state holds at `index`; a node that orders none keeps no count.
fn stage_count(
    db: &Db,
    tx: &mut Transaction,
    group: GroupId,
    index: u64,
    count: Count,
) -> eyre::Result<()> {
    if db.ordered_tags.is_empty() {
        return Ok(());
    }
    db.stage_meta(tx, group, COUNT_META, &CountAt { index, count })
}

/// The state row an in-memory machine's checkpoint lives in (and so where a
/// snapshot file holds that machine's whole state).
pub const CHECKPOINT_KEY: &[u8] = b"\0calimero.log.checkpoint";

/// The snapshot file format this release writes, and the only one it reads: the number in the
/// file's first line, `CALIMERO-SNAPSHOT-V1-<format>\n`. Format 1 frames sealed rows of
/// store format 1 (`format::STORE_FORMAT`), a row spanning frames as `PIECE`s. 1.0.0 started the
/// numbering again under a new first line: a release candidate's file (`CALIMERO-SNAPSHOT-<n>`,
/// formats 1 to 6) is refused as from before 1.0.0's cutover, backups included. A change to the
/// framing, or to the rows a snapshot carries, raises it and keeps a reader for the format before
/// ([Format versions](https://calimero-network.github.io/core/protocol/storage/#format-versions)).
pub const SNAPSHOT_FORMAT: u32 = 1;
/// A row entry whose value length has this bit set is a piece of the row: the next entry,
/// under the same key, continues it (a frame's values are far below 2 GiB).
const PIECE: u32 = 1 << 31;
/// The first line of a snapshot file, before its format number.
const SNAPSHOT_MAGIC_PREFIX: &[u8] = b"CALIMERO-SNAPSHOT-V1-";
/// The first line of a release candidate's snapshot file (before 1.0.0) is this, then its format
/// number; it is also the start of [`SNAPSHOT_MAGIC_PREFIX`].
const PRE_1_0_MAGIC_PREFIX: &[u8] = b"CALIMERO-SNAPSHOT-";
/// The longest format number a first line may carry (a `u32`).
const MAX_FORMAT_DIGITS: usize = 10;
/// Rows per frame stop growing past this many plaintext bytes.
const FRAME_BYTES: usize = 1024 * 1024;
/// A frame is refused past this size when read back (smaller in this crate's tests, so a
/// state past it is cheap to build).
const MAX_FRAME_BYTES: usize = if cfg!(test) {
    4 * 1024 * 1024
} else {
    64 * 1024 * 1024
};
/// A row (key, value and their lengths) larger than this is written in pieces of
/// [`FRAME_BYTES`] across frames (format 2): whole, its frame could pass [`MAX_FRAME_BYTES`]
/// once sealed.
const MAX_WHOLE_ROW_BYTES: usize = MAX_FRAME_BYTES - FRAME_BYTES;
/// Rows written per batch while installing a snapshot.
const INSTALL_BATCH_BYTES: usize = 4 * 1024 * 1024;
/// Builds that may be thrown away because an install or a replace switched
/// the group's state while their file was written, before a build holds off
/// installs and replaces for its whole length ([`StateMachine::build`]).
const BUILDS_BEFORE_HOLDING_INSTALLS: usize = 2;

fn io(e: impl std::fmt::Display) -> StorageError {
    std::io::Error::other(e.to_string())
}

/// The machine could not apply an entry; any other error of a batch is the store's.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct NotApplied(String);

/// `why` an entry was not applied: the store's error where that could not read a row.
fn not_applied(unreadable: bool, why: String) -> StorageError {
    if unreadable {
        io(why)
    } else {
        std::io::Error::other(NotApplied(why))
    }
}

/// The rows a state was replaced with are not ones the machine can start from.
#[derive(Debug, thiserror::Error)]
#[error("the machine does not start from this state")]
struct NotRestored;

fn frame_aad(group: GroupId, snapshot_id: &str, n: u64, last: bool) -> Vec<u8> {
    let mut a = b"calimero.log.snapshot-frame".to_vec();
    a.extend_from_slice(&group.to_be_bytes());
    a.extend_from_slice(&n.to_be_bytes());
    a.push(u8::from(last));
    a.extend_from_slice(snapshot_id.as_bytes());
    a
}

fn put_u32(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_be_bytes());
}

fn take<'a>(buf: &mut &'a [u8], n: usize) -> eyre::Result<&'a [u8]> {
    if buf.len() < n {
        eyre::bail!("snapshot frame is truncated");
    }
    let (head, rest) = buf.split_at(n);
    *buf = rest;
    Ok(head)
}

fn take_u32(buf: &mut &[u8]) -> eyre::Result<usize> {
    let b = take(buf, 4)?;
    Ok(u32::from_be_bytes(b.try_into()?) as usize)
}

/// Write a snapshot file: the magic, then frames of `(key, sealed row)` pairs,
/// each frame sealed and bound to its group, snapshot, position and whether it
/// is the last, so a frame cannot be moved, dropped or cut off unnoticed.
struct FrameWriter<'a> {
    frames: &'a crate::store::Sealer,
    group: GroupId,
    id: String,
    out: BufWriter<SteadyFile>,
    buf: Vec<u8>,
    rows: u32,
    n: u64,
}

impl FrameWriter<'_> {
    fn row(&mut self, key: &[u8], sealed: &[u8]) -> eyre::Result<()> {
        let size = 8 + key.len() + sealed.len();
        // A large row starts a frame of its own, so a whole one stays under the cap.
        if size > FRAME_BYTES && !self.buf.is_empty() {
            self.flush(false)?;
        }
        if size <= MAX_WHOLE_ROW_BYTES {
            return self.entry(key, sealed, false);
        }
        let mut pieces = sealed.chunks(FRAME_BYTES).peekable();
        while let Some(piece) = pieces.next() {
            self.entry(key, piece, pieces.peek().is_some())?;
        }
        Ok(())
    }

    /// One entry: a whole row, or a piece of one that the next entry continues (`more`).
    fn entry(&mut self, key: &[u8], value: &[u8], more: bool) -> eyre::Result<()> {
        put_u32(&mut self.buf, key.len());
        self.buf.extend_from_slice(key);
        let len = u32::try_from(value.len())?;
        self.buf
            .extend_from_slice(&(if more { len | PIECE } else { len }).to_be_bytes());
        self.buf.extend_from_slice(value);
        self.rows += 1;
        if self.buf.len() >= FRAME_BYTES {
            self.flush(false)?;
        }
        Ok(())
    }

    fn flush(&mut self, last: bool) -> eyre::Result<()> {
        let mut plain = self.rows.to_be_bytes().to_vec();
        plain.append(&mut self.buf);
        let sealed = self
            .frames
            .seal(&frame_aad(self.group, &self.id, self.n, last), &plain)?;
        self.out.write_all(&[u8::from(last)])?;
        self.out
            .write_all(&u32::try_from(sealed.len())?.to_be_bytes())?;
        self.out.write_all(&sealed)?;
        self.n += 1;
        self.rows = 0;
        Ok(())
    }

    fn finish(mut self) -> eyre::Result<()> {
        self.flush(true)?;
        let file = self.out.into_inner().map_err(|e| eyre::eyre!("{e}"))?;
        file.sync_all()?;
        Ok(())
    }
}

/// The first line of a snapshot file this release writes.
fn first_line() -> Vec<u8> {
    [
        SNAPSHOT_MAGIC_PREFIX,
        format!("{SNAPSHOT_FORMAT}\n").as_bytes(),
    ]
    .concat()
}

/// The first line of a snapshot file: its format number. Anything else is not a snapshot file.
fn read_format(r: &mut impl Read) -> eyre::Result<u32> {
    let not_a_snapshot = || eyre::eyre!("not a snapshot file");
    let mut shared = [0; PRE_1_0_MAGIC_PREFIX.len()];
    r.read_exact(&mut shared).map_err(|_| not_a_snapshot())?;
    if shared != PRE_1_0_MAGIC_PREFIX {
        return Err(not_a_snapshot());
    }
    let mut rest = [0; SNAPSHOT_MAGIC_PREFIX.len() - PRE_1_0_MAGIC_PREFIX.len()];
    r.read_exact(&mut rest[..1]).map_err(|_| not_a_snapshot())?;
    if rest[0].is_ascii_digit() {
        eyre::bail!(
            "a snapshot file from a release before 1.0.0, whose hard cutover reads no earlier \
             snapshot or backup; this release reads snapshot format {SNAPSHOT_FORMAT} only"
        );
    }
    r.read_exact(&mut rest[1..]).map_err(|_| not_a_snapshot())?;
    if rest != SNAPSHOT_MAGIC_PREFIX[PRE_1_0_MAGIC_PREFIX.len()..] {
        return Err(not_a_snapshot());
    }
    let mut digits = String::new();
    loop {
        let mut b = [0_u8; 1];
        r.read_exact(&mut b).map_err(|_| not_a_snapshot())?;
        match b[0] {
            b'\n' if !digits.is_empty() => break,
            d @ b'0'..=b'9' if digits.len() < MAX_FORMAT_DIGITS => digits.push(char::from(d)),
            _ => return Err(not_a_snapshot()),
        }
    }
    digits.parse().map_err(|_| not_a_snapshot())
}

/// Read a snapshot file back, frame by frame: `f(key, sealed row)`.
fn read_frames(
    frames: &crate::store::Sealer,
    group: GroupId,
    id: &str,
    file: impl Read,
    mut f: impl FnMut(&[u8], &[u8]) -> eyre::Result<()>,
) -> eyre::Result<()> {
    let mut r = BufReader::new(file);
    let format = read_format(&mut r)?;
    if format > SNAPSHOT_FORMAT {
        eyre::bail!(
            "snapshot file format {format}, which a later release wrote; this release reads \
             snapshot format {SNAPSHOT_FORMAT}"
        );
    }
    if format < SNAPSHOT_FORMAT {
        eyre::bail!(
            "snapshot file format {format}; this release reads snapshot format \
             {SNAPSHOT_FORMAT} only"
        );
    }
    // The row whose pieces are being read: its key and its value so far.
    let mut pending: Option<(Vec<u8>, Vec<u8>)> = None;
    let mut n = 0_u64;
    loop {
        let mut head = [0_u8; 5];
        r.read_exact(&mut head)
            .map_err(|_| eyre::eyre!("snapshot ends before its last frame"))?;
        let last = match head[0] {
            0 => false,
            1 => true,
            _ => eyre::bail!("bad snapshot frame"),
        };
        let len = u32::from_be_bytes(head[1..].try_into()?) as usize;
        if len > MAX_FRAME_BYTES {
            eyre::bail!("snapshot frame of {len} bytes is too large");
        }
        let mut sealed = vec![0; len];
        r.read_exact(&mut sealed)?;
        let plain = frames.open(&frame_aad(group, id, n, last), &sealed)?;
        let mut buf = plain.as_slice();
        let rows = u32::from_be_bytes(take(&mut buf, 4)?.try_into()?);
        for _ in 0..rows {
            let klen = take_u32(&mut buf)?;
            let key = take(&mut buf, klen)?;
            let raw = u32::from_be_bytes(take(&mut buf, 4)?.try_into()?);
            let more = raw & PIECE != 0;
            let vlen = raw & !PIECE;
            let value = take(&mut buf, vlen as usize)?;
            match pending.take() {
                None if !more => f(key, value)?,
                None => pending = Some((key.to_vec(), value.to_vec())),
                Some((k, mut v)) => {
                    if k != key {
                        eyre::bail!("a snapshot row's pieces name different keys");
                    }
                    v.extend_from_slice(value);
                    if more {
                        pending = Some((k, v));
                    } else {
                        f(&k, &v)?;
                    }
                }
            }
        }
        if !buf.is_empty() {
            eyre::bail!("snapshot frame has trailing bytes");
        }
        n += 1;
        if last {
            if pending.is_some() {
                eyre::bail!("snapshot ends inside a row");
            }
            let mut rest = [0_u8; 1];
            if r.read(&mut rest)? != 0 {
                eyre::bail!("snapshot has bytes past its last frame");
            }
            return Ok(());
        }
    }
}

/// Read a group's applied state from the disk into `st`: the index and
/// membership its last committed batch (or checkpoint) recorded, and the
/// machine's state as of then.
fn load<M: Machine>(db: &Db, state: &GroupState, st: &mut Applied<M>) -> eyre::Result<()> {
    let applied: AppliedMeta = db.get_meta(state.group(), "applied")?.unwrap_or_default();
    if M::IN_MEMORY {
        st.machine
            .restore(&state.get(CHECKPOINT_KEY).unwrap_or_default())?;
    } else {
        st.machine.restore(&[])?;
    }
    st.last_applied = applied.last_applied;
    st.applied_at = None;
    st.membership = applied.membership;
    // What was recorded in memory may be of batches that never committed.
    st.recorded.clear();
    let (group, index) = (state.group(), st.applied_index());
    let generation = state.generation.load(Ordering::Acquire);
    if !db.ordered_tags.is_empty() {
        let kept = db.get_meta::<CountAt>(group, COUNT_META)?;
        let count = match kept.filter(|k| k.index == index) {
            Some(k) => k.count,
            None => db.count_records(group, generation)?,
        };
        state.flags.set_records(count);
    }
    let kept = db.size_row::<StateBytesAt>(group, STATE_BYTES_META)?;
    let mut bytes = kept.filter(|k| k.index == index).map(|k| k.bytes);
    if M::IN_MEMORY {
        st.digest = StateDigest::default();
        if bytes.is_none() {
            // One row, the checkpoint read above.
            bytes = Some(totals_of_rows(db, group, generation)?.1);
        }
    } else {
        let stored = db.get_meta::<DigestAt>(group, DIGEST_META)?;
        let current = stored.filter(|d| d.index == index);
        match current {
            Some(d) => st.digest = d.digest,
            None => {
                // Rows changed outside the log (`StateTx::commit`), or kept by a
                // release before the digest: taken from the rows once.
                let (digest, counted) = totals_of_rows(db, group, generation)?;
                (st.digest, bytes) = (digest, Some(counted));
                tracing::info!(
                    group,
                    index,
                    had = stored.is_some(),
                    "the state digest was taken from the rows"
                );
            }
        }
        let (applied, changed) = (applied.last_applied, current.is_none());
        st.installed = Some(load_installed(db, group, generation, applied, changed)?);
    }
    // Not known, the state may be large: counted once the group runs.
    st.size = bytes.map_or_else(|| st.size.forget(), |b| st.size.reset(b));
    if kept != bytes.map(|bytes| StateBytesAt { index, bytes }) {
        let mut tx = Transaction::default();
        stage_state_bytes(db, &mut tx, group, index, st.size)?;
        db.commit(&tx, false)?;
    }
    Ok(())
}

/// Drop what a group applied in memory and read its state from the disk
/// again: after its Raft core stopped, memory may hold a batch that never
/// committed, or half an entry a panicking machine left. The group then
/// serves (and its next core builds on) only what the disk holds, as a
/// replica that lags would, and its applied index says so: a read that waits
/// for an index ([`crate::Group::wait_applied`]) waits for the new core to
/// apply it again.
pub(crate) fn reload<M: Machine>(
    db: &Db,
    state: &GroupState,
    st: &mut Applied<M>,
    applied_tx: &watch::Sender<u64>,
) -> eyre::Result<()> {
    state.begin_install();
    let generation = load_generation(db, state.group())?;
    state.generation.store(generation, Ordering::Release);
    load(db, state, st)?;
    state.end_install();
    let _previous = applied_tx.send_replace(st.applied_index());
    Ok(())
}

/// What a panic in a machine's apply carried, for the log.
fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic".to_owned())
}

/// openraft state machine over a [`Machine`].
pub struct StateMachine<M: Machine> {
    group: GroupId,
    db: Arc<Db>,
    state: GroupState,
    shared: Shared<M>,
    applied_tx: Arc<watch::Sender<u64>>,
    snapshots_built: u64,
    /// Until when a file waits for the state to be as of an entry replicas keep a digest of.
    digest_by: Option<Instant>,
}

impl<M: Machine> Clone for StateMachine<M> {
    /// Another handle on the same group state, to run disk work on tokio's
    /// blocking pool (`crate::store::off_workers`).
    fn clone(&self) -> Self {
        Self {
            group: self.group,
            db: Arc::clone(&self.db),
            state: self.state.clone(),
            shared: Arc::clone(&self.shared),
            applied_tx: Arc::clone(&self.applied_tx),
            snapshots_built: self.snapshots_built,
            digest_by: self.digest_by,
        }
    }
}

impl<M: Machine> StateMachine<M> {
    /// Open a group's state: resume a disk machine where it stopped, restore
    /// an in-memory one from its last checkpoint, and bring in a state left by
    /// the previous storage format.
    pub fn open(
        group: GroupId,
        db: Arc<Db>,
        mut machine: M,
        applied_tx: Arc<watch::Sender<u64>>,
    ) -> eyre::Result<Self> {
        let generation = load_generation(&db, group)?;
        // A crash mid-install leaves rows of a generation never switched to.
        db.drop_other_generations(group, generation)?;
        db.settle_records(group, generation)?;
        let state = GroupState::new(Arc::clone(&db), group, generation);
        machine.attach(state.clone());
        let mut applied = Applied {
            machine,
            last_applied: None,
            applied_at: None,
            membership: StoredMembership::default(),
            digest: StateDigest::default(),
            size: Tally::default(),
            recorded: Recorded::default(),
            installed: None,
        };
        load(&db, &state, &mut applied)?;
        if let Some((at, _)) = last_snapshot(&db, group)? {
            state.flags.reported.store(at, Ordering::Release);
        }
        let _ = applied_tx.send(applied.applied_index());
        Ok(Self::reopened(
            group,
            db,
            state,
            Arc::new(RwLock::new(applied)),
            applied_tx,
        ))
    }

    /// The state machine of a group whose applied state `shared` already holds
    /// what the disk does ([`reload`]): what a stopped group's new Raft core
    /// runs on.
    pub(crate) fn reopened(
        group: GroupId,
        db: Arc<Db>,
        state: GroupState,
        shared: Shared<M>,
        applied_tx: Arc<watch::Sender<u64>>,
    ) -> Self {
        Self {
            group,
            db,
            state,
            shared,
            applied_tx,
            snapshots_built: 0,
            digest_by: None,
        }
    }

    /// Apply `entries` and commit their writes with the index they bring the
    /// state to: the outputs, that index (0: none), and the digests recorded on
    /// the way. A machine that panics fails the batch, as a write the disk
    /// refused does.
    fn apply_batch(
        &self,
        st: &mut Applied<M>,
        entries: impl IntoIterator<Item = Entry>,
    ) -> Result<(Vec<Bytes>, u64, Vec<DigestAt>), StorageError> {
        let mut out = Vec::new();
        let mut last = 0;
        let mut tx = StateTx::at(&self.state, st.digest);
        let mut recorded = Vec::new();
        for entry in entries {
            st.last_applied = Some(entry.log_id);
            last = entry.log_id.index;
            match entry.payload {
                EntryPayload::Blank => out.push(Bytes::default()),
                EntryPayload::Normal(cmd) => {
                    let machine = &mut st.machine;
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        machine.apply(entry.log_id.index, &cmd.0, &mut tx)
                    }))
                    .map_err(|p| {
                        let why = panic_message(p.as_ref());
                        let why = format!("the machine panicked applying entry {last}: {why}");
                        not_applied(tx.store_failed(), why)
                    })?;
                    out.push(Bytes(r));
                }
                EntryPayload::Membership(m) => {
                    st.membership = StoredMembership::new(Some(entry.log_id), m);
                    out.push(Bytes::default());
                }
            }
            // A machine that could not apply an entry (one it cannot decode,
            // a row it cannot read) stops the group there: applying what
            // follows would build on a state the other nodes do not have.
            if tx.failed() {
                break;
            }
            // Each entry's digest, wherever the batches split: replicas meet
            // at the same indexes.
            if !M::IN_MEMORY && last.is_multiple_of(DIGEST_EVERY) {
                recorded.push(DigestAt {
                    index: last,
                    digest: st.digest.plus(tx.digest_delta()),
                });
            }
        }
        let digest = st.digest.plus(tx.digest_delta());
        let size = st.size.plus(tx.size_change()).checked("state", &self.state);
        let records = tx.records();
        // The batch's writes and the index they bring the state to land
        // together; readers, held off by the lock, see neither until then.
        let mut batch = Transaction::default();
        let unreadable = tx.store_failed();
        (tx.into_batch(&mut batch)).map_err(|e| not_applied(unreadable, e.to_string()))?;
        if !M::IN_MEMORY && last > 0 {
            stage_state_bytes(&self.db, &mut batch, self.group, last, size).map_err(io)?;
            stage_count(&self.db, &mut batch, self.group, last, records).map_err(io)?;
            self.db
                .stage_meta(
                    &mut batch,
                    self.group,
                    DIGEST_META,
                    &DigestAt {
                        index: last,
                        digest,
                    },
                )
                .map_err(io)?;
            self.db
                .stage_meta(
                    &mut batch,
                    self.group,
                    "applied",
                    &AppliedMeta {
                        last_applied: st.last_applied,
                        membership: st.membership.clone(),
                    },
                )
                .map_err(io)?;
        }
        #[cfg(feature = "testing")]
        if self.db.apply_fails(self.group) {
            return Err(io("an injected write error (testing::fail_applies)"));
        }
        // Not synced: the entries are in the synced log, so a lost batch is
        // re-applied from there.
        if !self.db.losing_unsynced(self.group) {
            self.db.commit(&batch, false).map_err(io)?;
        }
        self.state.flags.set_records(records);
        st.machine.committed();
        if !M::IN_MEMORY {
            st.digest = digest;
            st.size = size;
            let now = Instant::now();
            for at in &recorded {
                st.recorded.record(*at, now);
            }
        }
        Ok((out, last, recorded))
    }

    #[must_use]
    pub fn shared(&self) -> Shared<M> {
        Arc::clone(&self.shared)
    }

    /// The group's durable state.
    #[must_use]
    pub fn state(&self) -> GroupState {
        self.state.clone()
    }

    fn snapshot_path(&self, name: &str) -> PathBuf {
        self.db.snapshot_dir.join(name)
    }

    /// Build a snapshot of the applied state and record it as the one the
    /// group serves.
    ///
    /// openraft runs a build beside the installs and applies of its state
    /// machine worker, so an install (or a replace) can switch the group's
    /// state while a build writes its file. A build whose generation was
    /// switched meanwhile is of a state the group no longer holds: it is
    /// thrown away and built again, and the record the install left stands.
    /// After [`BUILDS_BEFORE_HOLDING_INSTALLS`] such builds, the next one holds
    /// off installs and replaces while it runs. Never an error for this:
    /// openraft treats a failed build as fatal to the group's Raft core.
    fn build(&mut self) -> eyre::Result<Snapshot> {
        for _ in 0..BUILDS_BEFORE_HOLDING_INSTALLS {
            let (record, file, generation) = self.write_snapshot()?;
            #[cfg(feature = "testing")]
            self.db
                .pause_build(self.group, crate::testing::BuildPoint::Record);
            let held = self.state.lock_snapshot_record();
            self.refuse_if_removed()?;
            if self.state.generation.load(Ordering::Acquire) == generation {
                return self.serve_built(record, file);
            }
            drop(held);
        }
        // Installs or replaces keep switching the state under the builds: this
        // one holds them off (and the applies queued behind an install on
        // openraft's worker) until it is recorded.
        let state = self.state.clone();
        let _held = state.lock_snapshot_record();
        let (record, file, _) = self.write_snapshot()?;
        self.serve_built(record, file)
    }

    /// Has files wait until `by` for a state as of an entry replicas keep a digest of.
    pub(crate) const fn at_digest(mut self, by: Option<Instant>) -> Self {
        self.digest_by = by;
        self
    }

    /// The applied state as a file is to hold it ([`Self::at_digest`]).
    fn read_to_seal(&self) -> eyre::Result<std::sync::RwLockReadGuard<'_, Applied<M>>> {
        loop {
            let st = self.shared.read().map_err(|e| eyre::eyre!("{e}"))?;
            let at = st.last_applied.map_or(0, |l| l.index);
            let waits = self.digest_by.is_some_and(|by| Instant::now() < by);
            if !waits || at.is_multiple_of(DIGEST_EVERY) {
                return Ok(st);
            }
            drop(st);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Write a snapshot file of the applied state: its record, the file, and the state
    /// generation it holds the rows of.
    fn write_snapshot(&mut self) -> eyre::Result<(SnapshotRecord, SnapshotLease, u32)> {
        self.snapshots_built += 1;
        #[cfg(feature = "testing")]
        self.db
            .pause_build(self.group, crate::testing::BuildPoint::Read);
        // Under the read lock no batch applies and no install or replace
        // switches the generation (each does under the write lock), so the
        // generation, the meta below and the view the scan pins are one state.
        // The scan's view is pinned when it opens, before the guard drops, so
        // the lock is not held while the file is written, and an install that
        // then drops this generation's rows does not take them from the view.
        let st = self.read_to_seal()?;
        // Removed meanwhile: its rows and files are gone, and nothing (an
        // in-memory machine's checkpoint below, a file) is written again.
        // Under the read lock, so the removal cannot happen between this and
        // the checkpoint.
        self.refuse_if_removed()?;
        let generation = self.state.generation.load(Ordering::Acquire);
        let mut record = self.stand(&st, generation)?;
        let file = self.db.leases.create(self.snapshot_path(&record.file));
        let mut out = BufWriter::new(SteadyFile::create(&file)?);
        out.write_all(&first_line())?;
        let mut w = FrameWriter {
            frames: &self.db.snapshot_sealer,
            group: self.group,
            id: record.id.clone(),
            out,
            buf: Vec::new(),
            rows: 0,
            n: 0,
        };
        let prefix = crate::store::state_prefix(self.group, generation);
        let (then, mut bytes) = (st.size, 0);
        let mut guard = Some(st);
        self.db.scan_uncached(Column::State, &prefix, |k, v| {
            // The view is open: let applies continue.
            drop(guard.take());
            let Some(key) = k.strip_prefix(prefix.as_slice()) else {
                return Ok(false);
            };
            // In the shape every node reads; sealed in the file, which may leave this disk.
            let (key, v) = self.db.portable(self.group, key, v);
            let sealed = self.db.seal_state(self.group, &key, &v)?;
            w.row(&key, &sealed)?;
            bytes += row_bytes(&key, &v);
            Ok(true)
        })?;
        drop(guard);
        w.finish()?;
        if !M::IN_MEMORY && then.known() != Some(bytes) {
            settle_state(&self.state, &self.shared, bytes, then, &|| false)?;
        }
        record.bytes = Some(bytes);
        Ok((record, file, generation))
    }

    /// The record of a snapshot of `st`, in `generation`, its file still to be written. An
    /// in-memory machine's state is checkpointed with it.
    fn stand(&self, st: &Applied<M>, generation: u32) -> eyre::Result<SnapshotRecord> {
        let last = st.last_applied;
        let meta = SnapshotMeta {
            last_log_id: last,
            last_membership: st.membership.clone(),
        };
        let id = format!(
            "{}-{}-{}",
            last.map_or(0, |l| l.index),
            self.snapshots_built,
            hex_id()
        );
        if M::IN_MEMORY {
            let mut batch = Transaction::default();
            let checkpoint = st.machine.snapshot().map_err(|e| {
                tracing::error!(group = self.group, error = %e,
                    "the machine could not serialize its state: no snapshot is built");
                e
            })?;
            self.db.stage_state(
                &mut batch,
                self.group,
                generation,
                CHECKPOINT_KEY,
                Some(&checkpoint),
            )?;
            let size = Tally::of(row_bytes(CHECKPOINT_KEY, &checkpoint));
            stage_state_bytes(
                &self.db,
                &mut batch,
                self.group,
                last.map_or(0, |l| l.index),
                size,
            )?;
            self.db.stage_meta(
                &mut batch,
                self.group,
                "applied",
                &AppliedMeta {
                    last_applied: last,
                    membership: st.membership.clone(),
                },
            )?;
            self.db.commit(&batch, true)?;
        }
        Ok(SnapshotRecord {
            meta,
            file: format!("g{}-{id}.snap", self.group),
            id,
            bytes: self.db.state_bytes(self.group)?,
            digest: (!M::IN_MEMORY).then_some(st.digest),
        })
    }

    /// Record the applied state as the group's snapshot with no file: all openraft needs to cut
    /// the log. A file is sealed when someone needs one ([`Pending::seal`]).
    fn record_point(&mut self) -> eyre::Result<Snapshot> {
        self.snapshots_built += 1;
        let state = self.state.clone();
        let _held = state.lock_snapshot_record();
        let record = {
            let st = self.shared.read().map_err(|e| eyre::eyre!("{e}"))?;
            self.refuse_if_removed()?;
            self.stand(&st, state.generation.load(Ordering::Acquire))?
        };
        let (record, file) = self.keep_snapshot(record, None)?;
        Ok(self.as_snapshot(record, file))
    }

    /// Whether a file newer than `old` leaves the log its room. A size that cannot be read is no
    /// reason to seal none.
    fn has_room_to_seal(&self, old: &std::path::Path) -> bool {
        let (Ok(Some(state)), Ok(free)) = (self.db.state_bytes(self.group), self.db.free_bytes())
        else {
            return true;
        };
        // A file takes more than the state's rows.
        let file = std::fs::metadata(old).map_or(0, |m| m.len());
        free >= state.max(file).saturating_add(SEAL_RESERVE_BYTES)
    }

    /// The snapshot `record` names, as openraft hands it around.
    fn as_snapshot(&self, record: SnapshotRecord, file: Option<SnapshotLease>) -> Snapshot {
        let snapshot = match file {
            Some(path) => SnapshotData::File(SnapshotFile {
                id: record.id,
                path,
            }),
            None => {
                let mut sm = self.clone();
                SnapshotData::Pending(Pending {
                    state: self.state.clone(),
                    through: index_of(&record.meta).max(self.state.flags.fresh_from.get()),
                    build: Box::new(move || {
                        // Only a leader is asked for one: a new one may not have noted yet
                        // that it leads, and would throw the file away.
                        sm.state.flags.led_elsewhere.store(false, Ordering::Release);
                        let index = index_of(&sm.build()?.meta);
                        // Here, as the transfer that asked may have ended meanwhile.
                        sm.state.flags.fresh_from.sealed(index);
                        Ok(())
                    }),
                })
            }
        };
        Snapshot {
            meta: record.meta,
            snapshot,
        }
    }

    /// A file of the group's state at `index` or later, sealed now unless there is one: the
    /// state's last entry, the file's id and its lease.
    pub(crate) async fn file_through(
        mut self,
        index: u64,
    ) -> eyre::Result<(Option<LogId>, String, SnapshotLease)> {
        let turn = Arc::clone(&self.state.flags.sealing).lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let there = current_snapshot_file(&self.db, self.group)?;
            if let Some(there) = there.filter(|(last, ..)| last.map_or(0, |l| l.index) >= index) {
                return Ok(there);
            }
            let built = self.build()?;
            let SnapshotData::File(file) = built.snapshot else {
                eyre::bail!("group {}: a sealed snapshot has no file", self.group);
            };
            Ok((built.meta.last_log_id, file.id, file.path))
        })
        .await?
    }

    /// Fail the build, apply or install of a group the engine removed (`Engine::remove_group`);
    /// the file it wrote goes with its lease. The caller holds the snapshot-record
    /// lock or the applied-state lock, which the removal takes both of.
    fn refuse_if_removed(&self) -> eyre::Result<()> {
        if !self.state.flags.removed.load(Ordering::Acquire) {
            return Ok(());
        }
        eyre::bail!("group {} was removed: nothing of it is written", self.group)
    }

    /// Record a snapshot this node built as the one the group serves, and
    /// hand it to openraft. The caller holds the snapshot-record lock.
    fn serve_built(&self, record: SnapshotRecord, file: SnapshotLease) -> eyre::Result<Snapshot> {
        // The one the group serves after: this build's, or the newer one it already served
        // (whose file a build no newer is not kept beside).
        let (served, file) = self.keep_snapshot(record, Some(file))?;
        self.state.flags.seal_retry.note(false);
        self.state.flags.file_recorded.notify_waiters();
        Ok(self.as_snapshot(served, file))
    }

    /// Record `record` as the snapshot this group serves, and retire the one
    /// it replaces. A record no newer than the one served is not kept: the group
    /// already serves that state or a later one (an install's, for a build that
    /// ended after it), unless its file is gone and this one has one. Returns the record served
    /// after and its file. A replica led by another keeps the file only while it is read. The
    /// caller holds the snapshot-record lock.
    fn keep_snapshot(
        &self,
        record: SnapshotRecord,
        file: Option<SnapshotLease>,
    ) -> eyre::Result<(SnapshotRecord, Option<SnapshotLease>)> {
        let previous: Option<SnapshotRecord> = self.db.get_meta(self.group, "snapshot")?;
        if let Some(p) = previous.as_ref() {
            if p.file != record.file && p.meta.last_log_id >= record.meta.last_log_id {
                let kept = self.db.leases.served(self.snapshot_path(&p.file));
                if kept.is_some() || file.is_none() {
                    return Ok((p.clone(), kept));
                }
            }
        }
        self.db.put_meta(self.group, "snapshot", &record)?;
        if let Some(file) = &file {
            if !self.state.flags.led_elsewhere.load(Ordering::Acquire) {
                file.serve();
            }
        }
        if let Some(p) = previous {
            if p.file != record.file {
                self.db.leases.retire(&self.snapshot_path(&p.file));
            }
        }
        Ok((record, file))
    }

    /// [`reload`] after a failure under the lock `st` is held with; another is logged.
    fn read_back(&self, st: &mut Applied<M>) {
        if let Err(e) = reload(&self.db, &self.state, st, &self.applied_tx) {
            tracing::error!(group = self.group, error = %e,
                "the group's state could not be read again from the disk");
        }
    }

    /// Take the installed generation `next`, of `digest` and `bytes`, for the state.
    fn switch_to(
        &self,
        st: &mut Applied<M>,
        next: u32,
        meta: &SnapshotMeta,
        (digest, bytes, count): (StateDigest, u64, Count),
    ) -> eyre::Result<()> {
        let (db, group) = (&self.db, self.group);
        let mut switch = Transaction::default();
        db.stage_meta(&mut switch, group, GENERATION_META, &next)?;
        db.stage_meta(
            &mut switch,
            group,
            "applied",
            &AppliedMeta {
                last_applied: meta.last_log_id,
                membership: meta.last_membership.clone(),
            },
        )?;
        let at = DigestAt {
            index: meta.last_log_id.map_or(0, |l| l.index),
            digest,
        };
        // Never 0, which says that the state was built here from the first entry.
        let from = Installed::new(at.index.max(1), next);
        if !M::IN_MEMORY {
            db.stage_meta(&mut switch, group, DIGEST_META, &at)?;
            db.stage_meta(&mut switch, group, INSTALLED_META, &from)?;
        }
        let size = st.size.reset(bytes);
        stage_state_bytes(db, &mut switch, group, at.index, size)?;
        stage_count(db, &mut switch, group, at.index, count)?;
        db.commit(&switch, true)?;
        self.state.generation.store(next, Ordering::Release);
        self.state.flags.set_records(count);
        st.size = size;
        // A state that came by snapshot, not by the entries recorded before.
        st.recorded.clear();
        if !M::IN_MEMORY {
            st.digest = digest;
            st.installed = Some(from);
            if at.index.is_multiple_of(DIGEST_EVERY) {
                st.recorded.record(at, Instant::now());
            }
        }
        if M::IN_MEMORY {
            let data = self.state.get(CHECKPOINT_KEY).unwrap_or_default();
            st.machine.restore(&data)?;
        } else {
            st.machine.restore(&[])?;
        }
        st.last_applied = meta.last_log_id;
        st.applied_at = None;
        st.membership = meta.last_membership.clone();
        Ok(())
    }

    fn install(&mut self, meta: &SnapshotMeta, received: SnapshotFile) -> eyre::Result<()> {
        let SnapshotFile { id, path } = received;
        // Held throughout: a removal waits for this install, and refuses one that comes after. A
        // build that read the old generation sees the switch before it records its file.
        let _held = self.state.lock_snapshot_record();
        self.refuse_if_removed()?;
        let old = self.state.generation.load(Ordering::Acquire);
        let next = old.wrapping_add(1);
        self.db.drop_generation(self.group, next)?;
        let mut batch = Transaction::default();
        let mut pending = 0_usize;
        let group = self.group;
        let db = Arc::clone(&self.db);
        let file = std::fs::File::open(&path)?;
        let (mut digest, mut bytes) = (StateDigest::default(), 0);
        let mut count = Count::default();
        let read = read_frames(&db.snapshot_sealer, group, &id, file, |key, sealed| {
            let plain = db.open_state(group, key, sealed)?;
            digest = digest.plus(StateDigest::of_row(key, &plain));
            bytes += row_bytes(key, &plain);
            db.stage_portable(&mut batch, (group, next), key, &plain, &mut count)?;
            pending += key.len() + plain.len();
            if pending >= INSTALL_BATCH_BYTES {
                db.commit(&batch, false)?;
                batch = Transaction::default();
                pending = 0;
            }
            Ok(())
        });
        if let Err(e) = read.and_then(|()| db.commit(&batch, false)) {
            let _ = db.drop_generation(group, next);
            return Err(e);
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        #[cfg(feature = "testing")]
        drop((self.state.flags.switch.lock()).unwrap_or_else(std::sync::PoisonError::into_inner));
        {
            self.state.begin_install();
            let mut st = self.shared.write().map_err(|e| eyre::eyre!("{e}"))?;
            // A core started again since then has read the state already, and reads it no more.
            self.switch_to(&mut st, next, meta, (digest, bytes, count))
                .inspect_err(|_| self.read_back(&mut st))?;
            self.state.end_install();
        }
        db.drop_generation(group, old)?;
        let record = SnapshotRecord {
            meta: meta.clone(),
            id,
            file: name,
            bytes: Some(bytes),
            digest: None,
        };
        let _served = self.keep_snapshot(record, Some(path))?;
        self.state
            .flags
            .reported
            .store(meta.last_log_id.map_or(0, |l| l.index), Ordering::Release);
        Ok(())
    }

    /// The snapshot sealed since openraft last heard of one, for a backup or a follower.
    fn unreported(&self) -> eyre::Result<Option<Snapshot>> {
        let known = self.state.flags.reported.load(Ordering::Acquire);
        let newer = |r: &SnapshotRecord| r.meta.last_log_id.is_some_and(|l| l.index > known);
        Ok(match served(&self.db, self.group)? {
            Some((record, Some(file))) if newer(&record) => {
                Some(self.as_snapshot(record, Some(file)))
            }
            _ => None,
        })
    }

    /// The snapshot openraft asked for. Under a leader elsewhere no one is sent it: its point is
    /// enough.
    fn next_snapshot(&mut self) -> eyre::Result<Snapshot> {
        let next = if self.state.flags.led_elsewhere.load(Ordering::Acquire) {
            self.record_point()?
        } else {
            match self.unreported()? {
                Some(sealed) => sealed,
                None => self.build()?,
            }
        };
        let at = next.meta.last_log_id.map_or(0, |l| l.index);
        self.state.flags.reported.store(at, Ordering::Release);
        Ok(next)
    }
}

/// Delete the files in the snapshot directory that no group serves: a
/// snapshot being received (`g<group>-recv-*.snap`) or built when the node
/// stopped, one whose record a crash kept from being replaced or deleted, and
/// those of a group whose rows are gone. Runs as the engine opens, before any
/// group starts, so no receive or build is under way. A file whose group's
/// record cannot be read is kept, and anything not named like a snapshot is
/// left alone.
pub(crate) fn clean_snapshot_dir(db: &Db) -> eyre::Result<()> {
    for entry in std::fs::read_dir(&db.snapshot_dir)?.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(group) = name
            .strip_suffix(".snap")
            .and_then(|n| n.strip_prefix('g'))
            .and_then(|n| n.split_once('-'))
            .and_then(|(g, _)| g.parse::<GroupId>().ok())
        else {
            continue;
        };
        let served = match db.get_meta::<SnapshotRecord>(group, "snapshot") {
            Ok(record) => record.is_some_and(|r| r.file == name),
            Err(e) => {
                tracing::warn!(group, file = %name, error = %e,
                    "the group's snapshot record does not read: its file is kept");
                continue;
            }
        };
        if !served {
            tracing::info!(group, file = %name, "deleting a snapshot file no group serves");
            let _removed = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

fn hex_id() -> String {
    use ring::rand::SecureRandom;
    let mut b = [0_u8; 6];
    let _ = ring::rand::SystemRandom::new().fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Builds snapshots off the shared state.
pub struct Builder<M: Machine> {
    inner: StateMachine<M>,
}

#[cfg(test)]
impl SnapshotData {
    pub(crate) fn file(self) -> SnapshotFile {
        match self {
            Self::File(file) => file,
            Self::Pending(_) => panic!("the snapshot has no file"),
        }
    }
}

#[cfg(test)]
impl<M: Machine> StateMachine<M> {
    /// Apply `entries` as openraft hands a batch over, with no one waiting for the outputs.
    async fn apply_entries(&mut self, entries: Vec<Entry>) -> Result<(), StorageError> {
        let batch = entries.into_iter().map(|e| Ok((e, None)));
        self.apply(futures_util::stream::iter(batch)).await
    }
}

impl<M: Machine> RaftSnapshotBuilder<TypeConfig> for Builder<M> {
    type SnapshotData = SnapshotData;

    async fn build_snapshot(&mut self) -> Result<Snapshot, StorageError> {
        // The file is written on the blocking pool, not on an async worker.
        let mut inner = self.inner.clone();
        let _turn = Arc::clone(&inner.state.flags.sealing).lock_owned().await;
        let (built, inner) = off_workers(move || {
            let built = inner.next_snapshot();
            Ok((built.map_err(io), inner))
        })
        .await?;
        self.inner = inner;
        built
    }
}

impl<M: Machine> RaftStateMachine<TypeConfig> for StateMachine<M> {
    type SnapshotData = SnapshotData;
    type SnapshotBuilder = Builder<M>;

    async fn applied_state(&mut self) -> Result<(Option<LogId>, StoredMembership), StorageError> {
        // A std lock: never waited for on an async worker.
        let shared = Arc::clone(&self.shared);
        off_workers(move || {
            let st = shared.read().map_err(io)?;
            Ok((st.last_applied, st.membership.clone()))
        })
        .await
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), StorageError>
    where
        Strm:
            Stream<Item = Result<EntryResponder<TypeConfig>, StorageError>> + Unpin + OptionalSend,
    {
        #[cfg(feature = "testing")]
        if self.db.wait_while_apply_held(self.group).await {
            return Err(io("the node is stopping"));
        }
        // openraft hands over one batch of committed entries: applied and committed
        // together, as before, and only then answered.
        let mut batch = Vec::new();
        let mut responders = Vec::new();
        while let Some(item) = entries.next().await {
            let (entry, responder) = item?;
            batch.push(entry);
            responders.push(responder);
        }
        // On the blocking pool: the write lock waits for readers (a proposal
        // built under the read lock may run a WASM call), and the machine and
        // the commit may take long; neither may hold an async worker.
        let sm = self.clone();
        let (out, last, _recorded) = off_workers(move || {
            let mut st = sm.shared.write().map_err(io)?;
            // openraft does not wait for an apply when its core shuts down.
            sm.refuse_if_removed().map_err(io)?;
            let applied = sm.apply_batch(&mut st, batch).inspect_err(|e| {
                // The core stops on this error ([`crate::Group`] restarts
                // it); until then nothing may read what never committed.
                tracing::error!(group = sm.group, error = %e,
                    "a batch did not apply: this group's Raft core stops, and restarts from the disk");
                sm.read_back(&mut st);
            })?;
            st.applied_at = Some(Instant::now());
            Ok(applied)
        })
        .await?;
        if last > 0 {
            let _ = self.applied_tx.send(last);
        }
        for (responder, output) in responders.into_iter().zip(out) {
            if let Some(r) = responder {
                r.send(output);
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        Builder {
            inner: StateMachine {
                group: self.group,
                db: Arc::clone(&self.db),
                state: self.state.clone(),
                shared: Arc::clone(&self.shared),
                applied_tx: Arc::clone(&self.applied_tx),
                snapshots_built: self.snapshots_built + 1,
                digest_by: None,
            },
        }
    }

    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMeta,
        snapshot: SnapshotData,
    ) -> Result<(), StorageError> {
        let SnapshotData::File(snapshot) = snapshot else {
            return Err(io("a snapshot is installed from its file"));
        };
        // Syncs the received file, reads it and writes the next generation on the
        // blocking pool.
        let mut sm = self.clone();
        let owned = meta.clone();
        off_workers(move || {
            std::fs::File::open(&snapshot.path)
                .and_then(|f| f.sync_all())
                .map_err(io)?;
            #[cfg(feature = "testing")]
            sm.db.wait_installing();
            sm.install(&owned, snapshot).map_err(io)
        })
        .await?;
        let _ = self
            .applied_tx
            .send(meta.last_log_id.map_or(0, |l| l.index));
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<Snapshot>, StorageError> {
        let Some((record, file)) = served(&self.db, self.group).map_err(io)? else {
            return Ok(None);
        };
        // An old file is better than none while no new one can be sealed.
        let flags = &self.state.flags;
        let sendable = index_of(&record.meta) >= flags.fresh_from.get() || flags.seal_retry.waits();
        let file = file.filter(|old| sendable || !self.has_room_to_seal(old));
        Ok(Some(self.as_snapshot(record, file)))
    }
}

/// A file for a snapshot this node is about to receive for `group`, in the snapshot
/// directory: [`clean_snapshot_dir`] deletes one a stop left behind.
pub(crate) fn receiving_file(db: &Db, group: GroupId) -> SnapshotLease {
    let name = format!("g{group}-recv-{}.snap", hex_id());
    db.leases.create(db.snapshot_dir.join(name))
}

/// Replace a disk machine's state with the rows of a snapshot file this
/// cluster wrote for group `from` (a backup), keeping where the group stands
/// in its log. Each row is opened and sealed again for the group, and a hidden
/// key is hidden again under it, so a backup of one group seeds another. The
/// rows go to the next generation, which the group switches to in one batch,
/// as a snapshot install does; the snapshot the group served is dropped, as it
/// holds the state before. `keep` answers what to write of each row, given its
/// key and value: `None` leaves it out. Answers how many rows it wrote.
///
/// Only the group's sole voter may do this: every other replica would keep
/// the state before (`calimero_log::Group::replace_state`).
pub(crate) fn replace_state<M: Machine>(
    state: &GroupState,
    shared: &Shared<M>,
    from: GroupId,
    snapshot_id: &str,
    path: &std::path::Path,
    mut keep: impl FnMut(&[u8], Vec<u8>) -> eyre::Result<Option<Vec<u8>>>,
) -> eyre::Result<u64> {
    let db = &state.db;
    replace_state_with(state, shared, |put| {
        read_frames(
            &db.snapshot_sealer,
            from,
            snapshot_id,
            std::fs::File::open(path)?,
            |key, sealed| {
                let Some(plain) = keep(key, db.open_state(from, key, sealed)?)? else {
                    return Ok(());
                };
                put(&rehide(db, from, state.group, key, &plain), plain)
            },
        )
    })
}

/// Takes a row's stored key and its value.
type PutRow<'a> = dyn FnMut(&[u8], Vec<u8>) -> eyre::Result<()> + 'a;

/// [`replace_state`] with the rows `read` puts, under the keys this group stores them at.
fn replace_state_with<M: Machine>(
    state: &GroupState,
    shared: &Shared<M>,
    read: impl FnOnce(&mut PutRow<'_>) -> eyre::Result<()>,
) -> eyre::Result<u64> {
    if M::IN_MEMORY {
        eyre::bail!("an in-memory machine's state changes only through its log");
    }
    let db = &state.db;
    let group = state.group;
    let old = state.generation.load(Ordering::Acquire);
    let next = old.wrapping_add(1);
    db.drop_generation(group, next)?;
    let mut batch = Transaction::default();
    let mut pending = 0_usize;
    let mut rows = 0_u64;
    let (mut digest, mut bytes) = (StateDigest::default(), 0);
    let mut count = Count::default();
    let read = read(&mut |key, plain| {
        #[cfg(feature = "testing")]
        if db.replace_fails(group) {
            eyre::bail!("an injected write error (testing::fail_replace)");
        }
        digest = digest.plus(StateDigest::of_row(key, &plain));
        bytes += row_bytes(key, &plain);
        db.stage_portable(&mut batch, (group, next), key, &plain, &mut count)?;
        pending += key.len() + plain.len();
        rows += 1;
        if pending >= INSTALL_BATCH_BYTES {
            db.commit(&batch, false)?;
            batch = Transaction::default();
            pending = 0;
        }
        Ok(())
    });
    let read = read.and_then(|()| holds_rows(rows));
    if let Err(e) = read.and_then(|()| db.commit(&batch, false)) {
        let _ = db.drop_generation(group, next);
        return Err(e);
    }
    // A build that read the old generation sees the switch when it comes to
    // record its file, and never brings back the snapshot dropped here.
    let _held = state.lock_snapshot_record();
    let served = db.get_meta::<SnapshotRecord>(group, "snapshot")?;
    {
        let mut st = shared.write().map_err(|e| eyre::eyre!("{e}"))?;
        let mut switch = Transaction::default();
        db.stage_meta(&mut switch, group, GENERATION_META, &next)?;
        db.stage_meta(&mut switch, group, REPLACED_META, &true)?;
        // So a snapshot served from here on holds the replaced state.
        db.stage_drop_meta(&mut switch, group, "snapshot");
        let at = DigestAt {
            index: st.applied_index(),
            digest,
        };
        db.stage_meta(&mut switch, group, DIGEST_META, &at)?;
        // The entry at that index gave another state.
        let from = Installed::new(at.index + 1, next);
        db.stage_meta(&mut switch, group, INSTALLED_META, &from)?;
        let size = st.size.reset(bytes);
        stage_state_bytes(db, &mut switch, group, at.index, size)?;
        stage_count(db, &mut switch, group, at.index, count)?;
        db.commit(&switch, true)?;
        state.generation.store(next, Ordering::Release);
        state.flags.set_records(count);
        st.size = size;
        (st.machine.restore(&[])).map_err(|e| e.wrap_err(NotRestored))?;
        // Another state at the same index: what was recorded before no longer holds.
        st.digest = digest;
        st.recorded.clear();
        st.installed = Some(from);
    }
    db.drop_generation(group, old)?;
    if let Some(served) = served {
        db.leases.retire(&db.snapshot_dir.join(&served.file));
    }
    Ok(rows)
}

/// Refuses a backup of no rows: replacing a state with it would only empty the group.
fn holds_rows(rows: u64) -> eyre::Result<()> {
    eyre::ensure!(rows > 0, "the backup holds no state");
    Ok(())
}

/// Where a row of group `from` lives in group `to`: a hidden key (its row is an
/// HMAC over the group, the tag and the key, [`crate::store::hide`]) is hidden
/// again under `to`; any other key stays as it is.
fn rehide(db: &Db, from: GroupId, to: GroupId, key: &[u8], plain: &[u8]) -> Vec<u8> {
    use crate::store::{hide, unwrap_hidden, HIDDEN_LEN};
    let (Some(tag), Some((inner, _))) = (key.first(), unwrap_hidden(plain)) else {
        return key.to_vec();
    };
    if from == to || key.len() != HIDDEN_LEN || hide(&db.hider, from, *tag, inner) != key {
        return key.to_vec();
    }
    hide(&db.hider, to, *tag, inner)
}

/// The record of the snapshot a group serves, with a lease on its file unless that is gone.
fn served(
    db: &Db,
    group: GroupId,
) -> eyre::Result<Option<(SnapshotRecord, Option<SnapshotLease>)>> {
    let read = || db.get_meta::<SnapshotRecord>(group, "snapshot");
    let mut record = read()?;
    while let Some(r) = record {
        let file = db.leases.served(db.snapshot_dir.join(&r.file));
        // Without its file, the record may have been replaced since it was read.
        record = if file.is_some() { None } else { read()? };
        if record.as_ref().is_none_or(|now| now.file == r.file) {
            return Ok(Some((r, file)));
        }
    }
    Ok(None)
}

/// Note whether another node leads the group, for [`StateMachine::keep_snapshot`]; the file kept
/// until then goes with its last reader, and the record stays.
pub(crate) fn follow_leader(state: &GroupState, elsewhere: bool) -> eyre::Result<()> {
    let _held = match state.flags.snapshot_record.try_lock() {
        // An install or a build holds it: at the next check.
        Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
        Err(std::sync::TryLockError::Poisoned(held)) => held.into_inner(),
        Ok(held) => held,
    };
    if elsewhere {
        if let Some(r) = state
            .db
            .get_meta::<SnapshotRecord>(state.group, "snapshot")?
        {
            state.db.leases.retire(&state.db.snapshot_dir.join(r.file));
        }
        state.flags.fresh_from.forget();
    }
    // Only once done: the supervisor tries again until the flag says so.
    state
        .flags
        .led_elsewhere
        .store(elsewhere, Ordering::Release);
    Ok(())
}

/// The file of the snapshot a group serves, and the last entry of its state.
pub(crate) fn current_snapshot_file(
    db: &Db,
    group: GroupId,
) -> eyre::Result<Option<(Option<LogId>, String, SnapshotLease)>> {
    Ok(served(db, group)?.and_then(|(r, file)| Some((r.meta.last_log_id, r.id, file?))))
}

/// The digest the node kept of the state in snapshot `id`, while the group serves that one.
pub(crate) fn kept_digest(db: &Db, group: GroupId, id: &str) -> eyre::Result<Option<StateDigest>> {
    let record: Option<SnapshotRecord> = db.get_meta(group, "snapshot")?;
    Ok(record.filter(|r| r.id == id).and_then(|r| r.digest))
}

/// The index of the snapshot a group recorded, its file there or not, and the state size its next
/// one is judged by: the size at that snapshot, so a growing state does not put its next one off,
/// or the size now if the state shrank since. A record without the size stands by its file's.
pub(crate) fn last_snapshot(db: &Db, group: GroupId) -> eyre::Result<Option<(u64, u64)>> {
    let Some(s) = db.get_meta::<SnapshotRecord>(group, "snapshot")? else {
        return Ok(None);
    };
    let file = || std::fs::metadata(db.snapshot_dir.join(&s.file)).map_or(0, |f| f.len());
    let then = s.bytes.unwrap_or_else(file);
    let now = db.state_bytes(group).ok().flatten().unwrap_or(then);
    Ok(Some((
        s.meta.last_log_id.map_or(0, |l| l.index),
        then.min(now),
    )))
}

/// Read a snapshot file this cluster wrote, with its storage key alone:
/// `f(machine key, opened value)` for every row of the group's state.
pub fn read_snapshot_file(
    storage_key: &[u8; 32],
    group: GroupId,
    snapshot_id: &str,
    path: &std::path::Path,
    f: impl FnMut(&[u8], &[u8]) -> eyre::Result<()>,
) -> eyre::Result<()> {
    let file = std::fs::File::open(path)?;
    read_snapshot(storage_key, group, snapshot_id, file, f)
}

/// [`read_snapshot_file`] of an open `file`, read in order to its end.
fn read_snapshot(
    storage_key: &[u8; 32],
    group: GroupId,
    snapshot_id: &str,
    file: impl Read,
    mut f: impl FnMut(&[u8], &[u8]) -> eyre::Result<()>,
) -> eyre::Result<()> {
    let keys = crate::store::SnapshotKeys::new(storage_key);
    read_frames(&keys.frames, group, snapshot_id, file, |k, sealed| {
        let plain = keys.open_row(group, k, sealed)?;
        f(k, &plain)
    })
}

/// Copy the snapshot file `src` (snapshot `src_id`) to `dst` as snapshot `dst_id`, without the rows
/// `drop_row` answers `true` for: a backup of a state that holds rows no backup may carry.
/// Frames are bound to their snapshot id, so the file is written again; each kept row stays
/// sealed as it was.
pub fn filter_snapshot_file(
    storage_key: &[u8; 32],
    group: GroupId,
    src_id: &str,
    src: &std::path::Path,
    dst_id: &str,
    dst: &std::path::Path,
    mut drop_row: impl FnMut(&PortableRow) -> bool,
) -> eyre::Result<()> {
    let keys = crate::store::SnapshotKeys::new(storage_key);
    let hider = ring::hmac::Key::new(
        ring::hmac::HMAC_SHA256,
        &crate::store::derive(storage_key, HIDDEN_KEYS_LABEL),
    );
    let mut out = BufWriter::new(SteadyFile::create(dst)?);
    out.write_all(&first_line())?;
    let mut w = FrameWriter {
        frames: &keys.frames,
        group,
        id: dst_id.to_owned(),
        out,
        buf: Vec::new(),
        rows: 0,
        n: 0,
    };
    read_frames(
        &keys.frames,
        group,
        src_id,
        std::fs::File::open(src)?,
        |k, sealed| {
            let plain = keys.open_row(group, k, sealed)?;
            if drop_row(&portable_row(&hider, group, k, &plain)) {
                return Ok(());
            }
            w.row(k, sealed)
        },
    )?;
    w.finish()
}

/// A snapshot file of `rows` (machine key, plain value) alone, as a build writes one.
///
/// # Errors
/// The file cannot be written.
pub fn write_snapshot_file(
    storage_key: &[u8; 32],
    group: GroupId,
    id: &str,
    path: &std::path::Path,
    rows: &[(Vec<u8>, Vec<u8>)],
) -> eyre::Result<()> {
    let keys = crate::store::SnapshotKeys::new(storage_key);
    let mut out = BufWriter::new(SteadyFile::create(path)?);
    out.write_all(&first_line())?;
    let mut w = FrameWriter {
        frames: &keys.frames,
        group,
        id: id.to_owned(),
        out,
        buf: Vec::new(),
        rows: 0,
        n: 0,
    };
    for (k, v) in rows {
        w.row(k, &keys.seal_row(group, k, v)?)?;
    }
    w.finish()
}

/// The state row a machine's hidden `key` of `tag` is stored as. Tests only.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn hidden_state_row(
    storage_key: &[u8; 32],
    group: GroupId,
    tag: u8,
    key: &[u8],
    value: &[u8],
) -> (Vec<u8>, Vec<u8>) {
    let hider = ring::hmac::Key::new(
        ring::hmac::HMAC_SHA256,
        &crate::store::derive(storage_key, HIDDEN_KEYS_LABEL),
    );
    (
        crate::store::hide(&hider, group, tag, key),
        crate::store::wrap_hidden(key, value),
    )
}

/// A state row as any cluster can take it: a hidden row ([`crate::store::hide`])
/// by the key it hides, so another cluster's key can hide it again; any other
/// row by its machine key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortableRow {
    Plain {
        key: Vec<u8>,
        value: Vec<u8>,
    },
    Hidden {
        tag: u8,
        key: Vec<u8>,
        value: Vec<u8>,
    },
}

/// [`read_snapshot_file`] of an open `file`, each row as a [`PortableRow`]: what a backup that
/// does not depend on this cluster's key holds.
pub fn read_snapshot_rows(
    storage_key: &[u8; 32],
    group: GroupId,
    snapshot_id: &str,
    file: impl Read,
    mut f: impl FnMut(PortableRow) -> eyre::Result<()>,
) -> eyre::Result<()> {
    let portable = portable_rows(storage_key, group);
    read_snapshot(storage_key, group, snapshot_id, file, |k, plain| {
        f(portable(k, plain))
    })
}

/// What a row of `group`'s state, as [`read_snapshot_file`] and a full copy hold it, is as a
/// [`PortableRow`].
pub fn portable_rows(
    storage_key: &[u8; 32],
    group: GroupId,
) -> impl Fn(&[u8], &[u8]) -> PortableRow {
    let hider = ring::hmac::Key::new(
        ring::hmac::HMAC_SHA256,
        &crate::store::derive(storage_key, HIDDEN_KEYS_LABEL),
    );
    move |key, plain| portable_row(&hider, group, key, plain)
}

/// The label the hider key is derived under (`Db::open`).
pub(crate) const HIDDEN_KEYS_LABEL: &str = "calimero.log.hidden-keys.v1";

fn portable_row(hider: &ring::hmac::Key, group: GroupId, key: &[u8], plain: &[u8]) -> PortableRow {
    use crate::store::{hide, unwrap_hidden, HIDDEN_LEN};
    if let (Some(tag), Some((inner, value))) = (key.first(), unwrap_hidden(plain)) {
        if key.len() == HIDDEN_LEN && hide(hider, group, *tag, inner) == key {
            return PortableRow::Hidden {
                tag: *tag,
                key: inner.to_vec(),
                value: value.to_vec(),
            };
        }
    }
    PortableRow::Plain {
        key: key.to_vec(),
        value: plain.to_vec(),
    }
}

/// [`replace_state`] from portable rows (a recovery backup's): each hidden
/// row hidden again under this node's key, for this group.
pub(crate) fn replace_state_rows<M: Machine>(
    state: &GroupState,
    shared: &Shared<M>,
    rows: impl FnOnce(&mut dyn FnMut(PortableRow) -> eyre::Result<()>) -> eyre::Result<()>,
) -> eyre::Result<u64> {
    use crate::store::{hide, wrap_hidden};
    let (hider, group) = (&state.db.hider, state.group);
    replace_state_with(state, shared, |put| {
        rows(&mut |row| match row {
            PortableRow::Plain { key, value } => put(&key, value),
            PortableRow::Hidden { tag, key, value } => {
                put(&hide(hider, group, tag, &key), wrap_hidden(&key, &value))
            }
        })
    })
}

pub mod replay;

#[cfg(test)]
#[cfg(feature = "testing")]
mod build_races;

#[cfg(test)]
mod installed;

#[cfg(test)]
#[cfg(feature = "testing")]
mod seals;

#[cfg(test)]
mod snapshot_format {
    use super::*;

    fn read_header(bytes: &[u8]) -> eyre::Result<u32> {
        read_format(&mut &bytes[..])
    }

    /// This release's files begin `CALIMERO-SNAPSHOT-V1-1\n`, and the first line reads back.
    #[test]
    fn the_first_line_written_reads_as_format_1() {
        assert_eq!(first_line(), b"CALIMERO-SNAPSHOT-V1-1\n");
        assert_eq!(read_header(&first_line()).unwrap(), SNAPSHOT_FORMAT);
    }

    #[test]
    fn anything_else_is_not_a_snapshot() {
        for bad in [
            &b""[..],
            b"CALIMERO-SNAPSHOT-",
            b"CALIMERO-SNAPSHOT-\n",
            b"CALIMERO-SNAPSHOT-V1-",
            b"CALIMERO-SNAPSHOT-V1-\n",
            b"CALIMERO-SNAPSHOT-V1-1",
            b"CALIMERO-SNAPSHOT-V1-x\n",
            b"CALIMERO-SNAPSHOT-V2-1\n",
            b"CALIMERO-SNAPSHOT-V1-12345678901\n",
            b"calimero-snapshot-v1-1\n",
        ] {
            let e = read_header(bad).unwrap_err().to_string();
            assert_eq!(e, "not a snapshot file", "{bad:?}");
        }
    }

    /// A node on this release that is sent (or restores) a snapshot from a later one says so,
    /// instead of failing on its frames as if the file were damaged.
    #[test]
    fn a_snapshot_from_a_later_release_is_refused_by_its_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g1-x.snap");
        std::fs::write(&path, b"CALIMERO-SNAPSHOT-V1-2\n\x01\x00\x00\x00\x00").unwrap();
        let e = read_snapshot_file(&[0; 32], 1, "x", &path, |_, _| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("format 2") && e.contains("snapshot format 1"),
            "{e}"
        );
    }
}

#[cfg(test)]
mod snapshot_errors {
    use std::sync::atomic::AtomicBool;

    use openraft::impls::leader_id_adv::LeaderId as CommittedLeaderId;

    use super::*;

    /// An in-memory machine counting its entries, whose state stops serializing on demand.
    struct Counter {
        n: u64,
        broken: Arc<AtomicBool>,
    }

    impl Machine for Counter {
        const IN_MEMORY: bool = true;

        fn apply(&mut self, _index: u64, _command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
            self.n += 1;
            Vec::new()
        }

        fn snapshot(&self) -> eyre::Result<Vec<u8>> {
            if self.broken.load(Ordering::Acquire) {
                eyre::bail!("the state does not serialize");
            }
            Ok(self.n.to_string().into_bytes())
        }

        fn restore(&mut self, data: &[u8]) -> eyre::Result<()> {
            self.n = if data.is_empty() {
                0
            } else {
                std::str::from_utf8(data)?.parse()?
            };
            Ok(())
        }
    }

    /// The system group's snapshot fell back to empty bytes when its
    /// state did not serialize, so the group checkpointed and served an empty state, which
    /// failed to restore on the node that received it, far from the cause. The build now
    /// fails where it happens, and the checkpoint keeps the last good state.
    #[tokio::test]
    async fn a_state_that_does_not_serialize_builds_no_snapshot_and_keeps_the_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[3; 32]).unwrap();
        let broken = Arc::new(AtomicBool::new(false));
        let machine = Counter {
            n: 0,
            broken: Arc::clone(&broken),
        };
        let mut sm = StateMachine::open(1, db, machine, Arc::new(watch::channel(0).0)).unwrap();
        let entry = |index| Entry {
            log_id: LogId::new(
                CommittedLeaderId {
                    term: 1,
                    node_id: 1,
                },
                index,
            ),
            payload: EntryPayload::Normal(Bytes(b"+1".to_vec())),
        };
        sm.apply_entries(vec![entry(1), entry(2)]).await.unwrap();
        let _good = sm.build().unwrap();
        assert_eq!(sm.state.get(CHECKPOINT_KEY), Some(b"2".to_vec()));

        sm.apply_entries(vec![entry(3)]).await.unwrap();
        broken.store(true, Ordering::Release);
        let e = sm.build().map(drop).unwrap_err().to_string();
        assert!(e.contains("does not serialize"), "{e}");
        assert_eq!(
            sm.state.get(CHECKPOINT_KEY),
            Some(b"2".to_vec()),
            "the last good checkpoint stays; no empty one replaces it"
        );
    }
}

#[cfg(test)]
mod large_rows {
    use openraft::impls::leader_id_adv::LeaderId as CommittedLeaderId;

    use super::*;

    /// An in-memory machine whose whole state is `len` bytes (a system state that grew).
    struct Blob(Vec<u8>);

    impl Machine for Blob {
        const IN_MEMORY: bool = true;

        fn apply(&mut self, _index: u64, command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
            let len: usize = std::str::from_utf8(command).unwrap().parse().unwrap();
            self.0 = (0..len).map(|i| (i % 251) as u8).collect();
            Vec::new()
        }

        fn snapshot(&self) -> eyre::Result<Vec<u8>> {
            Ok(self.0.clone())
        }

        fn restore(&mut self, data: &[u8]) -> eyre::Result<()> {
            self.0 = data.to_vec();
            Ok(())
        }
    }

    fn open(dir: &std::path::Path) -> StateMachine<Blob> {
        let db = Db::open(dir, &[5; 32]).unwrap();
        StateMachine::open(1, db, Blob(Vec::new()), Arc::new(watch::channel(0).0)).unwrap()
    }

    /// Build a snapshot of a state of `len` bytes on one node, send it to a new one and
    /// install it there: the file's format, and the state the new node holds.
    async fn send(len: usize) -> eyre::Result<(u32, Vec<u8>)> {
        let a = tempfile::tempdir().unwrap();
        let mut leader = open(a.path());
        let entry = Entry {
            log_id: LogId::new(
                CommittedLeaderId {
                    term: 1,
                    node_id: 1,
                },
                1,
            ),
            payload: EntryPayload::Normal(Bytes(len.to_string().into_bytes())),
        };
        leader.apply_entries(vec![entry]).await.unwrap();
        let built = leader.build().unwrap();
        let record: SnapshotRecord = leader.db.get_meta(1, "snapshot").unwrap().unwrap();
        let bytes = std::fs::read(leader.snapshot_path(&record.file)).unwrap();
        let format = read_format(&mut &bytes[..]).unwrap();

        let b = tempfile::tempdir().unwrap();
        let mut joining = open(b.path());
        let path = receiving_file(&joining.db, 1);
        std::fs::write(&path, &bytes).unwrap();
        let received = SnapshotData::File(SnapshotFile {
            id: built.snapshot.file().id,
            path,
        });
        joining
            .install_snapshot(&built.meta, received)
            .await
            .map_err(|e| eyre::eyre!("{e}"))?;
        let held = joining.shared.read().unwrap().machine.0.clone();
        Ok((format, held))
    }

    /// A machine that notes, each time it reads its state back, whether an install was said to
    /// hold it, and fails to the next `broken` times.
    #[derive(Default)]
    struct Watching {
        state: Option<GroupState>,
        said: Arc<std::sync::Mutex<Vec<bool>>>,
        broken: Arc<std::sync::atomic::AtomicU8>,
    }

    impl Machine for Watching {
        fn attach(&mut self, state: GroupState) {
            self.state = Some(state);
        }

        fn apply(&mut self, _index: u64, _command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
            state.put(b"k".to_vec(), b"v".to_vec());
            Vec::new()
        }

        fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
            let installing = &self.state.as_ref().unwrap().flags.installing;
            (self.said.lock().unwrap()).push(installing.load(Ordering::Acquire));
            let left = self.broken.load(Ordering::Acquire);
            self.broken.store(left.saturating_sub(1), Ordering::Release);
            eyre::ensure!(left == 0, "no state");
            Ok(())
        }
    }

    /// An install says that it holds the state for as long as it does. One that fails half way
    /// reads the state again, and says so until that was done.
    #[tokio::test]
    async fn an_install_says_so_until_it_ends() {
        let open = |dir: &std::path::Path, machine| {
            let db = Db::open(dir, &[5; 32]).unwrap();
            StateMachine::open(1, db, machine, Arc::new(watch::channel(0).0)).unwrap()
        };
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut leader = open(a.path(), Watching::default());
        let log_id = LogId::new(
            CommittedLeaderId {
                term: 1,
                node_id: 1,
            },
            1,
        );
        let payload = EntryPayload::Normal(Bytes(Vec::new()));
        leader
            .apply_entries(vec![Entry { log_id, payload }])
            .await
            .unwrap();
        let built = leader.build().unwrap();
        let sent = built.snapshot.file();
        let machine = Watching::default();
        let (said, broken) = (Arc::clone(&machine.said), Arc::clone(&machine.broken));
        let mut behind = open(b.path(), machine);
        for (failures, reads) in [(0, 1), (1, 2), (2, 2)] {
            broken.store(failures, Ordering::Release);
            said.lock().unwrap().clear();
            let path = receiving_file(&behind.db, 1);
            let _bytes = std::fs::copy(&sent.path, &path).unwrap();
            let received = SnapshotData::File(SnapshotFile {
                id: sent.id.clone(),
                path,
            });
            let installed = behind.install_snapshot(&built.meta, received).await;
            assert_eq!(installed.is_err(), failures > 0);
            assert_eq!(*said.lock().unwrap(), vec![true; reads]);
            let half_read = behind.state.flags.installing.load(Ordering::Acquire);
            assert_eq!(half_read, failures == 2);
        }
        for fails in [true, false] {
            broken.store(u8::from(fails), Ordering::Release);
            said.lock().unwrap().clear();
            behind
                .state
                .flags
                .installing
                .store(fails, Ordering::Release);
            let mut st = behind.shared.write().unwrap();
            let read = reload(&behind.db, &behind.state, &mut st, &behind.applied_tx);
            assert_eq!(read.is_err(), fails);
            assert_eq!(*said.lock().unwrap(), [true]);
            assert_eq!(behind.state.flags.installing.load(Ordering::Acquire), fails);
        }
    }

    /// An in-memory machine's state is one row, and its snapshot wrote
    /// that row into one frame, which every reader refuses past `MAX_FRAME_BYTES`: once the
    /// system state grew past it, no new or lagging node could install the system snapshot,
    /// and no system backup could be restored. Such a row now spans frames.
    #[tokio::test]
    async fn a_state_larger_than_a_frame_installs_on_a_new_node() {
        let len = MAX_FRAME_BYTES + 3 * FRAME_BYTES + 17;
        let (_, held) = send(len).await.unwrap();
        assert_eq!(held.len(), len);
        assert!(held.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8));
    }

    /// Every file says the current format, a row split across frames or not.
    #[tokio::test]
    async fn every_file_says_the_current_format() {
        for len in [
            FRAME_BYTES * 2,
            MAX_WHOLE_ROW_BYTES - 64,
            MAX_FRAME_BYTES + 1,
        ] {
            let (format, held) = send(len).await.unwrap();
            assert_eq!((format, held.len()), (SNAPSHOT_FORMAT, len));
        }
    }

    /// A snapshot file from a release before 1.0.0 (`CALIMERO-SNAPSHOT-<n>`, formats 1 to 6) is
    /// refused, and says why, not read as rows it would misread.
    #[test]
    fn a_file_from_before_the_cutover_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &[7; 32]).unwrap();
        for format in [1, 2, 6] {
            let path = dir.path().join("old.snap");
            std::fs::write(&path, format!("CALIMERO-SNAPSHOT-{format}\n\x01")).unwrap();
            let e = read_frames(
                &db.snapshot_sealer,
                4,
                "old",
                std::fs::File::open(&path).unwrap(),
                |_, _| Ok(()),
            )
            .unwrap_err();
            assert!(e.to_string().contains("before 1.0.0"), "{e}");
        }
    }

    /// A filtered copy has the rows that are not dropped, opens under its own snapshot id only,
    /// and holds neither the dropped hidden row's key nor its value.
    #[test]
    fn a_filtered_copy_lacks_the_dropped_rows_and_opens_under_its_own_id() {
        let dir = tempfile::tempdir().unwrap();
        let key = [7_u8; 32];
        let db = Db::open(dir.path(), &key).unwrap();
        let hide_row = |tag: u8, inner: &[u8], value: &[u8]| {
            (
                crate::store::hide(&db.hider, 4, tag, inner),
                crate::store::wrap_hidden(inner, value),
            )
        };
        let rows = [
            (b"plain".to_vec(), b"1".to_vec()),
            hide_row(b'k', b"run-1", b"SECRET-KEY"),
            hide_row(b'b', b"blob-1", b"record"),
        ];
        let path = dir.path().join("src.snap");
        let mut w = FrameWriter {
            frames: &db.snapshot_sealer,
            group: 4,
            id: "src".into(),
            out: BufWriter::new(SteadyFile::create(&path).unwrap()),
            buf: Vec::new(),
            rows: 0,
            n: 0,
        };
        w.out.write_all(&first_line()).unwrap();
        for (k, v) in &rows {
            w.row(k, &db.seal_state(4, k, v).unwrap()).unwrap();
        }
        w.finish().unwrap();

        let out = dir.path().join("dst.snap");
        filter_snapshot_file(&key, 4, "src", &path, "dst", &out, |r| {
            matches!(r, PortableRow::Hidden { tag: b'k', .. })
        })
        .unwrap();

        let mut kept = Vec::new();
        read_snapshot_rows(&key, 4, "dst", std::fs::File::open(&out).unwrap(), |r| {
            kept.push(r);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            kept,
            vec![
                PortableRow::Plain {
                    key: b"plain".to_vec(),
                    value: b"1".to_vec()
                },
                PortableRow::Hidden {
                    tag: b'b',
                    key: b"blob-1".to_vec(),
                    value: b"record".to_vec()
                },
            ]
        );
        let bytes = std::fs::read(&out).unwrap();
        assert!(!bytes.windows(10).any(|w| w == b"SECRET-KEY"));
        let file = std::fs::File::open(&out).unwrap();
        assert!(read_snapshot_rows(&key, 4, "src", file, |_| Ok(())).is_err());
    }
}
