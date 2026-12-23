//! What an operator can do about a node struck from the fleet and in the system group still.

use super::*;
use calimero_control_plane::system::SystemCmd;
use calimero_node::node::Node;
use std::sync::Arc;

fn view(c: &Cluster, when: &str) {
    for r in c.nodes.iter().flatten() {
        let st = r.node.system.status();
        let fleet: Vec<u64> = r.node.sys(|s| s.fleet.nodes.keys().copied().collect());
        eprintln!(
            "VIEW {when}: node {} leads {} | voters {:?} learners {:?} | fleet {fleet:?}",
            r.node.config.node_id, st.is_leader, st.voters, st.learners
        );
    }
}

async fn grown() -> (Cluster, u64, Arc<Node>) {
    let mut c = Cluster::start(3).await;
    let _new = c.join().await;
    let mut leader = 0;
    harness::poll::until(harness::poll::EVENTUALLY, "3 voters and a learner", || {
        c.nodes.iter().flatten().any(|r| {
            let st = r.node.system.status();
            leader = r.node.config.node_id;
            st.is_leader && st.voters.len() == 3 && st.learners.len() == 1
        })
    })
    .await;
    let node = Arc::clone(&c.nodes[leader as usize - 1].as_ref().unwrap().node);
    (c, leader, node)
}

async fn ask(c: &Cluster, leader: u64, id: u64) -> Result<(), String> {
    let ops = ops_at(c, leader as usize - 1).await;
    for _ in 0..300 {
        match ops
            .ops()
            .remove_node(&id.to_string(), Some(&harness::operator_sign))
            .await
        {
            Ok(_) => return Ok(()),
            Err(e) if e.to_string().contains("is draining") => {
                tokio::time::sleep(Duration::from_millis(100)).await
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("still draining".into())
}

/// `id` is struck and a voter still; the operator registers it again and removes it again.
async fn repair(machine_runs: bool) {
    let (mut c, leader, node) = grown().await;
    let id = (1..=3).find(|id| *id != leader).unwrap();
    let name = c.name.clone();
    let proof = || {
        let statement = calimero_control_plane::proof::Statement::new(
            "cluster",
            "__remove_node",
            &json!({ "id": id }),
        );
        let signature = hex::encode(harness::operator_sign(&statement.operator_message(&name)));
        serde_json::to_value(calimero_control_plane::proof::OperatorProof {
            statement,
            signature,
        })
        .unwrap()
    };
    let _ = node
        .sys_write(&SystemCmd::DrainNode { id, proof: proof() })
        .await
        .unwrap();
    harness::poll::until(harness::poll::EVENTUALLY, "no group votes on it", || {
        node.family_groups_voting_on(id).is_empty()
    })
    .await;
    let _ = node
        .sys_write(&SystemCmd::RemoveNode { id, proof: proof() })
        .await
        .unwrap();
    if !machine_runs {
        c.stop(id as usize - 1).await;
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    view(&c, "10 s after the half-done removal");
    eprintln!("ASK AGAIN: {:?}", ask(&c, leader, id).await);
    let ops = ops_at(&c, leader as usize - 1).await;
    let added = ops
        .ops()
        .register_node(
            id,
            &c.urls[id as usize - 1],
            None,
            None,
            None,
            Some(&harness::operator_sign),
        )
        .await;
    eprintln!(
        "REGISTER AGAIN: {:?}",
        added.map(drop).map_err(|e| e.to_string())
    );
    view(&c, "after registering again");
    let removed = ask(&c, leader, id).await;
    eprintln!("REMOVE AGAIN: {removed:?}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    view(&c, "after removing again");
    let st = node.system.status();
    let out = !st.voters.contains(&id) && !st.learners.contains(&id);
    eprintln!(
        "REPAIRED machine_runs={machine_runs}: {}",
        removed.is_ok() && out
    );
    assert!(removed.is_ok() && out);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn repair_a_half_done_removal_machine_running() {
    repair(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn repair_a_half_done_removal_machine_gone() {
    repair(false).await;
}

/// A removed learner: in the group still, or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn repair_a_removed_learner() {
    let (c, leader, node) = grown().await;
    let id = node.system.status().learners[0];
    eprintln!("REMOVE LEARNER: {:?}", ask(&c, leader, id).await);
    let logged = node.system.status().last_log;
    tokio::time::sleep(Duration::from_secs(10)).await;
    view(&c, "10 s after the learner's removal");
    let _ = node.system.read_strong(|_, _| ()).await;
    let gone = &c.nodes[id as usize - 1].as_ref().unwrap().node;
    let post = gone
        .peer_post(&node.config.public_url, "internal/system/index", &json!({}))
        .await;
    eprintln!("REMOVED LEARNER still a peer: {} | its peer call: {:?} | its log {:?}, the leader's was {logged:?} when it was removed",
        node.is_peer(id), post.map(drop).map_err(|e| format!("{e:#}")), gone.system.status().last_log);
    let st = node.system.status();
    assert!(
        !st.learners.contains(&id),
        "a removed learner is in the system group still: {st:?}"
    );
}

/// One founder and two nodes that joined later: both leave, the second while two voters are left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn repair_two_voters_to_one() {
    let mut c = Cluster::start(1).await;
    let _new = c.join_many_with(2, |_| {}).await;
    let node = Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    harness::poll::until(harness::poll::EVENTUALLY, "3 voters", || {
        let st = node.system.status();
        st.is_leader && st.voters.len() == 3
    })
    .await;
    eprintln!("SHRINK 3 to 2: {:?}", ask(&c, 1, 2).await);
    view(&c, "after 3 to 2");
    let answer = ask(&c, 1, 3).await;
    eprintln!("SHRINK 2 to 1: {answer:?}");
    tokio::time::sleep(Duration::from_secs(20)).await;
    view(&c, "20 s after 2 to 1");
    let alone = || node.system.status().voters == [1];
    eprintln!("SHRINK alone by itself: {}", alone());
    if !alone() {
        eprintln!("SHRINK asked again: {:?}", ask(&c, 1, 3).await);
        let ops = ops_at(&c, 0).await;
        let added = ops.ops().register_node(
            3,
            &c.urls[2],
            None,
            None,
            None,
            Some(&harness::operator_sign),
        );
        let added = tokio::time::timeout(Duration::from_secs(30), added).await;
        eprintln!(
            "SHRINK registered again: {:?}",
            added.map(|r| r.map(drop).map_err(|e| e.to_string()))
        );
        tokio::time::sleep(Duration::from_secs(10)).await;
        view(&c, "10 s after registering again");
        eprintln!("SHRINK alone after registering: {}", alone());
    }
    answer.expect("the second node leaves");
    assert!(alone());
}
