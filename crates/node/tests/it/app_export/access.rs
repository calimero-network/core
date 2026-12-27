//! Who may export: the owner, admins and members, never anyone else, and a stream is cut when the right goes.

use super::*;

/// Everyone else is refused the whole export as the egress log refuses them (no account `401`, a
/// non-member or a member as that route answers), and any API key `403` whatever its scope: not a
/// byte is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_the_owner_or_an_admin_exports_the_whole_app() {
    let mut w = open(false).await;
    let dir = tempfile::tempdir().unwrap();
    let mut keys = Vec::new();
    for (who, body) in [
        (
            "an all-scope key that may confirm",
            json!({ "label": "all", "allowConfirm": true }),
        ),
        (
            "a files-only key",
            json!({ "apps": [w.app], "methods": ["__blob"] }),
        ),
        (
            "a read-only key",
            json!({ "apps": [w.app], "methods": ["__blob"], "readOnly": true }),
        ),
    ] {
        let made = w
            .alice
            .auth()
            .apikey_create(typed(body), Some(&mut w.alice_pk))
            .await
            .unwrap();
        let agent = w.c.client(0);
        agent.use_api_key(&made.key).await;
        keys.push((who, agent));
    }
    for (who, agent) in &keys {
        let e = export_whole(agent, &w.app, dir.path(), Some(&mut w.alice_pk))
            .await
            .unwrap_err();
        assert_eq!(code(&e).0, 403, "{who}: {e}");
    }
    for (who, client, pk) in [
        ("a plain member", &w.bob, None),
        ("a non-member", &w.carol[0], Some(&mut w.carol_pk)),
    ] {
        let want = code(
            &client
                .apps()
                .bytes_egress_log(&w.app, None, None)
                .await
                .unwrap_err(),
        )
        .0;
        let e = export_whole(client, &w.app, dir.path(), pk)
            .await
            .unwrap_err();
        assert_eq!(code(&e).0, want, "{who} as the egress log answers: {e}");
        assert!(matches!(want, 403 | 404), "{who}: {want}");
    }
    let nobody = w.c.client(0);
    let e = export_whole(&nobody, &w.app, dir.path(), None)
        .await
        .unwrap_err();
    assert_eq!(code(&e).0, 401, "no account: {e}");
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "no byte written"
    );
}

/// Only members get bytes, per ref: a non-member, a caller with no account, a key scoped to
/// methods without `__blob` and a removed member are refused, also on a node behind the removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_members_export_a_ref_and_a_removed_one_is_refused() {
    let mut w = open(true).await;
    let file = w.file.clone();
    let refused = |who: &str, e: calimero_client::Error, want: u16| {
        assert_eq!(code(&e).0, want, "{who}: {e}");
    };
    for carol in &w.carol {
        let e = export_ref(carol, &w.app, &file).await.unwrap_err();
        refused("a non-member ref", e, 404);
    }
    let nobody = w.c.client(0);
    let e = export_ref(&nobody, &w.app, &file).await.unwrap_err();
    refused("no account ref", e, 401);

    let made = w
        .alice
        .auth()
        .apikey_create(
            typed(json!({ "apps": [w.app], "methods": ["putFile"] })),
            Some(&mut w.alice_pk),
        )
        .await
        .unwrap();
    let agent = w.c.client(0);
    agent.use_api_key(&made.key).await;
    let e = export_ref(&agent, &w.app, &file).await.unwrap_err();
    refused("a method-scoped key ref", e, 403);

    let files = w
        .alice
        .auth()
        .apikey_create(
            typed(json!({ "apps": [w.app], "methods": ["__blob"] })),
            Some(&mut w.alice_pk),
        )
        .await
        .unwrap();
    let keyed = w.c.client(0);
    keyed.use_api_key(&files.key).await;
    assert_eq!(
        export_ref(&keyed, &w.app, &file).await.unwrap(),
        file_bytes(),
        "a files-only key exports a file as it may on every files route"
    );

    assert!(export_ref(&w.bob, &w.app, &file).await.is_ok());
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &w.bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let e = export_ref(&w.bob, &w.app, &file).await.unwrap_err();
    refused("a removed member ref", e, 404);
}

/// An admin removed through the leader gets nothing from a node whose organization state has not
/// applied the removal: `503`, on both routes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_admin_gets_nothing_from_a_node_behind_the_removal() {
    let mut w = open_with(false, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    let behind = (0..3)
        .find(|i| {
            let n = &w.c.nodes[*i].as_ref().unwrap().node;
            !n.system.status().is_leader && !n.leads_org(&w.org)
        })
        .unwrap();
    let (dave, mut dave_pk) = signed_up(&w.c, behind, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let dave_id = s(&dave.auth().me().await.map(wire).unwrap()["accountId"]);
    let dir = tempfile::tempdir().unwrap();
    export_whole(&dave, &w.app, dir.path(), Some(&mut dave_pk))
        .await
        .unwrap();

    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&w.org]);
    let data = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&data, tenant);
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &dave_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let whole = export_whole(&dave, &w.app, fresh.path(), Some(&mut dave_pk)).await;
    // Sent once: `export_ref` asks again for some seconds while a node answers 503.
    let path = format!("apps/{}/export/{}", w.app, w.file);
    let one = Request::new(Method::POST, path);
    let one = dave.transport().send(one).await.unwrap();
    calimero_log::testing::release_apply(&data, tenant);
    let e = whole.expect_err("whole");
    assert_eq!(code(&e).0, 503, "whole: {e}");
    assert_eq!(one.status().as_u16(), 503, "ref");
}

/// A ref the app does not hold, a malformed one and a ref only another app holds are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_ref_the_app_does_not_hold_is_refused() {
    let w = open(true).await;
    let other = s(&w
        .alice
        .apps()
        .create(typed(json!({
            "name": "files-two", "org": w.org, "package": crate::common::egress::PACKAGE,
            "version": "1.0.0", "grants": [{ "kind": "anyone" }]
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    let theirs = put(&w.alice, &other, 70_000, 3).await;
    for (what, id, want) in [
        ("unknown", "ab".repeat(32), 404),
        ("another app's", theirs, 404),
        ("malformed", "not-a-ref".to_owned(), 400),
    ] {
        let e = export_ref(&w.bob, &w.app, &id).await.unwrap_err();
        assert_eq!(code(&e).0, want, "{what}: {e}");
    }
    assert!(
        export_ref(&w.bob, &w.app, &w.file).await.is_ok(),
        "the switch is off"
    );
}

/// A whole export is asked for by a caller no key or session of which may export: refused, and
/// the export log is as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_method_scoped_key_and_a_visitor_are_refused_the_whole_export() {
    let mut w = open(false).await;
    let made = w
        .alice
        .auth()
        .apikey_create(
            typed(json!({ "apps": [w.app], "methods": ["putBody"] })),
            Some(&mut w.alice_pk),
        )
        .await
        .unwrap();
    let key = w.c.client(0);
    key.use_api_key(&made.key).await;
    let link = w
        .alice
        .apps()
        .public_link_create(&w.app, None, None, None, None, Some(&mut w.alice_pk))
        .await
        .map(wire)
        .unwrap();
    let visitor = w.c.client(0);
    visitor
        .use_visitor(Visitor::new(&s(&link["token"]), [3; 32]))
        .await;
    let dir = tempfile::tempdir().unwrap();
    for (who, client) in [("a method-scoped key", &key), ("a visitor", &visitor)] {
        let e = export_whole(client, &w.app, dir.path(), Some(&mut w.alice_pk))
            .await
            .unwrap_err();
        assert!(matches!(code(&e).0, 401 | 403), "{who}: {e}");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    assert_eq!(export_rows(&w.alice, &w.app).await, 0, "no row written");
}

/// A member removed while a ref streams is cut off: the stream ends with an error and the file
/// does not arrive whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_removed_during_an_export_is_cut_off() {
    let mut w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 11).await;
    let path = format!("apps/{}/export/{big}", w.app);
    let resp = w
        .bob
        .transport()
        .send(Request::new(Method::POST, path))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let mut chunks = futures_util::StreamExt::boxed(resp.bytes_stream());
    let first = futures_util::StreamExt::next(&mut chunks)
        .await
        .unwrap()
        .unwrap();
    assert!(!first.is_empty());
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &w.bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let mut cut = false;
    while let Some(chunk) = futures_util::StreamExt::next(&mut chunks).await {
        if chunk.is_err() {
            cut = true;
            break;
        }
    }
    assert!(cut, "the stream ended with an error after the removal");
}

/// A demotion counts for exports before root's mirror has it: a ref is refused, and one
/// already streaming is cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_demoted_to_guest_exports_nothing_before_roots_mirror_has_it() {
    let mut w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 13).await;
    let path = format!("apps/{}/export/{big}", w.app);
    let resp = w
        .bob
        .transport()
        .send(Request::new(Method::POST, path))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let mut chunks = futures_util::StreamExt::boxed(resp.bytes_stream());
    let _first = futures_util::StreamExt::next(&mut chunks).await.unwrap();

    let bob_id = w.bob_id.clone();
    hold_mirrors(&w.c, true);
    set_role(&w.alice, &mut w.alice_pk, &w.org, &bob_id, "guest").await;
    let e = export_ref(&w.bob, &w.app, &w.file).await.unwrap_err();
    assert_eq!(code(&e).0, 404, "{e}");
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let mut cut = false;
    while let Some(chunk) = futures_util::StreamExt::next(&mut chunks).await {
        if chunk.is_err() {
            cut = true;
            break;
        }
    }
    hold_mirrors(&w.c, false);
    assert!(cut, "the export under way was cut");
}

/// An admin of the organization an app left exports nothing more of it, before root's mirror has the
/// move and on a node that holds no copy of the app's new organization: the export under way is
/// cut, and the node says it is behind to everyone until it knows where the app is.
async fn an_admin_of_the_organization_an_app_left_exports_nothing_more_in(lag: Lag) {
    let mut w = open_with(false, |cfg| lag.configure(cfg)).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 1, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let owner = w.c.client(1);
    let _s = owner.sign_in(&mut w.alice_pk).await;
    let _big = put(&w.alice, &w.app, BIG_LEN, 17).await;
    let made = w.alice.orgs().create("Other", None, None).await;
    let target = s(&made.map(wire).unwrap()["orgId"]);
    let node = std::sync::Arc::clone(&w.c.nodes[1].as_ref().unwrap().node);
    let path = format!("apps/{}/export", w.app);
    let asked = async |by: &Client| {
        let req = Request::new(Method::POST, path.clone()).json(json!({}));
        by.transport().send(req).await.unwrap().status().as_u16()
    };
    assert_eq!([asked(&dave).await, asked(&owner).await], [412, 412]);
    let resp = hold_whole(&dave, &mut dave_pk, &path).await;
    let mut chunks = futures_util::StreamExt::boxed(resp.bytes_stream());
    let _first = futures_util::StreamExt::next(&mut chunks).await.unwrap();

    node.read_org_remotely(&target, true);
    let moving = lagging(&mut w, &target, lag).await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let mut cut = false;
    while let Some(chunk) = futures_util::StreamExt::next(&mut chunks).await {
        if chunk.is_err() {
            cut = true;
            break;
        }
    }
    // Asked once no export runs: a second one at a time is refused 503 too.
    let answers = [asked(&dave).await, asked(&owner).await];
    moving.ends().await;
    assert_eq!(answers, [503, 503]);
    assert!(cut, "the export under way was cut");
    let mut later = 503;
    for _ in 0..100 {
        later = asked(&owner).await;
        if later != 503 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        later, 412,
        "its new organization's owner is asked to approve"
    );
    assert_eq!(asked(&dave).await, 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_admin_of_the_organization_an_app_left_exports_nothing_more() {
    an_admin_of_the_organization_an_app_left_exports_nothing_more_in(Lag::Landed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_admin_of_the_organization_an_app_left_exports_nothing_more_while_it_moves() {
    an_admin_of_the_organization_an_app_left_exports_nothing_more_in(Lag::LetGo).await;
}

/// A session on the app's own page takes no file out, whoever signed in and whatever the switch
/// says, and the whole app neither: the release's code runs there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_on_the_apps_own_page_exports_nothing() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    assert_eq!(
        export_ref(&dave, &w.app, &w.file).await.unwrap(),
        file_bytes(),
        "from the console"
    );
    let page = on_own_page(&w.c, 0, &dave_pk).await;
    for on in [false, true] {
        set(&mut w, on).await;
        let e = export_ref(&page, &w.app, &w.file).await.unwrap_err();
        assert_eq!(code(&e).0, 404, "switch {on}: {e}");
    }
    let dir = tempfile::tempdir().unwrap();
    let e = export_whole(&page, &w.app, dir.path(), None)
        .await
        .unwrap_err();
    assert_eq!(code(&e).0, 403, "the whole app: {e}");
    assert_eq!(export_rows(&w.alice, &w.app).await, 1, "the console's one");
}
