//! Which nodes hold a new app's replicas (`Node::place`).
//!
//! Replicas span as many zones as the eligible nodes are in, then fill up by
//! load: an app on nodes of three zones survives losing any one zone, which
//! the least-loaded nodes alone do not promise. A node's zone is the one
//! `POST /ops/nodes` registered for it; nodes registered without one (every
//! node from `--peers`) share a single unknown zone, since nothing says they
//! are apart: a node in a named zone is preferred over a second zoneless one.
//! A cluster with no zones at all is therefore placed by load alone, as before.
//!
//! Within that, a new app prefers its organization's tenant group voters: the
//! organization is held by its voters and its apps' replicas (`Node::meant_to_hold`),
//! so an app on the voters adds no holder, where one placed by load alone made up to
//! six ([organizations on their replicas](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
//! A voter is skipped only for a zone it would leave uncovered or when it may not
//! hold the app (an unapproved release, a runtime too old, draining).

use std::collections::{BTreeMap, BTreeSet};

use calimero_log::NodeId;

use crate::system::SystemState;

/// A node placement may choose: its id, its zone (empty: unknown), how
/// many apps it holds a replica of, and whether it is preferred (one of the
/// app's organization's tenant voters), which [`choose`] weighs before load.
#[derive(Clone, Debug)]
pub struct Candidate<'a> {
    pub id: NodeId,
    pub zone: &'a str,
    pub load: usize,
    pub preferred: bool,
}

/// Picks `count` replicas among `allowed` (the registered nodes on a release
/// the app's owner approved), from the zones and loads `state` records,
/// `prefer` (the app's organization's tenant voters) before the rest. A node
/// being drained for its removal (`Fleet::draining_nodes`) is never picked.
#[must_use]
pub fn replicas(
    state: &SystemState,
    allowed: &[NodeId],
    prefer: &[NodeId],
    count: usize,
) -> Vec<NodeId> {
    let candidates: Vec<Candidate<'_>> = allowed
        .iter()
        .filter(|id| !state.fleet.draining_nodes.contains(id))
        .filter_map(|id| {
            Some(Candidate {
                id: *id,
                zone: &state.replica_node(id)?.zone,
                load: state
                    .apps
                    .records
                    .values()
                    .filter(|a| a.replicas.contains(id))
                    .count(),
                preferred: prefer.contains(id),
            })
        })
        .collect();
    choose(&candidates, count)
}

/// Picks `count` of `candidates` (all of them when fewer), sorted by id.
///
/// Taken preferred first, then least loaded (ties by lower id), skipping a node
/// whose zone an earlier pick already covers while a candidate of an uncovered
/// zone is left; once every zone is covered the rest fill the same way. So the
/// picks cover `min(count, zones)` zones, and within that the preferred nodes,
/// then the least-loaded.
#[must_use]
pub fn choose(candidates: &[Candidate<'_>], count: usize) -> Vec<NodeId> {
    let mut by_load: Vec<&Candidate<'_>> = candidates.iter().collect();
    by_load.sort_unstable_by_key(|c| (!c.preferred, c.load, c.id));
    let mut covered: BTreeSet<&str> = BTreeSet::new();
    let mut picked: Vec<NodeId> = Vec::with_capacity(count);
    // First a node of each zone, least loaded first; then the rest by load.
    for c in &by_load {
        if picked.len() == count {
            break;
        }
        if covered.insert(c.zone) {
            picked.push(c.id);
        }
    }
    for c in &by_load {
        if picked.len() == count {
            break;
        }
        if !picked.contains(&c.id) {
            picked.push(c.id);
        }
    }
    picked.sort_unstable();
    picked
}

/// How many voters a tenant or session group is placed on, as an app's replicas and the
/// system group are: three survive one lost voter.
pub const FAMILY_VOTERS: usize = 3;

/// The voters a tenant or session group `group` is placed on, besides `keeping` (the voters it
/// keeps, none for a new group): `count` of `members` (the system group's members, which host
/// every such group) that are registered replica nodes, not draining and not kept already.
///
/// Zones first, as [`choose`] places an app (a zone a kept voter covers counts as covered),
/// then the fewest groups voted in (`load`, each node's count of tenant and session groups it
/// votes in), ties by lower id. For a new group the picks are rotated by `group`
/// ([`order_for_leader`]), so the first, which founds the group and so first leads it,
/// round-robins across the fleet
/// ([placement design](https://github.com/calimero-network/core/blob/master/docs/design/system-group-placement.md)).
#[must_use]
pub fn family_voters(
    state: &SystemState,
    members: &[NodeId],
    keeping: &[NodeId],
    load: &BTreeMap<NodeId, usize>,
    count: usize,
    group: u64,
) -> Vec<NodeId> {
    let eligible =
        |id: &NodeId| state.replica_node(id).is_some() && !state.fleet.draining_nodes.contains(id);
    let zone = |id: &NodeId| state.replica_node(id).map_or("", |n| n.zone.as_str());
    let covered: BTreeSet<&str> = keeping.iter().map(zone).collect();
    let candidates: Vec<Candidate<'_>> = members
        .iter()
        .filter(|id| eligible(id) && !keeping.contains(id))
        .map(|id| Candidate {
            id: *id,
            zone: zone(id),
            load: load.get(id).copied().unwrap_or(0),
            preferred: false,
        })
        .collect();
    // Zones the kept voters do not cover come first; within them and then the rest, `choose`.
    let (fresh, seen): (Vec<Candidate<'_>>, Vec<Candidate<'_>>) = candidates
        .into_iter()
        .partition(|c| !covered.contains(c.zone));
    let mut picked = choose(&fresh, count);
    if picked.len() < count {
        let rest = choose(&seen, count - picked.len());
        picked.extend(rest);
    }
    if keeping.is_empty() {
        order_for_leader(&mut picked, group);
    } else {
        picked.sort_unstable();
    }
    picked
}

/// Orders an app's replica set so the first entry — the replica that
/// initialises the group and so becomes its first leader
/// ([the write path](https://calimero-network.github.io/core/protocol/write-path/))
/// — is round-robin across the set by `index`, instead of always the lowest id.
/// `index` is the count of apps already created when the leader places this one,
/// so index 0 keeps the lowest id first — the first app a cluster creates still
/// leads on the same node as before — and each later app moves one node along.
/// The set is unchanged (its zones and load are [`choose`]'s); only the order
/// rotates. The leader runs this before it records the set in the `CreateApp`
/// entry, so every node applies the same order and apply does not recompute it —
/// no node disagrees across a mixed-version rollout. Spreading the initial
/// leadership is all core does: it hands a caught-up node no leadership later
/// (`calimero_log::Group::transfer_leader` is not implemented), so evening out leadership after
/// failovers, or as the fleet grows, is the cluster manager's.
pub fn order_for_leader(replicas: &mut [NodeId], index: u64) {
    if replicas.is_empty() {
        return;
    }
    replicas.sort_unstable();
    let first = (index % replicas.len() as u64) as usize;
    replicas.rotate_left(first);
}

#[cfg(test)]
mod tests {
    use super::order_for_leader;

    #[test]
    fn the_leader_slot_round_robins_by_index() {
        // Whatever order the set arrives in, it is sorted, then the first slot
        // rotates by index: index 0 keeps the lowest id leading (so the first
        // app a cluster makes is unchanged), and later apps move one along.
        let first = |i| {
            let mut v = vec![3_u64, 1, 2];
            order_for_leader(&mut v, i);
            v[0]
        };
        assert_eq!((first(0), first(1), first(2), first(3)), (1, 2, 3, 1));
    }

    #[test]
    fn ordering_keeps_the_set_and_handles_small_sets() {
        // The rotation never drops, repeats or adds a replica.
        let mut v = vec![5_u64, 9, 7];
        order_for_leader(&mut v, 4); // sorted [5,7,9], 4 % 3 == 1 -> [7,9,5]
        assert_eq!(v, vec![7, 9, 5]);
        let mut sorted = v.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, vec![5, 7, 9]);
        // One replica, or none, is left as it is (no leadership to spread).
        let mut one = vec![42_u64];
        order_for_leader(&mut one, 7);
        assert_eq!(one, vec![42]);
        let mut none: Vec<u64> = vec![];
        order_for_leader(&mut none, 7);
        assert!(none.is_empty());
    }
}

#[cfg(test)]
mod family_tests {
    use std::collections::BTreeMap;

    use super::family_voters;
    use crate::system::SystemState;
    use crate::types::{NodeRecord, NodeRole};

    /// A state with these nodes: (id, zone, role).
    fn state(nodes: &[(u64, &str, NodeRole)]) -> SystemState {
        let mut s = SystemState::default();
        for &(id, zone, role) in nodes {
            let _prev = s.fleet.nodes.insert(
                id,
                NodeRecord {
                    id,
                    addr: format!("http://n{id}"),
                    zone: zone.into(),
                    role,
                    pool: String::new(),
                    slots: 0,
                },
            );
        }
        s
    }

    const R: NodeRole = NodeRole::Replica;

    #[test]
    fn a_new_group_spreads_over_zones_then_the_least_loaded() {
        let s = state(&[
            (1, "a", R),
            (2, "a", R),
            (3, "b", R),
            (4, "c", R),
            (5, "c", R),
        ]);
        let load = BTreeMap::from([(1, 0), (2, 0), (3, 5), (4, 1), (5, 0)]);
        let mut picked = family_voters(&s, &[1, 2, 3, 4, 5], &[], &load, 3, 0);
        picked.sort_unstable();
        // One of each zone, the least loaded in each: 1 (a), 3 (b), 5 (c).
        assert_eq!(picked, vec![1, 3, 5]);
    }

    #[test]
    fn job_draining_and_non_member_nodes_are_never_picked() {
        let mut s = state(&[
            (1, "", R),
            (2, "", NodeRole::Job),
            (3, "", R),
            (4, "", R),
            (5, "", R),
        ]);
        let _new = s.fleet.draining_nodes.insert(3);
        let mut picked = family_voters(&s, &[1, 2, 3, 4], &[], &BTreeMap::new(), 3, 0);
        picked.sort_unstable();
        // 2 is a job node, 3 drains, 5 is no member of the system group.
        assert_eq!(picked, vec![1, 4]);
    }

    #[test]
    fn the_founder_round_robins_by_group() {
        let s = state(&[(1, "", R), (2, "", R), (3, "", R)]);
        let first = |g| family_voters(&s, &[1, 2, 3], &[], &BTreeMap::new(), 3, g)[0];
        assert_eq!((first(0), first(1), first(2), first(3)), (1, 2, 3, 1));
    }

    #[test]
    fn a_replacement_goes_to_a_zone_the_kept_voters_do_not_cover() {
        let s = state(&[
            (1, "a", R),
            (2, "b", R),
            (3, "a", R),
            (4, "c", R),
            (5, "b", R),
        ]);
        // Keeping 1 (a) and 2 (b): the third voter is 4, the only node of zone c, although
        // 3 and 5 carry less load.
        let load = BTreeMap::from([(3, 0), (4, 9), (5, 0)]);
        let picked = family_voters(&s, &[1, 2, 3, 4, 5], &[1, 2], &load, 1, 7);
        assert_eq!(picked, vec![4]);
    }
}

#[cfg(test)]
mod set_tests {
    use super::{choose, replicas, Candidate};
    use crate::system::SystemState;
    use crate::types::{NodeRecord, NodeRole};

    fn nodes<'a>(spec: &[(u64, &'a str, usize)]) -> Vec<Candidate<'a>> {
        spec.iter()
            .map(|&(id, zone, load)| Candidate {
                id,
                zone,
                load,
                preferred: false,
            })
            .collect()
    }

    #[test]
    fn one_replica_per_zone_before_a_second_in_any() {
        let n = nodes(&[(1, "a", 0), (2, "a", 0), (3, "b", 5), (4, "c", 9)]);
        assert_eq!(choose(&n, 3), vec![1, 3, 4]);
    }

    #[test]
    fn preferred_nodes_come_before_load_but_never_before_a_zone() {
        // The organization's voters (2, 4, 5) win over less-loaded nodes...
        let mut n = nodes(&[(1, "", 0), (2, "", 3), (3, "", 0), (4, "", 3), (5, "", 3)]);
        for c in &mut n {
            c.preferred = [2, 4, 5].contains(&c.id);
        }
        assert_eq!(choose(&n, 3), vec![2, 4, 5]);
        // ...but voters 1 and 2 share zone a: zone b's node is still taken, and of zone a a voter.
        let mut n = nodes(&[(1, "a", 5), (2, "a", 5), (3, "a", 0), (4, "b", 0)]);
        for c in &mut n {
            c.preferred = [1, 2].contains(&c.id);
        }
        assert_eq!(choose(&n, 3), vec![1, 2, 4]);
    }

    #[test]
    fn the_least_loaded_node_of_a_zone_is_taken() {
        let n = nodes(&[(1, "a", 2), (2, "a", 1), (3, "b", 0), (4, "c", 0)]);
        assert_eq!(choose(&n, 3), vec![2, 3, 4]);
    }

    #[test]
    fn with_fewer_zones_than_replicas_the_rest_fill_by_load() {
        let n = nodes(&[(1, "a", 3), (2, "a", 0), (3, "a", 1), (4, "b", 7)]);
        assert_eq!(choose(&n, 3), vec![2, 3, 4]);
    }

    #[test]
    fn with_more_zones_than_replicas_the_least_loaded_zones_win() {
        let n = nodes(&[(1, "a", 4), (2, "b", 1), (3, "c", 2), (4, "d", 1)]);
        assert_eq!(choose(&n, 3), vec![2, 3, 4]);
    }

    #[test]
    fn zoneless_nodes_share_one_unknown_zone() {
        // Two zoneless nodes and two of zone a: one of each, then by load.
        let n = nodes(&[(1, "", 0), (2, "", 0), (3, "a", 1), (4, "a", 2)]);
        assert_eq!(choose(&n, 3), vec![1, 2, 3]);
        let n = nodes(&[(1, "", 0), (2, "", 0), (3, "a", 1), (4, "b", 2)]);
        assert_eq!(choose(&n, 3), vec![1, 3, 4]);
    }

    #[test]
    fn without_zones_placement_is_by_load_then_id() {
        let n = nodes(&[(1, "", 2), (2, "", 0), (3, "", 1), (4, "", 0)]);
        assert_eq!(choose(&n, 3), vec![2, 3, 4]);
        let n = nodes(&[(4, "", 0), (3, "", 0), (2, "", 0), (1, "", 0)]);
        assert_eq!(choose(&n, 3), vec![1, 2, 3]);
    }

    #[test]
    fn fewer_candidates_than_replicas_takes_them_all() {
        let n = nodes(&[(5, "a", 0), (2, "b", 0)]);
        assert_eq!(choose(&n, 3), vec![2, 5]);
        assert!(choose(&[], 3).is_empty());
    }

    /// Placement never picks a job node as an app replica: a job node holds no K_c and no Raft log.
    #[test]
    fn a_job_node_is_never_placed() {
        let mut state = SystemState::default();
        for (id, role) in [
            (1, NodeRole::Replica),
            (2, NodeRole::Job),
            (3, NodeRole::Replica),
        ] {
            let _prev = state.fleet.nodes.insert(
                id,
                NodeRecord {
                    id,
                    addr: String::new(),
                    zone: String::new(),
                    role,
                    pool: String::new(),
                    slots: 0,
                },
            );
        }
        assert_eq!(replicas(&state, &[1, 2, 3], &[], 3), vec![1, 3]);
        // Nor a node being drained for its removal.
        let _new = state.fleet.draining_nodes.insert(3);
        assert_eq!(replicas(&state, &[1, 2, 3], &[], 3), vec![1]);
    }
}
