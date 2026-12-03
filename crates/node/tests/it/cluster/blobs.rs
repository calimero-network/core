//! Blobs and storage: upload caps, listing, deletion and inspection.

use super::*;

/// A blob reaches the other nodes base64-encoded inside a sealed request
/// capped at 64 MiB, so the node refuses one too large to spread (413) before
/// keeping any of it, instead of storing it and failing to reach a majority.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_blob_too_large_to_reach_the_other_nodes_is_refused_up_front() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (files, _) = deploy(&alice, "files", kv_wasm(), json!({})).await;
    let e = alice
        .apps()
        .blob_upload(&files, vec![7u8; 48 * 1024 * 1024], None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("TOO_LARGE"), "{e}");
    let listed = alice.apps().blob_list(&files).await.map(wire).unwrap();
    assert_eq!(listed["blobs"], json!([]), "{listed}");
}

/// An upload past the sealed channel's own cap is answered `413 TOO_LARGE`
/// naming the cap, not dropped mid-upload: merobox's 100 and 250 MiB blob
/// sweep saw the connection closed with no answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upload_past_the_sealed_cap_is_answered_413() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (files, _) = deploy(&alice, "files", kv_wasm(), json!({})).await;
    let cap = calimero_sealed::server::MAX_SEALED_BYTES;
    for size in [cap + 1, 100 << 20] {
        let e = alice
            .apps()
            .blob_upload(&files, vec![7u8; size], None)
            .await
            .unwrap_err();
        let Error::Api {
            status, message, ..
        } = &e
        else {
            panic!("{size} bytes: not an answer from the node: {e:#}");
        };
        assert_eq!((*status, e.code()), (413, Some("TOO_LARGE")), "{e}");
        assert!(message.contains("64 MiB"), "{e}");
    }
    // The session still works after a refusal.
    let listed = alice.apps().blob_list(&files).await.map(wire).unwrap();
    assert_eq!(listed["blobs"], json!([]), "{listed}");
}

/// Blob list, info and delete, app storage size, the app's ABI and
/// usage. A deleted blob is the app's no longer; its bytes leave every node
/// once no other app holds the same content, and never while one does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn blobs_list_and_delete_and_storage_is_inspectable() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let (a1, _) = deploy(
        &alice,
        "one",
        kv_wasm(),
        json!({ "grants": [{ "kind": "anyone" }] }),
    )
    .await;
    let (a2, _) = deploy(&alice, "two", kv_wasm(), json!({})).await;
    let bytes = b"the same picture".to_vec();
    let up = alice
        .apps()
        .blob_upload(&a1, bytes.clone(), None)
        .await
        .map(wire)
        .unwrap();
    let id = up["id"].as_str().unwrap().to_owned();
    let _ = alice
        .apps()
        .blob_upload(&a2, bytes.clone(), None)
        .await
        .unwrap();
    let other = alice
        .apps()
        .blob_upload(&a1, b"another".to_vec(), None)
        .await
        .map(wire)
        .unwrap();

    let listed = alice.apps().blob_list(&a1).await.map(wire).unwrap();
    assert_eq!(listed["blobs"].as_array().unwrap().len(), 2, "{listed}");
    let info = alice.apps().blob_info(&a1, &id).await.map(wire).unwrap();
    assert_eq!(info["size"], json!(bytes.len()));
    // The base58 id apps print works too.
    let b58 = up["blobId"].as_str().unwrap();
    assert_eq!(
        alice.apps().blob_info(&a1, b58).await.map(wire).unwrap()["id"],
        json!(id)
    );

    let _ = alice
        .apps()
        .call(
            &a1,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
        )
        .await
        .unwrap();
    let storage = alice.apps().storage(&a1).await.map(wire).unwrap();
    assert_eq!(storage["blobs"], json!(2), "{storage}");
    assert_eq!(storage["blobBytes"], json!(bytes.len() + b"another".len()));
    assert!(storage["keys"].as_u64().unwrap() >= 1, "{storage}");
    let abi = alice.apps().abi(&a1).await.map(wire).unwrap();
    assert!(abi.get("bundle").is_some(), "{abi}");
    let usage = alice.auth().usage().await.map(wire).unwrap();
    assert_eq!(usage["apps"], json!(2), "{usage}");
    assert!(usage["quotas"]["maxAppsPerAccount"].as_u64().is_some());

    // Only the owner (or an org admin) deletes; a caller of a public app cannot.
    assert!(bob.apps().blob_delete(&a1, &id).await.is_err());
    let _ = alice.apps().blob_delete(&a1, &id).await.unwrap();
    assert!(alice.apps().blob_info(&a1, &id).await.is_err());
    assert!(alice.apps().blob_download(&a1, &id, None).await.is_err());
    // The other app holds the same bytes: they stay everywhere they were.
    assert_eq!(
        alice.apps().blob_download(&a2, &id, None).await.unwrap(),
        bytes
    );
    let held_somewhere = |c: &Cluster| {
        c.nodes
            .iter()
            .flatten()
            .filter(|r| r.node.engine.get_blob(&id).unwrap().is_some())
            .count()
    };
    assert!(held_somewhere(&c) >= 2, "a majority kept the shared bytes");

    // Once the last app lets it go, no node keeps the bytes.
    let _ = alice.apps().blob_delete(&a2, &id).await.map(wire).unwrap();
    assert_eq!(held_somewhere(&c), 0, "the bytes outlived every app");
    // The app's other blob is untouched.
    let other_id = other["id"].as_str().unwrap();
    assert_eq!(
        alice
            .apps()
            .blob_download(&a1, other_id, None)
            .await
            .unwrap(),
        b"another".to_vec()
    );
}
