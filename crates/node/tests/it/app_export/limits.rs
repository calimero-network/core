//! Budgets, stream slots and the one whole export an app runs at a time.

use super::*;

/// A second whole export of an app is refused while one is under way, and allowed once it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_second_whole_export_of_the_same_app_is_refused() {
    let mut w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 5).await;
    let _ = big;
    let path = format!("apps/{}/export", w.app);
    let first = hold_whole(&w.alice, &mut w.alice_pk, &path).await;
    let dir = tempfile::tempdir().unwrap();
    let e = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap_err();
    assert_eq!(code(&e), (503, "BUSY".to_owned()), "{e}");
    drop(first);
    let mut done = false;
    for _ in 0..100 {
        let fresh = tempfile::tempdir().unwrap();
        if export_whole(&w.alice, &w.app, fresh.path(), Some(&mut w.alice_pk))
            .await
            .is_ok()
        {
            done = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(done, "the app is exported again once the first ended");
}

/// A busy node or an account at its share of streams answers before an export spends the
/// account's budget or writes a log row: refused ones leave both as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_stream_slot_spends_no_budget_and_writes_no_row() {
    let w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 3).await;
    let path = format!("apps/{}/export/{big}", w.app);
    let mut held = Vec::new();
    for _ in 0..4 {
        let resp = w
            .bob
            .transport()
            .send(Request::new(Method::POST, path.clone()))
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        held.push(resp);
    }
    for n in 0..40 {
        let resp = w
            .bob
            .transport()
            .send(Request::new(Method::POST, path.clone()))
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 429, "attempt {n}");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["error"], "RATE_LIMITED", "attempt {n}");
    }
    let rows = |log: serde_json::Value| log["rows"].as_array().unwrap().len();
    assert_eq!(
        rows(export_log(&w.alice, &w.app).await.unwrap()),
        4,
        "only the four that started"
    );
    drop(held);
    let mut ok = false;
    for _ in 0..100 {
        if export_ref(&w.bob, &w.app, &w.file).await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        ok,
        "the budget the refused attempts did not spend is still there"
    );
}

/// Refused by access, or busy: a whole export writes no row and spends none of the account's
/// 30 a minute, which the per-ref export shares.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_export_refused_by_access_or_busy_spends_no_budget_and_writes_no_row() {
    let mut w = open(false).await;
    let made = w
        .alice
        .auth()
        .apikey_create(
            typed(json!({ "label": "all", "allowConfirm": true })),
            Some(&mut w.alice_pk),
        )
        .await
        .unwrap();
    let key = w.c.client(0);
    key.use_api_key(&made.key).await;
    let dir = tempfile::tempdir().unwrap();
    for n in 0..35 {
        let e = export_whole(&key, &w.app, dir.path(), None)
            .await
            .unwrap_err();
        assert_eq!(code(&e).0, 403, "key attempt {n}: {e}");
        let e = export_whole(&w.bob, &w.app, dir.path(), None)
            .await
            .unwrap_err();
        assert!(matches!(code(&e).0, 403 | 404), "member attempt {n}: {e}");
    }
    assert_eq!(export_rows(&w.alice, &w.app).await, 0, "no row written");
    export_ref(&w.alice, &w.app, &w.file).await.unwrap();
    export_ref(&w.bob, &w.app, &w.file).await.unwrap();

    put(&w.alice, &w.app, BIG_LEN, 5).await;
    let path = format!("apps/{}/export", w.app);
    let first = hold_whole(&w.alice, &mut w.alice_pk, &path).await;
    for n in 0..35 {
        let e = export_whole(&w.alice, &w.app, dir.path(), None)
            .await
            .unwrap_err();
        assert_eq!(code(&e), (503, "BUSY".to_owned()), "attempt {n}: {e}");
    }
    assert_eq!(
        export_rows(&w.alice, &w.app).await,
        3,
        "two refs and the first whole export"
    );
    drop(first);
    export_ref(&w.alice, &w.app, &w.file)
        .await
        .expect("the budget the busy attempts did not spend is still there");
}

/// Slow readers of view streams, on this app and another, fill the node's shared slots; the
/// organization still takes its data out, each account held to its own share of exports.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn full_stream_slots_do_not_keep_an_export_waiting() {
    let mut w = open(false).await;
    let other = s(&w
        .alice
        .apps()
        .create(typed(json!({
            "name": "other", "org": w.org, "package": PACKAGE, "version": "1.0.0"
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    let idle = s(&w
        .alice
        .apps()
        .create(typed(json!({
            "name": "idle", "org": w.org, "package": PACKAGE, "version": "1.0.0"
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    let untouched = put(&w.alice, &idle, 100, 23).await;
    let mut members = Vec::new();
    for name in ["dave", "erin", "frank", "gina"] {
        let (client, mut pk) = signed_up(&w.c, 0, name).await;
        join(&w.alice, &mut w.alice_pk, &w.org, "member", &client).await;
        let _s = client.sign_in(&mut pk).await;
        members.push(client);
    }
    let here = put(&w.alice, &w.app, BIG_LEN, 17).await;
    let there = put(&w.alice, &other, BIG_LEN, 19).await;
    let view = |app: &str, file: &str| {
        Request::new(Method::POST, format!("apps/{app}/views"))
            .json(json!({ "method": "streamParts", "args": { "parts": [{ "id": file }] } }))
    };
    let mut held = Vec::new();
    for (client, app, file) in [
        (&w.alice, &w.app, &here),
        (&members[0], &w.app, &here),
        (&members[1], &other, &there),
        (&members[2], &other, &there),
    ] {
        for _ in 0..4 {
            let resp = client.transport().send(view(app, file)).await.unwrap();
            assert_eq!(resp.status().as_u16(), 200);
            held.push(resp);
        }
    }
    let gina = &members[3];
    let full = gina.transport().send(view(&other, &there)).await.unwrap();
    assert_ne!(full.status().as_u16(), 200, "views stay held to the shares");

    assert_eq!(
        export_ref(gina, &w.app, &w.file).await.unwrap(),
        file_bytes(),
        "one file"
    );
    assert!(
        export_ref(gina, &idle, &untouched).await.is_ok(),
        "an app with no stream, on a full node"
    );
    let dir = tempfile::tempdir().unwrap();
    export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .expect("the whole app");
}
