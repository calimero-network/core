//! App calls across leader changes: no rerun after a change, keyless calls run
//! once, and a node past its request bound.

use super::*;

/// Deploy `wasm` as a new app owned by `cl`; answers (app id, context id).
/// Entries the running nodes appended that applied as conflicts.
fn conflicts(c: &Cluster) -> u64 {
    c.nodes
        .iter()
        .flatten()
        .map(|r| r.node.conflicts.load(std::sync::atomic::Ordering::Relaxed))
        .sum()
}

/// A new leader's blank entry, like a membership entry, changes no app
/// state. A build's base counted them while `apply` compared it with the last
/// app entry, so the first call after every leader change (and the init after
/// the group formed) applied as a conflict and ran again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_call_after_a_leader_change_commits_without_a_rerun() {
    let mut c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _r = alice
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
    let after_init = conflicts(&c);

    let leader = c.app_leader(&app).unwrap();
    c.stop(leader).await;
    let before = conflicts(&c);
    let other = (0..3).find(|i| *i != leader).unwrap();
    let alice_other = c.client(other);
    let _s = alice_other.sign_in(&mut alice_pk).await.unwrap();
    let mut done = false;
    for _ in 0..40 {
        if alice_other
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "a", "value": "2" })),
                None,
                None,
                None,
            )
            .await
            .is_ok()
        {
            done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(done, "no write after the leader change");
    assert_eq!(
        conflicts(&c),
        before,
        "the first call after the leader change applied as a conflict"
    );
    assert_eq!(
        after_init, 0,
        "the init or the first call applied as a conflict"
    );
}

/// The client gives every call a key of its own (resent unchanged on a
/// 503), so two calls made without one are two calls, never one replayed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn calls_without_a_key_each_run_once() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 1, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let a = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let b = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        b.index > a.index,
        "the second call ran: {} then {}",
        a.index,
        b.index
    );
    let again = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "2" })),
            Some("mine"),
            None,
            None,
        )
        .await
        .unwrap();
    // The same key with the same call is answered once (another call under it is
    // `409 IDEMPOTENCY_KEY_REUSED`: component_cluster::calls).
    let replay = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "2" })),
            Some("mine"),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(replay.index, again.index, "a given key is answered once");
}

/// A node past its bound of client requests at once (`Config::max_inflight_requests`)
/// answers `503` at once rather than queueing: some of many requests sent
/// together are refused that way, and nothing else. Calls, which the client
/// sends again on a `503`, all commit, and the cluster's own traffic (Raft,
/// forwards) is never refused, so its groups keep their leaders and the writes
/// replicate ([core performance](https://github.com/calimero-network/core/blob/master/docs/design/core-performance.md)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_past_its_request_bound_answers_503_and_calls_go_through() {
    let c = Cluster::start_with(3, |cfg| cfg.max_inflight_requests = 2).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let session = alice.session().await.unwrap();
    let clients: Vec<Client> = (0..32).map(|_| c.client(0)).collect();
    for cl in &clients {
        cl.use_session(without_refresh(session.clone())).await;
    }
    let answers = futures_util::future::join_all(clients.iter().map(|cl| cl.auth().me())).await;
    let refused = answers.iter().filter(|a| a.is_err()).count();
    assert!(
        refused > 0,
        "32 requests at once on a node that serves 2 refuse some"
    );
    for a in answers.iter().filter_map(|a| a.as_ref().err()) {
        assert!(a.to_string().starts_with("503"), "only 503s: {a}");
    }
    let calls = futures_util::future::join_all(clients.iter().enumerate().map(|(i, cl)| {
        let app = app.clone();
        async move {
            cl.apps()
                .call(
                    &app,
                    "set",
                    Some(json!({ "key": format!("k{i}"), "value": "v" })),
                    None,
                    None,
                    None,
                )
                .await
        }
    }))
    .await;
    for (i, call) in calls.iter().enumerate() {
        assert!(call.is_ok(), "call {i}: {:?}", call.as_ref().err());
    }
}
