//! Calls that carry a byte body, through the files fixture: the body is stored on the app's
//! replicas before the method runs, `files::body()` answers its ref, and a method that does not
//! keep the ref lets the node collect the bytes.

use super::*;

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
    assert_eq!(f.marks(), 0);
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
    assert_eq!(
        f.applied(),
        applied + 2,
        "the 16 MiB body's mark and call only"
    );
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
