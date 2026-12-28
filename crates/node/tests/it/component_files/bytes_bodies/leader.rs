//! A body that reaches the leader as a forwarded call, and the hold it keeps meanwhile.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_is_attributed_to_its_caller_and_a_removed_member_cannot_send_one() {
    let f = start().await;
    let (bob, bob_id, org, app) = shared_app(&f).await;
    let alice_id = f.account().await;
    let same = stream(25_000, 40);
    let by_alice = f.clients[0]
        .call_with_body(&app, "bodyOwner", &json!({}), None, same.clone())
        .await
        .unwrap();
    assert_eq!(by_alice.result["caller"], json!(alice_id));
    let by_bob = bob
        .call_with_body(&app, "bodyOwner", &json!({}), None, same.clone())
        .await
        .unwrap();
    assert_eq!(by_bob.result["caller"], json!(bob_id), "the call's caller");

    let _ok = f.clients[0]
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut *f.passkey.lock().await))
        .await
        .unwrap();
    let before = (f.blob_counts(), f.marks());
    let e = bob
        .call_with_body(&app, "bodyOwner", &json!({}), None, stream(25_000, 41))
        .await
        .unwrap_err();
    assert!(matches!(code(&e).0, 401 | 403 | 404), "{e}");
    assert_eq!((f.blob_counts(), f.marks()), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_leader_judges_a_forwarded_body_itself() {
    let f = start().await;
    let follower = (f.leader() + 1) % 3;
    let account = f.account().await;
    let (applied, before) = (f.applied(), f.blob_counts());
    let segment = [7u8; 32];
    let sound = FileMark {
        id: hex::encode(calimero_node::files::file_id(&[segment])),
        size: 10,
        sha256: calimero_log::Bytes(vec![1; 32]),
        segments: vec![hex::encode(segment)],
        content_type: None,
    };
    // A method without the flag: the leader refuses a body the receiving node let through.
    let e = f
        .node(follower)
        .call_component(&forwarded(&f, "putFile", account.clone(), sound.clone()))
        .await
        .unwrap_err();
    assert_eq!(e.code, "NO_BODY_EXPECTED", "{e}");
    // A method with it and a sound mark that no replica holds the segments of.
    let e = f
        .node(follower)
        .call_component(&forwarded(&f, "putBody", account.clone(), sound.clone()))
        .await
        .unwrap_err();
    assert_eq!(e.code, "BYTES_UNAVAILABLE", "{e}");
    // A method with it, but a mark that is not a file's.
    let broken = FileMark {
        id: "00".repeat(32),
        ..sound
    };
    let e = f
        .node(follower)
        .call_component(&forwarded(&f, "putBody", account, broken))
        .await
        .unwrap_err();
    assert_eq!(e.code, "BAD_BODY", "{e}");
    assert_eq!(
        (f.applied(), f.blob_counts(), f.charged().await),
        (applied, before, 0)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visitor_without_an_account_cannot_send_a_body() {
    let f = start().await;
    let made = f.clients[0]
        .apps()
        .public_link_create(
            &f.app,
            Some("Body"),
            None,
            Some(5),
            None,
            Some(&mut *f.passkey.lock().await),
        )
        .await
        .map(wire)
        .unwrap();
    let token = made["token"].as_str().unwrap().to_owned();
    let visitor = f.c.client(1);
    visitor
        .use_visitor(calimero_client::visitor::Visitor::new(&token, [1; 32]))
        .await;
    let before = (f.blob_counts(), f.applied(), f.marks());
    let e = visitor
        .call_with_body(&f.app, "publicBody", &json!({}), None, stream(5_000, 50))
        .await
        .unwrap_err();
    assert_eq!(code(&e).0, 403, "{e}");
    assert_eq!((f.blob_counts(), f.applied(), f.marks()), before);
    assert_eq!(f.charged().await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_change_between_storing_the_body_and_the_call_still_records_it_once() {
    let mut f = start().await;
    let (old, account) = (f.leader(), f.account().await);
    let app = f.node(old).sys(|s| s.apps.records[&f.app].clone());
    let bytes = stream(30_000, 60);
    let (mark, hold) = f
        .node(old)
        .store_body(&app, axum::body::Bytes::from(bytes), &account, None)
        .await
        .unwrap();
    assert_eq!(f.charged().await, 0, "stored bodies are not charged");

    // The hold keeps its node open: the request ends with its leader, as here.
    drop(hold);
    f.c.stop(old).await;
    let new = f.until_leader_is_not(old).await;
    let req = CallRequest {
        body: Some(CallBody {
            mark: mark.clone(),
            uploader: account.clone(),
            visitor: None,
            sources: Vec::new(),
            known: false,
        }),
        ..CallRequest::new(
            f.app.clone(),
            "putBody".to_owned(),
            json!({}),
            Caller::Account { account },
        )
    };
    let done = f.node(new).call_component(&req).await.unwrap();
    assert_eq!(done.result, json!(mark.id));
    assert!(f.holders(&mark.id).len() >= 2, "{:?}", f.holders(&mark.id));
    let usage = f.clients[new].auth().usage().await.map(wire).unwrap();
    assert_eq!(used(&usage, &f.payer().await), 30_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_the_leader_refuses_leaves_no_charge_and_no_record() {
    let f = start().await;
    let follower = (f.leader() + 1) % 3;
    let (mark, hold, account) = stored(&f, follower, stream(30_000, 70)).await;
    let e = f
        .node(follower)
        .call_component(&body_call_of(&f, "putFile", None, (mark, account)))
        .await
        .unwrap_err();
    assert_eq!(e.code, "NO_BODY_EXPECTED", "{e}");
    drop(hold);
    assert_eq!((f.charged().await, f.marks()), (0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_hosts_no_replica_forwards_a_body_the_leader_records() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let app = f.node(0).sys(|s| s.apps.records[&f.app].clone());
    let outsider = (1..=4).find(|n| !app.replicas.contains(n)).unwrap() as usize - 1;
    let account = f.account().await;
    let (mark, hold) = f
        .node(outsider)
        .store_body(
            &app,
            axum::body::Bytes::from(stream(20_000, 130)),
            &account,
            None,
        )
        .await
        .unwrap();
    let done = f
        .node(outsider)
        .call_component(&body_call_of(&f, "putBody", None, (mark.clone(), account)))
        .await
        .unwrap();
    assert_eq!(done.result, json!(mark.id));
    drop(hold);
    f.until("the body is recorded on the app's replicas", || {
        f.marks() == 3
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_leader_checks_a_forwarded_marks_size_hash_and_uploader_against_the_body() {
    let f = start().await;
    let follower = (f.leader() + 1) % 3;
    let (mark, _hold, account) = stored(&f, follower, stream(30_000, 141)).await;
    let size = FileMark {
        size: mark.size + 1,
        ..mark.clone()
    };
    let hash = FileMark {
        sha256: calimero_log::Bytes(vec![9; 32]),
        ..mark.clone()
    };
    let wrong = |mark: FileMark, uploader: &str| CallRequest {
        body: Some(CallBody {
            mark,
            uploader: uploader.to_owned(),
            visitor: None,
            sources: Vec::new(),
            known: false,
        }),
        ..CallRequest::new(
            f.app.clone(),
            "putBody".to_owned(),
            json!({}),
            Caller::Account {
                account: account.clone(),
            },
        )
    };
    for (what, req) in [
        ("size", wrong(size, &account)),
        ("hash", wrong(hash, &account)),
        ("uploader", wrong(mark.clone(), "someone-else")),
    ] {
        let e = f.node(follower).call_component(&req).await.unwrap_err();
        assert_eq!(e.code, "BAD_BODY", "{what}: {e}");
    }
    assert_eq!((f.charged().await, f.marks()), (0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_hold_dropped_outside_a_runtime_does_not_panic() {
    let f = start().await;
    let (_mark, hold, _) = stored(&f, f.leader(), stream(10_000, 140)).await;
    std::thread::spawn(move || drop(hold)).join().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hold_of_one_identical_body_never_ends_another_that_is_in_flight() {
    let f = start().await;
    let leader = f.leader();
    let bytes = stream(30_000, 73);
    let (mark_a, hold_a, account) = stored(&f, leader, bytes.clone()).await;
    let (mark_b, hold_b, _) = stored(&f, leader, bytes).await;
    assert_eq!(mark_a.id, mark_b.id);
    drop(hold_a);
    f.until("the first hold's release reached the leader", || {
        f.node(leader).open_uploads() == 1
    })
    .await;
    let on = |i: usize| f.node(i).engine.get_segment(&mark_b.segments[0]).unwrap();
    assert!((0..3).all(|i| on(i).is_some()), "the other body is intact");
    let done = f
        .node(leader)
        .call_component(&body_call_of(
            &f,
            "putBody",
            None,
            (mark_b.clone(), account),
        ))
        .await
        .unwrap();
    assert_eq!(done.result, json!(mark_b.id));
    drop(hold_b);
    f.until("the file is on every node and read back", || f.marks() == 3)
        .await;
    for i in 0..3 {
        assert!(
            f.read_on(i, &mark_b.id, done.index).await.is_ok(),
            "node {i}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identical_bodies_of_a_failing_and_a_succeeding_call_leave_the_successful_one_readable() {
    let f = start().await;
    for round in 0..4u8 {
        let bytes = stream(20_000, 80 + u64::from(round));
        let (bad, good) = tokio::join!(
            f.body_call(1, "failBody", None, bytes.clone()),
            f.body_call(2, "putBody", None, bytes),
        );
        assert!(bad.is_err());
        let good = good.unwrap();
        let id = good.result.as_str().unwrap().to_owned();
        for i in 0..3 {
            assert!(
                f.read_on(i, &id, good.index).await.is_ok(),
                "round {round} node {i}"
            );
        }
    }
}

/// The app moved by its operator onto the nodes of `target`.
async fn placed_on(f: &Fixture, leader: usize, target: &[usize]) {
    let ops = f.c.client(leader);
    ops.use_api_key("ops-secret").await;
    let nodes: Vec<u64> = target.iter().map(|i| *i as u64 + 1).collect();
    let _moved = ops
        .ops()
        .set_replicas(&f.app, nodes, Some(&common::operator_sign))
        .await
        .unwrap();
}

/// A body stored on a majority of the voters of then is stored again for those of now.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_stored_before_a_raise_needs_a_majority_of_the_new_voters() {
    let f = start_with(Cluster::start_with(3, alone).await).await;
    let leader = f.leader();
    let others: Vec<usize> = (0..3).filter(|i| *i != leader).collect();
    let (mark, _hold, account) = stored(&f, leader, stream(30_000, 150)).await;
    placed_on(&f, leader, &[leader, others[0], others[1]]).await;
    assert_eq!(f.leader(), leader);
    for i in &others {
        f.node(*i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let call = body_call_of(&f, "putBody", None, (mark.clone(), account));
    let e = f.node(leader).call_component(&call).await.unwrap_err();
    assert_eq!(e.code, "BYTES_UNAVAILABLE", "{e}");
    assert!(f.mark(leader, &mark.id).is_none(), "the call was logged");
    for i in &others {
        f.node(*i).set_peer_blobs(PeerBlobs::Accept);
    }
    let done = f.node(leader).call_component(&call).await.unwrap();
    assert_eq!(done.result, json!(mark.id));
}

/// The voters change after the call stored its body for them and before its entry is built: the
/// body is stored for those of now, or the call is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_raise_while_a_call_stores_its_body_needs_a_majority_of_the_new_voters() {
    for (seed, taken) in [(151, false), (157, true)] {
        let f = start_with(Cluster::start_with(3, alone).await).await;
        let leader = f.leader();
        let others: Vec<usize> = (0..3).filter(|i| *i != leader).collect();
        let (mark, _hold, account) = stored(&f, leader, stream(30_000, seed)).await;
        let (reached, release) = f.node(leader).hold_next_file_push();
        let call = body_call_of(&f, "putBody", None, (mark.clone(), account));
        let runs = f.node(leader).logged_runs();
        f.node(leader).never_placed(true); // so that the call pushes the body to its one voter
        let raised = async {
            reached.notified().await;
            f.node(leader).never_placed(false);
            placed_on(&f, leader, &[leader, others[0], others[1]]).await;
            for i in others.iter().filter(|_| !taken) {
                f.node(*i).set_peer_blobs(PeerBlobs::Refuse);
            }
            release.notify_one();
        };
        let (called, ()) = tokio::join!(f.node(leader).call_component(&call), raised);
        for i in &others {
            f.node(*i).set_peer_blobs(PeerBlobs::Accept);
        }
        let ran = f.node(leader).logged_runs() - runs;
        assert_eq!(ran, u64::from(taken), "the app runs once a logged call");
        if taken {
            assert_eq!(called.unwrap().result, json!(mark.id));
            assert!(f.holders(&mark.id).len() >= 2, "{:?}", f.holders(&mark.id));
        } else {
            assert_eq!(called.unwrap_err().code, "BYTES_UNAVAILABLE");
            assert!(f.mark(leader, &mark.id).is_none(), "the call was logged");
        }
    }
}

/// A call whose voters keep changing is refused as retryable once its tries are spent, without
/// running the app; its key is not spent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_whose_voters_keep_changing_ends_as_retryable_and_runs_nothing() {
    let f = start().await;
    let leader = f.leader();
    let (mark, _hold, account) = stored(&f, leader, stream(30_000, 158)).await;
    let call = body_call_of(&f, "putBody", Some("again"), (mark.clone(), account));
    let runs = f.node(leader).logged_runs();
    f.node(leader).never_placed(true);
    let e = f.node(leader).call_component(&call).await.unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"), "{e}");
    assert!(e.message.contains("could not be logged in time"), "{e}");
    assert_eq!(f.node(leader).logged_runs(), runs, "the app ran");
    f.node(leader).never_placed(false);
    let done = f.node(leader).call_component(&call).await.unwrap();
    assert_eq!(done.result, json!(mark.id));
    assert_eq!(f.node(leader).logged_runs(), runs + 1);
}

/// The replicas that took a body need not include the one the call came to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_that_did_not_get_the_body_passes_the_call_on() {
    let f = start().await;
    let via = (f.leader() + 1) % 3;
    f.node(via).set_peer_blobs(PeerBlobs::Refuse);
    let sent = f.body_call_once(via, "putBody", None, stream(30_000, 154));
    let id = sent.await.unwrap().result.as_str().unwrap().to_owned();
    assert!(f.mark(f.leader(), &id).is_some());
}

/// A stranger is told there is no such app while the group has a majority. A replica left alone
/// cannot catch up: it judges no caller, and answers a member and a stranger alike with `code`,
/// that the call is to be tried again.
async fn a_replica_left_alone_judges_no_one(leads: bool, code: &str) {
    let mut f = start().await;
    let old = f.leader();
    let via = (old + 1) % 3;
    let (mark, hold, account) = stored(&f, old, stream(30_000, 155)).await;
    let call = CallRequest {
        sys_index: Some(0),
        ..body_call_of(&f, "putBody", None, (mark, account))
    };
    let mut strangers = call.clone();
    strangers.caller = Caller::Account {
        account: "stranger".to_owned(),
    };
    let refused = f.node(via).call_component(&strangers).await.unwrap();
    assert_eq!(refused.error, json!("no such app"));
    drop(hold);
    if leads {
        lead_on(&f, old, via).await;
    } else {
        // Else it may be elected between the two crashes, and lead without a majority.
        let raft = f.node(via).hosted(&f.app).unwrap().raft();
        raft.runtime_config().elect(false);
    }
    let runs = f.node(via).logged_runs();
    for i in (0..3).filter(|i| *i != via) {
        f.c.crash(i).await;
    }
    for call in [strangers, call] {
        let e = f.node(via).call_component(&call).await.unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (503, code), "{e}");
    }
    assert_eq!(f.node(via).logged_runs(), runs, "the app ran");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_without_a_leader_judges_no_one_and_refuses_as_retryable() {
    a_replica_left_alone_judges_no_one(false, "UNAVAILABLE").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_without_a_majority_judges_no_one_and_refuses_as_retryable() {
    a_replica_left_alone_judges_no_one(true, "NOT_CAUGHT_UP").await;
}

/// A leader that has not got the body and is given it by no one runs nothing without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_without_the_body_does_not_run_the_call() {
    let f = start().await;
    let old = f.leader();
    let new = (old + 1) % 3;
    f.node(new).set_peer_blobs(PeerBlobs::Refuse);
    let (mark, _hold, account) = stored(&f, old, stream(30_000, 156)).await;
    lead_on(&f, old, new).await;
    let call = body_call_of(&f, "putBody", None, (mark, account));
    let e = f.node(new).call_component(&call).await.unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (503, "BYTES_UNAVAILABLE"));
    assert_eq!(f.marks(), 0, "the call was logged");
}

/// The old leader stored a call's body and cannot propose it any more: the new one, which holds it
/// too, stores it on a majority itself or refuses the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_change_before_the_proposal_confirms_no_body_the_new_leader_did_not_store() {
    let f = start().await;
    let old = f.leader();
    let (via, new) = ((old + 1) % 3, (old + 2) % 3);
    f.node(via).set_peer_blobs(PeerBlobs::Refuse);
    let (mark, _hold, account) = stored(&f, old, stream(30_000, 152)).await;
    let call = body_call_of(&f, "putBody", Some("moved"), (mark.clone(), account));
    lead_on(&f, old, new).await;
    f.node(old).set_peer_blobs(PeerBlobs::Refuse);
    let e = f.node(via).call_component(&call).await.unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (503, "BYTES_UNAVAILABLE"));
    assert_eq!(f.marks(), 0, "the call was logged");

    for i in [old, via] {
        f.node(i).set_peer_blobs(PeerBlobs::Accept);
    }
    let done = f.node(via).call_component(&call).await.unwrap();
    assert_eq!(done.result, json!(mark.id));
}

/// The leader changes while it stores the body a follower was sent, and drops the upload: the call
/// is to be tried again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_change_while_a_body_is_stored_is_answered_as_retryable() {
    let f = start().await;
    let old = f.leader();
    let (via, new) = ((old + 1) % 3, (old + 2) % 3);
    let bytes = stream(30_000, 153);
    let (reached, release) = f.node(old).hold_next_file_push();
    let changed = async {
        reached.notified().await;
        lead_on(&f, old, new).await;
        let lost = format!("internal/upload/{}/any/{}", f.app, "A".repeat(22));
        let asked = answer_as_node(&f, via, old, reqwest::Method::DELETE, &lost, Vec::new());
        assert_eq!(asked.await.0, 421, "the old leader drops its uploads");
        release.notify_one();
    };
    let call = f.body_call_once(via, "putBody", Some("moved"), bytes.clone());
    let (called, ()) = tokio::join!(call, changed);
    let e = called.unwrap_err();
    assert_eq!(code(&e), (503, "BYTES_UNAVAILABLE".to_owned()), "{e}");
    let done = f.body_call(via, "putBody", Some("moved"), bytes).await;
    let id = done.unwrap().result.as_str().unwrap().to_owned();
    assert!(f.holders(&id).len() >= 2, "{:?}", f.holders(&id));
}

/// The leader answers for an upload that never was, is another account's or ended with one and the
/// same `404`: only the node that began the body's upload makes it retryable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_the_leader_does_not_hold_for_the_caller_is_unknown() {
    use reqwest::Method;

    let f = start().await;
    let (leader, account) = (f.leader(), f.account().await);
    let peer = (leader + 1) % 3;
    let ask = |method, path: String, body| {
        let f = &f;
        async move { answer_as_node(f, peer, leader, method, &path, body).await }
    };
    let begin = format!("internal/upload-begin-body/{}/{account}/1000", f.app);
    let (status, begun) = ask(Method::POST, begin, Vec::new()).await;
    assert_eq!(status, 200, "{begun}");
    let begun: Value = serde_json::from_str(&begun).unwrap();
    let id = begun["uploadId"].as_str().unwrap();
    let part = |of: &str, id: &str| format!("internal/upload/{}/{of}/{id}/0", f.app);

    let never = ask(
        Method::PUT,
        part(&account, &"A".repeat(22)),
        stream(1000, 1),
    )
    .await;
    assert_eq!(never.0, 404, "{}", never.1);
    assert!(never.1.contains("UPLOAD_UNKNOWN"), "{}", never.1);
    let of_another = ask(Method::PUT, part("another", id), stream(1000, 1)).await;
    assert_eq!(of_another, never);
    let taken = ask(Method::PUT, part(&account, id), stream(1000, 1)).await;
    assert_eq!(taken.0, 200, "{}", taken.1);
    let aborted = format!("internal/upload/{}/{account}/{id}", f.app);
    assert_eq!(ask(Method::DELETE, aborted, Vec::new()).await.0, 200);
    let ended = ask(Method::PUT, part(&account, id), stream(1000, 1)).await;
    assert_eq!(ended, never);
}

/// The app's leadership moved from `old` to `new`, and `old` knows it.
async fn lead_on(f: &Fixture, old: usize, new: usize) {
    let to = new as u64 + 1;
    let followed = || f.node(old).hosted(&f.app).unwrap().status().leader == Some(to);
    // A voter slow to take the lead may lose it to an election: whoever leads then is asked.
    let wait = crate::harness::poll::EVENTUALLY;
    crate::harness::poll::eventually(wait, "the next leader", || async {
        let leader = f.c.app_leader(&f.app).ok_or("no leader")?;
        if leader != new {
            let g = f.node(leader).hosted(&f.app).unwrap();
            let soon = calimero_log::testing::soon();
            let term = g.transfer_leader(to, soon).await;
            let led = g
                .led_by_another(term.map_err(|e| e.to_string())?, soon)
                .await;
            let _by = led.map_err(|e| e.to_string())?;
        }
        let leads = f.c.app_leader(&f.app) == Some(new) && followed();
        leads.then_some(()).ok_or_else(|| "not yet".to_owned())
    })
    .await;
}
