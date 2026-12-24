//! Event and presence streams: each audience reaches only its members, and a
//! removal or revocation ends a stream.

use futures_util::{stream, StreamExt};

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

/// The same with only the organization's own group behind, where its members live: root's round
/// does not cover it, so the stream waits for a round of that group too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_event_after_a_removal_never_reaches_the_member_while_the_organizations_group_lags() {
    let c = leased_cluster(3).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let leader = root_leader(&c);
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let (carol, _c) = signed_up(&c, leader, "carol").await;
    let (org, first_app, bob_id) = acme_with_bob_and_carol(&alice, &mut a, &bob, &carol).await;
    let lagging = leads_neither(&c, &org).await;
    let app = app_led_elsewhere(&c, &alice, &org, first_app, lagging).await;
    let bob_here = c.client(lagging);
    let _s = bob_here.sign_in(&mut b).await.unwrap();
    let mut events = Box::pin(bob_here.events(&app, 0).await.unwrap());
    announce(&alice, &app, "before").await;
    assert_eq!(next_text(&mut events).await, Some(json!("before")));

    let held = node(lagging);
    let dir = held.config.data_dir.clone();
    let tenant = held.sys(|s| s.tenant_groups[&org]);
    calimero_log::testing::hold_apply(&dir, tenant);
    let _r = alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut a))
        .await
        .unwrap();
    announce(&alice, &app, "after").await;
    let sent = tokio::time::timeout(Duration::from_secs(1), events.next()).await;
    calimero_log::testing::release_apply(&dir, tenant);
    assert!(sent.is_err(), "on the state held back: {sent:?}");
    assert_eq!(next_text(&mut events).await, None, "the stream ends");
}

/// A stream judged inside an access check (`Node::leased`) still takes a round of its own on
/// each group, with leased ones at hand: it waits for what this replica has not applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_judged_inside_an_access_check_never_uses_a_leased_round() {
    use calimero_node::system::shard;
    let c = leased_cluster(3).await;
    let leader = root_leader(&c);
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, _b) = signed_up(&c, leader, "bob").await;
    let (carol, _c) = signed_up(&c, leader, "carol").await;
    let (org, app, bob_id) = acme_with_bob_and_carol(&alice, &mut a, &bob, &carol).await;
    let lagging = leads_neither(&c, &org).await;
    let held = &c.nodes[lagging].as_ref().unwrap().node;
    let dir = held.config.data_dir.clone();
    let led = held.session_leads();
    let shard_here = (0..shard::SESSION_SHARDS)
        .find(|k| !led.contains(&(shard::session_group(*k), true)))
        .expect("a session group led elsewhere");
    // Only the group a session's id hashes to counts here.
    let session = (0..)
        .map(|n| format!("s{n}"))
        .find(|s| shard::session_shard(s) == shard_here)
        .unwrap();
    let judged = || held.stream_caught_up_in_a_check(&app, Some(&session));
    held.keep_read_leases(true);

    let root = calimero_node::node::SYSTEM_GROUP;
    let tenant = held.sys(|s| s.tenant_groups[&org]);
    for (what, group) in [
        ("root", root),
        ("the organization's group", tenant),
        ("the session's group", shard::session_group(shard_here)),
    ] {
        assert!(judged().await, "{what}: leaves a round to reuse");
        calimero_log::testing::hold_apply(&dir, group);
        if group == root {
            let _dave = signed_up(&c, leader, "dave").await;
        } else if group == tenant {
            let _r = alice
                .orgs()
                .remove_member(&org, &bob_id, Some(&mut a))
                .await
                .unwrap();
        } else {
            loop {
                let laptop = c.client(leader);
                let _s = laptop.sign_in(&mut a).await.unwrap();
                let token = laptop.session().await.unwrap().refresh_token;
                if shard::refresh_shard(&token) == Some(shard_here) {
                    break;
                }
            }
        }
        let early = tokio::time::timeout(Duration::from_secs(1), judged()).await;
        calimero_log::testing::release_apply(&dir, group);
        assert!(early.is_err(), "{what}: judged on a leased round");
    }
}

/// A removed member who opens a presence stream on a replica that lags the removal is not told
/// who is present: `gate` goes ahead on the state there, so the snapshot is judged as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_member_gets_no_presence_snapshot_from_a_lagging_replica() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.raft.election_min_ms = ELECTION_MS;
        cfg.raft.election_max_ms = ELECTION_MS + 1_000;
    })
    .await;
    let leader = root_leader(&c);
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let (carol, _c) = signed_up(&c, leader, "carol").await;
    let (org, app, bob_id) = acme_with_bob_and_carol(&alice, &mut a, &bob, &carol).await;
    let lagging = leads_neither(&c, &org).await;
    let bob_here = c.client(lagging);
    let _s = bob_here.sign_in(&mut b).await.unwrap();
    let mut member = Box::pin(bob_here.presence_stream(&app).await.unwrap());
    let first = tokio::time::timeout(Duration::from_secs(10), member.next()).await;
    assert_eq!(first.unwrap().unwrap().1, "snapshot", "while a member");

    let held = &c.nodes[lagging].as_ref().unwrap().node;
    let dir = held.config.data_dir.clone();
    let tenant = held.sys(|s| s.tenant_groups[&org]);
    calimero_log::testing::hold_apply(&dir, tenant);
    let _r = alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut a))
        .await
        .unwrap();
    let mut removed = Box::pin(bob_here.presence_stream(&app).await.unwrap());
    let got = tokio::time::timeout(Duration::from_secs(20), removed.next()).await;
    calimero_log::testing::release_apply(&dir, tenant);
    assert_eq!(got.expect("the stream ends"), None);
}

/// A stream is judged on the organization whose group was caught up: an app moved in between is
/// not judged on its new organization, whose removals this replica may not have applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_moved_during_a_judgement_is_not_judged_on_an_organization_not_caught_up() {
    let c = leased_cluster(3).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let leader = root_leader(&c);
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let (carol, _c) = signed_up(&c, leader, "carol").await;
    let (from, first_app, bob_id) = acme_with_bob_and_carol(&alice, &mut a, &bob, &carol).await;
    let lagging = leads_neither(&c, &from).await;
    let to = loop {
        let (to, _, _) = acme_with_bob_and_carol(&alice, &mut a, &bob, &carol).await;
        let led = || (0..3).find(|i| node(*i).leads_org(&to));
        let within = crate::harness::poll::EVENTUALLY;
        if crate::harness::poll::found(within, "the target has a leader", led).await != lagging {
            break to;
        }
    };
    let app = app_led_elsewhere(&c, &alice, &from, first_app, lagging).await;
    let bob_here = c.client(lagging);
    let _s = bob_here.sign_in(&mut b).await.unwrap();
    let mut presence = Box::pin(bob_here.presence_stream(&app).await.unwrap());
    let snapshot = tokio::time::timeout(Duration::from_secs(10), presence.next()).await;
    assert_eq!(snapshot.unwrap().unwrap().1, "snapshot");

    // Bob leaves the organization the app moves to; his replica knows of the move alone.
    let held = node(lagging);
    let dir = held.config.data_dir.clone();
    let target = held.sys(|s| s.tenant_groups[&to]);
    calimero_log::testing::hold_apply(&dir, target);
    let _r = alice
        .orgs()
        .remove_member(&to, &bob_id, Some(&mut a))
        .await
        .unwrap();
    // The next change is judged with the app's first organization caught up, and waits there.
    calimero_node::testing::hold_stream_judgements(&dir, true);
    let _r = alice
        .apps()
        .presence_publish(&app, 1, Some(Some(hex::encode(b"here")).as_deref()))
        .await
        .unwrap();
    let within = crate::harness::poll::EVENTUALLY;
    crate::harness::poll::until(within, "the judgement waits", || {
        calimero_node::testing::parked_stream_judgements(&dir) > 0
    })
    .await;
    let _r = alice
        .apps()
        .app_move(&app, &to, Some(false), Some(&mut a))
        .await
        .unwrap();
    crate::harness::poll::until(within, "the move reaches the replica", || {
        held.sys(|s| s.apps.records[&app].org == to)
    })
    .await;
    calimero_node::testing::hold_stream_judgements(&dir, false);
    let got = tokio::time::timeout(Duration::from_secs(10), presence.next()).await;
    calimero_log::testing::release_apply(&dir, target);
    let got = got.expect("the stream ends");
    assert_eq!(got, None, "judged on an organization with no round");
}

/// A stream proxied from a peer is judged here, on rounds of this node's own: a key
/// revoked through another node gets no later event while this node lags the revocation.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_proxied_event_made_after_a_revocation_is_never_passed_on() {
    let c = leased_cluster(2).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let leader = root_leader(&c);
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, _b) = signed_up(&c, leader, "bob").await;
    let (carol, mut c_pk) = signed_up(&c, leader, "carol").await;
    let (org, first, _) = acme_with_bob_and_carol(&alice, &mut a, &bob, &carol).await;
    let mut app = first;
    let outsider = loop {
        let without = |i: &usize| *i != leader && node(*i).hosted(&app).is_none();
        let settled = || (0..3).filter(|i| node(*i).hosted(&app).is_some()).count() == 2;
        let within = crate::harness::poll::EVENTUALLY;
        crate::harness::poll::until(within, "the app on two nodes", settled).await;
        if let Some(i) = (0..3).find(without) {
            break i;
        }
        app = another_app(&c, &alice, &org, &app).await;
    };
    let made = carol
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), Some(&mut c_pk))
        .await
        .unwrap();
    let machine = c.client(outsider);
    machine.use_api_key(&made.key).await;
    let mut events = Box::pin(machine.events(&app, 0).await.unwrap());
    announce(&alice, &app, "before").await;
    assert_eq!(next_text(&mut events).await, Some(json!("before")));

    let dir = node(outsider).config.data_dir.clone();
    let root = calimero_node::node::SYSTEM_GROUP;
    calimero_log::testing::hold_apply(&dir, root);
    let _r = carol
        .auth()
        .apikey_revoke(&made.key_id, Some(&mut c_pk))
        .await
        .unwrap();
    announce(&alice, &app, "after").await;
    let sent = tokio::time::timeout(Duration::from_secs(1), events.next()).await;
    calimero_log::testing::release_apply(&dir, root);
    assert!(sent.is_err(), "on the state held back: {sent:?}");
    assert_eq!(next_text(&mut events).await, None, "the stream ends");
}

/// An organization whose group has no leader cannot confirm its members, so its apps' streams end
/// rather than deliver on what this replica last knew.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_ends_when_the_organizations_group_has_no_leader() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let (org, app, _) = acme_with_bob_and_carol(&alice, &mut a, &bob, &carol).await;
    let mut events = Box::pin(bob.events(&app, 0).await.unwrap());
    announce(&alice, &app, "before").await;
    assert_eq!(next_text(&mut events).await, Some(json!("before")));

    // No node hears another on the group, so none can confirm it leads.
    let root = &c.nodes[0].as_ref().unwrap().node;
    let tenant = root.sys(|s| s.tenant_groups[&org]);
    for url in &c.urls {
        calimero_node::testing::cut_raft(url, tenant);
    }
    // Its last leader answers reads on its own for less than an election timeout.
    tokio::time::sleep(Duration::from_millis(c.configs[0].raft.election_max_ms)).await;
    announce(&alice, &app, "after").await;
    let got = next_text(&mut events).await;
    for url in &c.urls {
        calimero_node::testing::hold_raft(url, tenant, false);
    }
    assert_eq!(got, None, "the stream ends");
}

const ELECTION_MS: u64 = 5_000; // a held replica must not campaign; a lease may be no longer

/// Three nodes, each app on `replicas` of them, whose access checks reuse a round for as long as
/// a lease may last.
async fn leased_cluster(replicas: usize) -> Cluster {
    Cluster::start_with(3, |cfg| {
        cfg.replicas = replicas;
        cfg.raft.election_min_ms = ELECTION_MS;
        cfg.raft.election_max_ms = ELECTION_MS + 1_000;
        cfg.sys_read_lease = Duration::from_millis(ELECTION_MS);
        // A judgement on the held replica waits for the release.
        cfg.read_wait = Duration::from_secs(20);
    })
    .await
}

fn root_leader(c: &Cluster) -> usize {
    (0..3)
        .find(|i| {
            let node = &c.nodes[*i].as_ref().unwrap().node;
            node.system.status().is_leader
        })
        .expect("a system leader")
}

/// A node that leads neither root nor `org`'s group, once that has a leader.
async fn leads_neither(c: &Cluster, org: &str) -> usize {
    let leads = |i: &usize| c.nodes[*i].as_ref().unwrap().node.leads_org(org);
    let root = root_leader(c);
    let within = crate::harness::poll::EVENTUALLY;
    crate::harness::poll::found(within, "a node leading neither", || {
        (0..3).find(leads)?;
        (0..3).find(|i| *i != root && !leads(i))
    })
    .await
}

/// `app`, or another one of its release in `org`, once a node other than `not` leads it.
async fn app_led_elsewhere(
    c: &Cluster,
    alice: &Client,
    org: &str,
    mut app: String,
    not: usize,
) -> String {
    let leads = |i: usize, app: &str| {
        let g = c.nodes[i].as_ref().unwrap().node.hosted(app);
        g.is_some_and(|g| g.status().is_leader)
    };
    loop {
        let within = crate::harness::poll::EVENTUALLY;
        let led = || (0..3).find(|i| leads(*i, &app));
        if crate::harness::poll::found(within, "the app has a leader", led).await != not {
            return app;
        }
        app = another_app(c, alice, org, &app).await;
    }
}

/// Another app of the release `app` runs, in `org`.
async fn another_app(c: &Cluster, alice: &Client, org: &str, app: &str) -> String {
    let root = &c.nodes[root_leader(c)].as_ref().unwrap().node;
    let bundle = root.sys(|s| s.apps.records[app].bundle.clone());
    alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "bundle": bundle, "org": org }),
        ))
        .await
        .unwrap()
        .app_id
}

async fn announce(alice: &Client, app: &str, text: &str) {
    let _r = alice
        .apps()
        .call(
            app,
            "announce",
            Some(json!({ "text": text })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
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

/// `app`'s event frames from entry `from` up to the event that says `last`: each one's kind and
/// its data's size.
async fn frames(client: &Client, app: &str, from: u64, last: &str) -> Vec<(String, usize)> {
    let mut stream = client.events(app, from).await.unwrap();
    let mut out = Vec::new();
    loop {
        let (id, kind, data) = tokio::time::timeout(Duration::from_secs(20), stream.next())
            .await
            .unwrap_or_else(|_| panic!("no `{last}` after {} frames", out.len()))
            .unwrap();
        assert_eq!(id.is_empty(), kind == "events-reset", "{kind}: `{id}`");
        out.push((kind, data.to_string().len()));
        if data["text"] == last {
            return out;
        }
    }
}

/// An entry counts or drops 64 KiB of an old ring: enough of them for the test's 9 MB.
const WRITES_TO_TRIM: usize = 160;

/// While one node is on a release without the byte limit, an app's ring keeps every event. Once
/// the cluster version brings it, the next writes trim the ring on every replica alike, and a
/// subscriber asking for what went is told `events-reset` first, through any node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_event_ring_is_trimmed_by_bytes_once_every_node_can_and_subscribers_are_told() {
    let c = Cluster::start_with(3, |cfg| {
        if cfg.node_id == 3 {
            // The newest cluster version a build without the byte limit supports.
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.3"));
        }
    })
    .await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let mut through = Vec::new();
    for i in 0..3 {
        let client = c.client(i);
        let _session = client.sign_in(&mut pk).await.unwrap();
        through.push(client);
    }
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let call = |method: &'static str, args: Value, key: String| {
        let (alice, app) = (&alice, &app);
        async move {
            // A key of the caller's own: a `node:` key's receipt would hold the events.
            let done = (alice.apps())
                .call(app, method, Some(args), Some(&key), None, None)
                .await;
            wire(done.unwrap())["index"].as_u64().unwrap()
        }
    };
    let tell = |text: &'static str| {
        let args = json!({ "to": "all", "text": text });
        call("tell", args, text.to_owned())
    };
    // 9 MB in small entries: an append that takes a follower longer than a heartbeat (100 ms
    // here) is sent again from the start, so on a busy runner a large one never arrives.
    for n in 0..120 {
        let _index = call("fill", json!({ "n": 5, "size": 15_000 }), format!("k{n}")).await;
    }
    let _index = tell("mixed").await;
    let got = frames(&through[2], &app, 0, "mixed").await;
    assert_eq!(got.len(), 120 * 5 + 1, "every event is kept");

    crate::common::egress::activate(&c).await;
    let writes = (0..WRITES_TO_TRIM).map(|n| {
        let args = json!({ "to": "all", "text": "more" });
        call("tell", args, format!("more{n}"))
    });
    let _indexes: Vec<_> = stream::iter(writes).buffer_unordered(16).collect().await;
    let last = tell("limited").await;
    let limit = usize::try_from(calimero_node::app::EVENT_RING_BYTES).unwrap();
    for (i, client) in through.iter().enumerate() {
        let group = c.nodes[i].as_ref().unwrap().node.hosted(&app).unwrap();
        assert!(group.wait_applied(last, Duration::from_secs(10)).await);
        let got = frames(client, &app, 0, "limited").await;
        assert_eq!(got[0].0, "events-reset", "node {i}");
        let bytes: usize = got[1..].iter().map(|(_, bytes)| bytes).sum();
        // A stored event is a little larger than its data.
        assert!(bytes <= limit && bytes > limit / 10 * 9, "{bytes} bytes");
        let newest = frames(client, &app, last, "limited").await;
        assert_eq!(newest.len(), 1, "a subscriber within the ring is not told");
    }

    let leader = c.app_leader(&app).unwrap();
    let node = &c.nodes[leader].as_ref().unwrap().node;
    let id = node.hosted(&app).unwrap().id();
    let found: Vec<_> = (node.compare_digests().await.into_iter())
        .filter(|x| x.group == id)
        .collect();
    let agree = |x: &calimero_node::node::digests::Compared| {
        matches!(x.outcome, calimero_log::Comparison::Agree { .. })
    };
    assert!(found.len() == 2 && found.iter().all(agree), "{found:?}");
}
