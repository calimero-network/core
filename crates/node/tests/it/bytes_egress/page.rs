//! A session on the app's own page exports nothing, and its streams are judged like any caller's.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_on_the_apps_own_page_exports_nothing_and_an_insiders_stream_is_not_logged() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    set(&mut w, true).await;
    let (page, _console) = member_on_page(&mut w).await;
    assert_eq!(stream(&w, &page).await.unwrap(), file_bytes());
    let export = format!("apps/{}/export/{}", w.app, w.file);
    assert_eq!(
        status_of(&page, Method::POST, export).await,
        404,
        "a page exports no file"
    );
    let log = w
        .alice
        .apps()
        .bytes_egress_log(&w.app, None, None)
        .await
        .unwrap();
    assert!(log.items.is_empty(), "{:?}", log.items);
    assert_eq!(log.totals.rows, 0, "an insider's stream is not counted");
}
