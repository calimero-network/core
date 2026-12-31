//! Hooks for tests that need a crash, a slow apply or a held snapshot build at
//! an exact moment (feature `testing`; never in a release build).

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::types::GroupId;
use crate::LeaseTime;

thread_local! {
    static LEASE_CLOCK_AHEAD: Cell<Option<Duration>> = const { Cell::new(Some(Duration::ZERO)) };
}

/// Set [`crate::lease_clock`] `ahead` of its time on this thread; `None`: it cannot be read.
pub fn move_lease_clock(ahead: Option<Duration>) {
    LEASE_CLOCK_AHEAD.set(ahead);
}

pub(crate) fn moved_lease_clock(now: Option<LeaseTime>) -> Option<LeaseTime> {
    Some(now? + LEASE_CLOCK_AHEAD.get()?)
}

/// Hold back every apply of `group` on the node whose data directory is `dir`
/// (what it passed to [`crate::Engine::open`]), from its next start or now,
/// until [`release_apply`]: entries still append and commit, nothing applies.
/// With [`crate::Engine::lose_unsynced_writes`] before a stop, a test restarts a
/// leader whose own log runs past its applied state, and decides when it
/// catches up.
pub fn hold_apply(dir: &Path, group: GroupId) {
    if let Ok(mut h) = crate::store::HELD.lock() {
        h.push((dir.to_owned(), group));
    }
}

/// Let `group`'s applies on the node at `dir` run again.
pub fn release_apply(dir: &Path, group: GroupId) {
    if let Ok(mut h) = crate::store::HELD.lock() {
        h.retain(|(d, g)| !(*g == group && d == dir));
    }
}

/// Hold back every write of `group`'s vote on the node at `dir`, as a slow disk does, until
/// `hold` is `false`: a leader that starts again saves its vote before its Raft core answers.
pub fn hold_votes(dir: &Path, group: GroupId, hold: bool) {
    if let Ok(mut h) = crate::store::HELD_VOTES.lock() {
        h.retain(|(d, g)| !(*g == group && d == dir));
        if hold {
            h.push((dir.to_owned(), group));
        }
    }
}

/// Whether an apply of `group` on the node at `dir` is waiting at a hold
/// ([`hold_apply`]) now: openraft hands a batch to the state machine only after it
/// saved the commit index, so every write before the apply has been made.
#[must_use]
pub fn apply_waiting(dir: &Path, group: GroupId) -> bool {
    crate::store::APPLY_WAITING
        .lock()
        .map(|w| w.iter().any(|(d, g)| *g == group && d == dir))
        .unwrap_or(false)
}

/// Make the next `n` applied batches of `group` on the node at `dir` fail to
/// commit, as a disk that answers EIO or ENOSPC would: each stops the group's
/// Raft core on that batch.
pub fn fail_applies(dir: &Path, group: GroupId, n: u32) {
    if n == 0 {
        return;
    }
    if let Ok(mut f) = crate::store::FAILING.lock() {
        f.push((dir.to_owned(), group, n));
    }
}

/// Make the first row put fail, as on a full disk, when `group`'s state in the store at `dir` is
/// next replaced.
pub fn fail_replace(dir: &Path, group: GroupId) {
    if let Ok(mut f) = crate::store::FAILING_REPLACES.lock() {
        f.push((dir.to_owned(), group));
    }
}

/// Make closing the store of the node at `dir` wait `delay` before RocksDB
/// closes, as a thread descheduled in the middle of dropping the last handle
/// would.
pub fn slow_close(dir: &Path, delay: std::time::Duration) {
    if let Ok(mut d) = crate::store::CLOSE_DELAYS.lock() {
        d.push((dir.to_owned(), delay));
    }
}

/// Make every install of a snapshot on the node at `dir` take `delay` longer, as a large one on
/// a slow disk does.
pub fn slow_installs(dir: &Path, delay: std::time::Duration) {
    if let Ok(mut d) = crate::store::INSTALL_DELAYS.lock() {
        d.retain(|(at, _)| at != dir);
        d.push((dir.to_owned(), delay));
    }
}

/// Make every read of `group`'s state rows on the node at `dir` fail, as a
/// disk answering EIO would, until [`heal_state_reads`].
pub fn fail_state_reads(dir: &Path, group: GroupId) {
    if let Ok(mut f) = crate::store::FAILING_READS.lock() {
        f.push((dir.to_owned(), group));
    }
}

/// Let `group`'s state reads on the node at `dir` succeed again.
pub fn heal_state_reads(dir: &Path, group: GroupId) {
    if let Ok(mut f) = crate::store::FAILING_READS.lock() {
        f.retain(|(d, g)| !(*g == group && d == dir));
    }
}

/// A request to a group's Raft core whose answer can be lost ([`lose_answers`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// A strong read's index.
    Read,
    /// A peer's request for a vote.
    Vote,
}

/// Leave every `asked` of `group`'s Raft core on the node at `dir` without an answer, as a
/// request that reaches the core's queue while it closes is, until [`stop_losing_answers`].
pub fn lose_answers(dir: &Path, group: GroupId, asked: Asked) {
    if let Ok(mut l) = crate::store::LOSING.lock() {
        l.push((dir.to_owned(), group, asked));
    }
}

/// Have what is asked of `group`'s core on the node at `dir` from now on answered again; the
/// answers already lost stay so.
pub fn stop_losing_answers(dir: &Path, group: GroupId) {
    if let Ok(mut l) = crate::store::LOSING.lock() {
        l.retain(|(d, g, _)| !(*g == group && d == dir));
    }
}

/// Where a snapshot build of a group can be held ([`hold_build`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildPoint {
    /// Before it reads the applied state the snapshot is of.
    Read,
    /// After its file is written, before it records the file as the snapshot
    /// the group serves.
    Record,
    /// Not a build: a piece of a snapshot sent to this node, before it writes it. The sender
    /// waits for the answer.
    Receive,
    /// Not a build: a background count of the state's or the log's rows, after its first row.
    Count,
    /// After a count or a build read the state's rows, before it sets their size.
    Settle,
}

/// A build held by [`hold_build`].
pub(crate) struct HeldBuild {
    pub(crate) dir: PathBuf,
    pub(crate) group: GroupId,
    pub(crate) at: BuildPoint,
    /// A build has reached `at` and waits there.
    pub(crate) waiting: bool,
}

/// Hold every snapshot build of `group` on the node at `dir` when it reaches
/// `at`, until [`release_build`]; [`build_waiting`] says when one has, so a
/// test decides what an install or a replace does meanwhile. The build waits
/// on its own thread.
pub fn hold_build(dir: &Path, group: GroupId, at: BuildPoint) {
    if let Ok(mut h) = crate::store::HELD_BUILDS.lock() {
        h.push(HeldBuild {
            dir: dir.to_owned(),
            group,
            at,
            waiting: false,
        });
    }
}

/// Whether a build of `group` on the node at `dir` waits where
/// [`hold_build`] holds it.
#[must_use]
pub fn build_waiting(dir: &Path, group: GroupId) -> bool {
    crate::store::HELD_BUILDS
        .lock()
        .map(|h| {
            h.iter()
                .any(|b| b.waiting && b.group == group && b.dir == dir)
        })
        .unwrap_or(false)
}

/// Let `group`'s builds on the node at `dir` run on.
pub fn release_build(dir: &Path, group: GroupId) {
    if let Ok(mut h) = crate::store::HELD_BUILDS.lock() {
        h.retain(|b| !(b.group == group && b.dir == dir));
    }
}

/// Refuse every message of `group` that reaches the node at `dir` but its batched heartbeats,
/// until [`reconnect`]: a replica that lags and starts no election, on a node that serves
/// everything else.
pub fn cut_off(dir: &Path, group: GroupId) {
    if let Ok(mut c) = crate::store::CUT_OFF.lock() {
        c.push((dir.to_owned(), group));
    }
}

/// Let `group`'s messages reach the node at `dir` again.
pub fn reconnect(dir: &Path, group: GroupId) {
    if let Ok(mut c) = crate::store::CUT_OFF.lock() {
        c.retain(|(d, g)| !(*g == group && d == dir));
    }
}

/// Make the node that opens `dir` next go on leading a group it is voted out of, until
/// `Trigger::refresh_server_state`.
pub fn lead_after_removal(dir: &Path) {
    if let Ok(mut l) = crate::store::LEADS_AFTER_REMOVAL.lock() {
        l.push(dir.to_owned());
    }
}

/// Make the syncs of the write-ahead log that an append or a restart asks for fail on the node at
/// `dir`, as a disk answering EIO would, until [`heal_syncs`]: what was written stays readable. A
/// write synced as it is made, such as a vote, still succeeds.
pub fn fail_syncs(dir: &Path) {
    if let Ok(mut f) = crate::store::FAILING_SYNCS.lock() {
        f.push(dir.to_owned());
    }
}

/// Let the write-ahead log of the node at `dir` sync again.
pub fn heal_syncs(dir: &Path) {
    if let Ok(mut f) = crate::store::FAILING_SYNCS.lock() {
        f.retain(|d| d != dir);
    }
}

/// Cut the write-ahead log of the closed store at `dir` back to what its syncs covered, as a
/// machine that loses power does: a write that returned but was not synced is gone. It keeps the
/// log's older files whole, though a power loss could cut the last writes before a rotation too.
#[expect(clippy::disallowed_methods, reason = "cuts a file short, writes none")]
pub fn lose_unsynced_log(dir: &Path) -> std::io::Result<()> {
    let Some((newest, _)) = newest_wal(dir) else {
        return Ok(());
    };
    let synced = crate::store::SYNCED_TO
        .lock()
        .ok()
        .and_then(|s| s.iter().find(|(d, _, _)| d == dir).cloned());
    let bytes = match synced {
        Some((_, file, bytes)) if file == newest => bytes,
        _ => 0,
    };
    std::fs::OpenOptions::new()
        .write(true)
        .open(newest)?
        .set_len(bytes)
}

/// The newest file of the store's write-ahead log at `dir`, and its length.
pub(crate) fn newest_wal(dir: &Path) -> Option<(std::path::PathBuf, u64)> {
    let files = std::fs::read_dir(crate::store::store_path(dir)).ok()?;
    let newest = files
        .flatten()
        .map(|f| f.path())
        .filter(|p| p.extension().is_some_and(|x| x == "log"))
        .max()?;
    let bytes = newest.metadata().ok()?.len();
    Some((newest, bytes))
}

/// Make every synced write of `group` on the node at `dir` (a log append, a
/// vote, a purge) take `delay` longer, as a slow or contended disk's fsync
/// would, until [`heal_synced_writes`]. The write blocks the thread it runs on
/// and holds the node's write path meanwhile, as an fsync holds RocksDB's
/// write group: every other write of that node, of any group, synced or not,
/// waits for it. Only an append's sync, apart from its write, holds up no other
/// write. [`synced_write_waiting`] names it meanwhile; a long `delay`
/// holds each write until the heal. A `delay` set later is for the writes from then on: one that
/// waits keeps its own.
pub fn slow_synced_writes(dir: &Path, group: GroupId, delay: std::time::Duration) {
    if let Ok(mut s) = crate::store::SLOW_SYNCS.lock() {
        s.retain(|(d, g, _)| !(*g == group && d == dir));
        s.push((dir.to_owned(), group, delay));
    }
}

/// Let `group`'s synced writes on the node at `dir` run at the disk's speed
/// again, a write slowed now included.
pub fn heal_synced_writes(dir: &Path, group: GroupId) {
    if let Ok(mut s) = crate::store::SLOW_SYNCS.lock() {
        s.retain(|(d, g, _)| !(*g == group && d == dir));
    }
}

/// The synced write of `group` on the node at `dir` that waits now where
/// [`slow_synced_writes`] slows it, by a number no other slowed write takes;
/// `None` while none waits.
#[must_use]
pub fn synced_write_waiting(dir: &Path, group: GroupId) -> Option<u64> {
    crate::store::SYNCS_WAITING.lock().ok().and_then(|w| {
        w.iter()
            .find(|(d, g, _)| *g == group && d == dir)
            .map(|(_, _, n)| *n)
    })
}

/// How many writes of the node at `dir` wait now behind a synced write that
/// [`slow_synced_writes`] holds (an apply's commit, a commit index, any write
/// of another group), so a test knows one has reached the held write path.
#[must_use]
pub fn writes_queued(dir: &Path) -> usize {
    crate::store::WRITES_QUEUED
        .lock()
        .map(|q| q.iter().filter(|d| *d == dir).count())
        .unwrap_or(0)
}

/// How long a test's write waits before it is cut ([`crate::Deadline`]): far past any commit a
/// test expects, so only a write that would otherwise hang ends on it.
pub const TEST_WRITE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// A test write's deadline: [`TEST_WRITE_WAIT`] from now.
#[must_use]
pub fn soon() -> crate::Deadline {
    tokio::time::Instant::now() + TEST_WRITE_WAIT
}

/// A log entry of `term` at `index`: `command`, or a blank one, as a new leader's first is.
#[must_use]
pub fn entry(term: u64, index: u64, command: Option<Vec<u8>>) -> crate::types::Entry {
    let leader = openraft::impls::leader_id_adv::LeaderId { term, node_id: 1 };
    crate::types::Entry {
        log_id: crate::types::LogId::new(leader, index),
        payload: command.map_or(openraft::EntryPayload::Blank, |c| {
            openraft::EntryPayload::Normal(crate::types::Bytes(c))
        }),
    }
}

/// A log entry of `term` at `index` that sets the members: one set of voters, or both during a
/// change.
#[must_use]
pub fn members(
    term: u64,
    index: u64,
    voters: Vec<std::collections::BTreeSet<u64>>,
) -> crate::types::Entry {
    let members = openraft::Membership::new_with_defaults(voters, []);
    crate::types::Entry {
        payload: openraft::EntryPayload::Membership(members),
        ..entry(term, index, None)
    }
}

/// What the leader `group` follows sends to end the group's voters with `voters`, after the last
/// entry `group` has, not yet committed.
pub async fn voters_after<M: crate::Machine>(
    group: &crate::Group<M>,
    voters: std::collections::BTreeSet<u64>,
) -> crate::RpcRequest {
    let raft = group.raft();
    let state = raft.with_raft_state(|st| (*st.vote_ref(), st.log_ids.last().copied()));
    let (vote, last) = state.await.expect("the group runs");
    let last = last.expect("the group has entries");
    let mut change = members(0, last.index + 1, vec![voters]);
    change.log_id.leader_id = last.leader_id;
    crate::RpcRequest::Append(openraft::raft::AppendEntriesRequest {
        vote,
        leader_commit: None,
        prev_log_id: Some(last),
        entries: vec![change],
    })
}

/// Stands in for a later leader's message that tells `group` all it has is committed: a real one
/// carries that leader's own entry too, and goes only to the group's members.
pub async fn all_committed<M: crate::Machine>(group: &crate::Group<M>) -> crate::RpcRequest {
    let raft = group.raft();
    let state = raft.with_raft_state(|st| (*st.vote_ref(), st.log_ids.last().copied()));
    let (vote, last) = state.await.expect("the group runs");
    let wrote = last.expect("the group has entries").leader_id.node_id;
    crate::RpcRequest::Append(openraft::raft::AppendEntriesRequest {
        vote: openraft::Vote::new_committed(vote.leader_id.term + 1, wrote),
        leader_commit: last,
        prev_log_id: last,
        entries: vec![],
    })
}

/// The rows of the group `state` is of as digests, snapshots and backups carry them, however this
/// node lays them out, by key.
///
/// # Errors
/// The rows do not read.
pub fn portable_rows(state: &crate::store::GroupState) -> eyre::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut out = Vec::new();
    state.scan(&[], |k, v| {
        let (k, v) = state.db.portable(state.group(), k, v);
        out.push((k.into_owned(), v.into_owned()));
        Ok(true)
    })?;
    out.sort();
    Ok(out)
}

/// Every entry the log of the group `state` is of holds on this node.
///
/// # Errors
/// The log does not read.
pub async fn log_entries(
    state: &crate::store::GroupState,
) -> eyre::Result<Vec<crate::types::Entry>> {
    use openraft::RaftLogReader as _;

    let mut log = crate::store::LogStore::open(state)?;
    Ok(log.try_get_log_entries(..).await?)
}
