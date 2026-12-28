//! Differences between an app's replicas, kept until the operator decides which state was right.
//!
//! The leader of an app's group compares its replicas' state digests and reports each difference
//! (`ReportDifference`) to root, which every node holds: so it outlasts a move, a restore, an undo
//! and a new founding. Root keeps one [`DifferenceRecord`] for each app group; reports only add to
//! it, and only the operator's decisions (`DecideDifference`) close it.
//!
//! Spec: [State digests](https://calimero-network.github.io/core/protocol/replication/#state-digests)

use super::*;

/// The most nodes one report names.
pub const MAX_DIFFERING_NODES: usize = 64;
/// The most open sightings one group's record keeps: one more marks it `full`.
pub const MAX_SIGHTINGS: usize = 16;
/// The most groups an app left that root keeps, the latest: a report on another is refused.
pub const MAX_EARLIER_GROUPS: usize = 16;

/// A decision on a sighting that is not, or no longer, as the operator saw it.
pub const DIFFERENCE_CHANGED: Rejection = Rejection::new(
    RejectionKind::DifferenceChanged,
    "the difference is not as it was signed for: look at it again and decide on what it shows now",
);
/// A decision that no replica was right, for the group the app runs on.
pub const STILL_IN_GROUP: Rejection = Rejection::new(
    RejectionKind::StillInGroup,
    "the app still runs on this group: decide on each difference shown, or restore it from a backup first, which puts it into a new group",
);
/// A decision for a side none of whose nodes keeps a replica.
pub(super) const RIGHT_SIDE_LEFT: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "no replica of the app is known to have had the state named right",
);
pub(super) const NO_DIFFERENCE_REPORTED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a report names 2 to 64 nodes, the one that reports among them, and at least two different digests",
);
const UNKNOWN_GROUP: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the app never ran on that group, as far as this founding of the cluster knows",
);

/// The states an app's replicas had at one log index, at least two of them different.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sighting {
    pub index: u64,
    /// `calimero_log::DIGEST_VERSION` of the digests.
    pub version: u32,
    /// The nodes that had the same state, by its digest (hex).
    pub sides: BTreeMap<String, BTreeSet<u64>>,
    /// Who reported it, and when (Unix ms).
    #[serde(default)]
    pub reported: BTreeMap<u64, u64>,
    /// The nodes whose own digest is as each report says, by their own word. None: only the word of
    /// those that reported it.
    #[serde(default)]
    pub confirmed: BTreeSet<u64>,
    /// By node, the lowest later index known that it had the state of another at, or left the app:
    /// what it shows from there on is another difference.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agreed: BTreeMap<u64, u64>,
}

/// A node named wrong, or one of a closed record nobody was right in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    /// The index it was decided at.
    pub index: u64,
    /// From this index on a difference of it is a new one: the lowest known that it agreed again at,
    /// or `index` where it left the app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub again_after: Option<u64>,
}

/// What is known of the differences between the replicas of one app group.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DifferenceRecord {
    pub app: AppId,
    /// Those the operator has not decided on.
    pub open: Vec<Sighting>,
    /// More were reported than [`MAX_SIGHTINGS`]: signed off by a decision on the whole record.
    #[serde(default)]
    pub full: bool,
    /// Who reported more than it holds, and when (Unix ms).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub full_by: BTreeMap<u64, u64>,
    /// The lowest index one was ever reported at, decided or not; 0 when more were than it holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    /// When the operator decided last (Unix ms): later than any decision before on the app and any
    /// report in it, whatever the clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<u64>,
    /// The nodes decisions named wrong.
    #[serde(default)]
    pub settled: BTreeMap<u64, Settled>,
}

impl Sighting {
    /// The sighting of `digests` (hex) at `index`; `None` where fewer than two differ.
    #[must_use]
    pub fn of(index: u64, version: u32, digests: &BTreeMap<u64, String>) -> Option<Self> {
        let mut sides: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
        for (node, digest) in digests {
            let _new = sides.entry(digest.clone()).or_default().insert(*node);
        }
        (sides.len() > 1).then(|| Self {
            index,
            version,
            sides,
            reported: BTreeMap::new(),
            confirmed: BTreeSet::new(),
            agreed: BTreeMap::new(),
        })
    }

    pub fn nodes(&self) -> impl Iterator<Item = u64> + '_ {
        self.sides.values().flatten().copied()
    }

    /// Each node's digest.
    #[must_use]
    pub fn digests(&self) -> BTreeMap<u64, String> {
        let of = |(digest, nodes): (&String, &BTreeSet<u64>)| {
            let digest = digest.clone();
            let each = nodes.iter().map(move |n| (*n, digest.clone()));
            each.collect::<Vec<_>>()
        };
        self.sides.iter().flat_map(of).collect()
    }

    /// The digest `node` had.
    #[must_use]
    pub fn digest_of(&self, node: u64) -> Option<&str> {
        let side = self.sides.iter().find(|(_, nodes)| nodes.contains(&node));
        side.map(|(digest, _)| digest.as_str())
    }

    /// Whether `other` splits no two nodes that agree here, joins none that differ and names no
    /// further node.
    #[must_use]
    pub fn shows(&self, other: &Self) -> bool {
        let here = |node| self.digest_of(node);
        let nodes: BTreeSet<u64> = other.nodes().collect();
        nodes.iter().all(|a| {
            here(*a).is_some()
                && (nodes.iter())
                    .all(|b| (here(*a) == here(*b)) == (other.digest_of(*a) == other.digest_of(*b)))
        })
    }

    /// Whether `other` is this difference going on. One nobody confirmed says nothing of an index
    /// before its own, which may be made up.
    #[must_use]
    pub fn hides(&self, other: &Self) -> bool {
        let agreed = |n: u64| self.agreed.get(&n).is_some_and(|a| *a <= other.index);
        self.shows(other)
            && !other.nodes().any(agreed)
            && (other.index >= self.index || !self.confirmed.is_empty())
    }

    fn note_agreed(&mut self, agreed: impl IntoIterator<Item = (u64, u64)>) -> bool {
        let mut new = false;
        for (node, index) in agreed {
            if index >= self.index && self.digest_of(node).is_some() {
                let held = self.agreed.entry(node).or_insert(u64::MAX);
                new |= index < *held;
                *held = index.min(*held);
            }
        }
        new
    }

    /// Whether both are of one index and no node has two digests.
    fn joins(&self, other: &Self) -> bool {
        (self.index, self.version) == (other.index, other.version)
            && (other.nodes()).all(|n| {
                self.digest_of(n)
                    .is_none_or(|d| Some(d) == other.digest_of(n))
            })
    }

    /// What the operator signs of it: another once a node was added.
    #[must_use]
    pub fn seen(&self, app: &str, group: u64) -> String {
        seen(&json!([app, group, self.index, self.version, self.sides]))
    }
}

fn seen(what: &Value) -> String {
    let what = format!("calimero.difference.v1{what}");
    hex::encode(calimero_identity::sha256(what.as_bytes()))
}

/// Whether `digest` is a state digest as `StateDigest` writes it.
fn is_digest(digest: &String) -> bool {
    hex::decode(digest).is_ok_and(|b| b.len() == 32 && hex::encode(b) == *digest)
}

impl Settled {
    fn covers(&self, index: u64) -> bool {
        index <= self.index || self.again_after.is_none_or(|agreed| index < agreed)
    }

    /// Keep the lowest: whether `index` is.
    fn note_agreed(&mut self, index: u64) -> bool {
        let new = index >= self.index && self.again_after.is_none_or(|held| index < held);
        if new {
            self.again_after = Some(index);
        }
        new
    }
}

impl DifferenceRecord {
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.full || !self.open.is_empty()
    }

    /// Whether `new` says nothing this record does not: an open sighting shows it, or without the
    /// nodes already decided wrong it is no difference.
    #[must_use]
    pub fn knows(&self, new: &Sighting) -> bool {
        let settled = |n: &u64| self.settled.get(n).is_some_and(|s| s.covers(new.index));
        let undecided = |nodes: &&BTreeSet<u64>| nodes.iter().any(|n| !settled(n));
        self.open.iter().any(|s| s.hides(new)) || new.sides.values().filter(undecided).count() < 2
    }

    /// Whether a report of `new` changes nothing: it is known, and not of a lower index than all.
    #[must_use]
    pub fn holds(&self, new: &Sighting) -> bool {
        self.knows(new) && self.reaches(new.index)
    }

    /// Whether a node need not report `new`: [`Self::holds`] it, or is full, which hides it.
    #[must_use]
    pub fn needs_no(&self, new: &Sighting) -> bool {
        self.holds(new) || self.full && self.reaches(new.index)
    }

    /// Whether one was reported at `index` or before.
    #[must_use]
    pub fn reaches(&self, index: u64) -> bool {
        self.from.is_some_and(|from| from <= index)
    }

    /// Add `new`, unless it is known. Nothing is dropped for it: past the limits the record is
    /// `full`.
    pub fn add(&mut self, mut new: Sighting) {
        self.from = Some(self.from.map_or(new.index, |from| from.min(new.index)));
        for (node, index) in &new.agreed {
            if let Some(settled) = self.settled.get_mut(node) {
                let _new = settled.note_agreed(*index);
            }
        }
        if let Some(held) = self.open.iter_mut().find(|s| s.hides(&new)) {
            let _new = held.note_agreed(new.agreed);
            for (by, at) in new.reported {
                let _first = held.reported.entry(by).or_insert(at);
            }
            return;
        }
        if self.knows(&new) {
            return;
        }
        // What is known of its nodes counts for one told late too.
        let settled = self.settled.iter();
        let settled = settled.filter_map(|(n, s)| Some((*n, s.again_after?)));
        let open = self.open.iter().flat_map(|s| s.agreed.clone());
        let _known = new.note_agreed(settled.chain(open).collect::<Vec<_>>());
        if let Some(held) = self.open.iter_mut().find(|s| s.joins(&new)) {
            let nodes: BTreeSet<u64> = held.nodes().chain(new.nodes()).collect();
            if nodes.len() <= MAX_DIFFERING_NODES {
                for (digest, nodes) in new.sides {
                    held.sides.entry(digest).or_default().extend(nodes);
                }
                held.reported.extend(new.reported);
                if held.confirmed.is_empty() || new.confirmed.is_empty() {
                    held.confirmed.clear();
                } else {
                    held.confirmed.extend(new.confirmed);
                }
                let _new = held.note_agreed(new.agreed);
                return;
            }
        }
        if self.open.len() < MAX_SIGHTINGS {
            self.open.push(new);
        } else {
            self.full = true;
            self.full_by.extend(new.reported);
        }
    }

    /// Note that `nodes` had one state at `index`; whether that says anything new. The lowest index
    /// of each counts: a later one, true or not, hides nothing between.
    pub fn agree(&mut self, nodes: &BTreeSet<u64>, index: u64) -> bool {
        let mut new = false;
        for held in self.open.iter_mut().filter(|s| s.index < index) {
            // Those of one side had one state all along.
            if !held.sides.values().any(|side| nodes.is_subset(side)) {
                new |= held.note_agreed(nodes.iter().map(|n| (*n, index)));
            }
        }
        // Two found wrong that agree may both still be.
        let wrong = |n: &u64| self.settled.get(n).is_some_and(|s| s.covers(index));
        if !nodes.iter().all(wrong) {
            for node in nodes {
                if let Some(settled) = self.settled.get_mut(node).filter(|s| s.index < index) {
                    new |= settled.note_agreed(index);
                }
            }
        }
        new
    }

    /// Note that `node` was wrong at `index` and not known to be again before `agreed`.
    fn settle(&mut self, node: u64, index: u64, agreed: Option<u64>) {
        let held = self.settled.get(&node);
        if held.is_some_and(|s| s.index > index) {
            return;
        }
        let known = held.and_then(|s| s.again_after).filter(|a| *a >= index);
        let again_after = agreed.into_iter().chain(known).min();
        let _earlier = self.settled.insert(node, Settled { index, again_after });
    }

    /// Whether all it shows is decided and only what it could not hold waits to be signed off.
    #[must_use]
    pub fn only_full(&self) -> bool {
        self.full && self.open.is_empty()
    }

    /// Whether a node may bring it: within the limits of what reports make.
    fn is_bounded(&self) -> bool {
        self.open.len() <= MAX_SIGHTINGS
            && self.full_by.len() <= MAX_DIFFERING_NODES
            && (self.open.iter()).all(|s| {
                s.nodes().count() <= MAX_DIFFERING_NODES
                    && s.reported.len() <= MAX_DIFFERING_NODES
                    && s.sides.len() > 1
                    && s.sides.keys().all(is_digest)
            })
    }

    /// What the operator signs of the whole record.
    #[must_use]
    pub fn seen(&self, group: u64) -> String {
        let open: Vec<String> = (self.open.iter())
            .map(|s| s.seen(&self.app, group))
            .collect();
        seen(&json!([self.app, group, open, self.full, self.full_by]))
    }
}

/// What the operator signs to decide a difference (`<app> / __digest_difference / ..`).
#[must_use]
pub fn difference_args(group: u64, index: Option<u64>, seen: &str, right: Option<&str>) -> Value {
    json!({ "group": group, "index": index, "seen": seen, "right": right })
}

/// The difference that `digests` show at `index` in `app_id`'s group `group` of `founding`,
/// reported by `by`.
pub(super) fn report(
    state: &mut SystemState,
    (app_id, group, founding): (AppId, u64, Option<&str>),
    (index, version): (u64, u32),
    digests: &BTreeMap<u64, String>,
    agreed: BTreeMap<u64, u64>,
    (by, at, confirmed): (u64, u64, Option<u64>),
    more: bool,
) -> Result<Value, Rejection> {
    let runs_on = state.apps.records.get(&app_id).ok_or(NO_SUCH_APP)?.group;
    let named = digests.len() <= MAX_DIFFERING_NODES
        && digests.contains_key(&by)
        && digests.values().all(is_digest);
    let new = Sighting::of(index, version, digests).filter(|_| named);
    let mut new = new.ok_or(NO_DIFFERENCE_REPORTED)?;
    new.reported = [(by, at)].into();
    let said = |n: &u64| digests.contains_key(n);
    new.confirmed = confirmed.filter(said).into_iter().collect();
    let _new = new.note_agreed(agreed);
    if founding != state.founding_id.as_deref() {
        return Err(UNKNOWN_GROUP);
    }
    let left = state.apps.earlier_groups.get(&app_id);
    match state.apps.differences.get(&group) {
        Some(held) if held.app != app_id => return Err(NO_DIFFERENCE_REPORTED),
        None if runs_on != group && !left.is_some_and(|l| l.contains(&group)) => {
            return Err(UNKNOWN_GROUP);
        }
        _ => {}
    }
    let record = state.apps.differences.entry(group).or_default();
    record.app = app_id;
    record.add(new);
    if more {
        (record.full, record.from) = (true, Some(0));
        let _earlier = record.full_by.insert(by, at);
    }
    Ok(Value::Null)
}

/// Note that `nodes` of `group` had one state at `index`.
pub(super) fn note_agreement(
    state: &mut SystemState,
    group: u64,
    index: u64,
    nodes: &BTreeSet<u64>,
) -> Result<Value, Rejection> {
    if let Some(record) = state.apps.differences.get_mut(&group) {
        let _new = record.agree(nodes, index);
    }
    Ok(Value::Null)
}

/// The operator's decision on one sighting, or with no `right` on a whole record. `brought`: the
/// record as the node that found it has it, where root has none of a group the app left.
pub(super) fn decide(
    state: &mut SystemState,
    (app_id, group): (&str, u64),
    index: Option<u64>,
    seen: &str,
    right: Option<&str>,
    brought: Option<DifferenceRecord>,
    at: u64,
) -> Result<Value, Rejection> {
    let app = state.apps.records.get(app_id).ok_or(NO_SUCH_APP)?;
    let present = app.group == group;
    let replicas: BTreeSet<u64> = app.replicas.iter().copied().collect();
    let runs_there = |a: &AppRecord| a.group == group;
    let brought = brought.filter(|r| {
        right.is_none() && r.is_bounded() && !state.apps.records.values().any(runs_there)
    });
    // Only what the operator signed for counts of it.
    let brought = brought.map(|r| DifferenceRecord {
        settled: BTreeMap::new(),
        decided_at: None,
        ..r
    });
    let held = state.apps.differences.get(&group).cloned().or(brought);
    let held = held.filter(|r| r.app == app_id && r.is_open());
    let mut record = held.ok_or(DIFFERENCE_CHANGED)?;
    let earlier = state.apps.differences.values().filter(|r| r.app == app_id);
    let last = earlier.filter_map(|r| r.decided_at).max();
    let logged = state.apps.differences.get(&group);
    let reported = logged.and_then(|r| {
        let of = r.open.iter().flat_map(|s| s.reported.values());
        of.chain(r.full_by.values()).max().copied()
    });
    if let Some(right) = right {
        let signed = |s: &Sighting| Some(s.index) == index && s.seen(app_id, group) == seen;
        let found = record.open.iter().position(signed);
        let found = found.ok_or(DIFFERENCE_CHANGED)?;
        let side = record.open[found].sides.get(right);
        let side = side.ok_or(DIFFERENCE_CHANGED)?.clone();
        if present && side.is_disjoint(&replicas) {
            return Err(RIGHT_SIDE_LEFT);
        }
        let sighting = record.open.remove(found);
        // Nobody confirmed that there is such an index: it closes, and says nothing of a node.
        let confirmed = !sighting.confirmed.is_empty();
        for node in sighting.nodes().filter(|n| confirmed && !side.contains(n)) {
            let gone = present && !replicas.contains(&node);
            let left = gone.then_some(sighting.index);
            let agreed = left.or_else(|| sighting.agreed.get(&node).copied());
            record.settle(node, sighting.index, agreed);
        }
        // One found wrong before and right now differs anew from here on.
        for node in side {
            if let Some(settled) = record.settled.get_mut(&node) {
                settled.again_after = Some(settled.index);
            }
        }
    } else {
        if index.is_some() || record.seen(group) != seen {
            return Err(DIFFERENCE_CHANGED);
        }
        if present && !record.only_full() {
            return Err(STILL_IN_GROUP);
        }
        for sighting in std::mem::take(&mut record.open) {
            let lowest = record.from.unwrap_or(sighting.index);
            record.from = Some(lowest.min(sighting.index));
            for node in sighting.nodes().filter(|_| !sighting.confirmed.is_empty()) {
                let agreed = sighting.agreed.get(&node).copied();
                record.settle(node, sighting.index, agreed);
            }
        }
        record.full = false;
        record.full_by.clear();
    }
    let after = last.map_or(0, |last| last.saturating_add(1));
    record.decided_at = Some(at.max(after).max(reported.unwrap_or(0)));
    let _open = state.apps.differences.insert(group, record);
    Ok(Value::Null)
}

impl SystemState {
    /// Note that `app_id` ran on `group` before: a node may still report a difference in it.
    pub(super) fn note_left_group(&mut self, app_id: &str, group: u64) {
        let ran_on = self.apps.records.get(app_id).map(|a| a.group);
        if ran_on.is_none_or(|now| now == group)
            || !self.cluster_brings(cluster_version::Feature::ProvenHistory)
        {
            return;
        }
        let left = self.apps.earlier_groups.entry(app_id.to_owned());
        let left = left.or_default();
        let _new = left.insert(group);
        while left.len() > MAX_EARLIER_GROUPS {
            let _oldest = left.pop_first();
        }
    }

    /// Bring the differences of `app_id` to its record, which a tenant's mirror changed: they go
    /// with the app, and a node decided wrong that left counts again.
    pub(super) fn follow_replicas(&mut self, app_id: &str) {
        let Some(app) = self.apps.records.get(app_id) else {
            self.apps.differences.retain(|_, r| r.app != app_id);
            let _left = self.apps.earlier_groups.remove(app_id);
            return;
        };
        let (group, replicas) = (app.group, app.replicas.clone());
        let Some(held) = self.apps.differences.get(&group) else {
            return;
        };
        let mut record = held.clone();
        let gone = |n: &u64| !replicas.contains(n);
        for (_, settled) in record.settled.iter_mut().filter(|(n, _)| gone(n)) {
            settled.again_after = Some(settled.index);
        }
        for sighting in &mut record.open {
            let index = sighting.index;
            let left: Vec<_> = sighting.nodes().filter(gone).map(|n| (n, index)).collect();
            let _new = sighting.note_agreed(left);
        }
        if record != *held {
            let _earlier = self.apps.differences.insert(group, record);
        }
    }
}
