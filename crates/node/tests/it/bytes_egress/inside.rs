//! A caller the instance's grants admit is inside: it streams with no declaration and no switch,
//! and is neither logged nor limited. Callers with no account stay outside.

use calimero_identity::testing::SoftAuthenticator;

use calimero_client::testing::once;

use super::*;

const SITE: &str = "https://flags.acme.example";
const SITE_RP: &str = "flags.acme.example";

fn on_page(cfg: &mut calimero_node::Config) {
    cfg.apps_domain = Some("localhost".into());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_guest_on_the_apps_own_page_streams_with_no_declaration_and_no_switch() {
    let mut w = open_inside_with(false, on_page).await;
    let (gus, gus_pk, gus_id) = guest(&mut w, "gus").await;
    with_grants(&mut w, json!([{ "kind": "account", "account": gus_id }])).await;
    let page = on_own_page(&w.c, 0, &gus_pk).await;
    assert_eq!(stream(&w, &page).await.unwrap(), file_bytes(), "page");
    assert_eq!(stream(&w, &gus).await.unwrap(), file_bytes(), "console");
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(!state.declared && state.switch.is_none(), "{state:?}");
    assert!(log(&w).await.is_empty(), "an insider is not logged");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_anyone_account_and_a_guests_key_stream_with_no_declaration_and_no_switch() {
    let mut w = open_inside_with(false, on_page).await;
    let page = on_own_page(&w.c, 0, &w.carol_pk).await;
    assert_eq!(stream(&w, &page).await.unwrap(), file_bytes(), "page");
    for client in &w.carol {
        assert_eq!(stream(&w, client).await.unwrap(), file_bytes(), "console");
    }
    let (gus, mut gus_pk, _id) = guest(&mut w, "gus").await;
    let (_key_id, key) = gus
        .auth()
        .apikey_create(typed(json!({ "apps": [w.app] })), Some(&mut gus_pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = w.c.client(1);
    agent.use_api_key(&key).await;
    assert_eq!(stream(&w, &agent).await.unwrap(), file_bytes(), "a key");
    assert!(log(&w).await.is_empty(), "an insider is not logged");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_site_session_streams_with_no_declaration_and_no_switch() {
    let mut w = open_inside(false).await;
    with_grants(&mut w, json!([{ "kind": "site" }])).await;
    let _ok = w
        .alice
        .apps()
        .origin_add(&w.app, SITE, None, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let visitor = w.c.client(2);
    let mut site_pk = SoftAuthenticator::new(SITE_RP, SITE);
    let _s = visitor
        .sign_up_at(&mut site_pk, "sam", Some(SITE))
        .await
        .unwrap();
    assert_eq!(stream(&w, &visitor).await.unwrap(), file_bytes());
    assert!(log(&w).await.is_empty(), "an insider is not logged");
}

async fn a_guest_of_the_old_organization_is_refused_at_the_gate_of_a_moved_app_in(lag: Lag) {
    let mut w = open_inside_with(true, |cfg| lag.configure(cfg)).await;
    let (gus, _pk, gus_id) = guest(&mut w, "gus").await;
    with_grants(&mut w, json!([{ "kind": "account", "account": gus_id }])).await;
    assert_eq!(stream(&w, &gus).await.unwrap(), file_bytes(), "inside");
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let moving = lagging(&mut w, &target, lag).await;
    let e = stream(&w, &gus).await.unwrap_err();
    if lag == Lag::Landed {
        assert_eq!(code(&e), (404, "NOT_FOUND".to_owned()), "{e}");
        assert!(
            e.to_string().contains("no such app"),
            "refused at the gate: {e}"
        );
    } else {
        assert_eq!(code(&e).0, 503, "{e}");
    }
    moving.ends().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_guest_of_the_old_organization_is_refused_at_the_gate_of_a_moved_app() {
    a_guest_of_the_old_organization_is_refused_at_the_gate_of_a_moved_app_in(Lag::Landed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_guest_of_the_old_organization_is_refused_at_the_gate_of_a_moved_app_while_it_moves() {
    a_guest_of_the_old_organization_is_refused_at_the_gate_of_a_moved_app_in(Lag::LetGo).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_guest_taken_off_the_list_is_outside_before_roots_mirror_has_it() {
    let mut w = open_inside(true).await;
    let (gus, _pk, gus_id) = guest(&mut w, "gus").await;
    with_grants(&mut w, json!([{ "kind": "account", "account": gus_id }])).await;
    assert_eq!(stream(&w, &gus).await.unwrap(), file_bytes(), "listed");
    hold_mirrors(&w.c, true);
    let _ok = w
        .alice
        .apps()
        .access(&w.app, typed(json!([])))
        .await
        .unwrap();
    let e = stream(&w, &gus).await.unwrap_err();
    assert_eq!(code(&e), (404, "NOT_FOUND".to_owned()), "{e}");
    assert!(
        e.to_string().contains("no such app"),
        "refused at the gate: {e}"
    );
    hold_mirrors(&w.c, false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_on_root_does_not_judge_a_guest_inside() {
    let mut w = open_inside_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    let (_gus, gus_pk, gus_id) = guest(&mut w, "gus").await;
    with_grants(&mut w, json!([{ "kind": "account", "account": gus_id }])).await;
    let behind = (0..3)
        .find(|i| {
            !w.c.nodes[*i]
                .as_ref()
                .unwrap()
                .node
                .system
                .status()
                .is_leader
        })
        .unwrap();
    let mut pk = gus_pk;
    let client = w.c.client(behind);
    let _s = client.sign_in(&mut pk).await;
    assert_eq!(
        stream(&w, &client).await.unwrap(),
        file_bytes(),
        "caught up"
    );
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let _other = w.alice.orgs().create("Other", None, None).await.unwrap();
    let got = once(stream(&w, &client)).await;
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let e = got.expect_err("a stream on a node behind on root");
    assert_eq!(code(&e), (503, "UNAVAILABLE".to_owned()), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_link_visitor_still_needs_the_declaration_and_the_switch() {
    let mut w = open_inside(true).await;
    let made = w
        .alice
        .apps()
        .public_link_create(
            &w.app,
            Some("Link"),
            None,
            Some(60),
            None,
            Some(&mut w.alice_pk),
        )
        .await
        .map(wire)
        .unwrap();
    let visitor = w.c.client(1);
    let who = calimero_client::visitor::Visitor::new(made["token"].as_str().unwrap(), [1; 32]);
    visitor.use_visitor(who).await;
    let parts = json!({ "parts": [{ "id": w.file }] });
    let link = async |w: &World| {
        let mut out = Vec::new();
        let got = visitor
            .view_stream_to(&w.app, "linkParts", &parts, None, &mut out)
            .await;
        got.map(|_done| out)
    };
    not_found(link(&w).await, "off");
    set(&mut w, true).await;
    assert_eq!(link(&w).await.unwrap(), file_bytes(), "on");
    assert_eq!(log(&w).await.len(), 1, "a visitor is logged");
    set(&mut w, false).await;
    not_found(link(&w).await, "off again");
}

async fn allow_guests(w: &mut World, allow: bool) {
    let _ok = (w.alice.orgs())
        .settings(&w.org, Some(allow), None, None, Some(&mut w.alice_pk))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_guest_outside_the_organization_streams_inside_while_the_org_allows_guests() {
    let mut w = open_inside(true).await;
    let (outsider, _pk) = signed_up(&w.c, 1, "olga").await;
    let id = s(&outsider.auth().me().await.map(wire).unwrap()["accountId"]);
    allow_guests(&mut w, true).await;
    with_guest_release(&mut w, json!([{ "kind": "account", "account": id }])).await;
    assert_eq!(stream(&w, &outsider).await.unwrap(), file_bytes(), "listed");
    assert!(log(&w).await.is_empty(), "an insider is not logged");

    allow_guests(&mut w, false).await;
    let e = stream(&w, &outsider).await.unwrap_err();
    assert_eq!(code(&e).0, 404, "org switch off: {e}");
    allow_guests(&mut w, true).await;
    assert_eq!(
        stream(&w, &outsider).await.unwrap(),
        file_bytes(),
        "on again"
    );
}
