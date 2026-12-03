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
        || joined.sys(|s| s.apps.contains_key(&app)),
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

/// A replica move sent to a node that holds no replica of the app is redirected
/// before anything is written (it used to record the new replica set, then
/// answer 503, and the node started an empty group).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_move_sent_to_a_node_without_the_app_writes_nothing() {
    let mut c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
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
        || joined.sys(|s| s.apps.contains_key(&app)),
    )
    .await;
    let before = alice.apps().get(&app).await.map(wire).unwrap()["replicas"].clone();
    let outside = c.client(new);
    outside.use_api_key("ops-secret").await;
    let e = outside
        .ops()
        .set_replicas(
            &app,
            typed(json!([2, 3, new_id])),
            Some(&harness::operator_sign),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_LEADER"), "{e}");
    assert!(e.details().unwrap()["leaderUrl"].is_string(), "{e}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let after = alice.apps().get(&app).await.map(wire).unwrap()["replicas"].clone();
    assert_eq!(before, after, "nothing was written");
    assert!(joined.hosted(&app).is_none(), "no empty group was started");
}

/// `DELETE /ops/nodes/{id}`: refused while an app keeps a replica on the node;
/// once the operator moved them, the node leaves the directory and the system
/// group (a registered learner takes its vote), and is not registered again
/// from the other nodes' `--peers`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_is_removed_once_no_app_keeps_a_replica_on_it() {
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
    assert!(node.sys(|s| !s.nodes.contains_key(&gone_id)));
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

/// A cluster started on ONE node grows: registered learners become system
/// voters once there are enough to make 3 (never 2), the app moves to 3
/// replicas, the cluster survives losing its first node, a fourth node stays a
/// learner, shows in `/ops/placement` with no apps, and takes a replica.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_started_on_one_node_grows_and_survives_losing_it() {
    let mut c = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(
        &alice,
        "doc",
        kv_wasm(),
        json!({ "grants": [{ "kind": "anyone" }] }),
    )
    .await;
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
        )
        .await
        .unwrap();
    // A blob, held by node 1 alone for now.
    let blob = alice
        .apps()
        .blob_upload(&app, b"held by one node".to_vec(), None)
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (replicas, counts) = placement(&ops_at(&c, 0).await, &app).await;
    assert_eq!(replicas, vec![1], "one node, one replica");
    assert_eq!(counts, BTreeMap::from([(1, 1)]));

    // Every voter set the first node's system group goes through.
    let first = std::sync::Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));
    let watch = {
        let seen = std::sync::Arc::clone(&seen);
        use calimero_log::WatchReceiver as _;
        let mut rx = first.system.raft().metrics();
        let first = std::sync::Arc::clone(&first);
        tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                seen.lock()
                    .unwrap()
                    .push(first.system.status().voters.len());
            }
        })
    };

    // Node 2 joins as a learner; alone it is not promoted (2 voters tolerate no failure).
    let two = c.join().await;
    let _ = ops_at(&c, 0)
        .await
        .ops()
        .register_node(
            2,
            &c.urls[two],
            Some("b"),
            None,
            None,
            Some(&harness::operator_sign),
        )
        .await
        .map(wire)
        .unwrap();
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "node 2 is a system learner",
        || first.system.status().learners.contains(&2),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let st = first.system.status();
    assert_eq!(st.voters, vec![1], "{st:?}");
    assert_eq!(st.learners, vec![2], "{st:?}");

    // Node 3 joins: both learners become voters in one change.
    let three = c.join().await;
    let _ = ops_at(&c, 0)
        .await
        .ops()
        .register_node(
            3,
            &c.urls[three],
            Some("c"),
            None,
            None,
            Some(&harness::operator_sign),
        )
        .await
        .map(wire)
        .unwrap();
    harness::poll::eventually(
        Duration::from_secs(15),
        "learners became system voters",
        || {
            let st = first.system.status();
            std::future::ready(if st.voters == [1, 2, 3] && st.learners.is_empty() {
                Ok(())
            } else {
                Err(st)
            })
        },
    )
    .await;
    watch.abort();
    let _ = watch.await;
    let sizes = seen.lock().unwrap().clone();
    assert!(!sizes.contains(&2), "never 2 voters: {sizes:?}");
    drop(first);

    // The app moves to 3 replicas; the same move again changes nothing.
    let leader = c.app_leader(&app).unwrap();
    let moved = ops_at(&c, leader)
        .await
        .ops()
        .set_replicas(&app, typed(json!([1, 2, 3])), Some(&harness::operator_sign))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(moved["status"]["voters"], json!([1, 2, 3]), "{moved}");
    let again = ops_at(&c, leader)
        .await
        .ops()
        .set_replicas(&app, typed(json!([3, 2, 1])), Some(&harness::operator_sign))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(again["unchanged"], json!(true), "{again}");
    let (mut replicas, _) = placement(&ops_at(&c, 1).await, &app).await;
    // The set, not the order: `placement::order_for_leader` rotates the first
    // replica by app count to spread initial leadership.
    replicas.sort_unstable();
    assert_eq!(replicas, vec![1, 2, 3]);

    // Node 1 stops: the others elect a system leader and serve the app.
    let session = alice.session().await.unwrap();
    c.stop(0).await;
    let _ = system_leader(&c).await;
    let alice2 = c.client(1);
    alice2.use_session(session).await;
    let mut wrote = Err(String::new());
    for _ in 0..100 {
        // Node 1 signed the session: with it gone, the session refreshes
        // into one a live node signs.
        if wrote.as_ref().is_err_and(|e| e.starts_with("401")) {
            let _ = alice2.refresh().await;
        }
        wrote = alice2
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "b", "value": "2" })),
                None,
                None,
            )
            .await
            .map_err(|e| e.to_string());
        if wrote.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = wrote.expect("a call commits after node 1 stopped");
    // The move handed the bundle and the blob over: node 1 held them alone.
    assert_eq!(
        alice2
            .apps()
            .blob_download(&app, &blob, None)
            .await
            .unwrap(),
        b"held by one node".to_vec()
    );
    // Through a node that did not take the write (the kv fixture's `get` is not
    // `#[app::public]`, so the reader signs in).
    let (reader, _r) = signed_up(&c, 2, "reader").await;
    let v = reader
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "b" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("2"), "a read through another node");

    // Node 4 joins: voters stay 3, and it shows in the placement with no apps.
    let four = c.join().await;
    let _ = ops_at(&c, 1)
        .await
        .ops()
        .register_node(
            4,
            &c.urls[four],
            Some("b"),
            None,
            None,
            Some(&harness::operator_sign),
        )
        .await
        .map(wire)
        .unwrap();
    let mut st = c.nodes[1].as_ref().unwrap().node.system.status();
    for _ in 0..200 {
        let l = system_leader(&c).await;
        st = c.nodes[l].as_ref().unwrap().node.system.status();
        if st.learners.contains(&4) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(st.learners.contains(&4), "{st:?}");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let l = system_leader(&c).await;
    let st = c.nodes[l].as_ref().unwrap().node.system.status();
    assert_eq!(st.voters, vec![1, 2, 3], "no growth past 3: {st:?}");
    let (_, counts) = placement(&ops_at(&c, 1).await, &app).await;
    assert_eq!(counts.get(&4), Some(&0), "{counts:?}");
    let p = ops_at(&c, 2)
        .await
        .ops()
        .placement()
        .await
        .map(wire)
        .unwrap();
    let n4 = p["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == json!(4))
        .unwrap()
        .clone();
    assert_eq!(n4["zone"], json!("b"), "{p}");
    assert!(n4.get("addr").is_none(), "ids and counts only: {p}");
    assert!(
        p["apps"][0].get("name").is_none(),
        "ids and counts only: {p}"
    );

    // The operator (or mdma) moves the app onto it, off the stopped node.
    let mut moved = Err(String::new());
    for _ in 0..50 {
        let Some(leader) = c.app_leader(&app) else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        moved = ops_at(&c, leader)
            .await
            .ops()
            .set_replicas(&app, typed(json!([2, 3, 4])), Some(&harness::operator_sign))
            .await
            .map(wire)
            .map_err(|e| e.to_string());
        if moved.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = moved.unwrap();
    let (mut replicas, counts) = placement(&ops_at(&c, 1).await, &app).await;
    // The set, not the order (`placement::order_for_leader` rotates the first).
    replicas.sort_unstable();
    assert_eq!(replicas, vec![2, 3, 4]);
    assert_eq!(counts.get(&4), Some(&1), "{counts:?}");
    // The kv fixture's `get` is not `#[app::public]`: read as the reader.
    let on_four = c.client(four);
    on_four.use_session(reader.session().await.unwrap()).await;
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "the new replica serves the app",
        || async {
            let v = on_four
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

/// A rebalancer may send the same move twice, or race another: a move to the
/// replica set the app already has changes nothing, and a second move while
/// one is under way is refused (`409 MOVE_IN_PROGRESS`) instead of mixing
/// two replica sets into the directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn replica_moves_are_idempotent_and_one_at_a_time() {
    let mut c = Cluster::start(3).await;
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
    let mut c = Cluster::start_with(3, |cfg| cfg.replicas = 1).await;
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
        if one.hosted(&app).is_some() && two.hosted(&app).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(one.hosted(&app).is_some(), "node 1 never started the group");
    // Its groups stop at once, as in a crash (a graceful stop would let the
    // move finish first).
    c.nodes[2].as_ref().unwrap().node.engine.shutdown().await;
    c.stop(2).await;
    let _ = moving.await;
    // An empty group of nodes 1 and 2 would elect within a few election
    // timeouts; nodes that only joined node 3's group as learners never do.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let formed: Vec<(u64, u64, Option<u64>)> = [(1, &one), (2, &two)]
        .iter()
        .filter_map(|(id, n)| n.hosted(&app).map(|g| (*id, g.status())))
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

/// `internal/cluster-key` is reached without the cluster secret (a node of the
/// next release has none yet), so it judges the request alone, and never
/// answers with the key: it delivers it to the address the cluster has for the
/// node id asked about. Asking under another node's id, another cluster's, an
/// unknown or a removed one gets the asker nothing. A data directory whose
/// wrapped key another K_r cannot open stops the node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_cluster_key_goes_only_to_the_address_of_a_node_the_cluster_knows() {
    use calimero_node::cluster_key::Request;

    let mut c = Cluster::start(3).await;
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
