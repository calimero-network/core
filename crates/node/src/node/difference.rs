//! A difference between an app's replicas, until root's log has it.
//!
//! A comparison of digests ([`super::digests`]) forgets a difference once the replicas agree
//! again, though what the wrong one served meanwhile stays wrong. So the leader, which alone
//! compares, stores each in its own store and reports it to root (`ReportDifference`), where it is
//! open until the operator decides ([`DifferenceRecord`]). Its own copy goes only once root's log
//! has it, also when this node keeps no replica of the app by then.
//!
//! [`Node::recorded_difference`] answers what is recorded of an app group;
//! [`Node::difference_state`] also needs that this node, leading the group, compared itself with
//! every other voter.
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
use crate::backup::pack::{Doubt, History};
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
    /// No difference has reached root so far, which is not that there was none: a node that found
    /// one may not have reported it yet.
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

/// Why this leader's state was not compared with a voter's the last time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Missing {
    /// It sent no digests of the app: it is down, unreachable, or has no whole copy.
    NoDigests,
    /// It lags too far, or runs a release whose digests are of another kind.
    NotComparable,
}

/// An app group led here whose last comparison was not with every other voter.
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

impl NotCompared {
    /// Whether that lasts for [`NOT_COMPARED_FOR`] at `now` (Unix ms).
    #[must_use]
    pub fn is_long(&self, now: u64) -> bool {
        u128::from(now.saturating_sub(self.since)) >= NOT_COMPARED_FOR.as_millis()
    }
}

impl Round {
    /// Note a comparison at `now` with the other `voters` of `term`, by what it `found` of each.
    /// Where the cluster does not record differences, nothing waits for one.
    fn tend(
        &mut self,
        term: u64,
        voters: impl Iterator<Item = NodeId>,
        found: impl Fn(NodeId) -> Option<Comparison>,
        (now, recorded): (u64, bool),
    ) {
        if self.term != term {
            self.compared.clear();
            self.term = term;
        }
        let was_whole = self.missing.is_empty();
        self.missing.clear();
        for peer in voters {
            let why = match found(peer) {
                Some(Comparison::Agree { .. } | Comparison::Differ { .. }) => {
                    let _new = self.compared.insert(peer);
                    continue;
                }
                Some(Comparison::Unknown) => Missing::NotComparable,
                None => Missing::NoDigests,
            };
            let _new = self.missing.insert(peer, why);
        }
        if was_whole || !recorded {
            self.since = now;
        }
    }
}

/// What a comparison reads of the answer to `POST /internal/digests`.
#[derive(Debug, Deserialize)]
struct LatestDigests {
    groups: BTreeMap<GroupId, Digests>,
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
        for (index, digest) in digests.at() {
            let _same = at.entry(index).or_default().insert(*id, digest);
        }
    }
    at.into_iter()
        .filter(|(_, digests)| digests.contains_key(&me))
        .filter_map(|(index, digests)| sighting(index, digests))
        .max_by_key(|s| (s.nodes().count(), s.index))
}

/// The bodies that ask one peer for its digests of `groups`.
fn asks_of(groups: &[GroupId]) -> Vec<serde_json::Value> {
    let chunks = groups.chunks(DIGEST_GROUPS_PER_ASK);
    chunks.map(|c| serde_json::json!({ "groups": c })).collect()
}

/// [`widest`] of each group of `ours`, with what each peer answered.
fn widest_of(
    me: NodeId,
    ours: BTreeMap<GroupId, Digests>,
    answers: Vec<(NodeId, Vec<serde_json::Value>)>,
) -> BTreeMap<GroupId, Sighting> {
    let mut replicas: BTreeMap<GroupId, BTreeMap<NodeId, Digests>> = (ours.into_iter())
        .map(|(group, digests)| (group, [(me, digests)].into()))
        .collect();
    for (peer, answers) in answers {
        for answer in answers {
            let Ok(answer) = serde_json::from_value::<LatestDigests>(answer) else {
                continue;
            };
            for (group, digests) in answer.groups {
                if let Some(known) = replicas.get_mut(&group) {
                    if known[&me].version == digests.version {
                        let _peer = known.insert(peer, digests);
                    }
                }
            }
        }
    }
    let found = |(group, known)| widest(me, &known).map(|d| (group, d));
    replicas.into_iter().filter_map(found).collect()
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
    /// What root's log has of a difference between the replicas of `app`'s group `group`, also of
    /// one the app left, and what this node noticed itself; on any node. For marking a copy proven
    /// and for a former leader's own check: [`Found::Never`] says that none was reported, not that
    /// the replicas were compared ([`Self::difference_state`]). [`Found::NotKnown`] while this node
    /// is behind root, below the cluster version that records differences, and for an app root does
    /// not hold or another app's group.
    ///
    /// `at_least` is the index of root's log the answer must hold: `None` asks root's leader for
    /// it, one round. A pass over many apps asks with `None` once and gives the
    /// [`DifferenceState::root_index`] it got for the others, which then cost no round.
    pub async fn recorded_difference(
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
        if self.unreported(group) {
            return open_here(root_index);
        }
        let found = self.sys(|s| {
            let record = s.apps.differences.get(&group);
            if root_index.is_none()
                || !s.cluster_brings(Feature::ProvenHistory)
                || !s.apps.records.contains_key(app)
                || record.is_some_and(|r| r.app != app)
            {
                return Found::NotKnown;
            }
            match record {
                Some(r) if r.is_open() => Found::Open,
                Some(DifferenceRecord {
                    decided_at: Some(at),
                    ..
                }) => Found::Closed { decided_at_ms: *at },
                _ => Found::Never,
            }
        });
        DifferenceState { found, root_index }
    }

    /// What stands against the proofs of the states `app` had in `group`: root's records as this
    /// node has them, and what this node found that root's log does not have yet. A difference in a
    /// group the app left counts from the first entry on: an undo or a restore brought its state.
    #[must_use]
    pub fn doubt_of(&self, app: &str, group: GroupId) -> Option<Doubt> {
        let here = |of: &BTreeMap<GroupId, DifferenceRecord>| -> Vec<Doubt> {
            let of = of.range(..=group).filter(|(_, r)| r.app == app);
            let doubt = |(g, r): (&GroupId, &DifferenceRecord)| Doubt {
                from: r.from.filter(|_| *g == group).unwrap_or(0),
                decided_at: r.decided_at,
                open: r.is_open(),
            };
            of.map(doubt).collect()
        };
        // Read before root's records, which have what leaves this node's row.
        let own = here(&self.unreported_differences());
        let all = own
            .into_iter()
            .chain(self.sys(|s| here(&s.apps.differences)));
        all.reduce(|a, b| Doubt {
            from: a.from.min(b.from),
            decided_at: a.decided_at.max(b.decided_at),
            open: a.open || b.open,
        })
    }

    /// [`Self::doubt_of`] every log of `app` in the cluster's present founding: root knows of no other.
    #[must_use]
    pub fn doubts_of(&self, app: &str) -> Vec<(History, Doubt)> {
        let Some(founding) = self.founding_id() else {
            return Vec::new();
        };
        let logs = |of: &BTreeMap<GroupId, DifferenceRecord>| -> Vec<GroupId> {
            let of = of.iter().filter(|(_, r)| r.app == app);
            of.map(|(group, _)| *group).collect()
        };
        let mut groups: BTreeSet<_> = logs(&self.unreported_differences()).into_iter().collect();
        groups.extend(self.sys(|s| logs(&s.apps.differences)));
        let doubts = groups.into_iter().filter_map(|group| {
            let of = History {
                app: app.to_owned(),
                group,
                founding: founding.clone(),
            };
            Some((of, self.doubt_of(app, group)?))
        });
        doubts.collect()
    }

    /// [`Self::recorded_difference`], and for the group `app` runs on [`Found::NotKnown`] unless
    /// this node leads it and compared itself with every other voter since it does. For the present
    /// leader's word before anything of the app is deleted.
    pub async fn difference_state(
        &self,
        app: &str,
        group: GroupId,
        at_least: Option<u64>,
    ) -> DifferenceState {
        // First: what the comparison found is stored by then, so the record below shows it.
        let compared = self.compared_with_all(group);
        let mut state = self.recorded_difference(app, group, at_least).await;
        let runs_on = self.sys(|s| s.apps.records.get(app).map(|a| a.group));
        let current = runs_on == Some(group) || self.app_group(group).is_some();
        if current && !compared && state.found != Found::Open {
            state.found = Found::NotKnown;
        }
        state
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
            r.open.retain(|s| self.is_to_report(*group, s));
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

    fn had_part_in(&self, sighting: &Sighting) -> bool {
        sighting.digest_of(self.config.node_id).is_some()
    }

    /// Whether root's log lacks `sighting` and would take it from this node.
    fn is_to_report(&self, group: GroupId, sighting: &Sighting) -> bool {
        self.had_part_in(sighting) && !self.root_has(group, sighting)
    }

    fn root_has(&self, group: GroupId, sighting: &Sighting) -> bool {
        self.sys(|s| {
            let record = s.apps.differences.get(&group);
            record.is_some_and(|r| r.needs_no(sighting))
        })
    }

    /// Store that `group`'s replicas, this node among them, had these `digests` at `index`, unless
    /// they agree or root's log says so already. One this node had no part in is not kept: root takes
    /// no report of it, so nobody could ever decide on it.
    pub fn note_difference(
        &self,
        group: GroupId,
        index: u64,
        digests: &BTreeMap<NodeId, StateDigest>,
    ) {
        let found = sighting(index, digests.iter().map(|(id, d)| (*id, *d)));
        if let Some(found) = found.filter(|f| self.had_part_in(f)) {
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
    /// was made with, and bring root's log what it does not have. `only` those groups were compared.
    pub(super) async fn tend_differences(
        &self,
        compared: &[Compared],
        only: Option<&BTreeSet<GroupId>>,
    ) {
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
        self.note_rounds(compared, only);
        self.report_agreements(compared).await;
        self.report_differences().await;
    }

    /// Note whom each app group led here was compared with, once what that found is stored.
    fn note_rounds(&self, compared: &[Compared], only: Option<&BTreeSet<GroupId>>) {
        let me = self.config.node_id;
        let at = (now_ms(), self.feature_logged(Feature::ProvenHistory));
        let led: BTreeMap<GroupId, calimero_log::Status> = (self.app_groups().iter())
            .map(|g| (g.id(), g.status()))
            .filter(|(_, status)| status.is_leader)
            .collect();
        let mut rounds = lock(&self.differences.rounds);
        rounds.retain(|group, _| led.contains_key(group));
        for (group, status) in led {
            if only.is_some_and(|only| !only.contains(&group)) {
                continue;
            }
            let found = |peer| {
                let with = |c: &&Compared| (c.group, c.peer) == (group, peer);
                compared.iter().find(with).map(|c| c.outcome)
            };
            let others = status.voters.into_iter().filter(|p| *p != me);
            let round = rounds.entry(group).or_default();
            round.tend(status.term, others, found, at);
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

    /// The app groups led here of which the last comparison lacked a voter, also one compared earlier
    /// in the term: until each agrees again, none of their uploaded backups is deleted.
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
        #[cfg(feature = "testing")]
        if crate::testing::differences_unanswered(&self.config.data_dir) {
            return BTreeMap::new();
        }
        let groups: Vec<GroupId> = groups.collect();
        let here = |g: &GroupId| Some((*g, self.group_digests(*g)?.1?));
        let ours: BTreeMap<GroupId, Digests> = groups.iter().filter_map(here).collect();
        let peers = self.members_of(&groups).into_iter();
        let asks = peers.map(|(peer, groups)| async move {
            let asks = asks_of(&groups);
            (peer, self.ask_each(peer, "internal/digests", &asks).await)
        });
        let answers = futures_util::future::join_all(asks).await;
        widest_of(self.config.node_id, ours, answers)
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
    pub(super) async fn ask_each<B: Serialize>(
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
            if self.sys(gone) {
                if !self.sys_caught_up().await {
                    return;
                }
                if self.sys(gone) {
                    let mut kept = lock(&self.differences.kept);
                    let _deleted = kept.remove(&group);
                    self.save_differences(&kept);
                }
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
                    founding: self.sys(|s| s.founding_id.clone()),
                    agreed: sighting.agreed.clone(),
                    // For a node that leads root itself: another that hears it sets its own.
                    confirmed: Some(self.config.node_id),
                    by: self.config.node_id,
                    at: crate::api::command_time_ms(self),
                };
                match self.sys_write(&report).await {
                    Ok(_) => self.drop_sighting(group, &sighting, more),
                    Err(e) if e.code == crate::api::FEATURE_NOT_ACTIVE => return,
                    Err(e) => {
                        warn!(group, app = held.app, code = %e.code,
                            "a difference between replicas is not in root's log yet: it is \
                             reported again with the next comparison");
                        // Root does not answer: each other one would wait as long.
                        if e.code == "UNAVAILABLE" {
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
            r.open.retain(|s| self.is_to_report(*group, s));
            !r.open.is_empty()
        });
        if *kept != before || self.differences.unsaved.load(Relaxed) {
            self.save_differences(&kept);
        }
    }

    /// Forget `group`'s row, which a decision that brought it to root ended, unless it is another
    /// than `decided` by now.
    pub(crate) fn drop_decided(&self, group: GroupId, decided: &DifferenceRecord) {
        let mut kept = lock(&self.differences.kept);
        if kept.get(&group) == Some(decided) {
            let _decided = kept.remove(&group);
            self.save_differences(&kept);
        }
    }

    /// Note which nodes had one state again, so that a later difference of theirs is a new one: in
    /// this node's own row, and in root's log where that says anything new.
    async fn report_agreements(&self, compared: &[Compared]) {
        let me = self.config.node_id;
        for c in compared {
            let Comparison::Agree { index } = c.outcome else {
                continue;
            };
            let nodes = BTreeSet::from([me, c.peer]);
            {
                let mut kept = lock(&self.differences.kept);
                let held = kept.get_mut(&c.group);
                if held.is_some_and(|r| r.agree(&nodes, index)) {
                    self.save_differences(&kept);
                }
            }
            let is_new = self.sys(|s| {
                let record = s.apps.differences.get(&c.group);
                record.is_some_and(|r| r.clone().agree(&nodes, index))
            });
            if !is_new {
                continue;
            }
            let agreed = SystemCmd::NoteAgreement {
                group: c.group,
                index,
                nodes: [c.peer].into(),
                by: me,
            };
            if let Err(e) = self.sys_write(&agreed).await {
                debug!(group = c.group, peer = c.peer, code = %e.code, "an agreement was not logged");
                if e.code == "UNAVAILABLE" {
                    return;
                }
            }
        }
    }

    /// Refuse a system command of `caller`'s about differences that is not its own, or that this
    /// node, where it hosts the group, knows to be wrong. A report it cannot check is taken, and
    /// says so: the node that made it may be the only one left that knows.
    pub(crate) fn judge_report(&self, caller: NodeId, cmd: &mut SystemCmd) -> Result<(), ApiError> {
        let (group, index, by, report) = match cmd {
            SystemCmd::ReportDifference {
                group,
                index,
                by,
                digests,
                confirmed,
                at,
                ..
            } => {
                *confirmed = None;
                // A decision is later than the reports it is on.
                *at = (*at).min(crate::api::command_time_ms(self));
                (*group, *index, *by, Some((&*digests, confirmed)))
            }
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
        let said = (report.as_ref()).and_then(|(d, _)| d.get(&self.config.node_id));
        let known = ours.and_then(|d| d.at().remove(&index));
        let as_here = said
            .zip(known)
            .map(|(said, known)| *said == known.to_string());
        if as_here == Some(false) {
            return Err(ApiError::forbidden(
                "this replica had another state at that index than the report says",
            ));
        }
        // One that left the group since is heard unless this replica could bear it out and does not.
        let heard = as_here == Some(true) || report.is_some() && known.is_none();
        if !status.voters.contains(&caller) && !heard {
            return Err(ApiError::forbidden(
                "the reporting node is no voter of that group",
            ));
        }
        if let Some((_, confirmed)) = report {
            *confirmed = (as_here == Some(true)).then_some(self.config.node_id);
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

    fn digests(version: u32, applied: (u64, u8), recorded: &[(u64, u8)]) -> Digests {
        let at_index = |&(index, d): &(u64, u8)| json!({ "index": index, "digest": digest(d) });
        let recorded: Vec<_> = recorded.iter().map(at_index).collect();
        let applied = at_index(&applied);
        let digests = json!({ "version": version, "applied": applied, "recorded": recorded });
        serde_json::from_value(digests).unwrap()
    }

    /// The index that shows a difference among the most replicas is taken, the latest of those,
    /// and none where they agree or this node knows no digest.
    #[test]
    fn the_widest_difference_is_the_latest_most_replicas_recorded() {
        let of = |applied, recorded: &[_]| digests(1, applied, recorded);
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

    /// A replica whose digests are of another kind is left out: they differ for equal states.
    #[test]
    fn digests_of_another_kind_are_no_difference() {
        let ours = || [(7, digests(1, (50, 5), &[]))].into();
        let answer = |version, d| json!({ "groups": { "7": digests(version, (50, d), &[]) } });
        let found = |answers: Vec<_>| widest_of(1, ours(), answers).remove(&7);
        assert_eq!(found(vec![(2, vec![answer(2, 9)])]), None);
        let both = vec![(2, vec![answer(2, 9)]), (3, vec![answer(1, 8)])];
        assert_eq!(found(both), at(50, &[(1, 5), (3, 8)]));
    }

    /// A peer that replicates more groups than one request may name is asked for all of them.
    #[test]
    fn more_groups_than_one_request_names_are_asked_for_in_several() {
        let groups: Vec<GroupId> = (0..600).collect();
        let named: Vec<Vec<GroupId>> = (asks_of(&groups).into_iter())
            .map(|ask| serde_json::from_value(ask["groups"].clone()).unwrap())
            .collect();
        assert!(named.iter().all(|n| n.len() <= DIGEST_GROUPS_PER_ASK));
        assert_eq!(named.concat(), groups);
    }

    /// After each comparison a leader says which voter was missing, why and since when.
    #[test]
    fn a_leader_says_which_voter_its_last_comparison_lacked() {
        let agree = Some(Comparison::Agree { index: 1 });
        let mut round = Round::default();
        let mut tend = |term, voters: &[NodeId], found: &[Option<Comparison>], now, recorded| {
            let of = |peer| found[usize::try_from(peer).unwrap() - 2];
            round.tend(term, voters.iter().copied(), of, (now, recorded));
            let missing: Vec<_> = round.missing.iter().map(|(id, why)| (*id, *why)).collect();
            (missing, round.since)
        };
        let unknown = Some(Comparison::Unknown);
        let two = vec![(3, Missing::NotComparable)];
        assert_eq!(tend(1, &[2, 3], &[agree, unknown], 10, true), (two, 10));
        let gone = vec![(3, Missing::NoDigests)];
        let both = vec![(2, Missing::NoDigests), (3, Missing::NoDigests)];
        assert_eq!(
            tend(1, &[2, 3], &[None, None], 20, true),
            (both.clone(), 10),
            "also one compared before"
        );
        assert_eq!(
            tend(1, &[2], &[agree], 30, true).0,
            vec![],
            "it was moved off"
        );
        assert_eq!(tend(2, &[2, 3], &[None, None], 40, true), (both, 40));
        assert_eq!(
            tend(3, &[2, 3], &[agree, None], 50, true),
            (gone.clone(), 40)
        );
        assert_eq!(
            tend(3, &[2, 3], &[agree, None], 60, false),
            (gone.clone(), 60)
        );
        assert_eq!(tend(3, &[2, 3], &[agree, None], 70, true), (gone, 60));
    }

    /// An app counts as not compared once an hour has passed.
    #[test]
    fn an_app_is_not_compared_for_long_after_an_hour() {
        let waiting = NotCompared {
            app: "a".into(),
            group: 7,
            since: 1_000,
            missing: BTreeMap::new(),
        };
        assert!(!waiting.is_long(3_600_999));
        assert!(waiting.is_long(3_601_000));
        assert!(!waiting.is_long(0));
    }
}
