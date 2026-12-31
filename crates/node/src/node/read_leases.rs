//! The read leases of the groups hosted here, and the checks of the voters' clock sources that
//! allow them
//! ([Strong views use a lease](https://calimero-network.github.io/core/protocol/reads/#strong-views-use-a-lease)).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use calimero_log::{lease_clock, Group, LeaseTime, Machine, NodeId, ReadLease};
use serde_json::json;
use tracing::{info, warn};

use super::Node;
use crate::system::SystemMachine;
use crate::types::NodeRecord;

/// How often a node asks each other node that can vote for its clock source.
pub const CLOCK_ASK_EVERY: Duration = Duration::from_secs(60);

/// How long an answer about a clock source counts, from when it was asked for.
pub const CLOCK_ANSWER_LASTS: Duration = Duration::from_secs(90);

/// A node asked for its clock source, as it was registered and reached then.
#[derive(Debug, PartialEq, Eq)]
struct ClockPeer {
    addr: String,
    epoch: Option<u64>, // a node registered again may be another machine
}

#[derive(Debug)]
pub(super) struct ClockAnswer {
    of: ClockPeer,
    tsc: Option<bool>, // `None`: it did not answer
    asked: LeaseTime,
}

/// The registered nodes that can vote in an app group: the replica nodes, and any an app names.
fn app_group_voters(m: &SystemMachine) -> impl Iterator<Item = &NodeRecord> {
    (m.state.fleet.nodes.values())
        .filter(|n| m.state.replica_node(&n.id).is_some() || m.apps_on(n.id).next().is_some())
}

/// Whether this node's clock source is the CPU's own time-stamp counter (`tsc`): under TDX the
/// host cannot change its rate, while a paravirtual clock (`kvm-clock`) is the host's to set.
/// The read lease (`Config::app_read_lease`) is on by default only then.
pub(crate) fn trusted_clock(public_url: &str) -> bool {
    // A test gives each node of an in-process cluster its own (`testing::report_clock_source`).
    #[cfg(feature = "testing")]
    if let Some(source) = crate::testing::reported_clock_source(public_url) {
        return source == "tsc";
    }
    #[cfg(not(feature = "testing"))]
    let _ = public_url;
    std::fs::read_to_string("/sys/devices/system/clocksource/clocksource0/current_clocksource")
        .is_ok_and(|s| s.trim() == "tsc")
}

impl Node {
    /// Whether this node's app groups serve strong reads from a lease now: as the operator set
    /// it, or on `auto` while [`Node::clocks_trusted`] and the group's own voters are too.
    pub(super) fn app_read_lease_now(&self) -> ReadLease {
        match self.app_read_lease {
            Some(on) => on.into(),
            None if self.clocks_trusted() => self.lease_among_trusted(),
            None => ReadLease::Off,
        }
    }

    /// Whether the tenant and session groups serve their read index from a lease now: on `auto`
    /// only, since an operator's `on` accepts the clocks for app data, not for who has access.
    fn family_read_lease_now(&self) -> ReadLease {
        match self.app_read_lease {
            Some(_) => ReadLease::Off,
            None => self.lease_among_trusted(),
        }
    }

    /// A lease for each group whose voters all run on `tsc`, by an answer that still counts.
    fn lease_among_trusted(&self) -> ReadLease {
        let lasts = self.clock_answer_lasts();
        let known = self
            .clock_sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let peers = known.iter().filter(|(_, a)| a.tsc == Some(true));
        let mut trusted: BTreeMap<NodeId, LeaseTime> =
            peers.map(|(id, a)| (*id, a.asked + lasts)).collect();
        let now = lease_clock().filter(|_| trusted_clock(&self.config.public_url));
        if let Some(now) = now {
            let _new = trusted.insert(self.config.node_id, now + lasts);
        }
        ReadLease::Among(Arc::new(trusted))
    }

    fn clock_answer_lasts(&self) -> Duration {
        #[cfg(feature = "testing")]
        if let Some(lasts) = crate::testing::clock_answer_lasts(&self.config.public_url) {
            return lasts;
        }
        CLOCK_ANSWER_LASTS
    }

    /// The other nodes whose clocks count, each as it is registered and reached now:
    /// [`app_group_voters`], and every voter of a group led here, which a node removed from the
    /// fleet can still be.
    fn clock_peers(&self) -> BTreeMap<NodeId, ClockPeer> {
        fn voters<M: Machine>(groups: &[Arc<Group<M>>], ids: &mut BTreeSet<NodeId>) {
            for g in groups.iter().filter(|g| g.status().is_leader) {
                ids.extend(g.counted_voters());
            }
        }
        let mut ids: BTreeSet<NodeId> =
            self.sys_machine(|m| app_group_voters(m).map(|n| n.id).collect());
        voters(&self.family_groups(), &mut ids);
        voters(&self.app_groups(), &mut ids);
        let _me = ids.remove(&self.config.node_id);
        let reached = ids.into_iter().filter_map(|id| {
            let epoch = self.sys(|s| s.fleet.node_epoch.get(&id).copied());
            let addr = self.replica_addr(id)?;
            Some((id, ClockPeer { addr, epoch }))
        });
        reached.collect()
    }

    /// Whether this node and all of [`app_group_voters`] run on `tsc`, whose rate no host sets:
    /// the leader's clock times the lease, each other voter's its refusal to vote.
    fn clocks_trusted(&self) -> bool {
        self.untrusted_clocks().is_empty()
    }

    /// The nodes [`Node::clocks_trusted`] fails on, each with the `reason` label of
    /// `calimero_read_lease_blocked`.
    fn untrusted_clocks(&self) -> BTreeMap<NodeId, &'static str> {
        let me = self.config.node_id;
        let nodes: Vec<NodeId> = self.sys_machine(|m| app_group_voters(m).map(|n| n.id).collect());
        let (now, lasts) = (lease_clock(), self.clock_answer_lasts());
        let known = self
            .clock_sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut untrusted: BTreeMap<NodeId, &'static str> = nodes
            .into_iter()
            .filter(|id| *id != me)
            .map(|id| {
                let answer = known.get(&id);
                let answer = answer.filter(|a| now.is_some_and(|now| now < a.asked + lasts));
                (id, answer.and_then(|a| a.tsc))
            })
            .filter_map(|(id, tsc)| match tsc {
                Some(true) => None,
                Some(false) => Some((id, "other_clock_source")),
                None => Some((id, "no_answer")),
            })
            .collect();
        if !trusted_clock(&self.config.public_url) {
            let _prev = untrusted.insert(me, "other_clock_source");
        }
        untrusted
    }

    /// Keep what blocks the `auto` leases of app groups now for `/metrics`; logged when whether
    /// they are on differs from the last pass.
    fn note_lease_blockers(&self) {
        let blockers = self.untrusted_clocks();
        let on = blockers.is_empty();
        let before = self
            .lease_blockers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(blockers.clone());
        if before.as_ref().map(BTreeMap::is_empty) == Some(on) {
            return;
        }
        if on {
            let nodes: Vec<NodeId> = before.unwrap_or_default().into_keys().collect();
            info!(was_blocked_by = ?nodes, "app groups' read lease is on: every node that can vote in an app group runs on tsc");
        } else {
            warn!(blocked_by = ?blockers, "app groups' read lease is off: every strong read costs a round to the followers");
        }
    }

    /// The app groups' read lease, for `/metrics`: whether the operator allows it, whether it
    /// is on, and the nodes that keep it off.
    pub(crate) fn read_lease_state(&self) -> (bool, bool, BTreeMap<NodeId, &'static str>) {
        let blockers = self
            .lease_blockers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let on = self
            .app_read_lease
            .unwrap_or_else(|| blockers.as_ref().is_some_and(BTreeMap::is_empty));
        (
            self.app_read_lease != Some(false),
            on,
            blockers.unwrap_or_default(),
        )
    }

    /// Forget the answers of nodes that vote no more, or are registered or reached differently now.
    fn drop_old_clock_answers(&self) {
        let peers = self.clock_peers();
        self.clock_sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|id, a| peers.get(id) == Some(&a.of));
    }

    /// Ask each of [`Node::clock_peers`] whose answer is older than `CLOCK_ASK_EVERY` for its
    /// clock source (`internal/clock`), all at once; one that does not answer is untrusted.
    async fn ask_clock_sources(&self) {
        #[cfg(feature = "testing")]
        let every =
            crate::testing::clock_ask_every(&self.config.public_url).unwrap_or(CLOCK_ASK_EVERY);
        #[cfg(not(feature = "testing"))]
        let every = CLOCK_ASK_EVERY;
        let Some(asked) = lease_clock() else {
            return;
        };
        let mut due = self.clock_peers();
        due.retain(|id, of| {
            let known = self
                .clock_sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let known = known.get(id).filter(|a| a.of == *of);
            known.is_none_or(|a| asked >= a.asked + every)
        });
        let answers = futures_util::future::join_all(due.into_iter().map(|(id, of)| async move {
            let tsc = tokio::time::timeout(
                Duration::from_secs(2),
                self.peer_post(&of.addr, "internal/clock", &json!({})),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|v| v["node"].as_u64() == Some(id))
            .and_then(|v| v["tsc"].as_bool());
            (id, ClockAnswer { of, tsc, asked })
        }))
        .await;
        self.clock_sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(answers);
        // A node may have been registered again while its answer was on the way.
        self.drop_old_clock_answers();
    }

    /// Give every group hosted here the read lease the operator and the voters' clocks allow now.
    /// Apart from [`Node::reconcile`], whose passes can outlast an answer.
    pub(crate) async fn tend_read_leases(&self) {
        if self.app_read_lease.is_none() {
            self.drop_old_clock_answers();
            // Before the asks too: a lease ends without waiting for them.
            self.set_read_leases();
            self.ask_clock_sources().await;
            self.note_lease_blockers();
        }
        self.set_read_leases();
    }

    fn set_read_leases(&self) {
        let lease = self.app_read_lease_now();
        for g in self.app_groups() {
            g.set_read_lease(lease.clone());
        }
        let lease = self.family_read_lease_now();
        for g in self.family_groups() {
            g.set_read_lease(lease.clone());
        }
    }
}
