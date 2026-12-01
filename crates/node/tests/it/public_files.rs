//! Public files ([Public files](https://calimero-network.github.io/core/protocol/blobs/#public-files)):
//! a run of a release declaring `files.grants` `public` asks that a file be readable by anyone,
//! and the file stays private until the app's owner approves it with a passkey. It is then
//! served to anyone, in the clear, with its content type, until it is made private again; a
//! release that declares no public files cannot ask.
//!
//! Builds the files fixture `apps/fixture-files` from this checkout.

use calimero_client::Client;
use serde_json::{json, Value};

use crate::common;
use common::UploadBytes as _;
use common::{signed_up, typed, wire, Cluster};

const PACKAGE: &str = "com.test.public-files";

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

/// An instance anyone signed in reaches, in a new organization of `alice`, of the files
/// fixture released with `grants`.
async fn open_app(alice: &Client, version: &str, grants: &[calimero_bundle::FileGrants]) -> String {
    let org = s(&alice
        .orgs()
        .create("Public", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let mpk = common::mpk_with_file_grants(PACKAGE, version, &wasm, grants, &key);
    let _ok = alice.packages().upload(mpk, Some(&org)).await.unwrap();
    let body = json!({
        "name": "files", "org": org, "package": PACKAGE, "version": version,
        "grants": [{ "kind": "anyone" }],
    });
    s(&alice.apps().create(typed(body)).await.map(wire).unwrap()["appId"])
}

/// Calls `method` of the fixture on file `id`: its result, or the app's error.
async fn on_file(who: &Client, app: &str, method: &str, id: &str) -> Result<(), String> {
    who.apps()
        .call(app, method, Some(json!({ "id": id })), None, None)
        .await
        .map(|_| ())
        .map_err(|e| format!("{:?}", e.details()))
}

/// A plain `GET` of `/apps/{app}/files/{id}/public` on node `i`, outside the sealed channel:
/// its status, headers and body.
async fn read_in_the_clear(
    c: &Cluster,
    i: usize,
    app: &str,
    id: &str,
) -> (u16, reqwest::header::HeaderMap, Vec<u8>) {
    let url = format!("{}apps/{app}/files/{id}/public", c.urls[i]);
    let r = reqwest::Client::new().get(url).send().await.unwrap();
    let status = r.status().as_u16();
    let headers = r.headers().clone();
    (status, headers, r.bytes().await.unwrap().to_vec())
}

/// Node `i`'s answer once it is `status`, within ten seconds: a follower answers from the
/// records it has applied.
async fn read_once(
    c: &Cluster,
    i: usize,
    app: &str,
    id: &str,
    status: u16,
) -> (u16, reqwest::header::HeaderMap, Vec<u8>) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let read = read_in_the_clear(c, i, app, id).await;
        if read.0 == status || tokio::time::Instant::now() > deadline {
            return read;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// A run asks, the file stays private while the request is pending, the owner approves with a
/// passkey, and then anyone reads it on every node with its content type; made private again,
/// it is `404` as before. Someone who reaches the app but does not manage it neither lists nor
/// approves, and a file nobody asked for stays private.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_file_is_public_only_once_a_person_approves_the_apps_request() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let (bob, _k) = signed_up(&c, 1, "bob").await;
    let app = open_app(&alice, "1.0.0", &[calimero_bundle::FileGrants::Public]).await;

    let image = b"\x89PNG not really an image".to_vec();
    let size = image.len() as u64;
    let up = alice
        .upload_typed_file(
            &app,
            std::io::Cursor::new(image.clone()),
            size,
            Some("image/png"),
        )
        .await
        .unwrap();
    let file = s(&up["id"]);
    let private = s(&alice.upload_bytes(&app, b"payroll".to_vec()).await.unwrap()["id"]);

    assert_eq!(
        read_in_the_clear(&c, 0, &app, &file).await.0,
        404,
        "never asked"
    );
    on_file(&bob, &app, "requestPublic", &file).await.unwrap();
    assert_eq!(
        read_in_the_clear(&c, 0, &app, &file).await.0,
        404,
        "pending"
    );

    let listed = alice.apps().public_files_list(&app).await.unwrap();
    assert_eq!(listed.files.len(), 1);
    let row = &listed.files[0];
    assert_eq!((row.id.as_str(), row.size), (file.as_str(), size));
    assert_eq!(row.content_type, Some(Some("image/png".to_owned())));
    assert!(row.approved_by.clone().flatten().is_none(), "pending");

    let e = bob.apps().public_files_list(&app).await.unwrap_err();
    assert!(
        matches!(refusal(e).0, 403 | 404),
        "only the owner or an admin lists"
    );
    let e = bob
        .apps()
        .public_files_approve(&app, &file, None)
        .await
        .unwrap_err();
    assert!(
        matches!(refusal(e).0, 403 | 404),
        "only the owner or an admin approves"
    );
    let e = alice
        .apps()
        .public_files_approve(&app, &file, None)
        .await
        .unwrap_err();
    assert_eq!(
        refusal(e),
        (412, "CONFIRM_REQUIRED".to_owned()),
        "a passkey"
    );
    let e = alice
        .apps()
        .public_files_approve(&app, &private, Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(refusal(e).0, 404, "nobody asked for that file");

    let _logged = alice
        .apps()
        .public_files_approve(&app, &file, Some(&mut pk))
        .await
        .unwrap();
    let listed = alice.apps().public_files_list(&app).await.unwrap();
    assert!(listed.files[0].approved_by.clone().flatten().is_some());
    for i in 0..3 {
        let (status, headers, body) = read_once(&c, i, &app, &file, 200).await;
        assert_eq!(
            (status, body.as_slice()),
            (200, image.as_slice()),
            "node {i}"
        );
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        assert_eq!(header("content-type").as_deref(), Some("image/png"));
        assert_eq!(header("access-control-allow-origin").as_deref(), Some("*"));
        assert!(header("content-security-policy").is_some_and(|v| v.contains("sandbox")));
        assert_eq!(header("x-content-type-options").as_deref(), Some("nosniff"));
    }
    assert_eq!(
        c.client(2)
            .apps()
            .public_files_read(&app, &file)
            .await
            .unwrap(),
        image,
        "over the sealed channel, signed out"
    );
    assert_eq!(read_in_the_clear(&c, 0, &app, &private).await.0, 404);

    let _logged = alice
        .apps()
        .public_files_make_private(&app, &file)
        .await
        .unwrap();
    for i in 0..3 {
        assert_eq!(
            read_once(&c, i, &app, &file, 404).await.0,
            404,
            "private, node {i}"
        );
    }
    assert!(alice
        .apps()
        .public_files_list(&app)
        .await
        .unwrap()
        .files
        .is_empty());
}

/// A release that does not declare public files cannot ask, and an approved file goes back
/// to private when the app's code says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_a_release_declaring_public_files_asks_and_the_app_can_take_it_back() {
    let c = Cluster::start(1).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;

    let undeclared = open_app(&alice, "1.0.0", &[calimero_bundle::FileGrants::Export]).await;
    let id = s(&alice
        .upload_bytes(&undeclared, b"a".to_vec())
        .await
        .unwrap()["id"]);
    let refused = on_file(&alice, &undeclared, "requestPublic", &id)
        .await
        .unwrap_err();
    assert!(
        refused.contains(calimero_app_host::PUBLIC_NOT_DECLARED),
        "{refused}"
    );

    let app = open_app(&alice, "2.0.0", &[calimero_bundle::FileGrants::Public]).await;
    let id = s(&alice.upload_bytes(&app, b"b".to_vec()).await.unwrap()["id"]);
    on_file(&alice, &app, "requestPublic", &id).await.unwrap();
    let _logged = alice
        .apps()
        .public_files_approve(&app, &id, Some(&mut pk))
        .await
        .unwrap();
    let (status, headers, body) = read_in_the_clear(&c, 0, &app, &id).await;
    assert_eq!((status, body.as_slice()), (200, b"b".as_slice()));
    assert_eq!(
        headers.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/octet-stream"),
        "an untyped file"
    );
    on_file(&alice, &app, "makePrivate", &id).await.unwrap();
    assert_eq!(read_in_the_clear(&c, 0, &app, &id).await.0, 404);
}

/// `caller`'s export grant of `file` of `app` for a minute.
async fn grant(caller: &Client, app: &str, file: &str) -> String {
    let v = caller
        .apps()
        .view(
            app,
            "grantExport",
            Some(json!({ "id": file, "ttl": 60 })),
            Some(calimero_client::types::ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    s(&v.result)
}

/// The owner turns the app's file grants off with a passkey: no grant is honoured and no
/// public file served on any node, while the owner still exports; on again, both come back.
/// The export log names each export with a grant and counts the public reads, and only the
/// owner or an admin reads it or flips the switch
/// ([Turning grants off](https://calimero-network.github.io/core/protocol/blobs/#turning-grants-off)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_owner_turns_file_grants_off_and_sees_every_export() {
    use calimero_bundle::FileGrants::{Export, Public};
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let (bob, _k) = signed_up(&c, 1, "bob").await;
    let app = open_app(&alice, "1.0.0", &[Export, Public]).await;
    let report = b"the quarterly report".to_vec();
    let file = s(&alice.upload_bytes(&app, report.clone()).await.unwrap()["id"]);
    on_file(&alice, &app, "requestPublic", &file).await.unwrap();
    let _logged = alice
        .apps()
        .public_files_approve(&app, &file, Some(&mut pk))
        .await
        .unwrap();

    let token = grant(&bob, &app, &file).await;
    assert_eq!(
        bob.export_granted_file(&app, &file, &token).await.unwrap(),
        report
    );
    for _ in 0..3 {
        assert_eq!(read_once(&c, 0, &app, &file, 200).await.0, 200);
    }
    c.nodes[0].as_ref().unwrap().node.flush_public_reads().await;

    let log = alice.apps().file_grants_exports(&app).await.unwrap();
    assert!(log.grants.is_none(), "never switched: on");
    let rows: Vec<_> = log
        .exports
        .iter()
        .map(|r| (r.id.as_str(), r.by.as_str(), r.count))
        .collect();
    let bob_holder = format!("account:{}", bob.auth().me().await.unwrap().account_id);
    assert!(
        rows.contains(&(file.as_str(), bob_holder.as_str(), 1)),
        "the grant export, by its holder: {rows:?}"
    );
    let public: u64 = log
        .exports
        .iter()
        .filter(|r| r.by == "public" && r.id == file)
        .map(|r| r.count)
        .sum();
    assert!(public >= 3, "the public reads, counted: {rows:?}");

    for e in [
        bob.apps().file_grants_exports(&app).await.unwrap_err(),
        bob.apps()
            .file_grants_set(&app, true, None)
            .await
            .unwrap_err(),
    ] {
        assert!(
            matches!(refusal(e).0, 403 | 404),
            "only the owner or an admin"
        );
    }
    let e = alice
        .apps()
        .file_grants_set(&app, true, None)
        .await
        .unwrap_err();
    assert_eq!(
        refusal(e),
        (412, "CONFIRM_REQUIRED".to_owned()),
        "a passkey"
    );
    let _logged = alice
        .apps()
        .file_grants_set(&app, true, Some(&mut pk))
        .await
        .unwrap();

    for i in 0..3 {
        assert_eq!(
            read_once(&c, i, &app, &file, 404).await.0,
            404,
            "off: no public read, node {i}"
        );
    }
    let token = grant(&bob, &app, &file).await;
    let e = bob
        .export_granted_file(&app, &file, &token)
        .await
        .unwrap_err();
    assert_eq!(refusal(e).0, 404, "off: no grant honoured");
    assert_eq!(
        alice.export_file(&app, &file).await.unwrap(),
        report,
        "the owner still exports"
    );
    let log = alice.apps().file_grants_exports(&app).await.unwrap();
    let switch = log.grants.expect("switched");
    assert!(switch.off);

    let e = alice
        .apps()
        .file_grants_set(&app, false, None)
        .await
        .unwrap_err();
    assert_eq!(
        refusal(e),
        (412, "CONFIRM_REQUIRED".to_owned()),
        "on again needs a passkey too"
    );
    let _logged = alice
        .apps()
        .file_grants_set(&app, false, Some(&mut pk))
        .await
        .unwrap();
    assert_eq!(read_once(&c, 1, &app, &file, 200).await.0, 200, "on again");
    assert_eq!(
        bob.export_granted_file(&app, &file, &token).await.unwrap(),
        report
    );
}
