//! Removing a node: the system leader takes a node struck from the fleet out of the system group,
//! and a node learns that it was removed itself
//! ([Removing nodes](https://calimero-network.github.io/core/protocol/replication/#removing-nodes)).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use calimero_log::{Group, NodeId, WriteError};
use serde_json::json;
use tracing::{debug, info, warn};

use super::{system_write_deadline, Node};
use crate::error::ApiError;
use crate::membership::SYSTEM_VOTERS;
use crate::system::SystemMachine;

/// How often a node asks two others whether it is still in the cluster.
pub const REMOVED_ASK_EVERY: Duration = Duration::from_secs(10);

/// How often the log says again why a removal waits.
const REMOVAL_WARN_EVERY: Duration = Duration::from_secs(300);

fn node_removed() -> ApiError {
    ApiError::new(
        503,
        "NODE_REMOVED",
        "this node is removed from the cluster; send this to another node",
    )
}

/// What [`Node::finish_removals`] keeps from one pass to the next.
#[derive(Debug, Default)]
pub(crate) struct RemovalPasses {
    /// The half-removed nodes it tried, the latest last.
    tried: Vec<NodeId>,
    /// The last pass finished no removal: the next leaves the turn to promotions.
    gives_way: bool,
    /// When the log last said why a node's removal waits, or (`None`) that a voter change does.
    warned: HashMap<Option<NodeId>, tokio::time::Instant>,
}

impl RemovalPasses {
    /// Whether to log now that `what` waits: at first, then every [`REMOVAL_WARN_EVERY`].
    fn warns(&mut self, what: Option<NodeId>) -> bool {
        let said = self.warned.get(&what);
        let due = said.is_none_or(|at| at.elapsed() >= REMOVAL_WARN_EVERY);
        if due {
            let _was = self.warned.insert(what, tokio::time::Instant::now());
        }
        due
    }
}

/// Why a removed node is in the system group still.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StillMember {
    #[error("{0}")]
    NotNow(&'static str),
    #[error("the learners that would take its vote have not caught up: {0}")]
    LearnersBehind(String),
    #[error("too few of the voters left answer: nodes {0:?} do not")]
    VotersSilent(Vec<NodeId>),
    #[error(transparent)]
    NotChanged(WriteError),
}

impl Node {
    /// Finish, on the system leader, the removal of a node that is struck from the fleet and
    /// in the system group still. One a pass, the one tried longest ago.
    pub(super) fn finish_removals(&self) {
        #[cfg(feature = "testing")]
        if crate::testing::removals_held(&self.config.public_url) {
            return;
        }
        let Ok(mut turn) = Arc::clone(&self.members_turn).try_lock_owned() else {
            return;
        };
        if let Some(voters) = self.system.voters_half_changed_to() {
            let me = self.this.lock().ok().and_then(|w| w.upgrade());
            if let Some(me) = me.filter(|me| me.system_status().is_leader) {
                self.spawn_until_stopped(async move {
                    let deadline = system_write_deadline();
                    match me.system.change_voters(voters, deadline).await {
                        Ok(_) => {
                            let _was = turn.warned.remove(&None);
                        }
                        Err(e) if turn.warns(None) => {
                            warn!(error = %e, "a voter change of the leader before is not finished yet");
                        }
                        Err(_) => {}
                    }
                });
            }
            return;
        }
        // `promote_learners`, next in `reconcile`, first takes the learners that did catch up.
        if std::mem::take(&mut turn.gives_way) {
            return;
        }
        let tried_at = |id: &NodeId| turn.tried.iter().position(|t| t == id);
        let Some(id) = self.unfinished_removals().into_iter().min_by_key(tried_at) else {
            return;
        };
        let Some(me) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        self.spawn_until_stopped(async move {
            turn.tried.retain(|t| *t != id);
            turn.tried.push(id);
            match me.finish_removal(id).await {
                Ok(()) => {
                    let _was = turn.warned.remove(&Some(id));
                    info!(node = id, "a removed node left the system group");
                }
                Err(e) => {
                    turn.gives_way = true;
                    if turn.warns(Some(id)) {
                        warn!(node = id, reason = %e, "a removed node still counts in a group: its removal waits");
                    }
                }
            }
        });
    }

    /// On the system leader: the nodes struck from the fleet that are in the system group still,
    /// or that a tenant or session group votes on; that group's leader moves the vote
    /// ([`Node::tend_placed_voters`]).
    pub(crate) fn unfinished_removals(&self) -> Vec<NodeId> {
        let mut left = self.half_removed();
        let none_removed = self.sys(|s| s.fleet.removed_nodes.is_empty());
        if none_removed || !self.system_status().is_leader {
            return left;
        }
        let voters = self.family_voters_seen();
        self.sys(|s| {
            let voting = s
                .fleet
                .removed_nodes
                .iter()
                .filter(|id| voters.contains(id));
            left.extend(voting);
        });
        left.sort_unstable();
        left.dedup();
        left
    }

    /// [`Node::unfinished_removals`], and on the system leader each struck node that is in the
    /// group by its committed membership, though a newer one that leaves it out is written.
    pub(crate) fn uncommitted_removals(&self) -> Vec<NodeId> {
        let mut left = self.unfinished_removals();
        if self.system_status().is_leader {
            let struck = self.sys(|s| s.fleet.removed_nodes.clone());
            let committed = |id: &NodeId| self.system.committed_member_addr(*id).is_some();
            left.extend(struck.into_iter().filter(committed));
            left.sort_unstable();
            left.dedup();
        }
        left
    }

    /// The nodes that tenant and session groups count as voters, as [`Node::family_groups_voting_on`]
    /// reads them, but for the groups whose voters are not known here.
    fn family_voters_seen(&self) -> BTreeSet<NodeId> {
        let mut seen: BTreeSet<NodeId> = self.sys(|s| {
            let groups = s.tenant_groups.values();
            groups
                .filter_map(|g| s.group_voters.get(g).or_else(|| s.founding.get(g)))
                .flatten()
                .copied()
                .collect()
        });
        for g in self.hosted_sessions() {
            seen.extend(g.counted_voters().into_iter().chain(g.status().leader));
        }
        seen
    }

    /// On the system leader: the nodes struck from the fleet that are in the system group still.
    fn half_removed(&self) -> Vec<NodeId> {
        let status = self.system_status();
        if !status.is_leader {
            return Vec::new();
        }
        let members = [status.voters, status.learners].concat();
        let removed = self.sys(|s| s.fleet.removed_nodes.clone());
        crate::membership::half_removed(&members, &removed)
    }

    /// The fleet's version, and the nodes struck from that fleet whose removal that of `id` waits
    /// for: they and `id` vote in the system group, by its newest membership or by the committed
    /// one. A learner waits for none: the removal of a voter can wait for that learner to go.
    pub(crate) fn removals_before(&self, id: NodeId) -> (u64, Vec<NodeId>) {
        let (version, mut struck) = self.sys(|s| {
            (
                s.fleet.version(),
                Vec::from_iter(s.fleet.removed_nodes.iter().copied()),
            )
        });
        let voters = self.system.counted_voters();
        struck.retain(|s| voters.contains(s) && voters.contains(&id));
        (version, struck)
    }

    /// Whether an app or a placed group needs node `id` still.
    fn needs_node(&self, id: NodeId) -> bool {
        self.sys_machine(|m| m.apps_on(id).next().is_some())
            || !self.family_groups_voting_on(id).is_empty()
    }

    /// Whether this node itself is struck from the fleet: such a node judges no removal by its own
    /// copies of the groups.
    pub(crate) fn struck(&self) -> bool {
        self.sys(|s| s.fleet.removed_nodes.contains(&self.config.node_id))
    }

    /// Whether node `id` is struck from the fleet and out of the system group, by the newest and by
    /// the committed membership.
    pub(crate) fn has_left(&self, id: NodeId) -> bool {
        self.sys(|s| s.fleet.removed_nodes.contains(&id))
            && !self.is_raft_sender(id)
            && id != self.config.node_id
    }

    /// A peer that applied the system log up to `applied` said that this node was removed: believed
    /// of a peer further in that log than this node.
    pub(crate) fn told_removed(&self, applied: Option<u64>) {
        let mine = self.system.applied();
        if applied.is_none_or(|theirs| theirs <= mine) {
            return;
        }
        let now = mine + 1;
        let before = self
            .removed_at
            .swap(now, std::sync::atomic::Ordering::Relaxed);
        if before != now {
            warn!("this node was removed from the cluster: it refuses its clients' requests");
        }
    }

    /// Whether [`Node::told_removed`] holds still: a node that applies more of the system log is
    /// sent it, so it is a member again.
    pub(super) fn was_told_removed(&self) -> bool {
        let at = self.removed_at.load(std::sync::atomic::Ordering::Relaxed);
        at != 0 && at == self.system.applied() + 1
    }

    /// Ask two other nodes, the leader this node knows first and the rest in turn, whether it is in
    /// the cluster ([`Node::told_removed`]).
    pub(super) fn ask_whether_removed(&self) {
        // Held until the round ends, so one round runs at a time.
        let Ok(mut asked) = Arc::clone(&self.asked_removed).try_lock_owned() else {
            return;
        };
        if asked.0.is_some_and(|at| at.elapsed() < REMOVED_ASK_EVERY) {
            return;
        }
        *asked = (Some(tokio::time::Instant::now()), asked.1.wrapping_add(1));
        let round = asked.1;
        let me = self.this.lock().ok().and_then(|w| w.upgrade());
        let Some(me) = me.filter(|_| !self.struck()) else {
            return;
        };
        let leader = self.system.status().leader;
        let mut others: Vec<(NodeId, String)> = self.sys(|s| {
            let nodes = s.replica_nodes().map(|n| (n.id, n.addr.clone()));
            nodes.filter(|(id, _)| *id != self.config.node_id).collect()
        });
        let first = round % others.len().max(1);
        others.rotate_left(first);
        others.sort_by_key(|(id, _)| Some(*id) != leader);
        self.spawn_until_stopped(async move {
            let _asked = asked;
            let (none, mut answered) = (json!({}), 0);
            for (_, addr) in others {
                let asked = me.peer_post_answer(&addr, "internal/clock", &none);
                let asked = tokio::time::timeout(Duration::from_secs(2), asked).await;
                answered += usize::from(matches!(asked, Ok(Ok(_))));
                if answered == 2 {
                    return;
                }
            }
        });
    }

    /// `503 NODE_REMOVED` on a node struck from the fleet that the system group's newest membership
    /// leaves out, or that a peer told so. Judged each time: a change that is not committed can be
    /// taken back.
    pub(crate) fn refuse_once_removed(&self) -> Result<(), ApiError> {
        let left = self.struck() && self.system.member_addr(self.config.node_id).is_none();
        if left || self.was_told_removed() {
            return Err(node_removed());
        }
        Ok(())
    }

    /// [`Node::refuse_once_removed`] for a client, which any other node can serve: from the strike
    /// on, though the node may lead and vote for its peers until it has left.
    pub(crate) fn refuse_clients_once_struck(&self) -> Result<(), ApiError> {
        if self.struck() || self.was_told_removed() {
            return Err(node_removed());
        }
        Ok(())
    }

    /// Ask the voter furthest along, of those that answer and are not struck, to lead the system
    /// group. With none, this node leads on, and asks again on a later pass.
    async fn hand_on_the_system_group(&self) {
        let voters = self.system.status().voters;
        let fit = self.fit_to_lead(&self.system, voters, &self.system.answering(), 0);
        if let Some(next) = fit.first().copied() {
            if let Err(e) = self.system.hand_lead_to(next).await {
                debug!(next, error = %e, "the lead was not handed on");
            }
        }
    }

    async fn finish_removal(&self, id: NodeId) -> Result<(), StillMember> {
        const NEEDED: StillMember =
            StillMember::NotNow("an app, or a tenant or session group, is on it still");
        const HANDED_ON: StillMember =
            StillMember::NotNow("this leader is removed itself, and asks another node to lead");
        const UNCONFIRMED: StillMember =
            StillMember::NotNow("the group did not confirm its leader");
        if self.struck() {
            // Also has an idle leader hear which voters answer.
            if !self.sys_caught_up().await {
                return Err(UNCONFIRMED);
            }
            self.hand_on_the_system_group().await;
            return Err(HANDED_ON);
        }
        // Before the wait for a learner: it can take the whole deadline.
        if self.needs_node(id) {
            return Err(NEEDED);
        }
        let voters = self.system_voters_without(id).await?;
        // The id may have been registered again since: judged on the newest state.
        if !self.sys_caught_up().await {
            return Err(UNCONFIRMED);
        }
        if !self.half_removed().contains(&id) {
            return Err(StillMember::NotNow("it is not half removed any more"));
        }
        if self.needs_node(id) {
            return Err(NEEDED);
        }
        #[cfg(feature = "testing")]
        crate::testing::removal_parked(
            &self.config.public_url,
            crate::testing::RemovalStep::Leaving,
        )
        .await;
        self.leave_system_group(id, voters).await
    }

    /// The turn to change the system group's members, waited for until `deadline`.
    pub(crate) async fn system_members_turn(
        &self,
        deadline: calimero_log::Deadline,
    ) -> Option<tokio::sync::MutexGuard<'_, RemovalPasses>> {
        tokio::time::timeout_at(deadline, self.members_turn.lock())
            .await
            .ok()
    }

    /// The system group's voters once `id` is gone. A registered learner takes the place of a
    /// removed voter while fewer than [`SYSTEM_VOTERS`] are left, and only once it has caught up
    /// (it holds the log as it was when asked). One that does not catch up in time is not skipped
    /// for a smaller voter set.
    pub(crate) async fn system_voters_without(
        &self,
        id: NodeId,
    ) -> Result<BTreeSet<NodeId>, StillMember> {
        let st = self.system.status();
        let mut voters: BTreeSet<NodeId> = st.voters.iter().copied().collect();
        if !voters.remove(&id) {
            return Ok(voters);
        }
        if voters.is_empty() {
            return Err(StillMember::NotNow("it is the last voter"));
        }
        let learners: Vec<NodeId> = self.sys(|s| {
            let others = st.learners.iter().copied().filter(|l| *l != id);
            others.filter(|l| s.replica_node(l).is_some()).collect()
        });
        let caught_up_by = self.leave_deadline();
        // Through the log as it is now, not by its lag alone.
        let through = self.system.metrics().last_log_index;
        let mut behind = Vec::new();
        for l in learners {
            if voters.len() >= SYSTEM_VOTERS {
                break;
            }
            match self.system.wait_caught_up(l, through, caught_up_by).await {
                Ok(()) => {
                    let _new = voters.insert(l);
                }
                Err(e) => behind.push(format!("{l} ({e})")),
            }
        }
        if voters.len() < SYSTEM_VOTERS && !behind.is_empty() {
            return Err(StillMember::LearnersBehind(behind.join(", ")));
        }
        #[cfg(feature = "testing")]
        crate::testing::removal_parked(
            &self.config.public_url,
            crate::testing::RemovalStep::VotersChosen,
        )
        .await;
        Ok(voters)
    }

    /// The members of `g` that answer this leader, itself among them. While `enough` do not, they
    /// are asked, as a quiet group's leader does not by itself, and given two heartbeats.
    pub(super) async fn answering(
        &self,
        g: &Group<SystemMachine>,
        enough: impl Fn(&BTreeSet<NodeId>) -> bool,
    ) -> BTreeSet<NodeId> {
        for _ in 0..2 {
            let answering = g.answering();
            if enough(&answering) {
                return answering;
            }
            // A stopped core has no members that answer.
            let _asked = g.raft().trigger().heartbeat().await;
            tokio::time::sleep(Duration::from_millis(self.config.raft.heartbeat_ms)).await;
        }
        g.answering()
    }

    /// The system group's members that do not answer this leader ([`Node::answering`]).
    pub(crate) async fn silent_members(&self) -> Vec<NodeId> {
        if !self.sys_caught_up().await {
            return Vec::new();
        }
        let members: BTreeSet<NodeId> = self.system_members().into_iter().collect();
        let answering = self.answering(&self.system, |a| members.is_subset(a)).await;
        members.difference(&answering).copied().collect()
    }

    /// Refused unless most of `voters` answer in the system group ([`Node::most_answer`]).
    pub(crate) async fn can_go_on_with(
        &self,
        voters: &BTreeSet<NodeId>,
    ) -> Result<(), StillMember> {
        let most = self.most_answer(&self.system, voters).await;
        most.map_err(StillMember::VotersSilent)
    }

    /// Whether most of `voters` answer this leader of `g` ([`Node::answering`]); else those that
    /// do not.
    pub(super) async fn most_answer(
        &self,
        g: &Group<SystemMachine>,
        voters: &BTreeSet<NodeId>,
    ) -> Result<(), Vec<NodeId>> {
        let most = |a: &BTreeSet<NodeId>| crate::membership::live_majority(voters, a);
        let answering = self.answering(g, most).await;
        if most(&answering) {
            Ok(())
        } else {
            Err(voters.difference(&answering).copied().collect())
        }
    }

    /// Until when a node's leaving of the system group is waited for, each of its steps.
    pub(crate) fn leave_deadline(&self) -> calimero_log::Deadline {
        #[cfg(feature = "testing")]
        if let Some(wait) = crate::testing::leave_wait_override(&self.config.public_url) {
            return tokio::time::Instant::now() + wait;
        }
        system_write_deadline()
    }

    /// Take `id` out of the system group, leaving `voters` ([`Node::system_voters_without`]).
    /// A voter change keeps every learner, so a learner is removed as one.
    pub(crate) async fn leave_system_group(
        &self,
        id: NodeId,
        voters: BTreeSet<NodeId>,
    ) -> Result<(), StillMember> {
        self.can_go_on_with(&voters).await?;
        // Bounded: a joint change needs a majority of the old voters and of the new, so it is
        // waited for until the deadline.
        let deadline = self.leave_deadline();
        let left = if self.system.status().learners.contains(&id) {
            self.system.remove_learners([id].into(), deadline).await
        } else {
            self.system.change_voters(voters, deadline).await
        };
        left.map_err(StillMember::NotChanged)
    }
}

#[cfg(test)]
mod removal_passes_tests {
    use super::{RemovalPasses, REMOVAL_WARN_EVERY};

    /// What waits is logged at first and then once in each [`REMOVAL_WARN_EVERY`], each apart.
    #[test]
    fn a_wait_is_logged_again_only_after_a_while() {
        let mut passes = RemovalPasses::default();
        assert!(passes.warns(None));
        assert!(!passes.warns(None));
        assert!(passes.warns(Some(3)), "a node's removal is another matter");
        let long_ago = tokio::time::Instant::now() - REMOVAL_WARN_EVERY;
        let _was = passes.warned.insert(None, long_ago);
        assert!(passes.warns(None));
        assert!(!passes.warns(None) && !passes.warns(Some(3)));
    }
}
