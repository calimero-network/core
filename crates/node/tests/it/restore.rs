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
    assert_eq!(out["backup"]["merod"], env!("CARGO_PKG_VERSION"));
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

/// Each organization's group is founded on nodes of the new cluster, whatever the backup says of
/// the nodes it was founded with: not formed yet, formed with its voters not recorded, or recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_founded_again_forms_every_group_on_its_own_nodes() {
    let of_old_nodes = vec![2, 8, 9];
    let mut old = Cluster::start_with(3, |config| {
        testing::advertise_cluster_version(&config.public_url, Some("1.0.3"));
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
