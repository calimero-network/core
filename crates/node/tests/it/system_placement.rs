//! Tenant and session groups placed beyond the system voters, once the cluster version brings
//! `PlacedSystemGroups`: each new group votes on nodes chosen across the fleet, keeps them, and
//! a node is drained of its votes before it is removed
//! ([placement design](https://github.com/calimero-network/core/blob/master/docs/design/system-group-placement.md)).

use std::collections::BTreeSet;

use calimero_client::Client;
use calimero_node::system::cluster_version::Feature;
use serde_json::json;

use crate::harness;

use harness::{signed_up, Cluster};

/// Organizations made in each test: enough that, placed by load, their groups reach every node.
const ORGS: usize = 6;

/// Wait until the logged cluster version brings placement on every node.
async fn placement_on(c: &Cluster) {
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the cluster version brings placed system groups",
        || {
            c.nodes
                .iter()
                .flatten()
                .all(|r| r.node.sys(|s| s.cluster_brings(Feature::PlacedSystemGroups)))
        },
    )
    .await;
}

/// The voters of `org`'s tenant group once its group has three, as the first running node sees
/// them.
async fn voters_of(c: &Cluster, org: &str) -> Vec<u64> {
    harness::poll::found(
        harness::poll::EVENTUALLY,
        "the organization's group has its three voters",
        || {
            c.nodes
                .iter()
                .flatten()
                .find_map(|r| r.node.tenant_voters(org))
                .filter(|v| v.len() == 3)
        },
    )
    .await
}

/// `ORGS` organizations made by `owner`, with their ids.
async fn orgs(owner: &Client) -> Vec<String> {
    let mut made = Vec::new();
    for i in 0..ORGS {
        let org = owner
            .orgs()
            .create(&format!("Org {i}"), None, None)
            .await
            .unwrap();
        made.push(org.org_id);
    }
    made
}

/// The system group's voters, as the first running node sees them.
fn system_voters(c: &Cluster) -> BTreeSet<u64> {
    c.nodes
        .iter()
        .flatten()
        .next()
        .unwrap()
        .node
        .system
        .status()
        .voters
        .into_iter()
        .collect()
}

/// On a 5-node cluster, new organizations' groups vote on three nodes each, chosen across the
/// fleet rather than the three system voters, and the session groups do too. An organization's
/// write made through a node that votes in none of its group commits, and every node reads it.
/// Before, every tenant and session group voted on the system voters.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn new_groups_vote_on_nodes_across_the_fleet() {
    let c = Cluster::start(5).await;
    placement_on(&c).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let made = orgs(&alice).await;
    let system = system_voters(&c);
    let mut voting: BTreeSet<u64> = BTreeSet::new();
    for org in &made {
        voting.extend(voters_of(&c, org).await);
    }
    assert!(
        !voting.is_subset(&system),
        "every organization's group votes on the system voters {system:?} only ({voting:?})"
    );
    assert_eq!(voting.len(), 5, "some node votes in no group: {voting:?}");

    // A write through a node outside the group's voters, read back through every node.
    let org = &made[0];
    let voters = voters_of(&c, org).await;
    let outside = (0..5).find(|i| !voters.contains(&(*i as u64 + 1))).unwrap();
    let at = c.client(outside);
    let _s = at.sign_in(&mut pk).await.unwrap();
    let _ok = at
        .orgs()
        .metadata(org, json!({ "placed": true }))
        .await
        .unwrap();
    for i in 0..5 {
        let reader = c.client(i);
        let _s = reader.sign_in(&mut pk).await.unwrap();
        let got = harness::wire(reader.orgs().get(org, None, None, None).await.unwrap());
        assert_eq!(got["metadata"], json!({ "placed": true }), "node {}: {got}", i + 1);
    }
}

/// Removing a node that votes in organizations' groups answers `503` naming them and drains it:
/// each group's leader moves its vote to another node, and the same signed removal then goes
/// ahead. No group ever has fewer than three voters, and every organization keeps taking writes.
/// Without the drain, removing it would leave those groups one voter short (or, removing nodes in
/// turn, without a quorum).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_is_drained_of_its_votes_before_it_is_removed() {
    let c = Cluster::start(5).await;
    placement_on(&c).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let made = orgs(&alice).await;
    let system = system_voters(&c);
    // A node that is no system voter (so only placed groups hold it), voting in some group.
    let mut gone = None;
    for org in &made {
        if let Some(v) = voters_of(&c, org)
            .await
            .into_iter()
            .find(|v| !system.contains(v))
        {
            gone = Some(v);
            break;
        }
    }
    let gone = gone.expect("some group votes on a node beyond the system voters");
    let sys_leader = (0..5)
        .find(|i| {
            c.nodes[*i]
                .as_ref()
                .is_some_and(|r| r.node.system.status().is_leader)
        })
        .unwrap();
    let ops = c.client(sys_leader);
    ops.use_api_key("ops-secret").await;

    let first = ops
        .ops()
        .remove_node(&gone.to_string(), Some(&harness::operator_sign))
        .await
        .unwrap_err();
    assert_eq!(first.code(), Some("UNAVAILABLE"), "{first}");
    assert!(first.to_string().contains("draining"), "{first}");

    // Each group's leader moves its vote on its next reconcile; the drain takes a few.
    harness::poll::eventually(
        std::time::Duration::from_secs(60),
        "the drained node is removed",
        || async {
            ops.ops()
                .remove_node(&gone.to_string(), Some(&harness::operator_sign))
                .await
                .map(drop)
                .map_err(|e| e.to_string())
        },
    )
    .await;
    for org in &made {
        let voters = voters_of(&c, org).await;
        assert!(!voters.contains(&gone), "{org} still votes on {gone}: {voters:?}");
        let _ok = alice
            .orgs()
            .metadata(org, json!({ "after": gone }))
            .await
            .unwrap();
    }
}

/// Below the cluster version that brings placement (a node advertises rc.39), new
/// organizations' groups are founded on, and keep, the system voters, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn below_the_feature_groups_stay_on_the_system_voters() {
    let c = Cluster::start_with(5, |cfg| {
        if cfg.node_id == 5 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.39"));
        }
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let made = orgs(&alice).await;
    assert!(c
        .nodes
        .iter()
        .flatten()
        .all(|r| !r.node.sys(|s| s.cluster_brings(Feature::PlacedSystemGroups))));
    let system: Vec<u64> = system_voters(&c).into_iter().collect();
    for org in &made {
        assert_eq!(voters_of(&c, org).await, system, "{org}");
    }
}
