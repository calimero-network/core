//! Calimero's replicated log: one Raft group per app instance, plus a system
//! group per cluster, all hosted by one [`Engine`] per node.
//!
//! The engine is generic over what a group replicates ([`Machine`]): it orders
//! opaque command bytes, persists them encrypted, and applies them in order on
//! every replica. Writers that must execute against the latest state (the
//! node runs WASM on the leader) use [`Group::propose`], which serializes
//! proposals per group; the machine refuses, at apply, a command built on
//! stale state, so an append needs no leadership round first.
//!
//! Spec: [Replication](https://calimero-network.github.io/core/protocol/replication/),
//! [Storage](https://calimero-network.github.io/core/protocol/storage/).
//! Crate guide: [`crates/log/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/log/AGENTS.md).

#![allow(
    clippy::result_large_err,
    reason = "openraft's trait signatures fix these error types"
)]
// Tests write their files however is shortest; clippy lints the crate without them too.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use futures_util::{FutureExt, StreamExt as _};
use openraft::error::{ClientWriteError, InitializeError, LinearizableReadError, RaftError};
use openraft::impls::leader_id_adv::LeaderId;
use openraft::raft::linearizable_read::LinearizerOption;
use openraft::raft::WriteOption;
use openraft::{BasicNode, ChangeMembers, Instant as _, Precondition, ServerState};
use tokio::sync::{watch, Mutex, Semaphore};

mod backup_holds;
mod cut;
pub mod digest;
mod flush;
pub mod format;
mod leases;
pub mod machine;
pub mod network;
pub mod quiet;
pub mod records;
pub mod sealed_file;
mod sizes;
mod squeeze;
pub mod state_copy;
mod steady_file;
pub mod store;
#[cfg(feature = "testing")]
pub mod testing;
pub mod timings;
pub mod tuning;
pub mod types;

use backup_holds::{BackupHolds, Space};
pub use backup_holds::{GROUP_MOST, NODE_MOST};
pub use cut::LogBudget;
pub use digest::{Comparison, DigestAt, Digests, LogEnd, OwnDigests, StateDigest, DIGEST_VERSION};
pub use format::{OtherStore, STORE_FORMAT};
pub use leases::SnapshotLease;
#[cfg(any(test, feature = "testing"))]
pub use machine::hidden_state_row;
pub use machine::replay::{Replay, ReplayError};
pub use machine::{
    filter_snapshot_file, portable_rows, read_snapshot_file, read_snapshot_rows,
    write_snapshot_file, Applied, Machine, PortableRow, Shared, SNAPSHOT_FORMAT,
};
use network::Batcher;
pub use network::{
    BoxFuture, RpcRequest, RpcResponse, Transport, HEARTBEAT_BATCH_WINDOW, MAX_APPEND_TIME,
    MAX_HEARTBEATS_PER_BATCH, MAX_OPEN_APPEND_BYTES, MAX_OPEN_SMALL_APPEND_BYTES,
};
pub use openraft::async_runtime::WatchReceiver;
pub use steady_file::SteadyFile;
use store::{Db, LogStore};
pub use store::{GroupState, LogRead, StateTx};
pub use types::{Bytes, GroupId, Metrics, NodeId, Raft};

/// Timing and compaction settings shared by all groups on a node.
#[derive(Clone, Debug)]
pub struct Config {
    pub heartbeat_ms: u64,
    pub election_min_ms: u64,
    pub election_max_ms: u64,
    /// Build a snapshot after this many applied entries. When
    /// [`Config::snapshot_scale_bytes`] is `None` this is the fixed cadence
    /// (openraft's `LogsSinceLast`); when it is `Some`, this is the cadence for
    /// a state small enough to fit one scale unit, and the engine widens it in
    /// proportion to a larger state.
    pub snapshot_every: u64,
    /// Make the snapshot cadence size-aware (on by default, at
    /// [`DEFAULT_SNAPSHOT_SCALE_BYTES`]; `None` keeps the fixed cadence). A full
    /// snapshot re-seals the whole state, so building one every
    /// [`Config::snapshot_every`] entries whatever the state's size makes a
    /// large app re-seal hundreds of MB for a few MB of new log — write
    /// amplification that competes with the write path. When set, a group
    /// snapshots every `snapshot_every * clamp(state_bytes / scale, 1,
    /// MAX_SNAPSHOT_SCALE)` applied entries, where `state_bytes` is the size of
    /// its state rows at its last snapshot, or now ([`Engine::state_bytes`]) if they
    /// shrank since: a state within one `scale` keeps the base
    /// cadence, a `k`-unit state snapshots every `k` intervals (capped at
    /// [`MAX_SNAPSHOT_SCALE`]), so the re-seal stays a bounded fraction of the
    /// bytes written. It also waits until the log since the last one takes over two
    /// budgets ([`LogBudget`]). The engine drives these builds itself, since openraft's
    /// policies are only `LogsSinceLast(n)` and `Never`, on the leader alone:
    /// a follower snapshots when it needs one to cut its log ([`LogBudget`]).
    pub snapshot_scale_bytes: Option<u64>,
    /// The bytes a group's log may take before a replica cuts it.
    pub log_budget: LogBudget,
    /// The memory the node's database may use for its block cache and memtables,
    /// shared by every group ([`store::MemoryBudget`]).
    pub memory: store::MemoryBudget,
    /// The hidden tags whose rows this node keeps in the order of their keys, to read them from
    /// the disk ([`records`]). Each node chooses for itself: what replicas exchange is the same.
    pub ordered_tags: &'static [u8],
}

impl Default for Config {
    fn default() -> Self {
        Self {
            heartbeat_ms: 200,
            election_min_ms: 1200,
            election_max_ms: 2400,
            snapshot_every: 1000,
            snapshot_scale_bytes: Some(DEFAULT_SNAPSHOT_SCALE_BYTES),
            log_budget: LogBudget::default(),
            memory: store::MemoryBudget::default(),
            ordered_tags: &[],
        }
    }
}

/// The default [`Config::snapshot_scale_bytes`]: 16 MiB. A state under it keeps
/// the base cadence (a build of it is short); above it the whole-state re-seal
/// is bounded to about this over [`Config::snapshot_every`] bytes per applied
/// entry (16 KiB at the default 1,000), up to the [`MAX_SNAPSHOT_SCALE`] cap at
/// 1 GiB. Chosen from a measurement in `docs/design/core-performance.md`
/// (item 14).
pub const DEFAULT_SNAPSHOT_SCALE_BYTES: u64 = 16 * 1024 * 1024;

/// The most [`Config::snapshot_every`] is multiplied by for a large state: a
/// state this many `snapshot_scale_bytes` units or larger snapshots at this
/// multiple of the base cadence and no wider, so the log between snapshots
/// (and a new replica's replay) stays bounded however large the state grows.
pub const MAX_SNAPSHOT_SCALE: u64 = 64;

/// Why a proposal or a strong read did not complete.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// This node is not the leader; retry at `leader` if known.
    #[error("not the leader (leader: {leader:?})")]
    NotLeader { leader: Option<(NodeId, String)> },
    /// No majority, shutting down, or another transient failure. The command
    /// may or may not have been committed.
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// The caller's deadline passed first ([`Deadline`]). The outcome is unknown when the
    /// caller is answered: a command handed to Raft before then may still commit (or be
    /// truncated) later, and nothing here undoes it. Retry idempotently (a later pass, the same
    /// key), never as if it failed. `late` learns what became of the entry ([`Late`]), for a
    /// caller that must undo what it did ahead of an entry that never commits.
    #[error("timed out {waiting}; whatever was proposed may still commit")]
    TimedOut { waiting: &'static str, late: Late },
    /// The command is larger than [`MAX_ENTRY_BYTES`]; nothing was appended.
    #[error("entry of {size} bytes exceeds the {max} byte limit")]
    TooLarge { size: usize, max: usize },
}

/// When a write ([`Group::write`], the `propose` family, a membership change) stops waiting.
///
/// openraft 0.10 answers a write that was appended only once it commits or a newer leader
/// truncates it, and a leader that lost its quorum keeps leading (it goes quiet rather than
/// step down), so with no deadline a write appended on such a leader waits for as long as the
/// fault lasts: a reconcile pass, a client call or a proposal behind it in the proposal lock
/// with it. Every wait of a write honours its deadline: the proposal lock, the
/// pipeline's room and drain, the leadership round and the commit. Past it the write answers
/// [`WriteError::TimedOut`], whose outcome is unknown. The proposal lock is released then
/// (dropped with the caller's future), so later proposals build on the applied state and the
/// machine's base check refuses one built on a state the earlier entry changes, should it
/// commit after all.
pub type Deadline = tokio::time::Instant;
/// This node's proposals on a group, held back until it drops ([`Group::hold_proposals`]).
#[derive(Debug)]
pub struct HeldProposals {
    _lock: tokio::sync::OwnedMutexGuard<()>,
    leader: LeaderId<u64, NodeId>, // the group's as the hold began
}

// What a write was waiting for when its deadline passed ([`WriteError::TimedOut`]).
const TRANSFER: &str = "waiting for the target of a leader transfer to lead";
const LOCK: &str = "waiting for the group's earlier proposal";
const DRAIN: &str = "waiting for the entries in flight to commit";
const ROOM: &str = "waiting for room in the pipeline";
const LEAD: &str = "confirming this node leads";
const CATCHING_UP: &str = "waiting for the leader to apply its own log";
const HAND_OVER: &str = "handing the entry to Raft";
const COMMIT: &str = "waiting for the entry to commit";
const MEMBERSHIP: &str = "waiting for the membership change to commit";
const CATCH_UP_LEARNER: &str = "waiting for the learner to catch up";
/// How often [`Group::wait_following`] looks whether a follower got further.
const FOLLOWING_LOOK: Duration = Duration::from_millis(500);

const TARGET_ROUNDS: u32 = 3; // How often a leader asks the voter it hands its lead to for an answer

/// What became of the entry of a write that answered [`WriteError::TimedOut`], learned after
/// the caller stopped waiting: [`Late::settled`].
pub struct Late(std::sync::Mutex<Option<LateState>>);

enum LateState {
    /// Nothing was handed to Raft: the deadline passed before the entry was.
    Never,
    /// Not learned here (a membership change, a learner's catch-up).
    Unknown,
    /// The entry's answer, once Raft gives it.
    Waiting(std::pin::Pin<Box<dyn std::future::Future<Output = Option<bool>> + Send>>),
}

impl Late {
    fn never() -> Self {
        Self(std::sync::Mutex::new(Some(LateState::Never)))
    }

    fn unknown() -> Self {
        Self(std::sync::Mutex::new(Some(LateState::Unknown)))
    }

    /// The late answer of an entry handed to Raft, from its responder's receiver: committed,
    /// or refused at submission (`ForwardToLeader`: this node no longer led, so nothing was
    /// appended). Any other answer is `None`: openraft 0.10 answers `LogEntryDiscarded` both
    /// for an entry a newer leader truncated and for one a snapshot superseded, which another
    /// node may have committed; and no answer means the Raft core stopped first.
    fn answer<R, X>(
        rx: impl std::future::Future<Output = Result<Result<R, ClientWriteError<types::TypeConfig>>, X>>
            + Send
            + 'static,
    ) -> Self {
        Self(std::sync::Mutex::new(Some(LateState::Waiting(Box::pin(
            async move {
                match rx.await {
                    Ok(Ok(_)) => Some(true),
                    Ok(Err(ClientWriteError::ForwardToLeader(_))) => Some(false),
                    _ => None,
                }
            },
        )))))
    }

    /// Wait for what became of the entry: `Some(true)` it committed, `Some(false)` it never
    /// will (the deadline passed before it was handed to Raft, or Raft refused it at
    /// submission), `None` not known (it was discarded from this node's log, the group stopped
    /// first, the write was a membership change, or this was asked already). Waits as long as the entry is pending: under a lost quorum, until
    /// the quorum is back or a newer leader takes over.
    pub fn settled(&self) -> impl std::future::Future<Output = Option<bool>> + Send + 'static {
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        async move {
            match state {
                Some(LateState::Never) => Some(false),
                Some(LateState::Waiting(answer)) => answer.await,
                Some(LateState::Unknown) | None => None,
            }
        }
    }
}

impl std::fmt::Debug for Late {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Late")
    }
}

/// Run `fut` until `deadline`; [`WriteError::TimedOut`] naming `waiting` past it. A wait before
/// the entry is handed to Raft leaves nothing appended ([`Late`] answers `Some(false)`); one
/// after it (a membership change's commit, a learner's catch-up) is not followed up.
async fn by<T>(
    deadline: Deadline,
    waiting: &'static str,
    fut: impl std::future::Future<Output = T>,
) -> Result<T, WriteError> {
    tokio::time::timeout_at(deadline, fut)
        .await
        .map_err(|_elapsed| WriteError::TimedOut {
            waiting,
            late: if [HAND_OVER, COMMIT, MEMBERSHIP, CATCH_UP_LEARNER].contains(&waiting) {
                Late::unknown()
            } else {
                Late::never()
            },
        })
}

/// `answer`, asked of the Raft core behind `raft`, or `Unavailable` once that core has ended: a
/// request that reaches the core's queue as it closes is never answered, and `answer` itself
/// keeps the queue alive. No time limit: a slow core is waited for. On the heap: openraft's
/// futures are large, and every caller up to a request's handler would hold them on its stack.
fn from_core<'a, M: Machine, T: 'a>(
    raft: &Raft<M>,
    answer: impl std::future::Future<Output = T> + Send + 'a,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, WriteError>> + Send + 'a>> {
    let mut core = raft.server_metrics();
    Box::pin(async move {
        let ended = async {
            while core.borrow_and_update().state != ServerState::Shutdown {
                if core.changed().await.is_err() {
                    break;
                }
            }
        };
        tokio::select! {
            biased;
            answer = answer => Ok(answer),
            () = ended => Err(WriteError::Unavailable(
                "the group's Raft core ended before it answered".into(),
            )),
        }
    })
}

/// The largest command a log entry carries. Every replica stores and applies each entry whole,
/// so large content (bundles) goes to the blob store and the entry carries its hash.
pub const MAX_ENTRY_BYTES: usize = 1024 * 1024;

/// The most log bytes one append carries, unless its first entry alone is larger: under 6 MiB
/// as the base64 of a peer request.
pub const MAX_APPEND_BYTES: usize = 4 * 1024 * 1024;

/// The size of one snapshot chunk on the wire.
pub const SNAPSHOT_CHUNK_BYTES: u64 = 1024 * 1024;

/// How long a leader waits, before its first proposal in a term, until it has
/// applied its own log ([`Group::propose_led`]).
pub const CATCH_UP: Duration = Duration::from_secs(2);
/// How long a file of the state waits for the last entry applied to be one replicas keep a digest of,
/// and then for its own look at the state, which a busy group's applies run past.
const DIGEST_ENTRY_WAIT: Duration = Duration::from_secs(120);
const DIGEST_STATE_WAIT: Duration = Duration::from_secs(2);

/// How long a strong read on a voter waits for the voters to elect a leader when it knows none
/// of them leads ([`Group::read_strong`]): past the default election timeout
/// ([`Config::election_max_ms`]) and a vote round, and under the 5 s a node gives a peer to
/// answer a request it forwards, so the asking node still has time to ask the winner.
pub const ELECTION_WAIT: Duration = Duration::from_secs(4);

/// What the leadership check that admitted a proposal found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leadership {
    /// The term this node leads in. Raft has one leader per term, so a value a
    /// leader derives from `(term, its own counter)` is unique cluster-wide.
    pub term: u64,
}

/// What a proposal builder decided.
pub enum Proposal {
    /// Append these command bytes to the log.
    Append(Vec<u8>),
    /// Answer without appending (for example, an idempotent replay).
    Reply(Vec<u8>),
    /// Answer `output` once `entries` are appended, before the next proposal builds. The
    /// answer is confirmed as a reply is, and stands whether or not the entries commit.
    ReplyAfter {
        output: Vec<u8>,
        entries: Vec<Vec<u8>>,
    },
}

/// One step of a staged build ([`Group::propose_led_staged`]).
pub enum Stage<'m, M, P> {
    /// On the applied state, under its read lock: the machine and the log's applied index.
    /// Answer [`Staged::Run`] with everything the slow part needs, owned.
    Read(&'m M, u64),
    /// After the read lock is released (the proposal lock is still held): what the read
    /// step handed on. Answer [`Staged::Done`].
    Run(P),
}

/// A one-step builder as a staged one: everything in [`Stage::Read`].
fn at_once<M>(
    stage: Stage<'_, M, std::convert::Infallible>,
    build: &mut impl FnMut(&M, u64) -> Proposal,
) -> Staged<std::convert::Infallible> {
    match stage {
        Stage::Read(m, applied) => Staged::Done(build(m, applied)),
        Stage::Run(never) => match never {},
    }
}

/// What a pipelined build reads besides the machine ([`Group::propose_pipelined`]).
#[derive(Clone, Copy, Debug)]
pub struct Basis {
    /// The term this node leads in, as [`Group::propose_led`] hands it.
    pub leadership: Leadership,
    /// The digest of the state the build reads ([`StateTx::digest`]): the group's applied
    /// state, or that state with the entries in flight applied ahead of the log.
    pub digest: [u8; 32],
    /// Whether the build reads the entries in flight applied ahead of the log (a state that
    /// may never exist, should one of them take another index or fail). A build with an
    /// effect outside the group (another app's call, an outbound request) answers a
    /// [`Proposal::Reply`] instead, which is built again on the applied state once the
    /// entries in flight have their answers.
    pub ahead: bool,
}

/// The machine as the entries in flight leave it ([`Group::propose_pipelined`]).
struct Spec<M> {
    machine: M,
    /// The rows the entries in flight wrote.
    ahead: Ahead,
    /// The state's digest after them.
    digest: StateDigest,
    /// The index the last of them was predicted to take.
    last: u64,
    /// The term they were proposed in.
    term: u64,
}

/// The rows the entries in flight wrote, over the group's rows ([`Group::propose_pipelined`]).
/// One persistent map that each entry built ahead adds its rows to and each entry the group
/// applied takes its rows from, so a build reads it with no copy of the rest
/// ([Calls overlap their commits](https://calimero-network.github.io/core/protocol/write-path/#calls-overlap-their-commits)).
#[derive(Default)]
struct Ahead {
    /// Every row an entry in flight wrote, the latest write of each key.
    rows: store::Overlay,
    /// Which entry (by the index it was predicted to take) wrote each key in `rows` last.
    writer: HashMap<Vec<u8>, u64>,
    /// Each entry's keys, by that index, oldest first.
    entries: std::collections::VecDeque<(u64, Vec<Vec<u8>>)>,
}

impl Ahead {
    /// Take out the rows of the entries the group applied (at or below `applied`): the
    /// database holds them. A key a later entry in flight wrote again keeps that entry's row.
    fn applied(&mut self, applied: u64) {
        while self.entries.front().is_some_and(|(i, _)| *i <= applied) {
            let Some((index, keys)) = self.entries.pop_front() else {
                break;
            };
            for key in keys {
                if self.writer.get(&key) == Some(&index) {
                    let _gone = self.writer.remove(&key);
                    let _row = self.rows.remove(&key);
                }
            }
        }
    }

    /// Add the rows the entry predicted to take `index` wrote.
    fn add(&mut self, index: u64, rows: store::Staged) {
        let keys = rows.keys().cloned().collect();
        for (key, row) in rows {
            let _was = self.writer.insert(key.clone(), index);
            let _was = self.rows.insert(key, row);
        }
        self.entries.push_back((index, keys));
    }
}

/// What the entries in flight share with the tasks awaiting them.
struct Pipeline {
    /// How many are in flight.
    inflight: watch::Sender<usize>,
    /// One of them took another index than predicted, failed, or applied otherwise than ahead
    /// of the log: the machine they leave is wrong, so nothing more is built on it.
    broken: AtomicBool,
}

impl Pipeline {
    fn inflight(&self) -> usize {
        *self.inflight.borrow()
    }

    /// Wait until no entry is in flight.
    async fn drained(&self) {
        let mut rx = self.inflight.subscribe();
        let _done = rx.wait_for(|n| *n == 0).await;
    }

    /// Wait until fewer than [`MAX_PIPELINE_DEPTH`] entries are in flight.
    async fn room(&self) {
        let mut rx = self.inflight.subscribe();
        let _room = rx.wait_for(|n| *n < MAX_PIPELINE_DEPTH).await;
    }
}

/// The most entries [`Group::propose_pipelined`] keeps in flight on one group: the next
/// proposal waits for one of them to answer. Each in flight keeps its writes in the overlay
/// the next build reads through, so the depth bounds that memory and the work a broken chain
/// throws away.
pub const MAX_PIPELINE_DEPTH: usize = 32;

/// The proposal a staged build's read step answered, running its run step if it asked for one.
fn finish<M, P>(
    staged: Staged<P>,
    mut run: impl FnMut(Stage<'_, M, P>) -> Staged<P>,
) -> Result<Proposal, WriteError> {
    match staged {
        Staged::Done(proposal) => Ok(proposal),
        Staged::Run(handed) => match run(Stage::Run(handed)) {
            Staged::Done(proposal) => Ok(proposal),
            Staged::Run(_) => Err(WriteError::Unavailable(
                "a staged build asked to run twice".into(),
            )),
        },
    }
}

/// What a step of a staged build answers.
pub enum Staged<P> {
    /// The proposal.
    Done(Proposal),
    /// Go on in [`Stage::Run`] with this, once the read lock is released.
    Run(P),
}

/// The result of a proposal.
#[derive(Debug)]
pub struct Proposed {
    /// The log index of the appended entry, or the applied index for a reply.
    pub index: u64,
    /// The machine's output for the entry, or the reply bytes.
    pub output: Vec<u8>,
    /// Whether an entry was appended.
    pub appended: bool,
    /// For each entry of a [`Proposal::ReplyAfter`], whether it was appended.
    pub left: Vec<bool>,
}

/// A snapshot of a group's Raft status.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Status {
    pub group: GroupId,
    pub leader: Option<NodeId>,
    pub is_leader: bool,
    pub term: u64,
    pub last_log: Option<u64>,
    pub applied: u64,
    pub voters: Vec<NodeId>,
    pub learners: Vec<NodeId>,
    /// Why this node's Raft core of the group stopped, while it is stopped:
    /// the group restarts it from the disk ([`RESTART_FIRST`]). Not
    /// serialized, nor `restarts`: the node's API answers a status in the
    /// shape clients know, and reports these as metrics.
    #[serde(skip)]
    pub stopped: Option<String>,
    /// How many times this node tried to restart the group's core since the
    /// group started here (a try that re-applies the failing batch fails too).
    #[serde(skip)]
    pub restarts: u64,
    /// How many times this node cut the log past what a follower or a backup still needed
    /// ([`Group::holds_broken`] has them by reason).
    #[serde(skip)]
    pub holds_broken: u64,
}

/// How long a group whose Raft core stopped (a write the disk refused, a
/// machine that panicked, an entry it could not apply) waits before it
/// restarts the core from the disk; each restart that stops again within
/// [`RESTART_MAX`] doubles the wait, up to that.
pub const RESTART_FIRST: Duration = Duration::from_secs(1);

/// The longest a stopped group waits before it restarts its core again, and
/// how long a restarted core must run before the wait starts over from
/// [`RESTART_FIRST`].
pub const RESTART_MAX: Duration = Duration::from_secs(300);

/// What a group needs to start its Raft core again ([`Group::restart`]).
struct Reopen {
    db: Arc<Db>,
    batcher: Arc<Batcher>,
    config: Arc<openraft::Config>,
    applied_tx: Arc<watch::Sender<u64>>,
    /// Set once the engine stops or removes the group: no restart after that.
    closed: Arc<AtomicBool>,
    restarts: AtomicU64,
    /// By [`cut::Reason`].
    broken_holds: [cut::BrokenHolds; cut::Reason::ALL.len()],
    backup_holds: Arc<BackupHolds>,
    /// See [`Group::set_read_lease`].
    read_lease: RwLock<ReadLease>,
    /// See [`Group::confirmations`].
    confirmations: AtomicU64,
    log: LogStore,
    /// See [`Engine::counting`].
    counting: Arc<Semaphore>,
}

/// A leader's read lease ([`Group::read_strong`]): until `until`, no other leader can have
/// been elected, so this node, still leader of `term` with membership `membership`, serves a
/// strong read at its commit index without a majority round.
#[derive(Clone, Copy, Debug)]
struct Lease {
    term: u64,
    membership: Option<u64>,
    until: LeaseTime,
}

/// When a group's leader may take a read lease ([`Group::set_read_lease`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ReadLease {
    #[default]
    Off,
    /// Whichever nodes vote in the group.
    On,
    /// While every voter of the group is one of these nodes, each until its time.
    Among(Arc<BTreeMap<NodeId, LeaseTime>>),
}

impl ReadLease {
    fn allows(&self, mut voters: impl Iterator<Item = NodeId>) -> bool {
        match self {
            Self::Off => false,
            Self::On => true,
            Self::Among(nodes) => lease_clock()
                .is_some_and(|now| voters.all(|v| nodes.get(&v).is_some_and(|until| now < *until))),
        }
    }
}

impl From<bool> for ReadLease {
    fn from(on: bool) -> Self {
        if on {
            Self::On
        } else {
            Self::Off
        }
    }
}

/// A time on [`lease_clock`].
#[cfg(target_os = "linux")]
pub type LeaseTime = Duration;
/// A time on [`lease_clock`].
#[cfg(not(target_os = "linux"))]
pub type LeaseTime = tokio::time::Instant;

/// Now, on the clock that times a lease; `None` when it cannot be read. On Linux it is a clock that
/// counts suspended time.
#[must_use]
pub fn lease_clock() -> Option<LeaseTime> {
    let now = boot_clock();
    #[cfg(feature = "testing")]
    let now = testing::moved_lease_clock(now);
    now
}

#[cfg(target_os = "linux")]
fn boot_clock() -> Option<LeaseTime> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `clock_gettime` writes only the `timespec` it is handed, which outlives the call.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut ts) };
    let (secs, nanos) = (u64::try_from(ts.tv_sec), u32::try_from(ts.tv_nsec));
    (rc == 0).then_some(Duration::new(secs.ok()?, nanos.ok()?))
}

#[cfg(not(target_os = "linux"))]
#[expect(clippy::unnecessary_wraps, reason = "as on Linux")]
fn boot_clock() -> Option<LeaseTime> {
    Some(tokio::time::Instant::now())
}

/// A leader's lease, and the terms it takes none in: a voter asked to take the lead is elected
/// without waiting for the lease to end.
#[derive(Debug, Default)]
struct LeaseSlot {
    lease: Option<Lease>,
    /// Transfers on their way to the core, which names the term it takes each in.
    asking: u32,
    /// The newest term a transfer was asked in; openraft takes none back within its term.
    given_up: Option<u64>,
}

impl LeaseSlot {
    /// Whether a leader of `term` may hold a lease.
    fn open_in(&self, term: u64) -> bool {
        self.asking == 0 && self.given_up.is_none_or(|t| term > t)
    }
}

/// How long a read lease lasts after the majority round that confirmed leadership began:
/// the shortest election timeout less a margin for clock-rate differences and timer slack
/// (a tenth of it, at least 50 ms). A follower that answered the round refuses to vote for
/// the longest election timeout after (openraft's leader lease), so no other leader can be
/// elected before the lease ends.
/// ([Strong views](https://calimero-network.github.io/core/protocol/reads/))
fn lease_len(config: &openraft::Config) -> Duration {
    let min = Duration::from_millis(config.election_timeout_min);
    min.saturating_sub((min / 10).max(Duration::from_millis(50)))
}

trait RpcTarget: Send + Sync {
    fn handle(&self, request: RpcRequest) -> BoxFuture<RpcResponse>;
    fn shutdown(&self) -> BoxFuture<()>;
    /// Delete the group's data from this node (after [`Self::shutdown`]): a
    /// snapshot build openraft still runs records nothing for it after.
    fn drop_data(&self) -> eyre::Result<()>;
    /// Make the group's data durable and leave it to the next start of the group (after
    /// [`Self::shutdown`]): a snapshot build openraft still runs records nothing for it after.
    fn leave_data(&self) -> eyre::Result<()>;
    /// Whether this node is one of the group's [`Group::counted_voters`].
    fn votes(&self) -> bool;
    /// The engine's heartbeat tick ([`heartbeat_ticker`]): send the group's
    /// heartbeats if it leads here. openraft's own heartbeat timer is off
    /// (`enable_heartbeat: false`), so every group's go out together and
    /// those to one peer join one batch.
    fn tick(&self) -> BoxFuture<()>;
    /// The size-aware snapshot check ([`snapshot_supervisor`]): if this node
    /// has applied enough entries past the group's last snapshot
    /// for the state's size (`snapshot_every * clamp(state_bytes / scale, 1,
    /// MAX_SNAPSHOT_SCALE)`) and their log is long enough ([`cut::is_long_after`]),
    /// trigger a build. A follower keeps no file and records a
    /// snapshot only to cut its log ([`RpcTarget::cut_log`]). A stopped core or a
    /// group without the entries does nothing.
    fn snapshot_if_due(&self, every: u64, scale: u64, budget: LogBudget) -> BoxFuture<()>;
    /// Keep the snapshot file at rest only where the group is led ([`snapshot_supervisor`]).
    /// While no leader is known, whatever was kept stays.
    fn follow_leader(&self) -> BoxFuture<()>;
    /// Cut this replica's log if it outgrew its budget ([`cut::decide`]), after a snapshot when
    /// the last one is too old to cut to.
    fn cut_log(&self, budget: LogBudget) -> BoxFuture<()>;
    /// What quieting reads of the group on a tick ([`quiet::View`]); its members and their
    /// matched indexes only when `full` (a group about to be quieted), so the per-tick check
    /// of every group copies no membership.
    fn quiet_view(&self, full: bool) -> quiet::View;
    /// Whether this node leads the group now (its metrics; no round).
    fn leads(&self) -> bool;
    /// Turn the group's automatic elections on or off here (off while it is quiet: no
    /// heartbeat resets its election timer). Off ends a [`Group::wait_for_leader`].
    fn set_elect(&self, on: bool);
}

/// One Raft group on this node.
pub struct Group<M: Machine> {
    id: GroupId,
    node: NodeId,
    /// The group's Raft core here; replaced when a stopped one is restarted.
    raft: RwLock<Raft<M>>,
    reopen: Reopen,
    shared: Shared<M>,
    state: GroupState,
    applied_rx: watch::Receiver<u64>,
    opened: std::time::Instant,
    propose_lock: Arc<Mutex<()>>,
    /// Entries proposed ahead of the log ([`Group::propose_pipelined`]): the machine as they
    /// leave it, while any is in flight.
    spec: std::sync::Mutex<Option<Spec<M>>>,
    pipeline: Arc<Pipeline>,
    /// This leader's read lease, while it has one ([`Lease`]).
    lease: Arc<std::sync::Mutex<LeaseSlot>>,
    /// The term this node last caught up in ([`Group::propose_led`]): it applied
    /// its whole log once after taking the lead in that term. 0: never.
    caught_up: std::sync::atomic::AtomicU64,
    /// The snapshot a leader is sending this node, piece by piece ([`network::SnapshotChunk`]).
    receiving: Arc<Mutex<Option<Receiving>>>,
    left: bool, // whether this node left the group before ([`Engine::mark_left`])
    closed: watch::Sender<bool>, // whether it proposes no entry any more ([`Group::end_proposals`])
    elections: Arc<std::sync::Mutex<Elections>>,
    /// How far each follower is through the snapshot this node sends it.
    sent: network::SnapshotsSent,
}

/// Why a group's copy here stands for no election, if it does not. One reason at a time, so what
/// ends one never ends the other.
#[derive(Default)]
struct Elections {
    off: Option<ElectionsOff>,
    waits: u64, // how often [`Group::wait_for_leader`] began a wait
}

#[derive(Clone, Copy, PartialEq)]
enum ElectionsOff {
    Quiet, // or for good, on a node about to stop
    AwaitsLeader,
}

fn lock_elections(e: &std::sync::Mutex<Elections>) -> std::sync::MutexGuard<'_, Elections> {
    e.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A snapshot file being received: the pieces so far, written to `path`, which goes with this
/// unless it is installed.
struct Receiving {
    vote: types::Vote,
    id: String,
    path: SnapshotLease,
    /// Where the next piece starts.
    next: u64,
}

/// Whether `node` is one of the voters `m` names.
fn votes(node: NodeId, m: &types::Metrics) -> bool {
    let membership = m.membership_config.membership();
    membership.voter_ids().any(|v| v == node)
}

/// Whether `node` is one of the voters `m` names and knows no voter that leads them.
fn electing(node: NodeId, m: &types::Metrics) -> bool {
    votes(node, m) && !m.current_leader.is_some_and(|leader| votes(leader, m))
}

/// The members of `committed` and of `newest`, which may commit yet, each with whether it votes in
/// both, and in no change of voters under way.
fn members_of(
    committed: &types::StoredMembership,
    newest: &types::StoredMembership,
) -> BTreeMap<NodeId, bool> {
    let settled = newest.membership().get_joint_config().len() == 1;
    let votes = |m: &types::StoredMembership, id| m.voter_ids().any(|v| v == id);
    (committed.nodes().chain(newest.nodes()))
        .map(|(id, _)| (*id, settled && votes(committed, *id) && votes(newest, *id)))
        .collect()
}

fn closed_here() -> WriteError {
    WriteError::NotLeader { leader: None } // its entry never commits, so its caller may undo it
}

fn has_no_log<M: Machine>(raft: &Raft<M>) -> bool {
    raft.metrics().borrow_watched().last_log_index.is_none()
}

fn forward<E>(leader_id: Option<NodeId>, leader_node: Option<BasicNode>) -> Result<E, WriteError> {
    Err(WriteError::NotLeader {
        leader: leader_id.map(|id| (id, leader_node.map(|n| n.addr).unwrap_or_default())),
    })
}

impl<M: Machine> Group<M> {
    #[must_use]
    pub const fn id(&self) -> GroupId {
        self.id
    }

    /// The group's Raft core on this node (a new one after a restart).
    #[must_use]
    pub fn raft(&self) -> Raft<M> {
        self.raft
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The group's Raft metrics on this node, as they stand.
    #[must_use]
    pub fn metrics(&self) -> types::Metrics {
        self.raft().metrics().borrow_watched().clone()
    }

    /// How long ago a majority last acknowledged this node as leader; `None` when it does
    /// not lead or has heard from none yet.
    #[must_use]
    pub fn quorum_ack_age(&self) -> Option<Duration> {
        self.metrics().last_quorum_acked.map(|at| at.elapsed())
    }

    /// How long this node has known no leader of the group: zero while it knows one. Counted since
    /// its Raft core first said so, or since [`Self::count_leaderless_anew`].
    #[must_use]
    pub fn leaderless_for(&self) -> Duration {
        let led = self.metrics().current_leader.is_some();
        self.state.flags.leaderless_for(led)
    }

    /// Count [`Self::leaderless_for`] from its next look on: the group's leader has just answered.
    pub fn count_leaderless_anew(&self) {
        self.state.flags.count_leaderless_anew();
    }

    /// On the leader: itself and the members that answered it within an election timeout.
    #[must_use]
    pub fn answering(&self) -> BTreeSet<NodeId> {
        let within = Duration::from_millis(self.raft().config().election_timeout_max);
        let heard = self.metrics().heartbeat.into_iter().flatten();
        heard
            .filter(|(_, at)| at.as_ref().is_some_and(|at| at.elapsed() < within))
            .map(|(id, _)| id)
            .chain([self.node])
            .collect()
    }

    /// The log's last purged index and the cut it needs now, if any.
    fn next_cut(&self, raft: &Raft<M>, budget: LogBudget) -> Option<(u64, cut::Cut)> {
        let bytes = self.reopen.db.log_bytes(self.id).ok()?;
        let fresh_from = &self.state.flags.fresh_from;
        let within = cut::reachable_within(&self.reopen.config);
        if bytes.is_some_and(|b| b <= budget.min) {
            fresh_from.set(0, within);
            return None;
        }
        let state_bytes = self.reopen.db.state_bytes(self.id).ok()?;
        let recorded = machine::last_snapshot(&self.reopen.db, self.id).ok()?;
        let watched = raft.metrics();
        let m = watched.borrow_watched();
        if m.running_state.is_err() {
            return None;
        }
        let purged = m.purged.map_or(0, |l| l.index);
        // Just after a start openraft has not reported the snapshot it holds.
        let covered = m.snapshot.map(|l| l.index).or(recorded.map(|(at, _)| at));
        let covered = covered.unwrap_or(0);
        // Unknown, it is under every hold's limit.
        let log = cut::Extent::of(&m, self.applied(), bytes.unwrap_or(0));
        let most = budget.held(state_bytes.unwrap_or(0));
        let backup = self.reopen.backup_holds.of(self.id, most);
        if let Some(hold) = backup.filter(|h| h.after >= purged) {
            let held = log.applied_after(hold.after);
            self.reopen.backup_holds.grew(self.id, hold, held);
        }
        let (true, Some(state_bytes)) = (bytes.is_some(), state_bytes) else {
            // Being counted, which takes hours for a large state and starts over with the node.
            fresh_from.set(0, within);
            let cut = cut::decide_uncounted(log, covered, backup)?;
            return Some((purged, cut));
        };
        let sealed = fresh_from.last_sealed();
        fresh_from.set(cut::fresh_from(log, state_bytes, budget, sealed), within);
        let answers = |id: NodeId| answers_heartbeats(&m, id, within);
        let sent = self.reopen.batcher.indexes_sent(self.id, within, answers);
        let sent = sent.into_iter().map(|after| cut::Hold {
            after,
            fixed: true,
            most,
            reason: cut::Reason::Snapshot,
        });
        // Every reason to keep the log longer is one more of these.
        let holds = (sent.chain(entries_needed(&m, self.node, within, most))).chain(backup);
        let follows = self.state.flags.led_elsewhere.load(Ordering::Acquire);
        let file_bytes = if follows { 0 } else { state_bytes };
        let cut = cut::decide(log, state_bytes, file_bytes, covered, budget, holds)?;
        Some((purged, cut))
    }

    /// Count a log that a backup holds, soon: a hold's limit is in bytes, and the group's turn in
    /// [`count_sizes`] may be hours away.
    fn count_held_log(&self) -> BoxFuture<()> {
        let (log, closed) = (self.reopen.log.clone(), Arc::clone(&self.reopen.closed));
        let (group, holds) = (self.id, Arc::clone(&self.reopen.backup_holds));
        Box::pin(async move {
            let stop = move || closed.load(Ordering::Acquire);
            let count = store::off_workers(move || log.count(&stop).map_err(store::io));
            holds.count(group, count).await;
        })
    }

    /// Why this node's Raft core of the group stopped, while it is stopped.
    #[must_use]
    pub fn stopped(&self) -> Option<String> {
        let mut m = self.raft().metrics();
        let reason = match &m.borrow_watched().running_state {
            Ok(()) => None,
            Err(e) => Some(e.to_string()),
        };
        // A closed watch answers at once; an open one with nothing new waits.
        reason.or_else(|| {
            matches!(m.changed().now_or_never(), Some(Err(_)))
                .then(|| "the Raft core ended".to_owned())
        })
    }

    /// Tests only (feature `testing`): stop this group's Raft core and start a new one, as
    /// [`supervise`] does after a fault. `true` once the new core runs.
    #[cfg(feature = "testing")]
    pub async fn restart_for_test(&self) -> bool {
        let _stopped = self.raft().shutdown().await;
        matches!(self.restart().await, Ok(true))
    }

    /// Start the group's Raft core again, on what the disk holds: the applied state is read from
    /// it again ([`machine::reload`]), and the new core takes the log from there. `false` if the
    /// group closed meanwhile, so no core runs.
    async fn restart(&self) -> eyre::Result<bool> {
        let _n = self.reopen.restarts.fetch_add(1, Ordering::AcqRel);
        let old = self.raft();
        let _stopped = old.shutdown().await;
        {
            // A std lock and a read of the whole state: on the blocking pool.
            let shared = Arc::clone(&self.shared);
            let (db, state) = (Arc::clone(&self.reopen.db), self.state.clone());
            let applied_tx = Arc::clone(&self.reopen.applied_tx);
            let group = self.id;
            tokio::task::spawn_blocking(move || {
                // The new core counts every entry it finds as this node's, and the stopped one may
                // have left some whose sync failed or has not run.
                db.sync(&[group])?;
                let mut st = shared
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                shared.clear_poison();
                // Set under this lock: the rows may be of the group started again since.
                if state.flags.removed.load(Ordering::Acquire) {
                    return Ok(());
                }
                machine::reload(&db, &state, &mut st, &applied_tx)
            })
            .await??;
        }
        // Closed meanwhile, the group may run again on this log: a core opened now would apply
        // that one's entries to this state.
        if self.reopen.closed.load(Ordering::Acquire) {
            return Ok(false);
        }
        let sm = machine::StateMachine::reopened(
            self.id,
            Arc::clone(&self.reopen.db),
            self.state.clone(),
            Arc::clone(&self.shared),
            Arc::clone(&self.reopen.applied_tx),
        );
        let log = self.reopen.log.clone();
        let network = network::Network {
            node: self.node,
            group: self.id,
            batcher: Arc::clone(&self.reopen.batcher),
            sent: Arc::clone(&self.sent),
        };
        let raft = Raft::new(self.node, Arc::clone(&self.reopen.config), network, log, sm).await?;
        // Checked and swapped under the lock `shutdown` closes the group
        // under, so a group stopped meanwhile never gets a live core back.
        let unused = {
            let mut slot = self
                .raft
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.reopen.closed.load(Ordering::Acquire) {
                Some(raft)
            } else {
                *slot = raft;
                None
            }
        };
        if let Some(raft) = unused {
            let _stopped = raft.shutdown().await;
            return Ok(false);
        }
        self.no_elections_while_stopping();
        // A new core holds no lease.
        self.lease_slot().lease = None;
        // A new core is a new leadership: catch up again before proposing.
        self.caught_up.store(0, Ordering::Release);
        Ok(true)
    }

    /// A new Raft core stands for elections. Called once it is in its place, where
    /// [`Engine::take_no_lead`] finds it too, so one of the two turns them off.
    fn no_elections_while_stopping(&self) {
        if self.reopen.batcher.stopping.load(Ordering::Relaxed) {
            self.set_elect(false);
        }
    }

    /// Run `last` on the stopped group's data, which nothing of this group writes after.
    fn close_data(&self, last: impl FnOnce(&Db) -> eyre::Result<()>) -> eyre::Result<()> {
        // openraft does not wait for a snapshot build, an apply or an install when its
        // core shuts down. Under both locks none is between its check and its write
        // (`StateMachine::refuse_if_removed`), so one that runs on finds the
        // group removed and leaves no row, checkpoint, record or file behind.
        let _record = self.state.lock_snapshot_record();
        let _applied = self
            .shared
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.state.flags.removed.store(true, Ordering::Release);
        // A count of the log still running writes nothing after this.
        let _log = self.reopen.log.lock_size();
        last(&self.state.db)
    }

    /// The group's durable state on this node.
    #[must_use]
    pub fn state(&self) -> &GroupState {
        &self.state
    }

    /// Form the group with these voters. Harmless if it was already formed, also where this
    /// node left it ([`Engine::mark_left`]).
    pub async fn initialize(&self, voters: BTreeMap<NodeId, String>) -> eyre::Result<()> {
        if self.left {
            return Ok(());
        }
        let members: BTreeMap<NodeId, BasicNode> = voters
            .into_iter()
            .map(|(id, addr)| (id, BasicNode { addr }))
            .collect();
        let raft = self.raft();
        match from_core(&raft, raft.initialize(members)).await? {
            Ok(()) | Err(RaftError::APIError(InitializeError::NotAllowed(_))) => Ok(()),
            Err(e) => Err(eyre::eyre!("initialize group {}: {e}", self.id)),
        }
    }

    /// Confirm leadership with a majority (a heartbeat round) and wait until
    /// this node has applied everything committed before it; answers that
    /// read index. A round that misses a majority (a follower slow to answer one heartbeat)
    /// is tried again once per heartbeat, until the longest election timeout has passed.
    /// A leader whose last quorum acknowledgement is older than openraft's leader lease
    /// (`election_timeout_max`, its CheckQuorum) refuses new writes with an empty
    /// `ForwardToLeader`. A quiet group's leader sends no heartbeats ([`quiet`]), so its lease
    /// lapses while the group is idle: one confirmation round renews it before a write. A
    /// group in use is acknowledged every heartbeat and skips this.
    async fn renew_quorum_if_lapsed(&self) -> Result<(), WriteError> {
        let raft = self.raft();
        let lapsed = {
            let config = raft.config();
            let margin = Duration::from_millis(config.heartbeat_interval);
            let lease = Duration::from_millis(config.election_timeout_max);
            let metrics = raft.metrics();
            let m = metrics.borrow_watched();
            m.state == ServerState::Leader
                && m.last_quorum_acked
                    .as_ref()
                    .is_none_or(|at| openraft::Instant::elapsed(&**at) + margin >= lease)
        };
        if lapsed {
            let _index = self.confirm_leader().await?;
        }
        Ok(())
    }

    async fn confirm_leader(&self) -> Result<u64, WriteError> {
        let config = Arc::clone(self.raft().config());
        let heartbeat = Duration::from_millis(config.heartbeat_interval);
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(config.election_timeout_max);
        // Once and in this order: an answer to any message sent since `began` may confirm a round.
        let lease_from = lease_clock();
        let before = self.leadership_now().await;
        let began = tokio::time::Instant::now();
        loop {
            let round = tokio::time::Instant::now();
            // Not `ensure_linearizable`: on openraft 0.10 it then waits for this node to apply
            // the read index with no time limit, so a leader whose applies stall (a disk that
            // holds its commit) held every strong read, and the request behind it, forever.
            // The wait is bounded by this confirmation's deadline instead, and a read the
            // apply has not reached by then is `Unavailable`. Regression:
            // `a_strong_read_on_a_leader_whose_applies_stall_answers_unavailable_in_time`.
            let raft = self.raft();
            // A round is short, as a quiet group sends no other heartbeat. openraft counts the age
            // back from when it takes the request, after `round`: never to before `began`.
            let one_round = LinearizerOption::new(Some(round - began), true)
                .with_wait_timeout(heartbeat.min(deadline.saturating_duration_since(round)));
            let asked = async {
                #[cfg(feature = "testing")]
                self.reopen.db.lose(self.id, testing::Asked::Read).await;
                raft.get_read_linearizer(one_round).await
            };
            let confirmed = from_core(&raft, asked).await?;
            let forwards = matches!(
                &confirmed,
                Err(RaftError::APIError(LinearizableReadError::ForwardToLeader(
                    _
                )))
            );
            if !forwards {
                let _before = self.reopen.confirmations.fetch_add(1, Ordering::Relaxed);
            }
            match confirmed {
                Ok(linearizer) => {
                    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                    let ready = linearizer
                        .try_await_ready(&raft, Some(left))
                        .await
                        .map_err(|e| WriteError::Unavailable(e.to_string()))?;
                    let Ok(read) = ready else {
                        return Err(WriteError::Unavailable(
                            "this node did not apply the read index in time".into(),
                        ));
                    };
                    if let Some(from) = lease_from {
                        self.renew_lease(before, from + lease_len(&config)).await;
                    }
                    return Ok(read.read_log_id().index());
                }
                Err(RaftError::APIError(LinearizableReadError::ForwardToLeader(f))) => {
                    return forward(f.leader_id, f.leader_node)
                }
                Err(RaftError::APIError(LinearizableReadError::QuorumNotEnough(_)))
                    if round + heartbeat < deadline =>
                {
                    tokio::time::sleep_until(round + heartbeat).await;
                }
                Err(e) => return Err(WriteError::Unavailable(e.to_string())),
            }
        }
    }

    /// Have this group's leader serve strong reads from a lease, without a majority round,
    /// for a while after each round ([`Group::read_strong`]), and its Raft core refuse to vote
    /// for the longest election timeout after it starts. Off by default: the lease assumes
    /// this node's monotonic clock runs at the followers' rate, which the caller vouches for
    /// (the node checks its clock source). Every replica of a group must set it alike: the
    /// vote hold is what keeps another leader from being elected inside a lease. The voters
    /// [`ReadLease::Among`] names are compared with the group's each time a lease is taken or used.
    /// ([Strong views](https://calimero-network.github.io/core/protocol/reads/))
    pub fn set_read_lease(&self, lease: impl Into<ReadLease>) {
        let lease = lease.into();
        let off = lease == ReadLease::Off;
        *self
            .reopen
            .read_lease
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = lease;
        if off {
            self.lease_slot().lease = None;
        }
    }

    fn lease_setting(&self) -> ReadLease {
        self.reopen
            .read_lease
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn lease_slot(&self) -> std::sync::MutexGuard<'_, LeaseSlot> {
        self.lease
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether this group's leader may serve strong reads from a lease
    /// ([`Group::set_read_lease`]), as last set and with the voters it has now.
    #[must_use]
    pub fn read_lease(&self) -> bool {
        self.lease_setting()
            .allows(self.counted_voters().into_iter())
    }

    /// How many majority rounds this node took as the leader to confirm that it leads.
    #[must_use]
    pub fn confirmations(&self) -> u64 {
        self.reopen.confirmations.load(Ordering::Relaxed)
    }

    /// This node's leadership as its Raft core holds it now: whether it leads and may hold a lease
    /// (it votes, as a leader voted out does not, and its voters allow one), its term, its commit
    /// index and the log index of its effective membership. Asks the local core, no round to the
    /// followers.
    async fn leadership_now(&self) -> Option<(bool, u64, u64, Option<u64>)> {
        let (me, setting) = (self.node, self.lease_setting());
        let raft = self.raft();
        let state = raft.with_raft_state(move |st| {
            let members = st.membership_state.effective();
            let votes = members.voter_ids().any(|v| v == me);
            (
                votes
                    && setting.allows(members.voter_ids())
                    && st.server_state == ServerState::Leader,
                st.vote_ref().leader_id().term,
                st.cluster_committed().map_or(0, |l| l.index),
                st.membership_state.effective().log_id().map(|l| l.index),
            )
        });
        from_core(&raft, state).await.ok()?.ok()
    }

    /// After a majority round that began while this node was `before` and confirmed it
    /// leads: a lease until `until`, if leases are on and it still leads the same term with
    /// the same membership.
    async fn renew_lease(&self, before: Option<(bool, u64, u64, Option<u64>)>, until: LeaseTime) {
        if self.lease_setting() == ReadLease::Off {
            return;
        }
        let (Some((true, term, _, membership)), Some((true, term_now, _, membership_now))) =
            (before, self.leadership_now().await)
        else {
            return;
        };
        if term != term_now || membership != membership_now {
            return;
        }
        let mut slot = self.lease_slot();
        if slot.open_in(term) && slot.lease.is_none_or(|l| l.until < until) {
            slot.lease = Some(Lease {
                term,
                membership,
                until,
            });
        }
    }

    /// The read index a strong read may use without a majority round: this leader's commit
    /// index, while its lease holds, it still leads the lease's term and its membership is
    /// the lease's. `None` otherwise (the lease is dropped when the term or membership moved).
    async fn leased_read_index(&self) -> Option<u64> {
        if self.lease_setting() == ReadLease::Off {
            return None;
        }
        let lease = self.lease_slot().lease?;
        let runs = || lease_clock().is_some_and(|now| now < lease.until);
        if !runs() {
            return None;
        }
        let (leads, term, committed, membership) = self.leadership_now().await?;
        let mut slot = self.lease_slot();
        if !leads || term != lease.term || membership != lease.membership {
            slot.lease = None;
            return None;
        }
        // Checked again after asking the core, which may have waited, or taken a transfer.
        (slot.open_in(term) && runs()).then_some(committed)
    }

    /// Whether this node leads, without a majority round when its metrics
    /// already say so. Otherwise openraft's core answers: a follower is refused
    /// at once (no round trip), so it is not handed a build (a WASM run) it
    /// could not append, and a leader the metrics do not show yet confirms.
    async fn leads_here(&self) -> Result<(), WriteError> {
        if self.raft().metrics().borrow_watched().state == ServerState::Leader {
            return Ok(());
        }
        self.confirm_leader().await.map(|_read| ())
    }

    /// [`Self::leads_here`] for a builder that needs the term it leads in
    /// ([`Self::propose_led`]): the metrics' term when they say it leads (one
    /// report names state and term together), else, after a confirmation, the
    /// term the Raft core holds. When the core no longer names this node leader,
    /// it answers `NotLeader` with the current leader (the caller forwards, as an
    /// append from a deposed node would make it), and never builds with a term
    /// it does not lead: ids made from another node's term could collide with that
    /// leader's, since a component's unique ids are `term.seq.n`.
    async fn led_term(&self) -> Result<Leadership, WriteError> {
        {
            let m = self.raft().metrics();
            let m = m.borrow_watched();
            if m.state == ServerState::Leader {
                return Ok(Leadership {
                    term: m.current_term,
                });
            }
        }
        let _read = self.confirm_leader().await?;
        let raft = self.raft();
        let state = raft.with_raft_state(|st| {
            (
                st.server_state == ServerState::Leader,
                st.vote_ref().leader_id().term,
            )
        });
        let (leads, term) = from_core(&raft, state)
            .await?
            .map_err(|e| WriteError::Unavailable(e.to_string()))?;
        if leads {
            return Ok(Leadership { term });
        }
        let m = self.raft().metrics().borrow_watched().clone();
        forward(
            m.current_leader,
            m.current_leader
                .and_then(|id| m.membership_config.membership().get_node(&id).cloned()),
        )
    }

    /// Once per term this node leads in, before its first proposal there: wait
    /// until it has applied (so committed) every entry in its log. A leader
    /// restored into its old term (a restart, no election) can hold entries it
    /// appended in that term past the commit index it saved (which is not
    /// synced), not yet applied; a builder reading the applied state would miss
    /// them. Waits at most [`CATCH_UP`]; `Unavailable` then, and the caller
    /// retries.
    async fn catch_up(&self, leadership: Leadership) -> Result<(), WriteError> {
        use std::sync::atomic::Ordering;
        if self.caught_up.load(Ordering::Acquire) == leadership.term {
            return Ok(());
        }
        let last = self
            .raft()
            .metrics()
            .borrow_watched()
            .last_log_index
            .unwrap_or(0);
        if !self.wait_applied(last, CATCH_UP).await {
            return Err(WriteError::Unavailable(
                "the leader has not applied its own log yet".into(),
            ));
        }
        self.caught_up.store(leadership.term, Ordering::Release);
        Ok(())
    }

    /// One build: its read step on the applied state, under the read lock; then, with the
    /// lock released, its run step if the read step asked for one.
    fn build<P, F>(&self, build: &mut F) -> Result<(Proposal, u64), WriteError>
    where
        F: FnMut(Stage<'_, M, P>) -> Staged<P>,
    {
        self.build_with_digest(&mut |stage, _digest| build(stage))
    }

    /// [`Self::build`], handing each step the digest of the applied state it reads.
    fn build_with_digest<P, F>(&self, build: &mut F) -> Result<(Proposal, u64), WriteError>
    where
        F: FnMut(Stage<'_, M, P>, [u8; 32]) -> Staged<P>,
    {
        let (staged, applied, digest) = {
            let st = machine::read_applied(&self.shared)
                .map_err(|e| WriteError::Unavailable(e.to_string()))?;
            let applied = st.applied_index();
            let digest = st.digest.to_bytes();
            (
                build(Stage::Read(&st.machine, applied), digest),
                applied,
                digest,
            )
        };
        Ok((finish(staged, |stage| build(stage, digest))?, applied))
    }

    async fn append(
        &self,
        cmd: Vec<u8>,
        built_in: Option<Leadership>,
        deadline: Deadline,
    ) -> Result<Proposed, WriteError> {
        let (index, output) = self.write_in(cmd, built_in, deadline).await?;
        Ok(Proposed {
            index,
            output,
            appended: true,
            left: Vec::new(),
        })
    }

    /// Build a command against the latest applied state and append it.
    /// Proposals on one group run one at a time, so no other proposal lands
    /// between a build and its append.
    ///
    /// An append is not preceded by a leadership round: the machine must
    /// refuse, at apply, a command built on any state other than the one it
    /// applies to (the node's `AppMachine` records the index of its own
    /// last entry as the command's `base_index`, checks it against its last
    /// entry at apply, and answers `conflict`). The `u64` handed to the
    /// builder is the log's applied index, which counts blank and membership
    /// entries too; a machine that compares with it must count them as well. A command built by a deposed or lagging leader then either
    /// never commits (`client_write` answers `NotLeader`, or a new leader
    /// truncates it) or commits as that no-op, and the caller builds again.
    /// A machine without such a check must not use `propose`.
    ///
    /// A `Reply` appends nothing, so it is a read and must be linearizable:
    /// it is confirmed with a majority before it is answered, and built again
    /// on the confirmed state when entries committed in between. `build` may
    /// therefore run twice.
    ///
    /// Every wait (the proposal lock, the entries in flight, the leadership check, the
    /// commit) ends at `deadline` ([`Deadline`], [`WriteError::TimedOut`]).
    pub async fn propose<F>(&self, mut build: F, deadline: Deadline) -> Result<Proposed, WriteError>
    where
        F: FnMut(&M, u64) -> Proposal,
    {
        let _guard = self
            .before_raft(deadline, LOCK, self.propose_lock.lock())
            .await?;
        self.before_raft(deadline, DRAIN, self.pipeline.drained())
            .await?;
        self.before_raft(deadline, LEAD, self.leads_here())
            .await??;
        self.propose_held(|stage| at_once(stage, &mut build), None, deadline)
            .await
    }

    /// [`Self::propose`], handing the builder the [`Leadership`] the check that
    /// admitted the proposal found, with no leadership round of its own: the
    /// term comes from the same check `propose` makes. Before its first
    /// proposal in a term this node has applied its whole log
    /// (`Self::catch_up`), so the builder sees every entry this node
    /// appended in that term, whatever commit index it had saved.
    pub async fn propose_led<F>(
        &self,
        mut build: F,
        deadline: Deadline,
    ) -> Result<Proposed, WriteError>
    where
        F: FnMut(&M, u64, Leadership) -> Proposal,
    {
        self.propose_led_staged(
            |stage, leadership| at_once(stage, &mut |m: &M, applied| build(m, applied, leadership)),
            deadline,
        )
        .await
    }

    /// [`Self::propose_led`] in two steps, so a slow build (a guest run that may wait in its
    /// host calls) holds the proposal lock but not the applied state's read lock: an entry
    /// that commits meanwhile applies, and the group's readers read, while it runs.
    ///
    /// `build` gets [`Stage::Read`] on the applied state under the read lock and answers a
    /// proposal ([`Staged::Done`]) or what the rest needs ([`Staged::Run`], owned: `P`
    /// cannot borrow the machine); the lock is released and `build` gets [`Stage::Run`]
    /// with it and answers the proposal. A `Reply` may build again ([`Self::propose`]),
    /// both steps each time.
    ///
    /// Ordering (the contract): proposals on one group run one at a time, from the read step
    /// through the commit (the proposal lock), so a read step sees every earlier proposal of
    /// this node applied. An entry from elsewhere (a barrier, a membership change, an
    /// earlier leader's) may apply between the read step and the append; it is before this
    /// entry in the log either way, and the machine's base check refuses this entry at apply
    /// (`conflict`), so the caller builds again.
    ///
    /// Every wait ends at `deadline` ([`Deadline`]); a build that already ran is not cut (it
    /// is synchronous), so the time it took counts against the waits after it.
    pub async fn propose_led_staged<P, F>(
        &self,
        mut build: F,
        deadline: Deadline,
    ) -> Result<Proposed, WriteError>
    where
        F: FnMut(Stage<'_, M, P>, Leadership) -> Staged<P>,
    {
        let _guard = self
            .before_raft(deadline, LOCK, self.propose_lock.lock())
            .await?;
        self.before_raft(deadline, DRAIN, self.pipeline.drained())
            .await?;
        let leadership = self.before_raft(deadline, LEAD, self.led_term()).await??;
        self.before_raft(deadline, CATCHING_UP, self.catch_up(leadership))
            .await??;
        self.propose_held(|stage| build(stage, leadership), Some(leadership), deadline)
            .await
    }

    /// [`Self::propose_led_staged`] without waiting for the commit before the next proposal
    /// builds: the proposal lock is released once the entry is handed to Raft, and the next
    /// one builds on a copy of the machine ([`Machine::fork`]) with the entries still in
    /// flight applied to it ahead of the log. Several entries are then replicated and synced
    /// together, and a build overlaps the commits before it.
    /// ([Write path](https://calimero-network.github.io/core/protocol/write-path/))
    ///
    /// **The contract.** The builder gets [`Basis::digest`], the digest of the state it reads,
    /// and must put it in the entry; the machine must apply the entry only on a state of that
    /// digest ([`StateTx::digest`]) and refuse it otherwise, as it refuses a stale
    /// `base_index`. Whatever went otherwise than predicted (an entry took another index,
    /// failed, or was refused, or a leader changed), the state the next entry applies on is
    /// not the one it was built on, so it is refused too, and every one after it: nothing
    /// is applied on a state it was not built on. The predicted index is the machine's
    /// business only through what it writes (an entry that records its own index).
    ///
    /// A `Reply` built ahead of the log may rest on entries not committed yet: it waits for
    /// them, then builds again on the applied state as [`Self::propose_led_staged`] does.
    /// A machine without [`Machine::fork`] proposes one at a time.
    ///
    /// Every wait ends at `deadline` ([`Deadline`]): the proposal lock, room in the pipeline,
    /// the entries in flight, the leadership check and the commit. A proposal cut before its
    /// entry is handed to Raft drops the machine built ahead, so the next one builds on the
    /// applied state once the entries in flight have their answers.
    pub async fn propose_pipelined<P, F>(
        &self,
        mut build: F,
        deadline: Deadline,
    ) -> Result<Proposed, WriteError>
    where
        F: FnMut(Stage<'_, M, P>, Basis) -> Staged<P>,
    {
        let guard = self
            .before_raft(deadline, LOCK, self.propose_lock.lock())
            .await?;
        self.before_raft(deadline, ROOM, self.pipeline.room())
            .await?;
        let leadership = self.before_raft(deadline, LEAD, self.led_term()).await??;
        self.before_raft(deadline, CATCHING_UP, self.catch_up(leadership))
            .await??;
        let mut spec = self
            .spec
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if self.pipeline.inflight() == 0 {
            // Every entry built ahead has its answer: the applied state holds them.
            spec = None;
            self.pipeline.broken.store(false, Ordering::Release);
        }
        let stale = spec.as_ref().is_some_and(|s| s.term != leadership.term)
            || self.pipeline.broken.load(Ordering::Acquire);
        if stale || spec.is_none() {
            // Build on the applied state, which must then hold every entry proposed.
            spec = None;
            self.before_raft(deadline, DRAIN, self.pipeline.drained())
                .await?;
            self.pipeline.broken.store(false, Ordering::Release);
        }
        let (mut proposal, mut built_at) = match &spec {
            Some(s) => {
                let basis = Basis {
                    leadership,
                    digest: s.digest.to_bytes(),
                    ahead: true,
                };
                let staged = build(Stage::Read(&s.machine, s.last), basis);
                (finish(staged, |stage| build(stage, basis))?, s.last)
            }
            None => self.build_with_digest(&mut |stage, digest| {
                build(
                    stage,
                    Basis {
                        leadership,
                        digest,
                        ahead: false,
                    },
                )
            })?,
        };
        if spec.is_some() && !matches!(proposal, Proposal::Append(_)) {
            // A reply may rest on entries in flight: once they commit, build again on the
            // applied state.
            spec = None;
            self.before_raft(deadline, DRAIN, self.pipeline.drained())
                .await?;
            self.pipeline.broken.store(false, Ordering::Release);
            (proposal, built_at) = self.build_with_digest(&mut |stage, digest| {
                build(
                    stage,
                    Basis {
                        leadership,
                        digest,
                        ahead: false,
                    },
                )
            })?;
        }
        let cmd = match proposal {
            Proposal::Append(cmd) => cmd,
            reply => {
                // A read: confirmed as `propose_held` confirms one.
                let read = self
                    .before_raft(deadline, LEAD, self.confirm_leader())
                    .await??;
                if built_at >= read {
                    return self
                        .settle(reply, built_at, Some(leadership), deadline)
                        .await;
                }
                match self.build_with_digest(&mut |stage, digest| {
                    build(
                        stage,
                        Basis {
                            leadership,
                            digest,
                            ahead: false,
                        },
                    )
                })? {
                    (Proposal::Append(cmd), _) => cmd,
                    (reply, applied) => {
                        return self
                            .settle(reply, applied, Some(leadership), deadline)
                            .await
                    }
                }
            }
        };
        if cmd.len() > MAX_ENTRY_BYTES {
            *self
                .spec
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = spec;
            return Err(WriteError::TooLarge {
                size: cmd.len(),
                max: MAX_ENTRY_BYTES,
            });
        }
        // The index Raft gives it: after the last entry in flight, or after the log.
        let predicted = match &spec {
            Some(s) => s.last + 1,
            None => {
                self.raft()
                    .metrics()
                    .borrow_watched()
                    .last_log_index
                    .unwrap_or(0)
                    + 1
            }
        };
        // Apply it ahead of the log, to a copy of the machine.
        let (next, ahead_out) = match self.apply_ahead(spec, predicted, &cmd) {
            Some((next, out)) => (
                Some(Spec {
                    term: leadership.term,
                    ..next
                }),
                Some(out),
            ),
            None => (None, None),
        };
        self.before_raft(deadline, LEAD, self.renew_quorum_if_lapsed())
            .await??;
        let (responder, rx) = openraft::impls::ProgressResponder::complete_only();
        // Handed to Raft or not, should the deadline pass: either way nothing is in flight to
        // count (an entry handed over answers, but only its `Late` waits for it).
        let raft = self.raft();
        let entry = (raft.write(Bytes(cmd))).with_option(self.admit(Some(leadership)));
        match tokio::time::timeout_at(deadline, entry.responder(responder)).await {
            Err(_elapsed) => {
                return Err(WriteError::TimedOut {
                    waiting: HAND_OVER,
                    late: Late::answer(rx),
                })
            }
            Ok(Err(e)) => return Err(WriteError::Unavailable(e.to_string())),
            Ok(Ok(())) => {}
        }
        let pipeline = Arc::clone(&self.pipeline);
        pipeline.inflight.send_modify(|n| *n += 1);
        if next.is_none() {
            // Nothing to build on but the applied state: the next proposal waits for this one.
            pipeline.broken.store(true, Ordering::Release);
        }
        *self
            .spec
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
        drop(guard);
        // Awaited in its own task, so a caller that goes away still settles the count.
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        drop(tokio::spawn(async move {
            let result = rx.await;
            let settled = match &result {
                Ok(Ok(r)) => {
                    r.log_id.index == predicted && ahead_out.as_deref() == Some(&r.data.0[..])
                }
                _ => false,
            };
            if !settled {
                pipeline.broken.store(true, Ordering::Release);
            }
            pipeline.inflight.send_modify(|n| *n = n.saturating_sub(1));
            let _gone = done_tx.send(result);
        }));
        // The count settles in the task above whenever the entry answers; a caller past its
        // deadline only stops waiting for it, and its `Late` takes the answer.
        let mut done_rx = done_rx;
        let answered = match tokio::time::timeout_at(deadline, &mut done_rx).await {
            Ok(answered) => answered,
            Err(_elapsed) => {
                return Err(WriteError::TimedOut {
                    waiting: COMMIT,
                    late: Late::answer(async move {
                        match done_rx.await {
                            Ok(Ok(answer)) => Ok(answer),
                            _ => Err(()),
                        }
                    }),
                })
            }
        };
        match answered {
            Ok(Ok(Ok(r))) => Ok(Proposed {
                index: r.log_id.index,
                output: r.data.0,
                appended: true,
                left: Vec::new(),
            }),
            Ok(Ok(Err(ClientWriteError::ForwardToLeader(f)))) => {
                forward(f.leader_id, f.leader_node)
            }
            Ok(Ok(Err(e))) => Err(WriteError::Unavailable(e.to_string())),
            Ok(Err(_)) | Err(_) => Err(WriteError::Unavailable(
                "the group's Raft core stopped before the entry committed".into(),
            )),
        }
    }

    /// Apply `cmd` at `index` to a copy of the machine as `on` leaves it (the applied state
    /// when `None`), ahead of the log: the copy as it leaves it, and the entry's output.
    /// `None` when the machine does not fork or the copy could not apply it.
    fn apply_ahead(
        &self,
        on: Option<Spec<M>>,
        index: u64,
        cmd: &[u8],
    ) -> Option<(Spec<M>, Vec<u8>)> {
        let (machine, mut ahead, base) = match on {
            Some(s) => (s.machine, s.ahead, s.digest),
            None => {
                let st = machine::read_applied(&self.shared).ok()?;
                let copy = st.machine.fork(self.state.with_overlay(Arc::default()))?;
                (copy, Ahead::default(), st.digest)
            }
        };
        // The database holds what the group applied already.
        ahead.applied(self.applied());
        let view = self.state.with_overlay(Arc::new(ahead.rows.clone()));
        let mut machine = machine.fork(view.clone())?;
        let mut tx = StateTx::at(&view, base);
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            machine.apply(index, cmd, &mut tx)
        }))
        .ok()?;
        let (staged, digest, failed) = tx.into_staged();
        if failed {
            return None;
        }
        ahead.add(index, staged);
        // The copy reads its own writes from now on.
        let machine = machine.fork(self.state.with_overlay(Arc::new(ahead.rows.clone())))?;
        Some((
            Spec {
                machine,
                ahead,
                digest,
                last: index,
                term: 0,
            },
            out,
        ))
    }

    /// The body of a proposal, with the proposal lock held and leadership checked.
    async fn propose_held<P, F>(
        &self,
        mut build: F,
        built_in: Option<Leadership>,
        deadline: Deadline,
    ) -> Result<Proposed, WriteError>
    where
        F: FnMut(Stage<'_, M, P>) -> Staged<P>,
    {
        let (proposal, built_at) = self.build(&mut build)?;
        if matches!(proposal, Proposal::Append(_)) {
            return self.settle(proposal, built_at, built_in, deadline).await;
        }
        let read = self
            .before_raft(deadline, LEAD, self.confirm_leader())
            .await??;
        if built_at >= read {
            return self.settle(proposal, built_at, built_in, deadline).await;
        }
        // Entries committed before the confirmation were not applied when the
        // reply was built: build again on the state the confirmation waited for.
        let (proposal, applied) = self.build(&mut build)?;
        self.settle(proposal, applied, built_in, deadline).await
    }

    /// What a proposal built at `built_at` comes to, with the proposal lock held: its entry
    /// appended, or its reply, confirmed already.
    async fn settle(
        &self,
        proposal: Proposal,
        built_at: u64,
        built_in: Option<Leadership>,
        deadline: Deadline,
    ) -> Result<Proposed, WriteError> {
        let (output, entries) = match proposal {
            Proposal::Append(cmd) => return self.append(cmd, built_in, deadline).await,
            Proposal::Reply(output) => (output, Vec::new()),
            Proposal::ReplyAfter { output, entries } => (output, entries),
        };
        let mut left = Vec::with_capacity(entries.len());
        for entry in entries {
            let appended = self.append(entry, built_in, deadline).await;
            if let Err(e) = &appended {
                tracing::debug!(error = %e, "an entry a reply leaves was not appended");
            }
            left.push(appended.is_ok());
        }
        Ok(Proposed {
            index: built_at,
            output,
            appended: false,
            left,
        })
    }

    /// Append a command without reading state first, waiting for its commit until `deadline`
    /// ([`Deadline`]; past it [`WriteError::TimedOut`], and the entry may still commit).
    ///
    /// Not openraft's `client_write`, which waits for the commit with no bound: the entry is
    /// handed over with a responder and its answer awaited until the deadline. An answer
    /// that comes later goes nowhere (the responder's receiver is gone).
    pub async fn write(
        &self,
        cmd: Vec<u8>,
        deadline: Deadline,
    ) -> Result<(u64, Vec<u8>), WriteError> {
        self.write_in(cmd, None, deadline).await
    }

    /// Admits an entry built in the term `built_in` only while this node leads that term: what
    /// its builder checked holds in no later one.
    fn admit(&self, built_in: Option<Leadership>) -> WriteOption<types::TypeConfig> {
        built_in.map_or_else(WriteOption::default, |led| {
            WriteOption::expect_leader(LeaderId {
                term: led.term,
                node_id: self.node,
            })
        })
    }

    async fn write_in(
        &self,
        cmd: Vec<u8>,
        built_in: Option<Leadership>,
        deadline: Deadline,
    ) -> Result<(u64, Vec<u8>), WriteError> {
        if cmd.len() > MAX_ENTRY_BYTES {
            return Err(WriteError::TooLarge {
                size: cmd.len(),
                max: MAX_ENTRY_BYTES,
            });
        }
        self.before_raft(deadline, LEAD, self.renew_quorum_if_lapsed())
            .await??;
        let (responder, mut rx) = openraft::impls::ProgressResponder::complete_only();
        let raft = self.raft();
        let entry = raft.write(Bytes(cmd)).with_option(self.admit(built_in));
        let handed = tokio::time::timeout_at(deadline, entry.responder(responder)).await;
        match handed {
            Err(_elapsed) => {
                return Err(WriteError::TimedOut {
                    waiting: HAND_OVER,
                    late: Late::answer(rx),
                })
            }
            Ok(Err(e)) => return Err(WriteError::Unavailable(e.to_string())),
            Ok(Ok(())) => {}
        }
        let answered = match tokio::time::timeout_at(deadline, &mut rx).await {
            Ok(answered) => answered,
            Err(_elapsed) => {
                return Err(WriteError::TimedOut {
                    waiting: COMMIT,
                    late: Late::answer(rx),
                })
            }
        };
        match answered {
            Ok(Ok(r)) => Ok((r.log_id.index, r.data.0)),
            Ok(Err(ClientWriteError::ForwardToLeader(f))) => forward(f.leader_id, f.leader_node),
            Ok(Err(e)) => Err(WriteError::Unavailable(e.to_string())),
            Err(_) => Err(WriteError::Unavailable(
                "the group's Raft core stopped before the entry committed".into(),
            )),
        }
    }

    /// A linearizable read, served by the confirmed leader. A voter that knows no leader among
    /// the voters (a move took the leader off, and they are electing one) waits up to
    /// [`ELECTION_WAIT`] for one first: then it answers if it won, or names the winner.
    pub async fn read_strong<R>(&self, f: impl FnOnce(&M, u64) -> R) -> Result<R, WriteError> {
        if let Some(index) = self.leased_read_index().await {
            let wait = Duration::from_millis(self.raft().config().election_timeout_max);
            if self.wait_applied(index, wait).await {
                return Ok(self.read_local(f));
            }
        }
        let until = tokio::time::Instant::now() + ELECTION_WAIT;
        loop {
            match self.confirm_leader().await {
                Err(WriteError::NotLeader { leader })
                    if self.unled(leader.is_none()) && tokio::time::Instant::now() < until => {}
                read => {
                    let _index = read?;
                    return Ok(self.read_local(f));
                }
            }
            // The metrics may name this node for a moment after its core stood down.
            let heartbeat = Duration::from_millis(self.raft().config().heartbeat_interval);
            tokio::time::sleep(heartbeat).await;
            let (node, left) = (self.node, until - tokio::time::Instant::now());
            let _led = (self.raft().wait(Some(left)))
                .metrics(move |m| !electing(node, m), "a voter leads")
                .await;
        }
    }

    /// Wait until this node's Raft state names another leader than `old`, in a term after `term`.
    pub async fn led_anew(&self, old: NodeId, term: u64) {
        let anew = move |m: &types::Metrics| {
            m.current_term > term && m.current_leader.is_some_and(|leader| leader != old)
        };
        let raft = self.raft();
        // A core that stops names none.
        if (raft.wait(None).metrics(anew, "a new leader").await).is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Whether this node is a voter and knows no voter that leads, or its core just `said` so.
    fn unled(&self, said: bool) -> bool {
        let metrics = self.raft().metrics();
        let m = metrics.borrow_watched();
        electing(self.node, &m) || said && votes(self.node, &m)
    }

    /// Read this node's applied state. While an apply commits (its batch may wait
    /// for the disk), this waits off the async workers (`machine::read_applied`).
    pub fn read_local<R>(&self, f: impl FnOnce(&M, u64) -> R) -> R {
        let st =
            machine::read_applied(&self.shared).unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&st.machine, st.applied_index())
    }

    /// Whether this node reads its whole applied state from the disk now, as a snapshot it
    /// received takes that state's place or its core stopped: a read of the state waits until
    /// then. It stays so after a failure to read the disk, until the core starts again.
    #[must_use]
    pub fn installing(&self) -> bool {
        self.state.flags.installing.load(Ordering::Acquire)
    }

    /// Holds this node's applied state as an install that reads it back does, until dropped.
    #[cfg(feature = "testing")]
    pub fn hold_state(&self) -> impl Drop + '_ {
        struct Held<'a, S>(&'a GroupState, S);
        impl<S> Drop for Held<'_, S> {
            fn drop(&mut self) {
                self.0.end_install();
            }
        }
        self.state.begin_install();
        Held(&self.state, self.hold_apply())
    }

    /// Has [`Self::applied`] answer `index`, as it answers less than the state holds until an
    /// install's file is kept.
    #[cfg(feature = "testing")]
    pub fn lag_applied(&self, index: u64) {
        let _before = self.reopen.applied_tx.send_replace(index);
    }

    /// Holds up an install whose rows are written, before it takes the state's place, until dropped.
    #[cfg(feature = "testing")]
    pub fn hold_switch(&self) -> impl Drop + '_ {
        (self.state.flags.switch.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Holds this node's applied state as an apply does, until dropped.
    #[cfg(feature = "testing")]
    pub fn hold_apply(&self) -> impl Drop + '_ {
        (self.shared.write()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The digests of this node's applied state ([`digest`]) to compare with
    /// another replica's: `None` for an in-memory machine, which has none.
    #[must_use]
    pub fn digests(&self) -> Option<Digests> {
        if M::IN_MEMORY {
            return None;
        }
        let st =
            machine::read_applied(&self.shared).unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(Digests {
            version: DIGEST_VERSION,
            applied: st.digest_at(),
            recorded: st.recorded.latest(),
            installed: None,
        })
    }

    /// The index this node has applied.
    #[must_use]
    pub fn applied(&self) -> u64 {
        *self.applied_rx.borrow()
    }

    /// The last entry this node applied, and how long ago at least. `None`: before it started, or it
    /// took the state from a snapshot.
    #[must_use]
    pub fn since_applied(&self) -> Option<(types::LogId, Duration)> {
        let st =
            machine::read_applied(&self.shared).unwrap_or_else(std::sync::PoisonError::into_inner);
        st.last_applied.zip(st.applied_at.map(|at| at.elapsed()))
    }

    /// Whether this node leads, or has applied the committed membership that names it a voter.
    /// A learner is made a voter only once its log caught up, so this one holds all there was then.
    #[must_use]
    pub fn leads_or_applied_as_voter(&self) -> bool {
        let raft = self.raft();
        let metrics = raft.metrics();
        let m = metrics.borrow_watched();
        let committed = &m.committed_membership_config;
        let voter = committed.membership().voter_ids().any(|v| v == self.node);
        let since = committed.log_id().as_ref().map_or(0, |l| l.index);
        m.state == ServerState::Leader || (voter && self.applied() >= since)
    }

    /// Wait until this node has applied at least `index`. `false` on timeout.
    pub async fn wait_applied(&self, index: u64, timeout: Duration) -> bool {
        let mut rx = self.applied_rx.clone();
        tokio::time::timeout(timeout, async {
            loop {
                if *rx.borrow_and_update() >= index {
                    return true;
                }
                if rx.changed().await.is_err() {
                    return false;
                }
            }
        })
        .await
        .unwrap_or(false)
    }

    /// Subscribe to the applied index.
    #[must_use]
    pub fn subscribe_applied(&self) -> watch::Receiver<u64> {
        self.applied_rx.clone()
    }

    /// The current leader and its address, if known.
    pub async fn leader(&self) -> Option<(NodeId, String)> {
        let id = self.raft().current_leader().await?;
        let metrics = self.raft().metrics().borrow_watched().clone();
        let addr = metrics
            .membership_config
            .membership()
            .get_node(&id)
            .map(|n| n.addr.clone())
            .unwrap_or_default();
        Some((id, addr))
    }

    /// The address a voter or learner of this group was added with; `None`
    /// for a node outside its membership.
    #[must_use]
    pub fn member_addr(&self, id: NodeId) -> Option<String> {
        let m = self.raft().metrics().borrow_watched().clone();
        m.membership_config
            .membership()
            .get_node(&id)
            .map(|n| n.addr.clone())
    }

    /// The addresses the voters and learners of this group were added with.
    #[must_use]
    pub fn member_addrs(&self) -> Vec<String> {
        let m = self.raft().metrics().borrow_watched().clone();
        let members = m.membership_config.membership().nodes();
        members.map(|(_, n)| n.addr.clone()).collect()
    }

    /// [`Group::member_addr`] by the membership this node knows to be committed: a member being
    /// removed stays until then, though this node may have written the entry that removes it.
    #[must_use]
    pub fn committed_member_addr(&self, id: NodeId) -> Option<String> {
        let m = self.raft().metrics().borrow_watched().clone();
        let members = m.committed_membership_config.membership();
        members.get_node(&id).map(|n| n.addr.clone())
    }

    /// The voters by the newest membership this node has written and by the one it knows to be
    /// committed: a voter counts until the change that drops it can no longer be taken back.
    #[must_use]
    pub fn counted_voters(&self) -> BTreeSet<NodeId> {
        let m = self.metrics();
        let memberships = [&m.membership_config, &m.committed_membership_config];
        let voters = memberships.iter().flat_map(|c| c.membership().voter_ids());
        voters.collect()
    }

    /// The voters that a committed change of the group's voters ends with, while its second step is
    /// not written.
    #[must_use]
    pub fn voters_half_changed_to(&self) -> Option<BTreeSet<NodeId>> {
        let m = self.metrics();
        if m.membership_config != m.committed_membership_config {
            return None;
        }
        let steps = m.membership_config.membership().get_joint_config();
        steps.last().filter(|_| steps.len() > 1).cloned()
    }

    /// Ask voter `to` to take the lead from this leader now. Asked, not done: a voter that is
    /// down or behind does not take it, and this node can win again ([`Self::transfer_leader`]
    /// asks one that can). From here on this node holds no read lease in this term, nor says what
    /// is committed ([`Group::log_end`]).
    pub async fn hand_lead_to(&self, to: NodeId) -> Result<(), WriteError> {
        {
            let mut slot = self.lease_slot();
            slot.asking += 1;
            slot.lease = None;
        }
        let (raft, slot) = (self.raft(), Arc::clone(&self.lease));
        // In its own task: a caller that gives up leaves no transfer counted as on its way.
        let asked = tokio::spawn(async move {
            let asked = raft.trigger().transfer_leader(to).await;
            // Queued behind the transfer, so the core answers the term it took it in or a later one.
            let term = raft.with_raft_state(|st| st.vote_ref().leader_id().term);
            let term = from_core(&raft, term).await.ok().and_then(Result::ok);
            let term = term.unwrap_or_else(|| raft.metrics().borrow_watched().current_term);
            let mut slot = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.asking -= 1;
            slot.given_up = slot.given_up.max(Some(term));
            asked
        });
        let asked = asked.await;
        let asked = asked.map_err(|e| WriteError::Unavailable(e.to_string()))?;
        asked.map_err(|e| WriteError::Unavailable(e.to_string()))
    }

    /// Wait until the membership this node knows to be committed names `id` no more, until
    /// `deadline` ([`Deadline`]; [`WriteError::TimedOut`] past it).
    pub async fn wait_left(&self, id: NodeId, deadline: Deadline) -> Result<(), WriteError> {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let gone = |m: &types::Metrics| {
            let members = m.committed_membership_config.membership();
            members.get_node(&id).is_none()
        };
        match self.raft().wait(Some(left)).metrics(gone, MEMBERSHIP).await {
            Ok(_) => Ok(()),
            Err(openraft::metrics::WaitError::Timeout(..)) => Err(WriteError::TimedOut {
                waiting: MEMBERSHIP,
                late: Late::unknown(),
            }),
            Err(e) => Err(WriteError::Unavailable(e.to_string())),
        }
    }

    #[must_use]
    pub fn status(&self) -> Status {
        let m = self.raft().metrics().borrow_watched().clone();
        let membership = m.membership_config.membership();
        let voters: Vec<NodeId> = membership.voter_ids().collect();
        let learners: Vec<NodeId> = membership.non_write_voter_ids().collect();
        Status {
            group: self.id,
            leader: m.current_leader,
            is_leader: m.state == ServerState::Leader,
            term: m.current_term,
            last_log: m.last_log_index,
            applied: self.applied(),
            voters,
            learners,
            stopped: self.stopped(),
            restarts: self.reopen.restarts.load(Ordering::Acquire),
            holds_broken: self.holds_broken().iter().map(|(_, n)| n).sum(),
        }
    }

    /// The voters, as the sets that each need a majority: two while a voter change is under way.
    #[must_use]
    pub fn voter_sets(&self) -> Vec<BTreeSet<NodeId>> {
        let m = self.raft().metrics().borrow_watched().clone();
        m.membership_config.membership().get_joint_config().clone()
    }

    /// How many times this node cut the group's log past what was still needed, since the group
    /// started here, by who needed it: `snapshot`, `follower` or `backup`.
    #[must_use]
    pub fn holds_broken(&self) -> [(&'static str, u64); 3] {
        let broken = &self.reopen.broken_holds;
        cut::Reason::ALL.map(|r| (r.label(), broken[r as usize].count()))
    }

    /// Add `id` as a learner and wait until it has caught up (its log within openraft's
    /// `replication_lag_threshold` of this leader's), until `deadline` ([`Deadline`]). Past it,
    /// [`WriteError::TimedOut`]: the learner may be added, and the leader replicates to it
    /// whenever it answers; a caller that wants it caught up (before making it a voter) tries
    /// again on a later pass. Not openraft's blocking add, which waits with no bound while the
    /// learner is down.
    pub async fn add_learner(
        &self,
        id: NodeId,
        addr: String,
        deadline: Deadline,
    ) -> Result<(), WriteError> {
        let index = self.add_learner_unwaited(id, addr, deadline).await?;
        self.wait_caught_up(id, Some(index), deadline).await
    }

    /// Wait until learner `id` has caught up, until `deadline` ([`Deadline`];
    /// [`WriteError::TimedOut`] past it): it answered this leader and holds the log through the
    /// group's newest membership (never older than the one that added it) and `through`, when
    /// given, and is within openraft's `replication_lag_threshold` of this leader's log. Asked of
    /// the group's leader: a voter change makes only a caught-up learner a voter, so a learner
    /// added on an earlier pass that has not caught up yet is not promoted on this one.
    pub async fn wait_caught_up(
        &self,
        id: NodeId,
        through: Option<u64>,
        deadline: Deadline,
    ) -> Result<(), WriteError> {
        let raft = self.raft();
        let lag = raft.config().replication_lag_threshold;
        // However short the log, a learner answers this leader before it counts.
        let members = *raft.metrics().borrow_watched().membership_config.log_id();
        let through = through.max(members.map(|l| l.index));
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match raft.wait(Some(left)).replication(id, through, lag).await {
            Ok(_) => Ok(()),
            Err(openraft::metrics::ReplicationWaitError::Wait(
                openraft::metrics::WaitError::Timeout(..),
            )) => Err(WriteError::TimedOut {
                waiting: CATCH_UP_LEARNER,
                late: Late::unknown(),
            }),
            Err(e) => Err(WriteError::Unavailable(e.to_string())),
        }
    }

    /// [`Self::wait_caught_up`] for as long as `id` gets further, by its log or by the snapshot
    /// this leader sends it: [`WriteError::TimedOut`] once neither grew for `stall`.
    pub async fn wait_following(
        &self,
        id: NodeId,
        through: Option<u64>,
        stall: Duration,
    ) -> Result<(), WriteError> {
        let sent = || {
            self.sent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let _earlier = sent().remove(&id);
        let mut furthest = (0, 0);
        let mut stalled = tokio::time::Instant::now() + stall;
        loop {
            let look = stalled.min(tokio::time::Instant::now() + FOLLOWING_LOOK);
            let waited = self.wait_caught_up(id, through, look).await;
            if !matches!(waited, Err(WriteError::TimedOut { .. })) {
                return waited;
            }
            let matched = (self.raft().metrics().borrow_watched().replication.as_ref())
                .and_then(|followers| followers.get(&id)?.as_ref().map(|log| log.index));
            let at = (
                matched.unwrap_or(0).max(furthest.0),
                sent().get(&id).copied().unwrap_or(0).max(furthest.1),
            );
            let now = tokio::time::Instant::now();
            if at != furthest {
                furthest = at;
                stalled = now + stall;
            } else if now >= stalled {
                return waited;
            }
        }
    }

    /// Hold back this node's proposals on the group until the answer drops: every entry it
    /// proposed before is applied here, and a later one waits its own deadline.
    pub async fn hold_proposals(&self, deadline: Deadline) -> Result<HeldProposals, WriteError> {
        let lock = Arc::clone(&self.propose_lock).lock_owned();
        let lock = by(deadline, LOCK, lock).await?;
        by(deadline, DRAIN, self.pipeline.drained()).await?;
        // A proposal whose caller gave up may have left its entry in the log.
        let raft = self.raft();
        let state = raft.with_raft_state(|st| {
            let last = st.log_ids.last().map_or(0, |id| id.index);
            (last, *st.vote_ref().leader_id())
        });
        let (last, leader) = (by(deadline, DRAIN, state).await?)
            .map_err(|e| WriteError::Unavailable(e.to_string()))?;
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !self.wait_applied(last, left).await {
            return Err(WriteError::TimedOut {
                waiting: DRAIN,
                late: Late::never(),
            });
        }
        Ok(HeldProposals {
            _lock: lock,
            leader,
        })
    }

    /// Have this node propose no entry on the group any more, for good. One that waits for its turn
    /// or is being built is refused at once, as never taken; those handed to Raft stay in flight.
    pub fn end_proposals(&self) {
        let _was = self.closed.send_replace(true);
    }

    /// [`by`] for a wait before the entry is handed to Raft, which [`Self::end_proposals`] ends.
    async fn before_raft<T>(
        &self,
        deadline: Deadline,
        waiting: &'static str,
        fut: impl std::future::Future<Output = T>,
    ) -> Result<T, WriteError> {
        let mut closed = self.closed.subscribe();
        let ended = async {
            let _closed = closed.wait_for(|c| *c).await.is_ok();
        };
        tokio::select! {
            biased;
            () = ended => Err(closed_here()),
            done = by(deadline, waiting, fut) => done,
        }
    }

    /// Wait, until `deadline`, for this node to lead the group no more: a leader voted out goes
    /// on leading, and may commit entries, until it has handed leadership on.
    pub async fn wait_stepped_down(&self, deadline: Deadline) -> Result<(), WriteError> {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        (self.raft().wait(Some(left)))
            .metrics(|m| m.state != ServerState::Leader, "it leads no more")
            .await
            .map(|_| ())
            .map_err(|e| WriteError::Unavailable(e.to_string()))
    }

    /// Add `id` as a learner, answered once the change committed (its index), without waiting
    /// for `id` to catch up: for a learner that only follows the log. The leader replicates to
    /// it from then on, whenever it answers, so a learner that is down holds no caller. The
    /// commit is awaited until `deadline` ([`Deadline`]); the change is one entry, so a caller
    /// cut short leaves nothing half done.
    pub async fn add_learner_unwaited(
        &self,
        id: NodeId,
        addr: String,
        deadline: Deadline,
    ) -> Result<u64, WriteError> {
        by(deadline, LEAD, self.renew_quorum_if_lapsed()).await??;
        self.hand_on_replaced(deadline)
            .await
            .map_err(|e| WriteError::Unavailable(format!("{e:#}")))?;
        let raft = self.raft();
        #[expect(
            clippy::disallowed_methods,
            reason = "not blocking (no catch-up wait), and its commit wait is bounded by `deadline`"
        )]
        let added = raft.add_learner(id, BasicNode { addr }, false);
        match by(deadline, MEMBERSHIP, added).await? {
            Ok(r) => Ok(r.log_id.index),
            Err(RaftError::APIError(ClientWriteError::ForwardToLeader(f))) => {
                forward(f.leader_id, f.leader_node)
            }
            Err(e) => Err(WriteError::Unavailable(e.to_string())),
        }
    }

    /// Replace the voter set (joint consensus under the hood), waiting until `deadline`
    /// ([`Deadline`]). The change runs in its own task to its end, whether the caller waits or
    /// not: openraft takes its second step from the caller's future, so a drop between the two
    /// would leave the group joint. That task ends when the change commits, a newer leader
    /// truncates it or the group stops; past the deadline the caller gets
    /// [`WriteError::TimedOut`], once this node leads no more [`WriteError::Unavailable`], and the
    /// change may still commit. A change tried again while
    /// this one is pending is refused at once (openraft's "in progress").
    pub async fn change_voters(
        &self,
        voters: BTreeSet<NodeId>,
        deadline: Deadline,
    ) -> Result<(), WriteError> {
        let change = ChangeMembers::ReplaceAllVoters(voters.clone());
        self.change_members(None, &voters, change, false, deadline)
            .await
            .map(drop)
    }

    /// [`Self::change_voters`] with this node's proposals held back until the change ends, past
    /// `deadline` too: it may still come then, and an entry before it would not count its voters.
    /// Refused where the group has had another leader since the hold began, which held nothing.
    /// Answers the hold, or none where this node leads no more, which ends it at once.
    /// The voters it drops follow on as learners, so each learns that it votes no more; the caller
    /// takes them out ([`Self::remove_learners`]). This leader leaves at once if it is dropped: as
    /// a learner it would go on leading.
    pub async fn change_voters_held(
        &self,
        held: HeldProposals,
        voters: BTreeSet<NodeId>,
        deadline: Deadline,
    ) -> Result<Option<HeldProposals>, WriteError> {
        let me = BTreeSet::from([self.node]);
        let leaves = me.difference(&voters).copied().collect();
        let change = ChangeMembers::Batch(vec![
            ChangeMembers::ReplaceAllVoters(voters.clone()),
            ChangeMembers::RemoveNodes(leaves),
        ]);
        self.change_members(Some(held), &voters, change, true, deadline)
            .await
    }

    async fn change_members(
        &self,
        mut held: Option<HeldProposals>,
        voters: &BTreeSet<NodeId>,
        members: ChangeMembers<NodeId, BasicNode>,
        retain: bool,
        deadline: Deadline,
    ) -> Result<Option<HeldProposals>, WriteError> {
        by(deadline, LEAD, self.renew_quorum_if_lapsed()).await??;
        let raft = self.raft();
        let led = held.as_ref().map(|h| h.leader);
        let before = self.metrics();
        let term = led.map_or(before.current_term, |l| l.term);
        let still_led = led.map(|committed_leader_id| Precondition::CommittedLeaderId {
            committed_leader_id,
        });
        let mut change = tokio::spawn(async move {
            #[expect(
                clippy::disallowed_methods,
                reason = "in its own task so the two steps finish together; the caller's wait for \
                          it is bounded by `deadline`"
            )]
            let mut change =
                from_core(&raft, raft.change_membership_if(members, retain, still_led));
            let wait = raft.wait(None);
            let led_on = wait.metrics(
                |m| m.state != ServerState::Leader || m.current_term != term,
                "it leads this term no more",
            );
            let changed = tokio::select! {
                biased;
                changed = &mut change => changed,
                // Raft answers a change left undecided in the log only once a leader decides it.
                _ = led_on => {
                    drop(held.take());
                    change.await
                }
            };
            (changed, held)
        });
        // Any other node is refused by the core at once, naming the leader.
        let led_here = before.state == ServerState::Leader && before.current_term == term;
        let watched = self.raft().wait(None);
        let deposed = async {
            let lost = |m: &types::Metrics| {
                let committed = m
                    .committed_membership_config
                    .membership()
                    .get_joint_config();
                // A leader that voted itself out stops leading too: its change came.
                let came = committed.len() == 1 && committed.first() == Some(voters);
                led_here && !came && (m.state != ServerState::Leader || m.current_term != term)
            };
            watched.metrics(lost, "it leads this term no more").await
        };
        let answer = async {
            tokio::select! {
                biased;
                changed = &mut change => Ok(changed),
                Ok(_) = deposed => Err(WriteError::Unavailable(
                    "this node leads no more; its voter change may still commit".into(),
                )),
            }
        };
        let (changed, held) = by(deadline, MEMBERSHIP, answer)
            .await??
            .map_err(|e| WriteError::Unavailable(e.to_string()))?;
        match changed? {
            Ok(_) => Ok(held),
            Err(RaftError::APIError(ClientWriteError::ForwardToLeader(f))) => {
                forward(f.leader_id, f.leader_node)
            }
            Err(e) => Err(WriteError::Unavailable(e.to_string())),
        }
    }

    /// Remove learners `ids` from the group (a voter among them is refused, and the group is
    /// left as it was). A removed node is sent nothing more; its copy is its own to drop. The
    /// change is one entry (no voter moves, so no joint step), awaited until `deadline`
    /// ([`Deadline`]); a caller cut short leaves nothing half done.
    pub async fn remove_learners(
        &self,
        ids: BTreeSet<NodeId>,
        deadline: Deadline,
    ) -> Result<(), WriteError> {
        if ids.is_empty() {
            return Ok(());
        }
        by(deadline, LEAD, self.renew_quorum_if_lapsed()).await??;
        let raft = self.raft();
        #[expect(
            clippy::disallowed_methods,
            reason = "one entry (only learners leave), its commit wait bounded by `deadline`"
        )]
        let removed = raft.change_membership(ChangeMembers::RemoveNodes(ids), false);
        match by(deadline, MEMBERSHIP, from_core(&raft, removed)).await?? {
            Ok(_) => Ok(()),
            Err(RaftError::APIError(ClientWriteError::ForwardToLeader(f))) => {
                forward(f.leader_id, f.leader_node)
            }
            Err(e) => Err(WriteError::Unavailable(e.to_string())),
        }
    }

    /// Every voter and learner of the group, as the leader holds it once a majority confirmed that
    /// it leads: of its last committed membership and of one it wrote since, each with whether it
    /// votes for good (`members_of`).
    /// Reads none of the applied state, which an install may hold.
    pub async fn confirmed_members(&self) -> Result<BTreeMap<NodeId, bool>, WriteError> {
        if self.leased_read_index().await.is_none() {
            let _index = self.confirm_leader().await?;
        }
        let raft = self.raft();
        let state = raft.with_raft_state(|st| {
            let members = &st.membership_state;
            members_of(members.committed(), members.effective())
        });
        from_core(&raft, state)
            .await?
            .map_err(|e| WriteError::Unavailable(e.to_string()))
    }

    /// Stand for no election here until a leader is heard (a new vote, an entry, or its quiet
    /// notice), at most `within`; asked again, the newest end holds. `false`, and nothing changes,
    /// where this node leads or is the one voter, whose copy may be the only one, or where the
    /// group is quiet. In memory only.
    /// Asked of the Raft core, as [`Self::known_members`].
    pub async fn wait_for_leader(&self, within: Duration) -> Result<bool, WriteError> {
        let raft = self.raft();
        let node = self.node;
        let state = raft.with_raft_state(move |st| {
            let mut voters = st.membership_state.effective().membership().voter_ids();
            let one = voters.next() == Some(node) && voters.next().is_none();
            (
                *st.vote_ref(),
                st.log_ids.last().map(|l| l.index),
                one || st.server_state == ServerState::Leader,
            )
        });
        let (vote, last, alone) = from_core(&raft, state)
            .await?
            .map_err(|e| WriteError::Unavailable(e.to_string()))?;
        if alone {
            return Ok(false);
        }
        let elections = Arc::clone(&self.elections);
        let this = {
            let mut e = lock_elections(&elections);
            if e.off == Some(ElectionsOff::Quiet) {
                return Ok(false);
            }
            e.off = Some(ElectionsOff::AwaitsLeader);
            e.waits += 1;
            raft.runtime_config().elect(false);
            e.waits
        };
        drop(tokio::spawn(async move {
            // The leader this copy voted for before may bring it back: then only its log grows.
            let heard = |m: &types::Metrics| {
                m.current_leader.is_some() && (m.vote != vote || m.last_log_index > last)
            };
            let _heard = raft.wait(Some(within)).metrics(heard, "the leader").await;
            let mut e = lock_elections(&elections);
            if e.off == Some(ElectionsOff::AwaitsLeader) && e.waits == this {
                e.off = None;
                raft.runtime_config().elect(true);
            }
        }));
        Ok(true)
    }

    /// The members this copy's log names, `None` without a log. Asked of the Raft core, which
    /// answers only once it has started: the metrics name nobody until then. Of a core that ended,
    /// the last it said.
    pub async fn known_members(&self) -> Result<Option<BTreeSet<NodeId>>, WriteError> {
        let raft = self.raft();
        let state = raft.with_raft_state(|st| {
            let members = st.membership_state.effective().nodes();
            (st.log_ids.last()).map(|_| members.map(|(id, _)| *id).collect())
        });
        let known = (from_core(&raft, state).await)
            .and_then(|known| known.map_err(|e| WriteError::Unavailable(e.to_string())));
        known.or_else(|e| {
            let m = raft.metrics().borrow_watched().clone();
            let last: BTreeSet<_> = m.membership_config.nodes().map(|(id, _)| *id).collect();
            (!last.is_empty()).then_some(Some(last)).ok_or(e)
        })
    }

    /// Ask voter `target` to take the lead now, and answer the term this node led in
    /// ([`Self::led_by_another`] waits for the new leader). Refused, with this node leading on,
    /// unless the group's members are settled and `target` answers now and holds this leader's log.
    /// Writes and strong reads are refused from the moment it is asked until it leads: for a voter
    /// that then does not take the lead, up to an election.
    /// ([Handing leadership on](https://calimero-network.github.io/core/protocol/replication/#handing-leadership-on))
    pub async fn transfer_leader(
        &self,
        target: NodeId,
        deadline: Deadline,
    ) -> Result<u64, WriteError> {
        let refused = |why: &str| Err(WriteError::Unavailable(why.into()));
        if !self.reopen.batcher.transfer.load(Ordering::Relaxed) {
            return refused("leader transfer is off until every node carries it");
        }
        let asked = tokio::time::Instant::now();
        // A round of its own: an idle leader has not heard its voters for a while.
        let _index = by(deadline, LEAD, self.confirm_leader()).await??;
        let m = self.metrics();
        let voters = m.membership_config.membership().get_joint_config();
        if m.membership_config != m.committed_membership_config || voters.len() > 1 {
            return refused("the group's members are changing");
        }
        if target == self.node || !voters.iter().any(|v| v.contains(&target)) {
            return refused("the target is not another voter");
        }
        let answers = |m: &types::Metrics| {
            let heard = m.heartbeat.as_ref().and_then(|h| h.get(&target));
            heard.is_some_and(|at| {
                at.as_ref()
                    .is_some_and(|at| at.elapsed() <= asked.elapsed())
            })
        };
        let raft = self.raft();
        // A quiet group's leader sends no heartbeat by itself: a lost one is sent again.
        let round = Duration::from_millis(raft.config().heartbeat_interval);
        let mut rounds = 1;
        while raft
            .wait(Some(round.min(
                deadline.saturating_duration_since(tokio::time::Instant::now()),
            )))
            .metrics(answers, TRANSFER)
            .await
            .is_err()
        {
            if rounds == TARGET_ROUNDS {
                return refused("the target does not answer");
            }
            rounds += 1;
            let _index = by(deadline, LEAD, self.confirm_leader()).await??;
        }
        self.wait_caught_up(target, m.last_log_index, deadline)
            .await?;
        // The members may have changed during the wait: only a voter of the present ones is asked.
        let members = raft.with_raft_state(|st| *st.membership_state.effective().log_id());
        let members = by(deadline, LEAD, from_core(&raft, members)).await??;
        if !members.is_ok_and(|now| now == *m.membership_config.log_id()) {
            return refused("the group's members are changing");
        }
        self.hand_lead_to(target).await?;
        Ok(m.current_term)
    }

    /// Wait until this node hears of a leader after its own `term`, and answer it.
    pub async fn led_by_another(&self, term: u64, until: Deadline) -> Result<NodeId, WriteError> {
        let left = until.saturating_duration_since(tokio::time::Instant::now());
        let next = |m: &types::Metrics| m.current_leader.filter(|_| m.current_term > term);
        let led = self.raft().wait(Some(left));
        match led.metrics(|m| next(m).is_some(), TRANSFER).await {
            Ok(m) => next(&m).ok_or_else(|| WriteError::Unavailable(TRANSFER.into())),
            Err(openraft::metrics::WaitError::Timeout(..)) => Err(WriteError::TimedOut {
                waiting: TRANSFER,
                late: Late::unknown(),
            }),
            Err(e) => Err(WriteError::Unavailable(e.to_string())),
        }
    }

    /// A sealed file of the state this node has applied, of another reader's seal when that
    /// covers it: the last entry of the state, the file's id and the lease that keeps it. An error
    /// when it is not there within `timeout`; the seal goes on.
    pub async fn sealed_snapshot(
        &self,
        timeout: Duration,
    ) -> eyre::Result<(Option<types::LogId>, String, SnapshotLease)> {
        self.seal(timeout, None).await
    }

    /// [`Self::sealed_snapshot`] as of an entry whose digest every replica keeps, if one is the last
    /// applied within two minutes: other replicas can then say whether they had the same state. Of a
    /// group with no new entry for `quiet`, as of its last, whose digest they know too.
    pub async fn sealed_snapshot_at_digest(
        &self,
        timeout: Duration,
        quiet: Duration,
    ) -> eyre::Result<(Option<types::LogId>, String, SnapshotLease)> {
        let mut applied = self.reopen.applied_tx.subscribe();
        let kept = async {
            loop {
                let at = self.read_local(|_, applied| applied);
                if at.is_multiple_of(digest::DIGEST_EVERY) {
                    return true;
                }
                let ago = self.since_applied().map(|(_, ago)| ago);
                let quiet = quiet.saturating_sub(ago.unwrap_or_else(|| self.opened.elapsed()));
                match tokio::time::timeout(quiet, applied.changed()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) | Err(_) => return false,
                }
            }
        };
        let kept = tokio::time::timeout(DIGEST_ENTRY_WAIT, kept).await;
        // More may be applied before the file reads the state.
        let by = (kept != Ok(false)).then(|| std::time::Instant::now() + DIGEST_STATE_WAIT);
        self.seal(timeout + DIGEST_STATE_WAIT, by).await
    }

    async fn seal(
        &self,
        timeout: Duration,
        digest_by: Option<std::time::Instant>,
    ) -> eyre::Result<(Option<types::LogId>, String, SnapshotLease)> {
        let sm = machine::StateMachine::reopened(
            self.id,
            Arc::clone(&self.reopen.db),
            self.state.clone(),
            Arc::clone(&self.shared),
            Arc::clone(&self.reopen.applied_tx),
        )
        .at_digest(digest_by);
        // The state itself: [`Self::applied`] follows an install only once its file is kept.
        let through = self.read_local(|_, applied| applied);
        let sealed = tokio::time::timeout(timeout, sm.file_through(through))
            .await
            .map_err(|_| {
                eyre::eyre!(
                    "group {}: its snapshot was not sealed within {timeout:?}",
                    self.id
                )
            })??;
        // openraft takes this file as its snapshot, writing none, and may cut the log up to it.
        if self.state.flags.reported.load(Ordering::Acquire) < sealed.0.map_or(0, |l| l.index) {
            // Its core may have stopped: the file is as good.
            let _told = self.snapshot_now().await;
        }
        Ok(sealed)
    }

    /// Force a snapshot now: a file on the leader, on another replica only its point.
    pub async fn snapshot_now(&self) -> eyre::Result<()> {
        self.raft()
            .trigger()
            .snapshot()
            .await
            .map_err(|e| eyre::eyre!("{e}"))
    }

    #[must_use]
    pub const fn node_id(&self) -> NodeId {
        self.node
    }

    /// Replace this group's state with a backup: the snapshot file `path`
    /// this cluster wrote for group `from` as snapshot `snapshot_id`
    /// (`machine::replace_state`). Refused unless this node is the group's
    /// only voter and leads it, since every other replica would keep the state
    /// before. A replica added afterwards gets the replaced state by snapshot
    /// ([`Self::hand_on_replaced`]). `keep` answers what to write of each row,
    /// given its key and value: `None` leaves it out. Answers how many rows it wrote.
    pub fn replace_state(
        &self,
        from: GroupId,
        snapshot_id: &str,
        path: &Path,
        keep: impl FnMut(&[u8], Vec<u8>) -> eyre::Result<Option<Vec<u8>>>,
    ) -> eyre::Result<u64> {
        self.sole_leader()?;
        let rows =
            machine::replace_state(&self.state, &self.shared, from, snapshot_id, path, keep)?;
        self.tell_replaced();
        Ok(rows)
    }

    /// [`Self::replace_state`] from portable rows (a recovery backup's,
    /// [`read_snapshot_rows`]): hidden rows are hidden again under this
    /// node's key. `rows` hands each row to the function it is given, in
    /// any order, so a large state streams. The same rules hold: only the
    /// group's sole voter, as its leader. Answers how many rows it wrote.
    pub fn replace_state_rows(
        &self,
        rows: impl FnOnce(&mut dyn FnMut(PortableRow) -> eyre::Result<()>) -> eyre::Result<()>,
    ) -> eyre::Result<u64> {
        self.sole_leader()?;
        let rows = machine::replace_state_rows(&self.state, &self.shared, rows)?;
        self.tell_replaced();
        Ok(rows)
    }

    /// Wake who follows the state ([`Self::subscribe_applied`]): it is another at the same index.
    fn tell_replaced(&self) {
        self.reopen.applied_tx.send_modify(|_| {});
    }

    fn sole_leader(&self) -> eyre::Result<()> {
        let status = self.status();
        if !status.is_leader || status.voters != [self.node] || !status.learners.is_empty() {
            eyre::bail!(
                "group {}: a state is replaced only by its sole member, as its leader",
                self.id
            );
        }
        Ok(())
    }

    /// Build a snapshot and wait, up to `timeout`, until the one this node
    /// recorded covers `index` and openraft knows of it, so it may cut the log there.
    pub async fn snapshot_through(&self, index: u64, timeout: Duration) -> eyre::Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let recorded = machine::last_snapshot(&self.state.db, self.id)?;
            let known = self.raft().metrics().borrow_watched().snapshot;
            if recorded.is_some_and(|(at, _)| at >= index)
                && known.is_some_and(|l| l.index >= index)
            {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                eyre::bail!(
                    "group {}: no snapshot through {index} within {timeout:?}",
                    self.id
                );
            }
            self.snapshot_now().await?;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The index this node's log is purged through; `None` while it holds its first entry.
    #[must_use]
    pub fn purged(&self) -> Option<u64> {
        let metrics = self.raft().metrics();
        let purged = metrics.borrow_watched().purged;
        purged.map(|l| l.index)
    }

    /// Make the snapshot this group serves the start of every node that joins after a replace
    /// ([`Self::replace_state`]): one of the replaced state, the log purged through it. Adding
    /// a learner does this first; nothing to do in a group whose state was not replaced.
    pub async fn hand_on_replaced(&self, deadline: Deadline) -> eyre::Result<()> {
        let db = &self.state.db;
        if (db.get_meta::<bool>(self.id, machine::REPLACED_META)?).is_none() {
            return Ok(());
        }
        let left = || deadline.saturating_duration_since(tokio::time::Instant::now());
        let handed_on = async {
            // The leader's own first entry: the purge takes the log's start with it.
            if !self.wait_applied(1, left()).await {
                eyre::bail!("this node applied no entry of its own in time");
            }
            self.snapshot_through(1, left()).await?;
            let served = machine::current_snapshot_file(db, self.id)?;
            let index = served.map_or(1, |(last, ..)| last.map_or(0, |l| l.index));
            self.purge_log_through(index, left()).await?;
            db.drop_meta(self.id, machine::REPLACED_META)
        };
        let done = tokio::time::timeout_at(deadline, handed_on).await;
        done.unwrap_or_else(|_| Err(eyre::eyre!("not done in time")))
            .map_err(|e| {
                eyre::eyre!(
                    "group {}: a node joins once there is a snapshot of the state it was given: {e:#}",
                    self.id
                )
            })
    }

    /// Purge this node's log through `index` (which a snapshot must cover)
    /// and wait, up to `timeout`, until it is gone.
    pub async fn purge_log_through(&self, index: u64, timeout: Duration) -> eyre::Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.purged().unwrap_or(0) >= index {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                eyre::bail!(
                    "group {}: the log was not purged through {index} within {timeout:?}",
                    self.id
                );
            }
            self.raft()
                .trigger()
                .purge_log(index)
                .await
                .map_err(|e| eyre::eyre!("{e}"))?;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl<M: Machine> RpcTarget for Group<M> {
    fn handle(&self, request: RpcRequest) -> BoxFuture<RpcResponse> {
        let raft = self.raft();
        let (db, group, node) = (Arc::clone(&self.reopen.db), self.id, self.node);
        let stopping = self.reopen.batcher.stopping.load(Ordering::Relaxed);
        let receiving = Arc::clone(&self.receiving);
        let left = self.left;
        Box::pin(async move {
            match request {
                // Its vote would count for a log it once held and no longer has.
                RpcRequest::Vote(_) if left && has_no_log(&raft) => {
                    RpcResponse::Error("this node left the group and holds no log of it".to_owned())
                }
                RpcRequest::Append(r) => match from_core(&raft, raft.append_entries(r)).await {
                    Ok(Ok(r)) => RpcResponse::Append(r.map_err(Into::into)),
                    Ok(Err(e)) => RpcResponse::Error(e.to_string()),
                    Err(e) => RpcResponse::Error(e.to_string()),
                },
                RpcRequest::Vote(r) => {
                    let asked = async {
                        #[cfg(feature = "testing")]
                        db.lose(group, testing::Asked::Vote).await;
                        raft.vote(r).await
                    };
                    match from_core(&raft, asked).await {
                        Ok(Ok(r)) => RpcResponse::Vote(r),
                        Ok(Err(e)) => RpcResponse::Error(e.to_string()),
                        Err(e) => RpcResponse::Error(e.to_string()),
                    }
                }
                RpcRequest::Snapshot(chunk) => {
                    receive_snapshot(&raft, &db, group, &receiving, chunk)
                        .await
                        .unwrap_or_else(|e| RpcResponse::Error(e.to_string()))
                }
                RpcRequest::TransferLeader(r) if stopping && *r.to_node_id() == node => {
                    RpcResponse::Error("this node is stopping".to_owned())
                }
                RpcRequest::TransferLeader(r) => {
                    match from_core(&raft, raft.handle_transfer_leader(r)).await {
                        Ok(Ok(r)) => RpcResponse::TransferLeader(r),
                        Ok(Err(e)) => RpcResponse::Error(e.to_string()),
                        Err(e) => RpcResponse::Error(e.to_string()),
                    }
                }
                // The engine answers these itself (`Engine::handle_rpc`).
                RpcRequest::Quiet(_) | RpcRequest::Wake(_) | RpcRequest::Alive(_) => {
                    RpcResponse::Error("a quiet-group notice reached a group".to_owned())
                }
            }
        })
    }

    fn quiet_view(&self, full: bool) -> quiet::View {
        // Read before taking the metrics' read guard: `stopped` reads them again, and a second
        // read behind a writer the core queued meanwhile (parking_lot favours it) would wait
        // for the first guard forever. Regression: `component_cluster` under the full suite.
        let (stopped, applied) = (self.stopped().is_some(), self.applied());
        let raft = self.raft();
        let metrics = raft.metrics();
        let m = metrics.borrow_watched();
        let mut view = quiet::View {
            is_leader: m.state == ServerState::Leader,
            stopped,
            leader: m.current_leader,
            term: m.current_term,
            last_log: m.last_log_index,
            applied,
            ..quiet::View::default()
        };
        if full {
            view.members = m
                .membership_config
                .membership()
                .nodes()
                .filter(|(id, _)| **id != self.node)
                .map(|(id, n)| (*id, n.addr.clone()))
                .collect();
            view.matched = m
                .replication
                .as_ref()
                .map(|r| {
                    r.iter()
                        .map(|(id, log)| (*id, log.as_ref().map(|l| l.index)))
                        .collect()
                })
                .unwrap_or_default();
        }
        view
    }

    fn set_elect(&self, on: bool) {
        let mut e = lock_elections(&self.elections);
        let on = on && !self.reopen.batcher.stopping.load(Ordering::Relaxed);
        e.off = (!on).then_some(ElectionsOff::Quiet);
        self.raft().runtime_config().elect(on);
    }

    fn leads(&self) -> bool {
        self.raft().metrics().borrow_watched().state == ServerState::Leader
    }

    fn shutdown(&self) -> BoxFuture<()> {
        let raft = {
            let slot = self
                .raft
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.reopen.closed.store(true, Ordering::Release);
            slot.clone()
        };
        Box::pin(async move {
            let _ = raft.shutdown().await;
        })
    }

    fn tick(&self) -> BoxFuture<()> {
        let raft = self.raft();
        Box::pin(async move {
            // A follower ignores it; a stopped core answers an error.
            let _ = raft.trigger().heartbeat().await;
        })
    }

    fn snapshot_if_due(&self, every: u64, scale: u64, budget: LogBudget) -> BoxFuture<()> {
        let status = self.status();
        // A follower takes one when its log's size asks for it ([`Self::cut_log`]).
        let db = &self.reopen.db;
        let known = |size: eyre::Result<Option<u64>>| size.ok().flatten();
        let sizes = known(db.log_bytes(self.id)).zip(known(db.state_bytes(self.id)));
        let follows = self.state.flags.led_elsewhere.load(Ordering::Acquire);
        // A stopped core would answer an error.
        if status.stopped.is_some() || (follows && sizes.is_some()) {
            return Box::pin(std::future::ready(()));
        }
        // No snapshot yet: both 0, so the first build lands at the base cadence, as
        // `LogsSinceLast(every)` would.
        let Ok(last) = machine::last_snapshot(&self.reopen.db, self.id) else {
            return Box::pin(std::future::ready(()));
        };
        let (at, bytes) = last.unwrap_or_default();
        let raft = self.raft();
        // openraft cuts the log only up to a snapshot it knows of, and a seal for a follower
        // moves the record alone.
        let m = raft.metrics().borrow_watched().clone();
        let at = cadence_from(at, m.snapshot.map(|l| l.index));
        let long = sizes.is_none_or(|(log_bytes, state_bytes)| {
            let log = cut::Extent::of(&m, status.applied, log_bytes);
            cut::is_long_after(log, state_bytes, at, budget)
        });
        if !long || !snapshot_due(status.applied, at, bytes, every, scale) {
            return Box::pin(std::future::ready(()));
        }
        Box::pin(async move {
            // openraft serializes builds and ignores a trigger while one runs,
            // so a few extra triggers before a build records its file are no-ops.
            let _ = raft.trigger().snapshot().await;
        })
    }

    fn follow_leader(&self) -> BoxFuture<()> {
        let elsewhere = match self.raft().metrics().borrow_watched().current_leader {
            Some(leader) => leader != self.node,
            None => return Box::pin(std::future::ready(())),
        };
        let state = self.state.clone();
        Box::pin(async move {
            if state.flags.led_elsewhere.load(Ordering::Acquire) == elsewhere {
                return;
            }
            let group = state.group;
            let done = store::off_workers(move || {
                machine::follow_leader(&state, elsewhere).map_err(store::io)
            });
            if let Err(e) = done.await {
                tracing::warn!(group, error = %e, "the snapshot file was not let go; tried again");
            }
        })
    }

    fn cut_log(&self, budget: LogBudget) -> BoxFuture<()> {
        let holds = &self.reopen.backup_holds;
        let unknown = || self.reopen.db.log_bytes(self.id).is_ok_and(|b| b.is_none());
        if holds.holds(self.id) && unknown() && holds.needs_count(self.id) {
            // The checks of the node's other groups do not wait for it.
            drop(tokio::spawn(self.count_held_log()));
        }
        let raft = self.raft();
        let next = self.next_cut(&raft, budget);
        let for_backup = next.as_ref().map_or(0, |(_, cut)| cut.for_backup);
        holds.note(self.id, for_backup);
        let Some((purged, cut)) = next else {
            return Box::pin(std::future::ready(()));
        };
        for hold in cut.broken {
            if hold.reason == cut::Reason::Backup {
                holds.broke(self.id, hold);
            }
            if self.reopen.broken_holds[hold.reason as usize].note(purged, cut.through) {
                tracing::warn!(
                    group = self.id,
                    held_after = hold.after,
                    cut_through = cut.through,
                    reason = hold.reason.label(),
                    "the log is cut past what is still needed, since more is kept than may be"
                );
            }
        }
        let (group, log) = (self.id, self.reopen.log.clone());
        Box::pin(async move {
            if cut.snapshot {
                let _ = raft.trigger().snapshot().await;
            }
            if cut.through > purged {
                let measured =
                    store::off_workers(move || log.measure(cut.through).map_err(store::io));
                if let Err(e) = measured.await {
                    tracing::warn!(group, error = %e, "the entries to cut could not be measured");
                }
                let _ = raft.trigger().purge_log(cut.through).await;
            }
        })
    }

    fn drop_data(&self) -> eyre::Result<()> {
        self.close_data(|db| db.drop_group(self.id))
    }

    fn leave_data(&self) -> eyre::Result<()> {
        self.close_data(|db| db.sync(&[self.id]))
    }

    fn votes(&self) -> bool {
        self.counted_voters().contains(&self.node)
    }
}

/// Take one piece of a snapshot the leader sends: written to a file in the snapshot
/// directory, in order, and the whole file installed once the last arrives
/// (`Raft::install_full_snapshot`, which checks the leader's vote). A piece out of order
/// (a send that began again, one this node restarted in the middle of) is refused, and the
/// leader sends the snapshot again from its start. A node whose vote is greater answers it
/// without taking the piece, which stops the sending.
async fn receive_snapshot<M: Machine>(
    raft: &Raft<M>,
    db: &Arc<Db>,
    group: GroupId,
    receiving: &Mutex<Option<Receiving>>,
    chunk: network::SnapshotChunk,
) -> eyre::Result<RpcResponse> {
    let current = raft.metrics().borrow_watched().vote;
    if current > chunk.vote {
        return Ok(RpcResponse::Snapshot(openraft::raft::SnapshotResponse {
            vote: current,
        }));
    }
    let mut slot = receiving.lock().await;
    if chunk.offset == 0 {
        *slot = Some(Receiving {
            vote: chunk.vote,
            id: chunk.id.clone(),
            path: machine::receiving_file(db, group),
            next: 0,
        });
    }
    let Some(r) = slot
        .as_mut()
        .filter(|r| r.id == chunk.id && r.vote == chunk.vote && r.next == chunk.offset)
    else {
        eyre::bail!("group {group}: a snapshot piece out of order; send it again from its start");
    };
    // A write to the disk: on the blocking pool.
    let (path, offset, data) = (r.path.clone(), chunk.offset, chunk.data.0);
    let first = offset == 0;
    let len = data.len() as u64;
    #[cfg(feature = "testing")]
    let db = Arc::clone(db);
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        use std::io::Write;
        #[cfg(feature = "testing")]
        db.pause_build(group, testing::BuildPoint::Receive);
        #[expect(
            clippy::disallowed_methods,
            reason = "written through SteadyFile below"
        )]
        let file = std::fs::OpenOptions::new()
            .create(first)
            .truncate(first)
            .append(!first)
            .write(true)
            .open(&path)?;
        SteadyFile::after(file, offset).write_all(&data)
    })
    .await??;
    r.next += len;
    if !chunk.done {
        return Ok(RpcResponse::Snapshot(openraft::raft::SnapshotResponse {
            vote: chunk.vote,
        }));
    }
    let done = slot
        .take()
        .ok_or_else(|| eyre::eyre!("no snapshot is being received"))?;
    let snapshot = machine::Snapshot {
        meta: chunk.meta,
        snapshot: machine::SnapshotData::File(machine::SnapshotFile {
            id: done.id,
            path: done.path,
        }),
    };
    drop(slot);
    let answer = from_core(raft, raft.install_full_snapshot(chunk.vote, snapshot)).await??;
    Ok(RpcResponse::Snapshot(answer))
}

/// Watch a group's Raft core and start it again from the disk whenever it
/// stops (a write the disk refused, a machine that panicked, an entry it
/// could not apply): openraft treats each as fatal to the core, and without
/// this the replica stays out of its group until the node restarts. Waits
/// [`RESTART_FIRST`], doubled (with jitter) each time a restarted core stops
/// again within [`RESTART_MAX`]: a fault that persists (an entry this release
/// cannot decode, a full disk) keeps the group stopped and logged, without a
/// hot loop. It also has the group's sizes counted when asked to. Ends with the group.
async fn supervise<M: Machine>(group: Weak<Group<M>>) {
    let mut wait = RESTART_FIRST;
    let mut started = tokio::time::Instant::now();
    loop {
        let watched = group
            .upgrade()
            .map(|g| (g.raft().metrics(), Arc::clone(&g.state.flags)));
        let Some((mut metrics, flags)) = watched else {
            return;
        };
        loop {
            let (runs, led) = {
                let now = metrics.borrow_and_update();
                (now.running_state.is_ok(), now.current_leader.is_some())
            };
            let _since = flags.leaderless_for(led);
            if !runs {
                break;
            }
            tokio::select! {
                changed = metrics.changed() => if changed.is_err() {
                    break;
                },
                () = flags.recount.notified() => {
                    drop(tokio::spawn(count_sizes(Weak::clone(&group))));
                }
            }
        }
        let Some(g) = group.upgrade() else {
            return;
        };
        if g.reopen.closed.load(Ordering::Acquire) {
            return;
        }
        if started.elapsed() >= RESTART_MAX {
            wait = RESTART_FIRST;
        }
        let pause = jitter(wait);
        tracing::error!(
            group = g.id,
            reason = g.stopped().unwrap_or_default(),
            restarts = g.reopen.restarts.load(Ordering::Acquire),
            retry_in_ms = u64::try_from(pause.as_millis()).unwrap_or(u64::MAX),
            "this node's Raft core of the group stopped: it restarts from the disk"
        );
        drop(g);
        tokio::time::sleep(pause).await;
        wait = (wait * 2).min(RESTART_MAX);
        let Some(g) = group.upgrade() else {
            return;
        };
        if g.reopen.closed.load(Ordering::Acquire) {
            return;
        }
        started = tokio::time::Instant::now();
        match g.restart().await {
            Ok(true) => {
                tracing::warn!(group = g.id, "the group's Raft core restarted");
                g.state.flags.recount.notify_one();
            }
            Ok(false) => {
                tracing::info!(
                    group = g.id,
                    "the group closed while its Raft core restarted: none runs"
                );
                return;
            }
            Err(e) => tracing::error!(group = g.id, error = %e,
                "the group's Raft core could not restart; it tries again"),
        }
    }
}

/// Count the state and log of a group whose sizes are not known (a store an earlier release
/// wrote, a size that proved wrong), off the workers; nothing to do for any other. Weak until its turn comes, and
/// given up once the group closes, so it never keeps the store open.
async fn count_sizes<M: Machine>(group: Weak<Group<M>>) {
    let Some(counting) = group.upgrade().map(|g| Arc::clone(&g.reopen.counting)) else {
        return;
    };
    let Ok(_turn) = counting.acquire().await else {
        return;
    };
    let Some(g) = group.upgrade() else {
        return;
    };
    let _done = tokio::task::spawn_blocking(move || {
        let stop = || g.reopen.closed.load(Ordering::Acquire);
        let counted =
            sizes::count_state(&g.state, &g.shared, &stop).and_then(|()| g.reopen.log.count(&stop));
        if let Err(e) = counted {
            tracing::error!(
                group = g.id,
                "the group's sizes could not be counted; tried again at its next start"
            );
            tracing::debug!(group = g.id, error = %e, "why the sizes could not be counted");
        }
    })
    .await;
}

/// `wait`, give or take a quarter, so the replicas of a group that stopped
/// together do not restart in step.
fn jitter(wait: Duration) -> Duration {
    use ring::rand::SecureRandom as _;
    let mut b = [0_u8; 2];
    let _filled = ring::rand::SystemRandom::new().fill(&mut b);
    let spread = f64::from(u16::from_le_bytes(b)) / f64::from(u16::MAX); // 0..=1
    wait.mul_f64(0.75 + spread / 2.0)
}

type GroupFactory = Arc<dyn Fn(GroupId) -> BoxFuture<bool> + Send + Sync>;

/// See [`Engine::store_watch`].
pub struct StoreWatch(Arc<std::sync::atomic::AtomicBool>);

impl StoreWatch {
    pub fn is_open(&self) -> bool {
        !self.0.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// Groups to sync before their next start, each under a mark of its own.
#[derive(Default)]
struct Unsynced(std::sync::Mutex<HashMap<GroupId, Arc<()>>>);

impl Unsynced {
    fn marks(&self) -> std::sync::MutexGuard<'_, HashMap<GroupId, Arc<()>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn mark(&self, id: GroupId) {
        let _earlier = self.marks().insert(id, Arc::default());
    }

    /// Run `sync` if `id` is marked, with no other group waiting for it, and clear the mark it
    /// began with: one made meanwhile stays.
    fn settle(&self, id: GroupId, sync: impl FnOnce() -> eyre::Result<()>) -> eyre::Result<()> {
        let Some(mark) = self.marks().get(&id).cloned() else {
            return Ok(());
        };
        sync()?;
        let mut marks = self.marks();
        if marks.get(&id).is_some_and(|now| Arc::ptr_eq(now, &mark)) {
            let _synced = marks.remove(&id);
        }
        Ok(())
    }
}

/// All groups hosted by one node.
pub struct Engine {
    node: NodeId,
    db: Arc<Db>,
    batcher: Arc<Batcher>,
    backup_holds: Arc<BackupHolds>,
    /// Shared with [`Batcher`] and the [`heartbeat_ticker`]: the ticker marks
    /// each firing so its idle burst coalesces, while a read-index confirm
    /// between ticks is sent at once.
    pacing: Arc<network::HeartbeatPacing>,
    /// Idle groups that stopped heartbeating ([`quiet`]), off until [`Engine::set_quiet`].
    quiet: Arc<quiet::Quiet>,
    config: Config,
    groups: Arc<RwLock<HashMap<GroupId, Arc<dyn RpcTarget>>>>,
    /// Whether the heartbeat ticker ([`heartbeat_ticker`]) runs.
    ticking: AtomicBool,
    /// Whether the snapshot supervisor ([`snapshot_supervisor`]) runs.
    snapshotting: AtomicBool,
    factory: RwLock<Option<GroupFactory>>,
    removals: Removals,
    openings: Openings,
    /// Groups left with entries the disk did not sync: the next start syncs them first.
    unsynced: Arc<Unsynced>,
    /// One turn: groups whose sizes are not known are counted one at a time
    /// ([`count_sizes`]), so an upgraded node's disk is not read by all of them at once.
    counting: Arc<Semaphore>,
}

/// The groups whose data a removal is deleting now ([`Engine::remove_group`]),
/// each with how many removals of it run: none of them starts until its last
/// removal has finished, so no start opens a state a removal deletes under it.
#[derive(Clone, Default)]
struct Removals(Arc<std::sync::Mutex<HashMap<GroupId, u32>>>);

/// One open or delete of a group's rows at a time. An open goes on after the call that started
/// it is dropped, and may still rewrite rows ([`records`]): a second one waits for it.
#[derive(Default)]
struct Openings(std::sync::Mutex<HashMap<GroupId, std::sync::Weak<tokio::sync::Mutex<()>>>>);

impl Openings {
    async fn turn(&self, id: GroupId) -> tokio::sync::OwnedMutexGuard<()> {
        let turn = {
            let mut held = (self.0.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
            held.retain(|_, turn| turn.strong_count() > 0);
            let turn = held.get(&id).and_then(std::sync::Weak::upgrade);
            turn.unwrap_or_else(|| {
                let turn = Arc::default();
                let _gone = held.insert(id, Arc::downgrade(&turn));
                turn
            })
        };
        turn.lock_owned().await
    }
}

impl Removals {
    fn contains(&self, id: GroupId) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&id)
    }

    /// Mark `id` removed until the answer drops (once its data is deleted, or
    /// the removal is given up).
    fn begin(&self, id: GroupId) -> Removal {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(id)
            .or_default() += 1;
        Removal {
            of: self.clone(),
            id,
        }
    }
}

/// One removal of a group in progress ([`Removals::begin`]).
struct Removal {
    of: Removals,
    id: GroupId,
}

impl Drop for Removal {
    fn drop(&mut self) {
        let mut running = self
            .of
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(n) = running.get_mut(&self.id) {
            *n -= 1;
            if *n == 0 {
                let _done = running.remove(&self.id);
            }
        }
    }
}

impl Engine {
    /// Open the node's database under `dir`, sealed under `key`.
    ///
    /// The store's format is settled first ([`mod@format`]): a store in any format
    /// but [`STORE_FORMAT`] is refused.
    pub fn open(
        node: NodeId,
        dir: &Path,
        key: &[u8; 32],
        transport: Arc<dyn Transport>,
        config: Config,
    ) -> eyre::Result<Arc<Self>> {
        let db = Db::open_with(dir, key, config.memory, config.ordered_tags)?;
        let _settled = format::settle(&db).map_err(|e| {
            e.wrap_err(format!(
                "the node store at {}",
                store::store_path(dir).display()
            ))
        })?;
        machine::clean_snapshot_dir(&db)?;
        let pacing = Arc::new(network::HeartbeatPacing::new());
        Ok(Arc::new(Self {
            node,
            db,
            batcher: Arc::new(Batcher::new(transport, Arc::clone(&pacing))),
            backup_holds: Arc::default(),
            pacing,
            quiet: Arc::new(quiet::Quiet::new(node)),
            config,
            groups: Arc::new(RwLock::new(HashMap::new())),
            ticking: AtomicBool::new(false),
            snapshotting: AtomicBool::new(false),
            factory: RwLock::new(None),
            removals: Removals::default(),
            openings: Openings::default(),
            unsynced: Arc::default(),
            counting: Arc::new(Semaphore::new(1)),
        }))
    }

    /// What the node's database holds in memory now: its block cache, memtables and
    /// table readers, shared by every group ([`store::Db::memory`]).
    #[must_use]
    pub fn memory(&self) -> store::DbMemory {
        self.db.memory()
    }

    /// The disk `group` takes on this node ([`store::Db::group_disk_bytes`]).
    #[must_use]
    pub fn group_disk_bytes(&self, group: GroupId) -> u64 {
        self.db.group_disk_bytes(group)
    }

    /// The durable state of `group` on this node, whether or not it runs here.
    #[must_use]
    pub fn group_state(&self, group: GroupId) -> GroupState {
        let generation = store::load_generation(&self.db, group).unwrap_or(0);
        GroupState::new(Arc::clone(&self.db), group, generation)
    }

    /// The bytes of `group`'s state on this node ([`store::Db::state_bytes`]).
    pub fn state_bytes(&self, group: GroupId) -> eyre::Result<Option<u64>> {
        self.db.state_bytes(group)
    }

    /// The bytes of `group`'s log on this node ([`store::Db::log_bytes`]).
    pub fn log_bytes(&self, group: GroupId) -> eyre::Result<Option<u64>> {
        self.db.log_bytes(group)
    }

    /// The applied entries of `group` after `after`, or from the log's first on, as many as fit in
    /// `max_bytes`, the first one always. Whether or not it runs here. Blocks on the disk.
    pub fn applied_entries(
        &self,
        group: GroupId,
        after: Option<u64>,
        max_bytes: usize,
    ) -> eyre::Result<LogRead> {
        self.db.applied_entries(group, after, max_bytes)
    }

    /// Keep `group`'s entries after `after` on this node, for [`Engine::applied_entries`], from
    /// its next cut check on: set again, the hold moves; [`Engine::release_log`] and
    /// [`Engine::remove_group`] end it, and so does a restart. Not kept at any price: past what
    /// [`Engine::allow_held_logs`] says or on a low disk they go, and the read answers
    /// [`LogRead::Cut`]. One let go for the others' sake is kept again only once it was released, or by
    /// [`Engine::hold_log_anew`].
    pub fn hold_log(&self, group: GroupId, after: u64) {
        self.backup_holds.set(group, after);
    }

    /// Keep at most `per_group` bytes of one group's log for a backup, and `all` of all together or a
    /// twentieth of the disk if that is less.
    pub fn allow_held_logs(&self, per_group: u64, all: u64) {
        self.backup_holds.allow(per_group, all);
    }

    /// [`Engine::hold_log`], also of a log that was let go: it is kept again.
    pub fn hold_log_anew(&self, group: GroupId, after: u64) {
        self.backup_holds.set_anew(group, after);
    }

    /// [`Engine::hold_log_anew`] for all of the log there is, also of a group that does not run yet.
    /// Answers after which entry that is; `None` of a group that applied none here. Blocks on the disk.
    pub fn hold_whole_log(&self, group: GroupId) -> eyre::Result<Option<u64>> {
        if machine::last_applied(&self.db, group)?.is_none() {
            return Ok(None);
        }
        let purged = self.db.get_meta::<types::LogId>(group, "purged")?;
        let after = purged.map_or(0, |last| last.index);
        self.hold_log_anew(group, after);
        Ok(Some(after))
    }

    /// Told when a log kept by [`Engine::hold_log`] takes over half of what it may: once for each
    /// place of the hold, and [`Engine::take_filling`] names it.
    #[must_use]
    pub fn log_fills(&self) -> Arc<tokio::sync::Notify> {
        self.backup_holds.filling()
    }

    /// The groups whose kept log fills up, each named once.
    #[must_use]
    pub fn take_filling(&self) -> Vec<GroupId> {
        self.backup_holds.take_filling()
    }

    /// Whether the log was cut past the place of `group`'s hold.
    #[must_use]
    pub fn hold_was_broken(&self, group: GroupId) -> bool {
        self.backup_holds.is_broken(group)
    }

    /// What [`Engine::allow_held_logs`] said last. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn held_logs_allowed(&self) -> (u64, u64) {
        self.backup_holds.allowed()
    }

    /// Keep at most `bytes` of one group's log for a backup. Tests only.
    #[cfg(feature = "testing")]
    pub fn keep_for_backup_at_most(&self, bytes: u64) {
        self.backup_holds.keep_at_most(bytes);
    }

    /// From which entry on `group`'s log is kept for a backup. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn log_held_after(&self, group: GroupId) -> Option<u64> {
        let hold = self.backup_holds.of(group, 0);
        hold.filter(|hold| hold.most > 0).map(|hold| hold.after)
    }

    /// Keep at most `bytes` of all groups' logs together for backups. Tests only.
    #[cfg(feature = "testing")]
    pub fn keep_all_for_backup_at_most(&self, bytes: u64) {
        self.backup_holds.keep_all_at_most(bytes);
    }

    /// End [`Engine::hold_log`].
    pub fn release_log(&self, group: GroupId) {
        self.backup_holds.release(group);
    }

    /// The snapshot `group` serves on this node: its index, id and sealed file, which stays
    /// while the lease on it does.
    pub fn snapshot_file(
        &self,
        group: GroupId,
    ) -> eyre::Result<Option<(u64, String, SnapshotLease)>> {
        let there = machine::current_snapshot_file(&self.db, group)?;
        Ok(there.map(|(last, id, file)| (last.map_or(0, |l| l.index), id, file)))
    }

    /// The digest this node kept, as it applied, of the state in the snapshot `id` of `group`: what
    /// the rows of its file should sum to. `None` where it is not known, or no longer.
    pub fn kept_digest(&self, group: GroupId, id: &str) -> eyre::Result<Option<StateDigest>> {
        machine::kept_digest(&self.db, group, id)
    }

    /// From now on, drop `group`'s unsynced writes on this node (its commit
    /// index and its applied batches), as a crash before they reached the disk
    /// would: a test stops the node after this and starts it again. The log
    /// entries themselves, which are synced, are kept. Feature `testing`.
    #[cfg(feature = "testing")]
    pub fn lose_unsynced_writes(&self, group: GroupId) {
        if let Ok(mut l) = self.db.losing.write() {
            let _new = l.insert(group);
        }
    }

    /// Store a sealed blob on this node (outside every log).
    pub fn put_blob(&self, name: &str, bytes: &[u8]) -> eyre::Result<()> {
        self.db.put_blob(name, bytes)
    }

    /// Delete a blob stored on this node.
    pub fn delete_blob(&self, name: &str) -> eyre::Result<()> {
        self.db.delete_blob(name)
    }

    /// Store a file segment on this node (outside every log), with its index row.
    pub fn put_segment(&self, hash: &str, bytes: &[u8]) -> eyre::Result<()> {
        self.db.put_segment(hash, bytes)
    }

    /// Whether a segment is stored on this node.
    pub fn has_segment(&self, hash: &str) -> eyre::Result<bool> {
        self.db.has_segment(hash)
    }

    /// Delete a segment stored on this node, with its index row.
    pub fn delete_segment(&self, hash: &str) -> eyre::Result<()> {
        self.db.delete_segment(hash)
    }

    /// Read a segment stored on this node.
    pub fn get_segment(&self, hash: &str) -> eyre::Result<Option<Vec<u8>>> {
        self.db.get_segment(hash)
    }

    /// The hash of every segment stored on this node.
    pub fn list_segments(&self) -> eyre::Result<Vec<String>> {
        self.db.list_segments()
    }

    /// How many blobs this node stores (feature `testing`).
    #[cfg(feature = "testing")]
    pub fn blob_count(&self) -> eyre::Result<u64> {
        Ok(self.db.summary()?.blobs)
    }

    /// How many state rows of `group` this node stores, those of a copy it is still writing too
    /// (feature `testing`).
    #[cfg(feature = "testing")]
    pub fn state_rows(&self, group: GroupId) -> eyre::Result<u64> {
        Ok((self.db.summary()?.groups.get(&group)).map_or(0, |g| g.state_rows))
    }

    /// Read a blob stored on this node.
    pub fn get_blob(&self, name: &str) -> eyre::Result<Option<Vec<u8>>> {
        self.db.get_blob(name)
    }

    /// Write a row of this node's own (not of any group), synced: it lives in
    /// the same store as the groups' rows, so a copy of the store carries the
    /// value it had when the copy was taken (the node's rollback counter).
    pub fn put_node_meta<T: serde::Serialize>(&self, name: &str, value: &T) -> eyre::Result<()> {
        self.db.put_meta(store::NODE_ROWS, name, value)
    }

    /// Read a row written with [`Engine::put_node_meta`].
    pub fn get_node_meta<T: serde::de::DeserializeOwned>(
        &self,
        name: &str,
    ) -> eyre::Result<Option<T>> {
        self.db.get_meta(store::NODE_ROWS, name)
    }

    /// Remove a row written with [`Engine::put_node_meta`], synced; nothing if there is none.
    pub fn delete_node_meta(&self, name: &str) -> eyre::Result<()> {
        self.db.delete_meta(store::NODE_ROWS, name)
    }

    #[must_use]
    pub const fn node_id(&self) -> NodeId {
        self.node
    }

    /// Called when an RPC arrives for a group this node does not host yet; the
    /// callback starts it (returning `true`) or declines.
    pub fn set_group_factory(
        &self,
        f: impl Fn(GroupId) -> BoxFuture<bool> + Send + Sync + 'static,
    ) {
        *self
            .factory
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(f));
    }

    fn check_startable(&self, id: GroupId) -> eyre::Result<()> {
        if self.hosts(id) {
            eyre::bail!("group {id} is already running on this node");
        }
        if self.removals.contains(id) {
            eyre::bail!("group {id} is being removed from this node");
        }
        Ok(())
    }

    /// Start (or reopen) a group with `machine` as its state machine.
    ///
    /// Refuses a group this engine already hosts: two Raft instances over one
    /// group's log would each think they own it.
    pub async fn start_group<M: Machine>(
        &self,
        id: GroupId,
        machine: M,
    ) -> eyre::Result<Arc<Group<M>>> {
        // Refused at once rather than after a removal's disk; and again once no other open runs.
        self.check_startable(id)?;
        let turn = self.openings.turn(id).await;
        self.check_startable(id)?;
        let config = openraft::Config {
            cluster_name: format!("group-{id}"),
            heartbeat_interval: self.config.heartbeat_ms,
            election_timeout_min: self.config.election_min_ms,
            election_timeout_max: self.config.election_max_ms,
            // With a size-aware cadence the engine triggers builds itself
            // (`snapshot_supervisor`), so openraft's own policy is `Never`.
            snapshot_policy: if self.config.snapshot_scale_bytes.is_some() {
                openraft::SnapshotPolicy::Never
            } else {
                openraft::SnapshotPolicy::LogsSinceLast(self.config.snapshot_every)
            },
            // The engine cuts the log itself, by its size ([`cut`]).
            max_in_snapshot_log_to_keep: u64::MAX,
            // Snapshot chunks travel as JSON RPC bodies: keep each well under
            // the node's body limit and give it time to arrive.
            snapshot_max_chunk_size: SNAPSHOT_CHUNK_BYTES,
            install_snapshot_timeout: 10_000,
            // The engine's ticker sends every group's heartbeats at once, so
            // those to one peer travel in one batch ([`heartbeat_ticker`]).
            enable_heartbeat: false,
            // A copy left behind by its group learns that it has no leader only by an election.
            enable_pre_vote: Some(false),
            #[cfg(feature = "testing")]
            removed_leader_step_down: self.db.removed_leader_step_down(),
            ..Default::default()
        }
        .validate()?;
        let config = Arc::new(config);
        let (applied_tx, applied_rx) = watch::channel(0);
        let applied_tx = Arc::new(applied_tx);
        // Reads the group's state from the disk (an in-memory machine's whole
        // checkpoint): on the blocking pool, not an async worker.
        let (sm, log, _turn) = {
            let (db, applied_tx) = (Arc::clone(&self.db), Arc::clone(&applied_tx));
            let unsynced = Arc::clone(&self.unsynced);
            tokio::task::spawn_blocking(move || {
                // The core counts every entry it finds as this node's.
                unsynced.settle(id, || db.sync(&[id]))?;
                let sm = machine::StateMachine::open(id, db, machine, applied_tx)?;
                let log = LogStore::open(&sm.state())?;
                Ok::<_, eyre::Report>((sm, log, turn))
            })
            .await??
        };
        let shared = sm.shared();
        let state = sm.state();
        let left = self.db.has_left(id)?;
        let sent = network::SnapshotsSent::default();
        let network = network::Network {
            node: self.node,
            group: id,
            batcher: Arc::clone(&self.batcher),
            sent: Arc::clone(&sent),
        };
        let raft = Raft::new(self.node, Arc::clone(&config), network, log.clone(), sm).await?;
        if !self.ticking.swap(true, Ordering::AcqRel) {
            drop(tokio::spawn(heartbeat_ticker(
                Arc::downgrade(&self.groups),
                Arc::clone(&self.pacing),
                Arc::clone(&self.quiet),
                Arc::clone(&self.batcher.transport),
                Duration::from_millis(self.config.heartbeat_ms),
                Duration::from_millis(self.config.election_max_ms),
            )));
        }
        if !self.snapshotting.swap(true, Ordering::AcqRel) {
            drop(tokio::spawn(snapshot_supervisor(
                Arc::downgrade(&self.groups),
                self.config.snapshot_every,
                self.config.snapshot_scale_bytes,
                self.config.log_budget,
                Arc::clone(&self.backup_holds),
                self.db.snapshot_dir.clone(),
            )));
        }
        let group = Arc::new(Group {
            id,
            node: self.node,
            raft: RwLock::new(raft),
            reopen: Reopen {
                db: Arc::clone(&self.db),
                batcher: Arc::clone(&self.batcher),
                config,
                applied_tx,
                closed: Arc::default(),
                restarts: AtomicU64::new(0),
                broken_holds: Default::default(),
                backup_holds: Arc::clone(&self.backup_holds),
                read_lease: RwLock::default(),
                confirmations: AtomicU64::new(0),
                log,
                counting: Arc::clone(&self.counting),
            },
            shared,
            state,
            applied_rx,
            opened: std::time::Instant::now(),
            propose_lock: Arc::default(),
            spec: std::sync::Mutex::new(None),
            pipeline: Arc::new(Pipeline {
                inflight: watch::channel(0).0,
                broken: AtomicBool::new(false),
            }),
            lease: Arc::default(),
            caught_up: std::sync::atomic::AtomicU64::new(0),
            receiving: Arc::new(Mutex::new(None)),
            sent,
            left,
            closed: watch::Sender::new(false),
            elections: Arc::default(),
        });
        // Checked under the lock a removal takes the group out under: a
        // removal that began while this opened the group wins.
        let removing = {
            let mut groups = self
                .groups
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removing = self.removals.contains(id);
            if !removing {
                let _prev = groups.insert(id, Arc::clone(&group) as Arc<dyn RpcTarget>);
            }
            removing
        };
        if removing {
            group.shutdown().await;
            eyre::bail!("group {id} is being removed from this node");
        }
        group.no_elections_while_stopping();
        group.state.flags.recount.notify_one();
        drop(tokio::spawn(supervise(Arc::downgrade(&group))));
        Ok(group)
    }

    #[must_use]
    pub fn hosts(&self, id: GroupId) -> bool {
        self.groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&id)
    }

    /// The groups this node holds rows of, running or not.
    pub fn stored_groups(&self) -> eyre::Result<BTreeSet<GroupId>> {
        self.db.groups()
    }

    /// Record durably that this node leaves group `id`, before [`Self::remove_group`]: started
    /// here again it may join the group, and neither forms it nor votes until it holds its log.
    pub async fn mark_left(&self, id: GroupId) -> eyre::Result<()> {
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || db.mark_left(id)).await?
    }

    /// Stop a group and delete its data from this node. Idempotent: a group
    /// this node does not run has whatever data it left deleted.
    ///
    /// The delete runs on tokio's blocking pool and is awaited there: it is a
    /// write, which queues behind any other write's fsync (RocksDB writes in
    /// groups), and it first waits for an apply holding the group's state, so
    /// on an async worker it stopped every group's heartbeats for as long as
    /// the disk took. Until it finishes the group is refused a start
    /// ([`Self::start_group`]): it is out of the engine then but its rows are
    /// not yet gone. Regressions (`tests/slow_disk.rs`):
    /// `removing_a_group_behind_the_disk_leaves_the_worker_free`,
    /// `a_group_being_removed_does_not_start_again_until_its_data_is_gone`.
    pub async fn remove_group(&self, id: GroupId) -> eyre::Result<()> {
        self.retire_group(id, false).await.map(drop)
    }

    /// [`Self::remove_group`] of a group that does not count this node's vote
    /// ([`Group::counted_voters`]). One that does stops, keeps its data and answers `false`: start
    /// it again, also after an error. It is looked at once it takes no more messages, so no entry the node confirmed as
    /// a voter is deleted. One that does not run here cannot be looked at, and keeps its data too.
    pub async fn remove_group_unless_voter(&self, id: GroupId) -> eyre::Result<bool> {
        self.retire_group(id, true).await
    }

    /// Stop group `id` and delete its data, or leave it when `keep_voter` and the group may count
    /// this node's vote; whether it was deleted.
    async fn retire_group(&self, id: GroupId, keep_voter: bool) -> eyre::Result<bool> {
        let (target, removal) = {
            let mut groups = self
                .groups
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (groups.remove(&id), self.removals.begin(id))
        };
        self.backup_holds.release(id);
        if let Some(t) = &target {
            t.shutdown().await;
        }
        let (db, unsynced) = (Arc::clone(&self.db), Arc::clone(&self.unsynced));
        let turn = self.openings.turn(id).await;
        // Once started, the delete runs to its end even if this future is
        // dropped; the group stays refused a start until it has.
        tokio::task::spawn_blocking(move || {
            let _held = (removal, turn);
            let dropped = match target {
                Some(t) if keep_voter && t.votes() => t.leave_data().map(|()| false),
                Some(t) => t.drop_data().map(|()| true),
                None if keep_voter => Ok(false),
                None => db.drop_group(id).map(|()| true),
            };
            if dropped.is_err() {
                unsynced.mark(id);
            }
            dropped
        })
        .await?
    }

    /// Whether the store is still open: it closes, releasing its lock, once
    /// the engine and every group task holding it are gone and RocksDB has
    /// finished closing.
    pub fn store_watch(&self) -> StoreWatch {
        StoreWatch(Arc::clone(&self.db.closed.0))
    }

    /// Stop every group (for shutdown or tests).
    pub async fn shutdown(&self) {
        // No quiet notice or `Alive` for groups this engine no longer runs.
        self.quiet.set_enabled(false);
        self.batcher.close();
        #[cfg(feature = "testing")]
        self.db
            .stopping
            .store(true, std::sync::atomic::Ordering::Release);
        let targets: Vec<_> = self
            .groups
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, t)| t)
            .collect();
        for t in targets {
            t.shutdown().await;
        }
    }

    /// Dispatch a batch of RPCs that arrived from a peer, each to its group
    /// at once; the answers in order.
    pub async fn handle_rpc_batch(&self, items: Vec<(GroupId, RpcRequest)>) -> Vec<RpcResponse> {
        let mut answers = Vec::with_capacity(items.len());
        let mut unhosted = Vec::new();
        {
            let groups = self
                .groups
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (i, (group, request)) in items.into_iter().enumerate() {
                match groups.get(&group) {
                    Some(t) if request.is_quiet_notice() => {
                        let answer = self.quiet_notice(group, request, Some(t), &groups);
                        answers.push(Some(tokio::spawn(std::future::ready(answer))));
                    }
                    Some(t) => {
                        self.quiet.touch(group, &request, t.as_ref());
                        answers.push(Some(tokio::spawn(t.handle(request))));
                    }
                    None => {
                        answers.push(None);
                        unhosted.push((i, group, request));
                    }
                }
            }
        }
        let mut late = HashMap::new();
        for (i, group, request) in unhosted {
            let _prev = late.insert(i, self.handle_rpc(group, request).await);
        }
        let mut out = Vec::with_capacity(answers.len());
        for (i, task) in answers.into_iter().enumerate() {
            out.push(match task {
                Some(t) => t
                    .await
                    .unwrap_or_else(|e| RpcResponse::Error(e.to_string())),
                None => late
                    .remove(&i)
                    .unwrap_or_else(|| RpcResponse::Error("no answer".to_owned())),
            });
        }
        out
    }

    /// Dispatch an RPC that arrived from a peer.
    pub async fn handle_rpc(&self, group: GroupId, request: RpcRequest) -> RpcResponse {
        #[cfg(feature = "testing")]
        if self.db.cut_off(group) {
            return RpcResponse::Error("a test cut this group off".to_owned());
        }
        if matches!(request, RpcRequest::Alive(_)) {
            let groups = self
                .groups
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return self.quiet_notice(group, request, None, &groups);
        }
        let target = self
            .groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&group)
            .cloned();
        let target = match target {
            Some(t) => t,
            None => {
                let factory = self
                    .factory
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let started = match factory {
                    Some(f) => f(group).await,
                    None => false,
                };
                let found = self
                    .groups
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&group)
                    .cloned();
                match (started, found) {
                    (true, Some(t)) => t,
                    _ => return RpcResponse::Error(format!("group {group} is not hosted here")),
                }
            }
        };
        if request.is_quiet_notice() {
            let groups = self
                .groups
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return self.quiet_notice(group, request, Some(&target), &groups);
        }
        self.quiet.touch(group, &request, target.as_ref());
        target.handle(request).await
    }

    /// Answer a quiet-group notice ([`quiet`]): a quiet or wake notice for `target`'s group,
    /// or a node's alive notice.
    fn quiet_notice(
        &self,
        group: GroupId,
        request: RpcRequest,
        target: Option<&Arc<dyn RpcTarget>>,
        groups: &HashMap<GroupId, Arc<dyn RpcTarget>>,
    ) -> RpcResponse {
        match (request, target) {
            (RpcRequest::Alive(n), _) => self.quiet.alive_notice(n, groups),
            (RpcRequest::Quiet(n), Some(t)) => self.quiet.quiet_notice(group, n, t.as_ref()),
            (RpcRequest::Wake(n), Some(t)) => self.quiet.wake_notice(group, n, t.as_ref()),
            _ => RpcResponse::Error(format!("group {group} is not hosted here")),
        }
    }

    /// Let idle groups stop heartbeating ([`quiet`]): only once every node of the cluster
    /// decodes the quiet-group notices (the node turns it on with its cluster version).
    pub fn set_quiet(&self, on: bool) {
        self.quiet.set_enabled(on);
    }

    /// Let a leader that is removed from its group hand leadership to the most caught-up
    /// voter, rather than leave the group to an election timeout: only once every node of
    /// the cluster decodes [`RpcRequest::TransferLeader`] (the node turns it on with its
    /// cluster version).
    pub fn set_transfer_leader(&self, on: bool) {
        self.batcher
            .transfer
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Wait at most `limit` for the answer to a piece of a snapshot this node sends.
    #[cfg(feature = "testing")]
    pub fn limit_snapshot_answers(&self, limit: Duration) {
        *(self.batcher.answer_limit.lock()).unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(limit);
    }

    /// This node is about to stop: from here on it stands for no election and takes no lead. Two
    /// exceptions: a group it is founding ([`Group::initialize`]), and one whose core starts again
    /// while its stored vote names this node leader.
    pub fn take_no_lead(&self) {
        let stopping = &self.batcher.stopping;
        stopping.store(true, std::sync::atomic::Ordering::Relaxed);
        let groups = self
            .groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for group in groups.values() {
            group.set_elect(false);
        }
    }

    /// The groups quiet here: as their leader, and as a follower.
    #[must_use]
    pub fn quiet_counts(&self) -> (usize, usize) {
        self.quiet.counts()
    }

    /// The term in which this node leads `group`, if it does (its metrics; no round).
    #[must_use]
    pub fn lead_term(&self, group: GroupId) -> Option<u64> {
        let target = self
            .groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&group)
            .cloned()?;
        let view = target.quiet_view(false);
        view.is_leader.then_some(view.term)
    }

    /// Whether `group` is quiet here, as leader or follower.
    #[must_use]
    pub fn is_quiet(&self, group: GroupId) -> bool {
        self.quiet.is_quiet(group)
    }
}

/// Every `every` (`Config::heartbeat_ms`), send every hosted group's
/// heartbeats at once, so those to one peer join one batch
/// ([`network::Batcher`]). Ends with the engine.
async fn heartbeat_ticker(
    groups: Weak<RwLock<HashMap<GroupId, Arc<dyn RpcTarget>>>>,
    pacing: Arc<network::HeartbeatPacing>,
    quiet: Arc<quiet::Quiet>,
    transport: Arc<dyn Transport>,
    every: Duration,
    election_timeout: Duration,
) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let _at = tick.tick().await;
        let Some(groups) = groups.upgrade() else {
            return;
        };
        let targets: HashMap<GroupId, Arc<dyn RpcTarget>> = groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        drop(groups);
        let quieting = quiet.enabled();
        // Only a leader sends heartbeats (a follower's core ignores the trigger), and a
        // quiet group none ([`quiet`]).
        let ticked: HashMap<_, _> = targets
            .iter()
            .filter(|(id, t)| {
                if quieting {
                    quiet.on_tick(**id, t.as_ref(), &transport) != quiet::Decision::Skip
                } else {
                    t.leads()
                }
            })
            .collect();
        // The batcher coalesces the heartbeats these ticks trigger (`network::HeartbeatPacing`);
        // any other empty append is sent at once.
        pacing.begin_burst(every, ticked.keys().map(|id| **id).collect());
        for t in ticked.values() {
            t.tick().await;
        }
        quiet.after_tick(&transport, election_timeout, &targets);
    }
}

/// On the leader: whether `follower` answered a heartbeat `within` this time.
fn answers_heartbeats(m: &types::Metrics, follower: NodeId, within: Duration) -> bool {
    let last = || m.heartbeat.as_ref()?.get(&follower)?.as_ref();
    last().is_some_and(|last| last.elapsed() < within)
}

/// On the leader, `node`: how far each follower that still answers has the log.
fn entries_needed(
    m: &types::Metrics,
    node: NodeId,
    within: Duration,
    most: u64,
) -> impl Iterator<Item = cut::Hold> + '_ {
    let followers = m.replication.iter().flatten();
    followers
        .filter(move |(id, _)| **id != node && answers_heartbeats(m, **id, within))
        .filter_map(move |(_, matched)| {
            Some(cut::Hold {
                after: matched.as_ref()?.index,
                fixed: false,
                most,
                reason: cut::Reason::Follower,
            })
        })
}

/// What the snapshot cadence counts from: the record's index `at`, or openraft's where that is
/// older. Just after a start openraft has not reported one yet.
fn cadence_from(at: u64, known: Option<u64>) -> u64 {
    known.map_or(at, |k| at.min(k))
}

/// Whether a group that has applied up to `applied`, whose last snapshot
/// covered `snapshot_at` and whose state then took `bytes`, should snapshot
/// now: the base cadence `every` widened in proportion to the state's size over
/// `scale` (`clamp(bytes / scale, 1, MAX_SNAPSHOT_SCALE)` intervals). `bytes`
/// and `snapshot_at` are 0 before the first snapshot, so the first lands at the
/// base cadence, exactly where `LogsSinceLast(every)` would put it.
fn snapshot_due(applied: u64, snapshot_at: u64, bytes: u64, every: u64, scale: u64) -> bool {
    let units = (bytes / scale.max(1)).clamp(1, MAX_SNAPSHOT_SCALE);
    applied.saturating_sub(snapshot_at) >= every.saturating_mul(units)
}

/// How often the size-aware snapshot supervisor checks each group. A snapshot
/// is a coarse event (the base cadence is [`Config::snapshot_every`] applied
/// entries), so a check a second is plenty and stays off the write path.
const SNAPSHOT_CHECK_EVERY: Duration = Duration::from_secs(1);
const CHECKS_AT_ONCE: usize = 8; // groups

/// Every [`SNAPSHOT_CHECK_EVERY`], have each group keep its snapshot file only where it is led
/// ([`RpcTarget::follow_leader`]) and, under a size-aware cadence
/// ([`Config::snapshot_scale_bytes`]; openraft's own policy is then `Never`), build a snapshot if
/// it has applied enough entries here past its last one for the state's size and their log is long
/// ([`RpcTarget::snapshot_if_due`]); then have it cut its log if that outgrew its budget
/// ([`RpcTarget::cut_log`]). What is kept for backups has limits of the node's, on the disk of
/// `dir`. Spawned once; ends when the engine drops.
async fn snapshot_supervisor(
    groups: Weak<RwLock<HashMap<GroupId, Arc<dyn RpcTarget>>>>,
    every: u64,
    scale: Option<u64>,
    budget: LogBudget,
    backup_holds: Arc<BackupHolds>,
    dir: PathBuf,
) {
    let mut tick = tokio::time::interval(SNAPSHOT_CHECK_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let _at = tick.tick().await;
        let Some(groups) = groups.upgrade() else {
            return;
        };
        let targets: Vec<_> = groups
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        drop(groups);
        let mut disk = None;
        if backup_holds.needs_disk() {
            let dir = dir.clone();
            let asked = tokio::task::spawn_blocking(move || Space::for_holds(&dir)).await;
            disk = asked.ok().flatten();
        }
        backup_holds.check_disk(disk);
        // A few at once: a group whose file is slow to go holds up few others, and a change of
        // many leaders leaves the blocking pool to applies.
        let checks = futures_util::stream::iter(targets);
        let check = |t: Arc<dyn RpcTarget>| async move {
            t.follow_leader().await;
            if let Some(scale) = scale {
                t.snapshot_if_due(every, scale, budget).await;
            }
            t.cut_log(budget).await;
        };
        checks.for_each_concurrent(CHECKS_AT_ONCE, check).await;
        backup_holds.limit_on(disk);
    }
}

#[cfg(test)]
mod members {
    use super::*;

    #[test]
    fn a_node_is_a_member_until_the_membership_without_it_commits() {
        let of = |voters: &[NodeId], learners: &[NodeId]| {
            let nodes: BTreeMap<_, _> = (voters.iter().chain(learners))
                .map(|id| (*id, BasicNode::default()))
                .collect();
            let voters = vec![voters.iter().copied().collect::<BTreeSet<_>>()];
            let members = openraft::Membership::new(voters, nodes).unwrap();
            types::StoredMembership::new(None, members)
        };
        let (old, new) = (of(&[1, 2], &[3]), of(&[2], &[4]));
        let between = [(1, false), (2, true), (3, false), (4, false)];
        assert_eq!(members_of(&old, &new), BTreeMap::from(between));
        assert_eq!(
            members_of(&new, &new),
            BTreeMap::from([(2, true), (4, false)])
        );
    }
}

#[cfg(test)]
mod heartbeat_ticks {
    use super::*;

    /// A group this node leads: which burst it is in as each tick is decided, and as it is sent.
    struct Led {
        pacing: Arc<network::HeartbeatPacing>,
        bursts: std::sync::Mutex<Vec<Option<u64>>>,
    }

    impl Led {
        const ID: GroupId = 7;

        fn note(&self) {
            let burst = self.pacing.burst(Self::ID);
            self.bursts.lock().unwrap().push(burst);
        }
    }

    impl RpcTarget for Led {
        fn leads(&self) -> bool {
            self.note();
            true
        }
        fn tick(&self) -> BoxFuture<()> {
            self.note();
            Box::pin(async {})
        }
        fn handle(&self, _: RpcRequest) -> BoxFuture<RpcResponse> {
            unreachable!()
        }
        fn shutdown(&self) -> BoxFuture<()> {
            unreachable!()
        }
        fn drop_data(&self) -> eyre::Result<()> {
            unreachable!()
        }
        fn leave_data(&self) -> eyre::Result<()> {
            unreachable!()
        }
        fn votes(&self) -> bool {
            unreachable!()
        }
        fn snapshot_if_due(&self, _: u64, _: u64, _: LogBudget) -> BoxFuture<()> {
            unreachable!()
        }
        fn follow_leader(&self) -> BoxFuture<()> {
            unreachable!()
        }
        fn cut_log(&self, _: LogBudget) -> BoxFuture<()> {
            unreachable!()
        }
        fn quiet_view(&self, _: bool) -> quiet::View {
            unreachable!()
        }
        fn set_elect(&self, _: bool) {
            unreachable!()
        }
    }

    struct NoPeers;

    impl Transport for NoPeers {
        fn send(
            &self,
            _: NodeId,
            _: String,
            _: GroupId,
            _: RpcRequest,
        ) -> BoxFuture<Result<RpcResponse, String>> {
            Box::pin(async { Err("no peers".to_owned()) })
        }
    }

    /// A tick's burst opens once its groups are known: a confirm sent while the ticker decides
    /// is not in it, so it is not taken for the tick's heartbeat.
    #[tokio::test(start_paused = true)]
    async fn a_ticks_burst_opens_once_its_groups_are_decided() {
        let pacing = Arc::new(network::HeartbeatPacing::new());
        let led = Arc::new(Led {
            pacing: Arc::clone(&pacing),
            bursts: std::sync::Mutex::default(),
        });
        let target: Arc<dyn RpcTarget> = Arc::clone(&led) as _;
        let groups = Arc::new(RwLock::new(HashMap::from([(Led::ID, target)])));
        let every = Duration::from_secs(60);
        let ticker = heartbeat_ticker(
            Arc::downgrade(&groups),
            pacing,
            Arc::new(quiet::Quiet::new(1)),
            Arc::new(NoPeers),
            every,
            every,
        );
        let _still_ticking = tokio::time::timeout(every * 3 / 2, ticker).await;
        // Decided, sent, decided, sent.
        let bursts = led.bursts.lock().unwrap().clone();
        assert_eq!(bursts, [None, Some(1), Some(1), Some(2)]);
    }
}

#[cfg(test)]
mod snapshot_cadence {
    use super::{
        cadence_from, snapshot_due, Config, DEFAULT_SNAPSHOT_SCALE_BYTES, MAX_SNAPSHOT_SCALE,
    };

    // A node that sets nothing snapshots in proportion to its state's size.
    #[test]
    fn the_default_cadence_is_size_aware() {
        assert_eq!(
            Config::default().snapshot_scale_bytes,
            Some(16 * 1024 * 1024)
        );
        // A 16 MiB state keeps the base cadence; 1 GiB reaches the cap.
        let (every, scale) = (1000, DEFAULT_SNAPSHOT_SCALE_BYTES);
        assert!(snapshot_due(1000, 0, scale, every, scale));
        assert!(!snapshot_due(63_999, 0, 1 << 30, every, scale));
        assert!(snapshot_due(64_000, 0, 1 << 30, every, scale));
    }

    #[test]
    fn a_start_makes_no_snapshot_due_before_openraft_reports_its_own() {
        assert_eq!(cadence_from(500, None), 500);
        assert_eq!(cadence_from(500, Some(480)), 480);
    }

    // Before the first snapshot (bytes and snapshot_at both 0) the cadence is
    // exactly the base one, where `LogsSinceLast(every)` would put it.
    #[test]
    fn the_first_snapshot_lands_at_the_base_cadence() {
        assert!(!snapshot_due(19, 0, 0, 20, 4096));
        assert!(snapshot_due(20, 0, 0, 20, 4096));
    }

    // A state within one scale unit keeps the base cadence.
    #[test]
    fn a_small_state_keeps_the_base_cadence() {
        let (every, scale) = (20, 4096);
        // 3 KiB state, last snapshot at index 100: due again at 120, not before.
        assert!(!snapshot_due(119, 100, 3 * 1024, every, scale));
        assert!(snapshot_due(120, 100, 3 * 1024, every, scale));
    }

    // A k-unit state widens the interval to k times the base cadence.
    #[test]
    fn a_large_state_widens_the_interval_in_proportion() {
        let (every, scale) = (20, 4096);
        // 5 scale units of state: due every 5 * 20 = 100 entries, not every 20.
        let bytes = 5 * scale;
        assert!(
            !snapshot_due(199, 100, bytes, every, scale),
            "would be premature"
        );
        assert!(snapshot_due(200, 100, bytes, every, scale));
    }

    // However large the state, the interval never exceeds the cap, so the log
    // between snapshots (and a catch-up's replay) stays bounded.
    #[test]
    fn the_interval_is_capped() {
        let (every, scale) = (20, 4096);
        // 1000 scale units would be 1000x without the cap; it stays at MAX.
        let bytes = 1000 * scale;
        let cap = every * MAX_SNAPSHOT_SCALE;
        assert!(!snapshot_due(cap - 1, 0, bytes, every, scale));
        assert!(snapshot_due(cap, 0, bytes, every, scale));
    }

    // A zero scale never divides by zero: it is treated as one byte per unit,
    // so any non-trivial state is capped at the widest interval, not a panic.
    #[test]
    fn a_zero_scale_does_not_panic() {
        assert!(!snapshot_due(20, 0, 999, 20, 0));
        assert!(snapshot_due(20 * MAX_SNAPSHOT_SCALE, 0, 999, 20, 0));
    }
}

#[cfg(test)]
mod ahead_rows {
    use std::collections::BTreeMap;

    use super::Ahead;

    fn rows(pairs: &[(&str, Option<&str>)]) -> BTreeMap<Vec<u8>, Option<Vec<u8>>> {
        pairs
            .iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v.map(|v| v.as_bytes().to_vec())))
            .collect()
    }

    fn row(ahead: &Ahead, key: &str) -> Option<Option<String>> {
        ahead
            .rows
            .get(key.as_bytes())
            .map(|v| v.as_ref().map(|v| String::from_utf8(v.clone()).unwrap()))
    }

    /// An applied entry's rows leave the overlay, but a key a later entry in flight wrote
    /// again keeps that entry's row: the database does not hold it yet.
    #[test]
    fn a_key_a_later_entry_in_flight_rewrote_outlives_the_earlier_ones_apply() {
        let mut ahead = Ahead::default();
        ahead.add(1, rows(&[("a", Some("1")), ("b", Some("1"))]));
        ahead.add(2, rows(&[("a", Some("2")), ("c", None)]));
        ahead.applied(1);
        assert_eq!(row(&ahead, "a"), Some(Some("2".into())));
        assert_eq!(row(&ahead, "b"), None, "applied: read from the database");
        assert_eq!(
            row(&ahead, "c"),
            Some(None),
            "a delete in flight stays a delete"
        );
        ahead.applied(2);
        assert!(ahead.rows.is_empty() && ahead.writer.is_empty() && ahead.entries.is_empty());
    }

    /// A view taken before an entry is added or applied keeps reading what it read.
    #[test]
    fn a_view_taken_earlier_is_unchanged_by_later_adds_and_applies() {
        let mut ahead = Ahead::default();
        ahead.add(1, rows(&[("a", Some("1"))]));
        let view = ahead.rows.clone();
        ahead.add(2, rows(&[("a", Some("2"))]));
        ahead.applied(2);
        assert_eq!(view.get(b"a".as_slice()), Some(&Some(b"1".to_vec())));
        assert!(ahead.rows.is_empty());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod lease_clock_tests {
    use std::io;
    use std::process::{Command, Output};

    use super::{lease_clock, Duration};

    const BEFORE: &str = "LEASE_CLOCK_BEFORE_SECS";
    const NAME: &str = "lease_clock_tests::the_lease_clock_counts_suspended_time";
    const SUSPENDED: u64 = 1_000_000;

    /// `args` run in a time namespace, which moves only the clocks that count suspended time.
    fn with_time_added(args: &[&str]) -> io::Result<Output> {
        Command::new("sudo")
            .args(["-n", "unshare", "--time", "--fork", "--boottime"])
            .arg(SUSPENDED.to_string())
            .args(args)
            .output()
    }

    #[test]
    fn the_lease_clock_counts_suspended_time() {
        let now = lease_clock().unwrap();
        if let Ok(before) = std::env::var(BEFORE) {
            let before = Duration::from_secs(before.parse().unwrap());
            assert!(now >= before + Duration::from_secs(SUSPENDED), "{now:?}");
            return;
        }
        let allowed = with_time_added(&["true"]);
        if !allowed.as_ref().is_ok_and(|a| a.status.success()) {
            assert!(std::env::var_os("CI").is_none(), "{allowed:?}");
            eprintln!("SKIPPED: this machine allows no time namespace: {allowed:?}");
            return;
        }
        let before = format!("{BEFORE}={}", now.as_secs());
        let this = std::env::current_exe().unwrap();
        let run = with_time_added(&["env", &before, this.to_str().unwrap(), "--exact", NAME]);
        let run = run.unwrap();
        let one_passed = String::from_utf8_lossy(&run.stdout).contains("1 passed");
        assert!(run.status.success() && one_passed, "{run:?}");
    }
}

#[cfg(test)]
mod unsynced_groups {
    use super::Unsynced;

    /// A group's sync before its start holds up no other group, and ends only the mark it began
    /// with: one made while it ran, or a sync that failed, leaves the group marked.
    #[test]
    fn a_group_stays_marked_until_a_sync_that_began_after_its_mark() {
        let unsynced = Unsynced::default();
        let marked = || unsynced.marks().contains_key(&1);
        unsynced.settle(1, || panic!("not marked")).unwrap();
        unsynced.mark(1);
        let failed = unsynced.settle(1, || Err(eyre::eyre!("the disk does not sync")));
        assert!(failed.is_err() && marked());
        let marked_again = || {
            assert!(unsynced.0.try_lock().is_ok(), "other groups wait");
            unsynced.mark(1);
            Ok(())
        };
        unsynced.settle(1, marked_again).unwrap();
        assert!(marked());
        unsynced.settle(1, || Ok(())).unwrap();
        assert!(!marked());
    }
}
