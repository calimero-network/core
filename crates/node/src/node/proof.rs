//! Which state a majority of a group's voters proves, and where its log ends
//! ([State digests](https://calimero-network.github.io/core/protocol/replication/#state-digests)).

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::ops::RangeInclusive;

use calimero_log::digest::DIGEST_EVERY;
use calimero_log::types::LogId;
use calimero_log::{DigestAt, GroupId, NodeId, StateDigest};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tracing::debug;

use super::digests::{
    DigestsAnswer, DigestsAsk, Heard, DIGEST_GROUPS_PER_ASK, DIGEST_WAIT, MAX_ANSWER_BYTES,
    READS_AT_ONCE,
};
use super::Node;

/// Which voters agreed on a state, and where.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Proof {
    pub at: DigestAt,
    /// What the digest is taken over: another release may take the same state's otherwise.
    pub digest_version: u32,
    pub agreed: BTreeSet<NodeId>,
    /// The voters its node knew when it asked: one set, or both during a change of members, and
    /// then a majority of each has to agree. A single voter has nobody to agree with.
    pub voters: Vec<BTreeSet<NodeId>>,
}

/// Whether `nodes` hold more than half of every set of `voters`. Who is no voter does not count.
pub(crate) fn majority(voters: &[BTreeSet<NodeId>], nodes: &BTreeSet<NodeId>) -> bool {
    let of = |set: &BTreeSet<NodeId>| 2 * set.intersection(nodes).count() > set.len();
    !voters.is_empty() && voters.iter().all(of)
}

/// What the voters' digests say of a group's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Proven(Proof),
    /// Too few voters answered, or none of the same index yet.
    NotYet,
    /// Voters had different states at `index`, the latest such: the digest of each that knows one.
    Differ {
        index: u64,
        digests: BTreeMap<NodeId, StateDigest>,
    },
}

/// What each voter but this node said of each group.
type Answers = BTreeMap<GroupId, BTreeMap<NodeId, Heard>>;

/// The latest state `own`'s node and a majority of `voters` had alike. A state from a snapshot taken
/// after `after`, the last index proven, repeats another's: it counts only when every voter agrees.
#[must_use]
pub fn prove(
    own: &Heard,
    others: &BTreeMap<NodeId, Heard>,
    voters: &[BTreeSet<NodeId>],
    after: Option<u64>,
) -> Outcome {
    prove_within(own, others, voters, after, &(0..=u64::MAX))
}

/// [`prove`] of the state a full copy has at `at`: at that index, or, as replicas record a digest
/// every [`DIGEST_EVERY`] entries alone, on both sides of it, and then the one after it.
fn prove_copy(
    own: &Heard,
    others: &BTreeMap<NodeId, Heard>,
    voters: &[BTreeSet<NodeId>],
    after: Option<u64>,
    at: u64,
) -> Outcome {
    let within = |range| prove_within(own, others, voters, after, &range);
    let here = within(at..=at);
    if here != Outcome::NotYet {
        return here;
    }
    // Every replica began with the same state: none.
    let begins = at < DIGEST_EVERY;
    let before = || within(at.saturating_sub(DIGEST_EVERY)..=at.saturating_sub(1));
    if !begins && !matches!(before(), Outcome::Proven(_)) {
        return Outcome::NotYet;
    }
    within(at + 1..=at.saturating_add(DIGEST_EVERY))
}

/// [`prove`] of a state at an index in `range` alone; a difference counts wherever it is.
fn prove_within(
    own: &Heard,
    others: &BTreeMap<NodeId, Heard>,
    voters: &[BTreeSet<NodeId>],
    after: Option<u64>,
    range: &RangeInclusive<u64>,
) -> Outcome {
    let everyone: BTreeSet<NodeId> = voters.iter().flatten().copied().collect();
    let version = own.digests.version;
    let heard: BTreeMap<NodeId, &Heard> = (others.iter().map(|(node, h)| (*node, h)))
        .chain([(own.node, own)])
        .filter(|(node, h)| everyone.contains(node) && h.digests.version == version)
        .collect();
    let mut by_index = BTreeMap::<u64, BTreeMap<NodeId, StateDigest>>::new();
    for (node, h) in &heard {
        for (index, digest) in h.digests.at() {
            let _prev = by_index.entry(index).or_default().insert(*node, digest);
        }
    }
    let differ = |digests: &BTreeMap<NodeId, StateDigest>| {
        let mut all = digests.values();
        let first = all.next();
        all.any(|d| Some(d) != first)
    };
    if let Some((index, digests)) = by_index.iter().rev().find(|(_, d)| differ(d)) {
        return Outcome::Differ {
            index: *index,
            digests: digests.clone(),
        };
    }
    let counts = |node: &NodeId| {
        let installed = heard[node].digests.installed;
        installed.is_some_and(|at| at <= after.unwrap_or(0))
    };
    let in_range = by_index
        .into_iter()
        .filter(|(index, _)| range.contains(index));
    for (index, digests) in in_range.rev() {
        let Some(digest) = digests.get(&own.node).copied() else {
            continue;
        };
        let all = digests.len() == everyone.len();
        let agreed: BTreeSet<NodeId> = (digests.into_keys())
            .filter(|node| all || counts(node))
            .collect();
        if agreed.contains(&own.node) && majority(voters, &agreed) {
            return Outcome::Proven(Proof {
                at: DigestAt { index, digest },
                digest_version: version,
                agreed,
                voters: voters.to_vec(),
            });
        }
    }
    Outcome::NotYet
}

/// The last committed entry: a leader's word, else an applied entry that a majority of the voters
/// have last in their logs, since any committed later would be in the log of one of them. The voters
/// are those in the logs that end there: the asker may not know of a later change.
fn end_of(own: &Heard, others: &BTreeMap<NodeId, Heard>) -> Option<LogId> {
    let heard: BTreeMap<NodeId, &Heard> = (others.iter().map(|(node, h)| (*node, h)))
        .chain([(own.node, own)])
        .collect();
    if let Some(end) = heard.values().filter_map(|h| h.committed).max() {
        return Some(end);
    }
    let applied = heard.values().filter_map(|h| {
        let last = h.last?;
        (h.digests.applied.index == last.index).then_some(last)
    });
    applied.into_iter().find(|end| {
        let there = || heard.iter().filter(|(_, h)| h.last == Some(*end));
        let nodes = there().map(|(node, _)| *node).collect();
        there().all(|(_, h)| majority(&h.voters, &nodes))
    })
}

/// Which of `wanted` to ask each voter but `me` for, as `own` names them.
fn asks_of(
    me: NodeId,
    own: &BTreeMap<GroupId, Heard>,
    wanted: &[(GroupId, u64)],
) -> BTreeMap<NodeId, Vec<(GroupId, u64)>> {
    let mut asks = BTreeMap::<NodeId, Vec<(GroupId, u64)>>::new();
    for (group, after) in wanted {
        let voters = own.get(group).into_iter().flat_map(|h| &h.voters);
        for voter in voters.flatten().collect::<BTreeSet<_>>() {
            if *voter != me {
                asks.entry(*voter).or_default().push((*group, *after));
            }
        }
    }
    asks
}

/// Those of `groups` whose end this node does not say itself, asked for without a recorded digest.
fn not_led(own: &BTreeMap<GroupId, Heard>, groups: &[GroupId]) -> Vec<(GroupId, u64)> {
    let led = |g: &GroupId| own.get(g).is_some_and(|h| h.committed.is_some());
    let others = groups.iter().filter(|g| !led(g));
    others.map(|g| (*g, u64::MAX)).collect()
}

/// Ask one voter for `groups`, each with the index after which its digests are wanted, until it has
/// said all, `post` answers `None` or it is `until`.
async fn ask_all<F: Future<Output = Option<DigestsAnswer>>>(
    groups: Vec<(GroupId, u64)>,
    until: Instant,
    post: impl Fn(DigestsAsk) -> F,
) -> BTreeMap<GroupId, Heard> {
    let mut heard = BTreeMap::new();
    let mut left: BTreeMap<GroupId, u64> = groups.into_iter().collect();
    while !left.is_empty() {
        let after: BTreeMap<GroupId, u64> = (left.iter().map(|(g, a)| (*g, *a)))
            .take(DIGEST_GROUPS_PER_ASK)
            .collect();
        let ask = DigestsAsk {
            groups: after.keys().copied().collect(),
            after: after.clone(),
        };
        let Ok(Some(answer)) = tokio::time::timeout_at(until, post(ask)).await else {
            break;
        };
        // An answer that leaves out all it was asked would be asked for ever.
        if answer.rest.len() >= after.len() {
            break;
        }
        left.retain(|g, _| !after.contains_key(g) || answer.rest.contains(g));
        let asked = answer.groups.into_iter();
        heard.extend(asked.filter(|(g, _)| after.contains_key(g)));
    }
    heard
}

impl Node {
    /// Whether a state of each of `groups` is proven, given the last index proven before. Every voter
    /// is asked at once, for all of them, and waited for no longer than `DIGEST_WAIT`.
    pub async fn prove_groups(
        &self,
        groups: &[(GroupId, Option<u64>)],
    ) -> BTreeMap<GroupId, Outcome> {
        let wanted: Vec<_> = (groups.iter().map(|(g, a)| (*g, a.unwrap_or(0)))).collect();
        let own = self.heard_here_of(&wanted).await;
        let heard = self.ask_voters(&own, &wanted).await;
        let none = BTreeMap::new();
        let outcome = |(group, after): &(GroupId, Option<u64>)| {
            let outcome = own.get(group).map_or(Outcome::NotYet, |own| {
                prove(own, heard.get(group).unwrap_or(&none), &own.voters, *after)
            });
            (*group, outcome)
        };
        groups.iter().map(outcome).collect()
    }

    /// Whether the full copy each of `groups` has at an index is proven ([`prove_copy`]), given the
    /// last index of the group proven before.
    pub(super) async fn prove_copies_at(
        &self,
        groups: &[(GroupId, u64, Option<u64>)],
    ) -> BTreeMap<GroupId, Outcome> {
        let from = |at: u64| at.saturating_sub(DIGEST_EVERY + 1);
        let wanted: Vec<_> = (groups.iter().map(|(g, at, _)| (*g, from(*at)))).collect();
        let own = self.heard_here_of(&wanted).await;
        let heard = self.ask_voters(&own, &wanted).await;
        let none = BTreeMap::new();
        let outcome = |(group, at, after): &(GroupId, u64, Option<u64>)| {
            let own = own.get(group)?;
            let others = heard.get(group).unwrap_or(&none);
            // A replica that took its state over later may repeat what the copy says.
            let after = after.map(|a| a.min(*at));
            Some((*group, prove_copy(own, others, &own.voters, after, *at)))
        };
        groups.iter().filter_map(outcome).collect()
    }

    /// The last committed entry of each of `groups`, `None` where no majority says it. No quiet
    /// group is woken for it.
    pub async fn ends_of(&self, groups: &[GroupId]) -> BTreeMap<GroupId, Option<LogId>> {
        let wanted: Vec<_> = groups.iter().map(|g| (*g, u64::MAX)).collect();
        let own = self.heard_here_of(&wanted).await;
        let heard = self.ask_voters(&own, &not_led(&own, groups)).await;
        let none = BTreeMap::new();
        let end = |g: &GroupId| end_of(own.get(g)?, heard.get(g).unwrap_or(&none));
        groups.iter().map(|g| (*g, end(g))).collect()
    }

    async fn heard_here_of(&self, wanted: &[(GroupId, u64)]) -> BTreeMap<GroupId, Heard> {
        futures_util::stream::iter(wanted.iter().copied())
            .map(|(group, after)| async move {
                let heard = self.heard_here(group, after).await;
                heard.map(|h| (group, h))
            })
            .buffer_unordered(READS_AT_ONCE)
            .filter_map(std::future::ready)
            .collect()
            .await
    }

    /// Ask every other voter `own` names for its replicas of `wanted`, all at once.
    async fn ask_voters(
        &self,
        own: &BTreeMap<GroupId, Heard>,
        wanted: &[(GroupId, u64)],
    ) -> Answers {
        let asks = asks_of(self.config.node_id, own, wanted);
        let until = Instant::now() + DIGEST_WAIT;
        let rounds = asks.into_iter().map(|(peer, groups)| async move {
            let addr = self.sys(|s| s.fleet.nodes.get(&peer).map(|n| n.addr.clone()));
            let addr = addr.as_deref();
            let post = |ask: DigestsAsk| async move {
                let answer =
                    self.peer_post_at_most(addr?, "internal/digests", &ask, MAX_ANSWER_BYTES);
                match answer.await {
                    Ok(answer) => serde_json::from_value(answer).ok(),
                    Err(e) => {
                        debug!(peer, error = %e, "a voter did not answer its digests");
                        None
                    }
                }
            };
            (peer, ask_all(groups, until, post).await)
        });
        let mut out = Answers::new();
        for (peer, heard) in futures_util::future::join_all(rounds).await {
            for (group, h) in heard {
                let _prev = out.entry(group).or_default().insert(peer, h);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;
