//! Raft RPCs between nodes, over a pluggable [`Transport`].

#![allow(
    clippy::result_large_err,
    reason = "openraft's trait signatures fix these error types"
)]

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use openraft::error::{
    NetworkError, RPCError, ReplicationClosed, StreamingError, Timeout, Unreachable,
};
use openraft::network::{RPCOption, RPCTypes, RaftNetworkFactory};
use openraft::raft::{
    AppendEntriesRequest, AppendResult, SnapshotResponse, StreamAppendError, TransferLeaderRequest,
    TransferLeaderResponse, VoteRequest, VoteResponse,
};
use openraft::{AnyError, BasicNode, OptionalSend, RaftNetworkV2};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::machine::{Pending, Snapshot, SnapshotData, SnapshotFile};
use crate::types::{Bytes, GroupId, LogId, NodeId, SnapshotMeta, TypeConfig, Vote};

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
    /// means the batch as a whole was not answered: the batcher then sends
    /// each item on its own. By default each goes on its own already.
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

type Waiter = oneshot::Sender<Result<RpcResponse, String>>;
type Queued = (GroupId, AppendEntriesRequest<TypeConfig>, Waiter);

/// The ticker's bursts: the engine's ticker opens one as it fires ([`Self::begin_burst`]),
/// lasting until its next firing, and names the groups it ticks ([`Self::set_ticked`]). Within
/// it, a ticked group's first empty append to a peer is the heartbeat the tick triggered, and
/// waits up to [`HEARTBEAT_BATCH_WINDOW`] to travel with the others to that peer; any other is a
/// read-index confirm a read or a write waits for
/// ([the write path](https://calimero-network.github.io/core/protocol/write-path/))
/// and goes at once (`Batcher::heartbeat`).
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
    burst_until_ms: AtomicU64,
    burst: AtomicU64,
    ticked: Mutex<HashSet<GroupId>>,
}

impl HeartbeatPacing {
    #[must_use]
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            burst_until_ms: AtomicU64::new(0),
            burst: AtomicU64::new(0),
            ticked: Mutex::default(),
        }
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// Called by the ticker as it fires: a burst of `length` (the heartbeat interval) begins.
    pub fn begin_burst(&self, length: Duration) {
        self.begin_burst_at(self.now_ms(), length);
    }

    fn begin_burst_at(&self, now_ms: u64, length: Duration) {
        let length = u64::try_from(length.as_millis()).unwrap_or(u64::MAX);
        let _prev = self.burst.fetch_add(1, Ordering::Relaxed);
        self.burst_until_ms
            .store(now_ms.saturating_add(length), Ordering::Relaxed);
    }

    /// The groups that heartbeat from this tick on, set before they are ticked. A quiet group
    /// is not among them: it sends no heartbeat, so its empty appends are all confirms.
    pub fn set_ticked(&self, groups: HashSet<GroupId>) {
        *self.ticked.lock().unwrap_or_else(PoisonError::into_inner) = groups;
    }

    /// The burst `group` heartbeats in now, if it does.
    #[must_use]
    pub fn burst(&self, group: GroupId) -> Option<u64> {
        self.burst_at(self.now_ms(), group)
    }

    fn burst_at(&self, now_ms: u64, group: GroupId) -> Option<u64> {
        let ticked = self.ticked.lock().unwrap_or_else(PoisonError::into_inner);
        (now_ms < self.burst_until_ms.load(Ordering::Relaxed) && ticked.contains(&group))
            .then(|| self.burst.load(Ordering::Relaxed))
    }
}

impl Default for HeartbeatPacing {
    fn default() -> Self {
        Self::new()
    }
}

/// The empty appends waiting for their message, per peer and whether they are the tick's
/// heartbeats, and which groups already sent one to which peer in the burst running
/// ([`HeartbeatPacing`]).
#[derive(Default)]
struct Queues {
    by_peer: HashMap<(NodeId, bool), Vec<Queued>>,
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
    /// Whether a leader leaving a group sends [`RpcRequest::TransferLeader`]: only once every
    /// node decodes it (`Engine::set_transfer_leader`).
    pub(crate) transfer: AtomicBool,
}

impl Batcher {
    pub(crate) fn new(transport: Arc<dyn Transport>, pacing: Arc<HeartbeatPacing>) -> Self {
        Self {
            transport,
            pacing,
            queues: Mutex::new(Queues::default()),
            transfer: AtomicBool::new(false),
        }
    }

    /// Send one group's empty append to `target` and wait for its answer: the tick's
    /// heartbeat joins the peer's batch, any other goes at once ([`Queues::holds`]), with the
    /// others that are about to leave for that peer.
    async fn heartbeat(
        self: &Arc<Self>,
        target: NodeId,
        addr: String,
        group: GroupId,
        rpc: AppendEntriesRequest<TypeConfig>,
    ) -> Result<RpcResponse, String> {
        let (tx, rx) = oneshot::channel();
        let burst = self.pacing.burst(group);
        let (queue, first, full) = {
            let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
            let key = (target, queues.holds(burst, target, group));
            let queue = queues.by_peer.entry(key).or_default();
            queue.push((group, rpc, tx));
            let first = queue.len() == 1;
            let full = (queue.len() >= MAX_HEARTBEATS_PER_BATCH).then(|| std::mem::take(queue));
            (key, first, full)
        };
        if let Some(items) = full {
            drop(tokio::spawn(Arc::clone(self).send(target, addr, items)));
        } else if first {
            let this = Arc::clone(self);
            drop(tokio::spawn(async move {
                if queue.1 {
                    tokio::time::sleep(HEARTBEAT_BATCH_WINDOW).await;
                }
                let items = this
                    .queues
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .by_peer
                    .get_mut(&queue)
                    .map(std::mem::take)
                    .unwrap_or_default();
                if !items.is_empty() {
                    this.send(target, addr, items).await;
                }
            }));
        }
        rx.await
            .unwrap_or_else(|_| Err("the heartbeat batch was dropped".to_owned()))
    }

    /// Send one batch and hand each group its answer. A batch the peer did
    /// not answer as a whole (unreachable, refused, the wrong number of
    /// answers) is sent again item by item, so every group gets its own
    /// answer or its own error, as without batching.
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
}

/// One group's RPCs to one peer. Each RPC is given the time openraft names for it
/// (`RPCOption::hard_ttl`: one heartbeat interval for an append, `install_snapshot_timeout`
/// for each piece of a snapshot), as openraft 0.9 gave them itself; a vote is timed by
/// openraft's core.
pub struct Connection {
    node: NodeId,
    group: GroupId,
    target: NodeId,
    addr: String,
    batcher: Arc<Batcher>,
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
    /// the next goes; the follower installs it on the last.
    async fn send_snapshot(
        &self,
        vote: Vote,
        meta: SnapshotMeta,
        SnapshotFile { id, path }: SnapshotFile,
        ttl: Duration,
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
            let answer = self
                .within(RPCTypes::InstallSnapshot, ttl, piece_rpc)
                .await
                .map_err(streaming)?;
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
        }
    }
}

impl Connection {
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
        rpc: AppendEntriesRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        // A heartbeat (nothing to append) joins the peer's batch; entries
        // always go on their own, and their round is timed (`timings::APPEND`).
        let started = (!rpc.entries.is_empty()).then(std::time::Instant::now);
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
        let answer = self
            .within(RPCTypes::AppendEntries, option.hard_ttl(), send)
            .await?;
        if let Some(started) = started {
            crate::timings::APPEND.observe(started.elapsed());
        }
        match answer {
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
        let send = async {
            match snapshot.snapshot {
                SnapshotData::File(file) => {
                    self.send_snapshot(vote, snapshot.meta, file, ttl).await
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
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use openraft::raft::AppendEntriesRequest;

    use super::{
        Batcher, BoxFuture, GroupId, HeartbeatPacing, NodeId, Queues, RpcRequest, RpcResponse,
        Transport, HEARTBEAT_BATCH_WINDOW,
    };

    /// Answers nothing, and keeps how many appends each message carried.
    #[derive(Default)]
    struct Sent(Mutex<Vec<usize>>);

    impl Transport for Sent {
        fn send(
            &self,
            _: NodeId,
            _: String,
            _: GroupId,
            _: RpcRequest,
        ) -> BoxFuture<Result<RpcResponse, String>> {
            Box::pin(async { Err("not sent alone".to_owned()) })
        }

        fn send_batch(
            &self,
            _: NodeId,
            _: String,
            items: Vec<(GroupId, RpcRequest)>,
        ) -> BoxFuture<Result<Vec<Result<RpcResponse, String>>, String>> {
            self.0.lock().unwrap().push(items.len());
            Box::pin(async move { Ok(items.iter().map(|_| Err(String::new())).collect()) })
        }
    }

    /// Just after a tick of `ticked`, an empty append of each of `groups` to one peer: how long
    /// they took, on a paused clock, and how many each message carried.
    async fn empty_appends(
        ticked: &[GroupId],
        groups: std::ops::Range<GroupId>,
    ) -> (Duration, Vec<usize>) {
        let (sent, pacing) = (Arc::new(Sent::default()), Arc::new(HeartbeatPacing::new()));
        pacing.begin_burst(Duration::from_secs(60));
        pacing.set_ticked(ticked.iter().copied().collect());
        let batcher = Arc::new(Batcher::new(Arc::clone(&sent) as _, pacing));
        let from = tokio::time::Instant::now();
        let tasks: Vec<_> = groups
            .map(|g| {
                let b = Arc::clone(&batcher);
                tokio::spawn(async move {
                    let rpc = AppendEntriesRequest {
                        vote: openraft::Vote::new_committed(1, 1),
                        prev_log_id: None,
                        entries: Vec::new(),
                        leader_commit: None,
                    };
                    b.heartbeat(2, String::new(), g, rpc).await
                })
            })
            .collect();
        for t in tasks {
            let _answer = t.await.unwrap();
        }
        let sizes = sent.0.lock().unwrap().clone();
        (from.elapsed(), sizes)
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_groups_confirm_waits_for_no_batch_and_a_ticked_groups_heartbeat_does() {
        assert_eq!(empty_appends(&[], 7..8).await, (Duration::ZERO, vec![1]));
        let (took, sent) = empty_appends(&[7], 7..8).await;
        assert!(took >= HEARTBEAT_BATCH_WINDOW, "{took:?}");
        assert_eq!(sent, [1]);
    }

    #[tokio::test(start_paused = true)]
    async fn confirms_that_meet_share_a_message_apart_from_the_ticks_heartbeats() {
        assert_eq!(empty_appends(&[], 1..11).await, (Duration::ZERO, vec![10]));
        let (_, sent) = empty_appends(&[1, 2, 3], 1..11).await;
        assert_eq!(sent, [7, 3], "the confirms first, then the heartbeats");
    }

    #[test]
    fn a_confirm_between_bursts_does_not_wait() {
        let pacing = HeartbeatPacing::new();
        pacing.set_ticked(HashSet::from([7, 8]));
        let mut q = Queues::default();
        // No tick has fired: a lone heartbeat (a read-index confirm) sends at
        // once, so a write no longer pays the batch window.
        assert_eq!(pacing.burst_at(0, 7), None);
        assert!(!q.holds(pacing.burst_at(1_000, 7), 2, 7));
        // A burst ended: at once again.
        pacing.begin_burst_at(1_000, Duration::from_millis(100));
        assert!(!q.holds(pacing.burst_at(1_100, 7), 2, 7));
    }

    /// The tick's heartbeats wait for their batch for the whole burst, long after the
    /// 10 ms the batcher once allowed (thousands of groups' heartbeats take tens of ms to
    /// arrive); a second empty append from a group already heard in the burst is a
    /// confirm and goes at once; the next burst holds every group's first again.
    #[test]
    fn a_groups_first_heartbeat_in_a_burst_waits_and_its_next_goes_at_once() {
        let pacing = HeartbeatPacing::new();
        pacing.set_ticked(HashSet::from([7, 8]));
        let mut q = Queues::default();
        pacing.begin_burst_at(1_000, Duration::from_millis(100));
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
        pacing.begin_burst_at(1_200, Duration::from_millis(100));
        assert!(
            q.holds(pacing.burst_at(1_200, 7), 2, 7),
            "the next tick's heartbeat"
        );
        pacing.set_ticked(HashSet::from([8]));
        assert_eq!(pacing.burst_at(1_200, 7), None, "gone quiet");
    }
}
