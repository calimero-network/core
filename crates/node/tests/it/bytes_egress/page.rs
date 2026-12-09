//! Every egress is one row: a stream on the app's own page, and the exports it cannot make.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_on_the_apps_own_page_is_logged_once_and_exports_nothing() {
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
    let log = w.alice.apps().bytes_egress_log(&w.app).await.unwrap();
    assert_eq!(log.rows.len(), 1, "{:?}", log.rows);
    assert_eq!((log.rows[0].count, log.rows[0].bytes), (1, FILE_LEN as u64));
    assert_eq!(
        (log.totals.rows, log.totals.bytes),
        (1, FILE_LEN as u64),
        "the stream counted once"
    );
}
