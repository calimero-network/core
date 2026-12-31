//! Read-index requests to a peer that leads several system-family groups, sent together.
//!
//! An access check takes a read index of root and of the request's session or tenant group
//! ([Access is judged fresh](https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh)).
//! Each group's rounds are shared on this node (`ReadRounds`), but a node that does not lead a
//! group asks its leader, and before this every round of every group was its own sealed request
//! (`internal/system/index`, `internal/session/index`, `internal/tenant/index`). With the
//! control plane sharded into root, the session groups and a tenant group per organization, a
//! follower asking one leader about several groups at once sent one request each.
//!
//! [`Node::leader_index`] queues a round's request per leader address. While no request to that
//! leader is in flight the queue goes at once, as one `internal/read-index` naming every group in
//! it; requests that arrive while one is in flight go together as the next, when it answers. The
//! leader answers each group from a round of that group begun after the request arrived
//! (`led_read_index`), so every index is as fresh as a request of its own would have named.
//!
//! A group its leader named no index for (no majority, a stuck log) goes on its own from then on,
//! until it is answered: a batch answers when its slowest group does, so one stuck group would
//! slow every round of the others to that leader.
//!
//! A queue of one goes by the group's own route, as before. A peer that has no
//! `internal/read-index` (a release before it, through a rollout) answers `404`: the queue is then
//! sent group by group, and so is every queue to that peer for [`NO_BATCH_FOR`].

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use calimero_log::{Group, NodeId, WriteError};
use futures_util::future::BoxFuture;
use futures_util::stream::{FuturesUnordered, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::oneshot;

use super::{Node, FORWARD_TIMEOUT};
use crate::error::ApiError;
use crate::system::shard::ShardId;
use crate::system::{SystemCmd, SystemMachine};

/// The most groups one `internal/read-index` names; a longer queue goes as several requests,
/// one after another. Root, the session groups and one tenant group per organization a request
/// arrived for: a few at a time in practice.
pub const MAX_READ_INDEXES: usize = 256;

/// How long a peer that answered `internal/read-index` with `404` is asked group by group
/// instead: a peer still on a release before the route, through a rollout.
pub const NO_BATCH_FOR: Duration = Duration::from_secs(60);

/// How long an organization's or a session group's round may take, well under
/// `Config::read_wait`: one that is stuck answers nothing, and root's and the others go on.
const GROUP_ROUND: Duration = Duration::from_millis(500);

/// `round` of group `of`, within [`GROUP_ROUND`]. Root's own is not cut short: nothing goes on
/// without it, and not every caller of it tries again.
async fn in_time<T>(of: &IndexOf, round: impl Future<Output = T>) -> Option<T> {
    match of {
        IndexOf::Root => Some(round.await),
        _ => tokio::time::timeout(GROUP_ROUND, round).await.ok(),
    }
}

/// What `asked` answers; `None` once `replaced` is, also when both are ready.
async fn unless<T>(
    replaced: impl Future<Output = ()>,
    asked: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = replaced => None,
        answer = asked => Some(answer),
    }
}

/// What a group's leader answers `ask`, which gives `None` once another leads: that one is asked
/// too, a third is not. All of it within [`FORWARD_TIMEOUT`], which starts before this node's own
/// read: a leader found after a slow election has less of it left to answer in.
async fn following<T, F>(mut ask: impl FnMut() -> F) -> Option<T>
where
    F: Future<Output = Option<Option<T>>>,
{
    let asked = async {
        match ask().await {
            Some(answer) => answer,
            None => ask().await.flatten(),
        }
    };
    tokio::time::timeout(FORWARD_TIMEOUT, asked)
        .await
        .ok()
        .flatten()
}

/// A system-family group whose leader is asked for its read index.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "group", rename_all = "camelCase")]
pub enum IndexOf {
    /// The root system group (`internal/system/index`).
    Root,
    /// Session group `shard` (`internal/session/index`).
    Session { shard: u32 },
    /// Organization `org`'s tenant group (`internal/tenant/index`).
    Tenant { org: String },
}

impl IndexOf {
    /// The route that asks for this group's index alone, and its body.
    fn route(&self) -> (&'static str, Value) {
        match self {
            Self::Root => ("internal/system/index", json!({})),
            Self::Session { shard } => ("internal/session/index", json!({ "shard": shard })),
            Self::Tenant { org } => ("internal/tenant/index", json!({ "org": org })),
        }
    }
}

/// The body of `internal/read-index`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ReadIndexRequest {
    pub groups: Vec<IndexOf>,
}

/// The answer of `internal/read-index`: one index per group asked, in order; `null` for a group
/// the peer could not confirm it leads (not its leader, not hosted, no majority).
#[derive(Debug, Serialize, Deserialize)]
pub struct ReadIndexAnswer {
    pub indexes: Vec<Option<u64>>,
}

type Waiting = (IndexOf, oneshot::Sender<Option<u64>>);

/// One leader address's queue.
#[derive(Default)]
struct Queue {
    /// A request to this leader is in flight; what arrives meanwhile waits for it.
    busy: bool,
    waiting: Vec<Waiting>,
    /// Until when this peer is asked group by group (it answered `404`).
    no_batch_until: Option<Instant>,
}

/// The queues of read-index requests, per leader address (`Node::leader_index`).
#[derive(Default)]
pub struct LeaderIndexes {
    queues: Mutex<HashMap<String, Queue>>,
    /// The groups asked on their own: their last request named no index.
    unheard: Mutex<HashSet<IndexOf>>,
    /// Requests sent to leaders for read indexes, together or one group each.
    requests: AtomicU64,
    /// Groups those requests asked for.
    groups: AtomicU64,
    /// Groups a leader named no index for (not its leader, unreachable, no majority).
    unanswered: AtomicU64,
}

/// What [`Node::leader_index_counts`] answers: this node's read-index requests to other
/// groups' leaders since it started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeaderIndexCounts {
    /// Requests sent, together (`internal/read-index`) or one group each.
    pub requests: u64,
    /// Groups those requests asked for: more than `requests` when groups went together.
    pub groups: u64,
    /// Groups no index came back for, so the caller's round tried again.
    pub unanswered: u64,
}

impl LeaderIndexes {
    /// Queue `waiting` for `addr`; whether the caller is to start sending (no request in flight).
    fn push(&self, addr: &str, waiting: Waiting) -> bool {
        let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        let q = queues.entry(addr.to_owned()).or_default();
        q.waiting.push(waiting);
        !std::mem::replace(&mut q.busy, true)
    }

    /// The next requests for `addr` (at most [`MAX_READ_INDEXES`]) and whether the peer takes
    /// them together; none when its queue is empty, which also ends its turn (`busy` off), under
    /// the same lock a `push` takes, so nothing queued is left without a sender.
    fn next(&self, addr: &str) -> Option<(Vec<Waiting>, bool)> {
        let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        let q = queues.get_mut(addr)?;
        if q.waiting.is_empty() {
            q.busy = false;
            return None;
        }
        let take = q.waiting.len().min(MAX_READ_INDEXES);
        let batch: Vec<Waiting> = q.waiting.drain(..take).collect();
        let together = q.no_batch_until.is_none_or(|t| Instant::now() >= t);
        Some((batch, together))
    }

    /// Whether group `of` is asked on its own, outside its leader's queue. One request at a time
    /// is open for it: its callers share their rounds (`ReadRounds`).
    pub(super) fn is_unheard(&self, of: &IndexOf) -> bool {
        let unheard = self.unheard.lock().unwrap_or_else(PoisonError::into_inner);
        unheard.contains(of)
    }

    /// Group `of` was named an index, or none by a leader that was reached.
    fn heard(&self, of: &IndexOf, answered: bool) {
        let mut unheard = self.unheard.lock().unwrap_or_else(PoisonError::into_inner);
        if answered {
            let _was = unheard.remove(of);
        } else {
            let _new = unheard.insert(of.clone());
        }
    }

    /// The most requests waiting in any one leader's queue now.
    #[cfg(feature = "testing")]
    fn longest_queue(&self) -> usize {
        let queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        queues.values().map(|q| q.waiting.len()).max().unwrap_or(0)
    }

    /// `addr` answered `internal/read-index` with `404`.
    fn refuses_batches(&self, addr: &str) {
        let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(q) = queues.get_mut(addr) {
            q.no_batch_until = Some(Instant::now() + NO_BATCH_FOR);
        }
    }
}

impl Node {
    /// This node's read-index requests to other groups' leaders so far.
    #[must_use]
    pub fn leader_index_counts(&self) -> LeaderIndexCounts {
        let q = &self.leader_indexes;
        LeaderIndexCounts {
            requests: q.requests.load(Ordering::Relaxed),
            groups: q.groups.load(Ordering::Relaxed),
            unanswered: q.unanswered.load(Ordering::Relaxed),
        }
    }

    /// Skips this node's hand-over command after an app transfer while `lost`, as a leader gone
    /// before it was proposed would. Tests only.
    #[cfg(feature = "testing")]
    pub fn lose_hand_over_commands(&self, lost: bool) {
        self.probes.hand_over_lost.store(lost, Ordering::SeqCst);
    }

    /// Answer `503` to the next read of an organization's standing here, as on a node behind.
    /// Tests only.
    #[cfg(feature = "testing")]
    pub fn lag_next_standing(&self) {
        self.probes.standings_lag.store(true, Ordering::SeqCst);
    }

    /// Leave the organizations' groups this node leads without their organization's record while
    /// `on`, as in the moment after such a group is formed. Tests only.
    #[cfg(feature = "testing")]
    pub fn hold_seeds(&self, on: bool) {
        self.probes.seeds_held.store(on, Ordering::SeqCst);
    }

    /// Whether [`Node::hold_seeds`] holds here; never outside tests.
    #[cfg_attr(
        not(feature = "testing"),
        allow(clippy::unused_self, reason = "only tests hold it")
    )]
    pub(crate) fn seeds_held(&self) -> bool {
        #[cfg(feature = "testing")]
        {
            self.probes.seeds_held.load(Ordering::SeqCst)
        }
        #[cfg(not(feature = "testing"))]
        {
            false
        }
    }

    /// Lose the answer of the next app upgrade, restore or undo this node writes, once it
    /// committed. Tests only.
    #[cfg(feature = "testing")]
    pub fn lose_next_upgrade_answer(&self) {
        self.probes
            .upgrade_answer_lost
            .store(true, Ordering::SeqCst);
    }

    /// How many [`Node::write_routed`] writes reached their group, applied or not. Tests only.
    #[cfg(feature = "testing")]
    pub fn routed_writes(&self) -> u64 {
        self.probes.routed_writes.load(Ordering::SeqCst)
    }

    /// [`Node::sys_write`] of a restore or an undo.
    pub(crate) async fn sys_write_restore(&self, cmd: &SystemCmd) -> Result<Value, ApiError> {
        let out = Box::pin(self.sys_write(cmd)).await;
        #[cfg(feature = "testing")]
        if out.is_ok() && self.sends_upgrade_twice() {
            return Box::pin(self.sys_write(cmd)).await;
        }
        out
    }

    /// Send the next app upgrade, restore or undo this node writes again once it committed, as after
    /// a leader change that lost its answer, and take the second answer. Tests only.
    #[cfg(feature = "testing")]
    pub fn send_next_upgrade_twice(&self) {
        self.probes.upgrade_sent_twice.store(true, Ordering::SeqCst);
    }

    /// Lose the answer of the app's group to the next upgrade this node runs, once the group
    /// switched. Tests only.
    #[cfg(feature = "testing")]
    pub fn lose_next_switch_answer(&self) {
        (self.probes.switch_answer_lost).store(true, Ordering::SeqCst);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn loses_switch_answer(&self) -> bool {
        (self.probes.switch_answer_lost).swap(false, Ordering::SeqCst)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn loses_upgrade_answer(&self) -> bool {
        self.probes
            .upgrade_answer_lost
            .swap(false, Ordering::SeqCst)
    }

    #[cfg(feature = "testing")]
    pub(crate) fn sends_upgrade_twice(&self) -> bool {
        self.probes.upgrade_sent_twice.swap(false, Ordering::SeqCst)
    }

    /// Have the upgrade runs this node drives go back to the apps they find behind for `limit`
    /// after their first pass; zero fails such an app at once. Tests only.
    #[cfg(feature = "testing")]
    pub fn retry_runs_for(&self, limit: Duration) {
        let ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
        self.probes.run_retry_ms.store(ms, Ordering::SeqCst);
    }

    /// Have an event stream that cannot judge end after `limit`. Tests only.
    #[cfg(feature = "testing")]
    pub fn end_event_streams_after(&self, limit: Duration) {
        let ms = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
        self.probes.events_judged_ms.store(ms, Ordering::SeqCst);
    }

    /// `limit`, or what [`Node::end_event_streams_after`] set.
    #[cfg_attr(
        not(feature = "testing"),
        allow(clippy::unused_self, reason = "only tests set another")
    )]
    pub(crate) fn events_judged_within(&self, limit: Duration) -> Duration {
        #[cfg(feature = "testing")]
        {
            limit.min(Duration::from_millis(
                self.probes.events_judged_ms.load(Ordering::SeqCst),
            ))
        }
        #[cfg(not(feature = "testing"))]
        {
            limit
        }
    }

    /// Have the upgrade runs this node drives begin no pass after their first while `on`. Tests only.
    #[cfg(feature = "testing")]
    pub fn hold_runs(&self, on: bool) {
        self.probes.runs_held.store(on, Ordering::SeqCst);
    }

    /// How many passes of the upgrade runs this node drives left apps for another. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn run_passes(&self) -> u64 {
        self.probes.run_passes.load(Ordering::SeqCst)
    }

    /// Counts a pass that leaves apps for another, which begins once no [`Node::hold_runs`] is
    /// on. Tests only.
    #[cfg(feature = "testing")]
    pub(crate) async fn runs_let_go(&self) {
        let _passes = self.probes.run_passes.fetch_add(1, Ordering::SeqCst);
        while self.probes.runs_held.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// `limit`, or what [`Node::retry_runs_for`] set.
    #[cfg_attr(
        not(feature = "testing"),
        allow(clippy::unused_self, reason = "only tests set another")
    )]
    pub(crate) fn run_retry_for(&self, limit: Duration) -> Duration {
        #[cfg(feature = "testing")]
        {
            limit.min(Duration::from_millis(
                self.probes.run_retry_ms.load(Ordering::SeqCst),
            ))
        }
        #[cfg(not(feature = "testing"))]
        {
            limit
        }
    }

    /// Hold every read-index request this node sends to other groups' leaders in its queue
    /// while `on`, and send the queues as they stand once it is lifted, so a test sees
    /// requests to one leader go together however the runner spaces the access checks out.
    /// Tests only.
    #[cfg(feature = "testing")]
    pub fn hold_leader_indexes(&self, on: bool) {
        self.probes.leader_indexes_held.store(on, Ordering::SeqCst);
        if !on {
            self.probes.leader_indexes_go.notify_waiters();
        }
    }

    /// The most read-index requests waiting in the queue of any one leader now, as
    /// [`Node::hold_leader_indexes`] keeps them. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn longest_leader_index_queue(&self) -> usize {
        self.leader_indexes.longest_queue()
    }

    /// Waits while [`Node::hold_leader_indexes`] holds this node's requests.
    #[cfg(feature = "testing")]
    async fn leader_indexes_held(&self) {
        loop {
            // Made before the flag is read, so a lift between the two still wakes it.
            let go = self.probes.leader_indexes_go.notified();
            if !self.probes.leader_indexes_held.load(Ordering::SeqCst) {
                return;
            }
            go.await;
        }
    }

    /// The applied index of `g`, the group `of`, once its leader confirmed it leads, asked of the
    /// leader when that is another node, or of the one that follows it meanwhile ([`following`]).
    pub(super) async fn index_of_leader(
        &self,
        g: &Group<SystemMachine>,
        of: IndexOf,
    ) -> Option<u64> {
        let of = &of;
        // Boxed, as `leader_index` is: every request waits in here, on top of its own stack.
        following(|| {
            Box::pin(async move {
                let term = g.status().term;
                let (id, addr) = match g.read_strong(|_, applied| applied).await {
                    Ok(index) => return Some(Some(index)),
                    Err(WriteError::NotLeader {
                        leader: Some((id, addr)),
                    }) if id != self.config.node_id && !addr.is_empty() => (id, addr),
                    Err(_) => return Some(None),
                };
                unless(g.led_anew(id, term), self.leader_index(&addr, of.clone())).await
            })
        })
        .await
    }

    /// The voter of `g`, the group of `shard`, that a majority confirms as its leader, and its
    /// address: for a replica here that hears of no leader. All are asked, for [`GROUP_ROUND`].
    pub(super) async fn leader_elsewhere(
        &self,
        g: &Group<SystemMachine>,
        shard: &ShardId,
    ) -> Option<(NodeId, String)> {
        let of = &match shard {
            ShardId::Root => IndexOf::Root,
            // Root stands in for a group that is not open here.
            _ if g.id() == self.system.id() => return None,
            ShardId::Session(k) => IndexOf::Session { shard: *k },
            ShardId::Tenant(org) => IndexOf::Tenant {
                org: org.to_string(),
            },
        };
        let mut voters = g.counted_voters();
        voters.extend(self.sys(|s| s.group_voters.get(&g.id()).cloned().unwrap_or_default()));
        let _me = voters.remove(&self.config.node_id);
        let mut asked: FuturesUnordered<_> = voters
            .into_iter()
            .filter_map(|id| Some((id, self.replica_addr(id)?)))
            .map(|(id, addr)| async move {
                let leads = self.leader_index(&addr, of.clone()).await.is_some();
                leads.then_some((id, addr))
            })
            .collect();
        let first = async {
            while let Some(answer) = asked.next().await {
                if answer.is_some() {
                    return answer;
                }
            }
            None
        };
        tokio::time::timeout(GROUP_ROUND, first)
            .await
            .ok()
            .flatten()
    }

    /// Group `of`'s read index as its leader at `addr` names it once it confirmed it leads,
    /// asked together with this node's other requests to that leader (the module doc). `None`
    /// when the leader did not answer for it; the caller's round then tries again, as it did
    /// when every request went on its own.
    pub(crate) fn leader_index<'a>(
        &'a self,
        addr: &'a str,
        of: IndexOf,
    ) -> BoxFuture<'a, Option<u64>> {
        Box::pin(self.queued_leader_index(addr, of))
    }

    async fn queued_leader_index(&self, addr: &str, of: IndexOf) -> Option<u64> {
        if self.leader_indexes.is_unheard(&of) {
            #[cfg(feature = "testing")]
            self.leader_indexes_held().await;
            let index = self.indexes_one_by_one(addr, std::slice::from_ref(&of));
            return index.await.pop().flatten();
        }
        let (tx, rx) = oneshot::channel();
        if self.leader_indexes.push(addr, (of, tx)) {
            match self.this.lock().ok().and_then(|w| w.upgrade()) {
                // Sent from a task of its own, so this caller returns with its own batch's
                // answer rather than after the ones queued behind it.
                Some(me) => {
                    let addr = addr.to_owned();
                    drop(tokio::spawn(
                        async move { me.send_leader_indexes(&addr).await },
                    ));
                }
                // No handle on the node (not yet set, or it is being dropped): this caller
                // sends the queue itself, so it is never left with its turn on and no sender.
                None => self.send_leader_indexes(addr).await,
            }
        }
        rx.await.ok().flatten()
    }

    /// Send `addr`'s queue until it is empty, one request at a time.
    async fn send_leader_indexes(&self, addr: &str) {
        #[cfg(feature = "testing")]
        self.leader_indexes_held().await;
        while let Some((batch, together)) = self.leader_indexes.next(addr) {
            let groups: Vec<IndexOf> = batch.iter().map(|(of, _)| of.clone()).collect();
            let indexes = match (groups.len(), together) {
                (1, _) | (_, false) => self.indexes_one_by_one(addr, &groups).await,
                _ => match self.indexes_together(addr, &groups).await {
                    Together::Answered(indexes) => {
                        for (of, index) in groups.iter().zip(&indexes) {
                            self.leader_indexes.heard(of, index.is_some());
                        }
                        self.count_answers(&indexes);
                        indexes
                    }
                    Together::NoRoute => {
                        self.leader_indexes.refuses_batches(addr);
                        self.indexes_one_by_one(addr, &groups).await
                    }
                    Together::Failed => {
                        let none = vec![None; groups.len()];
                        self.count_answers(&none);
                        none
                    }
                },
            };
            for ((_, tx), index) in batch.into_iter().zip(indexes) {
                let _gone = tx.send(index);
            }
        }
    }

    fn count_answers(&self, indexes: &[Option<u64>]) {
        let unanswered = indexes.iter().filter(|i| i.is_none()).count();
        let q = &self.leader_indexes;
        let _prev = q.groups.fetch_add(indexes.len() as u64, Ordering::Relaxed);
        let _prev = q.unanswered.fetch_add(unanswered as u64, Ordering::Relaxed);
    }

    /// Each of `groups` by its own route, all at once.
    async fn indexes_one_by_one(&self, addr: &str, groups: &[IndexOf]) -> Vec<Option<u64>> {
        let _prev = self
            .leader_indexes
            .requests
            .fetch_add(groups.len() as u64, Ordering::Relaxed);
        let indexes = futures_util::future::join_all(groups.iter().map(|of| async move {
            let (path, body) = of.route();
            let answer = in_time(of, self.peer_forward(addr, path, &body)).await;
            // A leader that refused the connection says nothing of the group. One that is slow or
            // frozen reads as a stuck group: it goes on its own until it answers once.
            if answer
                .as_ref()
                .is_some_and(|a| a.as_ref().is_err_and(|e| !e.is::<ApiError>()))
            {
                return None;
            }
            let index = answer
                .and_then(Result::ok)
                .and_then(|v| v["index"].as_u64());
            self.leader_indexes.heard(of, index.is_some());
            index
        }))
        .await;
        self.count_answers(&indexes);
        indexes
    }

    /// `groups` in one `internal/read-index`.
    async fn indexes_together(&self, addr: &str, groups: &[IndexOf]) -> Together {
        let _prev = self.leader_indexes.requests.fetch_add(1, Ordering::Relaxed);
        let body = ReadIndexRequest {
            groups: groups.to_vec(),
        };
        let asked = tokio::time::timeout(
            FORWARD_TIMEOUT,
            self.peer_post_answer(addr, "internal/read-index", &body),
        )
        .await;
        match asked {
            Ok(Ok((status, _))) if status == reqwest::StatusCode::NOT_FOUND => Together::NoRoute,
            Ok(Ok((status, v))) if status.is_success() => {
                match serde_json::from_value::<ReadIndexAnswer>(v) {
                    Ok(a) if a.indexes.len() == groups.len() => Together::Answered(a.indexes),
                    _ => Together::Failed,
                }
            }
            _ => Together::Failed,
        }
    }

    /// What `internal/read-index` answers a peer: each group's index from a round begun after
    /// the request arrived (`led_read_index`), all at once; `None` for a group this node does
    /// not lead or could not confirm.
    pub(crate) async fn read_indexes_here(&self, groups: &[IndexOf]) -> Vec<Option<u64>> {
        futures_util::future::join_all(groups.iter().map(|of| async move {
            let index = async {
                match of {
                    IndexOf::Root => self.system_read_index().await,
                    IndexOf::Session { shard } => self.session_read_index(*shard).await,
                    IndexOf::Tenant { org } => self.tenant_read_index(org).await,
                }
            };
            in_time(of, index).await?.ok()
        }))
        .await
    }
}

/// How a peer answered `internal/read-index`.
enum Together {
    Answered(Vec<Option<u64>>),
    /// It has no such route (`404`): a release before it.
    NoRoute,
    /// No usable answer (unreachable, timed out, refused, malformed): no index for any group,
    /// so each caller's round tries again as one that failed on its own would.
    Failed,
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::future::{pending, ready};

    use super::{
        following, in_time, unless, IndexOf, LeaderIndexes, FORWARD_TIMEOUT, GROUP_ROUND,
        MAX_READ_INDEXES,
    };

    fn waiting(of: IndexOf) -> super::Waiting {
        (of, tokio::sync::oneshot::channel().0)
    }

    #[tokio::test]
    async fn an_answer_that_comes_once_the_leader_is_replaced_is_not_taken() {
        assert_eq!(unless(ready(()), ready(7)).await, None);
        assert_eq!(unless(ready(()), pending::<u64>()).await, None);
        assert_eq!(unless(pending(), ready(7)).await, Some(7));
    }

    /// What `following` answers when each question ends as `ends` says, and how many were asked.
    async fn asked_in_turn(ends: &[Option<Option<u64>>]) -> (Option<u64>, usize) {
        let asked = Cell::new(0);
        let answer = following(|| {
            let end = ends[asked.replace(asked.get() + 1)];
            ready(end)
        });
        (answer.await, asked.get())
    }

    #[tokio::test(start_paused = true)]
    async fn a_question_follows_one_new_leader() {
        let (answer, asked) = asked_in_turn(&[Some(Some(7)), Some(Some(8))]).await;
        assert_eq!((answer, asked), (Some(7), 1), "none leads anew");
        let (answer, asked) = asked_in_turn(&[None, Some(Some(8))]).await;
        assert_eq!((answer, asked), (Some(8), 2), "one leads anew");
        let (answer, asked) = asked_in_turn(&[None, None, Some(Some(9))]).await;
        assert_eq!((answer, asked), (None, 2), "two lead anew");
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_leader_adds_no_time_to_a_question() {
        let began = tokio::time::Instant::now();
        let mut first = true;
        let answer: Option<u64> = following(|| {
            let replaced = std::mem::take(&mut first);
            async move {
                if !replaced {
                    pending::<()>().await;
                }
                tokio::time::sleep(FORWARD_TIMEOUT / 2).await;
                None
            }
        })
        .await;
        assert_eq!((answer, began.elapsed()), (None, FORWARD_TIMEOUT));
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_round_is_cut_short_unless_it_is_roots() {
        let slow = || tokio::time::sleep(GROUP_ROUND * 2);
        assert!(in_time(&IndexOf::Root, slow()).await.is_some());
        let org = IndexOf::Tenant { org: "o".into() };
        assert!(in_time(&org, slow()).await.is_none());
        assert!(in_time(&IndexOf::Session { shard: 0 }, slow())
            .await
            .is_none());
    }

    #[test]
    fn a_group_without_an_index_is_asked_apart_until_it_answers() {
        let q = LeaderIndexes::default();
        let stuck = IndexOf::Tenant { org: "o".into() };
        assert!(!q.is_unheard(&stuck));
        q.heard(&stuck, false);
        assert!(q.is_unheard(&stuck));
        assert!(!q.is_unheard(&IndexOf::Root), "no other group is");
        q.heard(&stuck, true);
        assert!(!q.is_unheard(&stuck));
    }

    #[test]
    fn the_first_request_sends_and_the_rest_wait_for_its_turn() {
        let q = LeaderIndexes::default();
        assert!(
            q.push("a", waiting(IndexOf::Root)),
            "an idle peer's first request sends"
        );
        assert!(!q.push("a", waiting(IndexOf::Session { shard: 1 })));
        assert!(
            q.push("b", waiting(IndexOf::Root)),
            "another peer has its own queue"
        );
        let (batch, together) = q.next("a").expect("two waiting");
        assert_eq!(batch.len(), 2);
        assert!(together);
        // Its turn is still on while it sends: a new request waits for the next batch.
        assert!(!q.push("a", waiting(IndexOf::Root)));
        assert_eq!(q.next("a").map(|(b, _)| b.len()), Some(1));
        // Empty: the turn ends, so the next request sends again.
        assert!(q.next("a").is_none());
        assert!(q.push("a", waiting(IndexOf::Root)));
    }

    #[test]
    fn a_long_queue_goes_in_bounded_requests_and_a_peer_without_the_route_one_by_one() {
        let q = LeaderIndexes::default();
        for k in 0..=MAX_READ_INDEXES {
            let _send = q.push(
                "a",
                waiting(IndexOf::Tenant {
                    org: format!("o{k}"),
                }),
            );
        }
        assert_eq!(q.next("a").map(|(b, _)| b.len()), Some(MAX_READ_INDEXES));
        q.refuses_batches("a");
        let (rest, together) = q.next("a").expect("one left");
        assert_eq!(rest.len(), 1);
        assert!(
            !together,
            "a peer that answered 404 is asked group by group"
        );
    }

    #[test]
    fn the_wire_names_each_group() {
        let body = serde_json::to_value(super::ReadIndexRequest {
            groups: vec![
                IndexOf::Root,
                IndexOf::Session { shard: 3 },
                IndexOf::Tenant { org: "o".into() },
            ],
        })
        .unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "groups": [
                { "group": "root" },
                { "group": "session", "shard": 3 },
                { "group": "tenant", "org": "o" },
            ] })
        );
    }
}
