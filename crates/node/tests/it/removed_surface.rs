//! What the removal of uploads, plain blobs and export grants took away, and what stays
//! closed: the removed routes answer 404, a release still declaring `files.grants` is
//! refused, and a caller who is no member gets no file bytes by any way left, whether the
//! release declares `bytes.egress` or not.
//!
//! Builds the files fixture `apps/fixture-files` and the kv fixture from this checkout.

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::visitor::Visitor;
use calimero_client::{Client, Passkey, Request};
use calimero_identity::testing::SoftAuthenticator;
use reqwest::Method;
use serde_json::{json, Value};

use crate::common::egress::{
    egress_off, file_bytes, not_found, open, read_view, set, stream, World, PACKAGE,
};
use crate::common::{self, code, typed, wire};

/// Every route of the removed surface, as `(method, path)` with ids filled in.
const REMOVED: &[(&str, &str)] = &[
    ("POST", "blobs"),
    ("GET", "blobs"),
    ("GET", "blobs/ab"),
    ("DELETE", "blobs/ab"),
    ("GET", "blobs/ab/info"),
    ("POST", "blobs/ab/revoke"),
    ("POST", "files"),
    ("GET", "files"),
    ("POST", "files/uploads"),
    ("GET", "files/uploads/u"),
    ("DELETE", "files/uploads/u"),
    ("PUT", "files/uploads/u/parts/0"),
    ("POST", "files/uploads/u/complete"),
    ("GET", "files/ab"),
    ("POST", "files/ab/export"),
    ("GET", "files/ab/segments/0"),
    ("POST", "pipeline-runs/r/export"),
];

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn every_removed_route_answers_404() {
    let w = open(false).await;
    for (method, tail) in REMOVED {
        let path = format!("apps/{}/{tail}", w.app);
        let method = Method::from_bytes(method.as_bytes()).unwrap();
        for who in [&w.alice, &w.carol[0]] {
            let req = Request::new(method.clone(), path.clone());
            let got = who.transport().send(req).await.unwrap();
            assert_eq!(got.status().as_u16(), 404, "{method} {path}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_declaring_files_grants_is_refused_at_upload() {
    let w = open(false).await;
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let mpk = common::mpk_declaring_file_grants(PACKAGE, "2.0.0", &wasm, &key);
    let e = w
        .alice
        .packages()
        .upload(mpk, Some(&w.org))
        .await
        .expect_err("a release that declares files.grants");
    assert_eq!(code(&e), (400, "REMOVED_DECLARATION".to_owned()), "{e}");
}

/// What the whole-app export of `app` answers `who`, a client with no standing in the app.
async fn whole_export_code(
    app: &str,
    who: &Client,
    pk: Option<&mut SoftAuthenticator>,
) -> (u16, String) {
    let dir = tempfile::tempdir().unwrap();
    let e = who
        .export_app(app, dir.path(), pk.map(|p| p as &mut dyn Passkey))
        .await
        .expect_err("a whole-app export by a caller with no standing");
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    code(&e)
}

/// The refusal of the export of the world's one file to `who`, with no byte written.
async fn file_export_code(w: &World, who: &Client) -> (u16, String) {
    let mut out = Vec::new();
    let e = who
        .export_ref(&w.app, &w.file, &mut out)
        .await
        .expect_err("an export of a file by a caller with no standing");
    assert!(out.is_empty());
    code(&e)
}

/// The public view of the world's file, read with no credentials at all.
async fn public_view_status(w: &World) -> u16 {
    reqwest::Client::new()
        .get(format!("{}apps/{}/public/publicRead", w.c.urls[0], w.app))
        .query(&[("args", json!({ "id": w.file }).to_string())])
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// Every way left to take the world's file out is closed to `who`, a caller who is no member:
/// a view that reads the bytes (refused for everyone while egress is off), a streamed view, a
/// public view and an export of the file.
async fn closed_to(w: &World, who: &Client, name: &str) {
    egress_off(read_view(w, who).await, name);
    not_found(stream(w, who).await, name);
    assert_eq!(public_view_status(w).await, 404, "{name}: a public view");
    assert_eq!(
        file_export_code(w, who).await,
        (404, "NOT_FOUND".to_owned()),
        "{name}: an export of the file"
    );
}

/// The whole-app export is refused to a caller who is no admin: `403` or `404`.
async fn whole_closed(app: &str, who: &Client, pk: Option<&mut SoftAuthenticator>, name: &str) {
    let whole = whole_export_code(app, who, pk).await;
    assert!(
        [(403, "FORBIDDEN"), (404, "NOT_FOUND")].contains(&(whole.0, whole.1.as_str())),
        "{name}: an export of the app: {whole:?}"
    );
}

/// A key that `carol` made for herself: a non-member's key, scoped to the app.
async fn carols_key(w: &mut World) -> Client {
    let made = w.carol[0]
        .auth()
        .apikey_create(typed(json!({ "apps": [w.app] })), Some(&mut w.carol_pk))
        .await
        .unwrap();
    let agent = w.c.client(1);
    agent.use_api_key(&made.key).await;
    agent
}

/// A visitor of a public link of the world's app: no account, a key of its own.
async fn a_visitor(w: &mut World) -> Client {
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
    let token = made["token"].as_str().unwrap().to_owned();
    let visitor = w.c.client(2);
    visitor.use_visitor(Visitor::new(&token, [7; 32])).await;
    visitor
}

/// A release that declares no `bytes.egress` holds a file. A non-member, and every way left
/// that could carry its bytes to them, gets none: a view that reads them, a streamed view, a
/// public view, an export of the file or of the app, whether the caller is an account, a key
/// of an account or a visitor of a public link.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_declares_no_egress_gives_a_non_member_no_file_bytes() {
    let mut w = open(false).await;
    // The owner too: no declaration, no read of the bytes.
    egress_off(read_view(&w, &w.alice).await, "the owner's view");

    closed_to(&w, &w.carol[0], "a non-member account").await;
    whole_closed(
        &w.app,
        &w.carol[0],
        Some(&mut w.carol_pk),
        "a non-member account",
    )
    .await;

    let agent = carols_key(&mut w).await;
    closed_to(&w, &agent, "a non-member's key").await;
    whole_closed(&w.app, &agent, None, "a non-member's key").await;

    let visitor = a_visitor(&mut w).await;
    let forbidden = (403, "FORBIDDEN".to_owned());
    let e = read_view(&w, &visitor).await.expect_err("a visitor's view");
    assert_eq!(code(&e), forbidden, "a visitor's view: {e}");
    let e = stream(&w, &visitor).await.expect_err("a visitor's stream");
    assert_eq!(code(&e), forbidden, "a visitor's stream: {e}");
    assert_eq!(
        file_export_code(&w, &visitor).await,
        (403, "VISITOR_ONLY".to_owned()),
        "a visitor has no account to export as"
    );
}

/// A release that declares `bytes.egress` while the owner has not turned it on (the state after
/// every install): the same closed doors, and turning it off again closes them at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_declared_egress_that_is_off_gives_a_non_member_no_file_bytes() {
    let mut w = open(true).await;
    closed_to(&w, &w.carol[0], "declared but off").await;
    whole_closed(
        &w.app,
        &w.carol[0],
        Some(&mut w.carol_pk),
        "declared but off",
    )
    .await;
    let agent = carols_key(&mut w).await;
    closed_to(&w, &agent, "a key, declared but off").await;
    whole_closed(&w.app, &agent, None, "a key, declared but off").await;

    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes(), "on");
    set(&mut w, false).await;
    not_found(stream(&w, &w.carol[0]).await, "turned off again");
}

/// What an app's view reads of the world's file through a synchronous `xcall.view` from another
/// app, for the person `who` calling the other app: never the file's bytes.
async fn through_an_app(w: &World, caller: &str, who: &Client, view: &str, method: &str) -> Value {
    let got = who
        .apps()
        .view(
            caller,
            view,
            Some(json!({ "app": w.app, "method": method, "id": w.file })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await;
    match got {
        Ok(v) => json!({ "answer": v.result }),
        Err(e) => json!({ "status": code(&e).0, "code": code(&e).1, "error": e.to_string() }),
    }
}

/// Another app reading a file of the app through `xcall.view` is no way around the doors: the
/// callee's `bytes.open` is refused as for any caller, and a view that answers a stream hands
/// the calling app no bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn another_apps_xcall_view_gets_no_file_bytes() {
    an_xcall_view_gets_no_file_bytes(true).await;
}

/// Nor where the app never declared that its bytes may leave.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn another_apps_xcall_view_gets_no_undeclared_file_bytes() {
    an_xcall_view_gets_no_file_bytes(false).await;
}

async fn an_xcall_view_gets_no_file_bytes(declared: bool) {
    let w = open(declared).await;
    let bundle = w
        .alice
        .packages()
        .bundle_put(crate::harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let caller = w
        .alice
        .apps()
        .create(typed(json!({
            "name": "caller", "org": w.org, "bundle": bundle,
            "grants": [{ "kind": "anyone" }]
        })))
        .await
        .unwrap()
        .app_id;
    let bytes = file_bytes();
    for (who, name) in [(&w.carol[0], "a non-member"), (&w.bob, "a member")] {
        let read = through_an_app(&w, &caller, who, "xviewId", "appReadFile").await;
        assert_eq!(read["status"], 422, "{name}, declared {declared}: {read}");
        let said = read["error"].as_str().unwrap();
        assert!(
            said.contains("XcallFailed") && said.contains("EGRESS_OFF"),
            "{name}, declared {declared}: {read}"
        );
        let streamed = through_an_app(&w, &caller, who, "xviewParts", "appStreamParts").await;
        assert!(
            !streamed.to_string().contains(&hex::encode(&bytes[..16])),
            "{name}, declared {declared}: the calling app got the bytes: {streamed}"
        );
        assert_eq!(
            streamed["status"], 422,
            "{name}, declared {declared}: {streamed}"
        );
        assert!(
            streamed["error"]
                .as_str()
                .unwrap()
                .contains("STREAM_NOT_SERVED"),
            "{name}, declared {declared}: {streamed}"
        );
    }
}

/// A compute result is the one way file content can enter state, and it is capped: a run whose
/// method returns more than `MAX_COMPUTE_RESULT_BYTES` fails and registers nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_compute_result_over_the_cap_is_refused() {
    crate::compute_runs::a_result_over_the_cap_fails_the_run().await;
}
