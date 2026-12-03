//! What the removal of uploads, plain blobs and export grants took away, and what stays
//! closed: the removed routes answer 404, a release still declaring `files.grants` is
//! refused, and an app that does not declare `bytes.egress` gives a non-member no file bytes
//! by any way left.
//!
//! Builds the files fixture `apps/fixture-files` from this checkout.

use calimero_client::Request;
use reqwest::Method;
use serde_json::json;

use crate::common;
use crate::common::egress::{open, read_view, stream, PACKAGE};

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
    match e {
        calimero_client::Error::Api { status, code, .. } => {
            assert_eq!((status, code.as_str()), (400, "REMOVED_DECLARATION"));
        }
        other => panic!("{other:?}"),
    }
}

/// An app that does not declare `bytes.egress` holds a file. A non-member, and every way left
/// that could carry its bytes to them, gets none: a view that reads them, a streamed view, a
/// public view, an export of the file or of the app. The one exception that stays is a compute
/// result, which can carry file content into state up to its size cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_declares_no_egress_gives_a_non_member_no_file_bytes() {
    let mut w = open(false).await;
    let file = w.file.clone();

    // A view that reads the bytes with `bytes.open`: refused for everyone, the owner included.
    for who in [&w.alice, &w.carol[0]] {
        let got = read_view(&w, who).await;
        assert!(format!("{got:?}").contains("EGRESS_OFF"), "{got:?}");
    }

    // A streamed view to a non-member: refused before a byte.
    assert!(stream(&w, &w.carol[0]).await.is_err());

    // A public view, with no credentials at all.
    let public = reqwest::Client::new()
        .get(format!("{}apps/{}/public/publicRead", w.c.urls[0], w.app))
        .query(&[("args", json!({ "id": file }).to_string())])
        .send()
        .await
        .unwrap();
    assert_eq!(public.status().as_u16(), 404);

    // The export of one file and of the whole app, as a non-member.
    let mut out = Vec::new();
    assert!(w.carol[0]
        .export_ref(&w.app, &file, &mut out)
        .await
        .is_err());
    assert!(out.is_empty());
    let dir = tempfile::tempdir().unwrap();
    let whole = w.carol[0]
        .export_app(&w.app, dir.path(), Some(&mut w.carol_pk))
        .await;
    assert!(whole.is_err());
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());

    // A compute result is the one way file content can enter state: it is capped.
    assert_eq!(calimero_app_host::MAX_COMPUTE_RESULT_BYTES, 64 * 1024);
}
