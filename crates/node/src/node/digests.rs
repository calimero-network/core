//! Each app's replicas compare the digests of their applied state
//! (`calimero_log::digest`), so a replica that applied differently from the others
//! (a misread row, a skipped entry, a bug that is not deterministic) is noticed
//! instead of serving its own answers in silence.
//!
//! Every [`DIGEST_COMPARE_EVERY`], the leader of each app group asks each other
//! replica for its digests (`POST /internal/digests`) and compares them at the
//! latest index both recorded one. A difference is logged with the group, the
//! peer and the index, and shows in `calimero_group_diverged` until a later
//! comparison agrees. A peer on a release before the route answers `404` and is
//! not compared; a peer whose digests are of another `DIGEST_VERSION` neither.
//!
//! The system groups (root, the tenant groups, the session groups) are compared
//! alike: their state is rows too
//! ([The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)).
//!
//! The same ask and answer carry what each node knows of the apps' backups (`node/app_backups.rs`).

use std::collections::BTreeMap;
use std::time::Duration;

use calimero_log::{Comparison, Digests, Group, GroupId, NodeId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, error, info};

use super::app_backups::{Answer, BackupNote, Named};
use super::Node;
use crate::app::AppMachine;

/// How often the leader of each app group compares its replicas' digests.
pub const DIGEST_COMPARE_EVERY: Duration = Duration::from_secs(60);

/// The most groups one `POST /internal/digests` names; a leader of more asks
/// again for the rest. Each group's answer is under 2 KiB.
pub const DIGEST_GROUPS_PER_ASK: usize = 256;

/// How long a leader waits for a peer's digests.
pub(super) const DIGEST_WAIT: Duration = Duration::from_secs(10);

/// `POST /internal/digests`: the groups a peer asks the digests of.
#[derive(Debug, Serialize, Deserialize)]
pub struct DigestsAsk {
    pub groups: Vec<GroupId>,
    /// What the asking node, as their leader, knows of the backups of the app groups among them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) backups: BTreeMap<GroupId, BackupNote>,
}

/// The answer: this node's digests of each group it hosts and the caller
/// replicates too.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DigestsAnswer {
    pub groups: BTreeMap<GroupId, Digests>,
    /// The newest good backup of each app group in this node's own directory
    /// ([who backs an app up](https://calimero-network.github.io/core/protocol/operator/#who-backs-an-app-up)).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) backups: BTreeMap<GroupId, Named>,
}

/// One comparison of a group's digests with a replica's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Compared {
    pub group: GroupId,
    pub peer: NodeId,
    pub outcome: Comparison,
}

/// A group's status and digests, whatever its machine.
type GroupDigests = (calimero_log::Status, Option<Digests>);

/// `g`'s digests, once it applied anything and while no install holds its state.
fn app_digests(g: &Group<AppMachine>) -> Option<Digests> {
    (g.applied() > 0)
        .then(|| g.digests_unless_installing())
        .flatten()
}

impl Node {
    /// [`DIGEST_GROUPS_PER_ASK`], or what a test set.
    fn digest_groups_per_ask(&self) -> usize {
        #[cfg(feature = "testing")]
        return self
            .probes
            .digest_groups_per_ask
            .load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(feature = "testing"))]
        DIGEST_GROUPS_PER_ASK
    }

    /// Has each ask for digests name `groups` groups at most.
    #[cfg(feature = "testing")]
    pub fn limit_digest_asks(&self, groups: usize) {
        self.probes
            .digest_groups_per_ask
            .store(groups, std::sync::atomic::Ordering::Relaxed);
    }

    /// How many asks for digests this node sent.
    #[cfg(feature = "testing")]
    pub fn digest_asks(&self) -> usize {
        (self.probes.digest_asks).load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The status and digests of every group this node hosts: its app groups and its
    /// system groups.
    fn every_groups_digests(&self) -> Vec<(GroupId, calimero_log::Status, Option<Digests>)> {
        let apps: Vec<_> = self
            .apps
            .read()
            .map(|a| a.values().cloned().collect())
            .unwrap_or_default();
        let mut out: Vec<_> = (apps.iter())
            .map(|g| (g.id(), g.status(), app_digests(g)))
            .collect();
        for g in self.system_family() {
            out.push((g.id(), self.family_status(&g), g.digests()));
        }
        out
    }

    /// [`Self::every_groups_digests`] of one group.
    fn group_digests(&self, group: GroupId) -> Option<GroupDigests> {
        if let Some(g) = self.app_group(group) {
            return Some((g.status(), app_digests(&g)));
        }
        self.system_family()
            .into_iter()
            .find(|g| g.id() == group)
            .map(|g| (g.status(), g.digests()))
    }

    /// This node's digests of `groups`, for `caller`: only of a group this node
    /// hosts and the caller is a member of, which holds the same state already.
    #[must_use]
    pub fn digests_for(&self, caller: NodeId, groups: &[GroupId]) -> DigestsAnswer {
        let mut out = DigestsAnswer::default();
        for group in groups {
            let Some((status, digests)) = self.group_digests(*group) else {
                continue;
            };
            if !status.voters.contains(&caller) && !status.learners.contains(&caller) {
                continue;
            }
            if let Some(backup) = self.app_group(*group).and_then(|g| self.own_named(&g)) {
                let _prev = out.backups.insert(*group, backup);
            }
            if let Some(d) = digests {
                let _prev = out.groups.insert(*group, d);
            }
        }
        out
    }

    /// What the peer at `addr` answers to `ask`; `None`: nothing in time.
    async fn ask_digests(&self, addr: &str, ask: &DigestsAsk) -> Option<eyre::Result<Value>> {
        #[cfg(feature = "testing")]
        let _count = (self.probes.digest_asks).fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let asked = self.peer_post(addr, "internal/digests", ask);
        tokio::time::timeout(DIGEST_WAIT, asked).await.ok()
    }

    /// Asks `peer` at `addr` once more about the groups of which this round found more than the notes
    /// it was `told` say ([`Self::compared_since`]), so that it knows by the end of the round.
    async fn tell_compared(
        &self,
        (peer, addr): (NodeId, &str),
        told: &BTreeMap<GroupId, BackupNote>,
        named: &BTreeMap<GroupId, Named>,
    ) {
        let groups = self.compared_since(peer, told, named);
        for groups in groups.chunks(self.digest_groups_per_ask()) {
            let ask = DigestsAsk {
                backups: self.backup_notes(groups),
                groups: groups.to_vec(),
            };
            if !matches!(self.ask_digests(addr, &ask).await, Some(Ok(_))) {
                return;
            }
        }
    }

    /// Compare the digests of every group this node leads (app and system) with each other
    /// replica's, recording what it finds ([`crate::metrics::digest_compared`]).
    pub async fn compare_digests(&self) -> Vec<Compared> {
        let me = self.config.node_id;
        // Each peer, and the groups led here it replicates.
        let mut asks: BTreeMap<NodeId, Vec<GroupId>> = BTreeMap::new();
        let mut led: BTreeMap<GroupId, (u64, Digests, BTreeMap<NodeId, Answer>)> = BTreeMap::new();
        for (id, status, ours) in self.every_groups_digests() {
            if !status.is_leader {
                continue;
            }
            let Some(ours) = ours else { continue };
            for peer in status.voters.iter().chain(&status.learners) {
                if *peer != me {
                    asks.entry(*peer).or_default().push(id);
                }
            }
            let _none = led.insert(id, (status.term, ours, BTreeMap::new()));
        }
        let writers = &self.other_backup_writers();
        let rounds = asks.into_iter().map(|(peer, groups)| async move {
            let mut out = Vec::new();
            let (mut told, mut named) = (BTreeMap::new(), BTreeMap::new());
            // No address: the ask fails, as one a peer does not answer.
            let addr = self.sys(|s| s.fleet.nodes.get(&peer).map(|n| n.addr.clone()));
            #[cfg(feature = "testing")]
            let addr =
                addr.filter(|_| !crate::testing::address_unknown(&self.config.public_url, peer));
            let addr = addr.unwrap_or_default();
            let mut silent = false;
            for chunk in groups.chunks(self.digest_groups_per_ask()) {
                let ask = DigestsAsk {
                    backups: self.backup_notes(chunk),
                    groups: chunk.to_vec(),
                };
                let asked = async {
                    // One wait for a silent peer: the round is over in time however many groups it has.
                    if silent {
                        return None;
                    }
                    self.ask_digests(&addr, &ask).await
                };
                let answer = match asked.await {
                    Some(Ok(v)) => serde_json::from_value::<DigestsAnswer>(v).ok(),
                    Some(Err(e)) => {
                        // A peer on a release before the route answers 404.
                        debug!(peer, error = %e, "a replica did not answer its digests");
                        None
                    }
                    None => {
                        silent = true;
                        debug!(peer, "a replica did not answer its digests in time");
                        None
                    }
                };
                let Some(mut answer) = answer else {
                    out.extend(chunk.iter().map(|group| (*group, Answer::default())));
                    continue;
                };
                out.extend(chunk.iter().map(|group| {
                    let answer = Answer {
                        digests: answer.groups.remove(group),
                        backup: Some(answer.backups.get(group).copied()),
                    };
                    (*group, answer)
                }));
                told.extend(ask.backups);
                named.extend(answer.backups);
            }
            (peer, addr, told, named, out)
        });
        let answered = futures_util::future::join_all(rounds).await;
        let mut tells = Vec::new();
        for (peer, addr, told, named, out) in answered {
            for (group, answer) in out {
                if let Some((.., answers)) = led.get_mut(&group) {
                    let _none = answers.insert(peer, answer);
                }
            }
            tells.push((peer, addr, told, named));
        }
        let mut compared = Vec::new();
        for (group, (term, ours, answers)) in &led {
            self.end_round((*group, *term), writers.get(group).copied(), ours, answers);
            compared.extend(answers.iter().filter_map(|(peer, answer)| {
                Some(Compared {
                    group: *group,
                    peer: *peer,
                    outcome: ours.compare(answer.digests.as_ref()?),
                })
            }));
        }
        let tells = (tells.iter())
            .map(|(peer, addr, told, named)| self.tell_compared((*peer, addr), told, named));
        let _told = futures_util::future::join_all(tells).await;
        self.note_unsaved();
        for c in &compared {
            let changed = crate::metrics::digest_compared(c.group, c.peer, c.outcome);
            match c.outcome {
                Comparison::Differ {
                    index,
                    ours,
                    theirs,
                } if changed => {
                    error!(group = c.group, peer = c.peer, index, %ours, %theirs,
                        "a replica's state differs from this leader's at the same index: \
                         it applied differently (see the runbook, \"A replica's state differs\")");
                }
                Comparison::Agree { index } if changed => {
                    info!(
                        group = c.group,
                        peer = c.peer,
                        index,
                        "a replica's state agrees with this leader's again"
                    );
                }
                _ => {}
            }
        }
        compared
    }
}
