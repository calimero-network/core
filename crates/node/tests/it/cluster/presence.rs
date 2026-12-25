//! Presence across nodes.

use super::*;

/// Ephemeral presence: members on different nodes see each other, live;
/// the newest seq wins and a retract shows them leaving; a heartbeat keeps an
/// entry alive on every node and silence expires it everywhere. Nothing of it
/// is in the app's log.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn presence_reaches_every_node_and_expires() {
    let c = Cluster::start(3).await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let (carol, _cpk) = signed_up(&c, 2, "carol").await;
    let (app, _) = deploy(
        &alice,
        "doc",
        kv_wasm(),
        json!({ "grants": [{ "kind": "anyone" }] }),
    )
    .await;
    let alice_id = account_id(&alice).await;

    let mut stream = Box::pin(bob.presence_stream(&app).await.unwrap());
    let (_, kind, snap) = stream.next().await.unwrap();
    assert_eq!(kind, "snapshot");
    assert_eq!(snap, json!([]));

    let _ = alice
        .apps()
        .presence_publish(
            &app,
            1,
            Some(Some(hex::encode(b"cursor:3")).as_deref()),
            None,
        )
        .await
        .unwrap();
    let (_, kind, d) = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kind, "presence");
    assert_eq!(d["account"], json!(alice_id));
    assert_eq!(d["state"], json!(hex::encode(b"cursor:3")));
    // A third node has it too.
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "the third node sees alice",
        || async {
            let present =
                carol.apps().presence_get(&app).await.map(wire).unwrap()["present"].clone();
            if present.as_array().unwrap().len() == 1 {
                Ok(())
            } else {
                Err(present)
            }
        },
    )
    .await;

    // An older seq does not win; a retract shows alice leaving.
    let _ = alice
        .apps()
        .presence_publish(&app, 0, Some(Some(hex::encode(b"stale")).as_deref()), None)
        .await
        .map(wire)
        .unwrap();
    let _ = alice
        .apps()
        .presence_publish(&app, 2, Some(None), None)
        .await
        .unwrap();
    let (_, _, d) = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(d["state"], Value::Null, "{d}");
    assert_eq!(
        bob.apps().presence_get(&app).await.map(wire).unwrap()["present"],
        json!([])
    );

    // Heartbeats keep an entry alive past the TTL on every node; silence ends it.
    let _ = alice
        .apps()
        .presence_publish(&app, 3, Some(Some(hex::encode(b"here")).as_deref()), None)
        .await
        .map(wire)
        .unwrap();
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = alice
            .apps()
            .presence_publish(&app, 3, Some(Some(hex::encode(b"here")).as_deref()), None)
            .await
            .unwrap();
    }
    for cl in [&bob, &carol] {
        assert_eq!(
            cl.apps().presence_get(&app).await.map(wire).unwrap()["present"]
                .as_array()
                .unwrap()
                .len(),
            1,
            "kept alive by heartbeats"
        );
    }
    tokio::time::sleep(Duration::from_millis(
        calimero_node::presence::PRESENCE_TTL_MS + 1_500,
    ))
    .await;
    for cl in [&alice, &bob, &carol] {
        assert_eq!(
            cl.apps().presence_get(&app).await.map(wire).unwrap()["present"],
            json!([])
        );
    }
}
