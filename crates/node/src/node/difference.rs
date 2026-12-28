//! A difference between an app's replicas, until root's log has it.
//!
//! A comparison of digests ([`super::digests`]) forgets a difference once the replicas agree
//! again, though what the wrong one served meanwhile stays wrong. So the leader, which alone
//! compares, stores each in its own store and reports it to root (`ReportDifference`), where it is
//! open until the operator decides ([`DifferenceRecord`]). Its own copy goes only once root's log
//! has it, also when this node keeps no replica of the app by then.
//!
//! [`Node::difference_state`] answers what is known of an app group, and never that there was no
//! difference before this node, leading the group, compared itself with every other voter.
//!
//! The row is this node's own ([`calimero_log::Engine::put_node_meta`]), read by its name alone:
//! a release that does not know the name never reads it, so the store's format is as it was.
//!
//! Spec: [State digests](https://calimero-network.github.io/core/protocol/replication/#state-digests)

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, MutexGuard, PoisonError};

use calimero_log::{Comparison, Digests, GroupId, NodeId, StateDigest};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, warn};

use super::digests::{Compared, DIGEST_GROUPS_PER_ASK};
use super::Node;
use crate::error::ApiError;
use crate::system::cluster_version::Feature;
use crate::system::{DifferenceRecord, Sighting, SystemCmd};
use crate::types::now_ms;

/// This node's row of the differences root's log does not have yet, by app group.
const ROW: &str = "unreported_differences";

/// How long a leader waits for a peer to answer one request about a difference.
const PEER_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long an app may go without a whole comparison before `calimero_apps_not_compared` counts it.
pub const NOT_COMPARED_FOR: std::time::Duration = std::time::Duration::from_secs(3600);

/// What is known of a difference between the replicas of an app group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// One waits for the operator's decision.
    Open,
    /// There were some, and the operator decided on each, last at this time (Unix ms).
    Closed { decided_at_ms: u64 },
    /// None was found.
    Never,
    /// This node cannot tell: treat it as [`Self::Open`].
    NotKnown,
}

/// The answer of [`Node::difference_state`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DifferenceState {
    pub found: Found,
    /// The index of root's log this node had applied at least; `None` where it could not catch up.
    pub root_index: Option<u64>,
}

/// Why this leader's state is not compared with a voter's yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Missing {
    /// It sent no digests of the app: it is down, unreachable, or has no whole copy.
    NoDigests,
    /// It lags too far, or runs a release whose digests are of another kind.
    NotComparable,
}

/// An app group led here whose state is not compared with every other voter's yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotCompared {
    pub app: String,
    pub group: GroupId,
    /// Since when (Unix ms).
    pub since: u64,
    pub missing: BTreeMap<NodeId, Missing>,
}

/// The comparisons of one app group led here.
#[derive(Debug, Default)]
struct Round {
    term: u64,
    /// The voters compared in this term.
    compared: BTreeSet<NodeId>,
    missing: BTreeMap<NodeId, Missing>,
    /// Since when some are missing (Unix ms).
    since: u64,
}

/// What a comparison reads of the answer to `POST /internal/digests`.
#[derive(Debug, Deserialize)]
struct LatestDigests {
    groups: BTreeMap<GroupId, Digests>,
}

/// The digest `of` has at `index`, where it still knows one.
fn digest_at(of: &Digests, index: u64) -> Option<StateDigest> {
    let mut known = of.recorded.iter().chain([&of.applied]);
    known.find(|d| d.index == index).map(|d| d.digest)
}

fn sighting(
    index: u64,
    digests: impl IntoIterator<Item = (NodeId, StateDigest)>,
) -> Option<Sighting> {
    let digests = digests.into_iter().map(|(id, d)| (id, d.to_string()));
    Sighting::of(index, calimero_log::DIGEST_VERSION, &digests.collect())
}

/// The difference `me` is part of among `replicas`' digests, at the index most of them recorded
/// one at, and of those the latest.
fn widest(me: NodeId, replicas: &BTreeMap<NodeId, Digests>) -> Option<Sighting> {
    let mut at: BTreeMap<u64, BTreeMap<NodeId, StateDigest>> = BTreeMap::new();
    for (id, digests) in replicas {
        for d in digests.recorded.iter().chain([&digests.applied]) {
            let _same = at.entry(d.index).or_default().insert(*id, d.digest);
        }
    }
    at.into_iter()
        .filter(|(_, digests)| digests.contains_key(&me))
        .filter_map(|(index, digests)| sighting(index, digests))
        .max_by_key(|s| (s.nodes().count(), s.index))
}

/// What this node found by comparing, until root's log has it.
#[derive(Debug, Default)]
pub(crate) struct Differences {
    /// By app group ([`ROW`]).
    kept: Mutex<BTreeMap<GroupId, DifferenceRecord>>,
    /// Whether the disk did not take `kept` as it is: the next pass writes it again.
    unsaved: std::sync::atomic::AtomicBool,
    /// By app group led here.
    rounds: Mutex<BTreeMap<GroupId, Round>>,
}

/// Each change under these locks is one insert or retain, so a holder that panicked left it whole.
fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Differences {
    /// Those `engine`'s store holds.
    pub(crate) fn load(engine: &calimero_log::Engine) -> eyre::Result<Self> {
        let rows = engine.get_node_meta(ROW)?.unwrap_or_default();
        Ok(Self {
            kept: Mutex::new(rows),
            ..Self::default()
        })
    }
}

impl Node {
    /// What is known of a difference between the replicas of `app`'s group `group`, also of one the
    /// app left. [`Found::NotKnown`] while this node is behind root, below the cluster version that
    /// records differences, for an app root does not hold or another app's group, and for the group
    /// `app` runs on unless this node leads it and compared itself with every other voter since.
    ///
    /// `at_least` is the index of root's log the answer must hold: `None` asks root's leader for
    /// it, one round. A pass over many apps asks with `None` once and gives the
    /// [`DifferenceState::root_index`] it got for the others, which then cost no round.
    pub async fn difference_state(
        &self,
        app: &str,
        group: GroupId,
        at_least: Option<u64>,
    ) -> DifferenceState {
        let open_here = |root_index| DifferenceState {
            found: Found::Open,
            root_index,
        };
        if self.unreported(group) {
            return open_here(None);
        }
        let (index, caught_up) = match at_least {
            None => self.sys_fresh_index().await,
            Some(_) => (at_least, self.sys_fresh_from(at_least).await),
        };
        let root_index = index.filter(|_| caught_up);
        // Read before root's record, which has what leaves this node's row.
        let (compared, unreported) = (self.compared_with_all(group), self.unreported(group));
        if unreported {
            return open_here(root_index);
        }
        let hosted = self.app_group(group).is_some();
        let found = self.sys(|s| {
            let record = s.apps.differences.get(&group);
            let Some(runs_on) = s.apps.records.get(app).map(|a| a.group) else {
                return Found::NotKnown;
            };
            if root_index.is_none()
                || !s.cluster_brings(Feature::ProvenHistory)
                || record.is_some_and(|r| r.app != app)
            {
                return Found::NotKnown;
            }
            match record {
                Some(r) if r.is_open() => Found::Open,
                _ if (runs_on == group || hosted) && !compared => Found::NotKnown,
                Some(DifferenceRecord {
                    decided_at: Some(at),
                    ..
                }) => Found::Closed { decided_at_ms: *at },
                _ => Found::Never,
            }
        });
        DifferenceState { found, root_index }
    }

    /// Whether a difference between `group`'s replicas is known here and not decided, from the
    /// moment this node found it. `false` proves nothing: ask [`Self::difference_state`].
    #[must_use]
    pub fn differs(&self, group: GroupId) -> bool {
        self.unreported(group)
            || self.sys(|s| (s.apps.differences.get(&group)).is_some_and(DifferenceRecord::is_open))
    }

    /// Whether this node found a difference of `group` that root's log does not have.
    fn unreported(&self, group: GroupId) -> bool {
        self.unreported_differences().contains_key(&group)
    }

    /// The differences this node found that root's log does not have yet, by app group.
    #[must_use]
    pub fn unreported_differences(&self) -> BTreeMap<GroupId, DifferenceRecord> {
        let mut kept = lock(&self.differences.kept).clone();
        kept.retain(|group, r| {
            r.open.retain(|s| !self.root_has(*group, s));
            r.is_open()
        });
        kept
    }

    /// The differences in root's log that wait for the operator, by app group.
    #[must_use]
    pub fn open_differences(&self) -> BTreeMap<GroupId, DifferenceRecord> {
        self.sys(|s| {
            let open = s.apps.differences.iter().filter(|(_, r)| r.is_open());
            open.map(|(group, r)| (*group, r.clone())).collect()
        })
    }

    fn root_has(&self, group: GroupId, sighting: &Sighting) -> bool {
        self.sys(|s| {
            let record = s.apps.differences.get(&group);
            record.is_some_and(|r| r.full || r.knows(sighting))
        })
    }

    /// Store that `group`'s replicas, this node among them, had these `digests` at `index`, unless
    /// they agree or root's log says so already.
    pub fn note_difference(
        &self,
        group: GroupId,
        index: u64,
        digests: &BTreeMap<NodeId, StateDigest>,
    ) {
        if let Some(found) = sighting(index, digests.iter().map(|(id, d)| (*id, *d))) {
            self.note(group, found, &[]);
        }
    }

    /// [`Self::note_difference`], in place of those of `narrower` that `found` shows.
    fn note(&self, group: GroupId, found: Sighting, narrower: &[Sighting]) {
        let hosted = self.app_group(group);
        let hosted = hosted.map(|g| g.read_local(|m, _| m.app_id.clone()));
        let app = hosted
            .or_else(|| self.sys_machine(|m| m.app_of_group(group).map(|a| a.app_id.clone())));
        let Some(app) = app.filter(|_| !self.root_has(group, &found)) else {
            return;
        };
        let mut kept = lock(&self.differences.kept);
        let record = kept.entry(group).or_default();
        record.app = app;
        record
            .open
            .retain(|s| !(narrower.contains(s) && found.shows(s)));
        record.add(found);
        self.save_differences(&kept);
    }

    /// After a comparison: store the differences it found in the app groups led here, note whom it
    /// was made with, and bring root's log what it does not have.
    pub(super) async fn tend_differences(&self, compared: &[Compared]) {
        let me = self.config.node_id;
        let mut pairs: BTreeMap<GroupId, Vec<Sighting>> = BTreeMap::new();
        for c in compared {
            let Comparison::Differ {
                index,
                ours,
                theirs,
            } = c.outcome
            else {
                continue;
            };
            let pair = sighting(index, [(me, ours), (c.peer, theirs)]);
            if let Some(pair) = pair.filter(|_| self.app_group(c.group).is_some()) {
                self.note(c.group, pair.clone(), &[]);
                pairs.entry(c.group).or_default().push(pair);
            }
        }
        for (group, found) in self.widest_differences(pairs.keys().copied()).await {
            self.note(group, found, &pairs[&group]);
        }
        self.note_rounds(compared);
        self.report_agreements(compared).await;
        self.report_differences().await;
    }

    /// Note whom each app group led here was compared with, once what that found is stored.
    fn note_rounds(&self, compared: &[Compared]) {
        let me = self.config.node_id;
        let now = now_ms();
        let recorded = self.feature_logged(Feature::ProvenHistory);
        let of = |group, peer: NodeId| {
            let mut of = compared.iter().filter(|c| c.group == group);
            of.find(|c| c.peer == peer).map(|c| c.outcome)
        };
        let led: Vec<_> = (self.app_groups().iter())
            .map(|g| (g.id(), g.status()))
            .filter(|(_, status)| status.is_leader)
            .collect();
        let mut rounds = lock(&self.differences.rounds);
        rounds.retain(|group, _| led.iter().any(|(g, _)| g == group));
        for (group, status) in led {
            let round = rounds.entry(group).or_default();
            if round.term != status.term {
                round.compared.clear();
                round.term = status.term;
            }
            let was_whole = round.missing.is_empty();
            round.missing.clear();
            for peer in status.voters.into_iter().filter(|p| *p != me) {
                let why = match of(group, peer) {
                    Some(Comparison::Agree { .. } | Comparison::Differ { .. }) => {
                        let _new = round.compared.insert(peer);
                        continue;
                    }
                    _ if round.compared.contains(&peer) => continue,
                    Some(Comparison::Unknown) => Missing::NotComparable,
                    None => Missing::NoDigests,
                };
                let _new = round.missing.insert(peer, why);
            }
            // Below that cluster version nothing waits for a comparison.
            if was_whole || !recorded {
                round.since = now;
            }
        }
    }

    /// Whether this node leads `group` and compared itself with every other voter since it does.
    fn compared_with_all(&self, group: GroupId) -> bool {
        let status = self.app_group(group).map(|g| g.status());
        let Some(status) = status.filter(|s| s.is_leader) else {
            return false;
        };
        let rounds = lock(&self.differences.rounds);
        let round = rounds.get(&group).filter(|r| r.term == status.term);
        (status.voters.iter())
            .all(|v| *v == self.config.node_id || round.is_some_and(|r| r.compared.contains(v)))
    }

    /// The app groups led here for which [`Self::difference_state`] is not known because a voter
    /// was not compared yet.
    #[must_use]
    pub fn apps_not_compared(&self) -> Vec<NotCompared> {
        let rounds = lock(&self.differences.rounds);
        let waiting = rounds.iter().filter(|(_, r)| !r.missing.is_empty());
        let named = |(group, r): (&GroupId, &Round)| {
            let hosted = self.app_group(*group)?;
            Some(NotCompared {
                app: hosted.read_local(|m, _| m.app_id.clone()),
                group: *group,
                since: r.since,
                missing: r.missing.clone(),
            })
        };
        waiting.filter_map(named).collect()
    }

    /// The difference most replicas of each of `groups`, led here, are known in: a comparison
    /// names two nodes and says nothing of the digest of one that agrees.
    async fn widest_differences(
        &self,
        groups: impl Iterator<Item = GroupId>,
    ) -> BTreeMap<GroupId, Sighting> {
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
        let found = |(group, known)| widest(me, &known).map(|d| (group, d));
        replicas.into_iter().filter_map(found).collect()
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

    /// Bring root's log the differences found here that it does not have, and let go of those it
    /// has. What it does not take stays for the next pass.
    async fn report_differences(&self) {
        self.drop_reported();
        for (group, held) in self.unreported_differences() {
            // An app deleted before its difference was reported has none to decide on.
            let gone = |s: &crate::system::SystemState| !s.apps.records.contains_key(&held.app);
            if self.app_group(group).is_none()
                && self.sys(gone)
                && self.sys_caught_up().await
                && self.sys(gone)
            {
                let mut kept = lock(&self.differences.kept);
                let _deleted = kept.remove(&group);
                self.save_differences(&kept);
                continue;
            }
            for sighting in held.open {
                let more = (lock(&self.differences.kept).get(&group)).is_some_and(|r| r.full);
                let report = SystemCmd::ReportDifference {
                    app_id: held.app.clone(),
                    group,
                    index: sighting.index,
                    version: sighting.version,
                    digests: sighting.digests(),
                    more,
                    by: self.config.node_id,
                    at: now_ms(),
                };
                match self.sys_write(&report).await {
                    Ok(_) => self.drop_sighting(group, &sighting, more),
                    Err(e) if e.code == crate::api::FEATURE_NOT_ACTIVE => return,
                    Err(e) => {
                        warn!(group, app = held.app, code = %e.code, error = %e.message,
                            "a difference between replicas is not in root's log yet: it is \
                             reported again with the next comparison");
                        // Each other one would wait as long.
                        if e.status == 503 {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Let go of `reported` of `group`, unless more were found meanwhile than its report `said`.
    fn drop_sighting(&self, group: GroupId, reported: &Sighting, said: bool) {
        let mut kept = lock(&self.differences.kept);
        let Some(record) = kept.get_mut(&group).filter(|r| said || !r.full) else {
            return;
        };
        record.open.retain(|s| s != reported);
        if record.open.is_empty() {
            let _reported = kept.remove(&group);
        }
        self.save_differences(&kept);
    }

    /// Let go of the differences root's log has, and write again what the disk did not take.
    fn drop_reported(&self) {
        let mut kept = lock(&self.differences.kept);
        let before = kept.clone();
        kept.retain(|group, r| {
            r.open.retain(|s| !self.root_has(*group, s));
            !r.open.is_empty()
        });
        if *kept != before || self.differences.unsaved.load(Relaxed) {
            self.save_differences(&kept);
        }
    }

    /// Log that a node a decision named wrong had the state of another again, so that a later
    /// difference of it is a new one.
    async fn report_agreements(&self, compared: &[Compared]) {
        let me = self.config.node_id;
        for c in compared {
            let Comparison::Agree { index } = c.outcome else {
                continue;
            };
            let repaired = self.sys(|s| {
                let record = s.apps.differences.get(&c.group)?;
                let wrong =
                    |n: &NodeId| (record.settled.get(n)).is_some_and(|s| s.again_after.is_none());
                let node = match (wrong(&c.peer), wrong(&me)) {
                    (true, false) => c.peer,
                    (false, true) => me,
                    _ => return None,
                };
                record.repaired_by(node, index).then_some(node)
            });
            let Some(node) = repaired else { continue };
            let agreed = SystemCmd::NoteAgreement {
                group: c.group,
                index,
                nodes: [node].into(),
                by: me,
            };
            if let Err(e) = self.sys_write(&agreed).await {
                debug!(group = c.group, node, code = %e.code, "an agreement was not logged");
            }
        }
    }

    /// Refuse a system command of `caller`'s about differences that is not its own, or that this
    /// node, where it hosts the group, knows to be wrong.
    pub(crate) fn judge_report(&self, caller: NodeId, cmd: &SystemCmd) -> Result<(), ApiError> {
        let (group, index, by, digests) = match cmd {
            SystemCmd::ReportDifference {
                group,
                index,
                by,
                digests,
                ..
            } => (*group, *index, *by, Some(digests)),
            SystemCmd::NoteAgreement {
                group, index, by, ..
            } => (*group, *index, *by, None),
            _ => return Ok(()),
        };
        if by != caller {
            return Err(ApiError::forbidden("a node reports in its own name only"));
        }
        let Some((status, ours)) = self
            .app_group(group)
            .and_then(|_| self.group_digests(group))
        else {
            return Ok(());
        };
        if index > status.applied {
            return Err(ApiError::unavailable(
                "this replica has not applied the index of that report; try again",
            ));
        }
        let said = digests.and_then(|d| d.get(&self.config.node_id));
        let known = ours.and_then(|d| digest_at(&d, index));
        let as_here = said
            .zip(known)
            .map(|(said, known)| *said == known.to_string());
        if as_here == Some(false) {
            return Err(ApiError::forbidden(
                "this replica had another state at that index than the report says",
            ));
        }
        // One that left the group since is heard where this replica bears it out.
        if !status.voters.contains(&caller) && as_here != Some(true) {
            return Err(ApiError::forbidden(
                "the reporting node is no voter of that group",
            ));
        }
        Ok(())
    }

    fn save_differences(&self, kept: &BTreeMap<GroupId, DifferenceRecord>) {
        let written = self.put_differences(kept);
        self.differences.unsaved.store(written.is_err(), Relaxed);
        if let Err(e) = written {
            error!(error = %e, "the differences between replicas could not be stored: \
                a restart before root's log has them forgets them");
        }
    }

    fn put_differences(&self, kept: &BTreeMap<GroupId, DifferenceRecord>) -> eyre::Result<()> {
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

    fn at(index: u64, digests: &[(NodeId, u8)]) -> Option<Sighting> {
        sighting(index, digests.iter().map(|(id, d)| (*id, digest(*d))))
    }

    /// The index that shows a difference among the most replicas is taken, the latest of those,
    /// and none where they agree or this node knows no digest.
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
        assert_eq!(widest(1, &replicas), at(50, &[(1, 5), (2, 5), (3, 8)]));
        replicas.get_mut(&3).unwrap().applied.index = 40;
        assert_eq!(widest(1, &replicas), at(32, &[(1, 2), (2, 2), (3, 9)]));
        assert_eq!(widest(4, &replicas), None);
        let _gone = replicas.remove(&3);
        assert_eq!(widest(1, &replicas), None);
    }
}
