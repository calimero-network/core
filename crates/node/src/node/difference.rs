//! A difference between an app's replicas, kept until the operator decides which is right.
//!
//! A comparison of digests ([`super::digests`]) forgets a difference once the replicas agree
//! again, though what the wrong one served meanwhile stays wrong. So each replica stores the
//! difference in its own store, by the app's group: the index, and each node's digest there. It
//! survives a restart and later agreement, and goes when the operator's decision covers it
//! ([`DifferenceDecision::covers`], logged in the root group) or this node keeps no replica of
//! that group any more.
//!
//! The leader, which alone compares, tells the other replicas (`POST /internal/difference`), so
//! the next leader knows. The requests nodes make every minute do not carry it: a leader's ask for
//! digests goes out before it knows of a difference, and names no digest.
//!
//! The row is this node's own ([`calimero_log::Engine::put_node_meta`]), read by its name alone:
//! a release that does not know the name never reads it, so the store's format is as it was.
//!
//! Spec: [State digests](https://calimero-network.github.io/core/protocol/replication/#state-digests)

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering::Relaxed;

use calimero_log::{Comparison, Digests, GroupId, NodeId, StateDigest};
use serde::{Deserialize, Serialize};
use tracing::{debug, error};

use super::digests::{Compared, DIGEST_GROUPS_PER_ASK};
use super::Node;
use crate::system::{DifferenceDecision, MAX_DIFFERING_NODES};

/// This node's row of the differences it stored, by app group.
const ROW: &str = "differences";

/// How long a leader waits for a peer to answer one request about a difference.
const PEER_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The state digests an app's replicas had at `index`, at least two of them different.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Difference {
    pub index: u64,
    pub digests: BTreeMap<NodeId, StateDigest>,
}

/// The nodes that had the same digest where an app's replicas differ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Side {
    pub digest: StateDigest,
    pub nodes: BTreeSet<NodeId>,
}

/// `POST /internal/difference`: the differences a leader knows of, by app group.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DifferencesTold {
    pub groups: BTreeMap<GroupId, Difference>,
}

/// What a comparison reads of the answer to `POST /internal/digests`.
#[derive(Debug, Deserialize)]
struct LatestDigests {
    groups: BTreeMap<GroupId, Digests>,
}

impl DifferencesTold {
    /// Whether it names no more groups and nodes than one request may.
    #[must_use]
    pub fn is_bounded(&self) -> bool {
        self.groups.len() <= DIGEST_GROUPS_PER_ASK
            && (self.groups.values()).all(|d| d.digests.len() <= MAX_DIFFERING_NODES)
    }
}

impl Difference {
    /// Whether two of the digests differ.
    fn is_one(&self) -> bool {
        let first = self.digests.values().next();
        self.digests.values().any(|d| Some(d) != first)
    }

    /// Take in `other` of the same group: the nodes it adds at the same index, else the one that
    /// knows more nodes, and of two that know as many the later.
    fn merge(&mut self, other: Self) {
        let rank = |d: &Self| (d.digests.len(), d.index);
        if other.index == self.index {
            for (id, digest) in other.digests {
                let _held = self.digests.entry(id).or_insert(digest);
            }
        } else if rank(&other) > rank(self) {
            *self = other;
        }
    }

    /// The nodes that agree with each other, the largest side first.
    #[must_use]
    pub fn sides(&self) -> Vec<Side> {
        let mut sides: Vec<Side> = Vec::new();
        for (id, digest) in &self.digests {
            match sides.iter_mut().find(|s| s.digest == *digest) {
                Some(side) => {
                    let _new = side.nodes.insert(*id);
                }
                None => sides.push(Side {
                    digest: *digest,
                    nodes: [*id].into(),
                }),
            }
        }
        sides.sort_by_key(|s| std::cmp::Reverse(s.nodes.len()));
        sides
    }

    /// The nodes whose digest is another than `right`'s; `None` when `right`'s is not known.
    #[must_use]
    pub fn wrong(&self, right: NodeId) -> Option<BTreeSet<NodeId>> {
        let digest = self.digests.get(&right)?;
        let others = self.digests.iter().filter(|(_, d)| *d != digest);
        Some(others.map(|(id, _)| *id).collect())
    }

    /// The difference among `replicas`' digests at the index most of them recorded one at, and of
    /// those the latest.
    fn widest(replicas: &BTreeMap<NodeId, Digests>) -> Option<Self> {
        let mut at: BTreeMap<u64, BTreeMap<NodeId, StateDigest>> = BTreeMap::new();
        for (id, digests) in replicas {
            for d in digests.recorded.iter().chain([&digests.applied]) {
                let _same = at.entry(d.index).or_default().insert(*id, d.digest);
            }
        }
        at.into_iter()
            .map(|(index, digests)| Self { index, digests })
            .filter(Self::is_one)
            .max_by_key(|d| (d.digests.len(), d.index))
    }
}

/// The differences this node stored, by app group ([`ROW`]).
#[derive(Debug, Default)]
pub(crate) struct Differences {
    kept: std::sync::Mutex<BTreeMap<GroupId, Difference>>,
    /// Whether the disk did not take `kept` as it is: the next pass writes it again.
    unsaved: std::sync::atomic::AtomicBool,
}

impl Differences {
    /// Those `engine`'s store holds.
    pub(crate) fn load(engine: &calimero_log::Engine) -> eyre::Result<Self> {
        let rows = engine.get_node_meta(ROW)?.unwrap_or_default();
        Ok(Self {
            kept: std::sync::Mutex::new(rows),
            ..Self::default()
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<GroupId, Difference>> {
        // Each change is one insert or retain, so a holder that panicked left it whole.
        self.kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Node {
    /// Whether `group`'s replicas are known to have differed and the operator has not decided
    /// which is right.
    #[must_use]
    pub fn differs(&self, group: GroupId) -> bool {
        self.difference_of(group).is_some()
    }

    /// The difference [`Self::differs`] answers for.
    #[must_use]
    pub fn difference_of(&self, group: GroupId) -> Option<Difference> {
        let kept = self.differences.lock().get(&group).cloned();
        kept.filter(|d| self.stands(group, d))
    }

    /// How many apps this node keeps a replica of [differ](Self::differs).
    #[must_use]
    pub fn apps_differing(&self) -> usize {
        let kept = self.differences.lock().clone();
        kept.iter().filter(|(g, d)| self.stands(**g, d)).count()
    }

    /// Store that `group`'s replicas had these `digests` at `index`, unless they agree, this node
    /// keeps no replica of it or the operator's decision covers it already.
    pub fn note_difference(
        &self,
        group: GroupId,
        index: u64,
        digests: &BTreeMap<NodeId, StateDigest>,
    ) {
        let replicas = self
            .sys_machine(|m| m.app_of_group(group).map(|a| a.replicas.clone()))
            .unwrap_or_default();
        let of_replicas = digests.iter().filter(|(id, _)| replicas.contains(id));
        let noted = Difference {
            index,
            digests: of_replicas.map(|(id, d)| (*id, *d)).collect(),
        };
        if !noted.is_one() || !self.stands(group, &noted) {
            return;
        }
        let mut kept = self.differences.lock();
        match kept.get_mut(&group) {
            Some(held) if self.stands(group, held) => held.merge(noted),
            _ => {
                let _decided = kept.insert(group, noted);
            }
        }
        self.save_differences(&kept);
    }

    /// After a comparison: store the differences it found in the app groups led here, let go of
    /// those that stand no more, and tell the other replicas of the rest.
    pub(super) async fn tend_differences(&self, compared: &[Compared]) {
        let mut pairs: BTreeMap<GroupId, Difference> = BTreeMap::new();
        for c in compared {
            let Comparison::Differ {
                index,
                ours,
                theirs,
            } = c.outcome
            else {
                continue;
            };
            if self.app_group(c.group).is_some() {
                let pair = Difference {
                    index,
                    digests: [(self.config.node_id, ours), (c.peer, theirs)].into(),
                };
                pairs
                    .entry(c.group)
                    .and_modify(|held| held.merge(pair.clone()))
                    .or_insert(pair);
            }
        }
        let mut wide = self.widest_differences(pairs.keys().copied()).await;
        for (group, pair) in pairs {
            let found = wide.remove(&group).unwrap_or(pair);
            self.note_difference(group, found.index, &found.digests);
        }
        self.drop_settled_differences();
        self.tell_differences().await;
    }

    /// Whether this node keeps a replica of `group` and no decision covers its difference `d`.
    fn stands(&self, group: GroupId, d: &Difference) -> bool {
        self.sys_machine(|m| {
            m.app_of_group(group).is_some_and(|app| {
                let decided = m.state.apps.difference_decisions.get(&app.app_id);
                app.replicas.contains(&self.config.node_id)
                    && !decided.is_some_and(|by: &DifferenceDecision| {
                        by.covers(group, d.index, &d.digests)
                    })
            })
        })
    }

    /// The difference most replicas of each of `groups`, led here, are known in: a comparison
    /// names two nodes and says nothing of the digest of one that agrees.
    async fn widest_differences(
        &self,
        groups: impl Iterator<Item = GroupId>,
    ) -> BTreeMap<GroupId, Difference> {
        let groups: Vec<GroupId> = groups.collect();
        let me = self.config.node_id;
        let here = |g: &GroupId| Some((*g, self.group_digests(*g)?.1?));
        let ours: BTreeMap<GroupId, Digests> = groups.iter().filter_map(here).collect();
        let asks = self.members_of(&groups).into_iter().map(|(peer, groups)| {
            let asked = groups
                .chunks(DIGEST_GROUPS_PER_ASK)
                .map(|chunk| serde_json::json!({ "groups": chunk }));
            let asked: Vec<serde_json::Value> = asked.collect();
            async move { (peer, self.ask_each(peer, "internal/digests", &asked).await) }
        });
        let answers = futures_util::future::join_all(asks).await;
        let mut replicas: BTreeMap<GroupId, BTreeMap<NodeId, Digests>> = BTreeMap::new();
        for (group, digests) in &ours {
            let _me = replicas
                .entry(*group)
                .or_default()
                .insert(me, digests.clone());
        }
        for (peer, answers) in answers {
            for answer in answers {
                let Ok(answer) = serde_json::from_value::<LatestDigests>(answer) else {
                    continue;
                };
                for (group, digests) in answer.groups {
                    let same_kind = ours.get(&group).map(|o| o.version) == Some(digests.version);
                    if let Some(known) = replicas.get_mut(&group).filter(|_| same_kind) {
                        let _peer = known.insert(peer, digests);
                    }
                }
            }
        }
        let widest = |(group, known)| Difference::widest(&known).map(|d| (group, d));
        replicas.into_iter().filter_map(widest).collect()
    }

    /// Each other member of `groups`, with those of them this node leads.
    fn members_of(&self, groups: &[GroupId]) -> BTreeMap<NodeId, Vec<GroupId>> {
        let mut out: BTreeMap<NodeId, Vec<GroupId>> = BTreeMap::new();
        for group in groups {
            let status = self.app_group(*group).map(|g| g.status());
            let Some(status) = status.filter(|s| s.is_leader) else {
                continue;
            };
            for peer in status.voters.iter().chain(&status.learners) {
                if *peer != self.config.node_id {
                    out.entry(*peer).or_default().push(*group);
                }
            }
        }
        out
    }

    /// `peer`'s answers to each of `bodies` on `path`; one it did not answer is left out.
    async fn ask_each<B: Serialize>(
        &self,
        peer: NodeId,
        path: &str,
        bodies: &[B],
    ) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        let Some(addr) = self.sys(|s| s.fleet.nodes.get(&peer).map(|n| n.addr.clone())) else {
            return out;
        };
        for body in bodies {
            match tokio::time::timeout(PEER_WAIT, self.peer_post(&addr, path, body)).await {
                Ok(Ok(answer)) => out.push(answer),
                // A peer on a release before the route answers 404.
                Ok(Err(e)) => debug!(peer, path, error = %e, "a replica did not answer"),
                Err(_) => {
                    debug!(peer, path, "a replica did not answer in time");
                    break;
                }
            }
        }
        out
    }

    /// Tell the other replicas of each app group led here of its difference.
    async fn tell_differences(&self) {
        let mut kept = self.differences.lock().clone();
        kept.retain(|group, d| self.stands(*group, d));
        let groups: Vec<GroupId> = kept.keys().copied().collect();
        let kept = &kept;
        let tells = self.members_of(&groups).into_iter().map(|(peer, groups)| {
            let named = |g: &GroupId| kept.get(g).map(|d| (*g, d.clone()));
            let told = groups
                .chunks(DIGEST_GROUPS_PER_ASK)
                .map(|c| DifferencesTold {
                    groups: c.iter().filter_map(named).collect(),
                });
            let told: Vec<DifferencesTold> = told.collect();
            async move { self.ask_each(peer, "internal/difference", &told).await }
        });
        let _answers = futures_util::future::join_all(tells).await;
    }

    /// Store what `caller` told of the app groups it and this node are members of.
    pub(crate) fn hear_differences(&self, caller: NodeId, told: DifferencesTold) {
        for (group, d) in told.groups {
            let Some(status) = self.app_group(group).map(|g| g.status()) else {
                continue;
            };
            if status.voters.contains(&caller) || status.learners.contains(&caller) {
                self.note_difference(group, d.index, &d.digests);
            }
        }
    }

    /// Let go of the differences a decision covers and those of groups no replica of is here, and
    /// write again what the disk did not take.
    fn drop_settled_differences(&self) {
        let mut kept = self.differences.lock();
        let held = kept.len();
        kept.retain(|group, d| self.stands(*group, d));
        if kept.len() < held || self.differences.unsaved.load(Relaxed) {
            self.save_differences(&kept);
        }
    }

    fn save_differences(&self, kept: &BTreeMap<GroupId, Difference>) {
        let written = self.put_differences(kept);
        self.differences.unsaved.store(written.is_err(), Relaxed);
        if let Err(e) = written {
            error!(error = %e, "the differences between replicas could not be stored: \
                a restart before the next comparison forgets them");
        }
    }

    fn put_differences(&self, kept: &BTreeMap<GroupId, Difference>) -> eyre::Result<()> {
        #[cfg(feature = "testing")]
        eyre::ensure!(
            !crate::testing::differences_fail(&self.config.data_dir),
            "the test fails this write"
        );
        self.disk().put_node_meta(ROW, kept)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn digest(of: u8) -> StateDigest {
        StateDigest::from_bytes(&[of; 32])
    }

    fn at(index: u64, digests: &[(NodeId, u8)]) -> Difference {
        Difference {
            index,
            digests: digests.iter().map(|(id, d)| (*id, digest(*d))).collect(),
        }
    }

    /// At one index the nodes add up; of two indexes the one that knows more nodes is kept, then
    /// the later: a pair does not take the place of what is known of three.
    #[test]
    fn a_difference_keeps_the_most_nodes_known_at_one_index() {
        let merged = |mut held: Difference, other| {
            held.merge(other);
            held
        };
        let three = at(32, &[(1, 1), (2, 1), (3, 9)]);
        let pair = at(32, &[(1, 1), (3, 9)]);
        assert_eq!(merged(pair.clone(), at(32, &[(1, 1), (2, 1)])), three);
        assert_eq!(merged(three.clone(), at(48, &[(1, 2), (3, 9)])), three);
        assert_eq!(merged(at(48, &[(1, 2), (3, 9)]), three.clone()), three);
        let later = at(48, &[(1, 2), (2, 3), (3, 9)]);
        assert_eq!(merged(three.clone(), later.clone()), later);
        assert_eq!(merged(later.clone(), three), later);
    }

    /// The side most nodes are on comes first, and the wrong nodes are those off the right one's.
    #[test]
    fn the_nodes_that_agree_are_one_side() {
        let d = at(32, &[(1, 9), (2, 1), (3, 1)]);
        let sides = d.sides();
        let nodes: Vec<_> = sides.iter().map(|s| s.nodes.clone()).collect();
        assert_eq!(nodes, [[2, 3].into(), [1].into()]);
        assert_eq!(sides[0].digest, digest(1));
        assert_eq!(d.wrong(2), Some([1].into()));
        assert_eq!(d.wrong(1), Some([2, 3].into()));
        assert_eq!(d.wrong(4), None);
    }

    /// The index that shows a difference among the most replicas is taken, the latest of those,
    /// and none where they agree.
    #[test]
    fn the_widest_difference_is_the_latest_most_replicas_recorded() {
        let at_index = |&(index, d): &(u64, u8)| json!({ "index": index, "digest": digest(d) });
        let of = |applied: (u64, u8), recorded: &[(u64, u8)]| -> Digests {
            let recorded: Vec<_> = recorded.iter().map(at_index).collect();
            let version = calimero_log::DIGEST_VERSION;
            let applied = at_index(&applied);
            let digests = json!({ "version": version, "applied": applied, "recorded": recorded });
            serde_json::from_value(digests).unwrap()
        };
        let mut replicas: BTreeMap<NodeId, Digests> = [
            (1, of((50, 5), &[(16, 1), (32, 2), (48, 3)])),
            (2, of((50, 5), &[(16, 1), (32, 2), (48, 3)])),
            (3, of((50, 8), &[(16, 1), (32, 9)])),
        ]
        .into();
        let widest = Difference::widest(&replicas).unwrap();
        assert_eq!(widest, at(50, &[(1, 5), (2, 5), (3, 8)]));
        replicas.get_mut(&3).unwrap().applied.index = 40;
        let widest = Difference::widest(&replicas).unwrap();
        assert_eq!(widest, at(32, &[(1, 2), (2, 2), (3, 9)]));
        let _gone = replicas.remove(&3);
        assert_eq!(Difference::widest(&replicas), None);
    }
}
