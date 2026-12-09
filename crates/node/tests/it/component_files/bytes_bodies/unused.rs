//! Bodies no call kept: the hold, the per-account window and the app-wide ceiling.

use super::*;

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

    let app = node.sys(|s| s.apps.records[&f.app].clone());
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
    let app = node.sys(|s| s.apps.records[&f.app].clone());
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
    let app = node.sys(|s| s.apps.records[&f.app].clone());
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
