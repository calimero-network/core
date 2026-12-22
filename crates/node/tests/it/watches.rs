//! Live views on an in-process cluster: three nodes, the app on two of them, so a watch
//! stream is served by the leader, by a follower, or proxied by the node that does not host
//! the app (`api::watches`, `watch.rs`).

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use calimero_client::{Client, WatchNotice, WatchStream};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::system::shard;
use calimero_node::types::Caller;
use calimero_node::watch::MAX_WATCHES_PER_STREAM;
use common::{signed_up, typed, wire, Cluster};
use futures_util::StreamExt;
use serde_json::{json, Value};

/// The watch interval the test asks for: longer than three writes take, on a slow runner too.
const INTERVAL: Duration = Duration::from_millis(1000);

/// The next frame within `secs`, `None` if none came.
async fn frame(s: &mut WatchStream, secs: u64) -> Option<(String, String, Value)> {
    tokio::time::timeout(Duration::from_secs(secs), s.frames.next())
        .await
        .ok()
        .flatten()
}

/// Every frame that arrives within `ms` milliseconds.
async fn frames_for(s: &mut WatchStream, ms: u64) -> Vec<(String, String, Value)> {
    let until = tokio::time::Instant::now() + Duration::from_millis(ms);
    let mut out = Vec::new();
    while let Ok(Some(f)) = tokio::time::timeout_at(until, s.frames.next()).await {
        out.push(f);
    }
    out
}

/// The app's nodes: (leader, follower, the node that does not host it), by index.
async fn roles(c: &Cluster, app: &str) -> (usize, usize, usize) {
    for _ in 0..100 {
        let hosts: Vec<usize> = (0..3)
            .filter(|i| {
                c.nodes[*i]
                    .as_ref()
                    .is_some_and(|r| r.node.hosted(app).is_some())
            })
            .collect();
        if let (2, Some(leader)) = (hosts.len(), c.app_leader(app)) {
            let follower = *hosts.iter().find(|i| **i != leader).unwrap();
            let outsider = (0..3).find(|i| !hosts.contains(i)).unwrap();
            return (leader, follower, outsider);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the app did not settle on two replicas");
}

/// A `view-result`'s data is exactly `{ sub, index, answer }` and its id `<index>:<seq>`:
/// its index and answer.
fn result_of(kind: &str, id: &str, data: &Value, sub: &str) -> (u64, Value) {
    assert_eq!(kind, "view-result", "{data}");
    (
        frame_index(id, data, sub, &["answer", "index", "sub"]),
        data["answer"].clone(),
    )
}

/// A frame naming `sub` with exactly `keys`, whose id is `<index>:<seq>`: its index.
fn frame_index(id: &str, data: &Value, sub: &str, keys: &[&str]) -> u64 {
    let obj = data.as_object().expect("an object");
    let mut got: Vec<&str> = obj.keys().map(String::as_str).collect();
    got.sort_unstable();
    assert_eq!(got, keys, "{data}");
    assert_eq!(data["sub"], sub);
    let index = data["index"].as_u64().unwrap();
    let (id_index, seq) = id.split_once(':').expect("<index>:<seq>");
    assert_eq!(id_index.parse::<u64>().unwrap(), index);
    assert!(seq.parse::<u64>().is_ok(), "{id}");
    index
}

async fn signed_in(c: &Cluster, i: usize, pk: &mut SoftAuthenticator) -> Client {
    let client = c.client(i);
    let _s = client.sign_in(pk).await.unwrap();
    client
}

async fn kv_app(owner: &Client, extra: Value) -> String {
    let bundle = owner
        .packages()
        .bundle_put(common::component("fixture-kv"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let mut body = json!({ "name": "kv", "bundle": &bundle });
    if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        body.extend(extra.clone());
    }
    owner
        .apps()
        .create(typed(body))
        .await
        .map(|a| a.app_id)
        .unwrap()
}

async fn set(c: &Client, app: &str, key: &str, value: &str) -> u64 {
    c.apps()
        .call(
            app,
            "set",
            Some(json!({ "key": key, "value": value })),
            None,
            None,
            None,
        )
        .await
        .unwrap()
        .index
}

fn code(e: calimero_client::Error) -> Option<String> {
    e.code().map(str::to_owned)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_watched_view_is_noticed_on_any_node_only_when_what_it_read_changes() {
    let c = Cluster::start_with(3, |cfg| cfg.replicas = 2).await;
    let (owner, mut pk) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&owner, json!({})).await;
    let (leader, follower, outsider) = roles(&c, &app).await;

    for (at, name) in [
        (leader, "leader"),
        (follower, "follower"),
        (outsider, "proxy"),
    ] {
        let alice = signed_in(&c, at, &mut pk).await;
        let mut s = alice.watch_stream(&app, None).await.unwrap();
        // The stream is held by a replica: this node, or the one it proxies to.
        let holder: u64 = s.id.split('.').next().unwrap().parse().unwrap();
        assert!(c.nodes[holder as usize - 1]
            .as_ref()
            .unwrap()
            .node
            .hosted(&app)
            .is_some());
        if at != outsider {
            assert_eq!(holder, at as u64 + 1, "{name}");
        }
        let key = format!("k-{name}");
        let w = alice
            .add_watch(
                &app,
                &s.id,
                "get",
                json!({ "key": key }),
                Some(INTERVAL.as_millis() as u64),
            )
            .await
            .unwrap();
        assert_eq!(w.answer, Value::Null, "{name}");

        // A write elsewhere is not noticed.
        let _i = set(&owner, &app, "other", "x").await;
        assert!(frames_for(&mut s, 700).await.is_empty(), "{name}");

        // The first write is pushed at once; the ones within the interval after it come
        // as one more frame, with the newest answer. Only writes that all landed inside one
        // interval show that, so a slow attempt is thrown away and tried again.
        let mut settled = None;
        for attempt in 0..5 {
            let started = tokio::time::Instant::now();
            let mut last = 0;
            for n in 1..=3 {
                last = set(&owner, &app, &key, &format!("{attempt}-{n}")).await;
            }
            let landed_within = started.elapsed() < INTERVAL;
            let got = frames_for(&mut s, 1500).await;
            if landed_within {
                settled = Some((attempt, last, got));
                break;
            }
        }
        let (attempt, last, got) = settled.expect("three writes inside one interval");
        assert!(!got.is_empty() && got.len() < 3, "{name}: {got:?}");
        let (id, kind, data) = got.last().unwrap();
        let (index, answer) = result_of(kind, id, data, &w.sub);
        assert_eq!(index, last, "{name}");
        let newest = format!("{attempt}-3");
        assert_eq!(answer, json!(newest), "{name}");

        // The same answer again is not sent.
        let _i = set(&owner, &app, &key, &newest).await;
        assert!(frames_for(&mut s, 700).await.is_empty(), "{name}");

        // Removed, it is noticed no more.
        alice.remove_watch(&app, &w.sub).await.unwrap();
        let _i = set(&owner, &app, &key, "4").await;
        assert!(frames_for(&mut s, 700).await.is_empty(), "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_scan_is_noticed_for_writes_in_what_it_read_only() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&alice, json!({})).await;
    for k in ["a", "b"] {
        let _i = set(&alice, &app, k, "1").await;
    }
    let mut s = alice.watch_stream(&app, None).await.unwrap();
    let all = alice
        .add_watch(&app, &s.id, "entries", json!({}), None)
        .await
        .unwrap();
    assert_eq!(all.answer, json!({ "a": "1", "b": "1" }));
    // A new entry lands in the scanned table: noticed.
    let index = set(&alice, &app, "c", "1").await;
    let (id, kind, data) = frame(&mut s, 3).await.expect("a notice");
    let (at, answer) = result_of(&kind, &id, &data, &all.sub);
    assert_eq!(at, index);
    assert_eq!(answer, json!({ "a": "1", "b": "1", "c": "1" }));
    // A note is outside the entries table: not noticed.
    let _r = alice
        .apps()
        .call(
            &app,
            "note",
            Some(json!({ "id": "n1", "title": "t", "body": "b" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(frames_for(&mut s, 2000).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn watches_are_refused_unless_the_caller_may_call_a_subscribable_bounded_view() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (bob, _bk) = signed_up(&c, 1, "bob").await;
    let app = kv_app(&alice, json!({})).await;
    let s = alice.watch_stream(&app, None).await.unwrap();

    // Someone who cannot reach the app cannot watch it, on any stream.
    let e = bob
        .add_watch(&app, &s.id, "get", json!({ "key": "a" }), None)
        .await
        .unwrap_err();
    assert!(
        matches!(code(e).as_deref(), Some("NOT_FOUND" | "FORBIDDEN")),
        "an outsider's watch"
    );
    assert!(bob.watch_stream(&app, None).await.is_err());

    let e = alice
        .add_watch(&app, &s.id, "getResult", json!({ "key": "a" }), None)
        .await
        .unwrap_err();
    assert_eq!(code(e).as_deref(), Some("NOT_SUBSCRIBABLE"));
    let e = alice
        .add_watch(
            &app,
            &s.id,
            "set",
            json!({ "key": "a", "value": "1" }),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(code(e).as_deref(), Some("NOT_A_VIEW"));
    // A view reading more keys than a read set holds is refused, not cut down.
    let e = alice
        .add_watch(&app, &s.id, "probe", json!({ "n": 5000 }), None)
        .await
        .unwrap_err();
    assert_eq!(code(e).as_deref(), Some("READ_SET_UNBOUNDED"));
    let _ok = alice
        .add_watch(&app, &s.id, "probe", json!({ "n": 10 }), None)
        .await
        .unwrap();
    // A stream this cluster never made.
    let e = alice
        .add_watch(&app, "1.nope", "get", json!({ "key": "a" }), None)
        .await
        .unwrap_err();
    assert_eq!(code(e).as_deref(), Some("UNKNOWN_STREAM"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_who_loses_access_gets_watch_ended_and_no_notice() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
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
    let token = s(
        alice
            .orgs()
            .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
            .await
            .map(wire)
            .unwrap(),
        "token",
    );
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let bob_id = s(bob.auth().me().await.map(wire).unwrap(), "accountId");
    let app = kv_app(&alice, json!({ "org": org })).await;

    let mut stream = bob.watch_stream(&app, None).await.unwrap();
    let w = bob
        .add_watch(&app, &stream.id, "get", json!({ "key": "a" }), None)
        .await
        .unwrap();
    let _i = set(&alice, &app, "a", "1").await;
    let (_id, kind, _data) = frame(&mut stream, 3)
        .await
        .expect("a notice while a member");
    assert_eq!(kind, "view-result");

    // The removal alone ends the watch: no write to what it read is needed.
    let _r = alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut a))
        .await
        .unwrap();
    let got = frames_for(&mut stream, 4000).await;
    assert_eq!(got.len(), 1, "{got:?}");
    let (_id, kind, data) = &got[0];
    assert_eq!(kind, "watch-ended");
    assert_eq!(data, &json!({ "sub": w.sub, "reason": "access-lost" }));
    let _i = set(&alice, &app, "a", "2").await;
    assert!(frames_for(&mut stream, 2000).await.is_empty());
}

/// A holder cut off while their view ran gets no answer from it, on a replica that has not
/// applied the cut: they are judged on fresh state after the run, before the frame goes out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_holder_cut_off_while_the_view_ran_gets_no_answer() {
    const ELECTION_MS: u64 = 5_000; // a held replica must not campaign
    let c = Cluster::start_with(3, |cfg| {
        cfg.raft.election_min_ms = ELECTION_MS;
        cfg.raft.election_max_ms = ELECTION_MS + 1_000;
        // A judgement on the held replica waits for the release.
        cfg.read_wait = Duration::from_secs(20);
    })
    .await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let within = crate::harness::poll::EVENTUALLY;
    let leader = (0..3)
        .find(|i| node(*i).system.status().is_leader)
        .expect("a system leader");
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
        .await
        .unwrap()
        .token;
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let bob_id = bob.auth().me().await.unwrap().account_id;
    let lagging = crate::harness::poll::found(within, "a node leading neither", || {
        (0..3).find(|i| node(*i).leads_org(&org))?;
        (0..3).find(|i| *i != leader && !node(*i).leads_org(&org))
    })
    .await;
    let mut app = kv_app(&alice, json!({ "org": org })).await;
    while crate::harness::poll::found(within, "the app has a leader", || c.app_leader(&app)).await
        == lagging
    {
        app = kv_app(&alice, json!({ "org": org })).await;
    }

    let held = node(lagging);
    let dir = held.config.data_dir.clone();
    let caller = serde_json::to_string(&Caller::Account {
        account: bob_id.clone(),
    })
    .unwrap();
    let args = json!({ "key": "a" });
    for removed in [false, true] {
        let (bob_here, session) = loop {
            let bob_here = signed_in(&c, lagging, &mut b).await;
            let token = bob_here.session().await.unwrap().refresh_token;
            let group = shard::session_group(shard::refresh_shard(&token).unwrap());
            if !held.session_leads().contains(&(group, true)) {
                break (bob_here, group);
            }
        };
        let mut stream = bob_here.watch_stream(&app, None).await.unwrap();
        let w = bob_here
            .add_watch(&app, &stream.id, "get", args.clone(), None)
            .await
            .unwrap();
        let _i = set(&alice, &app, "a", &format!("before {removed}")).await;
        let (_id, kind, _data) = frame(&mut stream, 10).await.expect("a notice before");
        assert_eq!(kind, "view-result");

        // The next run waits for its slot, its holder judged already.
        let slot = held.watches.runs.slot((
            app.clone(),
            "get".to_owned(),
            args.to_string(),
            Some(caller.clone()),
        ));
        let running = slot.lock().await;
        let idle = Arc::strong_count(&slot);
        let _i = set(&alice, &app, "a", &format!("after {removed}")).await;
        crate::harness::poll::until(within, "the run waits for its slot", || {
            Arc::strong_count(&slot) > idle
        })
        .await;
        let group = if removed {
            held.sys(|s| s.tenant_groups[&org])
        } else {
            session
        };
        calimero_log::testing::hold_apply(&dir, group);
        if removed {
            let _r = alice
                .orgs()
                .remove_member(&org, &bob_id, Some(&mut a))
                .await
                .unwrap();
        } else {
            let elsewhere = c.client(leader);
            elsewhere
                .use_session(bob_here.session().await.unwrap())
                .await;
            let _r = elsewhere.auth().logout().await.unwrap();
        }
        drop(running);
        let sent = frames_for(&mut stream, 1000).await;
        calimero_log::testing::release_apply(&dir, group);
        assert!(sent.is_empty(), "removed: {removed}, sent {sent:?}");
        let (_id, kind, data) = frame(&mut stream, 10).await.expect("the watch ends");
        assert_eq!(kind, "watch-ended", "removed: {removed}, {data}");
        assert_eq!(data, json!({ "sub": w.sub, "reason": "access-lost" }));
    }
}

/// Once one judgement of a flush cannot catch up, the flush's other views do not wait for theirs:
/// a session that ended meanwhile loses its watches after about one judgement's wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_without_a_leader_holds_a_flush_up_once_not_once_per_view() {
    let c = Cluster::start(3).await;
    let within = crate::harness::poll::EVENTUALLY;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let app = kv_app(&alice, json!({ "org": org })).await;
    let mut stream = alice.watch_stream(&app, None).await.unwrap();
    let args = json!({ "key": "a" });
    // The longest interval, so a view put back is not due again while the test looks.
    for _ in 0..MAX_WATCHES_PER_STREAM {
        let _w = alice
            .add_watch(&app, &stream.id, "get", args.clone(), Some(u64::MAX))
            .await
            .unwrap();
    }

    // Every view waits for the one run they share, their holder judged already.
    let holder: usize = stream.id.split('.').next().unwrap().parse().unwrap();
    let node = &c.nodes[holder - 1].as_ref().unwrap().node;
    let account = alice.auth().me().await.unwrap().account_id;
    let slot = node.watches.runs.slot((
        app.clone(),
        "get".to_owned(),
        args.to_string(),
        Some(serde_json::to_string(&Caller::Account { account }).unwrap()),
    ));
    let running = slot.lock().await;
    let idle = Arc::strong_count(&slot);
    let _i = set(&alice, &app, "a", "1").await;
    crate::harness::poll::until(within, "the views wait for their run", || {
        Arc::strong_count(&slot) > idle
    })
    .await;
    let elsewhere = c.client(1);
    elsewhere.use_session(alice.session().await.unwrap()).await;
    let _r = elsewhere.auth().logout().await.unwrap();
    let tenant = node.sys(|s| s.tenant_groups[&org]);
    for url in &c.urls {
        calimero_node::testing::cut_raft(url, tenant);
    }
    // Its last leader answers reads on its own for less than an election timeout.
    tokio::time::sleep(Duration::from_millis(c.configs[0].raft.election_max_ms)).await;

    drop(running);
    let asked = tokio::time::Instant::now();
    let ended = frame(&mut stream, 60).await;
    let took = asked.elapsed();
    for url in &c.urls {
        calimero_node::testing::hold_raft(url, tenant, false);
    }
    let (_id, kind, data) = ended.expect("the watches end");
    assert_eq!(kind, "watch-ended", "{data}");
    assert_eq!(data["reason"], "access-lost");
    // One judgement takes about 4 s here, and at most 16 of the 64 run at once.
    assert!(took.as_secs() < 10, "waited once per view: {took:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_resumed_stream_gets_what_it_missed_and_a_lost_one_says_so() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&alice, json!({})).await;

    let s = alice.watch_stream(&app, None).await.unwrap();
    let id = s.id.clone();
    let w = alice
        .add_watch(&app, &id, "get", json!({ "key": "a" }), None)
        .await
        .unwrap();
    // The client goes; a write lands while it is away.
    drop(s);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let index = set(&alice, &app, "a", "1").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let mut again = alice
        .watch_stream(&app, Some((&id, w.index)))
        .await
        .unwrap();
    assert_eq!(again.id, id);
    let (nid, kind, data) = frame(&mut again, 3).await.expect("the missed answer");
    assert_eq!(result_of(&kind, &nid, &data, &w.sub), (index, json!("1")));
    // Resumed after that notice: nothing is sent again.
    drop(again);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut third = alice.watch_stream(&app, Some((&id, index))).await.unwrap();
    assert_eq!(third.id, id);
    assert!(frames_for(&mut third, 2000).await.is_empty());

    // A stream the node no longer holds comes back as a new one that says so: register
    // again.
    let mut fresh = alice
        .watch_stream(&app, Some(("1.gone", index)))
        .await
        .unwrap();
    assert_ne!(fresh.id, "1.gone");
    let (_id, kind, data) = frame(&mut fresh, 3).await.expect("a reset");
    assert_eq!((kind.as_str(), data), ("watch-reset", json!({})));

    // `Client::watch` does that by itself.
    let mut watch = alice
        .watch(&app, "get", json!({ "key": "b" }))
        .await
        .unwrap();
    let index = set(&alice, &app, "b", "1").await;
    let n = tokio::time::timeout(Duration::from_secs(3), watch.notices.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        n,
        WatchNotice::Answer {
            index,
            answer: json!("1")
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_burst_is_one_frame_per_interval_and_a_large_answer_a_bare_notice() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&alice, json!({})).await;
    let mut s = alice.watch_stream(&app, None).await.unwrap();
    // Asked for less than the app's 250 ms (`get`'s `watchIntervalMs`): the app's rate.
    let w = alice
        .add_watch(&app, &s.id, "get", json!({ "key": "a" }), Some(1))
        .await
        .unwrap();

    // Twenty writes: the first at once, then at most one frame per 250 ms; the last frame
    // has the last answer.
    let started = tokio::time::Instant::now();
    let mut last = 0;
    for v in 0..20 {
        last = set(&alice, &app, "a", &v.to_string()).await;
    }
    let spent = started.elapsed();
    let got = frames_for(&mut s, 2000).await;
    let most = 2 + usize::try_from(spent.as_millis() / 250).unwrap();
    assert!(!got.is_empty() && got.len() <= most, "{got:?} in {spent:?}");
    let (id, kind, data) = got.last().unwrap();
    assert_eq!(result_of(kind, id, data, &w.sub), (last, json!("19")));

    // An answer over 64 KiB is a bare `view-changed`; the client reads it.
    let big = "x".repeat(70 * 1024);
    let r = alice
        .apps()
        .call(
            &app,
            "put",
            Some(json!({ "key": "a", "value": big })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let (id, kind, data) = frame(&mut s, 3).await.expect("a notice");
    assert_eq!(kind, "view-changed");
    assert_eq!(frame_index(&id, &data, &w.sub, &["index", "sub"]), r.index);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_that_reads_the_directory_follows_system_changes() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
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
    let token = s(
        alice
            .orgs()
            .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
            .await
            .map(wire)
            .unwrap(),
        "token",
    );
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let bob_id = s(bob.auth().me().await.map(wire).unwrap(), "accountId");
    let app = kv_app(&alice, json!({ "org": org })).await;

    let mut stream = bob.watch_stream(&app, None).await.unwrap();
    let w = bob
        .add_watch(&app, &stream.id, "myRole", json!({}), None)
        .await
        .unwrap();
    assert_eq!(w.answer, json!("member"));
    // No app entry changes: the promotion is a system change.
    let _r = alice
        .orgs()
        .set_member(&org, &bob_id, typed(json!("admin")), Some(&mut a))
        .await
        .unwrap();
    let (id, kind, data) = frame(&mut stream, 5).await.expect("the new role");
    assert_eq!(result_of(&kind, &id, &data, &w.sub).1, json!("admin"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_signed_out_session_ends_its_watches() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&alice, json!({})).await;
    let laptop = signed_in(&c, 1, &mut pk).await;
    let mut stream = laptop.watch_stream(&app, None).await.unwrap();
    let w = laptop
        .add_watch(&app, &stream.id, "get", json!({ "key": "a" }), None)
        .await
        .unwrap();
    let _r = laptop.auth().logout().await.unwrap();
    let got = frames_for(&mut stream, 4000).await;
    assert_eq!(
        got.last().map(|(_, k, d)| (k.clone(), d.clone())),
        Some((
            "watch-ended".to_owned(),
            json!({ "sub": w.sub, "reason": "access-lost" })
        )),
        "{got:?}"
    );
}

/// The app sets how often a watch is sent a new answer (`get`: 250 ms, `entries`: the
/// default 1 s); a client asking for faster still gets the app's rate.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_app_sets_the_watch_rate_and_a_client_can_only_slow_it() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&alice, json!({})).await;
    let mut s = alice.watch_stream(&app, None).await.unwrap();
    let fast = alice
        .add_watch(&app, &s.id, "get", json!({ "key": "a" }), None)
        .await
        .unwrap();
    let slow = alice
        .add_watch(&app, &s.id, "entries", json!({}), Some(1))
        .await
        .unwrap();
    let slower = alice
        .add_watch(&app, &s.id, "get", json!({ "key": "a" }), Some(5_000))
        .await
        .unwrap();

    // A write every 100 ms for about 3 s, then what is still due.
    let started = tokio::time::Instant::now();
    for v in 0..30 {
        let _ = set(&alice, &app, "a", &v.to_string()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let spent = started.elapsed();
    let got = frames_for(&mut s, 2000).await;
    let count = |sub: &str| got.iter().filter(|(_, _, d)| d["sub"] == sub).count();
    let (fast, slow, slower) = (count(&fast.sub), count(&slow.sub), count(&slower.sub));
    let secs = usize::try_from(spent.as_secs()).unwrap();
    assert!(slow <= 2 + secs, "entries: {slow} frames in {spent:?}");
    assert!(
        slower <= 2 + secs / 5,
        "slowed get: {slower} frames in {spent:?}"
    );
    assert!(
        fast > slow + 2,
        "get {fast} vs entries {slow} frames in {spent:?}"
    );
}

/// Every node's count of one [`calimero_node::watch::RunStats`] field.
fn runs(c: &Cluster, f: fn(&calimero_node::watch::RunStats) -> u64) -> u64 {
    c.nodes
        .iter()
        .flatten()
        .map(|r| f(&r.node.watches.runs.stats))
        .sum()
}

fn reruns(s: &calimero_node::watch::RunStats) -> u64 {
    s.reruns.load(std::sync::atomic::Ordering::Relaxed)
}

/// Alice's org with Bob and Carol in it as members, and a kv app in it.
async fn org_with_members(
    c: &Cluster,
) -> (Client, SoftAuthenticator, Client, Client, String, String) {
    let (alice, mut a) = signed_up(c, 0, "alice").await;
    let (bob, _b) = signed_up(c, 1, "bob").await;
    let (carol, _c) = signed_up(c, 2, "carol").await;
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
    for who in [&bob, &carol] {
        let token = s(
            alice
                .orgs()
                .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
                .await
                .map(wire)
                .unwrap(),
            "token",
        );
        let _r = who.orgs().invite_redeem(&token).await.unwrap();
    }
    let app = kv_app(&alice, json!({ "org": org })).await;
    (alice, a, bob, carol, org, app)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sign_in_re_runs_no_view_and_a_promotion_only_the_promoted_ones() {
    let c = Cluster::start(3).await;
    let (alice, mut a, bob, carol, org, app) = org_with_members(&c).await;
    let mut bs = bob.watch_stream(&app, None).await.unwrap();
    let mut cs = carol.watch_stream(&app, None).await.unwrap();
    let wb = bob
        .add_watch(&app, &bs.id, "myRole", json!({}), None)
        .await
        .unwrap();
    let _wc = carol
        .add_watch(&app, &cs.id, "myRole", json!({}), None)
        .await
        .unwrap();
    assert!(frames_for(&mut bs, 1000).await.is_empty());
    let before = runs(&c, reruns);
    // Another session of Alice's: sessions and tokens change no fact a view reads.
    let _laptop = signed_in(&c, 2, &mut a).await;
    assert!(frames_for(&mut bs, 2000).await.is_empty());
    assert_eq!(runs(&c, reruns), before);
    // Bob promoted: Bob's view runs again, Carol's does not.
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = alice
        .orgs()
        .set_member(&org, &bob_id, typed(json!("admin")), Some(&mut a))
        .await
        .unwrap();
    let (id, kind, data) = frame(&mut bs, 5).await.expect("Bob's new role");
    assert_eq!(result_of(&kind, &id, &data, &wb.sub).1, json!("admin"));
    assert!(frames_for(&mut cs, 2000).await.is_empty());
    assert_eq!(runs(&c, reruns), before + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn fifty_watches_of_one_view_share_one_run_per_change() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&alice, json!({})).await;
    let mut stream = alice.watch_stream(&app, None).await.unwrap();
    let mut subs = Vec::new();
    for _ in 0..50 {
        let w = alice
            .add_watch(&app, &stream.id, "get", json!({ "key": "a" }), None)
            .await
            .unwrap();
        subs.push(w.sub);
    }
    let before = runs(&c, reruns);
    let _i = set(&alice, &app, "a", "1").await;
    let got = frames_for(&mut stream, 3000).await;
    assert_eq!(got.len(), 50, "{got:?}");
    assert!(got.iter().all(|(_, _, d)| d["answer"] == json!("1")));
    assert_eq!(runs(&c, reruns) - before, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn over_the_run_budget_frames_come_later_and_none_is_lost() {
    let c = Cluster::start(3).await;
    for r in c.nodes.iter().flatten() {
        r.node.watches.runs.set_per_sec(1);
    }
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&alice, json!({})).await;
    let mut stream = alice.watch_stream(&app, None).await.unwrap();
    let mut subs = Vec::new();
    for k in ["a", "b", "c", "d"] {
        let w = alice
            .add_watch(&app, &stream.id, "get", json!({ "key": k }), None)
            .await
            .unwrap();
        subs.push((w.sub, k));
    }
    for k in ["a", "b", "c", "d"] {
        let _i = set(&alice, &app, k, &format!("{k}1")).await;
    }
    let got = frames_for(&mut stream, 12000).await;
    for (sub, k) in &subs {
        let last = got
            .iter()
            .rev()
            .find(|(_, _, d)| d["sub"] == json!(sub))
            .unwrap_or_else(|| panic!("no frame for {k}: {got:?}"));
        assert_eq!(last.2["answer"], json!(format!("{k}1")));
    }
    assert!(
        runs(&c, |s| s
            .deferred
            .load(std::sync::atomic::Ordering::Relaxed))
            > 0
    );
}

/// Alice's org with Bob and Carol in it as members, both signed in on node 1, and a kv app
/// in it: (alice, her passkey, bob, carol, org, app).
async fn org_on_one_node(
    c: &Cluster,
) -> (Client, SoftAuthenticator, Client, Client, String, String) {
    let (alice, mut a) = signed_up(c, 0, "alice").await;
    let (bob, _b) = signed_up(c, 1, "bob").await;
    let (carol, _c) = signed_up(c, 1, "carol").await;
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
    for who in [&bob, &carol] {
        let token = s(
            alice
                .orgs()
                .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
                .await
                .map(wire)
                .unwrap(),
            "token",
        );
        let _r = who.orgs().invite_redeem(&token).await.unwrap();
    }
    let app = kv_app(&alice, json!({ "org": org })).await;
    (alice, a, bob, carol, org, app)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn another_caller_cannot_delete_use_or_resume_a_watch_stream() {
    let c = Cluster::start(3).await;
    let (alice, _a, bob, _carol, _org, app) = org_on_one_node(&c).await;
    let mut s = alice.watch_stream(&app, None).await.unwrap();
    let w = alice
        .add_watch(&app, &s.id, "get", json!({ "key": "a" }), None)
        .await
        .unwrap();

    // Bob reaches the app, but Alice's stream and watch are not his: refused as if they
    // did not exist.
    let e = bob.remove_watch(&app, &w.sub).await.unwrap_err();
    assert_eq!(code(e).as_deref(), Some("UNKNOWN_WATCH"));
    let e = bob
        .add_watch(&app, &s.id, "get", json!({ "key": "a" }), None)
        .await
        .unwrap_err();
    assert_eq!(code(e).as_deref(), Some("UNKNOWN_STREAM"));
    let mut taken = bob.watch_stream(&app, Some((&s.id, 0))).await.unwrap();
    assert_ne!(taken.id, s.id);
    let (_id, kind, _data) = frame(&mut taken, 3).await.expect("a reset");
    assert_eq!(kind, "watch-reset");

    // Alice's watch is intact and only her stream hears of it.
    let index = set(&alice, &app, "a", "1").await;
    let (id, kind, data) = frame(&mut s, 3).await.expect("Alice's notice");
    assert_eq!(result_of(&kind, &id, &data, &w.sub), (index, json!("1")));
    assert!(frames_for(&mut taken, 2000).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_watch_from_another_session_cannot_be_deleted() {
    let c = Cluster::start(3).await;
    let (phone, mut pk) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&phone, json!({})).await;
    let laptop = signed_in(&c, 0, &mut pk).await;
    let mut s = phone.watch_stream(&app, None).await.unwrap();
    let w = phone
        .add_watch(&app, &s.id, "get", json!({ "key": "a" }), None)
        .await
        .unwrap();

    let e = laptop.remove_watch(&app, &w.sub).await.unwrap_err();
    assert_eq!(code(e).as_deref(), Some("UNKNOWN_WATCH"));
    let index = set(&phone, &app, "a", "1").await;
    let (id, kind, data) = frame(&mut s, 3).await.expect("the phone's notice");
    assert_eq!(result_of(&kind, &id, &data, &w.sub), (index, json!("1")));
}

/// A stream is judged as the session that opened it: another session of the same account
/// (one that may be signed out on its own) neither takes it over nor adds to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn another_session_cannot_resume_or_add_to_a_watch_stream() {
    let c = Cluster::start(3).await;
    let (phone, mut pk) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&phone, json!({})).await;
    let laptop = signed_in(&c, 0, &mut pk).await;
    let s = phone.watch_stream(&app, None).await.unwrap();
    let w = phone
        .add_watch(&app, &s.id, "get", json!({ "key": "a" }), None)
        .await
        .unwrap();
    let e = laptop
        .add_watch(&app, &s.id, "get", json!({ "key": "b" }), None)
        .await
        .unwrap_err();
    assert_eq!(code(e).as_deref(), Some("UNKNOWN_STREAM"));

    // The phone goes; the laptop asks for its stream and gets a new, empty one.
    drop(s);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stream_id = phone_stream_of(&c, &w.sub);
    let mut taken = laptop
        .watch_stream(&app, Some((&stream_id, 0)))
        .await
        .unwrap();
    assert_ne!(taken.id, stream_id);
    let (_id, kind, _data) = frame(&mut taken, 3).await.expect("a reset");
    assert_eq!(kind, "watch-reset");
    let _i = set(&phone, &app, "a", "1").await;
    assert!(frames_for(&mut taken, 2000).await.is_empty());
    // The laptop signs out: nothing of the phone's goes with it, and the phone resumes.
    let _r = laptop.auth().logout().await.unwrap();
    let mut back = phone
        .watch_stream(&app, Some((&stream_id, w.index)))
        .await
        .unwrap();
    assert_eq!(back.id, stream_id);
    let (id, kind, data) = frame(&mut back, 3).await.expect("the missed answer");
    assert_eq!(result_of(&kind, &id, &data, &w.sub).1, json!("1"));
}

/// The id of the stream that holds watch `sub`, from the node that holds it.
fn phone_stream_of(c: &Cluster, sub: &str) -> String {
    c.nodes
        .iter()
        .flatten()
        .find_map(|r| r.node.watches.stream_of(sub).map(|s| s.id.clone()))
        .expect("the watch's stream")
}

/// A view that reads who called it is run for each caller: one caller's answer never
/// reaches another's watch, even when the same change re-runs both.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn watchers_of_a_view_that_reads_the_caller_each_get_their_own_answer() {
    let c = Cluster::start(3).await;
    let (alice, mut a, bob, carol, org, app) = org_on_one_node(&c).await;
    let mut bs = bob.watch_stream(&app, None).await.unwrap();
    let mut cs = carol.watch_stream(&app, None).await.unwrap();
    let wb = bob
        .add_watch(&app, &bs.id, "myRole", json!({}), None)
        .await
        .unwrap();
    let wc = carol
        .add_watch(&app, &cs.id, "myRole", json!({}), None)
        .await
        .unwrap();
    assert_eq!(
        (wb.answer.clone(), wc.answer),
        (json!("member"), json!("member"))
    );
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = alice
        .orgs()
        .set_member(&org, &bob_id, typed(json!("admin")), Some(&mut a))
        .await
        .unwrap();
    let (id, kind, data) = frame(&mut bs, 5).await.expect("Bob's new role");
    assert_eq!(result_of(&kind, &id, &data, &wb.sub).1, json!("admin"));
    // A new app is an entry nobody classified: every view that read the system runs
    // again, Bob's and Carol's at the same state. Neither answer changed.
    let before = runs(&c, reruns);
    let _other = kv_app(&alice, json!({})).await;
    // Bob's view ran for his new role just now, so its next run waits out his interval.
    for _ in 0..100 {
        if runs(&c, reruns) >= before + 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(runs(&c, reruns) >= before + 2);
    assert!(frames_for(&mut cs, 300).await.is_empty());
    assert!(frames_for(&mut bs, 300).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_watches_cannot_exceed_a_streams_cap_and_large_arguments_are_refused() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&alice, json!({})).await;
    let s = alice.watch_stream(&app, None).await.unwrap();
    let max = calimero_node::watch::MAX_WATCHES_PER_STREAM;
    let (alice, app, id) = (&alice, &app, &s.id);
    let tries = (0..max + 16).map(|i| async move {
        alice
            .add_watch(app, id, "get", json!({ "key": format!("k{i}") }), None)
            .await
    });
    let got = futures_util::future::join_all(tries).await;
    let ok = got.iter().filter(|r| r.is_ok()).count();
    assert_eq!(ok, max);
    for e in got.into_iter().filter_map(Result::err) {
        assert_eq!(code(e).as_deref(), Some("TOO_MANY_WATCHES"));
    }
    let held: usize = c
        .nodes
        .iter()
        .flatten()
        .map(|r| r.node.watches.total())
        .sum();
    assert_eq!(held, max);

    let big = "x".repeat(calimero_node::watch::MAX_WATCH_ARGS_BYTES);
    let s2 = alice.watch_stream(app, None).await.unwrap();
    let e = alice
        .add_watch(app, &s2.id, "get", json!({ "key": big }), None)
        .await
        .unwrap_err();
    assert_eq!(code(e).as_deref(), Some("ARGS_TOO_LARGE"));
}

/// One caller cannot hold every watch stream a node serves: past its own share it is
/// refused, and someone else still opens one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_caller_cannot_take_every_watch_stream_of_a_node() {
    let c = Cluster::start(3).await;
    let (_alice, mut a, bob, _carol, _org, app) = org_on_one_node(&c).await;
    let alice = signed_in(&c, 1, &mut a).await;
    let max = calimero_node::watch::MAX_WATCH_STREAMS_PER_CALLER;
    let mut held = Vec::new();
    for _ in 0..max {
        held.push(alice.watch_stream(&app, None).await.unwrap());
    }
    // Streams outlive their connection for a while: dropping them frees nothing yet.
    held.clear();
    let Err(e) = alice.watch_stream(&app, None).await else {
        panic!("a stream past the caller's share");
    };
    assert_eq!(code(e).as_deref(), Some("RATE_LIMITED"));
    let _s = bob.watch_stream(&app, None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_revoked_api_key_ends_its_watches() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let app = kv_app(&alice, json!({})).await;
    let made = alice
        .auth()
        .apikey_create(
            typed(json!({ "label": "ci", "apps": [app] })),
            Some(&mut pk),
        )
        .await
        .unwrap();
    let machine = c.client(0);
    machine.use_api_key(&made.key).await;
    let mut s = machine.watch_stream(&app, None).await.unwrap();
    let w = machine
        .add_watch(&app, &s.id, "get", json!({ "key": "a" }), None)
        .await
        .unwrap();
    // The key's owner cannot touch the key's watch either: another caller.
    let e = alice.remove_watch(&app, &w.sub).await.unwrap_err();
    assert_eq!(code(e).as_deref(), Some("UNKNOWN_WATCH"));

    let _r = alice
        .auth()
        .apikey_revoke(&made.key_id, Some(&mut pk))
        .await
        .unwrap();
    let got = frames_for(&mut s, 4000).await;
    assert_eq!(
        got.iter()
            .map(|(_, k, d)| (k.clone(), d.clone()))
            .collect::<Vec<_>>(),
        vec![(
            "watch-ended".to_owned(),
            json!({ "sub": w.sub, "reason": "access-lost" })
        )],
    );
    let _i = set(&alice, &app, "a", "1").await;
    assert!(frames_for(&mut s, 2000).await.is_empty());
}
