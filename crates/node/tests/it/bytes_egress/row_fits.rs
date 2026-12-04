//! A call whose egress row the log would not keep is refused before it commits.

use super::*;

const KEY_LEN: usize = 200; // longer than a row's `by` may be

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_whose_row_would_not_fit_is_refused_and_logs_nothing() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let me = w.carol[0].auth().me().await.map(wire).unwrap();
    let caller = Caller::ApiKey {
        key: "k".repeat(KEY_LEN),
        account: s(&me["accountId"]),
    };
    let args = json!({ "id": w.file });
    let req = CallRequest::new(w.app.clone(), "touchFile".to_owned(), args, caller);
    let node = w.c.nodes[0].as_ref().unwrap().node.clone();
    let e = node
        .call_component(&req)
        .await
        .expect_err("the row cannot be kept");
    assert_eq!(
        (e.status, e.code.as_str()),
        (400, "EGRESS_NOT_LOGGABLE"),
        "{e:?}"
    );
    assert!(log(&w).await.is_empty());
}
