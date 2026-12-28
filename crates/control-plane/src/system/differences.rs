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
    "the app still runs on this group: restore it from a backup first, which puts it into a new group",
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
    /// Whether a replica that heard each report had the state there that it says. `false`: only the
    /// word of those that reported it.
    #[serde(default)]
    pub confirmed: bool,
}

/// A node named wrong, or one of a closed record nobody was right in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    /// The index it was decided at.
    pub index: u64,
    /// From this index on a difference of it is a new one: it left the app, or agreed again there.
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
    /// More were reported than [`MAX_SIGHTINGS`]: only "none was right" closes it.
    #[serde(default)]
    pub full: bool,
    /// The lowest index one was ever reported at, decided or not; 0 when more were than it holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    /// When the operator decided last (Unix ms): later than any decision before, whatever the clock.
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
            confirmed: false,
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

impl Settled {
    fn covers(&self, index: u64) -> bool {
        index <= self.index || self.again_after.is_none_or(|agreed| index < agreed)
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
        self.open.iter().any(|s| s.shows(new)) || new.sides.values().filter(undecided).count() < 2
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
    pub fn add(&mut self, new: Sighting) {
        self.from = Some(self.from.map_or(new.index, |from| from.min(new.index)));
        if self.knows(&new) {
            return;
        }
        if let Some(held) = self.open.iter_mut().find(|s| s.joins(&new)) {
            let nodes: BTreeSet<u64> = held.nodes().chain(new.nodes()).collect();
            if nodes.len() <= MAX_DIFFERING_NODES {
                for (digest, nodes) in new.sides {
                    held.sides.entry(digest).or_default().extend(nodes);
                }
                held.reported.extend(new.reported);
                held.confirmed &= new.confirmed;
                return;
            }
        }
        if self.open.len() < MAX_SIGHTINGS {
            self.open.push(new);
        } else {
            self.full = true;
        }
    }

    /// What the operator signs of the whole record, to say that no replica was right.
    #[must_use]
    pub fn seen(&self, group: u64) -> String {
        let open: Vec<String> = (self.open.iter())
            .map(|s| s.seen(&self.app, group))
            .collect();
        seen(&json!([self.app, group, open, self.full]))
    }

    /// Whether an agreement of `node` at `index` ends what a decision says of it.
    #[must_use]
    pub fn repaired_by(&self, node: u64, index: u64) -> bool {
        let settled = self.settled.get(&node);
        settled.is_some_and(|s| s.again_after.is_none() && index > s.index)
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
    (by, at, confirmed): (u64, u64, bool),
    more: bool,
) -> Result<Value, Rejection> {
    let runs_on = state.apps.records.get(&app_id).ok_or(NO_SUCH_APP)?.group;
    let is_digest =
        |d: &String| hex::decode(d).is_ok_and(|b| b.len() == 32 && hex::encode(b) == *d);
    let named = digests.len() <= MAX_DIFFERING_NODES
        && digests.contains_key(&by)
        && digests.values().all(is_digest);
    let new = Sighting::of(index, version, digests).filter(|_| named);
    let mut new = new.ok_or(NO_DIFFERENCE_REPORTED)?;
    new.reported = [(by, at)].into();
    new.confirmed = confirmed;
    if founding != state.founding_id.as_deref() {
        return Err(UNKNOWN_GROUP);
    }
    let left = state.apps.earlier_groups.get(&app_id);
    match state.apps.differences.get(&group) {
        Some(held) if held.app != app_id => return Err(NO_DIFFERENCE_REPORTED),
        Some(held) if held.holds(&new) && !more => return Ok(Value::Null),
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
    }
    Ok(Value::Null)
}

/// Note that `nodes` of `group`, decided wrong, had the leader's state again at `index`.
pub(super) fn note_agreement(
    state: &mut SystemState,
    group: u64,
    index: u64,
    nodes: &BTreeSet<u64>,
) -> Result<Value, Rejection> {
    if let Some(record) = state.apps.differences.get_mut(&group) {
        for node in nodes {
            if record.repaired_by(*node, index) {
                if let Some(settled) = record.settled.get_mut(node) {
                    settled.again_after = Some(index);
                }
            }
        }
    }
    Ok(Value::Null)
}

/// The operator's decision on one sighting, or with no `right` on a whole record.
pub(super) fn decide(
    state: &mut SystemState,
    (app_id, group): (&str, u64),
    index: Option<u64>,
    seen: &str,
    right: Option<&str>,
    at: u64,
) -> Result<Value, Rejection> {
    let app = state.apps.records.get(app_id).ok_or(NO_SUCH_APP)?;
    let present = app.group == group;
    let replicas: BTreeSet<u64> = app.replicas.iter().copied().collect();
    let held = state.apps.differences.get(&group);
    let held = held.filter(|r| r.app == app_id && r.is_open());
    let record = held.ok_or(DIFFERENCE_CHANGED)?;
    let mut found_right = BTreeSet::new();
    let decided: Vec<(u64, u64)> = if let Some(right) = right {
        let sighting = (record.open.iter())
            .find(|s| Some(s.index) == index && s.seen(app_id, group) == seen)
            .ok_or(DIFFERENCE_CHANGED)?;
        let side = sighting.sides.get(right).ok_or(DIFFERENCE_CHANGED)?;
        if present && side.is_disjoint(&replicas) {
            return Err(RIGHT_SIDE_LEFT);
        }
        found_right.clone_from(side);
        let wrong = sighting.nodes().filter(|n| !side.contains(n));
        wrong.map(|n| (n, sighting.index)).collect()
    } else {
        if index.is_some() || record.seen(group) != seen {
            return Err(DIFFERENCE_CHANGED);
        }
        if present {
            return Err(STILL_IN_GROUP);
        }
        let of = |s: &Sighting| s.nodes().map(|n| (n, s.index)).collect::<Vec<_>>();
        record.open.iter().flat_map(of).collect()
    };
    let record = (state.apps.differences.get_mut(&group)).ok_or(DIFFERENCE_CHANGED)?;
    if right.is_some() {
        record.open.retain(|s| s.seen(app_id, group) != seen);
    } else {
        record.open.clear();
        record.full = false;
    }
    for (node, index) in decided {
        if record.settled.get(&node).is_some_and(|s| s.index >= index) {
            continue;
        }
        let gone = present && !replicas.contains(&node);
        let settled = Settled {
            index,
            again_after: gone.then_some(index),
        };
        let _earlier = record.settled.insert(node, settled);
    }
    // One found wrong before and right now differs anew from here on.
    for node in found_right {
        if let Some(settled) = record.settled.get_mut(&node) {
            let _from = settled.again_after.get_or_insert(settled.index);
        }
    }
    record.decided_at = Some(at.max(record.decided_at.map_or(0, |last| last + 1)));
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
        let left = |r: &DifferenceRecord| -> Vec<u64> {
            let here = |n: &u64| app.replicas.contains(n);
            let left = (r.settled.iter()).filter(|(n, s)| s.again_after.is_none() && !here(n));
            left.map(|(n, _)| *n).collect()
        };
        let held = self.apps.differences.get(&app.group);
        let (group, left) = (app.group, held.map(left).unwrap_or_default());
        if left.is_empty() {
            return;
        }
        if let Some(record) = self.apps.differences.get_mut(&group) {
            for node in left {
                if let Some(settled) = record.settled.get_mut(&node) {
                    settled.again_after = Some(settled.index);
                }
            }
        }
    }
}
