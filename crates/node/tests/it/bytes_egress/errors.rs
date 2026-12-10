//! An app's error answer carries what its run read like any other answer, so it is logged and
//! judged again as one.

use super::*;

#[allow(clippy::result_large_err, reason = "the client's own error type")]
fn leaked(got: Result<Value, calimero_client::Error>) -> String {
    let e = got.expect_err("the call fails with an app error");
    assert_eq!(e.code(), Some("APP_ERROR"), "{e}");
    format!("{:?}", e.details())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_members_app_error_that_carries_file_data_is_logged() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let args = Some(json!({ "id": w.file }));
    let got = w.carol[0]
        .apps()
        .call(&w.app, "leakFile", args, None, None, None)
        .await;
    let seen = leaked(got.map(|a| a.result));
    assert!(
        seen.contains(read_ok()["sha256"].as_str().unwrap()),
        "{seen}"
    );
    let rows = log(&w).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].refs, [w.file.clone()], "{rows:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_members_app_error_is_withheld_once_egress_closed() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let carol = Arc::new(w.carol.swap_remove(0));
    let call = parked_call(&w, &carol, ("leakFile", None)).await;
    set(&mut w, false).await;
    hold_answers(&w, false);
    let e = call
        .await
        .unwrap()
        .expect_err("the error answer is withheld");
    assert_eq!(code(&e), (404, "NOT_FOUND".to_owned()), "{e}");
}
