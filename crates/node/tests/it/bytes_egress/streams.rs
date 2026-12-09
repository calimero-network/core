//! Who streams a file's bytes, and who is logged for it.

use super::*;

/// Members stream with no declaration; a non-member is refused when the release declares
/// nothing, and the owner cannot switch on what is not declared.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn without_a_declaration_a_member_streams_and_a_non_member_does_not() {
    let mut w = open(false).await;
    assert_eq!(
        stream(&w, &w.alice).await.unwrap(),
        file_bytes(),
        "the owner"
    );
    assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes(), "a member");
    for client in &w.carol {
        not_found(stream(&w, client).await, "a non-member");
    }
    let e = w
        .alice
        .apps()
        .bytes_egress_set(&w.app, true, Some(&mut w.alice_pk))
        .await
        .unwrap_err();
    assert_eq!(code(&e), (409, "BYTES_EGRESS_NOT_DECLARED".to_owned()));
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(!state.declared && state.switch.is_none(), "{state:?}");
    assert!(log(&w).await.is_empty(), "nothing left the app");
}

/// Declared and off (the default after install) is `404`; on, a non-member streams from any
/// node and each stream is logged with who, what and how many bytes; members are never logged;
/// off again stops non-members at once on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_declared_egress_streams_only_while_the_owner_has_it_on_and_is_logged() {
    let mut w = open(true).await;
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(
        state.declared && state.switch.is_none(),
        "off by default: {state:?}"
    );
    for client in &w.carol {
        not_found(stream(&w, client).await, "declared but off");
    }
    assert_eq!(
        stream(&w, &w.bob).await.unwrap(),
        file_bytes(),
        "a member, off"
    );

    set(&mut w, true).await;
    for client in &w.carol {
        assert_eq!(stream(&w, client).await.unwrap(), file_bytes(), "on");
    }
    assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes());
    assert_eq!(stream(&w, &w.alice).await.unwrap(), file_bytes());
    let carol_id = s(&w.carol[0].auth().me().await.map(wire).unwrap()["accountId"]);
    let rows = log(&w).await;
    assert_eq!(
        rows.len(),
        1,
        "identical streams fold into one row: {rows:?}"
    );
    let totals = w
        .alice
        .apps()
        .bytes_egress_log(&w.app)
        .await
        .unwrap()
        .totals;
    assert_eq!((totals.rows, totals.bytes), (3, 3 * FILE_LEN as u64));
    let row = &rows[0];
    assert_eq!(row.seq, 1);
    assert_eq!(row.refs, [w.file.clone()]);
    assert_eq!(
        (row.ref_count, row.count, row.bytes),
        (1, 3, 3 * FILE_LEN as u64)
    );
    assert_eq!(row.by, format!("account:{carol_id}"));

    let (key_id, key) = w.carol[0]
        .auth()
        .apikey_create(typed(json!({ "apps": [w.app] })), Some(&mut w.carol_pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = w.c.client(1);
    agent.use_api_key(&key).await;
    assert_eq!(
        stream(&w, &agent).await.unwrap(),
        file_bytes(),
        "a key of a non-member"
    );
    assert_eq!(log(&w).await.last().unwrap().by, format!("key:{key_id}"));

    set(&mut w, false).await;
    for client in &w.carol {
        not_found(stream(&w, client).await, "off again");
    }
    not_found(stream(&w, &agent).await, "off again, a key");
    assert_eq!(
        stream(&w, &w.bob).await.unwrap(),
        file_bytes(),
        "a member, off again"
    );
    assert_eq!(stream(&w, &w.alice).await.unwrap(), file_bytes());
    let rows = log(&w).await;
    assert_eq!(
        rows.iter().map(|r| r.count).sum::<u64>(),
        4,
        "refused streams are not logged"
    );
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.switch.is_some_and(|sw| !sw.on));
}

/// An API key is judged by the account that owns it: the owner's key streams like the owner and
/// is not logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_of_a_member_streams_as_a_member_with_no_declaration() {
    let mut w = open(false).await;
    let (_id, key) = w
        .alice
        .auth()
        .apikey_create(typed(json!({ "apps": [w.app] })), Some(&mut w.alice_pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = w.c.client(2);
    agent.use_api_key(&key).await;
    assert_eq!(stream(&w, &agent).await.unwrap(), file_bytes());
    assert!(log(&w).await.is_empty());
}

/// A member removed from the organization is a non-member from then on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_member_streams_as_a_non_member() {
    let mut w = open(false).await;
    assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes());
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &w.bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    not_found(stream(&w, &w.bob).await, "a removed member");
}

/// The app's own page is the release's signed bundle, which the organization approved with its
/// declaration: a member or an admin signed in there streams once the release declares egress,
/// switch or no switch, and each such stream is logged; off the page nothing is logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_on_the_apps_own_page_streams_under_the_declaration_and_is_logged() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "member", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let dave_id = s(&dave.auth().me().await.map(wire).unwrap()["accountId"]);
    let (erin, mut erin_pk) = signed_up(&w.c, 0, "erin").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &erin).await;
    let _s = erin.sign_in(&mut erin_pk).await;
    let page = on_own_page(&w.c, 0, &dave_pk).await;
    let admins = on_own_page(&w.c, 0, &erin_pk).await;
    assert!(log_switch_off(&w).await, "the switch is off");
    assert_eq!(
        stream(&w, &page).await.unwrap(),
        file_bytes(),
        "a member, off"
    );
    assert_eq!(
        stream(&w, &admins).await.unwrap(),
        file_bytes(),
        "an admin, off"
    );
    assert_eq!(stream(&w, &dave).await.unwrap(), file_bytes(), "console");
    let rows = log(&w).await;
    assert_eq!(rows.len(), 2, "only the page's streams: {rows:?}");
    assert_eq!(rows[0].by, format!("account:{dave_id}"));

    set(&mut w, true).await;
    assert_eq!(stream(&w, &page).await.unwrap(), file_bytes(), "on");
    set(&mut w, false).await;
    assert_eq!(stream(&w, &page).await.unwrap(), file_bytes(), "off again");
    let totals = w
        .alice
        .apps()
        .bytes_egress_log(&w.app)
        .await
        .unwrap()
        .totals;
    assert_eq!(
        totals.rows, 4,
        "each page stream is logged, the console's none"
    );
}

/// A non-member signed in on the app's own page is outside the organization: the declaration
/// alone does not serve it, only the owner's switch on as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_member_on_the_apps_own_page_still_needs_the_switch() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let page = on_own_page(&w.c, 0, &w.carol_pk).await;
    not_found(stream(&w, &page).await, "a non-member on the page, off");
    assert!(log(&w).await.is_empty());
    set(&mut w, true).await;
    assert_eq!(stream(&w, &page).await.unwrap(), file_bytes(), "on");
    assert_eq!(log(&w).await.len(), 1);
    set(&mut w, false).await;
    not_found(stream(&w, &page).await, "off again");
}

/// A release that declares no egress streams nothing to its own page, a member's session there
/// included, while the member streams off the page as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn without_a_declaration_a_member_on_the_apps_own_page_streams_nothing() {
    let mut w = open_with(false, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (page, console) = member_on_page(&mut w).await;
    not_found(stream(&w, &page).await, "a member on the page, undeclared");
    assert_eq!(stream(&w, &console).await.unwrap(), file_bytes(), "console");
    assert!(log(&w).await.is_empty());
}

/// Membership is the organization's own record: a demotion, a removal or a promotion counts
/// before root's mirror has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_membership_change_counts_for_streams_before_roots_mirror_has_it() {
    let mut w = open(false).await;
    let bob_id = w.bob_id.clone();
    assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes());

    hold_mirrors(&w.c, true);
    set_role(&w.alice, &mut w.alice_pk, &w.org, &bob_id, "guest").await;
    not_found(stream(&w, &w.bob).await, "demoted, mirror behind");
    hold_mirrors(&w.c, false);

    set_role(&w.alice, &mut w.alice_pk, &w.org, &bob_id, "guest").await;
    hold_mirrors(&w.c, true);
    set_role(&w.alice, &mut w.alice_pk, &w.org, &bob_id, "member").await;
    assert_eq!(
        stream(&w, &w.bob).await.unwrap(),
        file_bytes(),
        "promoted, mirror behind"
    );

    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    not_found(stream(&w, &w.bob).await, "removed, mirror behind");
    hold_mirrors(&w.c, false);
}

/// A member of the organization an app left is no member of the app's, whatever root's mirror
/// still names.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_of_the_old_organization_is_outside_a_moved_app_before_the_mirror_lands() {
    let mut w = open(false).await;
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes());
    hold_mirrors(&w.c, true);
    let _moved = w
        .alice
        .apps()
        .app_move(&w.app, &target, Some(false), Some(&mut w.alice_pk))
        .await
        .unwrap();
    not_found(stream(&w, &w.bob).await, "moved, mirror behind");
    assert_eq!(stream(&w, &w.alice).await.unwrap(), file_bytes(), "owner");
    hold_mirrors(&w.c, false);
}

const START_LIMIT: u32 = 1; // egress starts a minute the limit tests allow: its wait is too long for the client to retry

/// A caller that starts streams faster than the limit is refused `429` on that app, and no
/// other caller or member is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_caller_that_starts_egress_too_often_is_refused_and_others_are_not() {
    let mut w = open_with(true, |cfg| {
        calimero_node::testing::egress_starts_per_minute(&cfg.data_dir, START_LIMIT);
    })
    .await;
    set(&mut w, true).await;
    for _ in 0..START_LIMIT {
        assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    }
    let e = stream(&w, &w.carol[0]).await.unwrap_err();
    assert_eq!(code(&e), (429, "RATE_LIMITED".to_owned()), "{e}");
    let wait = e.details().and_then(|d| d["retryAfter"].as_u64());
    assert!(
        matches!(wait, Some(59..=60)),
        "the time until a start frees, of {START_LIMIT} a minute: {wait:?}"
    );
    let rows = log(&w).await;
    let streams: u64 = rows.iter().map(|r| r.count).sum();
    assert_eq!(
        streams,
        u64::from(START_LIMIT),
        "a refused start is not logged"
    );

    let (erin, _pk) = signed_up(&w.c, 0, "erin").await;
    assert_eq!(
        stream(&w, &erin).await.unwrap(),
        file_bytes(),
        "another caller"
    );
    for _ in 0..=START_LIMIT {
        assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes(), "a member");
    }
}

/// The starts a minute are the cluster's `maxEgressStartsPerMinute`, read at each start.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_egress_starts_a_minute_follow_the_cluster_s_quota() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let ops = w.c.client(1);
    ops.use_api_key("ops-secret").await;
    let _ok = ops
        .ops()
        .quotas_set(
            typed(json!({ "maxEgressStartsPerMinute": 1 })),
            Some(&crate::harness::operator_sign),
        )
        .await
        .unwrap();
    for _ in 0..50 {
        if stream(&w, &w.carol[0]).await.is_err() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let e = stream(&w, &w.carol[0]).await.unwrap_err();
    assert_eq!(code(&e), (429, "RATE_LIMITED".to_owned()), "{e}");
}

/// Identical streams of one caller fold into the newest row, so a loop of them does not push an
/// earlier release out of the log.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_loop_of_identical_streams_keeps_an_earlier_row_in_the_log() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    let put = w
        .alice
        .call_with_body(&w.app, "putBody", &json!({}), None, vec![7u8; 100])
        .await
        .unwrap();
    applied_everywhere(&w.c, &w.app, put.index).await;
    let other = s(&put.result);
    let parts = json!({ "parts": [{ "id": other }] });
    const LOOP: u64 = 20;
    for _ in 0..LOOP {
        let mut sink = Vec::new();
        let _done = w.carol[0]
            .view_stream_to(&w.app, "streamParts", &parts, None, &mut sink)
            .await
            .unwrap();
    }
    let rows = log(&w).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].refs, [w.file.clone()], "the earlier release stays");
    assert_eq!((rows[1].refs.clone(), rows[1].count), (vec![other], LOOP));
    assert_eq!(rows[1].bytes, LOOP * 100, "the folded row sums its bytes");
    let totals = w
        .alice
        .apps()
        .bytes_egress_log(&w.app)
        .await
        .unwrap()
        .totals;
    assert_eq!(totals.rows, LOOP + 1, "totals still count every stream");
}

/// A member's starts on the app's own page count toward the caller's starts of the minute like
/// anyone's logged stream: past the limit `429`, not logged; the same member off the page is not
/// counted, limited or logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_on_the_apps_own_page_past_the_start_limit_is_refused_and_off_it_is_not() {
    let mut w = open_with(true, |cfg| {
        calimero_node::testing::egress_starts_per_minute(&cfg.data_dir, START_LIMIT);
        cfg.apps_domain = Some("localhost".into());
    })
    .await;
    let (page, console) = member_on_page(&mut w).await;
    for _ in 0..START_LIMIT {
        assert_eq!(stream(&w, &page).await.unwrap(), file_bytes(), "page");
    }
    let e = stream(&w, &page).await.unwrap_err();
    assert_eq!(code(&e), (429, "RATE_LIMITED".to_owned()), "{e}");
    for _ in 0..=START_LIMIT {
        assert_eq!(
            stream(&w, &console).await.unwrap(),
            file_bytes(),
            "the same member on the console"
        );
    }
    let streams: u64 = log(&w).await.iter().map(|r| r.count).sum();
    assert_eq!(
        streams,
        u64::from(START_LIMIT),
        "only the page's served starts are logged"
    );
}

/// An upgrade from a release that declares nothing to one that declares `bytes.egress` lets a
/// member's page play the files at once, the switch untouched (still never set); everyone else
/// still waits for the switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_that_declares_egress_lets_a_member_on_the_apps_own_page_stream_without_the_switch(
) {
    let mut w = open_with(false, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (page, _console) = member_on_page(&mut w).await;
    not_found(stream(&w, &page).await, "undeclared");
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let declares = common::mpk_with_bytes_egress(PACKAGE, "1.1.0", &wasm, &key);
    let _ok = w
        .alice
        .packages()
        .upload(declares, Some(&w.org))
        .await
        .unwrap();
    let up = w
        .alice
        .apps()
        .upgrade(
            &w.app,
            typed(json!({ "version": "1.1.0" })),
            Some(&mut w.alice_pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(
        state.declared && state.switch.is_none(),
        "declared, switch never set: {state:?}"
    );
    assert_eq!(
        stream(&w, &page).await.unwrap(),
        file_bytes(),
        "a member on the page, after the upgrade"
    );
    assert_eq!(log(&w).await.len(), 1, "the page's stream is logged");
    for client in &w.carol {
        not_found(stream(&w, client).await, "a non-member, switch off");
    }
}

/// A guest of the organization may not handle its files: on the app's own page it is outside
/// the organization, `404` while the switch is off, served and logged once it is on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_guest_on_the_apps_own_page_needs_the_switch() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (gus, mut gus_pk) = signed_up(&w.c, 0, "gus").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "guest", &gus).await;
    let _s = gus.sign_in(&mut gus_pk).await;
    let gus_id = s(&gus.auth().me().await.map(wire).unwrap()["accountId"]);
    let page = on_own_page(&w.c, 0, &gus_pk).await;
    not_found(stream(&w, &page).await, "a guest on the page, off");
    not_found(stream(&w, &gus).await, "a guest on the console, off");
    assert!(log(&w).await.is_empty());
    set(&mut w, true).await;
    assert_eq!(stream(&w, &page).await.unwrap(), file_bytes(), "on");
    let rows = log(&w).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].by, format!("account:{gus_id}"));
}
