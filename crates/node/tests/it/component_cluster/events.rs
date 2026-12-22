//! Event and presence streams: each audience reaches only its members, and a
//! removal or revocation ends a stream.

use std::collections::VecDeque;

use super::*;

/// A member removed from the organization stops receiving its apps' events.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn removed_member_stops_receiving_org_events() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = s(
        alice
            .orgs()
            .create("Acme", None, None)
            .await
            .map(wire)
            .unwrap(),
        "orgId",
    );
    for member in [&bob, &carol] {
        let token = s(
            alice
                .orgs()
                .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
                .await
                .map(wire)
                .unwrap(),
            "token",
        );
        let _r = member.orgs().invite_redeem(&token).await.unwrap();
    }
    let bob_id = s(bob.auth().me().await.map(wire).unwrap(), "accountId");
    let bundle = alice
        .packages()
        .bundle_put(wasm("team-space"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "bundle": &bundle, "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();

    let mut bob_events = bob.events(&app, 0).await.unwrap();
    let mut carol_events = carol.events(&app, 0).await.unwrap();
    let _r = alice
        .apps()
        .call(
            &app,
            "announce",
            Some(json!({ "text": "one" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    for stream in [&mut bob_events, &mut carol_events] {
        let (_id, kind, data) = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kind, "Announced");
        assert_eq!(data["text"], "one");
    }

    let _r = alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    // Every replica has applied the removal before the next event.
    for r in c.nodes.iter().flatten() {
        let applied = r.node.system.status().last_log.unwrap_or(0);
        assert!(
            r.node
                .system
                .wait_applied(applied, Duration::from_secs(5))
                .await
        );
    }
    let _r = alice
        .apps()
        .call(
            &app,
            "announce",
            Some(json!({ "text": "two" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let (_id, _kind, data) = tokio::time::timeout(Duration::from_secs(5), carol_events.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(data["text"], "two");
    let got = tokio::time::timeout(Duration::from_secs(2), bob_events.next()).await;
    assert!(
        !matches!(got, Ok(Some(_))),
        "a removed member still received {got:?}"
    );
}

/// The intermittent CI failure of `removed_member_stops_receiving_org_events`, made
/// certain: the replica serving a removed member's event stream judged each event on its
/// own system state, which an app event can overtake (the app's log and the system log are
/// different logs). Here that replica's system log is held back while the removal commits
/// on the other two and the app's next event reaches it: the event was made after the
/// removal committed, so it must never reach the removed member.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_event_after_a_removal_never_reaches_the_removed_member_on_a_lagging_replica() {
    // A held replica must not campaign while it waits (it would not hear the leader).
    let c = Cluster::start_with(3, |cfg| {
        cfg.raft.election_min_ms = 5_000;
        cfg.raft.election_max_ms = 6_000;
    })
    .await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let leader = (0..3)
        .find(|i| node(*i).system.status().is_leader)
        .expect("a system leader");
    let lagging = (0..3).find(|i| *i != leader).unwrap();
    let other = (0..3).find(|i| *i != leader && *i != lagging).unwrap();
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, _b) = signed_up(&c, lagging, "bob").await;
    let (carol, _c) = signed_up(&c, other, "carol").await;
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = s(
        alice
            .orgs()
            .create("Acme", None, None)
            .await
            .map(wire)
            .unwrap(),
        "orgId",
    );
    for member in [&bob, &carol] {
        let token = s(
            alice
                .orgs()
                .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
                .await
                .map(wire)
                .unwrap(),
            "token",
        );
        let _r = member.orgs().invite_redeem(&token).await.unwrap();
    }
    let bob_id = s(bob.auth().me().await.map(wire).unwrap(), "accountId");
    let bundle = alice
        .packages()
        .bundle_put(wasm("team-space"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "bundle": &bundle, "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();

    // Bob's stream is served by the replica on his node; Carol's by another.
    let mut bob_events = bob.events(&app, 0).await.unwrap();
    let mut carol_events = carol.events(&app, 0).await.unwrap();
    let _r = alice
        .apps()
        .call(
            &app,
            "announce",
            Some(json!({ "text": "one" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    for stream in [&mut bob_events, &mut carol_events] {
        let (_id, kind, data) = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kind, "Announced");
        assert_eq!(data["text"], "one");
    }

    // Bob's replica stops applying the system log; the removal commits on the other two.
    let held = node(lagging);
    held.hold_system_log(true);
    let _r = alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    assert!(
        held.sys(|s| s
            .apps
            .records
            .get(&app)
            .is_some_and(|r| s.may_reach_self(r, Some(&bob_id)))),
        "the held replica must still hold Bob's membership"
    );
    let _r = alice
        .apps()
        .call(
            &app,
            "announce",
            Some(json!({ "text": "two" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let (_id, _kind, data) = tokio::time::timeout(Duration::from_secs(5), carol_events.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(data["text"], "two");
    // The event has reached Bob's replica by now; let it apply the system log a moment later.
    tokio::time::sleep(Duration::from_millis(500)).await;
    held.hold_system_log(false);
    let got = tokio::time::timeout(Duration::from_secs(3), bob_events.next()).await;
    assert!(
        !matches!(got, Ok(Some(_))),
        "a removed member still received {got:?}"
    );
}

/// With an access-check lease (`Config::sys_read_lease`) an event stream still judges each event
/// on every group that can end it, as of a round begun after the event: a member removed (the
/// organization's group), an API key revoked (root) and a session ended (its session group)
/// through other nodes, each on a replica behind on that group alone, get no later event.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lease_never_delivers_an_event_made_after_a_removal_on_a_lagging_replica() {
    use calimero_node::system::shard;
    const ELECTION_MS: u64 = 5_000; // a lease may be no longer
    let c = Cluster::start_with(3, |cfg| {
        cfg.raft.election_min_ms = ELECTION_MS;
        cfg.raft.election_max_ms = ELECTION_MS + 1_000;
        cfg.sys_read_lease = Duration::from_millis(ELECTION_MS);
        // A judgement on the held replica waits for the release.
        cfg.read_wait = Duration::from_secs(20);
    })
    .await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let leader = (0..3)
        .find(|i| node(*i).system.status().is_leader)
        .expect("a system leader");
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let (carol, mut c_pk) = signed_up(&c, leader, "carol").await;
    let (org, first_app, bob_id) = acme_with_bob_and_carol(&alice, &mut a, &bob, &carol).await;
    let lagging = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "a node leading neither",
        || {
            let leads_org = |i: &usize| node(*i).leads_org(&org);
            (0..3).find(leads_org)?;
            (0..3).find(|i| *i != leader && !leads_org(i))
        },
    )
    .await;

    // The held node must lead neither the app, whose calls judge on its state, nor the session
    // group the sign-out is written to.
    let bundle = node(leader).sys(|s| s.apps.records[&first_app].bundle.clone());
    let mut app = first_app;
    loop {
        let app_leader = crate::harness::poll::found(
            crate::harness::poll::EVENTUALLY,
            "the app has a leader",
            || (0..3).find(|i| node(*i).hosted(&app).is_some_and(|g| g.status().is_leader)),
        )
        .await;
        if app_leader != lagging {
            break;
        }
        app = alice
            .apps()
            .create(typed(
                json!({ "name": "notes", "bundle": &bundle, "org": org }),
            ))
            .await
            .unwrap()
            .app_id;
    }
    let (laptop, session_group) = loop {
        let laptop = c.client(lagging);
        let _s = laptop.sign_in(&mut c_pk).await.unwrap();
        let token = laptop.session().await.unwrap().refresh_token;
        let group = shard::session_group(shard::refresh_shard(&token).unwrap());
        if !node(lagging).session_leads().contains(&(group, true)) {
            break (laptop, group);
        }
    };
    // The same session, signed out through the leader.
    let laptop_at_leader = c.client(leader);
    laptop_at_leader
        .use_session(laptop.session().await.unwrap())
        .await;
    let bob_here = c.client(lagging);
    let _s = bob_here.sign_in(&mut b).await.unwrap();
    let made = carol
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), Some(&mut c_pk))
        .await
        .unwrap();
    let machine = c.client(lagging);
    machine.use_api_key(&made.key).await;

    let held = node(lagging);
    let tenant = held.sys(|s| s.tenant_groups[&org]);
    let root = calimero_node::node::SYSTEM_GROUP;
    let mut streams = [
        ("a removed member", tenant, bob_here.events(&app, 0).await),
        ("a revoked API key", root, machine.events(&app, 0).await),
        (
            "an ended session",
            session_group,
            laptop.events(&app, 0).await,
        ),
    ]
    .into_iter()
    .map(|(who, group, stream)| (who, group, Box::pin(stream.unwrap())))
    .collect::<VecDeque<_>>();
    let announce = |text: String| {
        let (alice, app) = (&alice, &app);
        async move {
            let args = Some(json!({ "text": text }));
            let _r = alice
                .apps()
                .call(app, "announce", args, None, None, None)
                .await
                .unwrap();
        }
    };
    let applied = |i: usize| {
        node(i)
            .hosted(&app)
            .unwrap()
            .read_local(|m, _| m.state.last_index)
    };
    let dir = held.config.data_dir.clone();
    // One group held at a time, so a leased round on it is not hidden by a fresh one on another.
    while !streams.is_empty() {
        let (who, group) = (streams[0].0, streams[0].1);
        let (before, after) = (format!("before {who}"), format!("after {who}"));
        announce(before.clone()).await;
        for (reader, _, stream) in &mut streams {
            assert_eq!(next_text(stream).await, Some(json!(before)), "{reader}");
        }

        calimero_log::testing::hold_apply(&dir, group);
        if group == tenant {
            let _r = alice
                .orgs()
                .remove_member(&org, &bob_id, Some(&mut a))
                .await
                .unwrap();
        } else if group == root {
            let _r = carol
                .auth()
                .apikey_revoke(&made.key_id, Some(&mut c_pk))
                .await
                .unwrap();
        } else {
            let _r = laptop_at_leader.auth().logout().await.unwrap();
        }
        announce(after.clone()).await;
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            "the event reaches the replica",
            || applied(lagging) >= applied(leader),
        )
        .await;
        let (_, _, mut cut) = streams.pop_front().unwrap();
        let sent = tokio::time::timeout(Duration::from_millis(500), cut.next()).await;
        calimero_log::testing::release_apply(&dir, group);
        assert!(sent.is_err(), "{who}, on the state held back: {sent:?}");
        assert_eq!(next_text(&mut cut).await, None, "{who}'s stream ends");
        for (reader, _, stream) in &mut streams {
            assert_eq!(next_text(stream).await, Some(json!(after)), "{reader}");
        }
    }
}

/// The text of the next event of `stream`, `None` once it ended.
async fn next_text(
    stream: &mut (impl futures_util::Stream<Item = (String, String, Value)> + Unpin),
) -> Option<Value> {
    let next = tokio::time::timeout(Duration::from_secs(10), stream.next()).await;
    let (_id, _kind, data) = next.expect("an event, or the stream's end")?;
    Some(data["text"].clone())
}

/// Alice's organization "Acme" with Bob and Carol as members, and a team-space app in it:
/// `(org, app, bob's account id)`.
async fn acme_with_bob_and_carol(
    alice: &Client,
    a: &mut SoftAuthenticator,
    bob: &Client,
    carol: &Client,
) -> (String, String, String) {
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = s(
        alice
            .orgs()
            .create("Acme", None, None)
            .await
            .map(wire)
            .unwrap(),
        "orgId",
    );
    for member in [bob, carol] {
        let token = s(
            alice
                .orgs()
                .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut *a))
                .await
                .map(wire)
                .unwrap(),
            "token",
        );
        let _r = member.orgs().invite_redeem(&token).await.unwrap();
    }
    let bob_id = s(bob.auth().me().await.map(wire).unwrap(), "accountId");
    let bundle = alice
        .packages()
        .bundle_put(wasm("team-space"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "bundle": &bundle, "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    (org, app, bob_id)
}

/// A presence stream is judged for as long as it stays open, not only when it is opened: a
/// member removed from the organization stops receiving who else is present in the app, and
/// the state each of them publishes, on a stream opened before the removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_member_stops_receiving_presence() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let (org, app, bob_id) = acme_with_bob_and_carol(&alice, &mut a, &bob, &carol).await;

    let mut bob_presence = Box::pin(bob.presence_stream(&app).await.unwrap());
    let mut carol_presence = Box::pin(carol.presence_stream(&app).await.unwrap());
    for stream in [&mut bob_presence, &mut carol_presence] {
        let (_, kind, _) = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kind, "snapshot");
    }
    let _r = alice
        .apps()
        .presence_publish(&app, 1, Some(Some(hex::encode(b"one")).as_deref()))
        .await
        .unwrap();
    for stream in [&mut bob_presence, &mut carol_presence] {
        let (_, kind, d) = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(kind, "presence");
        assert_eq!(d["state"], json!(hex::encode(b"one")));
    }

    let _r = alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    let _r = alice
        .apps()
        .presence_publish(&app, 2, Some(Some(hex::encode(b"two")).as_deref()))
        .await
        .unwrap();
    let (_, _, d) = tokio::time::timeout(Duration::from_secs(5), carol_presence.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(d["state"], json!(hex::encode(b"two")));
    let got = tokio::time::timeout(Duration::from_secs(3), bob_presence.next()).await;
    assert!(
        !matches!(got, Ok(Some(_))),
        "a removed member still received presence: {got:?}"
    );
}

/// An event or presence stream is judged by the credential that opened it as well as its
/// subscriber's account: a stream opened with an API key, or a session, ends once the key is
/// revoked or the session ends, so revoking a leaked key stops it reading the app's events.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_revoked_key_or_session_stops_its_event_and_presence_streams() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let (_org, app, _bob_id) = acme_with_bob_and_carol(&alice, &mut a, &bob, &carol).await;

    // Bob's machine on a key; Bob's second session on another node.
    let (key_id, key) = bob
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), Some(&mut b))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let machine = c.client(2);
    machine.use_api_key(&key).await;
    let laptop = c.client(0);
    let _s = laptop.sign_in(&mut b).await.unwrap();

    let mut machine_events = Box::pin(machine.events(&app, 0).await.unwrap());
    let mut laptop_events = Box::pin(laptop.events(&app, 0).await.unwrap());
    let mut machine_presence = Box::pin(machine.presence_stream(&app).await.unwrap());
    let mut carol_events = Box::pin(carol.events(&app, 0).await.unwrap());
    let (_, kind, _) = tokio::time::timeout(Duration::from_secs(5), machine_presence.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kind, "snapshot");
    let _r = alice
        .apps()
        .call(
            &app,
            "announce",
            Some(json!({ "text": "one" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    for stream in [&mut machine_events, &mut laptop_events, &mut carol_events] {
        let (_id, _kind, data) = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(data["text"], "one");
    }

    let _r = bob
        .auth()
        .apikey_revoke(&key_id, Some(&mut b))
        .await
        .unwrap();
    let _r = laptop.auth().logout().await.unwrap();
    let _r = alice
        .apps()
        .call(
            &app,
            "announce",
            Some(json!({ "text": "two" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let _r = alice
        .apps()
        .presence_publish(&app, 1, Some(Some(hex::encode(b"here")).as_deref()))
        .await
        .unwrap();
    let (_id, _kind, data) = tokio::time::timeout(Duration::from_secs(5), carol_events.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(data["text"], "two");
    for (what, stream) in [
        ("a revoked API key's events", &mut machine_events),
        ("an ended session's events", &mut laptop_events),
    ] {
        let got = tokio::time::timeout(Duration::from_secs(3), stream.next()).await;
        assert!(!matches!(got, Ok(Some(_))), "{what} went on: {got:?}");
    }
    let got = tokio::time::timeout(Duration::from_secs(3), machine_presence.next()).await;
    assert!(
        !matches!(got, Ok(Some(_))),
        "a revoked API key's presence went on: {got:?}"
    );
}

/// Each audience's events reach only its subscribers on `GET /events`: a team,
/// the org's admins, named accounts, the caller and the whole org.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn event_stream_delivers_each_audience_only_to_its_members() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = s(
        alice
            .orgs()
            .create("Acme", None, None)
            .await
            .map(wire)
            .unwrap(),
        "orgId",
    );
    let team = s(
        alice
            .orgs()
            .team_create(&org, "eng", TeamJoin::Invite, None)
            .await
            .map(wire)
            .unwrap(),
        "teamId",
    );
    // Alice leads the team she made. Bob: a member on it. Carol: an admin, on no team.
    for (member, invite) in [
        (&bob, json!({ "role": "member", "teams": [&team] })),
        (&carol, json!({ "role": "admin" })),
    ] {
        let token = s(
            alice
                .orgs()
                .invite_create(&org, typed(invite), Some(&mut a))
                .await
                .map(wire)
                .unwrap(),
            "token",
        );
        let _r = member.orgs().invite_redeem(&token).await.unwrap();
    }
    let carol_id = s(carol.auth().me().await.map(wire).unwrap(), "accountId");
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "told", "bundle": &bundle, "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();

    let mut streams = Vec::new();
    for who in [&alice, &bob, &carol] {
        streams.push(Box::pin(who.events(&app, 0).await.unwrap()));
    }
    for (to, text) in [
        (format!("team:{team}"), "team"),
        ("admins".to_owned(), "admins"),
        (format!("accounts:{carol_id}"), "accounts"),
        ("caller".to_owned(), "caller"),
        ("org".to_owned(), "org"),
        ("all".to_owned(), "end"),
    ] {
        let _r = alice
            .apps()
            .call(
                &app,
                "tell",
                Some(json!({ "to": to, "text": text })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
    }
    let mut got = Vec::new();
    for stream in &mut streams {
        let mut texts = Vec::new();
        loop {
            let (_id, kind, data) = tokio::time::timeout(Duration::from_secs(10), stream.next())
                .await
                .expect("the closing event arrives")
                .unwrap();
            assert_eq!(kind, "Told");
            let text = data["text"].as_str().unwrap().to_owned();
            if text == "end" {
                break;
            }
            texts.push(text);
        }
        got.push(texts);
    }
    assert_eq!(
        got[0],
        ["team", "admins", "caller", "org"],
        "alice: owner, the caller, the team's lead as its creator"
    );
    assert_eq!(got[1], ["team", "org"], "bob: a team member");
    assert_eq!(
        got[2],
        ["admins", "accounts", "org"],
        "carol: an admin, named"
    );
}
