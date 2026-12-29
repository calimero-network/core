//! A system write the API can already tell `apply` would refuse is answered
//! without proposing it, so it costs no entry in the system log; a write to an
//! instance or organization the caller cannot see answers as one that does not
//! exist, as reads do; and an unknown instance id is answered without waiting.
//! [Judged before it is proposed](https://calimero-network.github.io/core/protocol/system-group/#judged-before-it-is-proposed).

use std::time::{Duration, Instant};

use calimero_client::types::{AppCreateRequest, TeamJoin};
use calimero_client::{Client, Error};
use serde_json::{json, Value};

use crate::harness;

use harness::poll::{eventually as poll_eventually, EVENTUALLY};
use harness::{home_org, kv_wasm, signed_up, typed, wire, Cluster};

/// The highest index each log of the system family holds on any node: root's, the session
/// groups' (summed per node), and organization `org`'s tenant group's, where its commands apply
/// since the control plane was sharded. A refused write proposed to any of them shows here.
fn last_log(c: &Cluster, org: &str) -> [u64; 3] {
    let most = |f: &dyn Fn(&calimero_node::Node) -> u64| {
        c.nodes
            .iter()
            .flatten()
            .map(|r| f(&r.node))
            .max()
            .unwrap_or(0)
    };
    [
        most(&|n| n.system.status().last_log.unwrap_or(0)),
        most(&|n| n.session_log_entries()),
        most(&|n| n.tenant_last_log(org).unwrap_or(0)),
    ]
}

/// [`last_log`] once nothing has been appended for half a second.
async fn settled(c: &Cluster, org: &str) -> [u64; 3] {
    let mut last = last_log(c, org);
    let mut since = Instant::now();
    while since.elapsed() < Duration::from_millis(500) {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = last_log(c, org);
        if now != last {
            (last, since) = (now, Instant::now());
        }
    }
    last
}

/// An instance of `kv` in `org`, made by `owner`.
async fn instance(owner: &Client, org: &str) -> String {
    let bundle = owner
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    owner
        .apps()
        .create(AppCreateRequest {
            name: Some("kv".to_owned()),
            bundle: Some(bundle),
            org: Some(org.to_owned()),
            ..typed(json!({}))
        })
        .await
        .unwrap()
        .app_id
}

/// What an answer says: its status, code and message, or `ok`.
fn said<T>(answer: Result<T, Error>) -> String {
    match answer {
        Ok(_) => "ok".to_owned(),
        Err(Error::Api {
            status,
            code,
            message,
            ..
        }) => format!("{status} {code}: {message}"),
        Err(e) => format!("{e}"),
    }
}

/// An account with no role anywhere is refused every system write it tries on
/// another account's organization and instance, and none of them is proposed:
/// no log of the system family grows, root's, the session groups' or the
/// organization's tenant group's (where its metadata, member and team commands apply).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_system_write_costs_no_log_entry() {
    let c = Cluster::start(3).await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let org = home_org(&alice).await;
    let team = wire(
        alice
            .orgs()
            .team_create(&org, "eng", TeamJoin::Invite, None)
            .await
            .unwrap(),
    )["teamId"]
        .as_str()
        .unwrap()
        .to_owned();
    let alice_id = wire(alice.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let app = instance(&alice, &org).await;

    let before = settled(&c, &org).await;
    assert!(
        before[2] > 0,
        "organization {org} has a tenant group whose log this test watches"
    );
    let mut answers: Vec<(&str, String)> = vec![
        (
            "org metadata",
            said(bob.orgs().metadata(&org, json!({ "x": 1 })).await),
        ),
        (
            "missing org metadata",
            said(bob.orgs().metadata("no-such-org", json!({ "x": 1 })).await),
        ),
        (
            "member metadata",
            said(
                bob.orgs()
                    .member_metadata(&org, &alice_id, json!({ "x": 1 }))
                    .await,
            ),
        ),
        (
            "team create",
            said(
                bob.orgs()
                    .team_create(&org, "t", TeamJoin::Invite, None)
                    .await,
            ),
        ),
        (
            "missing org team create",
            said(
                bob.orgs()
                    .team_create("no-such-org", "t", TeamJoin::Invite, None)
                    .await,
            ),
        ),
        (
            "team update",
            said(
                bob.orgs()
                    .team_update(&org, &team, Some("x"), None, None, None)
                    .await,
            ),
        ),
        (
            "empty team update",
            said(
                bob.orgs()
                    .team_update(&org, &team, None, None, None, None)
                    .await,
            ),
        ),
        (
            "app metadata",
            said(bob.apps().metadata(&app, json!({ "x": 1 })).await),
        ),
        (
            "app access",
            said(bob.apps().access(&app, Vec::new()).await),
        ),
        ("app delete", said(bob.apps().delete(&app).await)),
        (
            "invite redeem",
            said(bob.orgs().invite_redeem("not-a-token").await),
        ),
    ];
    // An empty update a member who sees the team sends changes nothing, and
    // is not proposed either.
    answers.push((
        "owner's empty team update",
        said(
            alice
                .orgs()
                .team_update(&org, &team, None, None, None, None)
                .await,
        ),
    ));
    for (what, answer) in &answers {
        let owner_noop = *what == "owner's empty team update";
        assert_eq!(answer == "ok", owner_noop, "{what}: {answer}");
    }
    assert_eq!(
        settled(&c, &org).await,
        before,
        "refused or empty writes reached a log of the system family ([root, sessions, tenant]): {answers:#?}"
    );
}

/// On every write route of an instance, an account that does not reach it gets
/// the very answer an id that does not exist gets.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_unseen_instance_answers_as_a_missing_one() {
    let c = Cluster::start(3).await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bpk) = signed_up(&c, 1, "bob").await;
    let org = home_org(&alice).await;
    let bobs = home_org(&bob).await;
    let app = instance(&alice, &org).await;
    let missing = "no-such-app";

    let mut differ = Vec::new();
    for (what, seen, unknown) in [
        (
            "metadata",
            said(bob.apps().metadata(&app, json!({})).await),
            said(bob.apps().metadata(missing, json!({})).await),
        ),
        (
            "access",
            said(bob.apps().access(&app, Vec::new()).await),
            said(bob.apps().access(missing, Vec::new()).await),
        ),
        (
            "delete",
            said(bob.apps().delete(&app).await),
            said(bob.apps().delete(missing).await),
        ),
        (
            "transfer",
            said(
                bob.apps()
                    .transfer(&app, "alice", None, Some(&mut bpk))
                    .await,
            ),
            said(
                bob.apps()
                    .transfer(missing, "alice", None, Some(&mut bpk))
                    .await,
            ),
        ),
        (
            "move",
            said(bob.apps().app_move(&app, &bobs, None, Some(&mut bpk)).await),
            said(
                bob.apps()
                    .app_move(missing, &bobs, None, Some(&mut bpk))
                    .await,
            ),
        ),
        (
            "delegations",
            said(bob.apps().delegations(&app, None, None).await),
            said(bob.apps().delegations(missing, None, None).await),
        ),
        (
            "unlink",
            said(bob.apps().unlink(&app, "ref", Some(&mut bpk)).await),
            said(bob.apps().unlink(missing, "ref", Some(&mut bpk)).await),
        ),
        (
            "secrets",
            said(bob.apps().secrets(&app).await),
            said(bob.apps().secrets(missing).await),
        ),
        (
            "upgrade",
            said(
                bob.apps()
                    .upgrade(&app, typed(json!({ "version": "9.9.9" })), Some(&mut bpk))
                    .await,
            ),
            said(
                bob.apps()
                    .upgrade(
                        missing,
                        typed(json!({ "version": "9.9.9" })),
                        Some(&mut bpk),
                    )
                    .await,
            ),
        ),
    ] {
        assert!(unknown.starts_with("404 "), "{what}: {unknown}");
        if seen != unknown {
            differ.push(json!({ "route": what, "unseen": seen, "missing": unknown }));
        }
    }
    assert!(differ.is_empty(), "{:#}", Value::from(differ));
}

/// An id no instance has is answered at once on a node that caught up with the
/// system leader, not after the wait for an instance made through another node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_unknown_instance_id_is_answered_without_waiting() {
    let c = Cluster::start(3).await;
    let (alice, _apk) = signed_up(&c, 1, "alice").await;
    let started = Instant::now();
    let answer = said(alice.apps().get("no-such-app").await);
    let took = started.elapsed();
    assert!(answer.starts_with("404 "), "{answer}");
    assert!(took < Duration::from_secs(1), "a missing id took {took:?}");
}

/// Below the release that names replica moves; the cluster version of a rollout's start.
const BEFORE: &str = "1.0.0";

/// Whether every node's copy of root has this build's cluster version.
fn raised(c: &Cluster) -> bool {
    let supported = calimero_node::system::cluster_version::supported();
    c.nodes
        .iter()
        .flatten()
        .all(|r| (r.node).sys(|s| s.cluster_version.as_deref() == Some(supported)))
}

/// Every node supports this build's version from here on, and root has logged it.
async fn raise(c: &Cluster) {
    for url in &c.urls {
        calimero_node::testing::advertise_cluster_version(url, None);
    }
    poll_eventually(EVENTUALLY, "root logs the cluster version", || async {
        if raised(c) {
            return Ok(());
        }
        for r in c.nodes.iter().flatten() {
            let _pass = r.node.raise_cluster_version_once().await;
        }
        Err("not raised on every node")
    })
    .await;
}

/// A node that has not applied the cluster version it helped log answers `503`, not that the
/// cluster is too old.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_the_cluster_version_does_not_call_the_cluster_too_old() {
    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    let feature = calimero_node::system::cluster_version::Feature::CarriedStandings;
    let node = &c.nodes[2].as_ref().unwrap().node;
    let below = node.require_features(&[feature]).await.unwrap_err();
    assert_eq!(below.status, 409, "{below:?}");
    let root = calimero_node::system::shard::SYSTEM_GROUP;
    calimero_log::testing::hold_apply(&node.config.data_dir, root);
    for url in &c.urls {
        calimero_node::testing::advertise_cluster_version(url, None);
    }
    let behind = node.require_features(&[feature]).await.unwrap_err();
    calimero_log::testing::release_apply(&node.config.data_dir, root);
    assert_eq!(behind.status, 503, "{behind:?}");
    raise(&c).await;
    node.require_features(&[feature]).await.unwrap();
}

/// The logged cluster version counts, not what a node supports now: a node that has not applied it
/// answers `503`, and once it has it takes the feature.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_the_logged_cluster_version_answers_503_whatever_a_node_supports() {
    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    let feature = calimero_node::system::cluster_version::Feature::CarriedStandings;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let behind = (1..3)
        .find(|i| !node(*i).system.status().is_leader)
        .unwrap();
    let dir = &node(behind).config.data_dir;
    let root = calimero_node::system::shard::SYSTEM_GROUP;
    calimero_log::testing::hold_apply(dir, root);
    for url in &c.urls {
        calimero_node::testing::advertise_cluster_version(url, None);
    }
    node(0).require_features(&[feature]).await.unwrap();
    calimero_node::testing::advertise_cluster_version(&c.urls[0], Some(BEFORE));
    let refused = node(behind).require_features(&[feature]).await.unwrap_err();
    calimero_log::testing::release_apply(dir, root);
    assert_eq!(refused.status, 503, "{refused:?}");
    node(behind).require_features(&[feature]).await.unwrap();
}

/// A replica move whose leader cannot learn whether the cluster takes its steps is answered `503`,
/// and moves nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_move_waits_for_the_cluster_version_it_needs() {
    let c = Cluster::start_with(4, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = instance(&alice, &home_org(&alice).await).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let held = node(0).sys(|s| s.apps.records[&app].replicas.clone());
    let new = (1..5).find(|n| !held.contains(n)).unwrap();
    let to = typed(json!([held[0], held[1], new]));
    let at = (0..4)
        .find(|i| held.contains(&(*i as u64 + 1)) && !node(*i).system.status().is_leader)
        .unwrap();
    poll_eventually(EVENTUALLY, "it leads the app", || async {
        let leader = c.app_leader(&app).ok_or("no leader")?;
        if leader != at {
            let group = node(leader).hosted(&app).unwrap();
            let _handed = group.hand_lead_to(at as u64 + 1).await;
            return Err("another leads");
        }
        Ok(())
    })
    .await;
    let ops = c.client(at);
    ops.use_api_key("ops-secret").await;
    let dir = &node(at).config.data_dir;
    let root = calimero_node::system::shard::SYSTEM_GROUP;
    calimero_log::testing::hold_apply(dir, root);
    for url in &c.urls {
        calimero_node::testing::advertise_cluster_version(url, None);
    }
    let moved = ops
        .ops()
        .set_replicas(&app, to, Some(&harness::operator_sign))
        .await;
    calimero_log::testing::release_apply(dir, root);
    let answered = said(moved);
    assert!(answered.starts_with("503 "), "{answered}");
    assert!(node(at).sys_fresh().await);
    let record = node(at).sys(|s| s.apps.records[&app].clone());
    assert_eq!((record.replicas, record.moving), (held, None));
}

/// A write to an organization made a moment ago, on a node that cannot learn of it, is answered
/// `503`, not that there is no such organization.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_to_an_organization_a_node_cannot_look_up_is_not_refused() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let behind = (1..3)
        .find(|i| !node(*i).system.status().is_leader)
        .unwrap();
    let dir = &node(behind).config.data_dir;
    let root = calimero_node::system::shard::SYSTEM_GROUP;
    let redeem = |org: &str| calimero_node::system::SystemCmd::RedeemInvite {
        invite_key: "ab".repeat(32),
        signature: "ab".repeat(64),
        account: "acc_nobody".into(),
        now: 1,
        org: Some(org.to_owned()),
        redeemer: None,
    };
    let unknown = node(behind)
        .sys_write(&redeem("org_none"))
        .await
        .unwrap_err();
    assert_eq!(unknown.status, 404, "{unknown:?}");
    calimero_log::testing::hold_apply(dir, root);
    let made = alice
        .orgs()
        .create("Docs", None, None)
        .await
        .map(wire)
        .unwrap();
    let org = made["orgId"].as_str().unwrap();
    let unseen = node(behind).sys_write(&redeem(org)).await.unwrap_err();
    calimero_log::testing::release_apply(dir, root);
    assert_eq!(unseen.status, 503, "{unseen:?}");
}

/// An organization's group is sent the cluster version once it is behind root's, not before
/// every write: each write to a level group is one entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_to_an_organization_at_the_cluster_version_is_one_entry() {
    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    let team = |name: &'static str| {
        let orgs = alice.orgs();
        let org = &org;
        async move { orgs.team_create(org, name, TeamJoin::Invite, None).await }
    };
    let _below = team("below").await.unwrap();
    raise(&c).await;
    let _first = team("first").await.unwrap();
    let mut entries = settled(&c, &org).await[2];
    for name in ["second", "third"] {
        let _made = team(name).await.unwrap();
        let now = settled(&c, &org).await[2];
        assert_eq!(now - entries, 1, "{name}");
        entries = now;
    }
}

/// A write whose group cannot take the raised cluster version is answered `503` and not made,
/// neither then nor once the group can commit again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_is_not_made_where_the_cluster_version_does_not_reach_the_group() {
    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    let _made = alice
        .orgs()
        .team_create(&org, "before", TeamJoin::Invite, None)
        .await
        .unwrap();
    let _level = settled(&c, &org).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let group = node(0).sys(|s| s.tenant_groups[&org]);
    let leads = |i: &usize| node(*i).tenant_status(&org).is_some_and(|s| s.is_leader);
    let leader = (0..3).find(leads).expect("the group has a leader");
    let hold = |hold: bool| {
        for i in (0..3).filter(|i| *i != leader) {
            calimero_node::testing::hold_raft(&c.urls[i], group, hold);
        }
    };
    hold(true);
    raise(&c).await;
    let late = said(
        alice
            .orgs()
            .team_create(&org, "late", TeamJoin::Invite, None)
            .await,
    );
    assert!(late.starts_with("503 "), "{late}");
    hold(false);
    let _made = alice
        .orgs()
        .team_create(&org, "after", TeamJoin::Invite, None)
        .await
        .unwrap();
    let _level = settled(&c, &org).await;
    let teams = wire(alice.orgs().get(&org, None, None).await.unwrap())["teams"].to_string();
    assert!(teams.contains("\"after\""), "{teams}");
    assert!(!teams.contains("\"late\""), "{teams}");
}
