//! Calls that carry a byte body, through the files fixture: the body is stored on the app's
//! replicas before the method runs, `files::body()` answers its ref, and a method that does not
//! keep the ref lets the node collect the bytes.

use super::*;

use calimero_client::Request;
use calimero_node::component::{CallBody, FileMark};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::Method;

/// The bytes the call route takes in one request.
pub(super) const BODY_MAX: usize = 16 * MIB;
/// How long a leader that cannot reach a majority holds a body before it answers 503.
const SHORT_WAIT: Duration = Duration::from_secs(2);
/// A body that fails its call, what an unkept body counts as (a whole segment), and the unkept
/// bytes a node lets an account send: sixteen bodies.
const WASTED_BODY: usize = 256 << 10;
const COUNTED: u64 = calimero_node::files::PART_BYTES as u64;
const UNUSED_CAP: u64 = 16 * COUNTED;

impl Fixture {
    pub(super) async fn body_call(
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

    /// A `putBody` call whose body is sent as `content_type`.
    async fn typed_body_call(
        &self,
        via: usize,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> calimero_client::types::MethodResult {
        let args = calimero_identity::b64url(b"{}");
        let req = Request::new(Method::POST, format!("apps/{}/methods/putBody", self.app))
            .bytes(content_type.to_owned(), bytes)
            .header(
                HeaderName::from_static("x-calimero-args"),
                HeaderValue::from_str(&args).unwrap(),
            );
        let sent = self.clients[via].transport().json(req).await.unwrap();
        serde_json::from_value(sent).unwrap()
    }

    /// The content type the app and every node's record of file `id` give it.
    async fn type_everywhere(&self, id: &str, index: u64) -> (Option<String>, Vec<Option<String>>) {
        let r = self.clients[0]
            .apps()
            .view(
                &self.app,
                "typeOf",
                Some(json!({ "id": id })),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
            .unwrap();
        let in_app = r
            .result
            .as_str()
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let mut on_nodes = Vec::new();
        for i in 0..3 {
            applied_on(self, i, index).await;
            on_nodes.push(self.mark(i, id).unwrap().file.unwrap().content_type);
        }
        (in_app, on_nodes)
    }

    /// [`Self::body_call`] sent once: a `503` is the answer, not a reason for the client to wait
    /// and send it again.
    async fn body_call_once(
        &self,
        via: usize,
        method: &str,
        key: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<calimero_client::types::MethodResult, Box<calimero_client::Error>> {
        let args = calimero_identity::b64url(b"{}");
        let mut req = Request::new(Method::POST, format!("apps/{}/methods/{method}", self.app))
            .bytes("application/octet-stream", bytes)
            .header(
                HeaderName::from_static("x-calimero-args"),
                HeaderValue::from_str(&args).unwrap(),
            );
        if let Some(key) = key {
            req = req.header(
                HeaderName::from_static("idempotency-key"),
                HeaderValue::from_str(key).unwrap(),
            );
        }
        let sent = self.clients[via].transport().json(req).await;
        sent.map(|v| serde_json::from_value(v).unwrap())
            .map_err(Box::new)
    }
}

pub(super) fn code(e: &calimero_client::Error) -> (u16, String) {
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
async fn a_spent_key_answers_only_the_body_it_was_spent_on() {
    let f = start().await;
    let bytes = stream(20_000, 13);
    let first = f
        .body_call(1, "putBody", Some("k3"), bytes.clone())
        .await
        .unwrap();
    let (before, applied) = (f.blob_counts(), f.applied());
    let again = f.body_call(2, "putBody", Some("k3"), bytes).await.unwrap();
    assert_eq!((first.index, &first.result), (again.index, &again.result));

    let other = f
        .body_call(2, "putBody", Some("k3"), stream(30_000, 14))
        .await
        .unwrap_err();
    assert_eq!(
        code(&other),
        (409, "KEY_BODY_MISMATCH".to_owned()),
        "{other}"
    );
    let none = f.clients[2]
        .apps()
        .call(&f.app, "putBody", Some(json!({})), Some("k3"), None)
        .await
        .unwrap_err();
    assert!(none.to_string().contains("KEY_BODY_MISMATCH"), "{none}");
    assert_eq!(f.blob_counts(), before, "the second body was not stored");
    assert_eq!(f.applied(), applied);
    assert_eq!(f.charged().await, 20_000);

    let _bare = f.clients[1]
        .apps()
        .call(&f.app, "putBody", Some(json!({})), Some("k4"), None)
        .await
        .unwrap();
    let late = f
        .body_call(1, "putBody", Some("k4"), stream(10_000, 15))
        .await
        .unwrap_err();
    assert_eq!(code(&late), (409, "KEY_BODY_MISMATCH".to_owned()), "{late}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_caller_has_a_bounded_number_of_bodies_in_flight() {
    let f = start().await;
    let leader = f.leader();
    f.node(leader).set_upload_complete_wait(SHORT_WAIT);
    f.node(leader).set_upload_op_wait(SHORT_WAIT);
    for i in (0..3).filter(|i| *i != leader) {
        f.node(i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let held = |seed| f.body_call_once(leader, "putBody", None, stream(10_000, seed));
    let third = async {
        tokio::time::sleep(SHORT_WAIT / 2).await;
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
        .body_call_once(leader, "putBody", None, stream(10_000, 31))
        .await
        .unwrap_err();
    assert_eq!(code(&e), (503, "BYTES_UNAVAILABLE".to_owned()), "{e}");
    assert_eq!((f.applied(), f.charged().await), (applied, 0));
    assert_eq!(node.pending_file_bytes_left(), 1_000);
}

/// Alice owns an app of a shared organization, and bob (a member) can call it.
pub(super) async fn shared_app(f: &Fixture) -> (calimero_client::Client, String, String, String) {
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

/// A body stored on `node` as the call API stores it: its mark, the hold, the account.
async fn stored(f: &Fixture, node: usize, bytes: Vec<u8>) -> (FileMark, Box<dyn Send>, String) {
    let account = f.account().await;
    let app = f.node(node).sys(|s| s.apps[&f.app].clone());
    let (mark, hold) = f
        .node(node)
        .store_body(&app, axum::body::Bytes::from(bytes), &account, None)
        .await
        .unwrap();
    (mark, Box::new(hold), account)
}

fn body_call_of(
    f: &Fixture,
    method: &str,
    key: Option<&str>,
    body: (FileMark, String),
) -> CallRequest {
    let (mark, uploader) = body;
    CallRequest {
        idempotency_key: key.map(str::to_owned),
        body: Some(CallBody {
            mark,
            uploader: uploader.clone(),
        }),
        ..CallRequest::new(
            f.app.clone(),
            method.to_owned(),
            json!({}),
            Caller::Account { account: uploader },
        )
    }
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
async fn a_replayed_key_charges_and_records_nothing_for_the_body_it_came_with() {
    let f = start().await;
    let first = f
        .body_call(1, "putBody", Some("kr"), stream(20_000, 71))
        .await
        .unwrap();
    let id = first.result.as_str().unwrap().to_owned();
    f.until("one file, marked on three replicas", || f.marks() == 3)
        .await;
    let (mark, hold, account) = stored(&f, 1, stream(25_000, 72)).await;
    let other = f
        .node(1)
        .call_component(&body_call_of(&f, "putBody", Some("kr"), (mark, account)))
        .await
        .unwrap_err();
    assert_eq!(other.code, "KEY_BODY_MISMATCH", "{other}");
    drop(hold);
    assert_eq!((f.charged().await, f.marks()), (20_000, 3));

    let (mark, hold, account) = stored(&f, 1, stream(20_000, 71)).await;
    let same = f
        .node(1)
        .call_component(&body_call_of(&f, "putBody", Some("kr"), (mark, account)))
        .await
        .unwrap();
    assert_eq!(same.index, first.index);
    drop(hold);
    f.until("the replay's hold is released", || {
        f.node(1).open_uploads() == 0 && f.node(f.leader()).open_uploads() == 0
    })
    .await;
    assert_eq!(f.holders(&id).len(), 3, "the recorded body stays");
    assert_eq!((f.charged().await, f.marks()), (20_000, 3));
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bodies_in_flight_take_no_upload_session_slots() {
    let f = start().await;
    let leader = f.leader();
    let (_a, _hold_a, _) = stored(&f, leader, stream(10_000, 90)).await;
    let (_b, _hold_b, _) = stored(&f, leader, stream(10_000, 91)).await;
    let mut open = Vec::new();
    for _ in 0..4 {
        open.push(f.begun(1, 1_000).await);
    }
    let (status, code, _) = refusal(f.begin(1, 1_000).await.unwrap_err());
    assert_eq!((status, code.as_str()), (429, "TOO_MANY_UPLOADS"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_keys_of_one_account_share_one_body_budget() {
    let f = start().await;
    let leader = f.leader();
    let account = f.account().await;
    let app = f.node(leader).sys(|s| s.apps[&f.app].clone());
    let mut held = Vec::new();
    for (key, seed) in [("k1", 110), ("k2", 111)] {
        let who = format!("{account}#{key}");
        let body = axum::body::Bytes::from(stream(10_000, seed));
        held.push(
            f.node(leader)
                .store_body(&app, body, &who, None)
                .await
                .unwrap(),
        );
    }
    let who = format!("{account}#k3");
    let body = axum::body::Bytes::from(stream(10_000, 112));
    let e = f
        .node(leader)
        .store_body(&app, body, &who, None)
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, "TOO_MANY_BODIES", "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bodies_whose_calls_are_still_running_take_none_of_the_pending_budget() {
    let f = start().await;
    let leader = f.leader();
    let node = f.node(leader);
    let app = node.sys(|s| s.apps[&f.app].clone());
    let before = node.pending_file_bytes_left();
    // As many as the app may have in flight: seven empty and one of a whole segment.
    let mut held = Vec::new();
    for i in 0..8 {
        let len = if i == 7 { BODY_MAX } else { 0 };
        let body = axum::body::Bytes::from(stream(len, 400));
        let account = format!("account-{}", i / 2);
        held.push(node.store_body(&app, body, &account, None).await.unwrap());
    }
    assert_eq!(node.pending_file_bytes_left(), before);
    let (_id, _sha, _index) = f.put(100_000, 401).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_body_call_gives_the_pending_budget_back() {
    let f = start().await;
    let node = f.node(f.leader());
    let before = node.pending_file_bytes_left();
    for bytes in [Vec::new(), stream(BODY_MAX, 402)] {
        let e = f.body_call(1, "failBody", None, bytes).await.unwrap_err();
        assert_eq!(code(&e), (422, "APP_ERROR".to_owned()), "{e}");
        assert_eq!(node.pending_file_bytes_left(), before);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_stays_counted_until_its_call_is_over_and_a_dropped_request_gives_it_back() {
    let f = start().await;
    let leader = f.leader();
    let node = f.node(leader);
    let before = node.pending_file_bytes_left();
    let (_mark, hold, _) = stored(&f, leader, stream(10_000, 120)).await;
    assert_eq!(node.open_uploads(), 1, "its slot is held");
    assert_eq!(
        node.pending_file_bytes_left(),
        before,
        "stored, not in memory"
    );
    drop(hold);
    f.until("the slot and the budget come back", || {
        node.open_uploads() == 0 && node.pending_file_bytes_left() == before
    })
    .await;

    // A request dropped while its bytes are still on their way to the replicas.
    node.set_upload_complete_wait(Duration::from_secs(20));
    for i in (0..3).filter(|i| *i != leader) {
        f.node(i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let account = f.account().await;
    let app = node.sys(|s| s.apps[&f.app].clone());
    let body = axum::body::Bytes::from(stream(10_000, 121));
    let dropped = tokio::time::timeout(
        Duration::from_millis(600),
        node.store_body(&app, body, &account, None),
    )
    .await;
    assert!(dropped.is_err(), "the store was still waiting");
    f.until("the dropped request's slot and budget come back", || {
        node.open_uploads() == 0 && node.pending_file_bytes_left() == before
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_hosts_no_replica_forwards_a_body_the_leader_records() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let app = f.node(0).sys(|s| s.apps[&f.app].clone());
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
async fn a_body_hold_dropped_outside_a_runtime_does_not_panic() {
    let f = start().await;
    let (_mark, hold, _) = stored(&f, f.leader(), stream(10_000, 140)).await;
    std::thread::spawn(move || drop(hold)).join().unwrap();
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
async fn an_account_whose_bodies_no_call_kept_reach_the_budget_is_refused_until_the_window_passes()
{
    let f = start().await;
    let (leader, account) = (f.leader(), f.account().await);
    let node = f.node(leader);
    node.set_unused_body_cap(UNUSED_CAP);
    let unused = || node.unused_body_bytes(&f.app, &account);

    let _kept = f
        .body_call(1, "putBody", None, stream(20_000, 150))
        .await
        .unwrap();
    f.until("no session is left", || node.open_uploads() == 0)
        .await;
    assert_eq!(unused(), 0, "a recorded body does not count");

    for round in 0..16u64 {
        let e = f
            .body_call(1, "failBody", None, stream(WASTED_BODY, 200 + round))
            .await
            .unwrap_err();
        assert_eq!(code(&e), (422, "APP_ERROR".to_owned()), "{e}");
        let counted = (round + 1) * COUNTED;
        f.until("the failed body is counted", || unused() == counted)
            .await;
    }

    let (before, applied, charged) = (f.blob_counts(), f.applied(), f.charged().await);
    let e = f
        .body_call(1, "putBody", None, stream(20_000, 151))
        .await
        .unwrap_err();
    assert_eq!(code(&e), (429, "TOO_MANY_UNUSED_BODIES".to_owned()), "{e}");
    assert_eq!(
        (f.blob_counts(), f.applied(), f.charged().await),
        (before, applied, charged),
        "nothing was stored"
    );

    let app = node.sys(|s| s.apps[&f.app].clone());
    let body = axum::body::Bytes::from(stream(10_000, 152));
    let _other = node
        .store_body(&app, body, "another-account", None)
        .await
        .unwrap();

    let window = SEGMENT_GRACE.as_millis() as i64;
    node.app_clock().advance(window + 1_000);
    assert_eq!(unused(), 0);
    let _again = f
        .body_call(1, "putBody", None, stream(20_000, 151))
        .await
        .unwrap();
}

/// A key of the fixture's account and the body call it would forward, with `uploader` as the name
/// the body is recorded under.
async fn key_body_call(
    f: &Fixture,
    pipeline: bool,
    plain_name: bool,
) -> Result<calimero_node::component::Applied, calimero_node::error::ApiError> {
    let spec = if pipeline {
        json!({ "apps": [f.app], "pipelines": ["p"] })
    } else {
        json!({ "apps": [f.app] })
    };
    let key_id = f.clients[0]
        .auth()
        .apikey_create(typed(spec), Some(&mut *f.passkey.lock().await))
        .await
        .map(|k| k.key_id)
        .unwrap();
    let account = f.account().await;
    let uploader = if plain_name {
        account.clone()
    } else {
        format!("{account}#{key_id}")
    };
    let app = f.node(0).sys(|s| s.apps[&f.app].clone());
    let (mark, _hold) = f
        .node(0)
        .store_body(
            &app,
            axum::body::Bytes::from(stream(1_000, 9)),
            &uploader,
            None,
        )
        .await
        .unwrap();
    let req = CallRequest {
        body: Some(CallBody { mark, uploader }),
        ..CallRequest::new(
            f.app.clone(),
            "putBody".to_owned(),
            json!({}),
            Caller::ApiKey {
                key: key_id,
                account,
            },
        )
    };
    f.node(0).call_component(&req).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_body_must_be_recorded_under_the_name_its_upload_path_gives_that_key() {
    let f = start().await;
    let refused = |r: Result<calimero_node::component::Applied, calimero_node::error::ApiError>| {
        r.unwrap_err().code
    };
    // A pipeline key's uploads are `account#key`; a plain key's are the account.
    assert_eq!(refused(key_body_call(&f, true, true).await), "BAD_BODY");
    assert_eq!(refused(key_body_call(&f, false, false).await), "BAD_BODY");
    key_body_call(&f, true, false).await.unwrap();
    key_body_call(&f, false, true).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bodies_in_flight_count_toward_the_unused_cap() {
    let f = start().await;
    let (leader, account) = (f.leader(), f.account().await);
    let node = f.node(leader);
    node.set_unused_body_cap(UNUSED_CAP);
    for round in 0..15u64 {
        let e = f
            .body_call(1, "failBody", None, stream(WASTED_BODY, 300 + round))
            .await
            .unwrap_err();
        assert_eq!(code(&e), (422, "APP_ERROR".to_owned()), "{e}");
        let counted = (round + 1) * COUNTED;
        f.until("the failed body is counted", || {
            node.unused_body_bytes(&f.app, &account) == counted
        })
        .await;
    }
    // Fifteen unused bodies leave room for one more, not for two at once.
    let app = node.sys(|s| s.apps[&f.app].clone());
    let body = || axum::body::Bytes::from(stream(WASTED_BODY, 330));
    let _first = node.store_body(&app, body(), &account, None).await.unwrap();
    let e = node
        .store_body(&app, body(), &account, None)
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, "TOO_MANY_UNUSED_BODIES", "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn empty_and_tiny_bodies_no_call_kept_count_as_a_segment_each() {
    let f = start().await;
    let (leader, account) = (f.leader(), f.account().await);
    let node = f.node(leader);
    node.set_unused_body_cap(3 * COUNTED);
    for (round, len) in [0, 1, BODY_MAX].into_iter().enumerate() {
        let e = f
            .body_call(1, "failBody", None, stream(len, 340))
            .await
            .unwrap_err();
        assert_eq!(code(&e), (422, "APP_ERROR".to_owned()), "{e}");
        let counted = (round as u64 + 1) * COUNTED;
        f.until("the failed body is counted", || {
            node.unused_body_bytes(&f.app, &account) == counted
        })
        .await;
    }
    let e = f
        .body_call(1, "putBody", None, Vec::new())
        .await
        .unwrap_err();
    assert_eq!(code(&e), (429, "TOO_MANY_UNUSED_BODIES".to_owned()), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_unused_bodies_of_many_accounts_reach_the_apps_ceiling() {
    let f = start().await;
    let node = f.node(f.leader());
    // One body per account; the app takes sixteen accounts' worth.
    node.set_unused_body_cap(COUNTED);
    let app = node.sys(|s| s.apps[&f.app].clone());
    let body = |seed| axum::body::Bytes::from(stream(1, seed));
    for i in 0..15 {
        let account = format!("account-{i}");
        drop(
            node.store_body(&app, body(i), &account, None)
                .await
                .unwrap(),
        );
        f.until("the dropped body is counted", || {
            node.unused_body_bytes(&f.app, &account) == COUNTED
        })
        .await;
    }
    // The sixteenth is still in flight, and counts like the others.
    let _last = node
        .store_body(&app, body(15), "account-15", None)
        .await
        .unwrap();
    let e = node
        .store_body(&app, body(16), "account-16", None)
        .await
        .err()
        .unwrap();
    assert_eq!(e.code, "TOO_MANY_UNUSED_BODIES", "{e}");

    node.app_clock()
        .advance(SEGMENT_GRACE.as_millis() as i64 + 1_000);
    let _again = node
        .store_body(&app, body(17), "account-16", None)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_the_call_records_after_the_client_left_is_not_charged_as_unused() {
    let f = start().await;
    let follower = (f.leader() + 1) % 3;
    let node = f.node(f.leader());
    let (mark, hold, account) = stored(&f, follower, stream(30_000, 160)).await;
    let unused = || node.unused_body_bytes(&f.app, &account);
    // The client disconnects: the hold ends while the leader has not yet run the call.
    drop(hold);
    f.until("the ended hold counts the body", || unused() == COUNTED)
        .await;
    f.node(follower)
        .call_component(&body_call_of(&f, "putBody", None, (mark, account.clone())))
        .await
        .unwrap();
    assert_eq!(unused(), 0, "a recorded body was charged");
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
async fn a_body_keeps_the_content_type_it_was_sent_with() {
    let f = start().await;
    let follower = (f.leader() + 1) % 3;
    for (n, sent) in ["image/png", "text/plain; charset=utf-8"]
        .into_iter()
        .enumerate()
    {
        let r = f
            .typed_body_call(follower, sent, stream(3_000, 40 + n as u64))
            .await;
        let id = r.result.as_str().unwrap().to_owned();
        let (in_app, on_nodes) = f.type_everywhere(&id, r.index).await;
        assert_eq!(in_app.as_deref(), Some(sent));
        assert_eq!(on_nodes, vec![Some(sent.to_owned()); 3], "{sent}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_with_no_usable_content_type_keeps_none() {
    let f = start().await;
    let too_long = format!("image/{}", "p".repeat(130));
    for (n, sent) in ["application/octet-stream", "", too_long.as_str()]
        .into_iter()
        .enumerate()
    {
        let r = f
            .typed_body_call(0, sent, stream(3_000, 50 + n as u64))
            .await;
        let id = r.result.as_str().unwrap().to_owned();
        let (in_app, on_nodes) = f.type_everywhere(&id, r.index).await;
        assert_eq!(in_app, None, "{sent:?}");
        assert_eq!(on_nodes, vec![None; 3], "{sent:?}");
    }
}

/// As an upload of a file the app already holds: the record keeps the type it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identical_bytes_sent_again_with_a_type_keep_the_first_record() {
    let f = start().await;
    let bytes = stream(3_000, 60);
    let first = f
        .typed_body_call(0, "application/octet-stream", bytes.clone())
        .await;
    let id = first.result.as_str().unwrap().to_owned();
    let again = f.typed_body_call(0, "image/png", bytes).await;
    assert_eq!(again.result.as_str(), Some(id.as_str()));
    let (in_app, on_nodes) = f.type_everywhere(&id, again.index).await;
    assert_eq!((in_app, on_nodes), (None, vec![None; 3]));
}
