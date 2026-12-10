//! Idempotency keys of byte-body calls: replays, spent keys and the budget keys of one account share.

use super::*;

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
        .call(&f.app, "putBody", Some(json!({})), Some("k3"), None, None)
        .await
        .unwrap_err();
    assert!(none.to_string().contains("KEY_BODY_MISMATCH"), "{none}");
    assert_eq!(f.blob_counts(), before, "the second body was not stored");
    assert_eq!(f.applied(), applied);
    assert_eq!(f.charged().await, 20_000);

    let _bare = f.clients[1]
        .apps()
        .call(&f.app, "putBody", Some(json!({})), Some("k4"), None, None)
        .await
        .unwrap();
    let late = f
        .body_call(1, "putBody", Some("k4"), stream(10_000, 15))
        .await
        .unwrap_err();
    assert_eq!(code(&late), (409, "KEY_BODY_MISMATCH".to_owned()), "{late}");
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
async fn identical_bodies_one_after_the_other_are_charged_once_and_released_once() {
    let f = start().await;
    let bytes = stream(20_000, 31);
    let first = f
        .body_call(1, "putBody", Some("k1"), bytes.clone())
        .await
        .unwrap();
    let second = f.body_call(2, "putBody", Some("k2"), bytes).await.unwrap();
    assert_eq!(
        first.result, second.result,
        "both answer the one content id"
    );
    let id = first.result.as_str().unwrap().to_owned();
    f.until("one file, marked on three replicas", || f.marks() == 3)
        .await;
    f.until_charged(20_000).await;
    let _cached = f.segments_of(&id);

    let args = Some(json!({ "id": id }));
    let _forgotten = f.clients[0]
        .apps()
        .call(&f.app, "forgetFile", args, None, None, None)
        .await
        .unwrap();
    let _index = f.pass_the_idle_time().await;
    f.until("the app forgets the file", || !f.recorded_anywhere(&id))
        .await;
    f.wait_gone(&id).await;
    f.until_charged(8).await;
}
