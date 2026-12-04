//! A row is never lost to a retry: a call is logged with its entry and replayed with it, a view
//! is not answered when its row cannot be written, and a saved answer is not another surface's.

use super::*;

fn fail_next_log_write(w: &World) {
    for cfg in &w.c.configs {
        calimero_node::testing::fail_egress_log(&cfg.data_dir, 1);
    }
}

/// The row rides in the call's entry, so a replay of the saved answer adds none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_retried_call_of_a_non_member_is_logged_once() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let got = w.carol[0]
        .apps()
        .call(
            &w.app,
            "touchFile",
            Some(json!({ "id": w.file })),
            Some("retried"),
            None,
        )
        .await;
    assert_eq!(got.unwrap().result, read_ok(), "the first call answers");
    let again = w.carol[0]
        .apps()
        .call(
            &w.app,
            "touchFile",
            Some(json!({ "id": w.file })),
            Some("retried"),
            None,
        )
        .await;
    assert_eq!(again.unwrap().result, read_ok(), "a replay answers");
    let rows = log(&w).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].count, 1, "{rows:?}");
    assert_eq!(rows[0].bytes, FILE_LEN as u64, "{rows:?}");
}

/// The view route does not retry for the client: a refused write is a `503` with no answer.
async fn view_status(w: &World, client: &Client) -> u16 {
    let req = calimero_client::Request::new(Method::POST, format!("apps/{}/views", w.app))
        .json(json!({ "method": "readFile", "args": { "id": w.file } }));
    client
        .transport()
        .send(req)
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_whose_row_cannot_be_written_is_not_answered() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    fail_next_log_write(&w);
    assert_eq!(view_status(&w, &w.carol[0]).await, 503);
    assert!(log(&w).await.is_empty());
    assert_eq!(view_status(&w, &w.carol[0]).await, 200);
    assert_eq!(log(&w).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_members_call_on_the_apps_own_page_is_logged_and_one_from_the_console_is_not() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    set(&mut w, true).await;
    let (page, console) = member_on_page(&mut w).await;
    assert_eq!(read_call(&w, &console).await.unwrap(), read_ok(), "console");
    assert!(log(&w).await.is_empty());
    assert_eq!(read_call(&w, &page).await.unwrap(), read_ok(), "page");
    let rows = log(&w).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].refs, [w.file.clone()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_console_calls_saved_answer_is_not_replayed_to_the_same_accounts_page() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    set(&mut w, true).await;
    let (page, console) = member_on_page(&mut w).await;
    let call = |client: Client| {
        let (app, file) = (w.app.clone(), w.file.clone());
        async move {
            let got = client
                .apps()
                .call(
                    &app,
                    "touchFile",
                    Some(json!({ "id": file })),
                    Some("same"),
                    None,
                )
                .await;
            got.unwrap().result
        }
    };
    assert_eq!(call(console).await, read_ok(), "console");
    assert!(log(&w).await.is_empty());
    assert_eq!(call(page).await, read_ok(), "page");
    let rows = log(&w).await;
    assert_eq!(
        rows.len(),
        1,
        "the page's call ran and was logged: {rows:?}"
    );
}
