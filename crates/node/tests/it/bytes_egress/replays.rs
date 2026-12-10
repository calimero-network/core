//! A row is never lost to a retry: a call is logged with its entry and replayed with it, a view
//! is not answered when its row cannot be written, and a saved answer is not another surface's.

use super::*;

fn fail_next_log_write(w: &World) {
    for cfg in &w.c.configs {
        calimero_node::testing::fail_egress_log(&cfg.data_dir, 1);
    }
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
async fn a_members_call_is_not_logged_on_the_apps_own_page_or_on_the_console() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    set(&mut w, true).await;
    let (page, console) = member_on_page(&mut w).await;
    assert_eq!(read_call(&w, &console).await.unwrap(), read_ok(), "console");
    assert!(log(&w).await.is_empty());
    assert_eq!(read_call(&w, &page).await.unwrap(), read_ok(), "page");
    assert!(log(&w).await.is_empty());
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
                    None,
                )
                .await;
            got.unwrap()
        }
    };
    let (console, page) = (call(console).await, call(page).await);
    assert_eq!(console.result, read_ok(), "console");
    assert_eq!(page.result, read_ok(), "page");
    assert_ne!(
        console.index, page.index,
        "the page's call ran, not replayed"
    );
}
