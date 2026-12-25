//! Restoring an app from its sealed backup (`POST /ops/apps/{app}/restore`,
//! `meroctl ops restore`): the operator's signed decision, run on the node
//! that holds the backup. The app moves to a new group seeded from the
//! backup, every replica holds the restored state, and writes go on; what the
//! app wrote after the backup is gone. A backup that another cluster wrote,
//! that belongs to another app, that a newer release wrote or that is in a
//! format this release does not read is refused before anything changes.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

#![allow(
    clippy::result_large_err,
    reason = "the helpers pass on calimero_client::Error as the client returns it"
)]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Request};
use calimero_control_plane::system::shard::{SYSTEM_GROUP, TENANT_GROUP_BASE};
use calimero_control_plane::system::SystemCmd;
use calimero_node::testing;
use serde_json::{json, Value};

use crate::harness;

use harness::poll::EVENTUALLY;
use harness::{kv_wasm, signed_up, typed, wire, Cluster};
use reqwest::Method;

async fn deploy(cl: &Client, name: &str) -> String {
    let bundle = cl
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = cl
        .apps()
        .create(typed(json!({ "name": name, "bundle": bundle })))
        .await
        .map(wire)
        .unwrap();
    created["appId"].as_str().unwrap().to_owned()
}

async fn set(cl: &Client, app: &str, key: &str, value: &str) -> u64 {
    cl.apps()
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

/// `key` in `app` as node `i`'s own replica holds it, once it applied `min_index`.
async fn on_replica(
    c: &Cluster,
    i: usize,
    session: &Client,
    app: &str,
    key: &str,
    min_index: u64,
) -> Value {
    let cl = c.client(i);
    cl.use_session(session.session().await.unwrap()).await;
    cl.apps()
        .view(
            app,
            "get",
            Some(json!({ "key": key })),
            Some(ViewsRequestConsistency::Stale),
            Some(min_index),
        )
        .await
        .unwrap()
        .result
}

/// A client of node `i` holding the operator's token.
async fn ops_at(c: &Cluster, i: usize) -> Client {
    let cl = c.client(i);
    cl.use_api_key("ops-secret").await;
    cl
}

/// Waits until node `i` of `c` has applied `FinishRestore` for `app`: the
/// restore commits it on the system log, which a follower applies on its own time.
async fn restore_finished_on(c: &Cluster, i: usize, app: &str, group: u64) {
    let node = &c.nodes[i].as_ref().unwrap().node;
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        &format!("node {i} applied the end of {app}'s restore"),
        || {
            node.sys(|s| {
                s.apps.records[app].restore.is_none() && s.apps.records[app].group == group
            })
        },
    )
    .await;
}

/// The node of `c` leading `app`, once one does.
async fn leader_of(c: &Cluster, app: &str) -> usize {
    crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        &format!("{app} has a leader"),
        || c.app_leader(app),
    )
    .await
}

/// Back `app` up on its leader; answers that node and the backup's file name.
/// The leader backs up every app it leads, so a backup of `app` may be there
/// already from backing up another app it leads, and this call writes none.
async fn back_up(c: &Cluster, app: &str) -> (usize, String) {
    let at = leader_of(c, app).await;
    let node = &c.nodes[at].as_ref().unwrap().node;
    let _written = node.backup().await.unwrap();
    let mut names: Vec<String> = std::fs::read_dir(backup_dir(c, at).join(app))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".snap"))
        .collect();
    names.sort();
    (at, names.pop().expect("a backup of the app on its leader"))
}

fn backup_dir(c: &Cluster, i: usize) -> PathBuf {
    c.nodes[i]
        .as_ref()
        .unwrap()
        .node
        .config
        .backup_dir
        .clone()
        .unwrap()
}

async fn restore(
    c: &Cluster,
    at: usize,
    app: &str,
    body: Value,
) -> Result<Value, calimero_client::Error> {
    ops_at(c, at)
        .await
        .transport()
        .approved(
            Request::new(Method::POST, format!("ops/apps/{app}/restore")).json(body),
            None,
            Some(&harness::operator_sign),
        )
        .await
}

/// Back up, keep writing, restore: every replica holds the backup's state,
/// not what came after it, in a new group, and the app takes writes again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_is_restored_from_its_backup_on_every_replica_and_takes_writes() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let _i = set(&alice, &kv, "a", "1").await;
    let _i = set(&alice, &kv, "b", "2").await;
    let (at, name) = back_up(&c, &kv).await;
    let before = c.nodes[at].as_ref().unwrap().node.hosted(&kv).unwrap().id();
    // After the backup: lost by the restore.
    let _i = set(&alice, &kv, "a", "changed").await;
    let _i = set(&alice, &kv, "c", "3").await;

    // An operator decision: the ops token alone is not enough.
    let e = ops_at(&c, at)
        .await
        .ops()
        .restore(&kv, None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    let details = e.details().unwrap();
    assert_eq!(details["method"], "__restore_app");
    // `args` is the exact JSON text the operator signs.
    let args: Value = serde_json::from_str(details["args"].as_str().unwrap()).unwrap();
    assert_eq!(args["backup"], json!(name));

    let out = restore(&c, at, &kv, json!({ "backup": name }))
        .await
        .unwrap();
    assert_eq!(out["backup"]["name"], json!(name));
    assert_eq!(out["backup"]["format"], 1);
    assert_eq!(out["backup"]["merod"], calimero_node::RELEASE_VERSION);
    let group = out["group"].as_u64().unwrap();
    assert!(group > before, "a new group: {out}");
    assert_eq!(
        out["status"]["voters"].as_array().unwrap().len(),
        3,
        "{out}"
    );

    // The app takes writes again, and every replica holds the restored state.
    let index = set(&alice, &kv, "d", "4").await;
    for i in 0..3 {
        restore_finished_on(&c, i, &kv, group).await;
        assert_eq!(
            on_replica(&c, i, &alice, &kv, "a", index).await,
            json!("1"),
            "node {i}"
        );
        assert_eq!(
            on_replica(&c, i, &alice, &kv, "b", index).await,
            json!("2"),
            "node {i}"
        );
        assert_eq!(
            on_replica(&c, i, &alice, &kv, "c", index).await,
            Value::Null,
            "node {i}"
        );
        assert_eq!(
            on_replica(&c, i, &alice, &kv, "d", index).await,
            json!("4"),
            "node {i}"
        );
    }
    // The old group is gone from every node.
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the old group is gone from every node",
        || {
            c.nodes
                .iter()
                .flatten()
                .all(|r| r.node.hosted(&kv).is_some_and(|g| g.id() == group))
        },
    )
    .await;
    for r in c.nodes.iter().flatten() {
        assert_eq!(r.node.hosted(&kv).unwrap().id(), group);
    }
    // Each restore is a decision of its own, signed anew: the same backup
    // restores again, and drops what came after it again.
    let _i = set(&alice, &kv, "a", "again").await;
    let again = restore(&c, at, &kv, json!({ "backup": name }))
        .await
        .unwrap();
    assert!(again["group"].as_u64().unwrap() > group, "{again}");
    let v = alice
        .apps()
        .view(
            &kv,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result;
    assert_eq!(v, json!("1"));
}

/// Until a restore is done its app is not backed up, and a backup of the group it fills is no
/// source: a restore without a name takes the app's newest backup, however many stopped before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_is_never_filled_from_the_group_it_fills() {
    use crate::common::egress::{file_bytes, open};
    use calimero_node::node::PeerBlobs;
    let w = open(false).await;
    let node = |i: usize| &w.c.nodes[i].as_ref().unwrap().node;
    let at = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the app has a leader",
        || w.c.app_leader(&w.app),
    )
    .await;
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let restore = |body: Value| {
        let request = Request::new(Method::POST, format!("ops/apps/{}/restore", w.app)).json(body);
        async {
            let ops = ops.transport();
            ops.approved(request, None, Some(&crate::common::operator_sign))
                .await
        }
    };
    let dir = node(at).config.backup_dir.clone().unwrap();
    let key = *node(at).cluster_key();
    let mut backups = Vec::new();
    for _ in 0..2 {
        let _put = (w.alice)
            .call_with_body(&w.app, "putBody", &json!({}), None, file_bytes())
            .await
            .unwrap();
        let _report = node(at).backup_everything().await.unwrap();
        let found = calimero_node::backup::find_newest(&dir, &key, &w.app, |_, _| true);
        backups.push(found.unwrap());
        next_second().await;
    }
    let (older, newest) = (&backups[0], &backups[1]);
    assert!(older.index < newest.index, "{backups:?}");
    let others: Vec<usize> = (0..3).filter(|i| *i != at).collect();
    let accept = |accept: bool| {
        for i in &others {
            node(*i).set_peer_blobs(if accept {
                PeerBlobs::Accept
            } else {
                PeerBlobs::Refuse
            });
        }
    };
    accept(false);
    let filling = || node(at).sys(|s| s.apps.records[&w.app].group);
    for body in [json!({ "backup": older.name }), json!({})] {
        let e = restore(body).await.unwrap_err();
        assert!(e.is_unavailable(), "{e}");
        let report = node(at).backup_everything().await.unwrap();
        assert!(report.skipped.contains(&w.app), "{report:?}");
        let of_it = calimero_node::backup::find_newest(&dir, &key, &w.app, |g, _| g == filling());
        assert_eq!(of_it.unwrap_err().code(), "BACKUP_NOT_FOUND");
    }

    // One that is there all the same is no source, by its name or as the newest.
    let mut rows = Vec::new();
    let row = |k: &[u8], v: &[u8]| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(())
    };
    calimero_log::read_snapshot_file(&key, newest.group, &newest.snapshot_id, &newest.path, row)
        .unwrap();
    let plant = |group: u64| {
        let snap = dir.join("source.snap");
        calimero_log::write_snapshot_file(&key, group, "9-1-a", &snap, &rows).unwrap();
        let manifest = calimero_node::backup::Manifest {
            group,
            index: 9,
            snapshot_id: "9-1-a".to_owned(),
            written_at: calimero_node::types::now_secs(),
            ..newest.manifest.clone().unwrap()
        };
        assert!(calimero_node::backup::write(&dir, &key, &snap, &manifest).unwrap());
        let of_group = |g, _: &str| g == group;
        let found = calimero_node::backup::find_newest(&dir, &key, &w.app, of_group);
        found.unwrap().name
    };
    let e = restore(json!({ "backup": plant(filling()) }))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_BACKUP"), "{e}");
    accept(true);
    let out = restore(json!({})).await.unwrap();
    assert_eq!(out["backup"]["name"], json!(newest.name), "{out}");

    // What a restore is filled from stays its source where a founding gave its group's number out
    // again.
    let again = filling() + 1;
    let source = plant(again);
    accept(false);
    let e = restore(json!({ "backup": source })).await.unwrap_err();
    assert!(e.is_unavailable(), "{e}");
    assert_eq!(filling(), again);
    accept(true);
    let out = restore(json!({})).await.unwrap();
    assert_eq!(out["backup"]["name"], json!(source), "{out}");
}

/// A backup pass makes no snapshot of a group a restore still fills: one it waited for could
/// be there only once the restore is done, and hold the state of before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_makes_no_snapshot_of_a_group_a_restore_fills() {
    use crate::common::egress::open;
    use crate::harness::poll;
    use calimero_log::testing::{build_waiting, hold_build, release_build, BuildPoint};
    use calimero_node::testing::hold_raft;
    let w = open(false).await;
    let leader = || w.c.app_leader(&w.app);
    let at = poll::found(poll::EVENTUALLY, "the app has a leader", leader).await;
    let node = &w.c.nodes[at].as_ref().unwrap().node;
    let _report = node.backup().await.unwrap();
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;

    // The new replicas get nothing, so the restore stays under way with entries past its snapshot.
    let group = node.sys(|s| s.apps.records[&w.app].group) + 1;
    let hold = |on| {
        for url in w.c.urls.iter().filter(|u| **u != w.c.urls[at]) {
            hold_raft(url, group, on);
        }
    };
    hold(true);
    let request = Request::new(Method::POST, format!("ops/apps/{}/restore", w.app)).json(json!({}));
    let transport = ops.transport();
    let restore = transport.approved(request, None, Some(&crate::common::operator_sign));
    let backup = async {
        poll::until(poll::EVENTUALLY, "the restore adds a replica", || {
            let filled = node.hosted(&w.app).filter(|g| g.id() == group);
            filled.is_some_and(|g| !g.status().learners.is_empty())
        })
        .await;
        let data = &node.config.data_dir;
        hold_build(data, group, BuildPoint::Record);
        let report = node.backup_everything().await.unwrap();
        let built = build_waiting(data, group);
        release_build(data, group);
        hold(false);
        assert!(report.skipped.contains(&w.app), "{report:?}");
        assert!(!built, "the pass made a snapshot of the group");
    };
    let (restored, ()) = tokio::join!(restore, backup);
    assert_eq!(restored.unwrap()["group"], json!(group));
}

/// A restore brings a file's bytes back, not only its record: the restored app streams the body
/// that was sent before the backup, on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restored_app_streams_the_bytes_of_its_files() {
    use crate::common::egress::{file_bytes, open, stream};
    let w = open(false).await;
    let at = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the app has a leader",
        || w.c.app_leader(&w.app),
    )
    .await;
    let node = &w.c.nodes[at].as_ref().unwrap().node;
    let _written = node.backup().await.unwrap();
    let dir = node.config.backup_dir.clone().unwrap().join(&w.app);
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".snap"))
        .collect();
    names.sort();
    let name = names.pop().expect("a backup of the app");
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let out = ops
        .transport()
        .approved(
            Request::new(Method::POST, format!("ops/apps/{}/restore", w.app))
                .json(json!({ "backup": name })),
            None,
            Some(&crate::common::operator_sign),
        )
        .await
        .unwrap();
    let group = out["group"].as_u64().unwrap();
    for r in w.c.nodes.iter().flatten() {
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            "a node applied the end of the restore",
            || {
                r.node.sys(|s| {
                    s.apps.records[&w.app].restore.is_none()
                        && s.apps.records[&w.app].group == group
                })
            },
        )
        .await;
    }
    // The segment sweep keeps what the restored group lists.
    let now = std::time::Instant::now();
    for r in w.c.nodes.iter().flatten() {
        r.node.sweep_segments_at(now);
        r.node
            .sweep_segments_at(now + calimero_node::node::SEGMENT_GRACE + Duration::from_secs(1));
    }
    for i in 0..3 {
        let on_node = w.c.client(i);
        on_node.use_session(w.alice.session().await.unwrap()).await;
        assert_eq!(
            stream(&w, &on_node).await.unwrap(),
            file_bytes(),
            "node {i}"
        );
    }
}

/// A restore sent to a node that holds the app's backup but none of its replicas (it held one
/// before the app moved): the seed fetches the bytes of the backup's files from the replicas
/// before the restore is logged, so it can hand them over, and the restore finishes on every
/// replica with the file streaming again. Before, the old replicas stopped serving those
/// segments once the restore was logged, the seed could not hand them over, and the app
/// answered `409 APP_RESTORING` for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_sent_to_a_node_without_a_replica_finishes() {
    use crate::common::egress::{file_bytes, open_in, stream};
    use crate::common::Cluster;
    let w = open_in(Cluster::start(4).await, false).await;
    let node = |i: usize| &w.c.nodes[i].as_ref().unwrap().node;
    let replicas = node(0).sys(|s| s.apps.records[&w.app].replicas.clone());
    assert_eq!(replicas.len(), 3, "{replicas:?}");
    let out = (0..4)
        .find(|i| !replicas.contains(&node(*i).config.node_id))
        .expect("a node without a replica");
    let at = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the app has a leader",
        || w.c.app_leader(&w.app),
    )
    .await;
    let _written = node(at).backup().await.unwrap();
    // The backup, as the node without a replica would hold it from before the app moved.
    let dir = |i: usize| node(i).config.backup_dir.clone().unwrap().join(&w.app);
    std::fs::create_dir_all(dir(out)).unwrap();
    let mut names = Vec::new();
    for e in std::fs::read_dir(dir(at)).unwrap().filter_map(Result::ok) {
        let name = e.file_name().into_string().unwrap();
        let _bytes = std::fs::copy(e.path(), dir(out).join(&name)).unwrap();
        if name.ends_with(".snap") {
            names.push(name);
        }
    }
    names.sort();
    let name = names.pop().expect("a backup of the app");

    let ops = w.c.client(out);
    ops.use_api_key("ops-secret").await;
    let sent = ops
        .transport()
        .approved(
            Request::new(Method::POST, format!("ops/apps/{}/restore", w.app))
                .json(json!({ "backup": name })),
            None,
            Some(&crate::common::operator_sign),
        )
        .await;
    let done = match sent {
        Ok(done) => done,
        Err(e) => {
            let now = stream(&w, &w.alice).await.map(|b| b.len());
            panic!(
                "the restore through node {out}, which holds no replica, did not finish: {e}; \
                 the app's file now answers {now:?}"
            )
        }
    };
    let group = done["group"].as_u64().unwrap();
    for i in 0..4 {
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            &format!("node {i} applied the end of the restore"),
            || {
                node(i).sys(|s| {
                    s.apps.records[&w.app].restore.is_none()
                        && s.apps.records[&w.app].group == group
                })
            },
        )
        .await;
    }
    for i in 0..4 {
        let on_node = w.c.client(i);
        on_node.use_session(w.alice.session().await.unwrap()).await;
        assert_eq!(
            stream(&w, &on_node).await.unwrap(),
            file_bytes(),
            "node {i}"
        );
    }
}

/// A restore that stops after it was logged (a replica refuses the bytes the seed hands it) leaves
/// the app answering `409 APP_RESTORING` only until the seed takes it up again
/// (`node::restore::RESUME_AFTER`, shortened to a second): once the replica
/// takes bytes again, the restore ends with no new request, and the restored file streams on
/// every node. Before, nothing but a new restore ended it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_that_stopped_part_way_is_ended_by_its_seed() {
    use crate::common::egress::{file_bytes, open_with, stream};
    use calimero_node::node::PeerBlobs;
    let w = open_with(false, |cfg| {
        calimero_node::testing::restore_resume_after(&cfg.data_dir, Duration::from_secs(1));
    })
    .await;
    let node = |i: usize| &w.c.nodes[i].as_ref().unwrap().node;
    let at = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the app has a leader",
        || w.c.app_leader(&w.app),
    )
    .await;
    let _written = node(at).backup().await.unwrap();
    let mut names: Vec<String> =
        std::fs::read_dir(node(at).config.backup_dir.clone().unwrap().join(&w.app))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().into_string().unwrap())
            .filter(|n| n.ends_with(".snap"))
            .collect();
    names.sort();
    let name = names.pop().expect("a backup of the app");
    let others: Vec<usize> = (0..3).filter(|i| *i != at).collect();
    for i in &others {
        node(*i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let e = ops
        .transport()
        .approved(
            Request::new(Method::POST, format!("ops/apps/{}/restore", w.app))
                .json(json!({ "backup": name })),
            None,
            Some(&crate::common::operator_sign),
        )
        .await
        .expect_err("a replica refuses the restored app's bytes");
    assert!(e.is_unavailable(), "{e}");
    let stuck = stream(&w, &w.alice).await.unwrap_err();
    assert_eq!(stuck.code(), Some("APP_RESTORING"), "{stuck}");

    for i in &others {
        node(*i).set_peer_blobs(PeerBlobs::Accept);
    }
    // The seed takes a stopped restore up again after `RESUME_AFTER`, a second here.
    for i in 0..3 {
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            &format!("node {i} applied the end of the restore"),
            || node(i).sys(|s| s.apps.records[&w.app].restore.is_none()),
        )
        .await;
    }
    for i in 0..3 {
        let on_node = w.c.client(i);
        on_node.use_session(w.alice.session().await.unwrap()).await;
        assert_eq!(
            stream(&w, &on_node).await.unwrap(),
            file_bytes(),
            "node {i}"
        );
    }
}

/// What is refused before anything changes: a backup sealed for another
/// app, one a newer release wrote, one in an unknown format, one the node
/// does not hold. A backup from before manifests (format 0) is still read,
/// for the group it was taken from.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_is_restored_only_where_it_belongs() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let other = deploy(&alice, "other").await;
    let _i = set(&alice, &kv, "a", "1").await;
    let _i = set(&alice, &other, "a", "other").await;
    let (at, name) = back_up(&c, &kv).await;
    let dir = backup_dir(&c, at);
    let node = &c.nodes[at].as_ref().unwrap().node;
    let refused = |e: calimero_client::Error, code: &str| {
        assert_eq!(e.code(), Some(code), "{e}");
    };

    // Not here.
    let e = restore(
        &c,
        at,
        &kv,
        json!({ "backup": "00000000000000000001.2.x.snap" }),
    )
    .await
    .unwrap_err();
    refused(e, "BACKUP_NOT_FOUND");
    let e = restore(&c, at, &kv, json!({ "backup": "../other/x.snap" }))
        .await
        .unwrap_err();
    refused(e, "BAD_BACKUP");

    // Another app's backup put under this app's name: its manifest is sealed
    // for the other app.
    let (other_at, other_name) = back_up(&c, &other).await;
    let other_dir = backup_dir(&c, other_at).join(&other);
    for suffix in ["", ".manifest"] {
        let _bytes = std::fs::copy(
            other_dir.join(format!("{other_name}{suffix}")),
            dir.join(&kv).join(format!("{other_name}{suffix}")),
        )
        .unwrap();
    }
    let e = restore(&c, at, &kv, json!({ "backup": other_name }))
        .await
        .unwrap_err();
    refused(e, "BAD_BACKUP");

    // Written by a newer merod, or in a format this one does not read.
    let manifest_path = dir.join(&kv).join(format!("{name}.manifest"));
    let original = std::fs::read(&manifest_path).unwrap();
    let manifest =
        calimero_node::backup::open_manifest(node.cluster_key(), &kv, &name, &original).unwrap();
    assert_eq!(manifest.merod, calimero_node::RELEASE_VERSION);
    assert_ne!(manifest.merod, "0.0.0", "no crate's version");
    let newer = calimero_node::backup::Manifest {
        merod: "99.0.0".into(),
        ..manifest.clone()
    };
    std::fs::write(
        &manifest_path,
        calimero_node::backup::seal_manifest(node.cluster_key(), &name, &newer).unwrap(),
    )
    .unwrap();
    let e = restore(&c, at, &kv, json!({ "backup": name }))
        .await
        .unwrap_err();
    refused(e, "BACKUP_FROM_NEWER_RELEASE");
    let unknown = calimero_node::backup::Manifest {
        format: calimero_node::backup::FORMAT + 1,
        ..manifest.clone()
    };
    std::fs::write(
        &manifest_path,
        calimero_node::backup::seal_manifest(node.cluster_key(), &name, &unknown).unwrap(),
    )
    .unwrap();
    let e = restore(&c, at, &kv, json!({ "backup": name }))
        .await
        .unwrap_err();
    refused(e, "UNKNOWN_BACKUP_FORMAT");
    // Another cluster's key sealed it.
    std::fs::write(
        &manifest_path,
        calimero_node::backup::seal_manifest(&[1; 32], &name, &manifest).unwrap(),
    )
    .unwrap();
    let e = restore(&c, at, &kv, json!({ "backup": name }))
        .await
        .unwrap_err();
    refused(e, "BAD_BACKUP");
    // Nothing changed meanwhile.
    assert!(node.sys(|s| s.apps.records[&kv].restore.is_none()));
    assert_eq!(
        alice
            .apps()
            .view(
                &kv,
                "get",
                Some(json!({ "key": "a" })),
                Some(ViewsRequestConsistency::Strong),
                None
            )
            .await
            .unwrap()
            .result,
        json!("1")
    );

    // A backup from before manifests restores into the group it was taken from.
    std::fs::remove_file(&manifest_path).unwrap();
    let _i = set(&alice, &kv, "a", "later").await;
    let out = restore(&c, at, &kv, json!({ "backup": name }))
        .await
        .unwrap();
    assert_eq!(out["backup"]["format"], 0, "{out}");
    let v = alice
        .apps()
        .view(
            &kv,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result;
    assert_eq!(v, json!("1"));
    // ...and not into another one: the app has moved on to a new group.
    let e = restore(&c, at, &kv, json!({ "backup": name }))
        .await
        .unwrap_err();
    refused(e, "BAD_BACKUP");
    // The other app is untouched.
    let v = alice
        .apps()
        .view(
            &other,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result;
    assert_eq!(v, json!("other"));
}

/// Copy the backup directory `from` into `to`, as a sync to object storage does.
fn collect(from: &std::path::Path, to: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(from) else {
        return;
    };
    std::fs::create_dir_all(to).unwrap();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            collect(&path, &target);
        } else if !target.exists() {
            let _bytes = std::fs::copy(&path, &target).unwrap();
        }
    }
}

/// A new cluster under `name`, its founder founding it again from `store`.
async fn found_again(name: &str, store: &std::path::Path) -> Cluster {
    Cluster::start_with(3, |config| {
        config.cluster = name.to_owned();
        if config.node_id == 1 {
            config.restore_from = Some(store.to_owned());
            config.backup_dir = Some(store.to_owned());
        }
    })
    .await
}

/// After founding again: alice is back through her refresh token, the app
/// waits for its backup, and once restored holds its data and takes writes.
async fn alice_and_her_app_come_back(
    new: &Cluster,
    alice: &Client,
    kv: &str,
    expect: &[(&str, &str)],
) {
    let cl = new.client(0);
    cl.use_session(alice.session().await.unwrap()).await;
    let _fresh = cl.refresh().await.unwrap();
    assert_eq!(cl.auth().me().await.map(wire).unwrap()["name"], "alice");
    let e = cl
        .apps()
        .view(
            kv,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("APP_RESTORING"), "{e}");
    for r in new.nodes.iter().flatten() {
        assert!(
            r.node.hosted(kv).is_none(),
            "an app waiting for its backup is hosted nowhere"
        );
    }

    let out = restore(new, 0, kv, json!({})).await.unwrap();
    assert_eq!(
        out["status"]["voters"].as_array().unwrap().len(),
        3,
        "{out}"
    );
    for (key, value) in expect {
        let v = cl
            .apps()
            .view(
                kv,
                "get",
                Some(json!({ "key": key })),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
            .unwrap()
            .result;
        assert_eq!(v, json!(value), "{key}");
    }
    let index = set(&cl, kv, "after", "1").await;
    for i in 0..3 {
        assert_eq!(
            on_replica(new, i, &cl, kv, "after", index).await,
            json!("1"),
            "node {i}"
        );
    }
}

/// A cluster that must be recreated (a one-way format change, a lost
/// region): its nodes' backups found it again on new nodes under its own
/// cluster key. Accounts, sessions' refresh tokens and the directory come
/// back from the system backup; each app comes back from its own backup. A
/// node whose storage key opens no kept copy of the cluster key (another
/// release, another cluster name) cannot found it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_is_founded_again_from_its_backups() {
    let mut old = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&old, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let _i = set(&alice, &kv, "a", "1").await;
    let _i = set(&alice, &kv, "b", "2").await;
    // Every node backs up what it leads; together, the system group and every app.
    let store = tempfile::tempdir().unwrap();
    for i in 0..3 {
        let _n = old.nodes[i].as_ref().unwrap().node.backup().await.unwrap();
        collect(&backup_dir(&old, i), store.path());
    }
    for sub in ["system", "cluster-key", "code", kv.as_str()] {
        assert!(store.path().join(sub).is_dir(), "{sub} is backed up");
    }
    let name = old.name.clone();
    for i in 0..3 {
        old.stop(i).await;
    }

    // Another release's node: its K_r opens none of the kept copies.
    let elsewhere = tempfile::tempdir().unwrap();
    let url = format!("http://127.0.0.1:{}/", harness::free_port());
    let peers: std::collections::BTreeMap<u64, String> = [(1, url)].into_iter().collect();
    let mut config = harness::node_config(1, &peers, elsewhere.path());
    config.cluster.clone_from(&name);
    config.storage_key = [43; 32];
    config.restore_from = Some(store.path().to_owned());
    let Err(e) = calimero_node::run(config).await else {
        panic!("a node of another release founded the cluster again");
    };
    assert!(format!("{e:#}").contains("no cluster key"), "{e:#}");

    let new = found_again(&name, store.path()).await;
    let founder = &new.nodes[0].as_ref().unwrap().node;
    assert_eq!(founder.cluster_key(), &old_key(store.path()));
    alice_and_her_app_come_back(&new, &alice, &kv, &[("a", "1"), ("b", "2")]).await;
}

/// The newest system backup in `store`, by its file name.
fn newest_system_backup(store: &std::path::Path) -> String {
    let mut names: Vec<String> = std::fs::read_dir(store.join("system"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".snap"))
        .collect();
    names.sort();
    names.pop().expect("a system backup")
}

/// The configuration of a node, the only one of cluster `name`, that founds it again from `store`
/// and backs up into it, as the runbook's command does.
fn founder_config(
    name: &str,
    store: &std::path::Path,
    data: &std::path::Path,
) -> calimero_node::Config {
    let url = format!("http://127.0.0.1:{}/", harness::free_port());
    let peers: std::collections::BTreeMap<u64, String> = [(1, url)].into_iter().collect();
    let mut config = harness::node_config(1, &peers, data);
    config.cluster = name.to_owned();
    config.restore_from = Some(store.to_owned());
    config.backup_dir = Some(store.to_owned());
    config
}

/// The names of the accounts `node` holds, in order.
fn account_names(node: &calimero_node::Node) -> Vec<String> {
    let mut names: Vec<String> = node.sys(|s| {
        s.accounts
            .records
            .values()
            .map(|a| a.name.clone())
            .collect()
    });
    names.sort();
    names
}

/// Waits for the next second: manifests say when a backup was written in whole seconds.
async fn next_second() {
    tokio::time::sleep(Duration::from_millis(1100)).await;
}

/// Run a founder of cluster `name` from `store`, its state empty: the accounts it holds once it
/// led the system group and tried to found the cluster.
async fn accounts_founded(name: &str, store: &std::path::Path) -> Vec<String> {
    let data = tempfile::tempdir().unwrap();
    let founder = calimero_node::run(founder_config(name, store, data.path()))
        .await
        .unwrap();
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the founder leads the system group",
        || founder.node.system.status().is_leader,
    )
    .await;
    founder.node.reconcile().await;
    let names = account_names(&founder.node);
    founder.stop().await;
    names
}

/// The backup files and manifests under `store`, but not the key and code directories'.
fn backup_files(store: &std::path::Path) -> Vec<PathBuf> {
    std::fs::read_dir(store)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|d| !["cluster-key", "code"].contains(&d.file_name().to_str().unwrap()))
        .flat_map(|d| std::fs::read_dir(d.path()).unwrap().filter_map(Result::ok))
        .map(|f| f.path())
        .collect()
}

/// A cluster founded again starts its log again at a low index while its system group keeps its
/// id: a second founding from the same directory takes neither the first cluster's backups nor
/// the second's until the ones not wanted are moved away.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_is_founded_twice_from_one_directory_once_the_old_backups_are_moved() {
    let store = tempfile::tempdir().unwrap();
    let mut old = Cluster::start(1).await;
    for i in 0..12 {
        let _account = signed_up(&old, 0, &format!("a{i}")).await;
    }
    let node = &old.nodes[0].as_ref().unwrap().node;
    let _report = node.backup_everything().await.unwrap();
    collect(&backup_dir(&old, 0), store.path());
    let name = old.name.clone();
    old.stop(0).await;
    let before = newest_system_backup(store.path());
    let first = backup_files(store.path());
    next_second().await;

    let mut second = Cluster::start_with(1, |config| {
        config.cluster.clone_from(&name);
        config.restore_from = Some(store.path().to_owned());
        config.backup_dir = Some(store.path().to_owned());
    })
    .await;
    let _late = signed_up(&second, 0, "late").await;
    let node = &second.nodes[0].as_ref().unwrap().node;
    let _report = node.backup_everything().await.unwrap();
    second.stop(0).await;
    assert_eq!(
        newest_system_backup(store.path()),
        before,
        "the first cluster's backup is still the one at the highest index"
    );

    assert_eq!(
        accounts_founded(&name, store.path()).await,
        Vec::<String>::new(),
        "which is the newest is not clear, so nothing was founded"
    );
    for file in first {
        std::fs::remove_file(file).unwrap();
    }
    let names = accounts_founded(&name, store.path()).await;
    assert!(names.contains(&"late".to_owned()), "{names:?}");
}

/// A restore moves an app to a new group, whose log starts again: a later restore that names no
/// backup takes the new group's latest one, not the old group's at a higher index.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_without_a_name_takes_a_backup_of_the_apps_current_group() {
    let c = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    for i in 0..12 {
        let _i = set(&alice, &kv, "a", &i.to_string()).await;
    }
    let (_at, first) = back_up(&c, &kv).await;
    next_second().await;
    let _out = restore(&c, 0, &kv, json!({ "backup": first }))
        .await
        .unwrap();
    // The group it is in now has no backup yet: an earlier group's is only offered.
    let e = restore(&c, 0, &kv, json!({})).await.unwrap_err();
    assert_eq!(e.code(), Some("BACKUP_NOT_FOUND"), "{e}");
    assert!(e.to_string().contains("earlier group"), "{e}");
    let _i = set(&alice, &kv, "a", "since").await;
    let (_at, highest) = back_up(&c, &kv).await;
    assert_eq!(highest, first, "the old group's is at the highest index");
    let _i = set(&alice, &kv, "a", "after").await;

    let out = restore(&c, 0, &kv, json!({})).await.unwrap();
    assert_ne!(out["backup"]["name"], json!(first), "{out}");
    let v = alice
        .apps()
        .view(
            &kv,
            "get",
            Some(json!({ "key": "a" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result;
    assert_eq!(v, json!("since"));
}

/// A founding needs every backup it finds to be good: one group's files without a manifest stop
/// it, and so does a system backup at a higher index that no manifest vouches for. It goes on once
/// the files are whole or gone. Files not named as backups are passed over.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_is_not_founded_again_while_a_session_backup_is_not_good() {
    let mut old = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&old, 0, "alice").await;
    // Exchanged once, so a session group holds what root does not: the token rotated out.
    let _second = alice.refresh().await.unwrap();
    let node = &old.nodes[0].as_ref().unwrap().node;
    let _report = node.backup_everything().await.unwrap();
    let store = tempfile::tempdir().unwrap();
    collect(&backup_dir(&old, 0), store.path());
    let earlier = newest_system_backup(store.path());
    next_second().await;
    let _bob = signed_up(&old, 0, "bob").await;
    let _report = node.backup_everything().await.unwrap();
    collect(&backup_dir(&old, 0), store.path());
    let newest = newest_system_backup(store.path());
    assert!(newest > earlier, "{newest} is after {earlier}");

    // The earlier state under a later index, with no manifest to say otherwise.
    let system = store.path().join("system");
    let (_index, rest) = earlier.split_once('.').unwrap();
    let unsealed = system.join(format!("{:020}.{rest}", u64::MAX));
    let _bytes = std::fs::copy(system.join(&earlier), &unsealed).unwrap();
    let aside = tempfile::tempdir().unwrap();
    for k in 0..calimero_node::system::shard::SESSION_SHARDS {
        let session = format!("session-{k}");
        let dir = store.path().join(&session);
        std::fs::write(dir.join("zz.snap"), b"no backup").unwrap();
        std::fs::create_dir(aside.path().join(&session)).unwrap();
        for entry in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
            if entry.path().extension().is_some_and(|x| x == "manifest") {
                let to = aside.path().join(&session).join(entry.file_name());
                std::fs::rename(entry.path(), to).unwrap();
            }
        }
    }

    let data = tempfile::tempdir().unwrap();
    let config = founder_config(&old.name, store.path(), data.path());
    old.stop(0).await;
    let founder = calimero_node::run(config).await.unwrap();
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the founder leads the system group",
        || founder.node.system.status().is_leader,
    )
    .await;
    founder.node.reconcile().await;
    assert_eq!(
        account_names(&founder.node),
        Vec::<String>::new(),
        "nothing was founded"
    );
    // It backs up into the directory it waits to found the cluster from: its empty state would be
    // the backup written last there.
    let held = backup_files(store.path()).len();
    let e = founder.node.backup().await.unwrap_err();
    assert!(e.to_string().contains("waits to found"), "{e:#}");
    assert_eq!(backup_files(store.path()).len(), held);

    std::fs::remove_file(&unsealed).unwrap();
    founder.node.reconcile().await;
    assert_eq!(
        account_names(&founder.node),
        Vec::<String>::new(),
        "nothing was founded without the sessions"
    );

    collect(aside.path(), store.path());
    founder.node.reconcile().await;
    assert_eq!(
        account_names(&founder.node),
        ["alice", "bob"],
        "founded from the newest backup"
    );
    let report = founder.node.backup().await.unwrap();
    assert!(report.written > 0, "founded, it backs up again: {report:?}");
    assert_eq!(
        founder.node.sys(|s| s.sessions.rotated_refresh.len()),
        1,
        "the sessions came back"
    );
    founder.stop().await;
}

/// A node that was behind when it backed up everything writes an older state later than the
/// leader's last backup: a founding from both takes neither, and the leader's once the other is
/// gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_survivor_that_was_behind_does_not_pass_for_the_newest_backup() {
    let mut old = Cluster::start(3).await;
    let _alice = signed_up(&old, 0, "alice").await;
    let system = calimero_node::node::SYSTEM_GROUP;
    let leader = old
        .nodes
        .iter()
        .position(|n| n.as_ref().unwrap().node.system.status().is_leader)
        .unwrap();
    let behind = (leader + 1) % 3;
    calimero_node::testing::hold_raft(&old.urls[behind], system, true);
    let _bob = signed_up(&old, leader, "bob").await;
    let store = tempfile::tempdir().unwrap();
    let node = |c: &Cluster, i: usize| Arc::clone(&c.nodes[i].as_ref().unwrap().node);
    let _report = node(&old, leader).backup_everything().await.unwrap();
    collect(&backup_dir(&old, leader), store.path());
    next_second().await;
    old.stop(leader).await;
    old.stop((leader + 2) % 3).await;
    let _report = node(&old, behind).backup_everything().await.unwrap();
    let survivor = backup_dir(&old, behind);
    assert!(newest_system_backup(&survivor) < newest_system_backup(store.path()));
    collect(&survivor, store.path());
    let name = old.name.clone();
    old.stop(behind).await;
    calimero_node::testing::hold_raft(&old.urls[behind], system, false);

    assert_eq!(
        accounts_founded(&name, store.path()).await,
        Vec::<String>::new(),
        "nothing was founded"
    );
    for file in backup_files(&survivor) {
        let in_store = store.path().join(file.strip_prefix(&survivor).unwrap());
        std::fs::remove_file(in_store).unwrap();
    }
    // A group with no backup at all does not stop it.
    std::fs::remove_dir_all(store.path().join("session-0")).unwrap();
    assert_eq!(
        accounts_founded(&name, store.path()).await,
        ["alice", "bob"]
    );
}

/// A cluster founded again from a system backup of before an app was restored: the app comes back
/// from the backup written last, of the group the system backup does not know yet. The founder
/// backs up into the directory it is founded from.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_founded_from_an_older_system_backup_takes_an_apps_last_backup() {
    let mut old = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&old, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    for n in 0..30 {
        let _i = set(&alice, &kv, "a", &format!("old{n}")).await;
    }
    let store = tempfile::tempdir().unwrap();
    let mut at = 0;
    for i in 0..3 {
        let node = &old.nodes[i].as_ref().unwrap().node;
        let _n = node.backup().await.unwrap();
        collect(&backup_dir(&old, i), store.path());
        if old.app_leader(&kv) == Some(i) {
            at = i;
        }
    }
    let out = restore(&old, at, &kv, json!({})).await.unwrap();
    restore_finished_on(&old, at, &kv, out["group"].as_u64().unwrap()).await;
    let index = set(&alice, &kv, "a", "1").await;
    let _seen = on_replica(&old, at, &alice, &kv, "a", index).await;
    let node = &old.nodes[at].as_ref().unwrap().node;
    let _n = node.backup_everything().await.unwrap();
    collect(&backup_dir(&old, at).join(&kv), &store.path().join(&kv));
    let name = old.name.clone();
    for i in 0..3 {
        old.stop(i).await;
    }

    let new = found_again(&name, store.path()).await;
    alice_and_her_app_come_back(&new, &alice, &kv, &[("a", "1")]).await;
}

/// The cluster key the store keeps for the test release, as its nodes wrapped it.
fn old_key(store: &std::path::Path) -> [u8; 32] {
    calimero_node::backup::cluster_key_from(store, &[42; 32]).unwrap()
}

/// Disaster recovery: two of three nodes are lost, so the system group has no
/// majority and nothing can change. The survivor still holds every group it
/// applied; it backs them all up, leader or not (`ops/backup?all=true`), and
/// the cluster is founded again from that.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_that_lost_its_system_majority_is_founded_again_from_a_survivor() {
    let mut old = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&old, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let _i = set(&alice, &kv, "a", "1").await;
    let last = set(&alice, &kv, "b", "2").await;
    let survivor = &old.nodes[0].as_ref().unwrap().node;
    assert!(
        survivor
            .hosted(&kv)
            .unwrap()
            .wait_applied(last, Duration::from_secs(10))
            .await
    );
    let name = old.name.clone();
    old.stop(1).await;
    old.stop(2).await;
    // Without a majority, the survivor leads nothing; it still backs up all it holds.
    let out = ops_at(&old, 0)
        .await
        .ops()
        .backup(Some(true))
        .await
        .map(wire)
        .unwrap();
    assert!(out["written"].as_u64().unwrap() >= 2, "{out}");
    let store = tempfile::tempdir().unwrap();
    collect(&backup_dir(&old, 0), store.path());
    old.stop(0).await;

    let new = found_again(&name, store.path()).await;
    alice_and_her_app_come_back(&new, &alice, &kv, &[("a", "1"), ("b", "2")]).await;
}

/// A cluster founded again from its backups keeps what only an organization's
/// tenant group held and the sessions as they stood: an invite made before the
/// backup is redeemed after it, and a refresh token already exchanged before the
/// backup, presented again after it, is a reused copy that ends its session
/// ([design note](https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md),
/// "snapshots, backup, recovery").
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_founded_again_keeps_invites_and_ends_a_reused_session() {
    let mut old = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    // Alice's first refresh token is exchanged before the backup.
    let first = alice.session().await.unwrap();
    let _second = alice.refresh().await.unwrap();
    let store = tempfile::tempdir().unwrap();
    for i in 0..3 {
        let _n = old.nodes[i].as_ref().unwrap().node.backup().await.unwrap();
        collect(&backup_dir(&old, i), store.path());
    }
    let name = old.name.clone();
    for i in 0..3 {
        old.stop(i).await;
    }

    let new = found_again(&name, store.path()).await;
    // The invite comes back with the tenant group, and is redeemed.
    let (cluster, token) = (&new, &token);
    let bob = harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "bob signs up with the invite made before the backup",
        || async move {
            let bob = cluster.client(1);
            let mut bob_pk =
                calimero_identity::testing::SoftAuthenticator::new("localhost", harness::ORIGIN);
            bob.sign_up_invited(&mut bob_pk, "bob", Some(token))
                .await
                .map(|_| bob)
                .map_err(|e| e.to_string())
        },
    )
    .await;
    assert!(
        bob.sole_org().await.is_ok_and(|o| o == org),
        "bob joined Acme"
    );

    // The exchanged token, presented again: a reuse, which ends the session.
    let thief = new.client(0);
    thief.use_session(first).await;
    let reused = thief
        .refresh()
        .await
        .expect_err("an exchanged token is refused");
    assert!(reused.to_string().starts_with("401"), "{reused}");
    let owner = new.client(2);
    owner.use_session(alice.session().await.unwrap()).await;
    let ended = owner
        .refresh()
        .await
        .expect_err("the reused token's session ended");
    assert!(ended.to_string().starts_with("401"), "{ended}");
}

/// An app of `alice`'s with a backup, written to after it and then left on all four nodes of `c`
/// by a move cut short: the app, its leader, the backup's name and the three nodes it was on.
async fn cut_a_move_short(c: &Cluster, alice: &Client) -> (String, usize, String, Vec<u64>) {
    let kv = deploy(alice, "kv").await;
    let _i = set(alice, &kv, "a", "1").await;
    let (at, name) = back_up(c, &kv).await;
    let _i = set(alice, &kv, "a", "changed").await;
    let node = &c.nodes[at].as_ref().unwrap().node;
    let on = node.sys(|s| s.apps.records[&kv].replicas.clone());
    let mut target: Vec<u64> = (1..=4).filter(|n| !on.contains(n)).collect();
    target.extend(on.iter().filter(|n| **n != at as u64 + 1));
    node.stop_move_at(Some("joining"), true);
    let cut = ops_at(c, at)
        .await
        .ops()
        .set_replicas(&kv, target, Some(&harness::operator_sign))
        .await;
    assert!(cut.is_err());
    node.stop_move_at(None, false);
    let cut = node.sys(|s| s.apps.records[&kv].clone());
    assert_eq!((cut.replicas.len(), cut.moving.is_some()), (4, true));
    (kv, at, name, on)
}

/// A restore takes the place of a move cut short: the app is on the nodes its record names, with
/// what the backup holds and no move under way.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_takes_the_place_of_a_move_cut_short() {
    let c = Cluster::start_dense(4).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (kv, at, name, _on) = cut_a_move_short(&c, &alice).await;
    let node = &c.nodes[at].as_ref().unwrap().node;

    let out = restore(&c, at, &kv, json!({ "backup": name }))
        .await
        .unwrap();
    assert_eq!(out["status"]["voters"], json!([1, 2, 3, 4]), "{out}");
    let now = node.sys(|s| s.apps.records[&kv].clone());
    assert_eq!((now.replicas.len(), now.moving), (4, None));
    let index = set(&alice, &kv, "b", "2").await;
    let restored = on_replica(&c, at, &alice, &kv, "a", index).await;
    assert_eq!(restored, json!("1"));
}

/// A restore waits for every node the app's record names; a move onto the ones that run takes a
/// stopped node out of the record, and the restore ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_that_waits_for_a_stopped_node_ends_after_a_move_off_it() {
    let mut c = Cluster::start_dense_with(4, |cfg| {
        calimero_node::testing::restore_resume_after(&cfg.data_dir, Duration::from_secs(1));
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (kv, at, name, on) = cut_a_move_short(&c, &alice).await;
    let down = (1..=4).find(|n| !on.contains(n)).unwrap();
    c.stop(usize::try_from(down).unwrap() - 1).await;
    let stuck = restore(&c, at, &kv, json!({ "backup": name })).await;
    assert!(stuck.is_err(), "{stuck:?}");
    let node = &c.nodes[at].as_ref().unwrap().node;
    let restoring = || node.sys(|s| s.apps.records[&kv].restore.is_some());
    assert!(restoring());

    let ops = ops_at(&c, at).await;
    let deadline = tokio::time::Instant::now() + crate::harness::poll::EVENTUALLY;
    while let Err(e) = (ops.ops())
        .set_replicas(&kv, on.clone(), Some(&harness::operator_sign))
        .await
    {
        assert!(tokio::time::Instant::now() < deadline, "the move: {e}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the restore ends on the running nodes",
        || !restoring(),
    )
    .await;
    let mut now = node.sys(|s| s.apps.records[&kv].clone());
    now.replicas.sort_unstable();
    let mut want = on;
    want.sort_unstable();
    assert_eq!((now.replicas, now.moving), (want, None));
    let here = c.client(at);
    here.use_session(alice.session().await.unwrap()).await;
    let index = set(&here, &kv, "b", "2").await;
    let restored = on_replica(&c, at, &alice, &kv, "a", index).await;
    assert_eq!(restored, json!("1"));
}

/// An organization's group moves to another leader while the first one's backup runs: the first
/// writes nothing more of it, so the backups of all nodes together still found the cluster, with
/// what the new leader wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_is_founded_from_every_nodes_backups_after_an_organization_changed_leader() {
    use crate::backup_dropped_groups::{lead_moves, nodes, org_led, tenant_leaders_back_up};

    let mut old = Cluster::start_dense_with(3, |config| {
        config.read_wait = Duration::from_secs(1);
    })
    .await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let nodes = nodes(&old);
    tenant_leaders_back_up(&nodes).await;
    // Its first leader is not the system group's.
    let leads = |n: &Arc<calimero_node::Node>| n.system.status().is_leader;
    let system = nodes.iter().find(|n| leads(n)).unwrap();
    let org = org_led(&alice, system, false).await;
    let leader = system.tenant_status(&org).unwrap().leader.unwrap();
    let first = usize::try_from(leader).unwrap() - 1;
    let _earlier = nodes[first].backup().await.unwrap();

    let dir = backup_dir(&old, first);
    testing::hold_backups(&dir);
    let running = {
        let node = Arc::clone(&nodes[first]);
        tokio::spawn(async move { node.backup().await })
    };
    let held = || testing::backup_held(&dir);
    crate::harness::poll::until(
        Duration::from_secs(30),
        "the backup listed its groups",
        held,
    )
    .await;
    // The first leader hears nothing more of the group, so it stays behind the next one.
    let role = json!({ "role": "member" });
    let _unseen = alice
        .orgs()
        .invite_create(&org, typed(role.clone()), Some(&mut pk))
        .await
        .unwrap();
    let group = nodes[first].tenant_status(&org).unwrap().group;
    let next = lead_moves(&old, &nodes, &org, first).await;
    let made = alice
        .orgs()
        .invite_create(&org, typed(role), Some(&mut pk))
        .await;
    let token = made.map(wire).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _later = nodes[next].backup().await.unwrap();
    next_second().await;
    testing::release_backups(&dir);
    let report = running.await.unwrap().unwrap();

    let store = tempfile::tempdir().unwrap();
    for (i, n) in nodes.iter().enumerate() {
        if i != first {
            let _report = n.backup().await.unwrap();
        }
        collect(&backup_dir(&old, i), store.path());
    }
    drop(nodes);
    let name = old.name.clone();
    for i in 0..3 {
        old.stop(i).await;
    }
    testing::hold_raft(&old.urls[first], group, false);
    let new = found_again(&name, store.path()).await;
    let mut joined = false;
    for _ in 0..100 {
        let bob = new.client(1);
        let mut bob_pk =
            calimero_identity::testing::SoftAuthenticator::new("localhost", harness::ORIGIN);
        let up = bob.sign_up_invited(&mut bob_pk, "bob", Some(&token)).await;
        if up.is_ok() {
            joined = bob.sole_org().await.is_ok_and(|o| o == org);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        joined,
        "bob joined with the invite the new leader's backup holds"
    );
    let subject = calimero_node::backup::tenant_subject(&org);
    assert!(!report.backed_up.contains(&subject), "{report:?}");
    assert!(report.skipped.contains(&subject), "{report:?}");
}

/// An app's newest backup is of a newer release: no restore takes it, named or not, nor an older
/// one in its place unless that is named.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_newer_releases_backup_is_refused_and_no_older_one_taken_for_it() {
    let c = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let _i = set(&alice, &kv, "a", "1").await;
    let (at, older) = back_up(&c, &kv).await;
    let _i = set(&alice, &kv, "a", "2").await;
    next_second().await;
    let (_at, newest) = back_up(&c, &kv).await;
    assert_ne!(older, newest);
    let node = &c.nodes[at].as_ref().unwrap().node;
    let file = format!("{newest}.manifest");
    let file = backup_dir(&c, at).join(&kv).join(file);
    let sealed = std::fs::read(&file).unwrap();
    let key = node.cluster_key();
    let manifest = calimero_node::backup::open_manifest(key, &kv, &newest, &sealed).unwrap();
    let newer = calimero_node::backup::Manifest {
        merod: "99.0.0".into(),
        ..manifest
    };
    let sealed = calimero_node::backup::seal_manifest(key, &newest, &newer).unwrap();
    std::fs::write(&file, sealed).unwrap();

    for asked in [json!({}), json!({ "backup": newest })] {
        let e = restore(&c, at, &kv, asked).await.unwrap_err();
        assert_eq!(e.code(), Some("BACKUP_FROM_NEWER_RELEASE"), "{e}");
        assert!(e.to_string().contains("99.0.0"), "{e}");
    }
    assert!(node.sys(|s| s.apps.records[&kv].restore.is_none()));
    let named = json!({ "backup": older });
    let out = restore(&c, at, &kv, named).await.unwrap();
    assert_eq!(out["backup"]["name"], older, "{out}");
}

/// Each organization's group is founded on nodes of the new cluster, whatever the backup says of
/// the nodes it was founded with: not formed yet, formed with its voters not recorded, or recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_founded_again_forms_every_group_on_its_own_nodes() {
    let of_old_nodes = vec![2, 8, 9];
    let mut old = Cluster::start_with(3, |config| {
        testing::advertise_cluster_version(&config.public_url, Some("1.0.4"));
    })
    .await;
    let (alice, _pk) = signed_up(&old, 0, "alice").await;
    let node = Arc::clone(&old.nodes[0].as_ref().unwrap().node);
    for name in ["unformed", "formed", "recorded"] {
        let group = node.sys(|s| s.next_tenant_group.max(TENANT_GROUP_BASE));
        let voters = of_old_nodes.clone();
        let found = SystemCmd::FoundGroup { group, voters };
        let _ = node.sys_write(&found).await.unwrap();
        if name != "unformed" {
            let formed = SystemCmd::MarkGroupsFormed {
                groups: vec![group],
            };
            let _ = node.sys_write(&formed).await.unwrap();
        }
        let _org = alice.orgs().create(name, None, None).await.unwrap();
        assert!(node.sys(|s| s.tenant_groups.values().any(|g| *g == group)));
        if name == "recorded" {
            let voters = vec![7, 8, 9];
            let recorded = SystemCmd::NoteGroupVoters { group, voters };
            let _ = node.sys_write(&recorded).await.unwrap();
        }
    }
    drop(node);
    let store = tempfile::tempdir().unwrap();
    for i in 0..3 {
        let _n = old.nodes[i].as_ref().unwrap().node.backup().await.unwrap();
        collect(&backup_dir(&old, i), store.path());
    }
    let name = old.name.clone();
    for i in 0..3 {
        old.stop(i).await;
    }

    let new = found_again(&name, store.path()).await;
    let node = &new.nodes[0].as_ref().unwrap().node;
    harness::poll::eventually(Duration::from_secs(30), "every group votes here", || {
        let left: Vec<_> = node.sys(|s| {
            let on_this_fleet = |g: &u64| {
                let voters = s.group_voters.get(g);
                voters.is_some_and(|v| v.iter().all(|id| s.fleet.nodes.contains_key(id)))
            };
            let groups = s.tenant_groups.iter();
            let left = groups.filter(|(_, g)| !on_this_fleet(g));
            left.map(|(org, g)| (org.clone(), s.founding.get(g).cloned()))
                .collect()
        });
        std::future::ready(if left.is_empty() { Ok(()) } else { Err(left) })
    })
    .await;
}

/// A replica added to an app restored on one node starts from the snapshot its group serves,
/// also after the app took writes: no other one is built for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_added_after_a_restore_takes_the_served_snapshot() {
    let c = Cluster::start_with(3, |config| config.replicas = 1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let _i = set(&alice, &kv, "a", "1").await;
    let (at, backup) = back_up(&c, &kv).await;
    let out = restore(&c, at, &kv, json!({ "backup": backup }))
        .await
        .unwrap();
    assert_eq!(out["status"]["voters"], json!([at + 1]), "{out}");
    let group = out["group"].as_u64().unwrap();
    let last = set(&alice, &kv, "b", "2").await;

    let served = || {
        let engine = &c.nodes[at].as_ref().unwrap().node.engine;
        let file = engine.snapshot_file(group).unwrap();
        file.map(|(index, id, _)| (index, id))
    };
    let before = served();
    assert!(before.is_some());
    let _placed = ops_at(&c, at)
        .await
        .ops()
        .set_replicas(&kv, vec![1, 2, 3], Some(&harness::operator_sign))
        .await
        .unwrap();
    assert_eq!(served(), before);
    let added = (at + 1) % 3;
    for (key, value) in [("a", "1"), ("b", "2")] {
        assert_eq!(on_replica(&c, added, &alice, &kv, key, last).await, value);
    }
}

/// Holds or releases one step of a group on the node with that data directory.
type Hold = fn(&std::path::Path, u64);

/// Founds a cluster again, with `hold` on the founder's system group until it holds the state
/// of the backup and, if `second_start`, the founder started once more: each node holds that
/// state, with the founder and without it.
async fn each_node_holds_the_state(hold: Hold, release: Hold, second_start: bool) {
    let mut old = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&old, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let store = tempfile::tempdir().unwrap();
    for i in 0..3 {
        let _n = old.nodes[i].as_ref().unwrap().node.backup().await.unwrap();
        collect(&backup_dir(&old, i), store.path());
    }
    let name = old.name.clone();
    for i in 0..3 {
        old.stop(i).await;
    }

    let peers: std::collections::BTreeMap<u64, String> = (1..=3)
        .map(|id| (id, format!("http://127.0.0.1:{}/", harness::free_port())))
        .collect();
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let config = |id: u64| {
        let mut c = harness::node_config(id, &peers, dirs[id as usize - 1].path());
        c.cluster.clone_from(&name);
        c.restore_from = (id == 1).then(|| store.path().to_owned());
        c
    };
    let holds_the_state = |r: &calimero_node::Running| {
        r.node.sys(|s| {
            s.fleet.nodes.len() == 3
                && s.accounts.records.values().any(|a| a.name == "alice")
                && s.apps.records.contains_key(&kv)
        })
    };

    let at = dirs[0].path();
    hold(at, SYSTEM_GROUP);
    let mut founder = calimero_node::run(config(1)).await.unwrap();
    let seeded = "the founder holds the state of the backup";
    harness::poll::until(EVENTUALLY, seeded, || holds_the_state(&founder)).await;
    if second_start {
        // A held step keeps the store open, so it is released while the node stops.
        let let_go = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            release(at, SYSTEM_GROUP);
        };
        let ((), ()) = tokio::join!(founder.stop(), let_go);
        let mut again = config(1);
        again.restore_from = None;
        founder = calimero_node::run(again).await.unwrap();
    } else {
        release(at, SYSTEM_GROUP);
    }

    let mut others = Vec::new();
    for id in [2, 3] {
        others.push(calimero_node::run(config(id)).await.unwrap());
    }
    let all = "each other node holds the state of the backup";
    harness::poll::until(EVENTUALLY, all, || others.iter().all(holds_the_state)).await;
    // `status().voters` lists all three from the change's first step on.
    let changed = |r: &calimero_node::Running| {
        let members = r.node.system.metrics().membership_config;
        let voters = members.membership().get_joint_config();
        voters.len() == 1 && voters[0].len() == 3
    };
    let vote = "the change to three voters has ended";
    harness::poll::until(EVENTUALLY, vote, || others.iter().all(changed)).await;

    founder.stop().await;
    let led = "another node leads with that state";
    harness::poll::until(EVENTUALLY, led, || {
        let leads = |r: &&calimero_node::Running| r.node.system.status().is_leader;
        others.iter().find(leads).is_some_and(holds_the_state)
    })
    .await;
    for r in others {
        r.stop().await;
    }
}

/// A node that joins a cluster founded again gets the founder's state by snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_node_of_a_cluster_founded_again_holds_the_founders_state() {
    use calimero_log::testing::{hold_apply, release_apply};
    each_node_holds_the_state(hold_apply, release_apply, false).await;
}

/// The same on the founder's second start, which has no `--restore-from`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_node_of_a_cluster_founded_again_holds_the_state_of_a_founders_second_start() {
    use calimero_log::testing::{hold_build, release_build, BuildPoint};
    let hold = |dir: &std::path::Path, group| hold_build(dir, group, BuildPoint::Read);
    each_node_holds_the_state(hold, release_build, true).await;
}
