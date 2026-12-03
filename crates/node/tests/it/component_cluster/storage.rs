//! A component's storage: the ABI, storage and blob routes, blobs held by
//! references, and search over its tables.

use super::*;

/// The endpoints that read an app's code or storage answer for a component: `/abi`
/// is the ABI the component embeds, `/storage` counts its keys, and the blob routes
/// list its blobs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_abi_storage_and_blob_routes_answer_for_a_component() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let component = kv_wasm();
    let embedded = calimero_app_build::abi_of(&component).unwrap().unwrap();
    let bundle = alice
        .packages()
        .bundle_put(component)
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
        )
        .await
        .unwrap();

    let abi = alice.apps().abi(&app).await.map(wire).unwrap();
    assert_eq!(abi["bundle"], json!(bundle));
    assert_eq!(abi["abi"], embedded, "not the component's own ABI");
    assert!(abi["abi"]["methods"]["set"].is_object());

    let storage = alice.apps().storage(&app).await.map(wire).unwrap();
    assert!(
        storage["keys"].as_u64().is_some_and(|k| k >= 1),
        "{storage}"
    );
    assert!(
        storage["bytes"].as_u64().is_some_and(|b| b > 0),
        "{storage}"
    );
    assert_eq!(storage["blobs"], json!(0));

    // The blob routes answer for a component: nothing uploaded yet.
    assert_eq!(
        alice.apps().blob_list(&app).await.map(wire).unwrap()["blobs"],
        json!([])
    );
    let id = "00".repeat(32);
    let e = alice.apps().blob_info(&app, &id).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let e = alice
        .apps()
        .blob_download(&app, &id, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
}

/// A component's blob is uploaded through the node, referred to from state by a
/// typed `BlobRef`, read and granted from runs, and held for as long as state refers
/// to it; once idle past its time every replica forgets it and the bytes go.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_components_blobs_are_held_by_references_and_granted() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();

    let up = alice
        .transport()
        .json(
            Request::new(Method::POST, format!("apps/{app}/blobs"))
                .bytes("text/plain", b"hello".to_vec()),
        )
        .await
        .unwrap();
    let id = up["id"].as_str().unwrap().to_owned();
    assert_eq!(up["size"], json!(5));
    assert_eq!(
        alice.apps().blob_info(&app, &id).await.map(wire).unwrap()["size"],
        json!(5)
    );
    let r = alice
        .apps()
        .call(
            &app,
            "attach",
            Some(json!({ "name": "greeting", "blob": id })),
            None,
            None,
        )
        .await
        .unwrap();
    for i in 0..3 {
        applied_past(&c, i, &app, r.index - 1).await;
    }
    assert_eq!(
        strong_view(&alice, &app, "file", json!({ "name": "greeting" })).await,
        json!({ "id": id, "size": "5", "mime": "text/plain" })
    );
    assert_eq!(
        alice.apps().blob_download(&app, &id, None).await.unwrap(),
        b"hello"
    );

    // A grant from a run downloads without a session, on any node, until it expires.
    let grant = strong_view(
        &alice,
        &app,
        "share",
        json!({ "name": "greeting", "ttl": 60 }),
    )
    .await;
    let grant = grant.as_str().unwrap().to_owned();
    let anonymous = c.client(2);
    assert_eq!(
        anonymous
            .apps()
            .blob_download(&app, &id, Some(&grant))
            .await
            .unwrap(),
        b"hello"
    );
    let e = anonymous
        .apps()
        .blob_download(&app, &id, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{e}");
    let forged = format!("9{grant}");
    let e = anonymous
        .apps()
        .blob_download(&app, &id, Some(&forged))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");

    // A value may refer only to a blob the app holds.
    let e = alice
        .apps()
        .call(
            &app,
            "attach",
            Some(json!({ "name": "x", "blob": "11".repeat(32) })),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("TRAP"), "{e}");

    // An upload nobody refers to, and the referred one once detached, go after their
    // idle time; the referred one stays until then.
    let idle = alice
        .transport()
        .json(
            Request::new(Method::POST, format!("apps/{app}/blobs"))
                .bytes("text/plain", b"never attached".to_vec()),
        )
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.advance_all(2 * 3_600_000);
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "tick", "value": "1" })),
            None,
            None,
        )
        .await
        .unwrap();
    let e = alice.apps().blob_info(&app, &idle).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    assert_eq!(
        alice.apps().blob_info(&app, &id).await.map(wire).unwrap()["size"],
        json!(5)
    );
    let _r = alice
        .apps()
        .call(
            &app,
            "detach",
            Some(json!({ "name": "greeting" })),
            None,
            None,
        )
        .await
        .unwrap();
    c.advance_all(2 * 3_600_000);
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "tick", "value": "2" })),
            None,
            None,
        )
        .await
        .unwrap();
    crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the idle blob is forgotten",
        || async {
            let listed = alice.apps().blob_list(&app).await.map(wire).unwrap();
            if listed["blobs"] == json!([])
                && alice.apps().blob_download(&app, &id, None).await.is_err()
            {
                Ok(())
            } else {
                Err(listed)
            }
        },
    )
    .await;
    // The bytes left every node's store too (the leader collected them).
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the bytes of the forgotten blobs leave every store",
        || {
            c.nodes.iter().flatten().all(|r| {
                r.node.engine.get_blob(&id).ok().flatten().is_none()
                    && r.node.engine.get_blob(&idle).ok().flatten().is_none()
            })
        },
    )
    .await;
}

/// The host keeps a full-text index of a table's declared fields from the
/// component's state, and views on any replica query it as of the state they read.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn views_search_a_components_tables_as_they_change() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let mut last = 0;
    for (id, title, body) in [
        ("1", "Groceries", "milk and eggs"),
        ("2", "Trip", "pack the eggs carefully"),
        ("3", "Work", "quarterly plans"),
    ] {
        last = alice
            .apps()
            .call(
                &app,
                "note",
                Some(json!({ "id": id, "title": title, "body": body })),
                None,
                None,
            )
            .await
            .unwrap()
            .index;
    }
    let sorted = |v: Value| {
        let mut ids: Vec<String> = serde_json::from_value(v).unwrap();
        ids.sort();
        ids
    };
    assert_eq!(
        sorted(strong_view(&alice, &app, "findNotes", json!({ "text": "eggs" })).await),
        ["1", "2"]
    );
    // Every replica builds its own index from the state it applied.
    for i in 0..3 {
        let cl = c.client(i);
        let _s = cl.sign_in(&mut pk).await.unwrap();
        let v = cl
            .apps()
            .view(
                &app,
                "findNotes",
                Some(json!({ "text": "quarterly" })),
                Some(ViewsRequestConsistency::Stale),
                Some(last),
            )
            .await
            .unwrap();
        assert_eq!(v.result, json!(["3"]), "node {i}");
    }
    // Updates and removals reach the index before the next view reads.
    let _r = alice
        .apps()
        .call(
            &app,
            "note",
            Some(json!({ "id": "3", "title": "Work", "body": "eggs too" })),
            None,
            None,
        )
        .await
        .unwrap();
    let _r = alice
        .apps()
        .call(&app, "dropNote", Some(json!({ "id": "1" })), None, None)
        .await
        .unwrap();
    assert_eq!(
        sorted(strong_view(&alice, &app, "findNotes", json!({ "text": "eggs" })).await),
        ["2", "3"]
    );
    // A call of a declared view runs as a strong view, so it may search too.
    let r = alice
        .apps()
        .call(
            &app,
            "findNotes",
            Some(json!({ "text": "eggs" })),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(sorted(r.result), ["2", "3"]);
}

/// The owner deletes a component's blob; it is gone whatever refers to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_owner_deletes_a_components_blob() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let id = alice
        .apps()
        .blob_upload(&app, b"bytes".to_vec(), None)
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = alice
        .apps()
        .call(
            &app,
            "attach",
            Some(json!({ "name": "f", "blob": id })),
            None,
            None,
        )
        .await
        .unwrap();
    let _d = alice.apps().blob_delete(&app, &id).await.unwrap();
    assert_eq!(
        alice.apps().blob_list(&app).await.map(wire).unwrap()["blobs"],
        json!([])
    );
    assert_eq!(
        strong_view(&alice, &app, "file", json!({ "name": "f" })).await,
        json!(null)
    );
    let e = alice
        .apps()
        .blob_download(&app, &id, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
}

/// The blob routes judge access first. A caller who can't reach a private
/// component app gets `404` on every blob route (as on any route), never an answer
/// that would tell them it exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_blob_routes_hide_a_private_component_app_from_outsiders() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let id = "00".repeat(32);
    let status = |e: calimero_client::Error| match e {
        calimero_client::Error::Api { status, code, .. } => (status, code),
        other => panic!("{other:?}"),
    };
    let not_found = (404, "NOT_FOUND".to_owned());
    assert_eq!(
        status(bob.apps().blob_list(&app).await.unwrap_err()),
        not_found,
        "list"
    );
    assert_eq!(
        status(bob.apps().blob_info(&app, &id).await.unwrap_err()),
        not_found,
        "info"
    );
    assert_eq!(
        status(bob.apps().blob_download(&app, &id, None).await.unwrap_err()),
        not_found,
        "download"
    );
    assert_eq!(
        status(bob.apps().blob_delete(&app, &id).await.unwrap_err()),
        not_found,
        "delete"
    );
    assert_eq!(
        status(
            bob.apps()
                .blob_upload(&app, b"x".to_vec(), None)
                .await
                .unwrap_err()
        ),
        not_found,
        "upload"
    );
    // Its owner gets the app's blobs.
    assert_eq!(
        alice.apps().blob_list(&app).await.map(wire).unwrap()["blobs"],
        json!([])
    );
}
