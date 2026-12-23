//! Apps through the client: transfers, creation from a package, deletion, and
//! the last write each node reports.

use super::*;

/// Ownership transfer: the owner hands an app to another account
/// with a passkey assertion; the new owner then decides, the old one no longer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_owner_transfers_an_app_with_their_passkey() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    // An organization's app goes only to a member: Bob joins the app's organization
    // (made with it) first.
    let org = alice.apps().get(&app).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice
        .orgs()
        .invite_create(
            &org,
            typed(json!({ "role": "member" })),
            Some(&mut alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let e = alice
        .apps()
        .transfer(&app, &bob_id, None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let e = bob
        .apps()
        .transfer(&app, &bob_id, None, None, None)
        .await
        .unwrap_err();
    assert!(!e.to_string().contains("CONFIRM_REQUIRED"), "{e}");
    alice
        .apps()
        .transfer(&app, &bob_id, None, None, Some(&mut alice_pk))
        .await
        .unwrap();
    let a = bob.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(a["owner"], json!(bob_id), "{a}");
    // Alice stays the organization's owner, whose admins keep deleting its apps; the
    // app's new owner decides as its owner now.
    let _ok = bob
        .apps()
        .metadata(&app, json!({ "by": "bob" }))
        .await
        .unwrap();
    let _gone = bob.apps().delete(&app).await.unwrap();
}

/// The client's own calls for what the Python client and merobox reach through
/// it: an app from a package release, a confirmed DELETE (an organization) and
/// signing out on every device.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_client_creates_from_a_package_deletes_confirmed_and_signs_out_everywhere() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("Alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let _ = alice
        .packages()
        .upload(
            mpk("com.test.client", "1.0.0", &kv_wasm(), &publisher),
            None,
        )
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "package": "com.test.client", "version": "1.0.0" }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();

    let org = alice
        .orgs()
        .create("doomed", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let refused = alice.orgs().delete(&org, None).await.unwrap_err();
    assert_eq!(refused.code(), Some("CONFIRM_REQUIRED"));
    let _ = alice.orgs().delete(&org, Some(&mut pk)).await.unwrap();
    let status = |e: calimero_client::Error| match e {
        calimero_client::Error::Api { status, .. } => status,
        calimero_client::Error::WrongNode { .. } => 421,
        calimero_client::Error::Transport(e) => panic!("{e}"),
    };
    assert_eq!(
        status(alice.orgs().get(&org, None, None).await.unwrap_err()),
        404
    );

    let laptop = c.client(1);
    let _s = laptop.sign_in(&mut pk).await.unwrap();
    let _ = alice.auth().logout_all().await.unwrap();
    assert_eq!(status(laptop.auth().me().await.unwrap_err()), 401);
}

/// Unix seconds now, as the test's own clock reads it.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// `app`'s `lastWriteAt` in `route`'s report as `cl` reads it, once it names
/// one (a follower may apply the write a moment after it commits).
async fn reported_last_write(cl: &Client, route: &str, app: &str) -> u64 {
    for _ in 0..100 {
        let a = reported_app(cl, route, app).await;
        if let Some(at) = a["lastWriteAt"].as_u64() {
            return at;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{route} never named {app}'s last write");
}

/// When an app last committed a write (mdma's "last used"): `lastWriteAt` in
/// the operator's `GET /ops/apps`, the owner's `GET /auth/apps` and
/// `GET /apps/{app}/storage`. Nothing before the first write. The leader
/// stamps the time into the entry, so every node names the same second: a
/// replica from its own state, the node that holds no replica by asking one.
/// A restarted replica reads it back from its state.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_last_write_is_the_same_on_every_node_and_survives_a_restart() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it counts which of its four nodes hold a
    // replica, by index.
    let mut c = Cluster::start_dense(4).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _ctx) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let operator = ops(&c).await;
    let a = reported_app(&operator, "ops/apps", &app).await;
    assert_eq!(a["lastWriteAt"], Value::Null, "no write yet: {a}");

    let before = unix_now();
    set_through(&alice, &app, "k", "v").await.unwrap();
    let after = unix_now();
    let at = reported_last_write(&operator, "ops/apps", &app).await;
    assert!(before <= at && at <= after, "{before} <= {at} <= {after}");

    // Three of the four nodes hold a replica; the fourth asks one.
    let outside: Vec<usize> = (0..4)
        .filter(|i| {
            c.nodes[*i]
                .as_ref()
                .is_some_and(|r| r.node.hosted(&app).is_none())
        })
        .collect();
    assert_eq!(outside.len(), 1, "one node holds no replica");
    for i in 0..4 {
        let cl = c.client(i);
        cl.use_api_key("ops-secret").await;
        assert_eq!(
            reported_last_write(&cl, "ops/apps", &app).await,
            at,
            "node {}",
            i + 1
        );
    }
    assert_eq!(reported_last_write(&alice, "auth/apps", &app).await, at);
    let storage = alice.apps().storage(&app).await.map(wire).unwrap();
    assert_eq!(storage["lastWriteAt"], json!(at), "{storage}");

    // A replica restarted on its data directory reads the same time back
    // from its own state.
    let replica = (0..4).find(|i| !outside.contains(i)).unwrap();
    c.restart(replica).await;
    let mut kept = None;
    for _ in 0..100 {
        kept = c.nodes[replica]
            .as_ref()
            .and_then(|r| r.node.hosted(&app))
            .and_then(|g| g.read_local(|m, _| m.last_write_ms()));
        if kept.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(kept.map(|ms| ms / 1000), Some(at), "node {}", replica + 1);
    let cl = c.client(replica);
    cl.use_api_key("ops-secret").await;
    assert_eq!(reported_last_write(&cl, "ops/apps", &app).await, at);
}
