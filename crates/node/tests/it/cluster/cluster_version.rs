//! The cluster version: features admitted once logged, the version rising, and
//! nodes on the next release keeping the data of the ones before.

use super::*;

/// Every node advertises the newest cluster version it supports
/// (`/health`), the system leader logs it once all of them do (`/ops/placement`,
/// and every replica's system state), and a node that joins later on the same
/// build is admitted at it (`system::cluster_version`).
/// A gated command is admitted only once the version that brings it is in
/// the log, the version that keeps older nodes out of the system group, so no
/// node joins below an entry it cannot decode. Asked right after the cluster
/// starts, before the leader's own raise, the gate logs it itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_feature_is_admitted_only_once_its_version_is_logged() {
    let c = Cluster::start(3).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let feature = calimero_node::system::cluster_version::Feature::ClusterVersion;
    node.require_features(&[feature]).await.unwrap();
    let logged = node.sys(|s| s.cluster_version.clone());
    assert!(
        calimero_node::system::cluster_version::check(logged.as_deref(), &[feature]).is_ok(),
        "admitted with {logged:?} logged"
    );
}

/// The system leader logs the cluster version every node's `/health` supports, and every node
/// applies it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_cluster_version_rises_to_what_every_node_supports() {
    let mut c = Cluster::start(3).await;
    let supported = calimero_node::system::cluster_version::supported();
    for url in &c.urls {
        let health: Value = reqwest::get(format!("{url}health"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["clusterVersion"], supported, "{health}");
    }
    let ops = ops_at(&c, 0).await;
    let logged_everywhere = |c: &Cluster| {
        c.nodes.iter().flatten().all(|n| {
            n.node
                .sys(|s| s.cluster_version.as_deref() == Some(supported))
        })
    };
    let deadline = tokio::time::Instant::now() + EVENTUALLY_DEADLINE;
    let mut placement = Value::Null;
    while tokio::time::Instant::now() < deadline {
        placement = ops.ops().placement().await.map(wire).unwrap();
        if placement["clusterVersion"] == supported && logged_everywhere(&c) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    if placement["clusterVersion"] != supported || !logged_everywhere(&c) {
        // What the system leader would judge by, to tell a node that never
        // answered from an entry that was refused.
        let mut seen = Vec::new();
        for (i, n) in c.nodes.iter().enumerate() {
            if let Some(n) = n {
                let logged = n.node.sys(|s| s.cluster_version.clone());
                let advertised = n.node.advertised_versions().await;
                // One raise from here, to say where it stops.
                let raised = n.node.raise_cluster_version_once().await;
                seen.push(format!(
                    "node {i}: logged {logged:?}, advertised {advertised:?}, a raise from it: {raised:?}"
                ));
            }
        }
        panic!(
            "the cluster version was not raised: {placement}\n{}",
            seen.join("\n")
        );
    }

    // A node on this build supports it, so it joins and learns it.
    let new = c.join().await;
    let joined = &c.nodes[new].as_ref().unwrap().node;
    harness::poll::until(
        EVENTUALLY_DEADLINE,
        "the new node joined the system group",
        || joined.sys(|s| s.cluster_version.as_deref() == Some(supported)),
    )
    .await;
    assert_eq!(
        joined.sys(|s| s.cluster_version.clone()).as_deref(),
        Some(supported),
        "the new node never joined the system group"
    );
}

/// A release upgrade, as the runbook does it: nodes on the next mero-tee
/// release join, every app moves onto them, and the founders leave. The next
/// release's nodes take their storage key from that release's mero-kms, whose
/// root is its own, so their K_r is not the founders'. The app's state and a
/// backup taken before the upgrade must still open on the new nodes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn nodes_on_the_next_release_keep_the_data_of_the_ones_before() {
    // A timed-out test prints nothing but what it logged: each step says when it was reached.
    let started = std::time::Instant::now();
    let at = |step: &str| eprintln!("[{:>5.1}s] {step}", started.elapsed().as_secs_f32());
    let mut c = Cluster::start(3).await;
    at("three founders are up");
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (kv, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let _ = alice
        .apps()
        .call(
            &kv,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    at("alice signed up, the app is deployed and written");
    let old_leader = c.app_leader(&kv).unwrap();
    let old = &c.nodes[old_leader].as_ref().unwrap().node;
    assert!(old.backup().await.unwrap().written >= 1);
    let backups = old.config.backup_dir.clone().unwrap();
    at("a backup is taken before the upgrade");

    // The next release: its own KMS, so another K_r.
    let next = c
        .join_many_with(3, |config| config.storage_key = [43; 32])
        .await;
    let next_ids: Vec<u64> = next.iter().map(|i| *i as u64 + 1).collect();
    at("the next release's nodes are up");
    let sys_leader = |c: &Cluster| {
        c.nodes.iter().enumerate().find_map(|(i, r)| {
            r.as_ref()
                .filter(|r| r.node.system.status().is_leader)
                .map(|_| i)
        })
    };
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the next release's nodes caught up with the system group",
        || {
            next.iter().all(|i| {
                c.nodes[*i]
                    .as_ref()
                    .unwrap()
                    .node
                    .sys(|s| s.apps.records.contains_key(&kv))
            })
        },
    )
    .await;

    at("the next release's nodes caught up");
    // Every app moves onto the next release's nodes.
    for app in [&kv] {
        let mut moved = None;
        for _ in 0..100 {
            if let Some(leader) = c.app_leader(app) {
                match ops_at(&c, leader)
                    .await
                    .ops()
                    .set_replicas(app, typed(json!(next_ids)), Some(&harness::operator_sign))
                    .await
                    .map(wire)
                {
                    Ok(v) => {
                        moved = Some(v);
                        break;
                    }
                    Err(e) => eprintln!("move {app}: {e}"),
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(moved.is_some(), "{app} never moved to the next release");
        at("the app moved to the next release's nodes");
    }

    // The founders leave. Each is asked to go every round, so they drain together: their
    // tenant and session groups move off all three at once rather than once per founder, as
    // an operator retiring a release's nodes may ask for them all.
    let mut left: Vec<usize> = (0..3).collect();
    for round in 0..200 {
        if left.is_empty() {
            break;
        }
        // At most one removal a round: the removed node stops before the next ask, which then
        // goes to the leader elected without it (the removed one may have led).
        let mut removed = None;
        if let Some(leader) = sys_leader(&c) {
            let ops = ops_at(&c, leader).await;
            let mut still = Vec::new();
            for gone in left {
                if removed.is_none() {
                    match ops
                        .ops()
                        .remove_node(&(gone + 1).to_string(), Some(&harness::operator_sign))
                        .await
                        .map(wire)
                    {
                        Ok(_) => {
                            removed = Some(gone);
                            continue;
                        }
                        Err(e) => eprintln!("remove node {}: {e}", gone + 1),
                    }
                }
                still.push(gone);
            }
            left = still;
        }
        if let Some(gone) = removed {
            c.stop(gone).await;
            at(&format!(
                "founder {} removed and stopped (round {round}, still to leave {left:?})",
                gone + 1
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(left.is_empty(), "nodes {left:?} were never removed");
    at("every founder has left");

    // Only the next release's nodes are left, and they hold everything.
    let cl = c.client(next[0]);
    cl.use_session(alice.session().await.unwrap()).await;
    // The founders signed alice's session: with them gone, it refreshes into
    // one a node of the next release signs.
    let _fresh = cl.refresh().await.unwrap();
    at("alice's session refreshed on the next release");
    let v = eventually(&cl, &kv, "get", json!({ "key": "a" }), |v| v == &json!("1")).await;
    assert_eq!(v, json!("1"), "the app's state");
    let new = &c.nodes[next[0]].as_ref().unwrap().node;
    let (_index, rows) = calimero_node::backup::latest(&backups, new.cluster_key(), &kv)
        .expect("a backup from before the upgrade opens on the next release")
        .unwrap();
    assert!(!rows.is_empty());
}

/// The system leader is removed, and each follower's answer to one entry of the voter change is
/// lost: the entry that leaves the leader out (`without_sender`) or the joint one before it.
async fn a_leader_is_removed_with_answers_lost(without_sender: bool, then: &str) {
    let began = std::time::Instant::now();
    let mut c = Cluster::start(3).await;
    let new = c.join().await;
    let leads = |c: &Cluster| -> Vec<u64> {
        let on = c
            .nodes
            .iter()
            .flatten()
            .filter(|r| r.node.system.status().is_leader);
        on.map(|r| r.node.config.node_id).collect()
    };
    let view = |c: &Cluster, when: &str| {
        for r in c.nodes.iter().flatten() {
            let st = r.node.system.status();
            eprintln!(
                "[{:>5.1}s] {when}: node {} leads {} | leader {:?} term {} | last log {:?} applied {} | voters {:?} learners {:?}",
                began.elapsed().as_secs_f32(), r.node.config.node_id, st.is_leader, st.leader, st.term,
                st.last_log, st.applied, st.voters, st.learners,
            );
        }
    };
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the new node is a system member",
        || {
            let on = c.nodes[new].as_ref().unwrap().node.system.status();
            on.voters.len() == 3 && on.learners.len() == 1 && leads(&c).len() == 1
        },
    )
    .await;
    let gone = leads(&c)[0];
    let ops = ops_at(&c, gone as usize - 1).await;
    let ask = || async {
        let done = ops
            .ops()
            .remove_node(&gone.to_string(), Some(&harness::operator_sign))
            .await;
        done.map(drop).map_err(|e| e.to_string())
    };
    // Drain it first, so only the last ask changes the voters.
    harness::poll::until(harness::poll::EVENTUALLY, "no group votes on it", || {
        c.nodes[gone as usize - 1]
            .as_ref()
            .unwrap()
            .node
            .sys(|s| s.fleet.nodes.len() == 4)
    })
    .await;
    for (i, url) in c.urls.iter().enumerate() {
        if i as u64 + 1 != gone {
            calimero_node::testing::lose_membership_answer(url, without_sender);
        }
    }
    let mut answer = ask().await;
    while answer.as_ref().is_err_and(|e| e.contains("draining")) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        answer = ask().await;
    }
    eprintln!("ANSWER {answer:?}");
    view(&c, "after the removal");
    let first = answer.clone();
    for _ in 0..2 {
        eprintln!("RETRY at the removed node: {:?}", ask().await);
    }
    tokio::time::sleep(Duration::from_secs(10)).await;
    view(&c, "10 s later");
    let other = leads(&c).into_iter().find(|id| *id != gone);
    eprintln!("ANOTHER LEADER {other:?}");
    let still = c
        .nodes
        .iter()
        .flatten()
        .find(|r| r.node.config.node_id != gone)
        .unwrap();
    let wrote = still.node.raise_cluster_version_once().await;
    eprintln!(
        "a system write from node {}: {wrote:?}",
        still.node.config.node_id
    );
    match then {
        "stop" => c.stop(gone as usize - 1).await,
        "restart" => c.restart(gone as usize - 1, |_| {}).await,
        _ => {}
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    view(&c, &format!("5 s after: {then}"));
    first.expect("the leader is removed though answers were lost");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn lost_answers_to_its_removal_then_stop() {
    a_leader_is_removed_with_answers_lost(true, "stop").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn lost_answers_to_its_removal_then_restart() {
    a_leader_is_removed_with_answers_lost(true, "restart").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn lost_answers_to_the_joint_step() {
    a_leader_is_removed_with_answers_lost(false, "nothing").await;
}
