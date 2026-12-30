//! What a node does with the groups it leads before it stops
//! ([Handing leadership on](https://calimero-network.github.io/core/protocol/replication/#handing-leadership-on)).

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use calimero_log::{Group, Machine, NodeId};
use futures_util::future::{join_all, BoxFuture};
use futures_util::FutureExt as _;
use tokio::sync::Semaphore;
use tokio::time::Instant;
use tracing::{debug, info};

use super::Node;

const PEER_ANSWERS_WITHIN: Duration = Duration::from_millis(300);
pub(super) const ALL_WITHIN: Duration = Duration::from_secs(3);
const SYSTEM_WITHIN: Duration = Duration::from_secs(1); // The last part of `ALL_WITHIN`
const NEW_LEADER_WITHIN: Duration = Duration::from_secs(1);
const ASKED_AT_ONCE: usize = 16; // A burst of new leaders' votes delays the other groups' answers

/// What became of a group's lead.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Lead {
    /// Another node leads it.
    HandedOn,
    /// A voter was asked to lead it, and this node did not hear that it does.
    Asked,
    /// Left to an election.
    Left,
}

/// Hands `group`'s lead to one of the voters [`Node::fit_to_lead`] names, in its order.
/// A second voter is tried only while none was asked, and each leaves the ones after it their share
/// of the time. The wait for the new leader holds no place in `asking`.
pub(super) async fn hand_on<M: Machine>(
    node: &Node,
    group: Arc<Group<M>>,
    answering: &BTreeSet<NodeId>,
    turn: usize,
    asking: &Semaphore,
    until: Instant,
) -> Lead {
    let voters = group.counted_voters();
    if !crate::membership::live_majority(&voters, answering) {
        return Lead::Left;
    }
    let ask = async {
        let _place = asking.acquire().await.ok()?;
        let fit = node.fit_to_lead(&group, voters.into_iter().collect(), answering, turn);
        let mut left = u32::try_from(fit.len()).unwrap_or(u32::MAX);
        for to in fit {
            let now = Instant::now();
            let share = until.saturating_duration_since(now) / left;
            left -= 1;
            match group.transfer_leader(to, now + share).await {
                Ok(term) => return Some(term),
                Err(e) => debug!(group = group.id(), to, error = %e, "the lead was not handed on"),
            }
        }
        None
    };
    let Ok(Some(term)) = tokio::time::timeout_at(until, ask).await else {
        return Lead::Left;
    };
    let heard_by = until.min(Instant::now() + NEW_LEADER_WITHIN);
    match group.led_by_another(term, heard_by).await {
        Ok(_) => Lead::HandedOn,
        Err(_) => Lead::Asked,
    }
}

impl Node {
    /// The `voters` of `group`, which this node leads, that can be asked to lead it: those in
    /// `answering` that are not struck from the fleet, the one furthest along first, equal ones from
    /// the `turn`th on.
    pub(super) fn fit_to_lead<M: Machine>(
        &self,
        group: &Group<M>,
        mut voters: Vec<NodeId>,
        answering: &BTreeSet<NodeId>,
        turn: usize,
    ) -> Vec<NodeId> {
        voters.retain(|v| *v != self.config.node_id && answering.contains(v));
        self.sys(|s| voters.retain(|v| !s.fleet.removed_nodes.contains(v)));
        let first = turn % voters.len().max(1);
        voters.rotate_left(first);
        let replication = group.metrics().replication.unwrap_or_default();
        let holds = |v: &NodeId| replication.get(v).cloned().flatten().map(|l| l.index);
        voters.sort_by_key(|v| Reverse(holds(v)));
        voters
    }

    /// Hands every group this node leads to a voter that answers, the system group last, within
    /// [`ALL_WITHIN`] for all of them; from here on this node takes no lead. A group whose leader
    /// just goes away takes no write until an election.
    pub(crate) async fn hand_leads_on(&self) {
        let started = Instant::now();
        self.engine.take_no_lead();
        let until = started + ALL_WITHIN;
        let mut apps: Vec<_> = {
            let apps = self.apps.read();
            let apps = apps.unwrap_or_else(std::sync::PoisonError::into_inner);
            apps.values().cloned().collect()
        };
        let mut families = self.hosted_sessions();
        {
            let tenants = self.tenants.read();
            let tenants = tenants.unwrap_or_else(std::sync::PoisonError::into_inner);
            families.extend(tenants.values().cloned());
        }
        apps.retain(|g| g.status().is_leader);
        families.retain(|g| g.status().is_leader);
        let leads_system = self.system.status().is_leader;
        if apps.is_empty() && families.is_empty() && !leads_system {
            return;
        }
        let answering = &self.peers_answering().await;
        let at_once = ASKED_AT_ONCE;
        #[cfg(feature = "testing")]
        let at_once = crate::testing::asked_at_once(&self.config.public_url).unwrap_or(at_once);
        let asking = &Semaphore::new(at_once);
        let others_until = until - SYSTEM_WITHIN;
        let mut handing: Vec<(bool, BoxFuture<'_, Lead>)> = Vec::new();
        for (turn, g) in families.into_iter().enumerate() {
            let quiet = self.engine.is_quiet(g.id());
            let asked = hand_on(self, g, answering, turn, asking, others_until);
            handing.push((quiet, asked.boxed()));
        }
        for (turn, g) in apps.into_iter().enumerate() {
            let quiet = self.engine.is_quiet(g.id());
            let asked = hand_on(self, g, answering, turn, asking, others_until);
            handing.push((quiet, asked.boxed()));
        }
        // Those in use first: a group that nobody uses misses its leader least.
        handing.sort_by_key(|(quiet, _)| *quiet);
        let mut leads = join_all(handing.into_iter().map(|(_, asked)| asked)).await;
        if leads_system {
            leads.push(hand_on(self, Arc::clone(&self.system), answering, 0, asking, until).await);
        }
        let count = |of| leads.iter().filter(|l| **l == of).count();
        info!(
            handed_on = count(Lead::HandedOn),
            asked = count(Lead::Asked),
            left = count(Lead::Left),
            took_ms = started.elapsed().as_millis(),
            "handed on the groups led here"
        );
        #[cfg(feature = "testing")]
        crate::testing::handed_on(&self.config.public_url, started.elapsed());
    }

    /// This node and the members of the system group that answer now.
    async fn peers_answering(&self) -> BTreeSet<NodeId> {
        let me = self.config.node_id;
        let peers = self.system_members().into_iter().filter(|id| *id != me);
        let asked = peers.map(|id| async move {
            let addr = self.system.member_addr(id)?;
            let url = format!("{}/health", addr.trim_end_matches('/'));
            let answer = self.http.get(url).timeout(PEER_ANSWERS_WITHIN).send().await;
            answer.is_ok_and(|r| r.status().is_success()).then_some(id)
        });
        let answered = join_all(asked).await;
        answered.into_iter().flatten().chain([me]).collect()
    }
}
