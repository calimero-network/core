//! Sessions across nodes: issued on one node and honoured, refreshed, signed out
//! and refused on the others.

use super::*;

/// Failover: a session outlives the node that issued it. Every node attests
/// each peer's session-signing key ahead of time, so with the issuer gone
/// another node still verifies the session, without a refresh (merobox
/// `kv-store-failover` and `frozen-leader` write through a survivor with the
/// session the dead or frozen node issued).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_outlives_the_node_that_issued_it() {
    let mut c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    set_through(&alice, &app, "a", "1").await.unwrap();
    let session = without_refresh(alice.session().await.unwrap());
    // Node 2 has never been shown a session node 1 issued.
    c.stop(0).await;
    let survivor = c.client(1);
    survivor.use_session(session).await;
    set_through(&survivor, &app, "b", "2")
        .await
        .expect("a write through a survivor with the stopped issuer's session");
}

/// A node's sessions survive its restart on the same data directory (a crash,
/// or a rolling upgrade of its binary): the key it signs them with is kept,
/// wrapped under its K_r, and attested again at start (merobox
/// `rolling-upgrade`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sessions_survive_a_restart_of_the_node_that_issued_them() {
    let mut c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    set_through(&alice, &app, "a", "1").await.unwrap();
    let session = without_refresh(alice.session().await.unwrap());
    c.restart(0).await;
    for i in [0, 1] {
        let cl = c.client(i);
        cl.use_session(session.clone()).await;
        set_through(&cl, &app, &format!("k{i}"), "v")
            .await
            .unwrap_or_else(|e| panic!("node {}: {e}", i + 1));
    }
}

/// A node that does not vote in the system group (a fourth node: the system
/// group has three voters) holds the session groups too, as a learner, so a
/// session signed out through a voter is refused there at once: judged on its
/// session group's state, not on root's copy, which knows nothing of the
/// sign-out ([design note](https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_signed_out_session_is_refused_on_a_node_that_does_not_vote() {
    let mut c = Cluster::start(3).await;
    let fourth = c.join().await;
    let fourth_id = fourth as u64 + 1;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let session = without_refresh(alice.session().await.unwrap());
    let there = c.client(fourth);
    there.use_session(session).await;
    let mut admitted = false;
    for _ in 0..100 {
        if there.auth().me().await.is_ok() {
            admitted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(admitted, "the fourth node takes alice's session");
    let voters = c.nodes[fourth]
        .as_ref()
        .unwrap()
        .node
        .system
        .status()
        .voters;
    assert!(
        !voters.contains(&fourth_id),
        "node {fourth_id} must not vote in the system group: {voters:?}"
    );

    let _ok = alice.auth().logout().await.unwrap();
    let answer = there.auth().me().await.map(wire);
    let e = answer.expect_err("a signed-out session must be refused on a node that does not vote");
    assert!(e.to_string().starts_with("401"), "{e}");
}

/// Once a node is removed, the sessions it issued verify nowhere: no node
/// keeps a removed node's signing key.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_nodes_sessions_are_refused() {
    let mut c = Cluster::start(3).await;
    let new = c.join().await;
    let new_id = new as u64 + 1;
    // Signed up on the new node: it issued the session.
    let mut issued = None;
    for _ in 0..100 {
        let cl = c.client(new);
        let mut pk = SoftAuthenticator::new("localhost", ORIGIN);
        if let Ok(s) = cl.sign_up(&mut pk, "alice").await {
            issued = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let full = issued.expect("signed up on the joined node");
    let session = without_refresh(full.clone());
    let other = c.client(0);
    other.use_session(session).await;
    let _me = other
        .auth()
        .me()
        .await
        .expect("another node takes the session");

    let mut removed = false;
    for _ in 0..100 {
        let leader = system_leader(&c).await;
        if ops_at(&c, leader)
            .await
            .ops()
            .remove_node(&new_id.to_string(), Some(&harness::operator_sign))
            .await
            .is_ok()
        {
            removed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(removed, "node {new_id} was never removed");
    let mut answer = Ok(Value::Null);
    for _ in 0..50 {
        answer = other.auth().me().await.map(wire);
        if answer.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let e = answer.expect_err("a removed node's session must be refused");
    assert!(e.to_string().starts_with("401"), "{e}");

    // A client holding the refresh token refreshes on that 401 on its own,
    // once, on the node it talks to (one that applied the removal), and sends
    // the request again.
    let refreshing = c.client(0);
    refreshing.use_session(full.clone()).await;
    let me = refreshing
        .auth()
        .me()
        .await
        .map(wire)
        .expect("the client refreshes the session on its own");
    assert!(me["accountId"].is_string(), "{me}");
    let now = refreshing.session().await.unwrap();
    assert_ne!(now.session_token, full.session_token, "a new session token");
    assert_ne!(now.refresh_token, full.refresh_token, "a new refresh token");
}

/// A passkey ceremony begun on one node finishes on another (a load balancer
/// in front of the cluster may send the two requests anywhere), and a
/// challenge is still used once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sign_in_begun_on_one_node_finishes_on_another() {
    use calimero_client::Passkey;
    let c = Cluster::start(3).await;
    let (_alice, mut pk) = signed_up(&c, 0, "alice").await;
    let begin = c
        .client(0)
        .auth()
        .login_begin(None, None, None, None)
        .await
        .map(wire)
        .unwrap();
    let challenge =
        calimero_identity::from_b64url(begin["options"]["challenge"].as_str().unwrap()).unwrap();
    let finish = json!({
        "challengeId": begin["challengeId"],
        "assertion": pk.get(&challenge),
    });
    let s = c
        .client(1)
        .transport()
        .json(Request::new(Method::POST, "auth/passkey/login/finish").json(finish.clone()))
        .await
        .unwrap();
    assert!(s["sessionToken"].is_string(), "{s}");
    for i in [0, 2] {
        let e = c
            .client(i)
            .transport()
            .json(Request::new(Method::POST, "auth/passkey/login/finish").json(finish.clone()))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("UNKNOWN_CHALLENGE"), "{e}");
    }
}

/// A refresh token presented again is a stolen copy, and the session ends,
/// whichever node it is presented to: a replica that has not applied the
/// exchange yet must not answer "unknown" and let the thief keep trying.
/// `read_wait: 0` stands for a replica further behind than a lookup waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_reused_refresh_token_revokes_the_session_on_a_lagging_node() {
    let c = Cluster::start_with(3, |cfg| cfg.read_wait = Duration::ZERO).await;
    for round in 0..10 {
        let (owner, _pk) = signed_up(&c, 0, &format!("owner{round}")).await;
        let stolen = owner.session().await.unwrap();
        let _rotated = owner.refresh().await.unwrap();
        let thief = c.client(1 + round % 2);
        thief.use_session(stolen).await;
        let e = thief.refresh().await.unwrap_err().to_string();
        assert!(e.contains("already used"), "round {round}: {e}");
        // The owner's node, with no wait to catch up, answers 401 once it applied the revocation.
        let owner = &owner;
        harness::poll::eventually(
            harness::poll::EVENTUALLY,
            &format!("round {round}: the owner's session ends"),
            || async move {
                match owner.auth().me().await {
                    Ok(_) => Err("still signed in".to_owned()),
                    Err(e) if e.to_string().starts_with("401") => Ok(()),
                    Err(e) => Err(e.to_string()),
                }
            },
        )
        .await;
    }
}

/// Wait until every node hosts every session group and each group has exactly one leader.
/// `Cluster::start` waits for one leader per session group, not for every node to host each
/// group, and a group may still be changing leader.
/// A test that holds the applies of the groups a node does not lead must take that set once
/// leadership has settled: a group without a leader yet reads as one the node does not lead,
/// and when the node then wins its election it leads a group whose applies it holds, so every
/// write routed there waits out `SYSTEM_WRITE_TIMEOUT`.
/// Spec: <https://calimero-network.github.io/core/protocol/sessions-and-authority/>
async fn session_groups_led(c: &Cluster) {
    use calimero_node::system::shard::SESSION_SHARDS;
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "every session group is hosted everywhere and has one leader",
        || {
            let leads: Vec<_> = c
                .nodes
                .iter()
                .flatten()
                .map(|r| r.node.session_leads())
                .collect();
            let hosted = leads.iter().all(|l| l.len() == SESSION_SHARDS as usize);
            let led_once = leads[0].iter().all(|(g, _)| {
                leads
                    .iter()
                    .filter(|l| l.iter().any(|(h, lead)| h == g && *lead))
                    .count()
                    == 1
            });
            hosted && led_once
        },
    )
    .await;
}

/// A stolen refresh token replayed on a node whose replica of the token's session group has not
/// applied even its sign-up still ends the session: the node knows neither the token nor its
/// session, but the token names its shard (`rt_s<k>.`), so the reuse is logged in that group,
/// not in root, which never held the token. The thief's node follows the group without leading
/// it, and holds the group's applies until a while after the replay reached it.
/// Spec: <https://calimero-network.github.io/core/protocol/sessions-and-authority/>
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stolen_token_replayed_where_its_session_is_unknown_ends_the_session() {
    use calimero_node::system::shard;
    let c = Cluster::start_with(3, |cfg| cfg.read_wait = Duration::ZERO).await;
    session_groups_led(&c).await;
    for attempt in 0..20 {
        let thief_at = 1 + attempt % 2;
        let node = &c.nodes[thief_at].as_ref().unwrap().node;
        let dir = node.config.data_dir.clone();
        let held: Vec<_> = node
            .session_leads()
            .into_iter()
            .filter_map(|(g, leads)| (!leads).then_some(g))
            .collect();
        for g in &held {
            calimero_log::testing::hold_apply(&dir, *g);
        }
        let release = |held: &[u64]| {
            for g in held {
                calimero_log::testing::release_apply(&dir, *g);
            }
        };
        let (owner, _pk) = signed_up(&c, 0, &format!("owner{attempt}")).await;
        let stolen = owner.session().await.unwrap();
        let group = shard::session_group(
            shard::refresh_shard(&stolen.refresh_token).expect("a session token names its shard"),
        );
        if !held.contains(&group) {
            // The thief's node leads the token's group: it knows the token.
            release(&held);
            continue;
        }
        let _rotated = owner.refresh().await.unwrap();
        let releaser = {
            let dir = dir.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                calimero_log::testing::release_apply(&dir, group);
            })
        };
        let thief = c.client(thief_at);
        thief.use_session(stolen).await;
        let replayed = thief.refresh().await;
        let _released = releaser.await;
        release(&held);
        let e = replayed.unwrap_err().to_string();
        assert!(e.contains("already used"), "attempt {attempt}: {e}");
        let owner = &owner;
        harness::poll::eventually(
            harness::poll::EVENTUALLY,
            "the owner's session ends",
            || async move {
                match owner.auth().me().await {
                    Ok(_) => Err("still signed in".to_owned()),
                    Err(e) if e.to_string().starts_with("401") => Ok(()),
                    Err(e) => Err(e.to_string()),
                }
            },
        )
        .await;
        return;
    }
    panic!("no sign-in landed on a session group its thief's node follows without leading");
}

/// A node that forwards a client's system write to another node's leader answers once it applied
/// that write itself, so the client's next request to it sees what it was told it wrote: the
/// session a sign-in opened refreshes at once on the node it signed in through, with no
/// `read_wait` to hide the lag. The node leads none of the session groups whose applies it holds,
/// so the sign-in's `CreateRefresh` is forwarded and its apply here waits on the hold, released a
/// while after the entry reached it.
/// Spec: <https://calimero-network.github.io/core/protocol/write-path/#forwarded-system-writes-are-read-where-they-were-asked>
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_forwarded_sign_in_refreshes_at_once_on_the_node_it_went_through() {
    use calimero_node::system::shard;
    let c = Cluster::start_with(3, |cfg| cfg.read_wait = Duration::ZERO).await;
    session_groups_led(&c).await;
    let (_owner, mut pk) = signed_up(&c, 0, "owner").await;
    for attempt in 0..20 {
        // The node that leads the fewest session groups, and the groups it does not lead.
        let i = (0..3)
            .min_by_key(|i| {
                let n = &c.nodes[*i].as_ref().unwrap().node;
                n.session_leads().iter().filter(|(_, l)| *l).count()
            })
            .unwrap();
        let node = &c.nodes[i].as_ref().unwrap().node;
        let dir = node.config.data_dir.clone();
        let held: Vec<_> = node
            .session_leads()
            .into_iter()
            .filter_map(|(g, leads)| (!leads).then_some(g))
            .collect();
        for g in &held {
            calimero_log::testing::hold_apply(&dir, *g);
        }
        let mut releaser = {
            let (dir, held) = (dir.clone(), held.clone());
            tokio::spawn(async move {
                let waiting = || {
                    held.iter()
                        .any(|g| calimero_log::testing::apply_waiting(&dir, *g))
                };
                while !waiting() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                tokio::time::sleep(Duration::from_millis(1500)).await;
                for g in &held {
                    calimero_log::testing::release_apply(&dir, *g);
                }
            })
        };
        let client = c.client(i);
        let signed_in = client.sign_in(&mut pk).await.unwrap();
        // The session's group is named by its refresh token: whether the sign-in's entry
        // reached a held group here is known now (else it landed on a group this node leads,
        // and the attempt shows nothing).
        let group = shard::session_group(
            shard::refresh_shard(&signed_in.refresh_token)
                .expect("a session token names its shard"),
        );
        let hit = held.contains(&group);
        if hit {
            let refreshed = client.refresh().await;
            let me = client.auth().me().await;
            tokio::time::timeout(Duration::from_secs(5), &mut releaser)
                .await
                .expect("the sign-in's entry reached the held group")
                .unwrap();
            let _refreshed =
                refreshed.unwrap_or_else(|e| panic!("attempt {attempt}, node {i}: refresh: {e}"));
            let _me = me.unwrap_or_else(|e| panic!("attempt {attempt}, node {i}: /me: {e}"));
            return;
        }
        releaser.abort();
        for g in &held {
            calimero_log::testing::release_apply(&dir, *g);
        }
    }
    panic!("no sign-in landed on a session group its node does not lead");
}

/// Removing a passkey ends the sessions opened with it, a refresh token used twice ends its
/// session, a confirm method never answers through `/views`, and a read-only or app-scoped API
/// key acts only within its scope.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sessions_confirmations_and_key_scopes_hold() {
    let c = Cluster::start(3).await;
    let (laptop, mut pk) = signed_up(&c, 0, "alice").await;

    // Removing a passkey ends the sessions opened with it.
    let mut phone_key = SoftAuthenticator::new("localhost", ORIGIN);
    let phone_cred = laptop.add_passkey(&mut phone_key, &mut pk).await.unwrap();
    let phone = c.client(1);
    let _s = phone.sign_in(&mut phone_key).await.unwrap();
    assert!(phone.auth().me().await.is_ok());
    let _ok = laptop
        .auth()
        .passkey_remove(&phone_cred, Some(&mut pk))
        .await
        .unwrap();
    let e = phone.auth().me().await.unwrap_err();
    assert!(e.to_string().starts_with("401"), "{e}");
    let e = phone.refresh().await.unwrap_err();
    assert!(e.to_string().starts_with("401"), "{e}");
    assert!(
        laptop.auth().me().await.is_ok(),
        "the other device stays signed in"
    );

    // A refresh token used twice is a stolen copy: the session ends.
    let before = laptop.session().await.unwrap();
    let _after = laptop.refresh().await.unwrap();
    let thief = c.client(2);
    thief.use_session(before).await;
    let e = thief.refresh().await.unwrap_err();
    assert!(e.to_string().contains("already used"), "{e}");
    let e = laptop.auth().me().await.unwrap_err();
    assert!(e.to_string().starts_with("401"), "{e}");

    // A confirm method (the kv fixture's `clear`) does not answer through /views.
    let (bob, mut pk) = signed_up(&c, 0, "bob").await;
    let (app, _ctx) = deploy(&bob, "kv", kv_wasm(), json!({})).await;
    let e = bob
        .apps()
        .view(
            &app,
            "clear",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("APP_ERROR"), "{e}");
    assert_eq!(e.details().unwrap()["code"], "ConfirmNotAView", "{e}");

    // A read-only key installs nothing; an app-scoped key starts no app.
    let (_id, read_only) = bob
        .auth()
        .apikey_create(typed(json!({ "readOnly": true })), Some(&mut pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let svc = c.client(0);
    svc.use_api_key(&read_only).await;
    let e = svc
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "{e}");
    let (_id, scoped) = bob
        .auth()
        .apikey_create(
            typed(json!({ "apps": [app], "methods": ["set"] })),
            Some(&mut pk),
        )
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let svc = c.client(0);
    svc.use_api_key(&scoped).await;
    let bundle = bob
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let e = svc
        .apps()
        .create(typed(json!({ "name": "new", "bundle": bundle })))
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "{e}");
}
