//! The export log: who exported, which ref or the whole app, and how many bytes.

use super::*;

/// Exports are logged in their own log, with who, whole or which ref, and bytes; the egress log
/// and its totals keep only the streams to non-members; only the owner and admins read it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn exports_have_their_own_log_and_the_egress_log_keeps_only_non_members() {
    let mut w = open(true).await;
    crate::common::egress::set(&mut w, true).await;
    assert_eq!(
        crate::common::egress::stream(&w, &w.carol[0])
            .await
            .unwrap(),
        file_bytes(),
        "a non-member streams while egress is on"
    );
    let dir = tempfile::tempdir().unwrap();
    let manifest = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    for _ in 0..3 {
        export_ref(&w.bob, &w.app, &w.file).await.unwrap();
    }

    let egress = w
        .alice
        .apps()
        .bytes_egress_log(&w.app, None, None)
        .await
        .unwrap();
    assert_eq!(
        egress.items.len(),
        1,
        "only the non-member's stream: {egress:?}"
    );
    assert_eq!(egress.totals.rows, 1);
    assert_eq!(egress.totals.bytes, file_bytes().len() as u64);

    let alice_id = s(&w.alice.auth().me().await.map(wire).unwrap()["accountId"]);
    let log = export_log(&w.alice, &w.app).await.unwrap();
    let rows = log["items"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{log}");
    let whole = &rows[0];
    assert_eq!(whole["by"], format!("account:{alice_id}"));
    assert_eq!(whole["refCount"], 1 + manifest.refs.len() as u64);
    assert_eq!(whole["refs"][0], manifest.state.sha256);
    let sent = manifest.state.size + manifest.refs.iter().map(|r| r.size).sum::<u64>();
    assert_eq!(whole["bytes"], sent);
    for row in &rows[1..] {
        assert_eq!(row["by"], format!("account:{}", w.bob_id));
        assert_eq!(
            (row["refCount"].as_u64(), row["bytes"].as_u64()),
            (Some(1), Some(file_bytes().len() as u64))
        );
        assert_eq!(row["refs"][0], w.file);
    }
    assert_eq!(log["totals"]["rows"], 4);
    assert_eq!(log["totals"]["bytes"], sent + 3 * file_bytes().len() as u64);

    let e = export_log(&w.bob, &w.app).await.unwrap_err();
    assert!(matches!(code(&e).0, 403 | 404), "a member: {e}");
    let e = export_log(&w.carol[0], &w.app).await.unwrap_err();
    assert!(matches!(code(&e).0, 403 | 404), "a non-member: {e}");
    let e = export_log(&w.c.client(0), &w.app).await.unwrap_err();
    assert_eq!(code(&e).0, 401, "no account: {e}");
}

/// A whole export of more files than a row names logs the first ones and counts them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_export_of_many_files_names_the_first_and_counts_them_all() {
    let mut w = open(false).await;
    for seed in 0..20 {
        put(&w.alice, &w.app, 100, seed).await;
    }
    let dir = tempfile::tempdir().unwrap();
    export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    let log = export_log(&w.alice, &w.app).await.unwrap();
    let row = &log["items"][0];
    assert_eq!(row["refs"].as_array().unwrap().len(), 16, "{row}");
    assert_eq!(
        row["refCount"], 22,
        "the state, the world's file and 20: {row}"
    );
}

/// Two streams of different files to a non-member and three exports, each log read a page at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_egress_and_export_logs_page_by_cursor() {
    let mut w = open(true).await;
    crate::common::egress::set(&mut w, true).await;
    let other = put(&w.alice, &w.app, 100, 7).await;
    crate::common::egress::stream(&w, &w.carol[0])
        .await
        .unwrap();
    let mut out = Vec::new();
    let _done = w.carol[0]
        .view_stream_to(
            &w.app,
            "streamParts",
            &json!({ "parts": [{ "id": other }] }),
            None,
            &mut out,
        )
        .await
        .unwrap();
    export_ref(&w.bob, &w.app, &w.file).await.unwrap();
    export_ref(&w.bob, &w.app, &other).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();

    let egress = crate::common::paging::check(|cursor, limit| {
        let (apps, app) = (w.alice.apps(), w.app.clone());
        async move {
            apps.bytes_egress_log(&app, cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(egress.len(), 2);
    let exports = crate::common::paging::check(|cursor, limit| {
        let (client, app) = (&w.alice, w.app.clone());
        async move {
            let query = format!("?limit={}", limit.unwrap_or(100));
            let cursor = cursor.map(|c| format!("&cursor={c}")).unwrap_or_default();
            let req = Request::new(Method::GET, format!("apps/{app}/export/log{query}{cursor}"));
            client.transport().json(req).await
        }
    })
    .await;
    assert_eq!(exports.len(), 3);
}
