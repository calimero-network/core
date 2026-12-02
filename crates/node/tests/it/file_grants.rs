//! Export grants ([Export grants](https://calimero-network.github.io/core/protocol/blobs/#export-grants)):
//! a run of a release declaring `files.grants = export` lets its caller export one sealed file
//! for a few minutes, someone who is neither the app's owner nor a member of its organization.
//! The grant holds only for that caller, that file and that app, until it expires; a release
//! that declares no grants mints none.
//!
//! Builds the files fixture `apps/fixture-files` from this checkout.

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::Client;
use serde_json::{json, Value};

use crate::common;
use common::UploadBytes as _;
use common::{signed_up, typed, wire, Cluster};

const PACKAGE: &str = "com.test.shared-files";

fn s(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

/// The node's refusal as `(status, code)`.
fn refusal(e: calimero_client::Error) -> (u16, String) {
    match e {
        calimero_client::Error::Api { status, code, .. } => (status, code),
        other => panic!("{other:?}"),
    }
}

/// `caller`'s export grant of `file` of `app` for `ttl` seconds, or the app's error.
async fn grant(caller: &Client, app: &str, file: &str, ttl: u32) -> Result<String, String> {
    caller
        .apps()
        .view(
            app,
            "grantExport",
            Some(json!({ "id": file, "ttl": ttl })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .map(|v| s(&v.result))
        .map_err(|e| format!("{:?}", e.details()))
}

/// An instance anyone signed in reaches, in a new organization of `alice`, from `release`
/// (a `.mpk`) or, when none, from the fixture as a raw bundle.
async fn open_app(alice: &Client, release: Option<Vec<u8>>) -> String {
    let org = s(&alice
        .orgs()
        .create("Shared", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let mut body = json!({ "name": "files", "org": org, "grants": [{ "kind": "anyone" }] });
    match release {
        Some(mpk) => {
            let _ok = alice.packages().upload(mpk, Some(&org)).await.unwrap();
            body["package"] = json!(PACKAGE);
            body["version"] = json!("1.0.0");
        }
        None => {
            let raw = alice
                .packages()
                .bundle_put(common::component("fixture-files"))
                .await
                .unwrap();
            body["bundle"] = json!(raw.hash);
        }
    }
    s(&alice.apps().create(typed(body)).await.map(wire).unwrap()["appId"])
}

/// Bob reaches the app but is no member of its organization: without a grant he exports
/// nothing; with one he exports that file and no other, Carol cannot use his, and it stops
/// holding once it expires. A release that declares no grants refuses to mint one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_export_grant_lets_its_caller_export_one_file_until_it_expires() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let app = open_app(
        &alice,
        Some(common::mpk_granting_exports(PACKAGE, "1.0.0", &wasm, &key)),
    )
    .await;
    let report = b"the quarterly report".to_vec();
    let up = alice.upload_bytes(&app, report.clone()).await.unwrap();
    let file = s(&up["id"]);
    let other = s(&alice.upload_bytes(&app, b"payroll".to_vec()).await.unwrap()["id"]);

    let (bob, _k) = signed_up(&c, 1, "bob").await;
    let (carol, _k) = signed_up(&c, 2, "carol").await;
    assert_eq!(
        refusal(bob.export_file(&app, &file).await.unwrap_err()),
        (403, "FORBIDDEN".to_owned()),
        "no grant: the owner and members only"
    );

    let token = grant(&bob, &app, &file, 60).await.unwrap();
    assert_eq!(
        bob.export_granted_file(&app, &file, &token).await.unwrap(),
        report
    );
    let not_found = (404, "NOT_FOUND".to_owned());
    for (what, who, id) in [
        ("another file", &bob, &other),
        ("another caller", &carol, &file),
    ] {
        let e = who.export_granted_file(&app, id, &token).await.unwrap_err();
        assert_eq!(refusal(e), not_found, "{what}");
    }

    c.advance_all(61_000);
    let e = bob
        .export_granted_file(&app, &file, &token)
        .await
        .unwrap_err();
    assert_eq!(refusal(e), not_found, "expired");

    let undeclared = open_app(&alice, None).await;
    let id = s(&alice.upload_bytes(&undeclared, report).await.unwrap()["id"]);
    let refused = grant(&bob, &undeclared, &id, 60).await.unwrap_err();
    assert!(
        refused.contains(calimero_app_host::GRANTS_NOT_DECLARED),
        "{refused}"
    );
}
