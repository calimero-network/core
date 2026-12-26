//! The system group's membership: which learners the system leader makes
//! voters ([`crate::node::Node`]'s `promote_learners`, from `reconcile`), and which app
//! groups a node keeps whatever their record says.

use std::collections::BTreeSet;

use calimero_log::{NodeId, Status};

/// The system group's voters the leader grows to on its own, from learners.
/// 3 tolerate one failure; 5 (two) would be an operator's choice, not automatic.
pub const SYSTEM_VOTERS: usize = 3;

/// How far behind the system leader's log a learner may be and still be
/// promoted to a system voter, in entries. While the membership change is
/// joint, a write needs a majority of the new voters too, so a promoted
/// learner far behind would hold every system write (sign-ins, access
/// checks' read index) until it caught up. The system log is low-rate
/// (directory changes, sessions, keys): a learner that is replicating keeps
/// within one heartbeat's batch, a handful of entries; 16 allows a burst
/// in flight without promoting one that is still installing a snapshot.
pub const PROMOTE_MAX_LAG: u64 = 16;

/// Whether a learner that holds the log up to `matched` (`None`: it has not answered this leader)
/// may vote: it holds the membership entry at `members`, and lags `last` by [`PROMOTE_MAX_LAG`] at
/// most.
#[must_use]
pub fn caught_up(matched: Option<u64>, members: Option<u64>, last: u64) -> bool {
    matched.is_some_and(|m| Some(m) >= members && last.saturating_sub(m) <= PROMOTE_MAX_LAG)
}

/// Whether node `me` may hold the only copy of an app group: it leads it as a voter, or is its
/// one voter, which holds before it leads again after a restart.
#[must_use]
pub fn may_be_the_only_copy(group: &Status, me: NodeId) -> bool {
    group.voters.contains(&me) && (group.is_leader || group.voters.len() == 1)
}

/// The voter set to grow `voters` to from caught-up `candidates` (id, zone):
/// exactly [`SYSTEM_VOTERS`], or `None` when there are already as many, or
/// too few candidates to get there (never 2). Prefers a candidate in a zone
/// no voter (nor one already picked) is in, then one with no zone, then the
/// rest; lower ids first within each.
#[must_use]
pub fn grow_voters(
    voters: &[NodeId],
    voter_zones: &[String],
    candidates: &[(NodeId, String)],
) -> Option<BTreeSet<NodeId>> {
    let need = SYSTEM_VOTERS.checked_sub(voters.len()).filter(|n| *n > 0)?;
    let mut pool: Vec<(NodeId, String)> = candidates
        .iter()
        .filter(|(id, _)| !voters.contains(id))
        .cloned()
        .collect();
    if pool.len() < need {
        return None;
    }
    pool.sort_unstable();
    let mut zones: BTreeSet<String> = voter_zones
        .iter()
        .filter(|z| !z.is_empty())
        .cloned()
        .collect();
    let mut grown: BTreeSet<NodeId> = voters.iter().copied().collect();
    for _ in 0..need {
        let rank = |z: &String| {
            if z.is_empty() {
                1
            } else if zones.contains(z) {
                2
            } else {
                0
            }
        };
        let (at, _) = pool
            .iter()
            .enumerate()
            .min_by_key(|(_, (id, z))| (rank(z), *id))?;
        let (id, zone) = pool.remove(at);
        let _new = grown.insert(id);
        if !zone.is_empty() {
            let _new = zones.insert(zone);
        }
    }
    Some(grown)
}

/// The members of the system group (`members`) whose removal is not finished: struck from the fleet
/// (`removed`) and in the group still. Never a member that is only missing from the fleet (a
/// joining node).
#[must_use]
pub fn half_removed(members: &[NodeId], removed: &BTreeSet<NodeId>) -> Vec<NodeId> {
    let struck = members.iter().copied().filter(|id| removed.contains(id));
    struck.collect()
}

/// Whether a majority of `voters` is `answering`.
#[must_use]
pub fn live_majority(voters: &BTreeSet<NodeId>, answering: &BTreeSet<NodeId>) -> bool {
    voters.intersection(answering).count() * 2 > voters.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(list: &[(NodeId, &str)]) -> Vec<(NodeId, String)> {
        list.iter().map(|(i, z)| (*i, (*z).to_owned())).collect()
    }

    #[test]
    fn a_groups_only_voter_and_its_leader_may_hold_the_only_copy() {
        let group = |voters: &[NodeId], is_leader| Status {
            group: 9,
            leader: None,
            is_leader,
            term: 1,
            last_log: None,
            applied: 0,
            voters: voters.to_vec(),
            learners: Vec::new(),
            stopped: None,
            restarts: 0,
            holds_broken: 0,
        };
        assert!(may_be_the_only_copy(&group(&[1], false), 1));
        assert!(may_be_the_only_copy(&group(&[1, 2], true), 1));
        assert!(!may_be_the_only_copy(&group(&[1, 2], false), 1));
        // A leader voted out leads on for a moment.
        assert!(!may_be_the_only_copy(&group(&[2], true), 1));
        assert!(!may_be_the_only_copy(&group(&[2], false), 1));
    }

    #[test]
    fn one_voter_waits_for_two_learners_never_stopping_at_two() {
        let one = [1];
        let zones = ["a".to_owned()];
        assert_eq!(grow_voters(&one, &zones, &c(&[(2, "b")])), None);
        assert_eq!(
            grow_voters(&one, &zones, &c(&[(2, "b"), (3, "c")])),
            Some(BTreeSet::from([1, 2, 3]))
        );
    }

    #[test]
    fn two_voters_take_one_and_three_take_none() {
        let zones = ["a".to_owned(), "b".to_owned()];
        assert_eq!(
            grow_voters(&[1, 2], &zones, &c(&[(3, "c"), (4, "d")])),
            Some(BTreeSet::from([1, 2, 3]))
        );
        let zones = ["a".to_owned(), "b".to_owned(), "c".to_owned()];
        assert_eq!(grow_voters(&[1, 2, 3], &zones, &c(&[(4, "d")])), None);
    }

    #[test]
    fn learners_in_new_zones_come_first() {
        let zones = ["a".to_owned()];
        // 2 shares a's zone, 3 has none, 4 and 5 share one new zone, 6 another.
        let pool = c(&[(2, "a"), (3, ""), (4, "b"), (5, "b"), (6, "c")]);
        assert_eq!(
            grow_voters(&[1], &zones, &pool),
            Some(BTreeSet::from([1, 4, 6]))
        );
        // Without a second new zone: one with no zone before a taken one.
        let pool = c(&[(2, "a"), (3, ""), (4, "b"), (5, "b")]);
        assert_eq!(
            grow_voters(&[1], &zones, &pool),
            Some(BTreeSet::from([1, 3, 4]))
        );
    }

    #[test]
    fn a_learner_counts_once_it_answered_with_the_newest_membership() {
        assert!(!caught_up(None, Some(0), 3));
        assert!(!caught_up(Some(2), Some(3), 3));
        assert!(caught_up(Some(3), Some(3), 3 + PROMOTE_MAX_LAG));
        assert!(!caught_up(Some(3), Some(3), 4 + PROMOTE_MAX_LAG));
    }

    #[test]
    fn only_a_struck_member_is_half_removed() {
        let removed = BTreeSet::from([2, 3, 9]);
        assert_eq!(half_removed(&[1, 2, 3], &removed), [2, 3]);
        // A joining node is a member before it is registered.
        assert_eq!(half_removed(&[1, 4], &removed), [0; 0]);
    }

    #[test]
    fn half_of_the_voters_is_no_live_majority() {
        let voters = BTreeSet::from([1, 2, 3, 4]);
        assert!(live_majority(&voters, &BTreeSet::from([1, 2, 3])));
        assert!(!live_majority(&voters, &BTreeSet::from([1, 2, 7])));
    }
}
