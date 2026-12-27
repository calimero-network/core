//! Event and presence streams: each audience reaches only its members, and a
//! removal or revocation ends a stream.

use futures_util::{stream, StreamExt};

use crate::harness::poll::EVENTUALLY;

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
        .presence_publish(&app, 1, Some(Some(hex::encode(b"one")).as_deref()), None)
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
        .presence_publish(&app, 2, Some(Some(hex::encode(b"two")).as_deref()), None)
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
        .presence_publish(&app, 1, Some(Some(hex::encode(b"here")).as_deref()), None)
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

/// A kv app on three nodes of a cluster, with alice signed in through each node.
struct Told {
    c: Cluster,
    pk: SoftAuthenticator,
    through: Vec<Client>,
    app: String,
    leader: usize,
}

impl Told {
    async fn start(nodes: u64, configure: impl Fn(&mut calimero_node::Config)) -> Self {
        let c = Cluster::start_with(nodes, configure).await;
        let (alice, mut pk) = signed_up(&c, 0, "alice").await;
        let mut through = vec![alice];
        for i in 1..c.nodes.len() {
            let client = c.client(i);
            let _session = client.sign_in(&mut pk).await.unwrap();
            through.push(client);
        }
        let bundle = through[0].packages().bundle_put(kv_wasm()).await;
        let app = json!({ "name": "kv", "bundle": bundle.unwrap().hash });
        let app = through[0].apps().create(typed(app)).await.unwrap().app_id;
        let leader = c.app_leader(&app).unwrap();
        Self {
            c,
            pk,
            through,
            app,
            leader,
        }
    }

    fn hosts(&self, i: usize) -> bool {
        (self.c.nodes[i].as_ref().unwrap().node)
            .hosted_even_empty(&self.app)
            .is_some()
    }

    fn replicas(&self) -> Vec<u64> {
        let node = &self.c.nodes[self.leader].as_ref().unwrap().node;
        node.sys(|s| s.apps.records[&self.app].replicas.clone())
    }

    /// The app's events from entry `from` on, asked of node `i`.
    async fn open(&self, i: usize, from: u64) -> Events {
        Box::pin(self.through[i].events(&self.app, from).await.unwrap())
    }

    async fn move_to(&self, to: &[u64]) {
        let ops = self.c.client(self.leader);
        ops.use_api_key("ops-secret").await;
        let to = typed(json!(to));
        let moved = (ops.ops()).set_replicas(&self.app, to, Some(&common::operator_sign));
        let _moved = moved.await.unwrap();
    }

    fn group(&self, i: usize) -> Arc<calimero_log::Group<calimero_node::app::AppMachine>> {
        let node = &self.c.nodes[i].as_ref().unwrap().node;
        node.hosted_even_empty(&self.app).unwrap()
    }

    /// Calls the leader with a key of the caller's own; the entry's index.
    async fn call(&self, method: &str, args: Value, key: &str) -> u64 {
        let apps = self.through[self.leader].apps();
        let done = apps.call(&self.app, method, Some(args), Some(key), None, None);
        wire(done.await.unwrap())["index"].as_u64().unwrap()
    }

    async fn tell(&self, text: &str) -> u64 {
        self.tell_to("all", text).await
    }

    async fn tell_to(&self, to: &str, text: &str) -> u64 {
        self.call("tell", json!({ "to": to, "text": text }), text)
            .await
    }

    /// More events than the ring holds, then one that says `last`.
    async fn overflow(&self, last: &str) -> u64 {
        for n in 0..=calimero_node::app::EVENT_RING / 1_000 {
            let args = json!({ "n": 1_000, "size": 1 });
            let _i = self.call("fill", args, &format!("fill{n}")).await;
        }
        self.tell(last).await
    }

    /// Replica `i` misses what `write` does, then gets it in a snapshot: the others' logs no
    /// longer reach back.
    async fn behind(&self, i: usize, write: impl std::future::Future<Output = u64>) {
        let (url, group) = (&self.c.urls[i], self.group(i));
        calimero_node::testing::hold_raft(url, group.id(), true);
        let last = write.await;
        for other in (0..self.c.nodes.len()).filter(|n| *n != i && self.hosts(*n)) {
            let g = self.group(other);
            assert!(g.wait_applied(last, EVENTUALLY).await);
            g.snapshot_now().await.unwrap();
            g.purge_log_through(last, EVENTUALLY).await.unwrap();
        }
        calimero_node::testing::hold_raft(url, group.id(), false);
        assert!(group.wait_applied(last, EVENTUALLY).await);
    }
}

type Events = std::pin::Pin<Box<dyn futures_util::Stream<Item = (String, String, Value)> + Send>>;

/// The ids and kinds of `stream`'s frames up to the event that says `last`.
async fn read_to(stream: &mut Events, last: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    loop {
        let next = tokio::time::timeout(Duration::from_secs(20), stream.next()).await;
        let (id, kind, data) = next
            .unwrap_or_else(|_| panic!("no `{last}` after {} frames", out.len()))
            .unwrap();
        out.push((id, kind));
        if data["text"] == last {
            return out;
        }
    }
}

/// The frames a stream opened now on node `i` gets.
async fn fresh(t: &Told, i: usize, from: u64, last: &str) -> Vec<(String, String)> {
    read_to(&mut t.open(i, from).await, last).await
}

/// `stream` ends, sending nothing more.
async fn ends(what: &str, stream: &mut Events) {
    let next = tokio::time::timeout(EVENTUALLY, stream.next()).await;
    assert_eq!(next.expect(what), None, "{what}");
}

/// No replica campaigns while its Raft messages are held.
fn patient(cfg: &mut calimero_node::Config) {
    cfg.raft.election_min_ms = 5_000;
    cfg.raft.election_max_ms = 6_000;
}

/// A stream stays open while its replica falls behind and catches up by a snapshot: it gets the
/// events it has not sent, each once and in order, and none for another account.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_open_stream_gets_the_events_a_snapshot_brought() {
    let t = Told::start(3, |_| {}).await;
    let follower = (t.leader + 1) % 3;
    let first = t.tell("one").await;
    assert!(t.group(follower).wait_applied(first, EVENTUALLY).await);
    let mut open = t.open(follower, 0).await;
    let mut got = read_to(&mut open, "one").await;
    t.behind(follower, async {
        let _i = t.tell_to("caller", "two").await;
        let _i = t.tell_to("accounts:someone-else", "private").await;
        t.tell("three").await
    })
    .await;
    let _i = t.tell("four").await;
    got.extend(read_to(&mut open, "four").await);
    assert_eq!(got, fresh(&t, t.leader, 0, "four").await);
    assert_eq!(got.len(), 4);
}

/// What an open stream has not sent is no longer in the ring of the snapshot its replica
/// installs: the stream says `events-reset`, once, and goes on with what the ring holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_open_stream_is_told_when_the_events_it_missed_are_gone() {
    let t = Told::start(3, |_| {}).await;
    let follower = (t.leader + 1) % 3;
    let mut open = t.open(follower, 0).await;
    let _i = t.tell("one").await;
    let _sent = read_to(&mut open, "one").await;
    t.behind(follower, t.overflow("gone")).await;
    let got = read_to(&mut open, "gone").await;
    assert_eq!(got[0], (String::new(), "events-reset".to_owned()));
    assert_eq!(got.len(), 1 + calimero_node::app::EVENT_RING);
    assert_eq!(got, fresh(&t, t.leader, 0, "gone").await);
}

/// The same through a node that passes the stream on from a replica that fell behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_passed_on_is_told_when_the_events_it_missed_are_gone() {
    let mut t = Told::start(4, |_| {}).await;
    // The first replica is the one asked, and a leader cannot fall behind: another one leads.
    let replicas = t.replicas();
    let (asked, second) = (replicas[0] as usize - 1, replicas[1] as usize - 1);
    for _ in 0..30 {
        if t.c.app_leader(&t.app).is_some_and(|l| l != asked) {
            break;
        }
        let _r = t.group(second).raft().trigger().elect(false).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    t.leader = t.c.app_leader(&t.app).unwrap();
    assert_ne!(t.leader, asked, "the first replica still leads");
    let passes_on = (0..4).find(|i| !t.hosts(*i)).unwrap();

    let mut open = t.open(passes_on, 0).await;
    let _i = t.tell("one").await;
    let _sent = read_to(&mut open, "one").await;
    t.behind(asked, t.overflow("gone")).await;
    let got = read_to(&mut open, "gone").await;
    assert_eq!(got[0], (String::new(), "events-reset".to_owned()));
    assert_eq!(got, fresh(&t, t.leader, 0, "gone").await);
}

/// More events apply than a stream has sent, while it waits to judge who may get one: it sends
/// all of them, each once and in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_slow_stream_gets_every_event_of_a_burst() {
    let t = Told::start(3, |cfg| {
        cfg.read_wait = Duration::from_secs(30);
        patient(cfg);
    })
    .await;
    let leads = |i: usize| {
        let node = &t.c.nodes[i].as_ref().unwrap().node;
        node.system.status().is_leader
    };
    let slow = (0..3).find(|i| *i != t.leader && !leads(*i)).unwrap();
    let mut open = t.open(slow, 0).await;
    let _i = t.tell("one").await;
    let mut got = read_to(&mut open, "one").await;

    let node = &t.c.nodes[slow].as_ref().unwrap().node;
    node.hold_system_log(true);
    // A system entry this replica lacks: who may get an event waits for it.
    let orgs = t.through[t.leader].orgs();
    let _org = orgs.create("Later", None, None).await.unwrap();
    let _i = t.tell("two").await;
    let mut last = 0;
    for n in 0..3 {
        let args = json!({ "n": 1_000, "size": 1 });
        last = t.call("fill", args, &format!("fill{n}")).await;
    }
    assert!(t.group(slow).wait_applied(last, EVENTUALLY).await);
    node.hold_system_log(false);
    let _i = t.tell("three").await;
    got.extend(read_to(&mut open, "three").await);
    assert_eq!(got.len(), 3_003);
    assert_eq!(got, fresh(&t, t.leader, 0, "three").await);
}

/// A stream asks a replica that has none of the app yet for the events from an entry on: once a
/// snapshot brings them, it gets each of those once, and none from before the entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_on_a_replica_without_the_app_keeps_to_its_first_entry() {
    let c = Cluster::start(4).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let app = json!({ "name": "kv", "bundle": bundle });
    let app = alice.apps().create(typed(app)).await.unwrap().app_id;
    let tell = |text: &'static str| {
        let (alice, app) = (&alice, &app);
        async move {
            let args = json!({ "to": "all", "text": text });
            let done = alice
                .apps()
                .call(app, "tell", Some(args), Some(text), None, None);
            wire(done.await.unwrap())["index"].as_u64().unwrap()
        }
    };
    let first = tell("one").await;
    let record = (c.nodes[0].as_ref().unwrap().node).sys(|s| s.apps.records[&app].clone());
    let leader = c.app_leader(&app).unwrap();
    let joins = (0..4).find(|i| !record.replicas.contains(&(*i as u64 + 1)));
    let joins = joins.unwrap();
    let leaves = record.replicas.iter().rfind(|r| **r != leader as u64 + 1);
    let to = record.replicas.iter().filter(|r| Some(*r) != leaves);
    let to: Vec<u64> = to.copied().chain([joins as u64 + 1]).collect();
    let through = c.client(joins);
    let _session = through.sign_in(&mut pk).await.unwrap();
    calimero_node::testing::hold_raft(&c.urls[joins], record.group, true);
    let ops = c.client(leader);
    ops.use_api_key("ops-secret").await;
    let ops = ops.ops();
    let moved = ops.set_replicas(&app, typed(json!(to)), Some(&common::operator_sign));
    let streamed = async {
        let hosted = |i: usize| c.nodes[i].as_ref().unwrap().node.hosted_even_empty(&app);
        crate::harness::poll::until(EVENTUALLY, "the new replica hosts the app", || {
            hosted(joins).is_some()
        })
        .await;
        // One event the snapshot brings is from before the stream, one from after it opened.
        let _i = tell("two").await;
        let mut open: Events = Box::pin(through.events(&app, first + 1).await.unwrap());
        let last = tell("three").await;
        for r in &record.replicas {
            let g = hosted(*r as usize - 1).unwrap();
            assert!(g.wait_applied(last, EVENTUALLY).await);
            g.snapshot_now().await.unwrap();
            g.purge_log_through(last, EVENTUALLY).await.unwrap();
        }
        calimero_node::testing::hold_raft(&c.urls[joins], record.group, false);
        read_to(&mut open, "three").await
    };
    let (moved, got) = tokio::join!(moved, streamed);
    let _moved = moved.unwrap();
    let ids: Vec<&str> = got.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        ids,
        [format!("{}:0", first + 1), format!("{}:0", first + 2)]
    );
}

/// A stream from past every entry, as a client asks that wants only live events, gets the events
/// after it opened and none from before: on each replica, one that lags included, and through a
/// node that passes it on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_from_past_every_entry_gets_what_happens_next() {
    let live = (1 << 53) - 1;
    let t = Told::start(4, patient).await;
    let _i = t.tell("before").await;
    let lagging = (0..4).find(|i| t.hosts(*i) && *i != t.leader).unwrap();
    let (url, group) = (&t.c.urls[lagging], t.group(lagging));
    calimero_node::testing::hold_raft(url, group.id(), true);
    let _i = t.tell("missed").await;
    let mut open = Vec::new();
    for i in 0..4 {
        open.push(t.open(i, live).await);
    }
    calimero_node::testing::hold_raft(url, group.id(), false);
    let next = t.tell("next").await;
    for (i, stream) in open.iter_mut().enumerate() {
        let got = read_to(stream, "next").await;
        assert_eq!(got, [(format!("{next}:0"), "Told".to_owned())], "node {i}");
    }
}

/// A restore starts the app's entries again from low indexes. The streams of before end, and none
/// after it gets an event of the backup: not one opened while its replica waits for the restored
/// state, not one that resumes after a new event, and not one on a replica that joins later.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_resumed_after_a_restore_gets_what_happens_next() {
    let live = (1 << 53) - 1;
    let t = Told::start(4, |_| {}).await;
    common::egress::activate(&t.c).await;
    for n in 0..20 {
        let _i = t.tell(&format!("kept{n}")).await;
    }
    let node = &t.c.nodes[t.leader].as_ref().unwrap().node;
    let _written = node.backup_everything().await.unwrap();
    let newest = common::newest_backup(node, &t.app);
    let seen = t.tell("lost").await;
    let mut open = Vec::new();
    for i in 0..4 {
        open.push(t.open(i, seen + 1).await);
    }
    // Group ids count up, and the organization has no other app.
    let restored = t.group(t.leader).id() + 1;
    let waits = (0..4).find(|i| t.hosts(*i) && *i != t.leader).unwrap();
    calimero_node::testing::hold_raft(&t.c.urls[waits], restored, true);
    let ops = t.c.client(t.leader);
    ops.use_api_key("ops-secret").await;
    let ops = ops.ops();
    let restore = async {
        let done = ops.restore(
            &t.app,
            Some(&newest),
            None,
            None,
            Some(&common::operator_sign),
        );
        let _restored = done.await.unwrap();
    };
    let opened = async {
        let new = |i: usize| t.hosts(i) && t.group(i).id() == restored;
        crate::harness::poll::until(EVENTUALLY, "the seed holds the backup", || {
            new(waits) && new(t.leader) && t.group(t.leader).applied() > 1
        })
        .await;
        let stream = t.open(waits, live).await;
        assert_eq!(t.group(waits).applied(), 0, "it had the state already");
        calimero_node::testing::hold_raft(&t.c.urls[waits], restored, false);
        stream
    };
    let ((), mut during) = tokio::join!(restore, opened);
    for (i, stream) in open.iter_mut().enumerate() {
        ends(&format!("the stream of node {i}"), stream).await;
    }
    let moved_on = |i: &usize| !t.hosts(*i) || t.group(*i).id() == restored;
    crate::harness::poll::until(EVENTUALLY, "the replicas hold the new group", || {
        (0..4).all(|i| moved_on(&i)) && (0..4).filter(|i| t.hosts(*i)).count() == 3
    })
    .await;

    let mut open = Vec::new();
    for i in 0..4 {
        open.push((t.open(i, seen + 1).await, t.open(i, live).await));
    }
    let next = t.tell("next").await;
    assert!(next < seen, "{next} is no lower than {seen}");
    let told = |index: u64| (format!("{index}:0"), "Told".to_owned());
    let reset = (String::new(), "events-reset".to_owned());
    assert_eq!(read_to(&mut during, "next").await, [told(next)]);
    for (i, (resumed, live)) in open.iter_mut().enumerate() {
        let got = read_to(resumed, "next").await;
        assert_eq!(got, [reset.clone(), told(next)], "node {i}");
        assert_eq!(read_to(live, "next").await, [told(next)], "node {i}");
    }
    let then = t.tell("then").await;
    for i in 0..4 {
        let got = fresh(&t, i, next, "then").await;
        assert_eq!(got, [told(next), told(then)], "node {i}");
    }

    let joins = (0..4).find(|i| !t.hosts(*i)).unwrap();
    let kept = (0..4).filter(|i| *i != waits);
    t.move_to(&kept.map(|i| i as u64 + 1).collect::<Vec<_>>())
        .await;
    let last = t.tell("last").await;
    assert!(t.group(joins).wait_applied(last, EVENTUALLY).await);
    let got = fresh(&t, joins, next, "last").await;
    assert_eq!(got, [told(next), told(then), told(last)]);
    crate::harness::poll::until(EVENTUALLY, "the replicas' states agree", || {
        let digests = |i: usize| t.group(i).digests().map(|d| d.applied);
        (0..4)
            .filter(|i| t.hosts(*i))
            .all(|i| digests(i) == digests(t.leader))
    })
    .await;
}

/// A stream ends when its app moves off the node that reads it, and when the app is deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_open_stream_ends_when_its_app_leaves_the_node() {
    let t = Told::start(4, |_| {}).await;
    let _i = t.tell("one").await;
    let hosts: Vec<usize> = (0..4).filter(|i| t.hosts(*i)).collect();
    let leaves = *hosts.iter().find(|i| **i != t.leader).unwrap();
    let mut open = t.open(leaves, 0).await;
    let _sent = read_to(&mut open, "one").await;
    let kept = (0..4).filter(|i| *i != leaves).map(|i| i as u64 + 1);
    t.move_to(&kept.collect::<Vec<_>>()).await;
    ends("the stream of the replica that left", &mut open).await;

    let mut open = Vec::new();
    for i in 0..4 {
        let mut stream = t.open(i, 0).await;
        let _sent = read_to(&mut stream, "one").await;
        open.push(stream);
    }
    let _gone = t.through[t.leader].apps().delete(&t.app).await.unwrap();
    for (i, stream) in open.iter_mut().enumerate() {
        ends(&format!("the stream of node {i}"), stream).await;
    }
}

/// A key is revoked while a client is slow to take what its stream has waiting: what the node has
/// not judged yet never goes out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_slow_stream_stops_soon_after_its_key_is_revoked() {
    let mut t = Told::start(3, |_| {}).await;
    // Nearly all the ring holds, far more than the connection's buffers.
    let (calls, each) = (32, 60);
    let mut last = 0;
    for n in 0..calls {
        let args = json!({ "n": each, "size": 4_000 });
        last = t.call("fill", args, &format!("fill{n}")).await;
    }
    let slow = (t.leader + 1) % 3;
    assert!(t.group(slow).wait_applied(last, EVENTUALLY).await);
    let auth = t.through[slow].auth();
    let label = typed(json!({ "label": "ci" }));
    let key = auth.apikey_create(label, Some(&mut t.pk)).await.unwrap();
    let client = t.c.client(slow);
    client.use_api_key(&key.key).await;
    let mut open: Events = Box::pin(client.events(&t.app, 0).await.unwrap());
    let _first = open.next().await.unwrap();
    // The node fills the buffers, and waits.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let auth = t.through[slow].auth();
    let revoked = auth.apikey_revoke(&key.key_id, Some(&mut t.pk)).await;
    let _revoked = revoked.unwrap();
    let mut got = 1;
    while let Some(_event) = (tokio::time::timeout(EVENTUALLY, open.next()).await).unwrap() {
        got += 1;
    }
    assert!(got < calls * each, "all {got} events went out");
}
