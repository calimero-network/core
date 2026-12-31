//! A tenant or session group outlives the node that founds it, and its voters stay where it was
//! founded until root has it as formed.

use std::sync::Arc;

use super::*;
use calimero_control_plane::system::SystemCmd;
use calimero_node::node::Node;
use calimero_node::testing;
use harness::poll::{until, EVENTUALLY};

fn running(c: &Cluster) -> Vec<Arc<Node>> {
    let nodes = c.nodes.iter().flatten();
    nodes.map(|r| Arc::clone(&r.node)).collect()
}

/// `node`'s copy of tenant or session group `group`.
fn copy(node: &Node, group: u64) -> Option<calimero_log::Status> {
    let sessions = Node::session_group_ids();
    if let Some(k) = sessions.iter().position(|g| *g == group) {
        return node.session_status(k as u32);
    }
    let of = |s: &calimero_control_plane::system::SystemState| {
        let mut orgs = s.tenant_groups.iter();
        orgs.find(|(_, g)| **g == group).map(|(o, _)| o.clone())
    };
    node.tenant_status(&node.sys(of)?)
}

fn formed(c: &Cluster, group: u64) -> bool {
    let nodes = running(c);
    nodes
        .iter()
        .any(|n| n.sys(|s| s.formed_groups.contains(&group)))
}

/// The voters `group` has where a node leads it.
fn led_with(c: &Cluster, group: u64) -> Option<Vec<u64>> {
    let copies = running(c).into_iter().filter_map(|n| copy(&n, group));
    let mut leads = copies.filter(|s| s.is_leader && s.applied >= 1);
    leads.next().map(|s| s.voters)
}

fn hold(c: &Cluster, groups: &[u64], hold: bool) {
    for url in &c.urls {
        for group in groups {
            testing::hold_raft(url, *group, hold);
        }
    }
}

/// Stop the founder of one of `groups`, held until now, before another node has it from the
/// founder. The voters left lead it, and the founder can be removed.
async fn outlives_its_founder(c: &mut Cluster, groups: &[u64]) {
    let mut founded = None;
    until(EVENTUALLY, "a group is founded", || {
        founded = running(c).iter().find_map(|n| {
            let first = |g: &u64| n.sys(|s| s.founding.get(g)?.first().copied());
            let has = |g: &u64| copy(n, *g).is_some_and(|s| !s.voters.is_empty());
            let me = n.config.node_id;
            let mine = groups.iter().find(|g| first(g) == Some(me) && has(g));
            mine.map(|g| (*g, me))
        });
        founded.is_some()
    })
    .await;
    let (group, founder) = founded.unwrap();
    // Time enough for the founder to record on root what it would.
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.stop(founder as usize - 1).await;
    hold(c, groups, false);
    until(
        EVENTUALLY_DEADLINE,
        "the voters left lead every group",
        || {
            let mut all = groups.iter();
            all.all(|g| led_with(c, *g).is_some() && formed(c, *g))
        },
    )
    .await;
    let leader = system_leader(c).await as u64 + 1;
    removal::remove(c, leader, founder).await.unwrap();
    removal::goes_on_without(c, founder).await;
    let voters = led_with(c, group).unwrap();
    assert!(!voters.contains(&founder), "{voters:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organizations_group_outlives_its_founder() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it stops a voter of the group by index.
    let mut c = Cluster::start_dense(3).await;
    let group = running(&c)[0].sys(|s| s.next_tenant_group.max(1 << 32));
    // Through a node that stays: the founder is the one at `group % 3`.
    let (alice, mut passkey) = signed_up(&c, (group as usize + 1) % 3, "alice").await;
    let groups = [group];
    hold(&c, &groups, true);
    let orgs = alice.orgs();
    let making = orgs.create("Acme", None, None);
    let (made, ()) = tokio::join!(making, outlives_its_founder(&mut c, &groups));
    let org = made.unwrap().org_id;
    let renamed = orgs.rename(&org, "Acme Two", Some(&mut passkey));
    let _renamed = renamed.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_group_outlives_its_founder() {
    let groups = Node::session_group_ids();
    // Dense, as above.
    let mut c = Cluster::start_unled_with(3, |cfg| {
        for group in &groups {
            testing::hold_raft(&cfg.public_url, *group, true);
        }
    })
    .await;
    outlives_its_founder(&mut c, &groups).await;
    let up = running(&c)[0].config.node_id;
    let _alice = signed_up(&c, up as usize - 1, "alice").await;
}

/// Any founding voter may found a group again until root has it as formed, on the voters root
/// recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_keeps_its_founding_voters_until_root_has_it_as_formed() {
    // Dense, as above: the fourth node is there to take a vote.
    let c =
        Cluster::start_dense_with(4, |cfg| testing::hold_formed_marks(&cfg.cluster, true)).await;
    let nodes = running(&c);
    let group = Node::session_group_ids()[0];
    let mut lead = None;
    until(EVENTUALLY_DEADLINE, "every node is in the group", || {
        lead = nodes.iter().find_map(|n| {
            let st = copy(n, group).filter(|s| s.is_leader && s.learners.len() == 1)?;
            Some((Arc::clone(n), st.voters))
        });
        lead.is_some()
    })
    .await;
    let (leader, founded) = lead.unwrap();
    let id = *(founded.iter().find(|v| **v != leader.config.node_id)).unwrap();
    let proof = removal::proof(&c, id);
    let drained = leader
        .sys_write(&SystemCmd::DrainNode {
            id,
            before_moves: false,
            proof,
        })
        .await;
    let _drained = drained.unwrap();
    for _pass in 0..3 {
        leader.reconcile().await;
    }
    assert!(!formed(&c, group));
    assert_eq!(led_with(&c, group), Some(founded));
    testing::hold_formed_marks(&c.name, false);
    until(
        EVENTUALLY_DEADLINE,
        "the drained node votes no more",
        || formed(&c, group) && led_with(&c, group).is_some_and(|v| !v.contains(&id)),
    )
    .await;
}
