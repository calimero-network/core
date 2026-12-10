//! A retry of a call is judged like a first answer: its saved answer goes only while the caller
//! may still receive what the call opened.

use super::*;

#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn retry(w: &World, client: &Client, key: &str) -> Result<Value, calimero_client::Error> {
    let args = Some(json!({ "id": w.file }));
    let got = client
        .apps()
        .call(&w.app, "touchFile", args, Some(key), None, None)
        .await;
    got.map(|a| a.result)
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
fn assert_withheld(got: Result<Value, calimero_client::Error>, who: &str) {
    let e = got.expect_err(who);
    assert_eq!(code(&e), (404, "NOT_FOUND".to_owned()), "{who}: {e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retry_after_a_lost_answer_replays_it_and_adds_no_row() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let carol = Arc::new(w.carol.swap_remove(0));
    let first = parked_call(&w, &carol, ("touchFile", Some("lost"))).await;
    first.abort();
    hold_answers(&w, false);
    assert_eq!(retry(&w, &carol, "lost").await.unwrap(), read_ok());
    let rows = log(&w).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].count, 1, "{rows:?}");
    assert_eq!(rows[0].bytes, FILE_LEN as u64, "{rows:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retry_after_egress_closed_is_not_answered() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let carol = Arc::new(w.carol.swap_remove(0));
    let first = parked_call(&w, &carol, ("touchFile", Some("closed"))).await;
    set(&mut w, false).await;
    hold_answers(&w, false);
    assert_withheld(first.await.unwrap(), "the answer the gate withheld");
    assert_withheld(retry(&w, &carol, "closed").await, "its retry");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retry_of_a_removed_member_is_not_answered() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    assert_eq!(retry(&w, &w.bob, "member").await.unwrap(), read_ok());
    assert!(log(&w).await.is_empty(), "a member is not logged");
    let _ok = w
        .alice
        .orgs()
        .remove_member(&w.org, &w.bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    assert_withheld(retry(&w, &w.bob, "member").await, "the removed member");
    assert!(log(&w).await.is_empty(), "a withheld retry logs nothing");
}

/// A body call's retry is answered from its record before its body is uploaded again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retry_of_a_body_call_after_egress_closed_is_not_answered() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let carol = Arc::new(w.carol.swap_remove(0));
    let body_call = |client: Arc<Client>, (app, file): (String, String)| async move {
        let args = json!({ "id": file });
        let got = client
            .call_with_body(&app, "touchFileWithBody", &args, Some("body"), vec![7; 64])
            .await;
        got.map(|a| a.result)
    };
    hold_answers(&w, true);
    let ids = (w.app.clone(), w.file.clone());
    let first = tokio::spawn(body_call(Arc::clone(&carol), ids.clone()));
    wait_parked(&w).await;
    set(&mut w, false).await;
    hold_answers(&w, false);
    assert_withheld(first.await.unwrap(), "the answer the gate withheld");
    assert_withheld(body_call(carol, ids).await, "its retry");
}
