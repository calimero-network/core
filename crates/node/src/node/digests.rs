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
//! [`super::proof`] asks the same route for more: which states a majority agrees on.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::Duration;

use calimero_log::types::LogId;
use calimero_log::{
    Comparison, DigestAt, Digests, Group, GroupId, LogEnd, Machine, NodeId, Status,
};
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, info, warn};

use super::Node;
use crate::app::AppMachine;

/// How often the leader of each app group compares its replicas' digests.
pub const DIGEST_COMPARE_EVERY: Duration = Duration::from_secs(60);

/// The most groups one `POST /internal/digests` names; a leader of more asks
/// again for the rest. [`DigestsAsk::after`] has no more either. Each group's answer is under
/// 2 KiB, unless the ask names it there.
pub const DIGEST_GROUPS_PER_ASK: usize = 256;

/// The most bytes of JSON one answer takes, and the asker reads.
pub const MAX_ANSWER_BYTES: usize = 4 << 20;

/// What an answer takes besides its groups' digests: for each group asked for, its id, quoted, with
/// its separators.
const ANSWER_SPARE: usize = DIGEST_GROUPS_PER_ASK * 24 + 80;

/// How long a node waits for a peer's digests.
pub(super) const DIGEST_WAIT: Duration = Duration::from_secs(10);

/// How long a group's Raft core may take to say where its log ends, which is then not known.
const LOG_END_WAIT: Duration = Duration::from_secs(1);

/// How many of its own groups a node reads at once.
pub(super) const READS_AT_ONCE: usize = 16;

/// `POST /internal/digests`: the groups a peer asks the digests of.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DigestsAsk {
    pub groups: Vec<GroupId>,
    /// Of `groups`, those a full [`Heard`] is wanted of, and the index after which: the others,
    /// and every group of an earlier release's ask, get the latest digests alone.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub after: BTreeMap<GroupId, u64>,
    /// How far the asker's packs of the apps it leads reach, of `groups`: an earlier release
    /// passes it over.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub packed: BTreeMap<GroupId, Packed>,
}

/// Up to which entry the leader's packs of an app are safe, without a hole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Packed {
    pub last: LogId,
    pub founding: String,
}

/// The answer: this node's digests of each group it hosts and the caller
/// replicates too.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DigestsAnswer {
    pub groups: BTreeMap<GroupId, Heard>,
    /// Groups asked for that did not fit: to be asked again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rest: Vec<GroupId>,
}

/// What one replica says of a group. An earlier release says the digests alone: all else then
/// reads as not known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heard {
    /// Who says it: whom the asker asked, never what an answer claims.
    #[serde(skip)]
    pub node: NodeId,
    #[serde(flatten)]
    pub digests: Digests,
    /// The last committed entry, from a leader a majority just answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<LogId>,
    /// The last entry of its own log, committed or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<LogId>,
    /// The voters of its membership: one set, or the two of a change. Empty: not known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voters: Vec<BTreeSet<NodeId>>,
    /// Of this node's own replica: the last index its present state was proven at.
    #[serde(skip)]
    pub proven: Option<u64>,
}

impl Heard {
    const fn only(node: NodeId, digests: Digests) -> Self {
        Self {
            node,
            digests,
            committed: None,
            last: None,
            voters: Vec::new(),
            proven: None,
        }
    }

    /// What `node` says of its replica `g`, with the digests after `after`.
    async fn of<M: Machine>(node: NodeId, g: &Group<M>, after: u64) -> Option<Self> {
        // Before the log's end, so that log holds what is applied here.
        let own = g.digests_after(after)?;
        let end = in_time(g.log_end()).await;
        Some(Self {
            committed: end.committed,
            last: end.last,
            voters: g.voter_sets(),
            proven: own.proven,
            ..Self::only(node, own.digests)
        })
    }
}

/// `end`, or nothing known when it takes longer than [`LOG_END_WAIT`].
async fn in_time(end: impl Future<Output = LogEnd>) -> LogEnd {
    let end = tokio::time::timeout(LOG_END_WAIT, end).await;
    end.unwrap_or_default()
}

impl DigestsAnswer {
    /// The answer to an ask for `groups`, given what is said of each, in their order.
    async fn of(groups: &[GroupId], said: impl Stream<Item = Option<Heard>>) -> Self {
        let mut said = std::pin::pin!(said);
        let (mut out, mut bytes) = (Self::default(), 0);
        for (n, group) in groups.iter().enumerate() {
            let Some(heard) = said.next().await.flatten() else {
                continue;
            };
            if !out.add(*group, heard, &mut bytes) {
                out.rest = groups[n..].to_vec();
                break;
            }
        }
        out
    }

    /// Add `group`, if it leaves the answer, `bytes` long so far, within its size.
    fn add(&mut self, group: GroupId, heard: Heard, bytes: &mut usize) -> bool {
        let more = serde_json::to_vec(&heard).map_or(usize::MAX, |json| json.len());
        let fits = bytes.saturating_add(more) <= MAX_ANSWER_BYTES - ANSWER_SPARE;
        if fits {
            *bytes += more;
            let _prev = self.groups.insert(group, heard);
        }
        fits
    }
}

/// One comparison of a group's digests with a replica's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Compared {
    pub group: GroupId,
    pub peer: NodeId,
    pub outcome: Comparison,
}

/// A group's status and digests, whatever its machine.
type GroupDigests = (Status, Option<Digests>);

/// Whether `g` applied anything and no install holds its state.
fn has_state(g: &Group<AppMachine>) -> bool {
    g.applied() > 0 && !g.installing()
}

/// `g`'s digests, if it [`has_state`].
fn app_digests(g: &Group<AppMachine>) -> Option<Digests> {
    has_state(g).then(|| g.digests()).flatten()
}

impl Node {
    /// The status and digests of every group this node hosts: its app groups and its
    /// system groups.
    fn every_groups_digests(&self) -> Vec<(GroupId, Status, Option<Digests>)> {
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
    pub(super) fn group_digests(&self, group: GroupId) -> Option<GroupDigests> {
        if let Some(g) = self.app_group(group) {
            return Some((g.status(), app_digests(&g)));
        }
        self.system_family()
            .into_iter()
            .find(|g| g.id() == group)
            .map(|g| (g.status(), g.digests()))
    }

    /// What this node says of its replica of `group`, with the digests after `after`; `None` for
    /// a group it does not host, or has no state of now.
    pub(super) async fn heard_here(&self, group: GroupId, after: u64) -> Option<Heard> {
        let me = self.config.node_id;
        if let Some(g) = self.app_group(group) {
            if !has_state(&g) {
                return None;
            }
            return Heard::of(me, &g, after).await;
        }
        let g = self.system_family().into_iter().find(|g| g.id() == group)?;
        Heard::of(me, &g, after).await
    }

    /// [`Group::note_proven`] of this node's replica of `group`.
    pub(super) fn note_proven(&self, group: GroupId, at: DigestAt) {
        let system = || self.system_family().into_iter().find(|g| g.id() == group);
        let noted = self.app_group(group).map_or_else(
            || system().map_or(Ok(()), |g| g.note_proven(at)),
            |g| g.note_proven(at),
        );
        if let Err(e) = noted {
            let error_kind = crate::log_safe::kind(e.as_ref());
            warn!(group, %error_kind, "the last index a state was proven at was not kept");
        }
    }

    /// This node's answer to `caller`: only of a group this node hosts and the
    /// caller is a member of, which holds the same state already.
    pub async fn digests_for(&self, caller: NodeId, ask: &DigestsAsk) -> DigestsAnswer {
        let member = |s: &Status| s.voters.contains(&caller) || s.learners.contains(&caller);
        self.keep_log_unpacked_by(caller, &ask.packed);
        let heard = |group: GroupId| async move {
            let (status, digests) = self.group_digests(group)?;
            if !member(&status) {
                return None;
            }
            let heard = match ask.after.get(&group) {
                Some(after) => self.heard_here(group, *after).await,
                None => digests.map(|d| Heard::only(self.config.node_id, d)),
            };
            #[cfg(feature = "testing")]
            let heard =
                heard.and_then(|h| crate::testing::told_digests(&self.config.public_url, h));
            heard
        };
        let said = futures_util::stream::iter(ask.groups.iter().copied())
            .map(heard)
            .buffered(READS_AT_ONCE);
        DigestsAnswer::of(&ask.groups, said).await
    }

    /// Compare the digests of every group this node leads (app and system) with each other
    /// replica's, recording what it finds ([`crate::metrics::digest_compared`]).
    pub async fn compare_digests(&self) -> Vec<Compared> {
        self.compare_digests_of(None).await
    }

    /// [`Self::compare_digests`] of `only` those groups.
    pub(super) async fn compare_digests_of(
        &self,
        only: Option<&BTreeSet<GroupId>>,
    ) -> Vec<Compared> {
        let me = self.config.node_id;
        // Each peer, and the groups led here it replicates: (group, our digests).
        let mut asks: BTreeMap<NodeId, Vec<(GroupId, Digests)>> = BTreeMap::new();
        for (id, status, ours) in self.every_groups_digests() {
            if !status.is_leader || only.is_some_and(|only| !only.contains(&id)) {
                continue;
            }
            let Some(ours) = ours else { continue };
            for peer in status.voters.iter().chain(&status.learners) {
                if *peer != me {
                    asks.entry(*peer).or_default().push((id, ours.clone()));
                }
            }
        }
        let packed = &self.packed();
        let rounds = asks.into_iter().map(|(peer, groups)| async move {
            let mut out = Vec::new();
            let Some(addr) = self.sys(|s| s.fleet.nodes.get(&peer).map(|n| n.addr.clone())) else {
                return out;
            };
            for chunk in groups.chunks(DIGEST_GROUPS_PER_ASK) {
                let groups: Vec<GroupId> = chunk.iter().map(|(g, _)| *g).collect();
                let of = |g: &GroupId| Some((*g, packed.get(g)?.clone()));
                let ask = DigestsAsk {
                    packed: groups.iter().filter_map(of).collect(),
                    groups,
                    ..DigestsAsk::default()
                };
                let answer = match tokio::time::timeout(
                    DIGEST_WAIT,
                    self.peer_post_at_most(&addr, "internal/digests", &ask, MAX_ANSWER_BYTES),
                )
                .await
                {
                    Ok(Ok(v)) => serde_json::from_value::<DigestsAnswer>(v).ok(),
                    Ok(Err(e)) => {
                        // A peer on a release before the route answers 404.
                        debug!(peer, error = %e, "a replica did not answer its digests");
                        None
                    }
                    Err(_) => {
                        debug!(peer, "a replica did not answer its digests in time");
                        None
                    }
                };
                let Some(answer) = answer else { continue };
                for (group, ours) in chunk {
                    let Some(theirs) = answer.groups.get(group) else {
                        continue;
                    };
                    out.push(Compared {
                        group: *group,
                        peer,
                        outcome: ours.compare(&theirs.digests),
                    });
                }
            }
            out
        });
        let compared: Vec<Compared> = futures_util::future::join_all(rounds)
            .await
            .into_iter()
            .flatten()
            .collect();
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
        self.tend_differences(&compared, only).await;
        compared
    }
}

#[cfg(test)]
mod tests {
    use calimero_log::{DigestAt, StateDigest};
    use serde_json::{from_value, json, to_value, Value};

    use super::*;

    fn digests(recorded: u64) -> Digests {
        let at = |index| DigestAt {
            index,
            digest: StateDigest::of_row(b"k", b"v"),
        };
        Digests {
            version: 1,
            applied: at(u64::MAX),
            recorded: (0..recorded).map(|n| at(u64::MAX - n)).collect(),
            installed: None,
        }
    }

    /// An answer of a release that knows neither [`DigestsAsk::after`] nor more than digests.
    fn earlier_answer() -> Value {
        let digest = StateDigest::of_row(b"k", b"v").to_string();
        json!({ "groups": { "7": {
            "version": 1,
            "applied": { "index": 20, "digest": digest },
            "recorded": [{ "index": 16, "digest": digest }],
        } } })
    }

    #[test]
    fn an_earlier_releases_answer_reads_as_not_known() {
        let answer: DigestsAnswer = from_value(earlier_answer()).unwrap();
        let heard = &answer.groups[&7];
        assert_eq!(heard.digests.applied.index, 20);
        assert_eq!(heard.digests.recorded.len(), 1);
        assert_eq!(heard.digests.installed, None);
        assert_eq!((heard.committed, heard.last), (None, None));
        assert!(heard.voters.is_empty() && answer.rest.is_empty());
    }

    #[test]
    fn an_earlier_releases_ask_reads_and_its_answer_has_the_shape_it_knows() {
        let ask: DigestsAsk = from_value(json!({ "groups": [7, 8] })).unwrap();
        assert_eq!(ask.groups, [7, 8]);
        assert!(ask.after.is_empty() && ask.packed.is_empty());
        assert_eq!(to_value(&ask).unwrap(), json!({ "groups": [7, 8] }));
        let later: DigestsAsk = from_value(json!({ "groups": [7], "more": { "7": 1 } })).unwrap();
        assert_eq!(later.groups, [7], "what a later one adds is passed over");

        let answer: DigestsAnswer = from_value(earlier_answer()).unwrap();
        let heard = Heard::only(3, answer.groups[&7].digests.clone());
        let answer = DigestsAnswer {
            groups: [(7, heard)].into(),
            ..DigestsAnswer::default()
        };
        assert_eq!(to_value(answer).unwrap(), earlier_answer());
    }

    #[tokio::test]
    async fn an_answer_takes_the_groups_that_fit_and_names_the_rest() {
        let asked: Vec<GroupId> = (0..DIGEST_GROUPS_PER_ASK as u64)
            .map(|g| u64::MAX - g)
            .collect();
        let most = calimero_log::digest::DIGEST_KEPT_MOST as u64;
        for recorded in (200..210).chain([most]) {
            let heard = Heard::only(1, digests(recorded));
            // The first is of a group this node does not host.
            let said = asked
                .iter()
                .map(|g| (*g != asked[0]).then(|| heard.clone()));
            let answer = DigestsAnswer::of(&asked, futures_util::stream::iter(said)).await;
            let took = answer.groups.len();
            assert!(took > 1, "{took} groups");
            assert_eq!(answer.rest, asked[took + 1..]);
            assert!(!answer.groups.contains_key(&asked[0]));
            let len = serde_json::to_vec(&answer).unwrap().len();
            assert!(len <= MAX_ANSWER_BYTES, "{len} bytes");
            assert!(
                len + len / took > MAX_ANSWER_BYTES - ANSWER_SPARE,
                "one more had fit"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_log_whose_end_is_not_said_in_time_has_none_known() {
        let last = from_value(json!({
            "leader_id": { "term": 1, "node_id": 1 },
            "index": 16,
        }))
        .unwrap();
        let end = LogEnd {
            last,
            ..LogEnd::default()
        };
        assert_eq!(in_time(std::future::ready(end)).await, end);
        assert_eq!(in_time(std::future::pending()).await, LogEnd::default());
    }
}
