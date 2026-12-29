//! Quiet groups: an idle Raft group stops heartbeating until someone writes to it
//! ([design note](https://github.com/calimero-network/core/blob/master/docs/design/quiet-groups.md)).
//!
//! A leader whose group's log has not grown for [`QUIET_AFTER`] ticks, applied in full and
//! matched by every follower, sends each follower a [`QuietNotice`], once it knows when that
//! follower started (else it asks with an [`AliveNotice`] first). A follower that holds the
//! same leader, term and last index turns the group's elections off and answers yes; once every
//! follower has, the leader's tick skips the group. Any other message for the group wakes it
//! where it arrives (elections back on), and the leader's tick wakes it when its log grows, its
//! core stops or it no longer leads (telling the followers with a [`WakeNotice`]).
//!
//! Who notices a dead leader: a node that leads quiet groups sends each of their other members
//! one [`AliveNotice`] per tick, whatever the number of groups. A follower that hears nothing
//! from a quiet group's leader for an election timeout wakes every group that node quieted, and
//! its elections run as usual. A node's [`AliveNotice`] carries when it started: a leader that
//! sees a follower restarted wakes the groups they share (heartbeats reach it before its
//! election timer fires), and a follower that sees a leader restarted wakes the groups it
//! quieted.
//!
//! Safety is Raft's own: a quiet group commits and elects as any other once traffic resumes.
//! Off (`Engine::set_quiet`) until the node's cluster version brings it, since an earlier
//! release cannot decode these messages.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::network::{RpcRequest, RpcResponse, Transport};
use crate::types::{GroupId, NodeId};
use crate::{RpcTarget, MAX_HEARTBEATS_PER_BATCH};

/// How many ticks a led group's log must stay the same before its leader quiets it (2 s on
/// the default 200 ms tick): a group written to now and then keeps heartbeating between writes.
pub const QUIET_AFTER: u32 = 10;

/// The group id an [`AliveNotice`] travels under: it is about a node, not a group, and no group
/// takes this id (group ids are app, system, tenant and session ids, all below it).
pub const ALIVE_GROUP: GroupId = 0;

/// A leader's notice that its group is idle: at `term`, its log ends at `index` and every
/// follower holds it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuietNotice {
    pub leader: NodeId,
    pub term: u64,
    pub index: u64,
}

/// A leader's notice that its quiet group is quiet no longer (its core stopped, or it no longer
/// leads): the followers turn elections back on.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WakeNotice {
    pub leader: NodeId,
}

/// A node's notice that it lives, sent once a tick to every other member of the quiet groups it
/// leads, and to a follower before its first [`QuietNotice`]; `started` is when it started (ms
/// since the epoch), so a restart shows.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AliveNotice {
    pub from: NodeId,
    pub started: u64,
}

/// What [`Quiet`] reads of a group on its tick (`RpcTarget::quiet_view`).
#[derive(Clone, Debug, Default)]
pub(crate) struct View {
    pub is_leader: bool,
    pub stopped: bool,
    pub leader: Option<NodeId>,
    pub term: u64,
    pub last_log: Option<u64>,
    pub applied: u64,
    /// The other members (voters and learners) with their addresses.
    pub members: Vec<(NodeId, String)>,
    /// On a leader: each follower's matched index.
    pub matched: BTreeMap<NodeId, Option<u64>>,
}

impl View {
    /// A leader whose followers all hold its whole log, which it applied.
    fn caught_up(&self) -> Option<u64> {
        let last = self.last_log?;
        let all = self
            .members
            .iter()
            .all(|(id, _)| self.matched.get(id).copied().flatten() == Some(last));
        (self.is_leader && !self.stopped && self.applied >= last && all).then_some(last)
    }
}

/// What the ticker does with a group this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Send its heartbeats.
    Tick,
    /// None: the group is quiet, or this node does not lead it.
    Skip,
}

/// A quiet group this node leads.
struct Led {
    term: u64,
    index: u64,
    members: Vec<(NodeId, String)>,
}

/// A quiet notice out to a group's followers.
struct Pending {
    term: u64,
    index: u64,
    members: Vec<(NodeId, String)>,
    /// Sent to the followers (the next `after_tick` sends it otherwise).
    sent: bool,
    /// Answers still to come.
    waiting: usize,
    refused: bool,
}

#[derive(Default)]
struct State {
    /// Leader side: the groups quiet here, and how long each awake one has been idle.
    led: HashMap<GroupId, Led>,
    idle: HashMap<GroupId, (Option<u64>, u32)>,
    pending: HashMap<GroupId, Pending>,
    /// When each peer said it started (its last [`AliveNotice`] answer).
    peer_started: HashMap<NodeId, u64>,
    /// Follower side: the groups quiet here, by their leader.
    by: HashMap<GroupId, NodeId>,
    /// When each leader of a group quiet here was last heard, and when it said it started.
    heard: HashMap<NodeId, (Instant, Option<u64>)>,
}

/// One engine's quiet groups ([module docs](self)).
pub(crate) struct Quiet {
    node: NodeId,
    started: u64,
    enabled: AtomicBool,
    state: Mutex<State>,
}

impl Quiet {
    #[must_use]
    pub(crate) fn new(node: NodeId) -> Self {
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        Self {
            node,
            started,
            enabled: AtomicBool::new(false),
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub(crate) fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Turn quieting on or off. Off, the groups this node quieted heartbeat again from the
    /// next tick (their followers wake on it); a follower's quiet groups wake as messages come.
    pub(crate) fn set_enabled(&self, on: bool) {
        if !self.enabled.swap(on, Ordering::Relaxed) || on {
            return;
        }
        let mut s = self.state();
        s.led.clear();
        s.pending.clear();
        s.idle.clear();
    }

    /// The groups quiet here: as their leader, and as a follower.
    #[must_use]
    pub(crate) fn counts(&self) -> (usize, usize) {
        let s = self.state();
        (s.led.len(), s.by.len())
    }

    /// Whether this node holds `group` quiet, as leader or follower.
    #[must_use]
    pub(crate) fn is_quiet(&self, group: GroupId) -> bool {
        let s = self.state();
        s.led.contains_key(&group) || s.by.contains_key(&group)
    }

    /// The ticker's decision for `group` ([`Decision`]). A leader's idle, caught-up group gets
    /// its quiet notices sent; a quiet one whose log grew, whose core stopped or whose
    /// leadership moved wakes (the followers told when it no longer leads).
    pub(crate) fn on_tick(
        self: &Arc<Self>,
        group: GroupId,
        target: &dyn RpcTarget,
        transport: &Arc<dyn Transport>,
    ) -> Decision {
        if !self.enabled() {
            return Decision::Tick;
        }
        let view = &target.quiet_view(false);
        let mut s = self.state();
        if let Some(led) = s.led.get(&group) {
            let same = view.is_leader
                && !view.stopped
                && view.term == led.term
                && view.last_log == Some(led.index);
            if same {
                return Decision::Skip;
            }
            let led = s.led.remove(&group);
            let _idle = s.idle.remove(&group);
            if !view.is_leader || view.stopped {
                if let Some(led) = led {
                    drop(s);
                    self.wake_followers(group, &led.members, transport);
                }
            }
            return Decision::Tick;
        }
        if !view.is_leader || view.stopped {
            let _idle = s.idle.remove(&group);
            // A follower has no heartbeat to send; a stopped core cannot send one.
            return Decision::Skip;
        }
        let entry = s.idle.entry(group).or_insert((view.last_log, 0));
        if entry.0 == view.last_log {
            entry.1 = entry.1.saturating_add(1);
        } else {
            *entry = (view.last_log, 0);
        }
        let idle_for = entry.1;
        if idle_for < QUIET_AFTER || s.pending.contains_key(&group) {
            return Decision::Tick;
        }
        drop(s);
        let view = &target.quiet_view(true);
        let Some(index) = view.caught_up() else {
            return Decision::Tick;
        };
        let mut s = self.state();
        if s.pending.contains_key(&group) || s.led.contains_key(&group) {
            return Decision::Tick;
        }
        if view.members.is_empty() {
            // A group of one has nobody to tell and no election to hold off.
            s.led.insert(
                group,
                Led {
                    term: view.term,
                    index,
                    members: Vec::new(),
                },
            );
            return Decision::Skip;
        }
        let _prev = s.pending.insert(
            group,
            Pending {
                term: view.term,
                index,
                members: view.members.clone(),
                sent: false,
                waiting: view.members.len(),
                refused: false,
            },
        );
        Decision::Tick
    }

    /// After the ticker has gone through every group: send the quiet notices `on_tick` set up
    /// (in batches per peer), an [`AliveNotice`] to every member of a group quiet here as
    /// leader, and wake the groups quiet here as follower whose leader went silent for
    /// `timeout`. `targets` finds a hosted group.
    pub(crate) fn after_tick(
        self: &Arc<Self>,
        transport: &Arc<dyn Transport>,
        timeout: Duration,
        targets: &HashMap<GroupId, Arc<dyn RpcTarget>>,
    ) {
        let enabled = self.enabled();
        let (notices, peers, silent) = {
            let mut s = self.state();
            // A group no longer hosted here (removed, or the engine shut down) is quiet here no
            // longer: an `Alive` speaks only for groups this node still runs, so a stopped
            // engine's followers stop hearing it and elect.
            s.led.retain(|g, _| targets.contains_key(g));
            s.pending.retain(|g, _| targets.contains_key(g));
            s.idle.retain(|g, _| targets.contains_key(g));
            s.by.retain(|g, _| targets.contains_key(g));
            let mut notices: HashMap<NodeId, (String, Vec<(GroupId, QuietNotice)>)> =
                HashMap::new();
            for (group, p) in &mut s.pending {
                if p.sent || !enabled {
                    continue;
                }
                p.sent = true;
                for (id, addr) in &p.members {
                    notices
                        .entry(*id)
                        .or_insert_with(|| (addr.clone(), Vec::new()))
                        .1
                        .push((
                            *group,
                            QuietNotice {
                                leader: self.node,
                                term: p.term,
                                index: p.index,
                            },
                        ));
                }
            }
            let mut peers: HashMap<NodeId, String> = HashMap::new();
            for led in s.led.values().filter(|_| enabled) {
                for (id, addr) in &led.members {
                    let _prev = peers.entry(*id).or_insert_with(|| addr.clone());
                }
            }
            let now = Instant::now();
            let leaders: HashSet<NodeId> = s.by.values().copied().collect();
            let silent: Vec<NodeId> = leaders
                .into_iter()
                .filter(|l| {
                    s.heard
                        .get(l)
                        .is_none_or(|(at, _)| now.duration_since(*at) > timeout)
                })
                .collect();
            (notices, peers, silent)
        };
        for leader in silent {
            self.wake_quieted_by(leader, targets);
        }
        for (peer, (addr, items)) in notices {
            for chunk in items.chunks(MAX_HEARTBEATS_PER_BATCH) {
                let (this, transport, addr, chunk) = (
                    Arc::clone(self),
                    Arc::clone(transport),
                    addr.clone(),
                    chunk.to_vec(),
                );
                drop(tokio::spawn(async move {
                    // Known before its groups are quiet, so that a restart from then on shows.
                    let known = this.state().peer_started.contains_key(&peer);
                    let known = known || this.say_alive(peer, addr.clone(), &transport).await;
                    let groups: Vec<GroupId> = chunk.iter().map(|(g, _)| *g).collect();
                    let items = chunk
                        .into_iter()
                        .map(|(g, n)| (g, RpcRequest::Quiet(n)))
                        .collect();
                    let answers = if known {
                        transport.send_batch(peer, addr, items).await.ok()
                    } else {
                        None
                    };
                    for (i, group) in groups.into_iter().enumerate() {
                        let yes = matches!(
                            answers.as_ref().and_then(|a| a.get(i)),
                            Some(Ok(RpcResponse::Quiet(true)))
                        );
                        this.answered(group, yes);
                    }
                }));
            }
        }
        for (peer, addr) in peers {
            let (this, transport) = (Arc::clone(self), Arc::clone(transport));
            drop(tokio::spawn(async move {
                let _answered = this.say_alive(peer, addr, &transport).await;
            }));
        }
    }

    /// Send `peer` this node's [`AliveNotice`] and note when it says it started; whether it
    /// answered.
    async fn say_alive(&self, peer: NodeId, addr: String, transport: &Arc<dyn Transport>) -> bool {
        let alive = RpcRequest::Alive(AliveNotice {
            from: self.node,
            started: self.started,
        });
        let answer = transport.send(peer, addr, ALIVE_GROUP, alive).await;
        let Ok(RpcResponse::Alive { started }) = answer else {
            return false;
        };
        self.peer_started(peer, started);
        true
    }

    /// One follower's answer to a group's quiet notice; the group goes quiet once every
    /// follower said yes, unless one refused or the group woke meanwhile.
    fn answered(&self, group: GroupId, yes: bool) {
        let mut s = self.state();
        let Some(p) = s.pending.get_mut(&group) else {
            return;
        };
        p.refused |= !yes;
        p.waiting = p.waiting.saturating_sub(1);
        if p.waiting > 0 {
            return;
        }
        let Some(p) = s.pending.remove(&group) else {
            return;
        };
        if p.refused {
            // A follower behind, or one that knows another leader: ask again after another
            // `QUIET_AFTER` idle ticks, not every tick.
            if let Some(idle) = s.idle.get_mut(&group) {
                idle.1 = 0;
            }
            return;
        }
        let still_idle = s
            .idle
            .get(&group)
            .is_some_and(|(last, _)| *last == Some(p.index));
        if still_idle {
            let _prev = s.led.insert(
                group,
                Led {
                    term: p.term,
                    index: p.index,
                    members: p.members,
                },
            );
        }
    }

    /// A peer's answer to this node's [`AliveNotice`]: a peer that started again since it
    /// last answered wakes the groups quiet here that it follows, so their heartbeats reach
    /// its newly started cores before their election timers fire, and refuses the quiet notices
    /// still waiting for answers.
    fn peer_started(&self, peer: NodeId, started: u64) {
        let mut s = self.state();
        let before = s.peer_started.insert(peer, started);
        if before.is_some_and(|b| b != started) {
            let follows = |members: &[(NodeId, String)]| members.iter().any(|(id, _)| *id == peer);
            s.led.retain(|_, led| !follows(&led.members));
            for p in s.pending.values_mut() {
                p.refused |= follows(&p.members);
            }
        }
    }

    /// Tell `members` that `group` is quiet no longer.
    fn wake_followers(
        &self,
        group: GroupId,
        members: &[(NodeId, String)],
        transport: &Arc<dyn Transport>,
    ) {
        let wake = WakeNotice { leader: self.node };
        for (id, addr) in members {
            let (transport, addr, id) = (Arc::clone(transport), addr.clone(), *id);
            drop(tokio::spawn(async move {
                let _answer = transport
                    .send(id, addr, group, RpcRequest::Wake(wake))
                    .await;
            }));
        }
    }

    /// Follower side: wake every group quiet here by `leader` (elections back on).
    fn wake_quieted_by(&self, leader: NodeId, targets: &HashMap<GroupId, Arc<dyn RpcTarget>>) {
        let groups: Vec<GroupId> = {
            let mut s = self.state();
            let groups: Vec<GroupId> =
                s.by.iter()
                    .filter(|(_, l)| **l == leader)
                    .map(|(g, _)| *g)
                    .collect();
            for g in &groups {
                let _gone = s.by.remove(g);
            }
            let _gone = s.heard.remove(&leader);
            groups
        };
        for g in groups {
            if let Some(t) = targets.get(&g) {
                t.set_elect(true);
            }
        }
    }

    /// Follower side: `request` for `group` arrived. Any message from a quiet group's leader
    /// counts as hearing it. An empty append from that leader (a read-index confirm: its log
    /// did not grow, and it keeps the group quiet) leaves the group quiet; anything else (an
    /// append with entries, a vote, a snapshot, another sender) wakes it.
    pub(crate) fn touch(&self, group: GroupId, request: &RpcRequest, target: &dyn RpcTarget) {
        let sender = request.sender();
        let confirm = matches!(request, RpcRequest::Append(a) if a.entries.is_empty());
        let woke = {
            let mut s = self.state();
            if let Some(from) = sender {
                if let Some(h) = s.heard.get_mut(&from) {
                    h.0 = Instant::now();
                }
            }
            match s.by.get(&group) {
                None => false,
                Some(leader) if confirm && sender == Some(*leader) => false,
                Some(_) => s.by.remove(&group).is_some(),
            }
        };
        if woke {
            target.set_elect(true);
        }
    }

    /// Follower side: a leader's quiet notice for `group`. Yes only for the leader and term this
    /// node knows, at the last index it holds, while quieting is on here.
    pub(crate) fn quiet_notice(
        &self,
        group: GroupId,
        n: QuietNotice,
        target: &dyn RpcTarget,
    ) -> RpcResponse {
        if !self.enabled() {
            return RpcResponse::Quiet(false);
        }
        let view = target.quiet_view(false);
        let agrees = !view.is_leader
            && !view.stopped
            && view.leader == Some(n.leader)
            && view.term == n.term
            && view.last_log == Some(n.index);
        if !agrees {
            return RpcResponse::Quiet(false);
        }
        target.set_elect(false);
        let mut s = self.state();
        let _prev = s.by.insert(group, n.leader);
        let heard = s.heard.entry(n.leader).or_insert((Instant::now(), None));
        heard.0 = Instant::now();
        RpcResponse::Quiet(true)
    }

    /// Follower side: a leader's wake notice for `group`.
    pub(crate) fn wake_notice(
        &self,
        group: GroupId,
        n: WakeNotice,
        target: &dyn RpcTarget,
    ) -> RpcResponse {
        let woke = {
            let mut s = self.state();
            if s.by.get(&group) == Some(&n.leader) {
                s.by.remove(&group).is_some()
            } else {
                false
            }
        };
        if woke {
            target.set_elect(true);
        }
        RpcResponse::Quiet(true)
    }

    /// A node's [`AliveNotice`]: it counts as hearing that node; one that started again since
    /// wakes every group it quieted here. Answers when this node started.
    pub(crate) fn alive_notice(
        &self,
        n: AliveNotice,
        targets: &HashMap<GroupId, Arc<dyn RpcTarget>>,
    ) -> RpcResponse {
        let restarted = {
            let mut s = self.state();
            let entry = s
                .heard
                .entry(n.from)
                .or_insert((Instant::now(), Some(n.started)));
            entry.0 = Instant::now();
            let restarted = entry.1.is_some_and(|b| b != n.started);
            entry.1 = Some(n.started);
            restarted
        };
        if restarted {
            self.wake_quieted_by(n.from, targets);
        }
        RpcResponse::Alive {
            started: self.started,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leader_view(last: u64) -> View {
        View {
            is_leader: true,
            leader: Some(1),
            term: 3,
            last_log: Some(last),
            applied: last,
            members: vec![(2, "b".into()), (3, "c".into())],
            matched: BTreeMap::from([(2, Some(last)), (3, Some(last))]),
            ..View::default()
        }
    }

    #[test]
    fn a_group_is_caught_up_only_when_every_follower_matched_its_last_index() {
        let mut v = leader_view(9);
        assert_eq!(v.caught_up(), Some(9));
        let _prev = v.matched.insert(3, Some(8));
        assert_eq!(v.caught_up(), None, "a follower behind");
        let mut v = leader_view(9);
        v.applied = 8;
        assert_eq!(v.caught_up(), None, "not applied here");
        let mut v = leader_view(9);
        v.is_leader = false;
        assert_eq!(v.caught_up(), None, "not the leader");
    }

    #[test]
    fn a_follower_that_restarts_while_its_group_waits_for_answers_keeps_it_awake() {
        for (now, quiet_after) in [(100, true), (200, false)] {
            let quiet = Quiet::new(1);
            quiet.peer_started(2, 100);
            {
                let mut s = quiet.state();
                let _prev = s.idle.insert(7, (Some(9), QUIET_AFTER));
                let pending = Pending {
                    term: 3,
                    index: 9,
                    members: leader_view(9).members,
                    sent: true,
                    waiting: 2,
                    refused: false,
                };
                let _prev = s.pending.insert(7, pending);
            }
            quiet.answered(7, true);
            quiet.peer_started(2, now);
            quiet.answered(7, true);
            assert_eq!(quiet.is_quiet(7), quiet_after, "started at {now}");
        }
    }

    #[test]
    fn a_peers_restart_wakes_only_its_groups_and_the_same_answer_again_none() {
        let quiet = Quiet::new(1);
        quiet.peer_started(2, 100);
        for (group, peer) in [(1, 2), (2, 2), (3, 3)] {
            let led = Led {
                term: 1,
                index: 1,
                members: vec![(peer, String::new())],
            };
            let _prev = quiet.state().led.insert(group, led);
        }
        let awake = || (1..=3).filter(|g| !quiet.is_quiet(*g)).collect::<Vec<_>>();
        quiet.peer_started(2, 100);
        assert_eq!(awake(), [0; 0], "the same start");
        quiet.peer_started(2, 200);
        assert_eq!(awake(), [1, 2], "it restarted");
    }
}
