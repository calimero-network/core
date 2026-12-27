//! Replicas of a component's app: backups, large entries, moves, and snapshot
//! installs.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backups_are_encrypted_and_restorable() {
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
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "secret", "value": "plaintext-value" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let node = &c.nodes[leader].as_ref().unwrap().node;
    // The app's snapshot, and the system group's when this node leads it too.
    let written = node.backup_everything().await.unwrap().written;
    assert!(written >= 1, "{written}");
    let dir = node.config.backup_dir.clone().unwrap();
    let file = std::fs::read_dir(dir.join(&app))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let raw = std::fs::read(&file).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("plaintext-value"));
    let (_index, data) = calimero_node::backup::latest(&dir, node.cluster_key(), &app)
        .unwrap()
        .unwrap();
    // The app's rows are in it, opened with the storage key (the log's sealed
    // snapshot file).
    assert!(data
        .iter()
        .any(|(_k, v)| String::from_utf8_lossy(v).contains("plaintext-value")));
}

/// Regression: Raft entries carrying WASM bundles exceeded the HTTP body
/// limit (2 MiB), so followers were refused (413) forever and fell behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_entries_reach_every_replica() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let mut wasm = kv_wasm();
    // A 2.5 MiB custom section: valid WASM, one entry well over 2 MiB.
    let payload = vec![0_u8; 2_500_000];
    let mut section = vec![3, b'p', b'a', b'd'];
    section.extend_from_slice(&payload);
    let mut size = section.len();
    let mut leb = Vec::new();
    loop {
        let byte = (size & 0x7f) as u8;
        size >>= 7;
        if size == 0 {
            leb.push(byte);
            break;
        }
        leb.push(byte | 0x80);
    }
    wasm.push(0);
    wasm.extend_from_slice(&leb);
    wasm.extend_from_slice(&section);
    let hash = alice
        .packages()
        .bundle_put(wasm)
        .await
        .map(|b| b.hash)
        .unwrap();
    let leader_applied = c
        .nodes
        .iter()
        .flatten()
        .filter_map(|r| r.node.system.status().last_log)
        .max()
        .unwrap_or(0);
    for r in c.nodes.iter().flatten() {
        assert!(
            r.node
                .system
                .wait_applied(leader_applied, Duration::from_secs(10))
                .await,
            "node {} fell behind",
            r.node.config.node_id
        );
        assert_eq!(r.node.sys(|s| s.packages.bundles.len()), 1);
        assert!(r.node.engine.get_blob(&hash).unwrap().is_some());
    }
    // The log keeps moving after the large bundle.
    let app = alice
        .apps()
        .create(typed(json!({ "name": "big", "bundle": &hash })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _out = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn ops_moves_an_app_and_points_followers_at_the_leader() {
    let c = Cluster::start(4).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    let replicas: Vec<u64> = serde_json::from_value(created["replicas"].clone()).unwrap();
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
    let spare = (1..=4).find(|n| !replicas.contains(n)).unwrap();
    let leader = c.app_leader(&app).unwrap() as u64 + 1;
    let follower = *replicas.iter().find(|r| **r != leader).unwrap();
    // Move the app off its current leader, the hardest case.
    let new: Vec<u64> = replicas
        .iter()
        .copied()
        .filter(|r| *r != leader)
        .chain([spare])
        .collect();

    let ops = |i: u64| {
        let client = c.client(i as usize - 1);
        async move {
            client.use_api_key("ops-secret").await;
            client
        }
    };
    // A follower names the leader instead of failing opaquely.
    let err = ops(follower)
        .await
        .ops()
        .set_replicas(&app, typed(json!(new)), Some(&common::operator_sign))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("NOT_LEADER"), "{err}");
    let url = err.details().unwrap()["leaderUrl"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(url, c.urls[leader as usize - 1]);

    let moved = ops(leader)
        .await
        .ops()
        .set_replicas(&app, typed(json!(new)), Some(&common::operator_sign))
        .await
        .map(wire)
        .unwrap();
    let mut voters: Vec<u64> = serde_json::from_value(moved["status"]["voters"].clone()).unwrap();
    voters.sort_unstable();
    let mut want = new.clone();
    want.sort_unstable();
    assert_eq!(voters, want);
    let v = alice
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("1"));

    // The node the app moved off still serves it, by forwarding.
    let off = c.client(leader as usize - 1);
    off.use_session(alice.session().await.unwrap()).await;
    let v = off
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("1"));
    let _ = off
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "b", "value": "2" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
}

/// A backup of an app while its leader sends a lagging replica a snapshot, and writes go on: the
/// backup holds the newest of them, the replica reads the file it was sent to its end, and only
/// the leader has a snapshot file after.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_during_a_transfer_and_the_transfer_both_end_whole() {
    use calimero_log::testing::{build_waiting, hold_build, release_build, BuildPoint};

    let mut c = Cluster::start_with(3, |cfg| cfg.raft.snapshot_every = 1_000_000).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let lagging = (leader + 1) % 3;
    c.stop(lagging).await;
    let cl = c.client(leader);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    let put = async |key: &str, value: &str| {
        let args = json!({ "key": key, "value": value });
        let call = cl.apps().call(&app, "set", Some(args), None, None, None);
        call.await.unwrap().index
    };
    // Several pieces of a snapshot, in values an event can carry.
    let large = "v".repeat(15 * 1024);
    let mut last = 0;
    for i in 0..240 {
        last = put(&format!("k{i}"), &large).await;
    }
    for i in [leader, 3 - leader - lagging] {
        let g = hosted_on(&c, i, &app).await;
        cut_log(&g, last).await;
    }

    let group = hosted_on(&c, leader, &app).await.id();
    let to = c.configs[lagging].data_dir.clone();
    hold_build(&to, group, BuildPoint::Receive);
    c.restart(lagging, |_| {}).await;
    crate::harness::poll::until(Duration::from_secs(60), "a transfer", || {
        build_waiting(&to, group)
    })
    .await;
    last = put("k0", "newest").await;
    let node = Arc::clone(&c.nodes[leader].as_ref().unwrap().node);
    let report = node.backup_everything().await.unwrap();
    assert!(report.backed_up.contains(&app), "{report:?}");
    let dir = node.config.backup_dir.clone().unwrap();
    let found =
        calimero_node::backup::find_newest(&dir, node.cluster_key(), &app, |_, _| true).unwrap();
    assert!(found.index >= last, "{} is before {last}", found.index);
    assert!(build_waiting(&to, group), "the transfer still runs");
    let at_the_sender = node.engine.snapshot_file(group).unwrap().unwrap();
    assert!(at_the_sender.0 >= last, "the file sent was replaced");
    drop(at_the_sender);
    release_build(&to, group);

    let g = hosted_on(&c, lagging, &app).await;
    assert!(g.wait_applied(last, Duration::from_secs(60)).await);
    let installed = g.metrics().snapshot.map(|l| l.index);
    assert!(installed.is_some_and(|at| at < last), "{installed:?}");
    let files = |i: usize| {
        let dir = c.configs[i].data_dir.join("snapshots");
        let of_app = format!("g{group}-");
        let names = std::fs::read_dir(dir)
            .unwrap()
            .map(|f| f.unwrap().file_name());
        names
            .filter(|n| n.to_string_lossy().starts_with(&of_app))
            .count()
    };
    crate::harness::poll::until(Duration::from_secs(20), "the leader's file alone", || {
        (0..3).all(|i| files(i) == usize::from(i == leader))
    })
    .await;
}

/// An install that takes longer than the leader waits for one answer, over the nodes' own HTTP,
/// while more is written than the log's budget: the snapshot is sent once, the entries after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_installs_slowly_is_sent_one_snapshot() {
    const KIB: usize = 1024;
    let mut c = Cluster::start_with(3, |cfg| {
        cfg.raft.snapshot_every = 1_000_000;
        cfg.raft.log_budget.min = 4 * KIB as u64;
    })
    .await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let kv = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let kv = typed(json!({ "name": "kv", "bundle": kv }));
    let app = alice.apps().create(kv).await.unwrap().app_id;
    let leader = c.app_leader(&app).unwrap();
    let slow = (leader + 1) % 3;
    let _had = c.caught_up_on(slow, &app).await;
    c.stop(slow).await;
    let cl = c.client(leader);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    let write = async |from: usize, to: usize| {
        for i in from..to {
            let row = json!({ "key": format!("k{i}"), "value": "v".repeat(10 * KIB) });
            let set = cl.apps().call(&app, "set", Some(row), None, None, None);
            let _index = set.await.unwrap();
        }
    };
    write(0, 40).await;
    let g = hosted_on(&c, leader, &app).await;
    cut_log(&g, c.applied_on(leader, &app)).await;

    let engine = &c.nodes[leader].as_ref().unwrap().node.engine;
    engine.limit_snapshot_answers(Duration::from_secs(1));
    let dir = c.configs[slow].data_dir.clone();
    calimero_log::testing::slow_installs(&dir, Duration::from_secs(4));
    c.restart(slow, |_| {}).await;
    let group = hosted_on(&c, slow, &app).await;
    // Each transfer is received into a file of its own, there for as long as it is waited for.
    let prefix = format!("g{}-recv-", group.id());
    let receiving = || {
        let files = std::fs::read_dir(dir.join("snapshots")).unwrap();
        let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
        names.filter(|f| f.starts_with(&prefix)).collect::<Vec<_>>()
    };
    let mut received = std::collections::BTreeSet::new();
    let written = std::cell::Cell::new(false);
    let more = async {
        crate::harness::poll::until(Duration::from_secs(20), "a transfer", || {
            !receiving().is_empty()
        })
        .await;
        write(40, 60).await;
        written.set(true);
    };
    let watch = async {
        while !written.get() || group.applied() < c.applied_on(leader, &app) {
            received.extend(receiving());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let both = async { tokio::join!(more, watch) };
    let _there = tokio::time::timeout(Duration::from_secs(30), both)
        .await
        .expect("the node gets there");
    assert_eq!(received.len(), 1, "{received:?}");
}

/// Unique ids, timers and the host records through a snapshot install: a follower that was
/// down while the log moved past what the leader keeps installs the leader's
/// snapshot, then leads. Its `last_id`, timer slots, `install_ts_ms` and
/// executor came with the snapshot: no unique id is reused, and no timer slot
/// runs twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_snapshot_install_carries_a_components_host_records() {
    let mut c = Cluster::start_with(3, |cfg| cfg.raft.snapshot_every = 20).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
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
    let leader = c.app_leader(&app).unwrap();
    let lagging = (leader + 1) % 3;
    let other = (leader + 2) % 3;
    let mut issued = vec![new_id(&alice, &app).await];
    let lagging_applied = c.caught_up_on(lagging, &app).await;
    c.stop(lagging).await;

    // While it is down: a tick and some calls, then the live nodes cut their logs, so only a
    // snapshot brings it up.
    c.advance_all(HOUR);
    let cl = c.client(other);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    let ticked = beats_reach(&cl, &app, 1, 10).await;
    for _ in 0..10 {
        issued.push(new_id(&cl, &app).await);
    }
    let behind = c.applied_on(leader, &app);
    for i in [leader, other] {
        let g = hosted_on(&c, i, &app).await;
        cut_log(&g, behind).await;
    }
    let held = {
        let g = c.nodes[leader].as_ref().unwrap().node.hosted(&app).unwrap();
        g.read_local(|m, _| m.state.component.head.clone())
    };

    // It comes back (its own snapshots off, so a snapshot it holds is the leader's)
    // on app time as the others see it.
    c.restart(lagging, |cfg| {
        cfg.raft.snapshot_every = 1_000_000;
        cfg.clock_offset_ms = HOUR;
    })
    .await;
    let target = c.applied_on(leader, &app);
    let group = hosted_on(&c, lagging, &app).await;
    let snapshot = || group.metrics().snapshot.map(|l| l.index);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while group.applied() < target || snapshot().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "node {lagging} did not catch up to {target}: applied {}, snapshot {:?}",
            group.applied(),
            snapshot()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let installed = snapshot();
    assert!(
        installed.is_some_and(|i| i > lagging_applied),
        "no snapshot installed past {lagging_applied}: {installed:?}"
    );
    let restored = group.read_local(|m, _| m.state.component.head.clone());
    assert_eq!(restored.install_ts_ms, held.install_ts_ms);
    assert_eq!(restored.timers, held.timers);
    assert!(restored.last_id >= held.last_id, "{restored:?} vs {held:?}");
    drop(group);

    // It leads: the leader goes, and the restored node calls the election.
    c.stop(leader).await;
    let group = hosted_on(&c, lagging, &app).await;
    for _ in 0..100 {
        if c.app_leader(&app) == Some(lagging) {
            break;
        }
        let _r = group.raft().trigger().elect(false).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    drop(group);
    assert_eq!(c.app_leader(&app), Some(lagging), "the restored node leads");
    let cl = c.client(lagging);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    // The slot applied before the snapshot is due again by the clock, never run again.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(beats(&cl, &app).await, ticked, "a slot ran twice");
    for _ in 0..3 {
        let id = new_id(&cl, &app).await;
        assert!(!issued.contains(&id), "id reused: {id:?}");
        issued.push(id);
    }
    // The next slot runs once.
    for r in c.nodes.iter().flatten() {
        r.node.advance_clock(HOUR);
    }
    let rows = beats_reach(&cl, &app, 2, 10).await;
    let mut seen = slots(&rows);
    seen.dedup();
    assert_eq!(seen.len(), rows.len(), "a slot ran twice: {rows:?}");
}
