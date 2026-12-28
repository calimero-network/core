//! Raft between nodes: quiet groups, misaddressed messages, batched heartbeats,
//! slow attestations and replicas whose state differs.

use calimero_node::node::digests::DigestsAsk;
use calimero_node::node::proof::Outcome;

use super::*;

/// Idle groups go quiet: an organization's
/// tenant group and an app's group stop heartbeating on every node, keeping their leaders and
/// terms. A write to each still commits at once (the leader renews openraft's quorum lease
/// first, which a silent leader lets lapse), and the groups go quiet again after.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn idle_groups_go_quiet_and_a_write_still_commits() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it waits for the tenant and app groups to go
    // quiet on every node, which hosts them only as a holder.
    let c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Quiet", None, None)
        .await
        .unwrap()
        .org_id;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({ "org": org })).await;
    set_through(&alice, &app, "a", "1").await.unwrap();
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let tenant = node(0).sys(|s| s.tenant_groups[&org]);
    let app_group = node(0).sys(|s| s.apps.records[&app].group);
    let quiet = |g: u64| (0..3).all(|i| node(i).engine.is_quiet(g));
    harness::poll::until(
        Duration::from_secs(30),
        "the tenant and app groups go quiet on every node",
        || quiet(tenant) && quiet(app_group),
    )
    .await;
    let led = |g: u64| (0..3).find_map(|i| node(i).engine.lead_term(g).map(|term| (i, term)));
    let before = (led(tenant), led(app_group));

    // Where a quiet group's log ends is known on every node, though its leader hears from none.
    let ask = DigestsAsk {
        groups: vec![app_group],
        after: [(app_group, 0)].into(),
        ..DigestsAsk::default()
    };
    let leader = led(app_group).unwrap().0;
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "its leader hears from none",
        || async {
            let id = node(leader).config.node_id;
            let said = node(leader).digests_for(id, &ask).await;
            match said.groups[&app_group].committed {
                None => Ok(()),
                committed => Err(committed),
            }
        },
    )
    .await;
    let last = node(leader).hosted(&app).unwrap().status().last_log;
    for i in 0..3 {
        let end = node(i).ends_of(&[app_group]).await[&app_group];
        assert_eq!(end.map(|l| l.index), last, "node {i}");
        assert!(quiet(app_group), "asking woke the group");
    }
    assert_eq!(node(leader).hosted(&app).unwrap().status().last_log, last);

    let _ok = alice
        .orgs()
        .metadata(&org, json!({ "after": "quiet" }))
        .await
        .unwrap();
    set_through(&alice, &app, "b", "2").await.unwrap();
    assert_eq!(
        (led(tenant), led(app_group)),
        before,
        "a leader or term changed"
    );
    harness::poll::until(Duration::from_secs(30), "the groups go quiet again", || {
        quiet(tenant) && quiet(app_group)
    })
    .await;
}

/// A Raft message the sender meant for one node, reaching another (an address
/// now answered by another node of the cluster: a reused port, a node moved or
/// replaced), is refused there, never handled as that node's own. It comes over
/// the real peer path (`peer_post`: an identified channel, `api::internal::peer`) from
/// the genuine leader, so the sender and membership checks pass: only the
/// addressee is wrong. A message without an addressee (a peer on the previous
/// release) is still handled, and both are counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_raft_message_for_another_node_is_refused_and_the_group_stays_healthy() {
    let c = Cluster::start(3).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let leader = (0..3)
        .find(|i| node(*i).system.status().is_leader)
        .expect("a system leader");
    let followers: Vec<usize> = (0..3).filter(|i| *i != leader).collect();
    let (meant, reached) = (followers[0], followers[1]);
    let leader_id = node(leader).config.node_id;
    let meant_id = node(meant).config.node_id;
    let reached_id = node(reached).config.node_id;
    let before = node(leader).system.status();
    // `calimero_raft_misaddressed_total{reason}` on the node the messages reach.
    let ops = c.client(reached);
    ops.use_api_key("ops-secret").await;
    let misaddressed = || async {
        let text = ops.ops().metrics().await.unwrap();
        let count = |reason: &str| -> u64 {
            let prefix = format!("calimero_raft_misaddressed_total{{reason=\"{reason}\"}} ");
            text.lines()
                .find_map(|l| l.strip_prefix(prefix.as_str()))
                .unwrap_or_else(|| panic!("no {prefix} in the metrics"))
                .parse()
                .unwrap()
        };
        (count("not_addressee"), count("no_target"))
    };
    let counted_before = misaddressed().await;

    // The leader's heartbeat at a newer term, with nothing to append, meant
    // for `meant`. Had the reached node taken it as its own, it would move to
    // that term and refuse the leader's appends at the old one, and the group
    // would hold an election.
    let term = before.term + 10;
    let heartbeat = json!({
        "group": 1,
        "target": meant_id,
        "rpc": { "Append": {
            "vote": { "leader_id": { "term": term, "node_id": leader_id }, "committed": true },
            "prev_log_id": null,
            "leader_commit": null,
            "entries": [],
        } },
    });
    let refused = node(leader)
        .peer_post(&c.urls[reached], "internal/raft", &heartbeat)
        .await
        .expect_err("a message for another node must be refused");
    let refused = format!("{refused:#}");
    assert!(refused.contains("NOT_ADDRESSEE"), "{refused}");
    assert!(
        refused.contains(&format!("for node {meant_id}; this is node {reached_id}")),
        "{refused}"
    );

    // No addressee (a peer on the previous release): handled as before. The
    // leader's vote for a term long past changes nothing and is answered as a
    // vote.
    let stale_vote = json!({
        "group": 1,
        "rpc": { "Vote": {
            "vote": { "leader_id": { "term": 0, "node_id": leader_id }, "committed": false },
            "last_log_id": null,
        } },
    });
    let answered = node(leader)
        .peer_post(&c.urls[reached], "internal/raft", &stale_vote)
        .await
        .expect("a message without an addressee is handled");
    assert!(answered.get("Vote").is_some(), "{answered}");

    // Both are counted where they arrived: one refused, one accepted without an
    // addressee. Nothing else in this process sends either.
    let counted = misaddressed().await;
    assert_eq!(
        (counted.0 - counted_before.0, counted.1 - counted_before.1),
        (1, 1),
        "not_addressee and no_target deltas"
    );

    // The group is unharmed: same leader, same term on every node, and a write
    // through the node the message reached commits.
    tokio::time::sleep(Duration::from_secs(1)).await;
    for i in 0..3 {
        let s = node(i).system.status();
        assert_eq!(s.term, before.term, "node {} term moved", i + 1);
        assert_eq!(s.leader, before.leader, "node {} leader moved", i + 1);
    }
    let (_client, _a) = signed_up(&c, reached, "bob-after-a-misaddressed-heartbeat").await;
}

/// Heartbeats travel batched per peer (`internal/raft-batch`): the system
/// group keeps its leader and term over several election timeouts on them
/// alone, every node receives batches, and writes commit. (A peer that
/// refuses batches, answered item by item: `calimero-log`'s
/// `batched_heartbeats_keep_every_leader_and_fall_back_when_a_peer_refuses_them`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn heartbeats_travel_batched_and_the_cluster_keeps_its_leader() {
    let c = Cluster::start(3).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let before = node(0).system.status();
    tokio::time::sleep(Duration::from_secs(3)).await;
    for i in 0..3 {
        let s = node(i).system.status();
        assert_eq!(
            (s.term, s.leader),
            (before.term, before.leader),
            "node {} moved",
            i + 1
        );
    }
    let leader = (0..3)
        .find(|i| node(*i).system.status().is_leader)
        .expect("a system leader");
    let follower = (0..3).find(|i| *i != leader).unwrap();
    let ops = c.client(follower);
    ops.use_api_key("ops-secret").await;
    let metrics = ops.ops().metrics().await.unwrap();
    let batches: u64 = metrics
        .lines()
        .find(|l| {
            l.starts_with("http_request_duration_seconds_count")
                && l.contains("path=\"/internal/raft-batch\"")
        })
        .and_then(|l| l.rsplit(' ').next()?.parse().ok())
        .unwrap_or(0);
    assert!(
        batches > 0,
        "no heartbeat batch reached node {}",
        follower + 1
    );
    let (_client, _a) = signed_up(&c, 1, "alice-on-batched-heartbeats").await;
}

/// eu-shared-2 (and `bababa`) never kept a system leader: a TDX node attests a
/// peer in about a second (Intel's collateral is fetched each time), and
/// openraft gives an append one heartbeat (200 ms there). Each RPC began the
/// attestation, was dropped at its deadline, and the next began it again, so
/// the channel to the peer never opened and the peer never learned who called.
/// Attestation here takes ten heartbeats; the cluster still forms and writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn peers_that_attest_slower_than_a_heartbeat_still_form_a_cluster() {
    let c = tokio::time::timeout(
        Duration::from_secs(60),
        Cluster::start_with(3, |config| {
            calimero_node::testing::slow_attestation(&config.public_url, Duration::from_secs(1));
        }),
    )
    .await
    .expect("the cluster formed");
    let (_alice, _auth) = tokio::time::timeout(Duration::from_secs(30), signed_up(&c, 1, "alice"))
        .await
        .expect("a system write committed");
}

/// A transport for a store opened while its node is stopped: no group runs.
struct NoPeers;

impl calimero_log::Transport for NoPeers {
    fn send(
        &self,
        _target: calimero_log::NodeId,
        _addr: String,
        _group: calimero_log::GroupId,
        _request: calimero_log::RpcRequest,
    ) -> calimero_log::BoxFuture<Result<calimero_log::RpcResponse, String>> {
        Box::pin(async { Err("the node is stopped".to_owned()) })
    }
}

/// Change stopped node `i`'s rows of `group` as no log entry does.
///
/// `StateTx::commit` is for a group that is not running: written under a running group, the next
/// entry it applied would store its digest again without the change, and a restart would trust that.
pub(super) async fn write_outside_the_log(
    c: &Cluster,
    i: usize,
    group: calimero_log::GroupId,
    change: impl FnOnce(&mut calimero_log::StateTx<'_>),
) {
    let dir = c._dirs[i].path();
    let key = calimero_node::cluster_key::load(dir, &[42; 32])
        .unwrap()
        .unwrap_or([42; 32]);
    // The stopped node's tasks may hold its store for a moment.
    let mut engine = None;
    for _ in 0..50 {
        if let Ok(e) = calimero_log::Engine::open(
            i as u64 + 1,
            dir,
            &key,
            std::sync::Arc::new(NoPeers),
            calimero_log::Config::default(),
        ) {
            engine = Some(e);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let engine = engine.expect("the stopped follower's store opens");
    let state = engine.group_state(group);
    let mut tx = calimero_log::StateTx::new(&state);
    change(&mut tx);
    tx.commit().unwrap();
    let watch = engine.store_watch();
    drop(state);
    drop(engine);
    for _ in 0..100 {
        if !watch.is_open() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The leader of an app's group compares its replicas' state digests, and a
/// replica whose state differs from the leader's at the same index (here a row
/// that appeared on its disk outside the log, found when it restarts) is
/// reported: an error log and `calimero_group_diverged` for that group and
/// peer. Replicas that hold the same state are never reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_whose_state_differs_from_its_leaders_is_reported() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it corrupts a follower it picks among the first
    // three nodes.
    let mut c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _ctx) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    for i in 0..20 {
        set_through(&alice, &app, &format!("k{i}"), "v")
            .await
            .unwrap();
    }
    let leader = c.app_leader(&app).expect("the app has a leader");
    let group = c.nodes[leader].as_ref().unwrap().node.hosted(&app).unwrap();
    let id = group.id();
    let follower = (0..3).find(|i| *i != leader).unwrap();
    let peer = follower as u64 + 1;

    // Every replica agrees, once each has applied what the leader has.
    let compare = |c: &Cluster| {
        let node = std::sync::Arc::clone(&c.nodes[leader].as_ref().unwrap().node);
        async move { node.compare_digests().await }
    };
    let mut agreed = Vec::new();
    for _ in 0..100 {
        let found: Vec<_> = compare(&c)
            .await
            .into_iter()
            .filter(|x| x.group == id)
            .collect();
        assert!(
            found
                .iter()
                .all(|x| !matches!(x.outcome, calimero_log::Comparison::Differ { .. })),
            "replicas that hold the same state differ: {found:?}"
        );
        agreed = found
            .iter()
            .filter(|x| matches!(x.outcome, calimero_log::Comparison::Agree { .. }))
            .map(|x| x.peer)
            .collect();
        if agreed.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(agreed.len(), 2, "both followers were compared");

    // A row appears on the follower's disk, outside the log, while it is stopped.
    c.stop(follower).await;
    write_outside_the_log(&c, follower, id, |tx| {
        tx.put(b"\xffnot-from-the-log".to_vec(), b"x".to_vec());
    })
    .await;
    // An entry the follower applies after it restarts keeps the row counted.
    set_through(&alice, &app, "while-stopped", "v")
        .await
        .unwrap();
    c.start_again(follower).await;

    let mut differ = None;
    for _ in 0..100 {
        differ = compare(&c).await.into_iter().find(|x| {
            x.group == id
                && x.peer == peer
                && matches!(x.outcome, calimero_log::Comparison::Differ { .. })
        });
        if differ.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        differ.is_some(),
        "the leader never noticed node {peer}'s state"
    );
    let mut metrics = String::new();
    calimero_node::metrics::render(&mut metrics);
    assert!(
        metrics.contains(&format!(
            "calimero_group_diverged{{group=\"{id}\",peer=\"{peer}\"}}"
        )),
        "{metrics}"
    );
    // The follower that holds the leader's state is not reported.
    let other = (0..3u64)
        .find(|i| *i as usize != leader && *i as usize != follower)
        .unwrap()
        + 1;
    assert!(!metrics.contains(&format!(
        "calimero_group_diverged{{group=\"{id}\",peer=\"{other}\"}}"
    )));
    // The two that agree do not prove their state while the third has another.
    let node = &c.nodes[leader].as_ref().unwrap().node;
    let outcome = node.prove_groups(&[(id, None)]).await.remove(&id);
    let Some(Outcome::Differ { digests, .. }) = outcome else {
        panic!("{outcome:?}");
    };
    let agree = digests.iter().filter(|(n, _)| **n != peer);
    assert!(agree.clone().count() > 0);
    assert!(agree.clone().all(|(_, d)| *d != digests[&peer]));
    // A peer that is not a member of the group is told nothing of it.
    for after in [BTreeMap::new(), [(id, 0)].into()] {
        let ask = DigestsAsk {
            groups: vec![id],
            after,
            ..DigestsAsk::default()
        };
        assert!(node.digests_for(99, &ask).await.groups.is_empty());
        assert!(!node.digests_for(peer, &ask).await.groups.is_empty());
    }
}
