//! Presence across nodes.

use super::*;

/// The accounts `cl` sees present in `app`.
async fn accounts_present(cl: &Client, app: &str) -> std::collections::BTreeSet<String> {
    let got = cl.apps().presence_get(app).await.map(wire).unwrap();
    let present = got["present"].as_array().unwrap();
    let account = |p: &Value| p["account"].as_str().unwrap().to_owned();
    present.iter().map(account).collect()
}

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
    let bob_id = account_id(&bob).await;
    for (who, seq) in [(&alice, 3), (&bob, 1)] {
        let _ = who
            .apps()
            .presence_publish(&app, seq, Some(Some(hex::encode(b"here")).as_deref()), None)
            .await
            .unwrap();
    }
    let both = [alice_id.clone(), bob_id].into();
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "every node sees both",
        || async {
            for cl in [&alice, &bob, &carol] {
                let now = accounts_present(cl, &app).await;
                if now != both {
                    return Err(now);
                }
            }
            Ok(())
        },
    )
    .await;
    let silent = Duration::from_millis(calimero_node::presence::PRESENCE_TTL_MS + 1_500);
    let until = tokio::time::Instant::now() + silent;
    while tokio::time::Instant::now() < until {
        let _ = alice
            .apps()
            .presence_publish(&app, 3, Some(Some(hex::encode(b"here")).as_deref()), None)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        for cl in [&alice, &bob, &carol] {
            let now = accounts_present(cl, &app).await;
            assert!(now.contains(&alice_id), "kept alive by heartbeats: {now:?}");
        }
    }
    for cl in [&alice, &bob, &carol] {
        assert_eq!(
            accounts_present(cl, &app).await,
            [alice_id.clone()].into(),
            "alice's heartbeats keep one entry, bob's silence ended the other"
        );
    }
}

/// A stream that missed members leaving gets everyone present again, so it shows none of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_that_missed_members_leaving_no_longer_shows_them() {
    // Members are published on node 0 itself, so it serves the stream.
    let c = Cluster::start_dense(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "doc", kv_wasm(), json!({})).await;
    let node = c.nodes[0].as_ref().unwrap().node.clone();
    let publish = |account: &str, seq: u64, state: Option<&str>| {
        let update = calimero_node::presence::Update {
            app: app.clone(),
            account: account.to_owned(),
            device: "d".to_owned(),
            seq,
            state: state.map(str::to_owned),
            to: Vec::new(),
            visitor: false,
        };
        let _applied = (node.presence).apply(&update, calimero_node::types::now_ms());
    };
    let guests: Vec<String> = (0..50).map(|i| format!("guest{i}")).collect();
    guests.iter().for_each(|g| publish(g, 1, Some("01")));
    let mut stream = Box::pin(alice.presence_stream(&app).await.unwrap());
    let mut shown = std::collections::BTreeMap::new();
    let mut leaving = true;
    let caught_up = async {
        while shown.get("carol") != Some(&json!("ff")) {
            let (_, kind, data) = stream.next().await.unwrap();
            if kind == "snapshot" {
                shown.clear();
            }
            for d in data.as_array().unwrap_or(&vec![data.clone()]) {
                let account = d["account"].as_str().unwrap().to_owned();
                let _was = match &d["state"] {
                    Value::Null => shown.remove(&account),
                    state => shown.insert(account, state.clone()),
                };
            }
            if std::mem::take(&mut leaving) {
                assert_eq!(shown.len(), guests.len());
                // Far more than the stream holds, faster than it reads.
                for (seq, guest) in (0..5_000).zip(guests.iter().cycle()) {
                    publish(guest, 2, None);
                    publish("carol", seq, Some("00"));
                }
                publish("carol", 5_000, Some("ff"));
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), caught_up)
        .await
        .unwrap();
    assert_eq!(shown.len(), 1, "every guest left: {shown:?}");
}
