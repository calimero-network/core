//! The export routes release file bytes too: a session on the app's own page takes them only
//! as a stream does.

use super::*;

fn export_path(w: &World) -> String {
    format!("apps/{}/files/{}/export", w.app, w.file)
}

fn segment_path(w: &World) -> String {
    format!("apps/{}/files/{}/segments/0", w.app, w.file)
}

/// A member's client on the app's own page, and the same member's on the console.
async fn member_on_page(w: &mut World) -> (Client, Client) {
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "member", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    (on_own_page(&w.c, 0, &dave_pk).await, dave)
}

async fn export_status(w: &World, client: &Client) -> u16 {
    status_of(client, Method::POST, export_path(w)).await
}

async fn segment_status(w: &World, client: &Client) -> u16 {
    status_of(client, Method::GET, segment_path(w)).await
}

/// With egress off, the app's own page gets no record and no segment through the export routes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_apps_own_page_exports_no_file_while_egress_is_off() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (page, _console) = member_on_page(&mut w).await;
    assert_eq!(export_status(&w, &page).await, 404, "export, off");
    assert_eq!(segment_status(&w, &page).await, 404, "segment, off");
    assert!(log(&w).await.is_empty(), "nothing left the app");
}

/// With no declaration the switch cannot be on: the page is refused all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_apps_own_page_exports_no_file_of_a_release_that_declares_nothing() {
    let mut w = open_with(false, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (page, console) = member_on_page(&mut w).await;
    assert_eq!(export_status(&w, &page).await, 404, "export");
    assert_eq!(segment_status(&w, &page).await, 404, "segment");
    assert_eq!(export_status(&w, &console).await, 200, "the console");
}

/// Declared and on, the page exports and each release of bytes is logged before it goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_apps_own_page_exports_while_egress_is_on_and_each_release_is_logged() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (page, console) = member_on_page(&mut w).await;
    set(&mut w, true).await;
    assert_eq!(export_status(&w, &page).await, 200, "export, on");
    assert_eq!(segment_status(&w, &page).await, 200, "segment, on");
    let rows = log(&w).await;
    assert!(
        !rows.is_empty() && rows.iter().all(|r| r.refs == [w.file.clone()]),
        "{rows:?}"
    );
    let before = rows.len();
    assert_eq!(export_status(&w, &console).await, 200, "the console");
    assert_eq!(segment_status(&w, &console).await, 200, "the console");
    assert_eq!(log(&w).await.len(), before, "the console is not logged");

    set(&mut w, false).await;
    assert_eq!(export_status(&w, &page).await, 404, "off again");
    assert_eq!(segment_status(&w, &page).await, 404, "off again");
}

/// A member's session outside the app's page exports with egress off and logs nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_session_outside_the_page_exports_with_egress_off() {
    let w = open(true).await;
    for (who, client) in [("the owner", &w.alice), ("a member", &w.bob)] {
        assert_eq!(export_status(&w, client).await, 200, "{who}: export");
        assert_eq!(segment_status(&w, client).await, 200, "{who}: segment");
    }
    assert!(log(&w).await.is_empty());
}
