//! Calls that carry a byte body, through the files fixture: the body is stored on the app's
//! replicas before the method runs, `files::body()` answers its ref, and a method that does not
//! keep the ref lets the node collect the bytes.

use super::*;

use calimero_node::component::{CallBody, FileMark};

/// The bytes the call route takes in one request.
const BODY_MAX: usize = 16 * MIB;

impl Fixture {
    async fn body_call(
        &self,
        via: usize,
        method: &str,
        key: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<calimero_client::types::MethodResult, Box<calimero_client::Error>> {
        self.clients[via]
            .call_with_body(&self.app, method, &json!({}), key, bytes)
            .await
            .map_err(Box::new)
    }
}

fn code(e: &calimero_client::Error) -> (u16, String) {
    match e {
        calimero_client::Error::Api { status, code, .. } => (*status, code.clone()),
        other => panic!("{other:?}"),
    }
}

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
    let by = g.read_local(|m, _| {
        m.state.component.blobs.records[&raw]
            .file
            .clone()
            .unwrap()
            .uploader
    });
    assert_eq!(by, Some(account), "the record names who uploaded the body");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_without_a_body_sees_none() {
    let f = start().await;
    let r = f.clients[0]
        .apps()
        .call(&f.app, "putBody", Some(json!({})), None, None)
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
async fn without_a_majority_the_call_is_unavailable_logs_nothing_and_keeps_its_key() {
    let f = start().await;
    let leader = f.leader();
    let (before, applied) = (f.blob_counts(), f.applied());
    for i in (0..3).filter(|i| *i != leader) {
        f.node(i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let bytes = stream(50_000, 6);
    let e = f
        .body_call(leader, "putBody", Some("k1"), bytes.clone())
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retried_call_replays_and_charges_the_body_once() {
    let f = start().await;
    let bytes = stream(20_000, 7);
    let first = f
        .body_call(1, "putBody", Some("k2"), bytes.clone())
        .await
        .unwrap();
    let again = f.body_call(2, "putBody", Some("k2"), bytes).await.unwrap();
    assert_eq!((first.index, &first.result), (again.index, &again.result));
    assert_eq!(f.charged().await, 20_000);
    f.until("one file, marked on three replicas", || f.marks() == 3)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_calls_with_the_same_body_charge_and_record_it_once() {
    let f = start().await;
    let bytes = stream(20_000, 21);
    let (a, b) = tokio::join!(
        f.body_call(1, "putBody", Some("ka"), bytes.clone()),
        f.body_call(2, "putBody", Some("kb"), bytes),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.result, b.result, "both answer the one content id");
    f.until("one file, marked on three replicas", || f.marks() == 3)
        .await;
    f.until_charged(20_000).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_past_the_quota_is_refused_and_logs_nothing() {
    let f = start().await;
    f.set_file_quota(10_000).await;
    let (before, applied) = (f.blob_counts(), f.applied());
    let e = f
        .body_call(1, "putBody", None, stream(20_000, 8))
        .await
        .unwrap_err();
    assert_eq!(code(&e), (429, "QUOTA_EXCEEDED".to_owned()));
    assert_eq!(
        (f.blob_counts(), f.applied(), f.marks()),
        (before, applied, 0)
    );
    assert_eq!(f.charged().await, 0);

    let _ok = f
        .body_call(1, "putBody", None, stream(6_000, 9))
        .await
        .unwrap();
    let e = f
        .body_call(2, "putBody", None, stream(6_000, 10))
        .await
        .unwrap_err();
    assert_eq!(code(&e), (429, "QUOTA_EXCEEDED".to_owned()));
    assert_eq!(f.charged().await, 6_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_the_method_ignores_is_collected_after_the_hold() {
    let f = start().await;
    let r = f
        .body_call(1, "dropBody", None, stream(30_000, 11))
        .await
        .unwrap();
    let id = r.result.as_str().unwrap().to_owned();
    f.until_charged(30_000).await;
    let _cached = f.segments_of(&id);
    let _index = f.pass_the_idle_time().await;
    f.until("the app forgets the body", || !f.recorded_anywhere(&id))
        .await;
    f.wait_gone(&id).await;
    f.until_charged(8).await;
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
async fn a_spent_key_with_another_body_replays_the_first_and_stores_nothing() {
    let f = start().await;
    let first = f
        .body_call(1, "putBody", Some("k3"), stream(20_000, 13))
        .await
        .unwrap();
    let (before, applied) = (f.blob_counts(), f.applied());
    let again = f
        .body_call(2, "putBody", Some("k3"), stream(30_000, 14))
        .await
        .unwrap();
    assert_eq!((first.index, &first.result), (again.index, &again.result));
    assert_eq!(f.blob_counts(), before, "the second body was not stored");
    assert_eq!(f.applied(), applied);
    assert_eq!(f.charged().await, 20_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_caller_has_a_bounded_number_of_bodies_in_flight() {
    let f = start().await;
    let leader = f.leader();
    f.node(leader)
        .set_upload_complete_wait(Duration::from_secs(4));
    for i in (0..3).filter(|i| *i != leader) {
        f.node(i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let held = |seed| f.body_call(leader, "putBody", None, stream(10_000, seed));
    let third = async {
        tokio::time::sleep(Duration::from_millis(800)).await;
        f.body_call(leader, "putBody", None, stream(10_000, 30))
            .await
    };
    let (one, two, three) = tokio::join!(held(20), held(21), third);
    assert_eq!(
        code(&three.unwrap_err()),
        (429, "TOO_MANY_BODIES".to_owned())
    );
    for refused in [one, two] {
        assert_eq!(code(&refused.unwrap_err()).0, 503);
    }
    assert_eq!((f.charged().await, f.marks()), (0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pending_bytes_budget_bounds_bodies_and_is_given_back() {
    let f = start().await;
    let leader = f.leader();
    let node = f.node(leader);
    node.limit_pending_file_bytes(1_000);
    let applied = f.applied();
    let e = f
        .body_call(leader, "putBody", None, stream(10_000, 31))
        .await
        .unwrap_err();
    assert_eq!(code(&e), (503, "BYTES_UNAVAILABLE".to_owned()), "{e}");
    assert_eq!((f.applied(), f.charged().await), (applied, 0));
    assert_eq!(node.pending_file_bytes_left(), 1_000);
}

/// Alice owns an app of a shared organization, and bob (a member) can call it.
async fn shared_app(f: &Fixture) -> (calimero_client::Client, String, String, String) {
    let alice = &f.clients[0];
    let (bob, mut bob_pk) = signed_up(&f.c, 1, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut pk = f.passkey.lock().await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut *pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let _s = bob.sign_in(&mut bob_pk).await;
    let bundle = alice
        .packages()
        .bundle_put(common::component("fixture-files"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "files", "bundle": bundle, "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _ok = alice
        .apps()
        .access(&app, vec![typed(json!({ "kind": "org" }))])
        .await
        .unwrap();
    (bob, bob_id, org, app)
}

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
    assert_eq!(
        by_bob.result["uploader"],
        json!(alice_id),
        "the first upload"
    );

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

/// A body that reached a node as a forwarded call, with a mark of `n`'s one segment.
fn forwarded(f: &Fixture, method: &str, account: String, mark: FileMark) -> CallRequest {
    CallRequest {
        body: Some(CallBody {
            mark,
            uploader: account.clone(),
        }),
        ..CallRequest::new(
            f.app.clone(),
            method.to_owned(),
            json!({ "len": "10", "seed": "1" }),
            Caller::Account { account },
        )
    }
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
        scope: None,
        content_type: None,
    };
    // A method without the flag: the leader refuses a body the receiving node let through.
    let e = f
        .node(follower)
        .call_component(&forwarded(&f, "putFile", account.clone(), sound.clone()))
        .await
        .unwrap_err();
    assert_eq!(e.code, "NO_BODY_EXPECTED", "{e}");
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
    let app = f.node(old).sys(|s| s.apps[&f.app].clone());
    let bytes = stream(30_000, 60);
    let mark = f
        .node(old)
        .store_body(&app, axum::body::Bytes::from(bytes), &account)
        .await
        .unwrap();
    assert_eq!(f.charged().await, 0, "stored bodies are not charged");

    f.c.stop(old).await;
    let new = f.until_leader_is_not(old).await;
    let req = CallRequest {
        body: Some(CallBody {
            mark: mark.clone(),
            uploader: account.clone(),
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
