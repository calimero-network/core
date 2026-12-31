//! Nodes joining and leaving: replicas on added nodes, replica moves, removals,
//! a cluster grown from one node, and the cluster key.

use super::*;

/// A node registered with `/ops/nodes` after the cluster started joins the
/// system group as a learner, learns the directory, and can host replicas
/// (mdma's `test_a_node_added_to_a_running_cluster_hosts_replicas`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_added_to_a_running_cluster_hosts_replicas() {
    let mut c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let new = c.join().await;
    let new_id = new as u64 + 1;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ = ops
        .ops()
        .register_node(
            new_id,
            &c.urls[new],
            Some("b"),
            None,
            None,
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();

    // It joins the system group and learns the directory.
    let joined = &c.nodes[new].as_ref().unwrap().node;
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the new node learned the directory",
        || joined.sys(|s| s.apps.records.contains_key(&app)),
    )
    .await;
    let leader_node = (0..3)
        .find(|i| c.nodes[*i].as_ref().unwrap().node.system.status().is_leader)
        .unwrap();
    let status = c.nodes[leader_node].as_ref().unwrap().node.system.status();
    assert!(status.learners.contains(&new_id), "{status:?}");

    // The operator moves a replica onto it, and it serves the app.
    let replicas: Vec<u64> = alice.apps().get(&app).await.map(wire).unwrap()["replicas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    let new_set: Vec<u64> = replicas[1..].iter().copied().chain([new_id]).collect();
    let app_leader = c.app_leader(&app).unwrap();
    let ops_leader = c.client(app_leader);
    ops_leader.use_api_key("ops-secret").await;
    let _ = ops_leader
        .ops()
        .set_replicas(&app, typed(json!(new_set)), Some(&harness::operator_sign))
        .await
        .unwrap();
    let session = alice.session().await.unwrap();
    let cl = c.client(new);
    cl.use_session(session).await;
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "the new replica served the app",
        || async {
            let v = cl
                .apps()
                .view(
                    &app,
                    "get",
                    Some(json!({ "key": "a" })),
                    Some(ViewsRequestConsistency::Stale),
                    Some(0),
                )
                .await
                .map_err(|e| e.to_string())?;
            if v.result == json!("1") {
                Ok(())
            } else {
                Err(v.result.to_string())
            }
        },
    )
    .await;
    assert!(c.nodes[new].as_ref().unwrap().node.hosted(&app).is_some());
}

/// An app made while the cluster had one node is on that node until the operator moves it onto
/// three. It is written to and read all through that move, and every new replica holds what it
/// wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_takes_writes_all_through_a_raise_from_one_replica() {
    // Dense: the raise names the nodes, and must include the one the app is on.
    let c = Cluster::start_dense_with(3, |cfg| cfg.replicas = 1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "one", kv_wasm(), json!({})).await;
    let set = |key: String| {
        let args = json!({ "key": key, "value": "1" });
        let (alice, app) = (&alice, &app);
        async move {
            let apps = alice.apps();
            let set = apps.call(app, "set", Some(args), None, None, None);
            // A move holds writes for 10 s at most.
            let answered = tokio::time::timeout(Duration::from_secs(12), set).await;
            answered.expect("a write waits longer than a move may hold it")
        }
    };
    let _ok = set("before".into()).await.unwrap();
    let on = (c.nodes[0].as_ref().unwrap().node).sys(|s| s.apps.records[&app].replicas.clone());
    assert_eq!(on.len(), 1);
    let leader = on[0] as usize - 1;
    let raising = ops_at(&c, leader).await;
    let raised = raising
        .ops()
        .set_replicas(&app, vec![1, 2, 3], Some(&harness::operator_sign));
    let mut raised = std::pin::pin!(raised);
    let mut wrote = 0;
    let moved = loop {
        tokio::select! {
            moved = &mut raised => break moved,
            ok = set(format!("during-{wrote}")) => {
                let _ok = ok.expect("the app takes writes while it is raised");
                wrote += 1;
            }
        }
    };
    assert_eq!(
        moved.map(wire).unwrap()["status"]["voters"],
        json!([1, 2, 3])
    );
    assert!(wrote > 0, "no write overlapped the move");
    let applied = |i: usize| {
        let hosted = c.nodes[i].as_ref().unwrap().node.hosted(&app);
        hosted.map(|g| g.applied())
    };
    let last = applied(leader);
    assert!(last.is_some());
    for i in 0..3 {
        harness::poll::until(harness::poll::EVENTUALLY, "the replica caught up", || {
            applied(i) >= last
        })
        .await;
    }
}

/// The nodes support a newer cluster version than the logged one: the statement is made for the
/// version the move is judged at.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_move_that_raises_the_cluster_version_is_signed_for_it() {
    use calimero_node::testing::advertise_cluster_version;
    let c = Cluster::start_dense_with(4, |cfg| {
        advertise_cluster_version(&cfg.public_url, Some("1.0.0"));
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let on = node.sys(|s| s.apps.records[&app].replicas.clone());
    let new = (1..=4).find(|id| !on.contains(id)).unwrap();
    let to = vec![on[0], on[1], new];
    for url in &c.urls {
        advertise_cluster_version(url, None);
    }
    let ops = ops_at(&c, 0).await;
    let _moved = (ops.ops())
        .set_replicas(&app, to, Some(&harness::operator_sign))
        .await
        .unwrap();
    let after = node.sys(|s| s.apps.records[&app].replicas.clone());
    assert!(after.contains(&new), "{after:?}");
}

/// A replica move sent to a node that holds neither a replica of the app nor a copy of its
/// organization is relayed to a replica, which makes it on the group's leader: the node it
/// reached writes nothing itself (a non-replica once recorded the new replica set, answered
/// `503` and started an empty group), and the new replica serves what the app held before
/// ([An organization a node holds no copy of](https://calimero-network.github.io/core/protocol/reads/#an-organization-a-node-holds-no-copy-of)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_move_sent_to_a_node_without_the_app_is_made_by_a_replica() {
    let mut c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let new = c.join().await;
    let new_id = new as u64 + 1;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ = ops
        .ops()
        .register_node(
            new_id,
            &c.urls[new],
            Some("b"),
            None,
            None,
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();
    let joined = &c.nodes[new].as_ref().unwrap().node;
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the new node learned the directory",
        || joined.sys(|s| s.apps.records.contains_key(&app)),
    )
    .await;
    let replicas: Vec<u64> = alice.apps().get(&app).await.map(wire).unwrap()["replicas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    let target: Vec<u64> = replicas[1..].iter().copied().chain([new_id]).collect();
    let relayed = joined.relayed_requests();
    let outside = c.client(new);
    outside.use_api_key("ops-secret").await;
    let _ = outside
        .ops()
        .set_replicas(&app, typed(json!(target)), Some(&harness::operator_sign))
        .await
        .unwrap();
    assert!(
        joined.relayed_requests() > relayed,
        "the move went to a replica through the relay"
    );
    let mut after: Vec<u64> = alice.apps().get(&app).await.map(wire).unwrap()["replicas"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    after.sort_unstable();
    let mut want = target.clone();
    want.sort_unstable();
    assert_eq!(after, want, "the replicas are the target");
    let session = alice.session().await.unwrap();
    let cl = c.client(new);
    cl.use_session(session).await;
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "the new replica serves what the app held, not an empty group",
        || async {
            let v = cl
                .apps()
                .view(
                    &app,
                    "get",
                    Some(json!({ "key": "a" })),
                    Some(ViewsRequestConsistency::Stale),
                    Some(0),
                )
                .await
                .map_err(|e| e.to_string())?;
            if v.result == json!("1") {
                Ok(())
            } else {
                Err(v.result.to_string())
            }
        },
    )
    .await;
}

/// `DELETE /ops/nodes/{id}`: refused while an app keeps a replica on the node;
/// once the operator moved them, the node leaves the directory and the system
/// group (a registered learner takes its vote), and is not registered again
/// from the other nodes' `--peers`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_is_removed_once_no_app_keeps_a_replica_on_it() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it moves replicas between nodes it names by
    // index.
    let mut c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let new = c.join().await;
    let new_id = new as u64 + 1;
    let ops = |i: usize| {
        let cl = c.client(i);
        async move {
            cl.use_api_key("ops-secret").await;
            cl
        }
    };
    let _ = ops(0)
        .await
        .ops()
        .register_node(
            new_id,
            &c.urls[new],
            Some("b"),
            None,
            None,
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();
    let sys_leader = || {
        (0..3)
            .find(|i| c.nodes[*i].as_ref().unwrap().node.system.status().is_leader)
            .unwrap()
    };
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the new node is a system learner",
        || {
            let st = c.nodes[sys_leader()].as_ref().unwrap().node.system.status();
            st.learners.contains(&new_id)
        },
    )
    .await;
    // A node that is not the system leader, holding one of the app's replicas.
    let leader = sys_leader();
    let gone = (0..3).find(|i| *i != leader).unwrap();
    let gone_id = gone as u64 + 1;

    let e = ops(leader)
        .await
        .ops()
        .remove_node(&gone_id.to_string(), Some(&harness::operator_sign))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("replica"), "{e}");
    let e = ops(gone)
        .await
        .ops()
        .remove_node(&gone_id.to_string(), Some(&harness::operator_sign))
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("421"), "{e}");

    // Move the app off it, then remove it.
    let keep: Vec<u64> = (1..=new_id).filter(|id| *id != gone_id).collect();
    let app_leader = c.app_leader(&app).unwrap();
    let _ = ops(app_leader)
        .await
        .ops()
        .set_replicas(&app, typed(json!(keep)), Some(&harness::operator_sign))
        .await
        .unwrap();
    // The tenant and session groups that vote on it move off it first (a drain): the removal
    // answers `503` until none does, as `meroctl ops remove-node` retries it.
    let ops_leader = ops(leader).await;
    harness::poll::eventually(
        Duration::from_secs(60),
        "the node is drained and removed",
        || async {
            ops_leader
                .ops()
                .remove_node(&gone_id.to_string(), Some(&harness::operator_sign))
                .await
                .map(drop)
                .map_err(|e| e.to_string())
        },
    )
    .await;
    let node = &c.nodes[leader].as_ref().unwrap().node;
    let st = node.system.status();
    assert!(!st.voters.contains(&gone_id), "{st:?}");
    assert!(!st.learners.contains(&gone_id), "{st:?}");
    assert!(
        st.voters.contains(&new_id),
        "the learner takes its vote: {st:?}"
    );
    // Reconcile does not register it again from --peers.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(node.sys(|s| !s.fleet.nodes.contains_key(&gone_id)));
    // The app keeps serving.
    let v = alice
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("1"));
}

/// A rebalancer may send the same move twice, or race another: a move to the
/// replica set the app already has changes nothing, and a second move while
/// one is under way is refused (`409 MOVE_IN_PROGRESS`) instead of mixing
/// two replica sets into the directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn replica_moves_are_idempotent_and_one_at_a_time() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it moves replicas between nodes it names by
    // index.
    let mut c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let new = c.join().await;
    let _ = ops_at(&c, 0)
        .await
        .ops()
        .register_node(
            4,
            &c.urls[new],
            None,
            None,
            None,
            Some(&harness::operator_sign),
        )
        .await
        .map(wire)
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let lead = ops_at(&c, leader).await;

    let same = lead
        .ops()
        .set_replicas(&app, typed(json!([1, 2, 3])), Some(&harness::operator_sign))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(same["unchanged"], json!(true), "{same}");

    // Two moves at once, both keeping the leader: one runs, one is refused.
    let me = leader as u64 + 1;
    let others: Vec<u64> = (1..=3).filter(|id| *id != me).collect();
    let second = ops_at(&c, leader).await;
    let (ra, rb) = tokio::join!(
        lead.ops()
            .set_replicas(&app, vec![me, others[0], 4], Some(&harness::operator_sign)),
        second
            .ops()
            .set_replicas(&app, vec![me, others[1], 4], Some(&harness::operator_sign))
    );
    let (ra, rb) = (ra.map(wire), rb.map(wire));
    let (won, lost) = match (ra, rb) {
        (Ok(w), Err(l)) | (Err(l), Ok(w)) => (w, l),
        other => panic!("exactly one move runs: {other:?}"),
    };
    assert_eq!(lost.code(), Some("MOVE_IN_PROGRESS"), "{lost}");
    let voters = won["status"]["voters"].clone();
    let recorded = alice.apps().get(&app).await.map(wire).unwrap()["replicas"].clone();
    let mut recorded: Vec<u64> = recorded
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    recorded.sort_unstable();
    assert_eq!(
        json!(recorded),
        voters,
        "the directory names the group's voters"
    );
}

/// A move to a node that does not answer changes no voters, and is done once it answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_move_waits_for_a_node_that_does_not_answer() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it moves replicas between nodes it names by
    // index.
    let c = Cluster::start_dense_with(4, |cfg| cfg.replicas = 3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let leader = c.app_leader(&app).unwrap();
    let group = c.nodes[leader].as_ref().unwrap().node.hosted(&app).unwrap();
    let before = group.status().voters;
    let new = (1..=4).find(|id| !before.contains(id)).unwrap();
    let me = leader as u64 + 1;
    let stays = *before.iter().find(|id| **id != me).unwrap();
    let to = vec![me, stays, new];
    let url = &c.urls[new as usize - 1];
    calimero_node::testing::silence_raft(url, group.status().group, true);
    let ops = ops_at(&c, leader).await;
    let ops = ops.ops();
    let moving = ops.set_replicas(&app, to, Some(&harness::operator_sign));
    let watched = async {
        harness::poll::until(harness::poll::EVENTUALLY, "it is a member", || {
            group.member_addr(new).is_some()
        })
        .await;
        let held = std::time::Instant::now();
        while held.elapsed() < Duration::from_secs(3) {
            assert_eq!(group.voter_sets().len(), 1, "a voter change is under way");
            assert_eq!(group.status().voters, before);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        calimero_node::testing::silence_raft(url, group.status().group, false);
    };
    let (moved, ()) = tokio::join!(moving, watched);
    let moved = moved.map(wire).unwrap();
    let voters = moved["status"]["voters"].as_array().unwrap();
    assert!(voters.contains(&json!(new)), "{moved}");
}

/// A move must not let a node that has not joined the app's group form one of
/// its own. Growing an app on node 3 to nodes 1, 2 and 3 first records the
/// union of the replica sets, and every node of it starts the group; the
/// current replicas come first in every set the move records, so `replicas[0]`,
/// the node that initializes, is node 3 and never a newcomer, which would form
/// an empty group whose higher term could replace node 3's log. Node 3 stops
/// before it adds the learners, as a crash or an upgrade would: nodes 1 and 2
/// wait for node 3, which still leads its group when it is back, and a move
/// sent again completes with every key on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_move_onto_lower_id_nodes_never_forms_a_second_group() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it moves replicas between nodes it names by
    // index.
    let mut c = Cluster::start_dense_with(3, |cfg| cfg.replicas = 1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    // Placement takes the least loaded node: the third app lands on node 3.
    let mut app = None;
    for i in 0..3 {
        let (id, _) = deploy(&alice, &format!("kv{i}"), kv_wasm(), json!({})).await;
        if alice.apps().get(&id).await.map(wire).unwrap()["replicas"] == json!([3]) {
            app = Some(id);
            break;
        }
    }
    let app = app.expect("an app placed on node 3 alone");
    let keys = 20;
    for i in 0..keys {
        let _ = alice
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": format!("k{i}"), "value": format!("v{i}") })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
    }

    // Node 3 records the union, then stops before it adds the learners.
    let lead = ops_at(&c, 2).await;
    let moving = tokio::spawn({
        let app = app.clone();
        async move {
            lead.ops()
                .set_replicas(&app, typed(json!([1, 2, 3])), Some(&harness::operator_sign))
                .await
                .map(wire)
                .map_err(|e| e.to_string())
        }
    });
    let one = c.nodes[0].as_ref().unwrap().node.clone();
    let two = c.nodes[1].as_ref().unwrap().node.clone();
    for _ in 0..500 {
        if one.hosted_even_empty(&app).is_some() && two.hosted_even_empty(&app).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        one.hosted_even_empty(&app).is_some(),
        "node 1 never started the group"
    );
    // Its groups stop at once, as in a crash (a graceful stop would let the
    // move finish first).
    c.crash(2).await;
    let _moved = tokio::time::timeout(Duration::from_secs(10), moving)
        .await
        .expect("the stopped node must end the move it was asked for");
    // An empty group of nodes 1 and 2 would elect within a few election
    // timeouts; nodes that only joined node 3's group as learners never do.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let formed: Vec<(u64, u64, Option<u64>)> = [(1, &one), (2, &two)]
        .iter()
        .filter_map(|(id, n)| n.hosted_even_empty(&app).map(|g| (*id, g.status())))
        .map(|(id, st)| (id, st.term, st.leader))
        .collect();
    assert!(
        formed
            .iter()
            .all(|(_, _, leader)| leader.is_none_or(|l| l == 3)),
        "nodes 1 and 2 formed a group of their own while node 3 was down: {formed:?}"
    );
    drop((one, two));

    // Node 3 comes back and still leads the group; the move sent again
    // completes.
    c.restart(2).await;
    let mut moved = Err(String::new());
    for _ in 0..100 {
        moved = ops_at(&c, 2)
            .await
            .ops()
            .set_replicas(&app, typed(json!([1, 2, 3])), Some(&harness::operator_sign))
            .await
            .map(wire)
            .map_err(|e| e.to_string());
        if moved.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let moved = moved.unwrap();
    assert_eq!(moved["status"]["voters"], json!([1, 2, 3]), "{moved}");
    let st = c.nodes[2]
        .as_ref()
        .unwrap()
        .node
        .hosted(&app)
        .unwrap()
        .status();
    assert!(st.is_leader, "node 3 leads its group: {st:?}");
    for i in 0..keys {
        let v = eventually(
            &alice,
            &app,
            "get",
            json!({ "key": format!("k{i}") }),
            |v| *v == json!(format!("v{i}")),
        )
        .await;
        assert_eq!(v, json!(format!("v{i}")), "k{i}");
    }
    // Every replica holds every key. The move commits on nodes 3 and 1, so
    // node 2 may still be catching up when it answers.
    let want = c.nodes[2]
        .as_ref()
        .unwrap()
        .node
        .hosted(&app)
        .unwrap()
        .status()
        .applied;
    for n in 0..3 {
        let g = c.nodes[n].as_ref().unwrap().node.hosted(&app).unwrap();
        let deadline = tokio::time::Instant::now() + EVENTUALLY_DEADLINE;
        let mut st = g.status();
        while (st.voters != [1, 2, 3] || st.applied < want)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
            st = g.status();
        }
        assert!(
            st.voters == [1, 2, 3] && st.applied >= want,
            "node {} never caught up to node 3's applied {want}: {st:?}",
            n + 1
        );
    }
    let replicas = alice.apps().get(&app).await.map(wire).unwrap()["replicas"].clone();
    assert_eq!(
        replicas,
        json!([3, 1, 2]),
        "node 3, which formed the group, stays first"
    );
}

/// A joining node keeps its address from its first bind on: nothing else takes it between the
/// cluster key's arrival and the node's own start, though a request to it is still open.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_joining_node_keeps_its_address_until_it_serves() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let peers: std::collections::BTreeMap<u64, String> = (1..=2)
        .map(|id| (id, format!("http://127.0.0.1:{}/", harness::free_port())))
        .collect();
    let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
    let config = |id: u64| harness::node_config(id, &peers, dirs[id as usize - 1].path());
    let at = config(2).listen;
    let probe = reqwest::Client::builder()
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    let waits = || async {
        let health = probe.get(format!("{}health", peers[&2])).send().await?;
        Ok::<_, reqwest::Error>(health.json::<Value>().await?["waiting"].is_string())
    };

    let joining = tokio::spawn(calimero_node::run(config(2)));
    harness::poll::eventually(harness::poll::EVENTUALLY, "it waits for its key", waits).await;
    // The node asks for the body, which does not come: this request stays open.
    let mut open = tokio::net::TcpStream::connect(at).await.unwrap();
    let head = "POST /sealed/handshake HTTP/1.1\r\nhost: node\r\ncontent-length: 64\r\n\
                expect: 100-continue\r\n\r\n";
    open.write_all(head.as_bytes()).await.unwrap();
    let mut asked = [0; 12];
    let _n = open.read_exact(&mut asked).await.unwrap();
    assert_eq!(&asked, b"HTTP/1.1 100");

    let founder = calimero_node::run(config(1)).await.unwrap();
    let has_key = || async {
        match waits().await {
            Ok(_) => Err("it still answers"),
            Err(_) => Ok(()),
        }
    };
    harness::poll::eventually(harness::poll::EVENTUALLY, "it has its key", has_key).await;
    let taken = std::net::TcpListener::bind(at).map(drop);
    assert_eq!(
        taken.unwrap_err().kind(),
        std::io::ErrorKind::AddrInUse,
        "the address is the node's"
    );

    drop(open);
    let node = joining.await.unwrap().unwrap();
    assert!(!waits().await.unwrap(), "it serves as a node");
    node.stop().await;
    founder.stop().await;
}

/// `internal/cluster-key` is reached without the cluster secret (a node of the
/// next release has none yet), so it judges the request alone, and never
/// answers with the key: it delivers it to the address the cluster has for the
/// node id asked about. Asking under another node's id, another cluster's, an
/// unknown or a removed one gets the asker nothing. A data directory whose
/// wrapped key another K_r cannot open stops the node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_cluster_key_goes_only_to_the_address_of_a_node_the_cluster_knows() {
    use calimero_node::cluster_key::Request;

    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it removes the node it joined at once, which
    // holds nothing only when no group is placed on it; in a sparse cluster the joined node is
    // the least loaded one placement may pick, and a removal waits for its drain.
    let mut c = Cluster::start_dense(3).await;
    let ask = |cluster: &str, node: u64| {
        serde_json::to_value(Request {
            cluster: cluster.to_owned(),
            node,
            token: hex::encode([1_u8; 32]),
        })
        .unwrap()
    };
    let cl = c.client(0);
    let name = c.name.clone();
    // Node 2's id: the key goes to node 2's address, which (running already)
    // takes no delivery, and the asker gets no key.
    let e = cl
        .transport()
        .json(
            calimero_client::Request::new(Method::POST, "internal/cluster-key").json(ask(&name, 2)),
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("could not be delivered"), "{e}");
    assert!(!e.to_string().contains(&hex::encode(
        c.nodes[0].as_ref().unwrap().node.cluster_key()
    )));
    let e = cl
        .transport()
        .json(
            calimero_client::Request::new(Method::POST, "internal/cluster-key").json(ask(&name, 9)),
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("not a node of this cluster"), "{e}");
    let e = cl
        .transport()
        .json(
            calimero_client::Request::new(Method::POST, "internal/cluster-key")
                .json(ask("elsewhere", 2)),
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("another cluster"), "{e}");
    // A node that joined, then was removed.
    let new = c.join().await;
    let new_id = new as u64 + 1;
    let leader = (0..3)
        .find(|i| c.nodes[*i].as_ref().unwrap().node.system.status().is_leader)
        .unwrap();
    let _ = ops_at(&c, leader)
        .await
        .ops()
        .remove_node(&new_id.to_string(), Some(&harness::operator_sign))
        .await
        .map(wire)
        .unwrap();
    let e = c
        .client(leader)
        .transport()
        .json(
            calimero_client::Request::new(Method::POST, "internal/cluster-key")
                .json(ask(&name, new_id)),
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("not a node of this cluster"), "{e}");

    // The same data directory booted with another release's K_r stops.
    c.stop(1).await;
    let peers: BTreeMap<u64, String> = c
        .urls
        .iter()
        .enumerate()
        .map(|(i, u)| (i as u64 + 1, u.clone()))
        .collect();
    let mut config = node_config(2, &peers, c._dirs[1].path());
    config.cluster.clone_from(&c.name);
    config.bootstrap = false;
    config.storage_key = [43; 32];
    let e = run(config)
        .await
        .err()
        .expect("another K_r must not open it");
    assert!(
        format!("{e:#}").contains("another mero-tee release"),
        "{e:#}"
    );
}

/// Once the cluster is founded, its directory says which nodes hold K_c: an id
/// that only a node's own `--peers` lists (not registered, not a member) is
/// not one, whatever address that list gives for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_cluster_key_goes_only_to_registered_nodes_after_genesis() {
    use calimero_node::cluster_key::Request;

    let elsewhere = format!("http://127.0.0.1:{}/", free_port());
    let c = Cluster::start_with(3, |config| {
        if config.node_id == 3 {
            let _prev = config.peers.insert(9, elsewhere.clone());
        }
    })
    .await;
    let ask = serde_json::to_value(Request {
        cluster: c.name.clone(),
        node: 9,
        token: hex::encode([1_u8; 32]),
    })
    .unwrap();
    let e = c
        .client(2)
        .transport()
        .json(calimero_client::Request::new(Method::POST, "internal/cluster-key").json(ask))
        .await
        .unwrap_err();
    assert!(e.to_string().contains("not a node of this cluster"), "{e}");
}

/// A new node whose `--peers` names neither the leader nor every voter learns the members from the
/// one it can reach, and catches up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_node_with_outdated_peers_learns_the_members_and_catches_up() {
    let mut c = Cluster::start_dense(3).await;
    let leader = (1..=3)
        .find(|id| {
            c.nodes[*id as usize - 1]
                .as_ref()
                .unwrap()
                .node
                .system
                .status()
                .is_leader
        })
        .unwrap();
    let known = leader % 3 + 1;
    let nowhere = format!("http://127.0.0.1:{}/", free_port());
    let new = c
        .join_with(|cfg| {
            let me = cfg.node_id;
            cfg.peers.retain(|id, _| [me, known, leader].contains(id));
            let _old = cfg.peers.insert(leader, nowhere.clone());
        })
        .await;
    let joined = &c.nodes[new].as_ref().unwrap().node;
    harness::poll::until(
        Duration::from_secs(10),
        "the new node has the directory",
        || joined.sys(|s| s.fleet.nodes.len() == 4),
    )
    .await;
}
