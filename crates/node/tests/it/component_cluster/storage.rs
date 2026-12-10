//! A component's storage: the ABI, storage and blob routes, blobs held by
//! references, and search over its tables.

use super::*;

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
            None,
        )
        .await
        .unwrap();
    let _r = alice
        .apps()
        .call(
            &app,
            "dropNote",
            Some(json!({ "id": "1" })),
            None,
            None,
            None,
        )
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
            None,
        )
        .await
        .unwrap();
    assert_eq!(sorted(r.result), ["2", "3"]);
}
