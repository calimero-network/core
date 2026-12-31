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
        let resp = answered(resp, 200).await;
        held.push(resp);
    }
    for n in 0..40 {
        let resp = w
            .bob
            .transport()
            .send(Request::new(Method::POST, path.clone()))
            .await
            .unwrap();
        let body: serde_json::Value = answered(resp, 429).await.json().await.unwrap();
        assert_eq!(body["error"], "RATE_LIMITED", "attempt {n}");
    }
    let rows = |log: serde_json::Value| log["items"].as_array().unwrap().len();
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
            let resp = answered(resp, 200).await;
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

/// Past the files, state bytes or build time a node allows, a whole export is refused `413
/// TOO_LARGE` before any byte or row, and leaves nothing under the data directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_export_past_the_build_limits_is_refused_and_leaves_nothing() {
    let mut w = open(false).await;
    put(&w.alice, &w.app, 100, 31).await;
    let data_dir = w.c.nodes[0].as_ref().unwrap().node.config.data_dir.clone();
    let day = std::time::Duration::from_secs(86_400);
    let cases = [
        ("files", (1, u64::MAX, day)),
        ("state bytes", (usize::MAX, 1, day)),
        ("time", (usize::MAX, u64::MAX, std::time::Duration::ZERO)),
    ];
    for (name, (files, bytes, time)) in cases {
        calimero_node::testing::export_build_limits(&data_dir, files, bytes, time);
        let dir = tempfile::tempdir().unwrap();
        let e = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
            .await
            .unwrap_err();
        assert_eq!(code(&e), (413, "TOO_LARGE".to_owned()), "{name}: {e}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{name}");
        assert_eq!(export_rows(&w.alice, &w.app).await, 0, "{name}: no row");
        let left = std::fs::read_dir(data_dir.join("exports")).map_or(0, Iterator::count);
        assert_eq!(left, 0, "{name}: no segments left behind");
    }
    calimero_node::testing::export_build_limits(&data_dir, 100, u64::MAX, day);
    let dir = tempfile::tempdir().unwrap();
    export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .expect("within the limits");
}

/// A node streams at most its cap of exports at once; the refusal is the egress limiter's `429
/// RATE_LIMITED` and spends no budget, and a slot freed is taken again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_at_its_cap_of_export_streams_refuses_another() {
    let w = open(false).await;
    set_export_caps(
        &w.c,
        json!({ "maxExportStreamsPerNode": 2, "maxRefExportStreamsPerNode": 2 }),
    )
    .await;
    let big = put(&w.alice, &w.app, BIG_LEN, 37).await;
    let path = format!("apps/{}/export/{big}", w.app);
    let mut held = Vec::new();
    for _ in 0..2 {
        let resp = (w.bob.transport())
            .send(Request::new(Method::POST, path.clone()))
            .await
            .unwrap();
        let resp = answered(resp, 200).await;
        held.push(resp);
    }
    let refused = (w.bob.transport())
        .send(Request::new(Method::POST, path.clone()))
        .await
        .unwrap();
    let refused = answered(refused, 429).await;
    assert_eq!(
        refused.headers().get("retry-after").map(|v| v.as_bytes()),
        Some(&b"1"[..])
    );
    let body: serde_json::Value = refused.json().await.unwrap();
    assert_eq!(body["error"], "RATE_LIMITED");
    assert_eq!(body["details"]["retryAfter"], 1);
    drop(held);
    let mut ok = false;
    for _ in 0..100 {
        if export_ref(&w.bob, &w.app, &w.file).await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(ok, "a freed slot is taken again");
}

/// Single-file exports fill only their share of a node's export slots: a whole-app export still
/// gets one, up to the node's cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_export_still_gets_a_slot_when_single_file_exports_are_at_their_cap() {
    let mut w = open(false).await;
    set_export_caps(
        &w.c,
        json!({ "maxExportStreamsPerNode": 3, "maxRefExportStreamsPerNode": 2 }),
    )
    .await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "member", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 41).await;
    let path = format!("apps/{}/export/{big}", w.app);
    let mut held = Vec::new();
    for _ in 0..2 {
        let resp = (dave.transport())
            .send(Request::new(Method::POST, path.clone()))
            .await
            .unwrap();
        let resp = answered(resp, 200).await;
        held.push(resp);
    }
    let e = export_ref(&dave, &w.app, &w.file).await.unwrap_err();
    assert_eq!(code(&e), (429, "RATE_LIMITED".to_owned()), "{e}");
    let whole = format!("apps/{}/export", w.app);
    let first = hold_whole(&w.alice, &mut w.alice_pk, &whole).await;
    let e = export_ref(&dave, &w.app, &w.file).await.unwrap_err();
    assert_eq!(code(&e).0, 429, "{e}");
    drop((first, held));
}

/// The export caps are read at each admission: lowered live, they apply to the next export and cut
/// none already streaming.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn lowering_the_export_stream_cap_applies_to_the_next_export() {
    let w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 43).await;
    let path = format!("apps/{}/export/{big}", w.app);
    let mut held = Vec::new();
    for _ in 0..2 {
        let resp = (w.bob.transport())
            .send(Request::new(Method::POST, path.clone()))
            .await
            .unwrap();
        let resp = answered(resp, 200).await;
        held.push(resp);
    }
    set_export_caps(
        &w.c,
        json!({ "maxExportStreamsPerNode": 2, "maxRefExportStreamsPerNode": 2 }),
    )
    .await;
    let e = export_ref(&w.bob, &w.app, &w.file).await.unwrap_err();
    assert_eq!(code(&e), (429, "RATE_LIMITED".to_owned()), "{e}");
    drop(held);
}

/// An approval that does not verify costs the admin no token of the account's budget: however
/// many are refused, exports still go.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_approval_spends_no_export_budget() {
    let mut w = open(false).await;
    let path = format!("apps/{}/export", w.app);
    for n in 0..35 {
        let asked = w
            .alice
            .transport()
            .send(Request::new(Method::POST, path.clone()).json(json!({})))
            .await
            .unwrap();
        let asked = answered(asked, 412).await;
        let body: serde_json::Value = asked.json().await.unwrap();
        let details = &body["details"];
        let wrong = w.alice_pk.assert(b"not the challenge");
        let confirm = json!({ "challengeId": details["challengeId"], "assertion": wrong });
        let refused = (w.alice.transport())
            .send(Request::new(Method::POST, path.clone()).json(json!({ "confirm": confirm })))
            .await
            .unwrap();
        let (status, body) = (refused.status().as_u16(), refused.text().await.unwrap());
        assert!(
            (400..500).contains(&status) && status != 429,
            "attempt {n}: {status} {body}"
        );
    }
    export_ref(&w.alice, &w.app, &w.file)
        .await
        .expect("the budget the refused approvals did not spend is still there");
}

/// A whole export the account's budget refuses leaves its passkey approval unused: the same
/// `confirm` opens the export once a token is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_rate_limited_whole_export_keeps_its_approval() {
    let mut w = open(false).await;
    let path = format!("apps/{}/export", w.app);
    let send = |confirm: &serde_json::Value| {
        let req = Request::new(Method::POST, path.clone()).json(json!({ "confirm": confirm }));
        w.alice.transport().send(req)
    };
    // The budget refills a token every two seconds, so a slow runner can see one come back
    // between emptying it and the whole export; then the approval was spent, and the test
    // asks for a new one and empties the budget again.
    let mut refused_with = None;
    for _ in 0..5 {
        let confirm = step_up(&w.alice, &mut w.alice_pk, &path).await;
        loop {
            match export_ref(&w.alice, &w.app, &w.file).await {
                Ok(_) => {}
                Err(e) => {
                    assert_eq!(code(&e), (429, "TOO_MANY_EXPORTS".to_owned()), "{e}");
                    break;
                }
            }
        }
        if send(&confirm).await.unwrap().status().as_u16() == 429 {
            refused_with = Some(confirm);
            break;
        }
    }
    let confirm = refused_with.expect("a whole export was refused for the budget");
    let mut resp = send(&confirm).await.unwrap();
    for _ in 0..80 {
        if resp.status().as_u16() != 429 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        resp = send(&confirm).await.unwrap();
    }
    // The approval was not spent.
    answered(resp, 200).await;
}
