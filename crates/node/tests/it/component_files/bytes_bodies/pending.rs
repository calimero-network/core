//! The bodies one caller may have in flight and the pending-bytes budget they draw on.

use super::*;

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
        f.body_call_once(leader, "putBody", None, stream(10_000, 30))
            .await
    };
    let (one, two, three) = tokio::join!(held(20), held(21), third);
    let three = three.unwrap_err();
    assert_eq!(code(&three), (429, "TOO_MANY_BODIES".to_owned()));
    assert_eq!(three.details(), Some(&json!({ "retryAfter": 1 })));
    for refused in [one, two] {
        assert_eq!(code(&refused.unwrap_err()).0, 503);
    }
    assert_eq!((f.charged().await, f.marks()), (0, 0));
}

type Sent = Result<calimero_client::types::MethodResult, Box<calimero_client::Error>>;

/// Three bodies sent to the leader, the last two together once the first is held: how many it
/// admits. An admitted body ends as 503 (no replica takes it), a refused one as 429.
async fn three_bodies(f: &Fixture, seed: u64) -> usize {
    let leader = f.leader();
    f.node(leader).set_upload_complete_wait(SHORT_WAIT);
    f.node(leader).set_upload_op_wait(SHORT_WAIT);
    for i in (0..3).filter(|i| *i != leader) {
        f.node(i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let held = |seed| f.body_call_once(leader, "putBody", None, stream(10_000, seed));
    let later = |seed| async move {
        tokio::time::sleep(SHORT_WAIT / 2).await;
        f.body_call_once(leader, "putBody", None, stream(10_000, seed))
            .await
    };
    let (one, two, three) = tokio::join!(held(seed), later(seed + 1), later(seed + 2));
    let statuses = [one, two, three].map(|r: Sent| code(&r.unwrap_err()).0);
    assert!(
        statuses.iter().all(|s| [429, 503].contains(s)),
        "{statuses:?}"
    );
    statuses.iter().filter(|s| **s == 503).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_bodies_in_flight_cap_follows_the_cluster_s_quota_without_a_restart() {
    let f = start().await;
    f.set_byte_caps(json!({ "maxBodiesPerAccount": 1 })).await;
    assert_eq!(three_bodies(&f, 40).await, 1, "a cap of 1");
    f.set_byte_caps(json!({ "maxBodiesPerAccount": 3 })).await;
    assert_eq!(three_bodies(&f, 50).await, 3, "a cap of 3");
    f.set_byte_caps(json!({ "maxBodiesPerAccount": 2 })).await;
    assert_eq!(three_bodies(&f, 60).await, 2, "back at 2");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bodies_whose_calls_are_still_running_take_none_of_the_pending_budget() {
    let f = start().await;
    let leader = f.leader();
    let node = f.node(leader);
    let app = node.sys(|s| s.apps.records[&f.app].clone());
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
    let app = node.sys(|s| s.apps.records[&f.app].clone());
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
