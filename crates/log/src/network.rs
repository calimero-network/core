//! Raft RPCs between nodes, over a pluggable [`Transport`].

#![allow(
    clippy::result_large_err,
    reason = "openraft's trait signatures fix these error types"
)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use openraft::error::{
    NetworkError, RPCError, ReplicationClosed, StreamingError, Timeout, Unreachable,
};
use openraft::network::{RPCOption, RPCTypes, RaftNetworkFactory};
use openraft::raft::{
    AppendEntriesRequest, AppendResult, SnapshotResponse, StreamAppendError, TransferLeaderRequest,
    TransferLeaderResponse, VoteRequest, VoteResponse,
};
use openraft::{AnyError, BasicNode, EntryPayload, OptionalSend, RaftNetworkV2};
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};

use crate::machine::{Pending, Snapshot, SnapshotData, SnapshotFile};
use crate::types::{Bytes, Entry, GroupId, LogId, NodeId, SnapshotMeta, TypeConfig, Vote};

/// A Raft RPC addressed to one group on one node.
#[derive(Debug, Serialize, Deserialize)]
pub enum RpcRequest {
    Append(AppendEntriesRequest<TypeConfig>),
    Vote(VoteRequest<TypeConfig>),
    Snapshot(SnapshotChunk),
    /// A leader's notice that the group is idle ([`crate::quiet`]); sent only while the
    /// engine's quieting is on (`Engine::set_quiet`).
    Quiet(crate::quiet::QuietNotice),
    /// A leader's notice that a quiet group is quiet no longer.
    Wake(crate::quiet::WakeNotice),
    /// A node's notice that it lives, about no group ([`crate::quiet::ALIVE_GROUP`]).
    Alive(crate::quiet::AliveNotice),
    /// A leader that is leaving the group hands leadership on: the named voter starts an
    /// election at once, and every other voter lets go of the leader's lease so it can vote.
    /// Sent only while the engine's transfer is on (`Engine::set_transfer_leader`).
    TransferLeader(TransferLeaderRequest<TypeConfig>),
}

/// One piece of a snapshot file the leader sends a follower whose log it no longer holds:
/// the file goes in [`crate::SNAPSHOT_CHUNK_BYTES`] pieces, in order, and the follower
/// installs it whole once the last (`done`) arrives.
#[derive(Debug, Serialize, Deserialize)]
pub struct SnapshotChunk {
    /// The leader's vote.
    pub vote: Vote,
    pub meta: SnapshotMeta,
    /// The id the file's frames are sealed under.
    pub id: String,
    /// Where `data` starts in the file.
    pub offset: u64,
    pub data: Bytes,
    /// The file's last piece.
    pub done: bool,
}

impl RpcRequest {
    /// Whether the newest membership this append carries leaves its sender out. An older one also
    /// does when the sender joined after it.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn removes_sender(&self) -> bool {
        let (Self::Append(r), Some(sender)) = (self, self.sender()) else {
            return false;
        };
        let newest = r.entries.iter().rev().find_map(|e| match &e.payload {
            openraft::EntryPayload::Membership(m) => Some(m),
            _ => None,
        });
        newest.is_some_and(|m| m.get_node(&sender).is_none())
    }

    /// Whether this append carries a membership with one set of voters, as the last entry of a
    /// voter change does, that is new to a node whose log ends at `last`.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn settles_voters(&self, last: Option<u64>) -> bool {
        let Self::Append(r) = self else {
            return false;
        };
        let mut new = r.entries.iter().filter(|e| Some(e.log_id.index) > last);
        new.any(|e| match &e.payload {
            openraft::EntryPayload::Membership(m) => m.get_joint_config().len() == 1,
            _ => false,
        })
    }

    /// Whether each entry an append carries is blank or, as its sender says, committed: a voter
    /// that takes it is asked to confirm no call and no voter change.
    #[must_use]
    pub fn asks_for_no_change(&self) -> bool {
        let Self::Append(r) = self else {
            return true;
        };
        let committed = |index| (r.leader_commit.as_ref()).is_some_and(|c| index <= c.index);
        (r.entries.iter()).all(|e| {
            matches!(e.payload, openraft::EntryPayload::Blank) || committed(e.log_id.index)
        })
    }

    /// What Raft answers an append whose vote is less than `own`, this node's: `own`.
    #[must_use]
    pub fn outdated_append(&self, own: Vote) -> Option<RpcResponse> {
        let Self::Append(r) = self else {
            return None;
        };
        (r.vote < own).then_some(RpcResponse::Append(Err(StreamAppendError::HigherVote(own))))
    }

    /// The node the request says it comes from: the leader of an append or a
    /// snapshot, the candidate of a vote. openraft takes it on trust; a node
    /// that knows who is calling checks it against that (and against the
    /// group's members) before handing the request to the engine.
    #[must_use]
    pub fn sender(&self) -> Option<NodeId> {
        let vote = match self {
            Self::Append(r) => &r.vote,
            Self::Vote(r) => &r.vote,
            Self::Snapshot(r) => &r.vote,
            Self::Quiet(n) => return Some(n.leader),
            Self::Wake(n) => return Some(n.leader),
            Self::Alive(n) => return Some(n.from),
            Self::TransferLeader(r) => r.from_leader(),
        };
        Some(vote.leader_id.node_id)
    }

    /// One of the quiet-group notices ([`crate::quiet`]), which an engine answers itself
    /// rather than handing to the group's Raft core.
    #[must_use]
    pub const fn is_quiet_notice(&self) -> bool {
        matches!(self, Self::Quiet(_) | Self::Wake(_) | Self::Alive(_))
    }
}

/// The answer to an [`RpcRequest`].
#[derive(Debug, Serialize, Deserialize)]
pub enum RpcResponse {
    /// The last log id the follower took, or why it refused the append.
    Append(Result<Option<LogId>, StreamAppendError<TypeConfig>>),
    Vote(VoteResponse<TypeConfig>),
    /// The follower's vote after a snapshot piece (the leader's own once installed); a higher
    /// one stops the sending.
    Snapshot(SnapshotResponse<TypeConfig>),
    /// The answer to a quiet or wake notice: whether the follower took it.
    Quiet(bool),
    /// The answer to an alive notice: when the answering node started.
    Alive {
        started: u64,
    },
    /// Whether the target took a transfer of leadership; `Ok` says only that it queued it.
    TransferLeader(TransferLeaderResponse<TypeConfig>),
    /// The target refused or failed; the text is for logs only.
    Error(String),
}

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Carries RPCs between nodes. The node supplies one: in-process for tests,
/// an attested channel in production.
pub trait Transport: Send + Sync + 'static {
    /// Send `request` for `group` to node `target`, reachable at `addr`.
    /// `Err` means the target could not be reached.
    fn send(
        &self,
        target: NodeId,
        addr: String,
        group: GroupId,
        request: RpcRequest,
    ) -> BoxFuture<Result<RpcResponse, String>>;

    /// Send several groups' heartbeats to node `target` as one message
    /// ([`Batcher`]); the answers come back in order, one per item. `Err`
    /// means the target does not take batches, or answered another number of items:
    /// the batcher then sends each item on its own. A batch refused, or that
    /// did not arrive, is an `Err` for each item instead. By default each goes on its own already.
    fn send_batch(
        &self,
        target: NodeId,
        addr: String,
        items: Vec<(GroupId, RpcRequest)>,
    ) -> BoxFuture<Result<Vec<Result<RpcResponse, String>>, String>> {
        let sends: Vec<_> = items
            .into_iter()
            .map(|(group, request)| self.send(target, addr.clone(), group, request))
            .collect();
        Box::pin(async move { Ok(join_all(sends).await) })
    }
}

/// Run every future at once; their outputs in order (a task that panicked
/// answers `Err`).
pub(crate) async fn join_all<T: Send + 'static>(
    futures: Vec<BoxFuture<Result<T, String>>>,
) -> Vec<Result<T, String>> {
    let tasks: Vec<_> = futures.into_iter().map(tokio::spawn).collect();
    let mut out = Vec::with_capacity(tasks.len());
    for task in tasks {
        out.push(task.await.unwrap_or_else(|e| Err(e.to_string())));
    }
    out
}

/// The most heartbeats one batch carries; a fuller queue goes out at once
/// and the rest in the next batch. 1,024 empty appends are about 300 KiB of
/// JSON, well inside a peer request.
pub const MAX_HEARTBEATS_PER_BATCH: usize = 1024;

/// How long the first heartbeat for a peer waits for the others of the same
/// tick before their batch goes out; only a group's tick heartbeat waits, never a
/// read-index confirm ([`HeartbeatPacing`]). openraft gives
/// a heartbeat one `heartbeat_ms` (200 ms by default) to be answered, so this
/// stays a small part of it.
pub const HEARTBEAT_BATCH_WINDOW: Duration = Duration::from_millis(5);

/// The longest an append waits to be answered, and so the longest it holds a stopped group's store.
pub const MAX_APPEND_TIME: Duration = Duration::from_millis(6500);
const APPEND_BYTES_PER_MICRO: u64 = 2; // 2 MB/s of commands, about 2.7 MB/s on the wire as base64
const MAX_APPEND_DOUBLINGS: u32 = 4; // a small append to a silent peer stays open 3.7 s at most
const MAX_APPEND_STEPS: u32 = MAX_APPEND_DOUBLINGS + 8; // one entry is left of openraft's 300
const SMALL_APPEND_BYTES: usize = 64 * 1024; // entries up to this stay together while the time grows
/// The most command bytes all groups' appends to one peer hold open. A peer keeps every node's
/// requests in one budget, and refuses heartbeats too once it is full.
pub const MAX_OPEN_APPEND_BYTES: usize = 8 * 1024 * 1024;
/// The same for appends of 64 KiB or less, so that a small write does not wait behind large ones.
pub const MAX_OPEN_SMALL_APPEND_BYTES: usize = 2 * 1024 * 1024;
const FREE_APPEND_BYTES: usize = 4 * 1024; // an append that takes this or less never waits
const MAX_SMALL_ROOM_DOUBLINGS: u32 = 2; // eight of 64 KiB stay open to a peer back from a long silence

type Waiter = oneshot::Sender<Result<RpcResponse, String>>;
/// By peer, and whether it is the room of the small appends.
type Rooms = HashMap<(NodeId, bool), Arc<Semaphore>>;
type Queued = (GroupId, AppendEntriesRequest<TypeConfig>, Waiter);

/// The ticker's bursts: at each firing the engine's ticker decides which groups to tick, then
/// opens one for them ([`Self::begin_burst`]), which lasts until the next. Within it, such a
/// group's first empty append to a peer is the heartbeat the tick triggered, and waits up to
/// [`HEARTBEAT_BATCH_WINDOW`] to travel with the others to that peer; any later one from the
/// same group in the same burst, any from a group not ticked (a quiet one) and any outside a
/// burst is a read-index confirm that a read or a write waits for
/// ([the write path](https://calimero-network.github.io/core/protocol/write-path/)), or a
/// commit notice, and goes at once, never held for a batch (`Batcher::heartbeat`).
///
/// The burst runs the whole interval, not a grace after the tick: a trigger only queues a
/// group's heartbeat, and its core sends it on its own task, so with thousands of groups
/// they reach the batcher tens of milliseconds after the tick. A grace of 10 ms from the
/// tick ended mid-burst and every heartbeat after it went alone (5,000 idle groups: 3,577
/// messages a tick to one peer, now 15). Regressions:
/// `a_groups_first_heartbeat_in_a_burst_waits_and_its_next_goes_at_once` and the
/// `heartbeats` bench.
pub struct HeartbeatPacing {
    epoch: Instant,
    burst: Mutex<Burst>,
}

/// The last burst opened: its number, when it ends, and the groups ticked in it.
#[derive(Default)]
struct Burst {
    number: u64,
    until_ms: u64,
    ticked: HashSet<GroupId>,
}

impl HeartbeatPacing {
    #[must_use]
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            burst: Mutex::default(),
        }
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// Called by the ticker once it has decided on every group, before it ticks any of `ticked`:
    /// a burst of `length` (the heartbeat interval) begins for those groups.
    pub fn begin_burst(&self, length: Duration, ticked: HashSet<GroupId>) {
        self.begin_burst_at(self.now_ms(), length, ticked);
    }

    fn begin_burst_at(&self, now_ms: u64, length: Duration, ticked: HashSet<GroupId>) {
        let length = u64::try_from(length.as_millis()).unwrap_or(u64::MAX);
        let mut burst = self.burst.lock().unwrap_or_else(PoisonError::into_inner);
        *burst = Burst {
            number: burst.number + 1,
            until_ms: now_ms.saturating_add(length),
            ticked,
        };
    }

    /// The burst running now, if one is and `group` is ticked in it.
    #[must_use]
    pub fn burst(&self, group: GroupId) -> Option<u64> {
        self.burst_at(self.now_ms(), group)
    }

    fn burst_at(&self, now_ms: u64, group: GroupId) -> Option<u64> {
        let burst = self.burst.lock().unwrap_or_else(PoisonError::into_inner);
        (now_ms < burst.until_ms && burst.ticked.contains(&group)).then_some(burst.number)
    }
}

impl Default for HeartbeatPacing {
    fn default() -> Self {
        Self::new()
    }
}

/// The heartbeats waiting for their batch, per peer, and which groups already sent one to
/// which peer in the burst running ([`HeartbeatPacing`]).
#[derive(Default)]
struct Queues {
    by_peer: HashMap<NodeId, Vec<Queued>>,
    burst: u64,
    sent: HashSet<(NodeId, GroupId)>,
}

impl Queues {
    /// Whether `group`'s empty append to `target` is the tick's heartbeat and waits for its
    /// batch: the first from that group to that peer in a burst. The set holds one burst.
    fn holds(&mut self, burst: Option<u64>, target: NodeId, group: GroupId) -> bool {
        let Some(burst) = burst else {
            return false;
        };
        if self.burst != burst {
            self.burst = burst;
            self.sent.clear();
        }
        self.sent.insert((target, group))
    }
}

/// One node's outbound heartbeats, gathered per peer: every group's empty
/// append to a peer within a tick's [`HEARTBEAT_BATCH_WINDOW`] travels in one
/// [`Transport::send_batch`]. Everything else goes on its own.
pub struct Batcher {
    pub(crate) transport: Arc<dyn Transport>,
    pacing: Arc<HeartbeatPacing>,
    queues: Mutex<Queues>,
    /// What the appends open to each peer leave of [`MAX_OPEN_APPEND_BYTES`] and of
    /// [`MAX_OPEN_SMALL_APPEND_BYTES`]; `None` once closed.
    room: Mutex<Option<Rooms>>,
    /// Whether a leader leaving a group sends [`RpcRequest::TransferLeader`]: only once every
    /// node decodes it (`Engine::set_transfer_leader`).
    pub(crate) transfer: AtomicBool,
    /// Whether this node is about to stop, and takes no lead (`Engine::take_no_lead`).
    pub(crate) stopping: AtomicBool,
    /// The snapshots being sent, by a number of their own: one that ends late may overlap the next.
    sending: Mutex<HashMap<u64, Transfer>>,
    transfers: AtomicU64,
    /// A test's own limit for the answer to a snapshot piece.
    #[cfg(feature = "testing")]
    pub(crate) answer_limit: Mutex<Option<Duration>>,
}

/// A snapshot being sent.
struct Transfer {
    group: GroupId,
    target: NodeId,
    /// What the snapshot is at: the target needs every entry after it next.
    index: u64,
    /// When the target last answered a piece.
    heard: Option<Instant>,
}

/// One entry of [`Batcher::sending`], for as long as it lives.
pub(crate) struct Sending<'a> {
    batcher: &'a Batcher,
    key: u64,
}

impl Sending<'_> {
    pub(crate) fn heard(&self) {
        if let Some(transfer) = self.batcher.lock_sending().get_mut(&self.key) {
            transfer.heard = Some(Instant::now());
        }
    }
}

impl Drop for Sending<'_> {
    fn drop(&mut self) {
        let _transfer = self.batcher.lock_sending().remove(&self.key);
    }
}

impl Batcher {
    pub(crate) fn new(transport: Arc<dyn Transport>, pacing: Arc<HeartbeatPacing>) -> Self {
        Self {
            transport,
            pacing,
            queues: Mutex::new(Queues::default()),
            room: Mutex::new(Some(Rooms::new())),
            transfer: AtomicBool::new(false),
            sending: Mutex::default(),
            transfers: AtomicU64::new(0),
            #[cfg(feature = "testing")]
            answer_limit: Mutex::default(),
            stopping: AtomicBool::new(false),
        }
    }

    /// Wait until an append of `bytes` fits beside the others open to `target`, first come,
    /// first served; it holds its room until the permit drops. After timeouts it takes more, so
    /// that fewer share a slow link.
    async fn turn(
        &self,
        target: NodeId,
        bytes: usize,
        steps: u32,
    ) -> Result<Option<OwnedSemaphorePermit>, RPCError<TypeConfig>> {
        let small = bytes <= SMALL_APPEND_BYTES;
        let (most, doublings) = if small {
            (MAX_OPEN_SMALL_APPEND_BYTES, MAX_SMALL_ROOM_DOUBLINGS)
        } else {
            (MAX_OPEN_APPEND_BYTES, MAX_APPEND_DOUBLINGS)
        };
        let takes = bytes << steps.min(doublings);
        if takes <= FREE_APPEND_BYTES {
            return Ok(None);
        }
        let room = {
            let mut room = self.room.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(peers) = room.as_mut() else {
                return Err(RPCError::Unreachable(unreachable(&"the engine stops")));
            };
            let new = || Arc::new(Semaphore::new(most));
            Arc::clone(peers.entry((target, small)).or_insert_with(new))
        };
        let taken = room.acquire_many_owned(takes.min(most) as u32);
        let permit = taken
            .await
            .map_err(|e| RPCError::Unreachable(unreachable(&e)))?;
        Ok(Some(permit))
    }

    /// End every wait for a turn: a waiting append would hold a stopped group's store.
    pub(crate) fn close(&self) {
        let mut room = self.room.lock().unwrap_or_else(PoisonError::into_inner);
        let peers = room.take().unwrap_or_default();
        peers.values().for_each(|room| room.close());
    }

    fn lock_sending(&self) -> MutexGuard<'_, HashMap<u64, Transfer>> {
        self.sending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn sending(&self, group: GroupId, target: NodeId, index: u64) -> Sending<'_> {
        let key = self.transfers.fetch_add(1, Ordering::Relaxed);
        let transfer = Transfer {
            group,
            target,
            index,
            heard: None,
        };
        let _none = self.lock_sending().insert(key, transfer);
        Sending { batcher: self, key }
    }

    /// The index of each snapshot of `group` being sent to a node that `answers`, or answered a
    /// piece `within` this time.
    pub(crate) fn indexes_sent(
        &self,
        group: GroupId,
        within: Duration,
        answers: impl Fn(NodeId) -> bool,
    ) -> Vec<u64> {
        let sending = self.lock_sending();
        let live = sending.values().filter(|t| {
            let heard = || t.heard.is_some_and(|at| at.elapsed() < within);
            t.group == group && (answers(t.target) || heard())
        });
        live.map(|t| t.index).collect()
    }

    /// Send one group's empty append to `target` and wait for its answer: the tick's
    /// heartbeat joins the peer's batch, any other goes at once ([`Queues::holds`]).
    async fn heartbeat(
        self: &Arc<Self>,
        target: NodeId,
        addr: String,
        group: GroupId,
        rpc: AppendEntriesRequest<TypeConfig>,
    ) -> Result<RpcResponse, String> {
        let (tx, rx) = oneshot::channel();
        let burst = self.pacing.burst(group);
        let queued = {
            let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
            if queues.holds(burst, target, group) {
                let queue = queues.by_peer.entry(target).or_default();
                queue.push((group, rpc, tx));
                let first = queue.len() == 1;
                let full = (queue.len() >= MAX_HEARTBEATS_PER_BATCH).then(|| std::mem::take(queue));
                Ok((first, full))
            } else {
                Err((group, rpc, tx))
            }
        };
        match queued {
            // A read-index confirm: alone, now.
            Err(item) => Arc::clone(self).send(target, addr, vec![item]).await,
            Ok((_, Some(items))) => {
                drop(tokio::spawn(Arc::clone(self).send(target, addr, items)));
            }
            Ok((true, None)) => {
                let this = Arc::clone(self);
                drop(tokio::spawn(async move {
                    tokio::time::sleep(HEARTBEAT_BATCH_WINDOW).await;
                    let items = this
                        .queues
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .by_peer
                        .get_mut(&target)
                        .map(std::mem::take)
                        .unwrap_or_default();
                    if !items.is_empty() {
                        this.send(target, addr, items).await;
                    }
                }));
            }
            Ok((false, None)) => {}
        }
        rx.await
            .unwrap_or_else(|_| Err("the heartbeat batch was dropped".to_owned()))
    }

    /// Send one batch and hand each group its answer. A batch the transport
    /// fails as a whole ([`Transport::send_batch`]) or answers with the wrong
    /// number of answers is sent again item by item, so every group gets its
    /// own answer or its own error, as without batching.
    async fn send(self: Arc<Self>, target: NodeId, addr: String, items: Vec<Queued>) {
        let requests = items
            .iter()
            .map(|(g, r, _)| (*g, RpcRequest::Append(r.clone())))
            .collect();
        let answers = match self
            .transport
            .send_batch(target, addr.clone(), requests)
            .await
        {
            Ok(answers) if answers.len() == items.len() => answers,
            other => {
                let why = other.map_or_else(|e| e, |a| format!("{} answers", a.len()));
                tracing::debug!(target, items = items.len(), %why, "heartbeat batch not answered; sending each");
                let sends = items
                    .iter()
                    .map(|(g, r, _)| {
                        self.transport
                            .send(target, addr.clone(), *g, RpcRequest::Append(r.clone()))
                    })
                    .collect();
                join_all(sends).await
            }
        };
        for ((_, _, waiter), answer) in items.into_iter().zip(answers) {
            let _gone = waiter.send(answer);
        }
    }
}

/// openraft network factory for one group.
pub struct Network {
    pub(crate) node: NodeId,
    pub(crate) group: GroupId,
    pub(crate) batcher: Arc<Batcher>,
    pub(crate) sent: SnapshotsSent,
}

/// How many bytes of the group's snapshot each peer has taken of the send it is on.
pub(crate) type SnapshotsSent = Arc<Mutex<BTreeMap<NodeId, u64>>>;

/// One group's RPCs to one peer. Each RPC is given the time openraft names for it
/// (`RPCOption::hard_ttl`: one heartbeat interval for an append, `install_snapshot_timeout`
/// for each piece of a snapshot), as openraft 0.9 gave them itself, and an append with
/// entries more by their size. After a timeout an append has half the entries (`shortened`)
/// and twice that time, and an answer takes one such step back; a vote is timed by openraft's
/// core.
pub struct Connection {
    node: NodeId,
    group: GroupId,
    target: NodeId,
    addr: String,
    batcher: Arc<Batcher>,
    sent: SnapshotsSent,
    /// Steps down to a shorter append with more time; openraft keeps the connection over retries.
    steps: u32,
}

impl RaftNetworkFactory<TypeConfig> for Network {
    type Network = Connection;

    async fn new_client(&mut self, target: NodeId, node: &BasicNode) -> Self::Network {
        Connection {
            node: self.node,
            group: self.group,
            target,
            addr: node.addr.clone(),
            batcher: Arc::clone(&self.batcher),
            sent: Arc::clone(&self.sent),
            steps: 0,
        }
    }
}

impl Connection {
    async fn call(&self, request: RpcRequest) -> Result<RpcResponse, RPCError<TypeConfig>> {
        answered(
            self.batcher
                .transport
                .send(self.target, self.addr.clone(), self.group, request)
                .await,
        )
    }

    /// `rpc`, or a timeout once `ttl` has passed.
    async fn within<T>(
        &self,
        action: RPCTypes,
        ttl: Duration,
        rpc: impl Future<Output = Result<T, RPCError<TypeConfig>>>,
    ) -> Result<T, RPCError<TypeConfig>> {
        tokio::time::timeout(ttl, rpc).await.unwrap_or_else(|_| {
            Err(RPCError::Timeout(Timeout {
                action,
                id: self.node,
                target: self.target,
                timeout: ttl,
            }))
        })
    }

    /// Send the snapshot file in [`crate::SNAPSHOT_CHUNK_BYTES`] pieces, each answered before
    /// the next goes; the follower installs it on the last, and answers that one once it has.
    async fn send_snapshot(
        &self,
        vote: Vote,
        meta: SnapshotMeta,
        SnapshotFile { id, path }: SnapshotFile,
        ttl: Duration,
        sending: &Sending<'_>,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        let mut offset = 0_u64;
        loop {
            // A read of the disk: on the blocking pool.
            let at = path.clone();
            let (data, len) = tokio::task::spawn_blocking(move || read_piece(&at, offset))
                .await
                .map_err(|e| unreachable(&e))?
                .map_err(|e| NetworkError::new(&AnyError::error(e)))?;
            let done = offset + data.len() as u64 >= len;
            let piece = data.len() as u64;
            let piece_rpc = self.call(RpcRequest::Snapshot(SnapshotChunk {
                vote,
                meta: meta.clone(),
                id: id.clone(),
                offset,
                data: Bytes(data),
                done,
            }));
            let answer = self.within(RPCTypes::InstallSnapshot, ttl, piece_rpc).await;
            if done && matches!(answer, Err(RPCError::Timeout(_))) {
                drop(path); // or the file would stay on the disk for as long as the install takes
                return self.wait_installed(vote, meta.last_log_id, ttl).await;
            }
            let answer = answer.map_err(streaming)?;
            sending.heard();
            let RpcResponse::Snapshot(r) = answer else {
                return Err(StreamingError::Network(NetworkError::new(
                    &AnyError::error("unexpected RPC response"),
                )));
            };
            // A follower with a greater vote refuses the rest: openraft learns of it.
            if done || r.vote != vote {
                return Ok(r);
            }
            offset += piece;
            let _was = (self.sent.lock())
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(self.target, offset);
        }
    }
}

impl Connection {
    /// Wait for the follower to install the snapshot through `last`, all of which was sent. It
    /// answers an append that follows `last` only once it has: asked every `ttl`, for as long as
    /// openraft wants the transfer. One that lacks the entry gets the snapshot again, and one with
    /// a greater vote answers that to its first piece.
    async fn wait_installed(
        &self,
        vote: Vote,
        last: Option<LogId>,
        ttl: Duration,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        loop {
            let ask = self.call(RpcRequest::Append(AppendEntriesRequest {
                vote,
                prev_log_id: last,
                entries: Vec::new(),
                leader_commit: None,
            }));
            match self.within(RPCTypes::AppendEntries, ttl, ask).await {
                Err(RPCError::Timeout(_)) => {} // still installing, or silent
                Ok(RpcResponse::Append(Ok(_))) => return Ok(SnapshotResponse { vote }),
                Ok(_) => {
                    let why = "the follower lacks the snapshot";
                    return Err(NetworkError::new(&AnyError::error(why)).into());
                }
                Err(e) => return Err(streaming(e)),
            }
        }
    }

    /// The follower needs a snapshot this node has no file of. Once the follower answers (one
    /// that is down costs no seal), have the file sealed and answer a timeout: openraft then
    /// reads the snapshot again at once, and gets the file.
    async fn seal_first(
        &self,
        vote: Vote,
        pending: Pending,
        ttl: Duration,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        if pending.waits_to_retry() {
            let why = "the last seal failed just now";
            return Err(StreamingError::Unreachable(unreachable(&why)));
        }
        // A heartbeat, the one question every release answers.
        let ask = self.call(RpcRequest::Append(AppendEntriesRequest {
            vote,
            prev_log_id: None,
            entries: Vec::new(),
            leader_commit: None,
        }));
        let answer = self
            .within(RPCTypes::AppendEntries, ttl, ask)
            .await
            .map_err(streaming)?;
        if let RpcResponse::Append(Err(StreamAppendError::HigherVote(vote))) = answer {
            return Ok(SnapshotResponse { vote });
        }
        if let Err(e) = pending.seal().await {
            tracing::warn!(
                group = self.group,
                "no snapshot was sealed for a follower; tried again"
            );
            tracing::debug!(group = self.group, error = %e, "why no snapshot was sealed");
            return Err(StreamingError::Unreachable(unreachable(&e)));
        }
        Err(StreamingError::Timeout(Timeout {
            action: RPCTypes::InstallSnapshot,
            id: self.node,
            target: self.target,
            timeout: ttl,
        }))
    }
}

#[cfg(all(test, feature = "testing"))]
impl Connection {
    /// Group 1's connection from node 1 to node 2 over `transport`.
    pub(crate) fn to(transport: Arc<dyn Transport>) -> Self {
        Self {
            node: 1,
            group: 1,
            target: 2,
            addr: String::new(),
            batcher: Arc::new(Batcher::new(transport, Arc::default())),
            sent: SnapshotsSent::default(),
            steps: 0,
        }
    }
}

/// The piece of the file at `path` that starts at `offset`, and the file's length.
fn read_piece(path: &std::path::Path, offset: u64) -> std::io::Result<(Vec<u8>, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let _at = file.seek(SeekFrom::Start(offset))?;
    let mut data = Vec::new();
    let _read = file
        .take(crate::SNAPSHOT_CHUNK_BYTES)
        .read_to_end(&mut data)?;
    Ok((data, len))
}

fn command_bytes(entries: &[Entry]) -> usize {
    let bytes = entries.iter().map(|e| match &e.payload {
        EntryPayload::Normal(command) => command.0.len(),
        EntryPayload::Blank | EntryPayload::Membership(_) => 0,
    });
    bytes.sum()
}

/// How many of `entries` go after `steps` timeouts in a row. Small entries stay together while
/// the time still grows, since on a slow disk one a round takes too long; after that they halve
/// too, since on a slow link they may never arrive together.
fn shortened(entries: &[Entry], steps: u32) -> usize {
    let mut bytes = 0;
    let small = entries.iter().take_while(|e| {
        bytes += command_bytes(std::slice::from_ref(e));
        bytes <= SMALL_APPEND_BYTES
    });
    let kept = small.count() >> steps.saturating_sub(MAX_APPEND_DOUBLINGS);
    (entries.len() >> steps).max(kept).max(1)
}

/// The time an append of `bytes` of commands has: a heartbeat interval and more by their size,
/// doubled for each step.
fn time_for(heartbeat: Duration, bytes: usize, steps: u32) -> Duration {
    let sized = Duration::from_micros(bytes as u64 / APPEND_BYTES_PER_MICRO);
    ((heartbeat + sized) * (1 << steps.min(MAX_APPEND_DOUBLINGS))).min(MAX_APPEND_TIME)
}

fn unreachable(e: &impl std::fmt::Display) -> Unreachable<TypeConfig> {
    Unreachable::new(&AnyError::error(e.to_string()))
}

fn streaming(e: RPCError<TypeConfig>) -> StreamingError<TypeConfig> {
    match e {
        RPCError::Timeout(e) => StreamingError::Timeout(e),
        RPCError::Unreachable(e) => StreamingError::Unreachable(e),
        RPCError::Network(e) => StreamingError::Network(e),
        RPCError::RemoteError(e) => StreamingError::Network(NetworkError::new(&e)),
    }
}

fn answered(answer: Result<RpcResponse, String>) -> Result<RpcResponse, RPCError<TypeConfig>> {
    match answer {
        Ok(RpcResponse::Error(e)) => Err(RPCError::Network(NetworkError::new(&AnyError::error(e)))),
        Ok(r) => Ok(r),
        Err(e) => Err(RPCError::Unreachable(unreachable(&e))),
    }
}

fn unexpected() -> RPCError<TypeConfig> {
    RPCError::Network(NetworkError::new(&AnyError::error(
        "unexpected RPC response",
    )))
}

impl RaftNetworkV2<TypeConfig> for Connection {
    type SnapshotData = SnapshotData;

    async fn append_entries(
        &mut self,
        mut rpc: AppendEntriesRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        // The follower names the last entry it got, and openraft goes on right after that one.
        let keep = shortened(&rpc.entries, self.steps);
        rpc.entries.truncate(keep);
        let bytes = command_bytes(&rpc.entries);
        let steps = if rpc.entries.is_empty() {
            0
        } else {
            self.steps
        };
        let _room = self.batcher.turn(self.target, bytes, steps).await?;
        // A heartbeat (nothing to append) joins the peer's batch; entries
        // always go on their own, and their round is timed (`timings::APPEND`).
        let started = (!rpc.entries.is_empty()).then(std::time::Instant::now);
        let ttl = time_for(option.hard_ttl(), bytes, steps);
        let send = async {
            if rpc.entries.is_empty() {
                answered(
                    self.batcher
                        .heartbeat(self.target, self.addr.clone(), self.group, rpc)
                        .await,
                )
            } else {
                self.call(RpcRequest::Append(rpc)).await
            }
        };
        let answer = self.within(RPCTypes::AppendEntries, ttl, send).await;
        if let Some(started) = started {
            match &answer {
                Ok(_) => {
                    self.steps = self.steps.saturating_sub(1);
                    crate::timings::APPEND.observe(started.elapsed());
                }
                Err(RPCError::Timeout(_)) => {
                    self.steps = (self.steps + 1).min(MAX_APPEND_STEPS);
                }
                Err(_) => {}
            }
        }
        match answer? {
            RpcResponse::Append(r) => Ok(r.map_err(Into::into)),
            _ => Err(unexpected()),
        }
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        match self.call(RpcRequest::Vote(rpc)).await? {
            RpcResponse::Vote(r) => Ok(r),
            _ => Err(unexpected()),
        }
    }

    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        let ttl = option.hard_ttl();
        #[cfg(feature = "testing")]
        let ttl = (self.batcher.answer_limit.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .unwrap_or(ttl);
        let index = snapshot.meta.last_log_id.map_or(0, |l| l.index);
        let sending = self.batcher.sending(self.group, self.target, index);
        let send = async {
            match snapshot.snapshot {
                SnapshotData::File(file) => {
                    self.send_snapshot(vote, snapshot.meta, file, ttl, &sending)
                        .await
                }
                SnapshotData::Pending(pending) => self.seal_first(vote, pending, ttl).await,
            }
        };
        tokio::select! {
            closed = cancel => Err(StreamingError::Closed(closed)),
            sent = send => sent,
        }
    }

    /// A removed leader's hand-off (openraft's `removed_leader_step_down`): without it the
    /// group waits out an election timeout for a new leader. Before every node decodes the
    /// message, the peer is reported unreachable, which openraft takes as "no hand-off".
    async fn transfer_leader(
        &mut self,
        req: TransferLeaderRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<TypeConfig>, RPCError<TypeConfig>> {
        if !self.batcher.transfer.load(Ordering::Relaxed) {
            return Err(RPCError::Unreachable(Unreachable::new(&AnyError::error(
                "leader transfer is off until every node carries it",
            ))));
        }
        let send = self.call(RpcRequest::TransferLeader(req));
        match self
            .within(RPCTypes::TransferLeader, option.hard_ttl(), send)
            .await?
        {
            RpcResponse::TransferLeader(r) => Ok(r),
            _ => Err(unexpected()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::Duration;

    use super::{
        AppendEntriesRequest, Batcher, BoxFuture, HeartbeatPacing, Queues, RpcRequest, RpcResponse,
        StreamAppendError, Transport, Vote,
    };
    use crate::types::{GroupId, NodeId};

    /// A blank entry and a committed one ask for no change; a call or a voter change does.
    #[test]
    fn an_append_asks_for_a_change_by_an_entry_not_committed() {
        use crate::types::{Bytes, Entry, LogId};
        use openraft::EntryPayload::{Blank, Membership, Normal};
        let vote = Vote::new_committed(2, 1);
        let id = |index| LogId::new(vote.leader_id, index);
        let asks = |payloads: Vec<_>, committed: Option<u64>| {
            let entries = (3..).zip(payloads).map(|(index, payload)| Entry {
                log_id: id(index),
                payload,
            });
            let append = RpcRequest::Append(AppendEntriesRequest {
                vote,
                prev_log_id: Some(id(2)),
                entries: entries.collect(),
                leader_commit: committed.map(id),
            });
            !append.asks_for_no_change()
        };
        let call = || Normal(Bytes(b"a=1".to_vec()));
        let voters = || {
            Membership(openraft::Membership::new_with_defaults(
                vec![[1].into()],
                [],
            ))
        };
        assert!(!asks(vec![], None));
        assert!(!asks(vec![Blank], Some(2)));
        assert!(!asks(vec![call(), voters(), Blank], Some(4)));
        for change in [call(), voters()] {
            assert!(asks(vec![change.clone()], None));
            assert!(asks(vec![change.clone()], Some(2)));
            assert!(asks(vec![call(), change, Blank], Some(3)));
        }
    }

    /// Votes are ordered by term, then node id, then whether a majority granted them.
    #[test]
    fn an_append_is_outdated_by_a_greater_vote() {
        let append = |vote| {
            RpcRequest::Append(AppendEntriesRequest {
                vote,
                prev_log_id: None,
                entries: Vec::new(),
                leader_commit: None,
            })
        };
        let leads = Vote::new_committed(2, 2);
        for own in [Vote::new(3, 1), Vote::new(2, 3)] {
            let answer = append(leads).outdated_append(own);
            let Some(RpcResponse::Append(Err(StreamAppendError::HigherVote(newer)))) = answer
            else {
                panic!("{own}: {answer:?}");
            };
            assert_eq!(newer, own);
        }
        for own in [Vote::new(1, 3), Vote::new(2, 1), Vote::new(2, 2), leads] {
            assert!(append(leads).outdated_append(own).is_none(), "{own}");
        }
    }

    /// A leader sends an entry again when the answer to it was lost.
    #[cfg(feature = "testing")]
    #[test]
    fn a_membership_the_node_has_settles_no_voters() {
        let append = |memberships: &[(u64, &[&[NodeId]])]| {
            let entry = |(index, sets): &(u64, &[&[NodeId]])| {
                let sets = sets.iter().map(|s| s.iter().copied().collect()).collect();
                crate::testing::members(1, *index, sets)
            };
            RpcRequest::Append(AppendEntriesRequest {
                vote: Vote::new_committed(1, 1),
                prev_log_id: None,
                entries: memberships.iter().map(entry).collect(),
                leader_commit: None,
            })
        };
        let old: &[&[_]] = &[&[1, 2, 3]];
        let joint: &[&[_]] = &[&[1, 2, 3], &[1, 3, 4]];
        let new: &[&[_]] = &[&[1, 3, 4]];
        let again = append(&[(7, old), (8, joint)]);
        assert!(!again.settles_voters(Some(7)) && !again.settles_voters(Some(8)));
        assert!(again.settles_voters(Some(6)) && again.settles_voters(None));
        let last = append(&[(7, old), (8, joint), (9, new)]);
        assert!(last.settles_voters(Some(7)) && last.settles_voters(Some(8)));
        assert!(!last.settles_voters(Some(9)));
    }

    struct Nowhere;

    impl Transport for Nowhere {
        fn send(
            &self,
            _: NodeId,
            _: String,
            _: GroupId,
            _: RpcRequest,
        ) -> BoxFuture<Result<RpcResponse, String>> {
            Box::pin(async { Err("no such node".into()) })
        }
    }

    #[test]
    fn a_transfer_counts_while_its_target_answers_and_ends_alone() {
        let batcher = Batcher::new(Arc::new(Nowhere), Arc::default());
        let within = Duration::from_secs(60);
        let sent = |answers: bool| {
            let mut sent = batcher.indexes_sent(1, within, |id| answers && id == 2);
            sent.sort_unstable();
            sent
        };
        let late = batcher.sending(1, 2, 50);
        let _other = (batcher.sending(1, 3, 10), batcher.sending(9, 2, 10));
        assert_eq!((sent(true), sent(false)), (vec![50], vec![]));
        late.heard();
        assert_eq!(sent(false), [50], "it answers the pieces");
        let next = batcher.sending(1, 2, 90);
        assert_eq!(sent(true), [50, 90], "each counts");
        drop(late);
        assert_eq!(sent(true), [90], "the next one's stays");
        drop(next);
        assert!(sent(true).is_empty());
    }

    #[test]
    fn a_confirm_between_bursts_does_not_wait() {
        let pacing = HeartbeatPacing::new();
        let mut q = Queues::default();
        // No tick has fired: a lone heartbeat (a read-index confirm) sends at
        // once, so a write no longer pays the batch window.
        assert_eq!(pacing.burst_at(0, 7), None);
        assert!(!q.holds(pacing.burst_at(1_000, 7), 2, 7));
        // A burst ended: at once again.
        pacing.begin_burst_at(1_000, Duration::from_millis(100), HashSet::from([7, 8]));
        assert!(!q.holds(pacing.burst_at(1_100, 7), 2, 7));
    }

    /// A group not ticked sends no heartbeat, so its empty append is a confirm.
    #[test]
    fn a_quiet_groups_confirm_does_not_wait_within_a_burst() {
        let pacing = HeartbeatPacing::new();
        pacing.begin_burst_at(1_000, Duration::from_millis(100), HashSet::from([7]));
        assert_eq!(pacing.burst_at(1_000, 7), Some(1));
        assert_eq!(pacing.burst_at(1_000, 8), None);
    }

    /// The tick's heartbeats wait for their batch for the whole burst, long after the
    /// 10 ms the batcher once allowed (thousands of groups' heartbeats take tens of ms to
    /// arrive); a second empty append from a group already heard in the burst is a
    /// confirm and goes at once; the next burst holds every group's first again.
    #[test]
    fn a_groups_first_heartbeat_in_a_burst_waits_and_its_next_goes_at_once() {
        let pacing = HeartbeatPacing::new();
        let mut q = Queues::default();
        pacing.begin_burst_at(1_000, Duration::from_millis(100), HashSet::from([7, 8]));
        assert!(q.holds(pacing.burst_at(1_000, 7), 2, 7));
        assert!(
            q.holds(pacing.burst_at(1_060, 8), 2, 8),
            "60 ms in, still the burst"
        );
        assert!(q.holds(pacing.burst_at(1_060, 7), 3, 7), "another peer");
        assert!(
            !q.holds(pacing.burst_at(1_061, 7), 2, 7),
            "a confirm: at once"
        );
        pacing.begin_burst_at(1_200, Duration::from_millis(100), HashSet::from([7, 8]));
        assert!(
            q.holds(pacing.burst_at(1_200, 7), 2, 7),
            "the next tick's heartbeat"
        );
    }
}

#[cfg(test)]
mod append_time {
    use std::collections::VecDeque;

    use openraft::alias::EntryPayloadOf;
    use openraft::impls::leader_id_adv::LeaderId;
    use openraft::Membership;

    use super::*;

    fn entry(payload: EntryPayloadOf<TypeConfig>) -> Entry {
        let leader = LeaderId {
            term: 1,
            node_id: 1,
        };
        Entry {
            log_id: LogId::new(leader, 1),
            payload,
        }
    }

    pub(super) fn command(bytes: usize) -> Entry {
        entry(EntryPayload::Normal(Bytes(vec![7; bytes])))
    }

    #[test]
    fn commands_alone_add_time_and_all_of_it_doubles_up_to_the_longest() {
        let voters = Membership::new_with_defaults(vec![[1].into()], []);
        let none = [
            entry(EntryPayload::Blank),
            entry(EntryPayload::Membership(voters)),
        ];
        let ms = |entries: &[Entry], steps| {
            time_for(Duration::from_millis(200), command_bytes(entries), steps).as_millis()
        };
        assert_eq!((ms(&[], 0), ms(&none, 0)), (200, 200));
        let largest = [command(crate::MAX_ENTRY_BYTES)];
        let times = [0, 1, 2, 3, 4].map(|n| ms(&largest, n));
        assert_eq!(times, [724, 1448, 2897, 5794, 6500]);
        assert_eq!([4, 5, 12].map(|n| ms(&[command(2_000)], n)), [3216; 3]);
    }

    const HEARTBEAT: Duration = Duration::from_millis(20);

    type Scripting = Option<Result<RpcResponse, String>>;

    /// Answers each request with the next of its answers (`None`: never) and keeps what came.
    struct Scripted {
        answers: Mutex<VecDeque<Scripting>>,
        entries: Mutex<Vec<usize>>,
    }

    impl Transport for Scripted {
        fn send(
            &self,
            _target: NodeId,
            _addr: String,
            _group: GroupId,
            request: RpcRequest,
        ) -> BoxFuture<Result<RpcResponse, String>> {
            if let RpcRequest::Append(rpc) = request {
                self.entries.lock().unwrap().push(rpc.entries.len());
            }
            let next = self.answers.lock().unwrap().pop_front().unwrap();
            Box::pin(async move {
                match next {
                    Some(answer) => answer,
                    None => std::future::pending().await,
                }
            })
        }
    }

    fn taken() -> Scripting {
        Some(Ok(RpcResponse::Append(Ok(Some(command(0).log_id)))))
    }

    /// How many entries each append sent, for what it carried and how it was answered.
    async fn sent(script: impl IntoIterator<Item = (usize, Scripting)>) -> Vec<usize> {
        let (carried, answers): (Vec<_>, VecDeque<_>) = script.into_iter().unzip();
        let transport = Arc::new(Scripted {
            answers: Mutex::new(answers),
            entries: Mutex::default(),
        });
        let mut peer = Connection {
            node: 1,
            group: 1,
            target: 2,
            addr: String::new(),
            batcher: Arc::new(Batcher::new(
                Arc::clone(&transport) as Arc<dyn Transport>,
                Arc::new(HeartbeatPacing::new()),
            )),
            sent: SnapshotsSent::default(),
            steps: 0,
        };
        for n in carried {
            let rpc = AppendEntriesRequest {
                vote: Vote::new(1, 1),
                prev_log_id: None,
                entries: vec![command(SMALL_APPEND_BYTES); n],
                leader_commit: None,
            };
            let option = RPCOption::new(HEARTBEAT);
            let _answer = peer.append_entries(rpc, option).await;
        }
        let entries = transport.entries.lock().unwrap().clone();
        entries
    }

    #[tokio::test(start_paused = true)]
    async fn a_timeout_halves_the_next_append_and_an_answer_takes_one_step_back() {
        let conflict = Some(Ok(RpcResponse::Append(Err(StreamAppendError::Conflict(
            command(0).log_id,
        )))));
        let refused = Some(Err("down".to_owned()));
        let script = [
            (8, None),
            (8, None),
            (0, None), // no entries: counts for nothing, answered or not
            (8, refused),
            (0, taken()),
            (8, taken()),
            (8, conflict),
            (8, taken()),
        ];
        assert_eq!(sent(script).await, [8, 4, 0, 2, 0, 2, 4, 8]);
    }

    #[test]
    fn small_entries_stay_together_until_the_time_grows_no_more() {
        let kept = |bytes| {
            let entries = vec![command(bytes); 300];
            [0, 1, 4, 5, 6, 12].map(|steps| shortened(&entries, steps))
        };
        assert_eq!(kept(100), [300, 300, 300, 150, 75, 1]);
        assert_eq!(kept(1024), [300, 150, 64, 32, 16, 1]);
        assert_eq!(kept(SMALL_APPEND_BYTES + 1), [300, 150, 18, 9, 4, 1]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_append_without_entries_keeps_its_time_after_timeouts() {
        let from = tokio::time::Instant::now();
        let _sent = sent([(1, None), (0, None)]).await;
        let first = time_for(HEARTBEAT, SMALL_APPEND_BYTES, 0);
        assert!(
            from.elapsed() < first + HEARTBEAT * 2,
            "{:?}",
            from.elapsed()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn after_many_timeouts_twelve_answers_bring_the_full_append_back() {
        let timeouts = (0..14).map(|_| (256, None));
        let answers = (0..13).map(|_| (256, taken()));
        let down = [256, 128, 64, 32, 16, 8, 4, 2, 1, 1, 1, 1, 1, 1];
        let up = [1, 1, 1, 1, 1, 2, 4, 8, 16, 32, 64, 128, 256];
        assert_eq!(
            sent(timeouts.chain(answers)).await,
            [&down[..], &up].concat()
        );
    }
}

#[cfg(test)]
mod append_room {
    use std::sync::atomic::AtomicUsize;

    use super::append_time::command;
    use super::*;

    const HELD: Duration = Duration::from_millis(300);
    const HELD_SMALL: Duration = Duration::from_millis(50); // 60 KB have 130 ms to be answered

    /// Holds each append to node 2 that takes room for a while, and counts the bytes it holds at
    /// once, those of large and of small ones.
    #[derive(Default)]
    struct Slow {
        open: [AtomicUsize; 2],
        most: [AtomicUsize; 2],
        answered: Mutex<Vec<GroupId>>,
    }

    impl Transport for Arc<Slow> {
        fn send(
            &self,
            target: NodeId,
            _addr: String,
            group: GroupId,
            request: RpcRequest,
        ) -> BoxFuture<Result<RpcResponse, String>> {
            let this = Self::clone(self);
            Box::pin(async move {
                let RpcRequest::Append(rpc) = request else {
                    return Err("not an append".to_owned());
                };
                let bytes = command_bytes(&rpc.entries);
                if target == 2 && bytes > FREE_APPEND_BYTES {
                    let small = usize::from(bytes <= SMALL_APPEND_BYTES);
                    let open = this.open[small].fetch_add(bytes, Ordering::SeqCst) + bytes;
                    let _most = this.most[small].fetch_max(open, Ordering::SeqCst);
                    tokio::time::sleep([HELD, HELD_SMALL][small]).await;
                    let _open = this.open[small].fetch_sub(bytes, Ordering::SeqCst);
                    this.answered.lock().unwrap().push(group);
                }
                Ok(RpcResponse::Append(Ok(None)))
            })
        }
    }

    fn peer(batcher: &Arc<Batcher>, group: GroupId, target: NodeId) -> Connection {
        Connection {
            node: 1,
            group,
            target,
            addr: String::new(),
            batcher: Arc::clone(batcher),
            sent: SnapshotsSent::default(),
            steps: 0,
        }
    }

    async fn append(peer: &mut Connection, entries: Vec<Entry>) -> bool {
        let rpc = AppendEntriesRequest {
            vote: Vote::new(1, 1),
            prev_log_id: None,
            entries,
            leader_commit: None,
        };
        let option = RPCOption::new(Duration::from_millis(100));
        peer.append_entries(rpc, option).await.is_ok()
    }

    fn full() -> Vec<Entry> {
        vec![command(crate::MAX_APPEND_BYTES / 4); 4]
    }

    /// The last of 32 appends waits longer than its own time to be answered.
    #[tokio::test(start_paused = true)]
    async fn groups_take_turns_to_one_peer_and_small_appends_do_not_wait() {
        let slow = Arc::new(Slow::default());
        let batcher = Arc::new(Batcher::new(Arc::new(Arc::clone(&slow)), Arc::default()));
        let groups: Vec<_> = (0..16)
            .map(|group| {
                let mut peer = peer(&batcher, group, 2);
                tokio::spawn(async move {
                    let answered =
                        append(&mut peer, full()).await && append(&mut peer, full()).await;
                    (answered, peer.steps)
                })
            })
            .collect();
        tokio::time::sleep(HELD / 2).await;
        let from = tokio::time::Instant::now();
        assert!(append(&mut peer(&batcher, 99, 2), Vec::new()).await);
        assert!(append(&mut peer(&batcher, 99, 2), vec![command(FREE_APPEND_BYTES)]).await);
        assert!(append(&mut peer(&batcher, 99, 3), full()).await);
        assert_eq!(from.elapsed(), Duration::ZERO);

        for group in groups {
            assert_eq!(group.await.unwrap(), (true, 0));
        }
        assert_eq!(slow.most[0].load(Ordering::SeqCst), MAX_OPEN_APPEND_BYTES);
        let first: HashSet<_> = slow.answered.lock().unwrap()[..16]
            .iter()
            .copied()
            .collect();
        assert_eq!(
            first.len(),
            16,
            "each group had one turn before any had two"
        );
    }

    /// 256 appends of 60 KB have over 14 MiB, and none of it is in a large one's way.
    #[tokio::test(start_paused = true)]
    async fn small_appends_take_turns_in_a_room_of_their_own() {
        const BYTES: usize = 60_000;
        let slow = Arc::new(Slow::default());
        let batcher = Arc::new(Batcher::new(Arc::new(Arc::clone(&slow)), Arc::default()));
        let small: Vec<_> = (0..256)
            .map(|group| {
                let mut peer = peer(&batcher, group, 2);
                tokio::spawn(async move { append(&mut peer, vec![command(BYTES)]).await })
            })
            .collect();
        tokio::time::sleep(HELD / 2).await;
        let from = tokio::time::Instant::now();
        assert!(append(&mut peer(&batcher, 999, 2), full()).await);
        assert!(from.elapsed() < HELD * 3 / 2, "{:?}", from.elapsed());
        for group in small {
            assert!(group.await.unwrap());
        }
        let fit = MAX_OPEN_SMALL_APPEND_BYTES / BYTES * BYTES;
        assert_eq!(slow.most[1].load(Ordering::SeqCst), fit);
    }

    #[tokio::test]
    async fn an_append_takes_more_room_after_timeouts() {
        let batcher = Batcher::new(Arc::new(Arc::<Slow>::default()), Arc::default());
        let mut taken = Vec::new();
        for (bytes, steps) in [
            (3_000, 0),
            (3_000, 1),
            (60_000, 9),
            (100_000, 2),
            (crate::MAX_ENTRY_BYTES, 9),
        ] {
            let room = batcher.turn(2, bytes, steps).await.unwrap();
            taken.push(room.map(|room| room.num_permits()));
        }
        let large = Some(MAX_OPEN_APPEND_BYTES);
        assert_eq!(
            taken,
            [None, Some(6_000), Some(240_000), Some(400_000), large]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_small_append_keeps_to_its_own_room_after_timeouts() {
        let batcher = Batcher::new(Arc::new(Arc::<Slow>::default()), Arc::default());
        let _all = batcher.turn(2, MAX_OPEN_APPEND_BYTES, 0).await.unwrap();
        let small = tokio::time::timeout(HELD, batcher.turn(2, 60_000, 9)).await;
        assert!(small.expect("waits behind large ones").unwrap().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_the_wait_for_a_turn() {
        let batcher = Arc::new(Batcher::new(
            Arc::new(Arc::<Slow>::default()),
            Arc::default(),
        ));
        let _all = batcher.turn(2, MAX_OPEN_APPEND_BYTES, 0).await.unwrap();
        let waiting = Arc::clone(&batcher);
        let waiting =
            tokio::spawn(async move { waiting.turn(2, MAX_OPEN_APPEND_BYTES, 0).await.is_err() });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        batcher.close();
        assert!(tokio::time::timeout(HELD, waiting).await.unwrap().unwrap());
        let first_used_after = batcher.turn(3, MAX_OPEN_APPEND_BYTES, 0).await;
        assert!(first_used_after.is_err());
    }
}
