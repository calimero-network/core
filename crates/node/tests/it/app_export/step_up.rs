//! The whole export answers a passkey step-up bound to it.

use super::*;
use crate::harness::poll::{self, EVENTUALLY};

/// The whole app leaves only with its owner or an organization admin who answers a passkey
/// step-up bound to this export: without it, or with one already spent, nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_owner_and_an_admin_export_the_whole_app_with_a_fresh_passkey_step_up() {
    let mut w = open(false).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;

    let dir = tempfile::tempdir().unwrap();
    export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .expect("the owner with a step-up");
    let dir = tempfile::tempdir().unwrap();
    export_whole(&dave, &w.app, dir.path(), Some(&mut dave_pk))
        .await
        .expect("an admin with a step-up");

    let none = tempfile::tempdir().unwrap();
    let e = export_whole(&w.alice, &w.app, none.path(), None)
        .await
        .unwrap_err();
    assert_eq!(
        code(&e),
        (412, "CONFIRM_REQUIRED".to_owned()),
        "the owner without a step-up"
    );

    let path = format!("apps/{}/export", w.app);
    let confirm = step_up(&w.alice, &mut w.alice_pk, &path).await;
    let send = |confirm: serde_json::Value| {
        let req = Request::new(Method::POST, path.clone()).json(json!({ "confirm": confirm }));
        w.alice.transport().send(req)
    };
    // The signed challenge, once.
    answered(send(confirm.clone()).await.unwrap(), 200).await;
    // `BUSY` until the node notices that the first was dropped.
    let mut tries = 0;
    let replay = loop {
        let replay = send(confirm.clone()).await.unwrap();
        let status = replay.status();
        if status.as_u16() != 503 || tries == 50 {
            break status;
        }
        let why: serde_json::Value = replay.json().await.unwrap();
        assert_eq!(why["error"], "BUSY", "{why}");
        tries += 1;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    assert!(
        replay.is_client_error(),
        "a spent step-up is refused: {replay}"
    );
}

/// A passkey signature is bound to its action: one made for another app's whole export, or for
/// the same app's egress switch, opens nothing here; no row is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_step_up_signed_for_another_app_or_the_egress_switch_opens_no_whole_export() {
    let mut w = open(true).await;
    let other = s(&w
        .alice
        .apps()
        .create(typed(json!({
            "name": "files-too", "org": w.org, "package": PACKAGE, "version": "1.0.0",
            "grants": [{ "kind": "anyone" }]
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    // The create answers once any replica started the app; a whole export needs this node's copy.
    let node = &w.c.nodes[0].as_ref().unwrap().node;
    poll::until(EVENTUALLY, "node 1 holds the new app", || {
        node.hosted(&other).is_some()
    })
    .await;
    let theirs = step_up(&w.alice, &mut w.alice_pk, &format!("apps/{other}/export")).await;
    let switch = step_up_for(
        &w.alice,
        &mut w.alice_pk,
        &format!("apps/{}/egress/bytes", w.app),
        json!({ "on": true }),
    )
    .await;
    let path = format!("apps/{}/export", w.app);
    for (what, confirm) in [
        ("another app's export", theirs),
        ("the egress switch", switch),
    ] {
        let req = Request::new(Method::POST, path.clone()).json(json!({ "confirm": confirm }));
        let resp = w.alice.transport().send(req).await.unwrap();
        let (status, body) = (resp.status(), resp.text().await.unwrap());
        assert!(status.is_client_error(), "{what}: {status} {body}");
    }
    assert_eq!(export_rows(&w.alice, &w.app).await, 0, "no row written");
    let dir = tempfile::tempdir().unwrap();
    export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .expect("its own step-up still opens it");
}
