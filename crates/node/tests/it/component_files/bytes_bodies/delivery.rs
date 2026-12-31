//! A call that carries a byte body reaches the method, is refused when it should be, and leaves no trace when it fails.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_sent_to_a_follower_reaches_the_method_and_reads_back_on_another_node() {
    let f = start().await;
    let follower = (f.leader() + 1) % 3;
    let bytes = stream(100_000, 5);
    let r = f
        .body_call(follower, "putBody", None, bytes.clone())
        .await
        .unwrap();
    let id = r
        .result
        .as_str()
        .expect("the method answers the body's ref")
        .to_owned();
    assert!(f.holders(&id).len() >= 2, "held by {:?}", f.holders(&id));
    for i in 0..3 {
        let read = f.read_on(i, &id, r.index).await.unwrap();
        assert_eq!(
            read,
            json!({ "size": bytes.len().to_string(), "sha256": sha256_hex(&bytes) }),
            "node {i}"
        );
    }
    let account = f.account().await;
    let g = f.node(f.leader()).hosted(&f.app).unwrap();
    let raw = <[u8; 32]>::try_from(hex::decode(&id).unwrap()).unwrap();
    let by = g.read_local(|m, _| m.state.component.blobs.records[&raw].file.uploader.clone());
    assert_eq!(by, Some(account), "the record names who uploaded the body");
}

/// The leader stores a body on the replicas once, whichever node the call came to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_is_sent_to_each_replica_once() {
    let f = start().await;
    let puts = || (0..3).map(|i| f.node(i).blob_puts_seen()).sum::<u64>();
    for (n, via) in [f.leader(), (f.leader() + 1) % 3].into_iter().enumerate() {
        let before = puts();
        let bytes = stream(30_000, 160 + n as u64);
        let _kept = f.body_call(via, "putBody", None, bytes).await.unwrap();
        assert_eq!(puts() - before, 2, "through node {via}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_without_a_body_sees_none() {
    let f = start().await;
    let r = f.clients[0]
        .apps()
        .call(&f.app, "putBody", Some(json!({})), None, None, None)
        .await
        .unwrap();
    assert!(r.result.is_null(), "{}", r.result);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_method_that_does_not_take_a_body_refuses_it_and_stores_nothing() {
    let f = start().await;
    let (before, applied) = (f.blob_counts(), f.applied());
    // A call, and a view: neither marks `accepts_body`.
    for method in ["putFile", "readFile", "noSuchMethod"] {
        let e = f
            .body_call(1, method, None, stream(1000, 1))
            .await
            .unwrap_err();
        assert_eq!(code(&e), (400, "NO_BODY_EXPECTED".to_owned()), "{method}");
    }
    assert_eq!(f.blob_counts(), before);
    assert_eq!(f.applied(), applied);
    assert_eq!((f.marks(), f.charged().await), (0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_over_sixteen_mib_is_refused() {
    let f = start().await;
    let (before, applied) = (f.blob_counts(), f.applied());
    let ok = f
        .body_call(1, "dropBody", None, stream(BODY_MAX, 3))
        .await
        .unwrap();
    assert!(ok.result.is_string());
    let e = f
        .body_call(1, "dropBody", None, stream(BODY_MAX + 1, 4))
        .await
        .unwrap_err();
    assert_eq!(code(&e), (413, "TOO_LARGE".to_owned()));
    assert_eq!(f.applied(), applied + 1, "the 16 MiB body's call only");
    assert_ne!(f.blob_counts(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_oversize_body_is_refused_before_the_caller_is_judged() {
    let f = start().await;
    let stranger = f.c.client(1);
    let e = stranger
        .call_with_body(
            &f.app,
            "putBody",
            &json!({}),
            None,
            stream(BODY_MAX + 1, 15),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), (413, "TOO_LARGE".to_owned()), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_the_call_gate_refuses_stores_nothing() {
    let f = start().await;
    let before = (f.blob_counts(), f.marks(), f.charged().await);

    let (_id, key) = f.clients[0]
        .auth()
        .apikey_create(
            typed(json!({ "readOnly": true, "apps": [f.app] })),
            Some(&mut *f.passkey.lock().await),
        )
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = f.c.client(2);
    agent.use_api_key(&key).await;
    let e = agent
        .call_with_body(&f.app, "putBody", &json!({}), None, stream(5000, 1))
        .await
        .unwrap_err();
    assert_eq!(code(&e).0, 403, "{e}");

    let stranger = f.c.client(1);
    let e = stranger
        .call_with_body(&f.app, "putBody", &json!({}), None, stream(5000, 2))
        .await
        .unwrap_err();
    assert_eq!(code(&e).0, 401, "{e}");
    assert_eq!((f.blob_counts(), f.marks(), f.charged().await), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_method_that_fails_leaves_no_charge_and_no_record() {
    let f = start().await;
    let before = f.blob_counts();
    let e = f
        .body_call(1, "failBody", None, stream(40_000, 12))
        .await
        .unwrap_err();
    assert_eq!(code(&e), (422, "APP_ERROR".to_owned()), "{e}");
    assert_eq!((f.charged().await, f.marks()), (0, 0));
    f.until("the failed call's bytes are swept", || {
        f.sweep_past_grace();
        f.blob_counts() == before
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_body_is_one_segment_and_round_trips() {
    let f = start().await;
    let r = f.body_call(1, "putBody", None, Vec::new()).await.unwrap();
    let id = r.result.as_str().unwrap().to_owned();
    assert_eq!(
        f.read_on(0, &id, r.index).await.unwrap(),
        json!({ "size": "0", "sha256": sha256_hex(&[]) })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_a_majority_the_call_is_unavailable_logs_nothing_and_keeps_its_key() {
    let f = start().await;
    let leader = f.leader();
    let (before, applied) = (f.blob_counts(), f.applied());
    f.node(leader).set_upload_complete_wait(SHORT_WAIT);
    f.node(leader).set_upload_op_wait(SHORT_WAIT);
    for i in (0..3).filter(|i| *i != leader) {
        f.node(i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let bytes = stream(50_000, 6);
    let e = f
        .body_call_once(leader, "putBody", Some("k1"), bytes.clone())
        .await
        .unwrap_err();
    assert_eq!(code(&e), (503, "BYTES_UNAVAILABLE".to_owned()));
    assert_eq!(f.applied(), applied, "nothing was logged");
    assert_eq!(f.charged().await, 0);
    f.until("the bytes of the refused call are gone", || {
        f.sweep_past_grace();
        f.blob_counts() == before
    })
    .await;

    for i in 0..3 {
        f.node(i).set_peer_blobs(PeerBlobs::Accept);
    }
    let r = f
        .body_call(leader, "putBody", Some("k1"), bytes)
        .await
        .unwrap();
    assert!(r.index > applied && r.result.is_string());
}
