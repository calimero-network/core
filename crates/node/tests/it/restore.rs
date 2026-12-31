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
use calimero_client::{Client, Passkey, Policy, Request};
use calimero_control_plane::system::cluster_version::Feature;
use calimero_control_plane::system::shard::{SYSTEM_GROUP, TENANT_GROUP_BASE};
use calimero_control_plane::system::{MoveStep, SystemCmd, SystemState};
use calimero_identity::testing::SoftAuthenticator;
use calimero_log::testing::{hold_build, release_build, BuildPoint};
use calimero_node::cluster_key::Founding;
use calimero_node::testing;
use serde_json::{json, Value};

use crate::harness;

use harness::poll::EVENTUALLY;
use harness::{home_org, kv_wasm, signed_up, typed, wire, Cluster};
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

pub(crate) async fn restore(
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
        .restore(&kv, Default::default(), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    let details = e.details().unwrap();
    assert_eq!(details["method"], "__restore_app");
    // `args` is the exact JSON text the operator signs.
    let args: Value = serde_json::from_str(details["args"].as_str().unwrap()).unwrap();
    assert_eq!(args["backup"], json!(name));
    assert_eq!(args["group"], json!(before));
    assert_eq!(args["replicas"][0], json!(at + 1), "the node that seeds it");

    // A signature over a nonce that names no expiry is no operator's proof.
    let statement = calimero_node::proof::Statement::new(&kv, "__restore_app", &args);
    let signature = harness::operator_sign(&statement.operator_message(&c.name));
    let proof = json!({ "nonce": statement.nonce, "signature": hex::encode(signature) });
    let request = Request::new(Method::POST, format!("ops/apps/{kv}/restore"))
        .json(json!({ "backup": name, "operatorProof": proof }));
    let ops = ops_at(&c, at).await;
    let e = ops.transport().json(request).await.unwrap_err();
    assert_eq!(e.code(), Some("BAD_OPERATOR_SIGNATURE"), "{e}");
    assert!(e.to_string().contains("nonce"), "{e}");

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
/// source: one sent again without a name takes the backup the last one took.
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

    // One that is there all the same is no source by its name, and is not taken without one.
    let mut rows = Vec::new();
    let row = |k: &[u8], v: &[u8]| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(())
    };
    calimero_log::read_snapshot_file(&key, newest.group, &newest.snapshot_id, &newest.path, row)
        .unwrap();
    let plant = |dir: &std::path::Path, group: u64| {
        let snap = dir.join("source.snap");
        calimero_log::write_snapshot_file(&key, group, "9-1-a", &snap, &rows).unwrap();
        let manifest = calimero_node::backup::Manifest {
            group,
            index: 9,
            snapshot_id: "9-1-a".to_owned(),
            written_at: calimero_node::types::now_secs(),
            ..newest.manifest.clone().unwrap()
        };
        assert!(calimero_node::backup::write(dir, &key, &snap, &manifest).unwrap());
        let of_group = |g, _: &str| g == group;
        let found = calimero_node::backup::find_newest(dir, &key, &w.app, of_group);
        found.unwrap().name
    };
    let kept_states = node(at)
        .config
        .data_dir
        .join(calimero_node::node::KEPT_STATES_DIR);
    std::fs::create_dir_all(&kept_states).unwrap();
    // A state an undo kept is held to the same. It is looked for first, so it is planted last.
    for dir in [&dir, &kept_states] {
        let e = restore(json!({ "backup": plant(dir, filling()) }))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("BAD_BACKUP"), "{}: {e}", dir.display());
    }
    accept(true);
    let out = restore(json!({})).await.unwrap();
    assert_eq!(out["backup"]["name"], json!(older.name), "{out}");

    // What a restore is filled from stays its source where a founding gave its group's number out
    // again.
    let again = filling() + 1;
    let source = plant(&dir, again);
    accept(false);
    let e = restore(json!({ "backup": source })).await.unwrap_err();
    assert!(e.is_unavailable(), "{e}");
    assert_eq!(filling(), again);
    accept(true);
    let out = restore(json!({})).await.unwrap();
    assert_eq!(out["backup"]["name"], json!(source), "{out}");
}

/// A backup pass makes no snapshot of a group a restore still fills: one it waited for could
/// be there only once the restore is done, and hold the state of before. It skips the app on a
/// replica that has nothing of the group yet, too.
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
        let other = (0..w.c.nodes.len()).find(|i| *i != at).unwrap();
        let new = &w.c.nodes[other].as_ref().unwrap().node;
        poll::until(
            poll::EVENTUALLY,
            "a new replica has the empty group",
            || {
                let empty = new.hosted_even_empty(&w.app);
                empty.is_some_and(|g| g.id() == group && g.applied() == 0)
            },
        )
        .await;
        let on_new = new.backup_everything().await.unwrap();
        hold(false);
        assert!(report.skipped.contains(&w.app), "{report:?}");
        assert!(on_new.skipped.contains(&w.app), "{on_new:?}");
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

/// A backup holds the bytes of the app's files: with every node of the cluster gone, the app
/// restored on a cluster founded again from the directory streams its file. A backup some of whose
/// bytes are not there does not count as good.
#[allow(clippy::disallowed_methods, reason = "a test may block its thread")]
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_files_of_an_app_come_back_with_no_node_of_the_old_cluster() {
    use crate::common::egress::{file_bytes, open, stream};
    use crate::common::{ops_signed, sha256_hex, Cluster};
    let mut w = open(false).await;
    let at = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the app has a leader",
        || w.c.app_leader(&w.app),
    )
    .await;
    let dir = w.c.configs[at].backup_dir.clone().unwrap();
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let leader = Arc::clone(&w.c.nodes[at].as_ref().unwrap().node);
    let backup_of_app = || async {
        let _report = leader.backup_everything().await.unwrap();
        let s = ops.ops().status(None, None).await;
        wire(s.unwrap())["items"][0]["backup"].clone()
    };
    let backup = backup_of_app().await;
    assert_eq!(backup["good"], true, "{backup}");
    let segments = dir.join(&w.app).join("segments");
    let kept: Vec<PathBuf> = std::fs::read_dir(&segments)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");

    // Neither in the directory nor on any node: the backup is not good until the bytes are back.
    std::fs::remove_file(&kept[0]).unwrap();
    let hash = sha256_hex(&file_bytes());
    let bytes = leader.engine.get_segment(&hash).unwrap().unwrap();
    for n in w.c.nodes.iter().flatten() {
        n.node.engine.delete_segment(&hash).unwrap();
    }
    let backup = backup_of_app().await;
    assert_eq!(
        (&backup["good"], &backup["reason"]),
        (&json!(false), &json!("files")),
        "{backup}"
    );
    leader.engine.put_segment(&hash, &bytes).unwrap();
    let backup = backup_of_app().await;
    assert_eq!(backup["good"], true, "{backup}");

    let store = tempfile::tempdir().unwrap();
    collect(&dir, store.path());
    let name = w.c.configs[0].cluster.clone();
    drop(leader);
    for i in 0..3 {
        w.c.stop(i).await;
    }
    w.c = Cluster::start_with(3, |config| {
        config.cluster.clone_from(&name);
        if config.node_id == 1 {
            config.restore_from = Some(store.path().to_owned());
        }
    })
    .await;
    let cl = w.c.client(0);
    let _s = cl.sign_in(&mut w.alice_pk).await.unwrap();
    let ops = w.c.client(0);
    ops.use_api_key("ops-secret").await;
    let path = format!("ops/apps/{}/restore", w.app);
    let _out = ops_signed(&ops, &path, json!({})).await.unwrap();
    assert_eq!(stream(&w, &cl).await.unwrap(), file_bytes());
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
        // Without the bytes of its files, so they come from the replicas.
        if e.path().is_dir() {
            continue;
        }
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

/// A restore whose end is logged before its seed read the backup restored nothing: the operator is
/// told so, and one sent again brings the data back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_that_ended_before_it_was_filled_is_not_answered_as_restored() {
    use calimero_node::testing::{hold_undos, undo_waits, UndoStep};
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let _i = set(&alice, &kv, "a", "1").await;
    let (at, name) = back_up(&c, &kv).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let data = node(at).config.data_dir.clone();
    hold_undos(&data, Some(UndoStep::Seed));
    let ends = async {
        let waits = "the restore is logged";
        crate::harness::poll::until(crate::harness::poll::EVENTUALLY, waits, || {
            undo_waits(&data) && node(at).sys(|s| s.apps.records[&kv].restore.is_some())
        })
        .await;
        let group = node(at).sys(|s| s.apps.records[&kv].group);
        let end = SystemCmd::FinishRestore {
            app_id: kv.clone(),
            group,
            secrets_confirmed: false,
        };
        let _ended = node((at + 1) % 3).sys_write(&end).await.unwrap();
        restore_finished_on(&c, at, &kv, group).await;
        hold_undos(&data, None);
    };
    let body = json!({ "backup": name });
    let (done, ()) = tokio::join!(restore(&c, at, &kv, body.clone()), ends);
    let e = done.unwrap_err();
    assert_eq!(e.code(), Some("CONFLICT"), "{e}");

    let _done = restore(&c, at, &kv, body).await.unwrap();
    let back = on_replica(&c, at, &alice, &kv, "a", 0).await;
    assert_eq!(back, json!("1"));
}

/// An app on a cluster of `nodes` whose restore stopped once its seed held the backup, as every
/// other node refuses the bytes the seed hands it, and the seed's index. The restore is taken up
/// again a second after each stop.
async fn stopped_restore(nodes: u64) -> (crate::common::egress::World, usize) {
    use crate::common::egress::open_in;
    use calimero_node::node::PeerBlobs;
    let c = crate::common::Cluster::start_with(nodes, |cfg| {
        calimero_node::testing::restore_resume_after(&cfg.data_dir, Duration::from_secs(1));
    })
    .await;
    let w = open_in(c, false).await;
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
    for i in (0..w.c.nodes.len()).filter(|i| *i != at) {
        node(i).set_peer_blobs(PeerBlobs::Refuse);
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
    (w, at)
}

/// A restore that stops after it was logged (a replica refuses the bytes the seed hands it) leaves
/// the app answering `409 APP_RESTORING` only until the seed takes it up again
/// (`node::restore::RESUME_AFTER`, shortened to a second): once the replica
/// takes bytes again, the restore ends with no new request, and the restored file streams on
/// every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_that_stopped_part_way_is_ended_by_its_seed() {
    use crate::common::egress::{file_bytes, stream};
    use calimero_node::node::PeerBlobs;
    let (w, _seed) = stopped_restore(3).await;
    let node = |i: usize| &w.c.nodes[i].as_ref().unwrap().node;
    let stuck = stream(&w, &w.alice).await.unwrap_err();
    assert_eq!(stuck.code(), Some("APP_RESTORING"), "{stuck}");

    for i in 0..3 {
        node(i).set_peer_blobs(PeerBlobs::Accept);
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

/// A restore that stopped half way, sent again without a name, takes the backup it took: not one
/// written since, nor one of the directory the cluster was founded from (`--restore-from`). A node
/// that does not hold that backup refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_unfinished_restore_sent_again_takes_the_same_backup() {
    use calimero_node::node::PeerBlobs;
    let mut w = crate::common::egress::open(false).await;
    let founder = &w.c.nodes[0].as_ref().unwrap().node;
    let _written = founder.backup_everything().await.unwrap();
    let mut config = founder.config.clone();
    let own = tempfile::tempdir().unwrap();
    config.restore_from = config.backup_dir.replace(own.path().to_owned());
    let founded_from = newest_backup(config.restore_from.as_ref().unwrap(), &w.app);
    w.c.stop(0).await;
    w.c.nodes[0] = Some(calimero_node::run(config).await.unwrap());

    let node = |i: usize| &w.c.nodes[i].as_ref().unwrap().node;
    let refuse = |mode: PeerBlobs| [1, 2].map(|i| node(i).set_peer_blobs(mode));
    // The newest backup of the app in the founder's own directory, with one more call in it.
    let back_up_again = || async {
        let (args, body) = (json!({}), crate::common::egress::file_bytes());
        let called = (w.alice).call_with_body(&w.app, "putBody", &args, None, body);
        let index = called.await.unwrap().index;
        crate::common::egress::applied_everywhere(&w.c, &w.app, index).await;
        let _written = node(0).backup_everything().await.unwrap();
        newest_backup(own.path(), &w.app)
    };
    let restore = |i: usize, body: Value| {
        let ops = w.c.client(i);
        let request = Request::new(Method::POST, format!("ops/apps/{}/restore", w.app));
        async move {
            ops.use_api_key("ops-secret").await;
            let sign = Some(&crate::common::operator_sign as &calimero_client::OperatorSigner<'_>);
            let sent = ops
                .transport()
                .approved(request.json(body), None, sign)
                .await;
            sent.map(|out: Value| out)
        }
    };
    // The app waits for no backup, so what its cluster was founded from is taken when named.
    let e = restore(0, json!({})).await.unwrap_err();
    assert_eq!(e.code(), Some("BACKUP_NOT_FOUND"), "{e}");
    let since = back_up_again().await;
    assert_ne!(since, founded_from);
    for named in [Some(&founded_from), None] {
        let first = named.cloned().unwrap_or(back_up_again().await);
        let _refused = refuse(PeerBlobs::Refuse);
        let body = named.map_or(json!({}), |name| json!({ "backup": name }));
        let e = restore(0, body).await;
        let e = e.expect_err("a replica refuses the app's bytes");
        assert!(e.is_unavailable(), "{e}");
        let _accepted = refuse(PeerBlobs::Accept);
        let e = restore(1, json!({})).await.unwrap_err();
        assert!(e.to_string().contains("does not hold"), "{e}");

        let out = restore(0, json!({})).await.unwrap();
        assert_eq!(out["backup"]["name"], first, "{out}");
        harness::poll::until(harness::poll::EVENTUALLY, "the restore is done", || {
            node(0).sys(|s| s.apps.records[&w.app].restore.is_none())
        })
        .await;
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
pub(crate) fn collect(from: &std::path::Path, to: &std::path::Path) {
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
pub(crate) async fn found_again(name: &str, store: &std::path::Path) -> Cluster {
    Cluster::start_with(3, |config| {
        config.cluster = name.to_owned();
        if config.node_id == 1 {
            config.restore_from = Some(store.to_owned());
        }
    })
    .await
}

/// Neither token of `session` signs anyone in, on any node.
pub(crate) async fn is_over(c: &Cluster, session: &calimero_client::Session) {
    for i in 0..c.nodes.len() {
        let cl = c.client(i);
        cl.use_session(session.clone()).await;
        let e = refresh_caught_up(&cl).await.unwrap_err().to_string();
        assert!(e.starts_with("401"), "refresh on node {i}: {e}");
        cl.use_api_key(&session.session_token).await;
        let e = cl.auth().me().await.unwrap_err().to_string();
        assert!(e.starts_with("401"), "node {i}: {e}");
    }
}

/// Whether root of `node` holds no session, live, exchanged or revoked.
fn holds_no_session(node: &calimero_node::Node) -> bool {
    node.sys(|s| {
        let s = &s.sessions;
        s.refresh.is_empty() && s.rotated_refresh.is_empty() && s.revoked_sessions.is_empty()
    })
}

/// The files of session groups' backups in `dir`, each before its manifest.
fn session_backups(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut files = backup_files(dir);
    files.retain(|f| {
        f.strip_prefix(dir)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("session-")
    });
    files.sort();
    files
}

/// After founding again: alice's session of before is over and she signs in with her passkey, the
/// app waits for its backup, and once restored holds its data and takes writes.
async fn alice_and_her_app_come_back(
    new: &Cluster,
    alice: &Client,
    pk: &mut SoftAuthenticator,
    kv: &str,
    expect: &[(&str, &str)],
) {
    let cl = new.client(0);
    is_over(new, &alice.session().await.unwrap()).await;
    let _s = cl.sign_in(pk).await.unwrap();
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
    // Below the version of compressed system backups: the test seals a snapshot file's manifest.
    let mut old = Cluster::start_with(3, |config| {
        testing::advertise_cluster_version(&config.public_url, Some("1.0.18"));
    })
    .await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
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

    // The store's newest system backup is far ahead of where the new cluster's log starts.
    let key = old_key(store.path());
    let system = calimero_node::backup::SYSTEM;
    let newest =
        calimero_node::backup::find_newest(store.path(), &key, system, |_, _| true).unwrap();
    let mut ahead = newest.manifest.clone().unwrap();
    ahead.index += 1_000_000;
    assert!(calimero_node::backup::write(store.path(), &key, &newest.path, &ahead).unwrap());

    let new = found_again(&name, store.path()).await;
    let founder = &new.nodes[0].as_ref().unwrap().node;
    assert_eq!(founder.cluster_key(), &old_key(store.path()));
    let _own = founder.backup_everything().await.unwrap();
    let own = founder.config.backup_dir.clone().unwrap();
    let own = calimero_node::backup::find_newest(&own, &key, system, |_, _| true).unwrap();
    assert!(
        own.index < ahead.index,
        "the new cluster's own system backup"
    );
    let founding = founder.founding_id().unwrap();
    alice_and_her_app_come_back(&new, &alice, &mut pk, &kv, &[("a", "1"), ("b", "2")]).await;
    for r in new.nodes.iter().flatten() {
        assert_eq!(
            r.node.founding_id().unwrap(),
            founding,
            "an app's restore keeps it"
        );
    }
}

/// Wait until `founder` seeded the system group and its log holds the cluster version that brings
/// founding ids.
async fn brings_founding_ids(founder: &calimero_node::Node) {
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the cluster is founded at the version that brings founding ids",
        || {
            founder
                .sys(|s| !s.accounts.records.is_empty() && s.cluster_brings(Feature::ProvenHistory))
        },
    )
    .await;
}

/// A one-node cluster with one account, and the id of its founding.
async fn first_founded(configure: impl Fn(&mut calimero_node::Config)) -> (Cluster, String) {
    let old = Cluster::start_with(1, configure).await;
    let _account = signed_up(&old, 0, "alice").await;
    let founding = old.nodes[0].as_ref().unwrap().node.founding_id().unwrap();
    (old, founding)
}

/// Each founding from one backup has an id of its own, which a restart keeps; the first founding's
/// is made from the cluster key.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_founding_of_a_cluster_has_an_id_of_its_own() {
    let (mut old, first) = first_founded(|_| {}).await;
    let (name, store) = backed_up_and_stopped(&mut old).await;
    let key = old_key(store.path());
    assert_eq!(first, calimero_node::backup::first_founding(&key));
    let mut ids = vec![first];
    for _ in 0..2 {
        let data = tempfile::tempdir().unwrap();
        let mut config = founder_config(&name, store.path(), data.path());
        config.backup_dir = None;
        let founder = calimero_node::run(config.clone()).await.unwrap();
        brings_founding_ids(&founder.node).await;
        let id = founder.node.founding_id().unwrap();
        assert_eq!(id.len(), 32, "{id}");
        assert!(!ids.contains(&id), "{id} is another founding's: {ids:?}");
        founder.stop().await;
        config.bootstrap = false;
        config.restore_from = None;
        let again = calimero_node::run(config).await.unwrap();
        assert_eq!(again.node.founding_id().unwrap(), id, "a restart keeps it");
        again.stop().await;
        ids.push(id);
    }
}

/// The files under `dir`, hidden ones too, and what each holds.
fn files_under(dir: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(files_under(&path));
        } else {
            let bytes = std::fs::read(&path).unwrap();
            let _new = files.insert(path, bytes);
        }
    }
    files
}

/// What `GET /health` of node `i` tells anyone.
async fn health_of(c: &Cluster, i: usize) -> Value {
    c.client(i).public().health().await.map(wire).unwrap()
}

/// What `GET /ops/status` tells the operator of the last founding from backups, once `GET /health`
/// tells anyone the same: it follows the state, a moment later.
async fn founded_again_as_told(c: &Cluster) -> Value {
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let status = ops.ops().status(None, None).await.map(wire).unwrap();
    let told = status["foundedAgain"].clone();
    health_tells(c, 0, &told).await;
    told
}

/// Waits until `GET /health` of node `i` tells `told` of the last founding.
async fn health_tells(c: &Cluster, i: usize, told: &Value) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let health = health_of(c, i).await;
        if health["foundedAgain"] == *told {
            return;
        }
        let in_time = tokio::time::Instant::now() < deadline;
        assert!(in_time, "node {i} tells {health}, not {told}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A node that took the state of a cluster founded again by snapshot tells of the founding too, and
/// does so from its disk when it starts again with no other node to hear from.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_joined_a_cluster_founded_again_says_so_also_after_a_restart() {
    let (mut lost, _id) = first_founded(|_| {}).await;
    let (name, store) = backed_up_and_stopped(&mut lost).await;
    let mut new = Cluster::start_with(3, |config| restored(config, &name, store.path())).await;
    let told = founded_again_as_told(&new).await;
    assert!(told["at"].is_u64(), "{told}");
    health_tells(&new, 2, &told).await;

    for i in 0..3 {
        new.stop(i).await;
    }
    new.restart(2).await;
    let health = health_of(&new, 2).await;
    assert_eq!(health["foundedAgain"], told, "{health}");
}

/// Anyone can read that a cluster was founded again, when, and from a backup of when;
/// each founding replaces both times. The backups it is founded from may lie in a hidden folder of
/// the new cluster's own backup directory, which its backups leave as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_founded_again_says_so_and_leaves_a_hidden_folder_of_its_backups_alone() {
    let (mut lost, _id) = first_founded(|_| {}).await;
    assert_eq!(founded_again_as_told(&lost).await, Value::Null);
    let mut before = (0, 0);
    for _ in 0..2 {
        let (name, store) = backed_up_and_stopped(&mut lost).await;
        let key = old_key(store.path());
        let system = calimero_node::backup::SYSTEM;
        let newest =
            calimero_node::backup::find_newest(store.path(), &key, system, |_, _| true).unwrap();
        let written_at = newest.manifest.unwrap().written_at;
        next_second().await;

        let disk = tempfile::tempdir().unwrap();
        let hidden = disk.path().join(".restore");
        collect(store.path(), &hidden);
        let brought = files_under(&hidden);
        let started = calimero_node::types::now_secs();
        let new = Cluster::start_with(1, |config| {
            restored(config, &name, &hidden);
            config.backup_dir = Some(disk.path().to_owned());
        })
        .await;
        let told = founded_again_as_told(&new).await;
        let (at, backup_at) = (told["at"].as_u64(), told["backupAt"].as_u64());
        assert_eq!(backup_at, Some(written_at), "{told}");
        assert!(at >= Some(started), "{told}, started at {started}");
        let now = (at.unwrap(), written_at);
        assert!(now.0 > before.0 && now.1 > before.1, "{now:?}, {before:?}");
        before = now;

        let node = &new.nodes[0].as_ref().unwrap().node;
        for _ in 0..2 {
            let report = node.backup_everything().await.unwrap();
            assert!(report.unreadable.is_empty(), "{report:?}");
        }
        assert!(disk.path().join(system).is_dir(), "it backs itself up");
        assert!(files_under(&hidden) == brought, "the hidden folder changed");
        // The next founding is from its own backups alone.
        std::fs::remove_dir_all(&hidden).unwrap();
        lost = new;
        let _kept = disk.keep();
    }
}

/// Below the cluster version that brings them a cluster founded again answers its first
/// founding's id, and the one it drew once that version is logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founding_answers_its_own_id_from_its_cluster_version_on() {
    use calimero_node::testing::advertise_cluster_version;
    let below = |config: &mut calimero_node::Config| {
        advertise_cluster_version(&config.public_url, Some("1.0.15"));
    };
    let (mut old, first) = first_founded(below).await;
    let (name, store) = backed_up_and_stopped(&mut old).await;
    let data = tempfile::tempdir().unwrap();
    let mut config = founder_config(&name, store.path(), data.path());
    config.backup_dir = None;
    below(&mut config);
    let founder = calimero_node::run(config.clone()).await.unwrap();
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the cluster is founded again",
        || !account_names(&founder.node).is_empty(),
    )
    .await;
    assert_eq!(founder.node.founding_id().unwrap(), first);
    advertise_cluster_version(&config.public_url, None);
    brings_founding_ids(&founder.node).await;
    assert_ne!(founder.node.founding_id().unwrap(), first);
    founder.stop().await;
}

/// After a founding an app is restored while others still wait for their backups, one of them in
/// another organization than it was made in; then those come back too, and a new app is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn apps_come_back_and_are_made_after_a_founding() {
    let mut old = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let first = deploy(&alice, "first").await;
    let second = deploy(&alice, "second").await;
    let moved = deploy(&alice, "moved").await;
    let _i = set(&alice, &second, "a", "1").await;
    let acme = alice.orgs().create("Acme", None, None).await;
    let acme = acme.map(wire).unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _moved = (alice.apps())
        .app_move(&moved, &acme, Some(false), Some(&mut pk))
        .await
        .unwrap();
    harness::poll::until(EVENTUALLY, "every node holds the move", || {
        let mut nodes = old.nodes.iter().flatten();
        nodes.all(|r| r.node.sys(|s| s.apps.records[&moved].org == acme))
    })
    .await;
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
    let cl = new.client(0);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    let out = restore(&new, 0, &second, json!({})).await.unwrap();
    let group = out["group"].as_u64().unwrap();
    for i in 0..3 {
        restore_finished_on(&new, i, &second, group).await;
        let held = |app| {
            new.nodes[i]
                .as_ref()
                .unwrap()
                .node
                .sys(|s| s.apps.records[app].group)
        };
        let others = [held(&first), held(&moved)];
        assert!(others.iter().all(|g| *g < group), "{others:?} {group}");
    }

    // It is backed up under its group, and every replica keeps its copy.
    let (at, _name) = back_up(&new, &second).await;
    let key = new.nodes[at].as_ref().unwrap().node.cluster_key();
    let of_it = |g, _: &str| g == group;
    let _found =
        calimero_node::backup::find_newest(&backup_dir(&new, at), key, &second, of_it).unwrap();
    let index = set(&cl, &second, "b", "2").await;
    for i in 0..3 {
        assert_eq!(on_replica(&new, i, &cl, &second, "a", index).await, "1");
    }
    // The other two come back beside it, and a new app is made.
    for app in [&first, &moved] {
        let _out = restore(&new, 0, app, json!({})).await.unwrap();
    }
    let node = &new.nodes[0].as_ref().unwrap().node;
    let (org, bundle) = node.sys(|s| {
        let app = &s.apps.records[&first];
        (app.org.clone(), app.bundle.clone())
    });
    let made = json!({ "name": "made", "org": org, "bundle": bundle });
    let _made = cl.apps().create(typed(made)).await.unwrap();
    harness::poll::until(EVENTUALLY, "root holds the new app", || {
        node.sys(|s| s.apps.records.len() == 4)
    })
    .await;
    let groups: Vec<u64> = node.sys(|s| s.apps.records.values().map(|a| a.group).collect());
    let apart: std::collections::BTreeSet<u64> = groups.iter().copied().collect();
    assert_eq!(apart.len(), 4, "{groups:?}");
}

/// A founder that formed its system group and stopped before it seeded it (here a node of the
/// cluster backed up still answered) founds the cluster again when it restarts with its flags.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founding_from_backups_goes_on_after_a_restart() {
    let mut old = Cluster::start_dense(1).await;
    let (_alice, _pk) = signed_up(&old, 0, "alice").await;
    let store = tempfile::tempdir().unwrap();
    let node = &old.nodes[0].as_ref().unwrap().node;
    let _n = node.backup().await.unwrap();
    let key = *node.cluster_key();
    collect(&backup_dir(&old, 0), store.path());

    let dir = tempfile::tempdir().unwrap();
    let url = format!("http://127.0.0.1:{}/", harness::free_port());
    let mut config = harness::node_config(1, &[(1, url)].into(), dir.path());
    config.cluster.clone_from(&old.name);
    config.restore_from = Some(store.path().to_owned());
    let founder = calimero_node::run(config.clone()).await.unwrap();
    harness::poll::until(Duration::from_secs(60), "the founder leads", || {
        founder.node.system.status().is_leader
    })
    .await;
    // Longer than a pass (500 ms) and the probe of the old node take.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(founder.node.sys(|s| s.accounts.records.is_empty()));
    founder.stop().await;
    old.stop(0).await;

    let founder = calimero_node::run(config).await.unwrap();
    harness::poll::until(Duration::from_secs(60), "alice is back", || {
        founder.node.sys(|s| s.accounts.records.len() == 1)
    })
    .await;
    assert_eq!(founder.node.cluster_key(), &key);
}

/// The newest system backup in `store`, by its file name.
fn newest_system_backup(store: &std::path::Path) -> String {
    newest_backup(store, "system")
}

/// The backup of `subject` at the highest index in `store`, by its file name.
fn newest_backup(store: &std::path::Path, subject: &str) -> String {
    let mut names: Vec<String> = std::fs::read_dir(store.join(subject))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".snap"))
        .collect();
    names.sort();
    names.pop().expect("a backup")
}

/// The configuration of a node, the only one of cluster `name`, that founds it again from `store`.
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
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "it founded the cluster, or says why not",
        || {
            founder.node.founding().unwrap() == Some(Founding::Founded)
                || calimero_node::testing::founding_warning(data.path()).is_some()
        },
    )
    .await;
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
/// id: a second founding from both clusters' backups takes neither the first's nor the second's
/// until the ones not wanted are moved away.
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
    })
    .await;
    let _late = signed_up(&second, 0, "late").await;
    let node = &second.nodes[0].as_ref().unwrap().node;
    let _report = node.backup_everything().await.unwrap();
    collect(&backup_dir(&second, 0), store.path());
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
/// the files are whole or gone. Files not named as backups are passed over, and an earlier release's
/// backups of the session groups, good or not. The apps' code is written once every group's backup
/// is read.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_is_not_founded_again_while_a_backup_is_not_good() {
    let mut old = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&old, 0, "alice").await;
    // Exchanged once, so a session group holds what root does not: the token rotated out.
    let _second = alice.refresh().await.unwrap();
    let kv = deploy(&alice, "kv").await;
    let node = &old.nodes[0].as_ref().unwrap().node;
    let _report = node.backup_everything().await.unwrap();
    node.back_up_sessions().await.unwrap();
    let (org, code) = node.sys(|s| {
        let app = &s.apps.records[&kv];
        (app.org.clone(), app.bundle.clone())
    });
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
    let (sessions, tenant) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let set_aside = |subject: &str, aside: &std::path::Path| {
        let dir = store.path().join(subject);
        std::fs::write(dir.join("zz.snap"), b"no backup").unwrap();
        std::fs::create_dir(aside.join(subject)).unwrap();
        for entry in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
            if entry.path().extension().is_some_and(|x| x == "manifest") {
                let to = aside.join(subject).join(entry.file_name());
                std::fs::rename(entry.path(), to).unwrap();
            }
        }
    };
    for k in 0..calimero_node::system::shard::SESSION_SHARDS {
        set_aside(&format!("session-{k}"), sessions.path());
    }
    set_aside(&format!("tenant-{org}"), tenant.path());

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
    let told = async || {
        let url = format!("http://{}/", founder.addr);
        let ops = Client::connect(
            &url,
            Policy {
                allow_mock: true,
                ..Policy::default()
            },
        )
        .unwrap();
        ops.use_api_key("ops-secret").await;
        let status = wire(ops.ops().status(None, None).await.unwrap());
        status.get("foundingError").cloned()
    };
    let why = "BAD_BACKUP: a backup is not good, or it is not clear which is the newest";
    assert_eq!(told().await, Some(json!(why)));
    let e = founder.node.backup().await.unwrap_err();
    assert!(e.to_string().contains("holds no cluster yet"), "{e:#}");

    // It says what is wrong now, however lately the log warned.
    let away = data.path().join("away");
    std::fs::rename(&system, &away).unwrap();
    founder.node.reconcile().await;
    let why = "BACKUP_NOT_FOUND: a backup is missing";
    assert_eq!(told().await, Some(json!(why)));
    std::fs::rename(&away, &system).unwrap();

    std::fs::remove_file(&unsealed).unwrap();
    founder.node.reconcile().await;
    assert_eq!(account_names(&founder.node), Vec::<String>::new());
    let written = founder.node.engine.get_blob(&code).unwrap();
    assert!(written.is_none(), "code before the organization's backup");

    collect(tenant.path(), store.path());
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the cluster is founded",
        || founder.node.founding().unwrap() == Some(Founding::Founded),
    )
    .await;
    founder.node.reconcile().await;
    assert_eq!(told().await, None);
    assert_eq!(
        account_names(&founder.node),
        ["alice", "bob"],
        "founded from the newest backup"
    );
    assert!(founder.node.engine.get_blob(&code).unwrap().is_some());
    let report = founder.node.backup().await.unwrap();
    assert!(report.written > 0, "founded, it backs up again: {report:?}");
    assert!(holds_no_session(&founder.node));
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
    assert_eq!(
        accounts_founded(&name, store.path()).await,
        ["alice", "bob"]
    );
}

/// A cluster founded again from a system backup of before an app was restored: the app comes back
/// from the backup written last, of the group the system backup does not know yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_founded_from_an_older_system_backup_takes_an_apps_last_backup() {
    let mut old = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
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
    alice_and_her_app_come_back(&new, &alice, &mut pk, &kv, &[("a", "1")]).await;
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
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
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
    old.crash(1).await;
    old.crash(2).await;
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
    alice_and_her_app_come_back(&new, &alice, &mut pk, &kv, &[("a", "1"), ("b", "2")]).await;
}

/// Holds or releases one step of a group on the node with that data directory.
type Hold = fn(&std::path::Path, u64);

/// Releases a held step also when a test fails there: the process never ends while one is held.
struct LetGo(std::path::PathBuf, Hold);

impl Drop for LetGo {
    fn drop(&mut self) {
        (self.1)(&self.0, SYSTEM_GROUP);
    }
}

/// A cluster founded again reaches every founding node with the state it was backed up with, and
/// its organizations with their pending invites, also when putting the state in place waits or
/// fails at the step `hold` names: until it is in place nobody joins. With `second_start` the founder is stopped
/// there and started again.
async fn every_founding_node_has_the_restored_state(hold: Hold, release: Hold, second_start: bool) {
    let mut old = Cluster::start_dense(1).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let org = home_org(&alice).await;
    let invite = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let store = tempfile::tempdir().unwrap();
    let _n = (old.nodes[0].as_ref().unwrap().node.backup().await).unwrap();
    collect(&backup_dir(&old, 0), store.path());
    old.stop(0).await;

    let peers: std::collections::BTreeMap<u64, String> = (1..=3)
        .map(|id| (id, format!("http://127.0.0.1:{}/", harness::free_port())))
        .collect();
    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let config = |id: u64| {
        let mut config = harness::node_config(id, &peers, dirs[id as usize - 1].path());
        config.cluster.clone_from(&old.name);
        config.restore_from = (id == 1).then(|| store.path().to_owned());
        config
    };
    let restored = |n: &calimero_node::Node| n.sys(|s| s.accounts.records.len() == 1);

    let at = dirs[0].path();
    let _let_go = LetGo(at.to_owned(), release);
    hold(at, SYSTEM_GROUP);
    let mut founder = calimero_node::run(config(1)).await.unwrap();
    harness::poll::until(Duration::from_secs(60), "the state is switched in", || {
        restored(&founder.node)
    })
    .await;
    let (second, third) =
        tokio::join!(calimero_node::run(config(2)), calimero_node::run(config(3)));
    let others = [second.unwrap(), third.unwrap()];
    // Several passes (one each 500 ms), with both nodes there to be added.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let status = founder.node.system.status();
    assert_eq!(status.voters, [1], "{status:?}");
    assert!(status.learners.is_empty(), "{status:?}");
    if second_start {
        stop_at_a_held_step(founder, at, release).await;
        // The state switched in is all it needs.
        std::fs::remove_dir_all(store.path()).unwrap();
        founder = calimero_node::run(config(1)).await.unwrap();
    } else {
        release(at, SYSTEM_GROUP);
    }
    harness::poll::until(Duration::from_secs(60), "every node has it", || {
        others.iter().all(|n| restored(&n.node)) && founder.node.system.status().voters.len() == 3
    })
    .await;

    let policy = calimero_client::Policy {
        allow_mock: true,
        ..calimero_client::Policy::default()
    };
    let bob = Client::connect(&peers[&2], policy).unwrap();
    let mut pk = calimero_identity::testing::SoftAuthenticator::new("localhost", harness::ORIGIN);
    let mut joined = Err(String::new());
    for _ in 0..100 {
        joined = match bob.sign_up_invited(&mut pk, "bob", Some(&invite)).await {
            Ok(_) => Ok(()),
            Err(e) => Err(e.to_string()),
        };
        if joined.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    joined.expect("bob signs up with the invite made before the backup");
    for n in others.into_iter().chain([founder]) {
        n.stop().await;
    }
}

/// Stop `founder`, a step of whose system group is held: that step keeps the store open, so it is
/// released while the node stops.
async fn stop_at_a_held_step(founder: calimero_node::Running, at: &std::path::Path, release: Hold) {
    let let_go = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        release(at, SYSTEM_GROUP);
    };
    let ((), ()) = tokio::join!(founder.stop(), let_go);
}

const HOLD_SWITCHED_IN: Hold = |dir, _| testing::cut_founding(dir, Some(("switched in", false)));
const FAIL_SWITCHED_IN: Hold = |dir, _| testing::cut_founding(dir, Some(("switched in", true)));
const END_CUT: Hold = |dir, _| testing::cut_founding(dir, None);
/// The snapshot of the state is written, and not served yet.
const HOLD_SNAPSHOT: Hold = |dir, group| hold_build(dir, group, BuildPoint::Record);

/// Not only once the next entry is applied, which waits until the state is handed on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_says_that_it_founded_again_once_the_state_is_switched_in() {
    let (mut lost, _id) = first_founded(|_| {}).await;
    let (name, store) = backed_up_and_stopped(&mut lost).await;
    let data = tempfile::tempdir().unwrap();
    let config = founder_config(&name, store.path(), data.path());
    let _let_go = LetGo(data.path().to_owned(), END_CUT);
    HOLD_SWITCHED_IN(data.path(), SYSTEM_GROUP);
    let policy = calimero_client::Policy {
        allow_mock: true,
        ..calimero_client::Policy::default()
    };
    let anyone = Client::connect(&config.public_url, policy).unwrap();
    let founder = calimero_node::run(config).await.unwrap();
    harness::poll::until(EVENTUALLY, "the state is switched in", || {
        founder.node.sys(|s| s.founded_again.is_some())
    })
    .await;
    // Longer than a pass (500 ms) takes.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let health = anyone.public().health().await.map(wire).unwrap();
    assert!(health["foundedAgain"]["at"].is_u64(), "{health}");
    END_CUT(data.path(), SYSTEM_GROUP);
    founder.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restored_state_reaches_every_node_after_a_stop_once_switched_in() {
    every_founding_node_has_the_restored_state(HOLD_SWITCHED_IN, END_CUT, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restored_state_reaches_every_node_after_a_stop_once_its_snapshot_is_written() {
    every_founding_node_has_the_restored_state(HOLD_SNAPSHOT, release_build, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restored_state_reaches_every_node_after_a_pass_that_failed() {
    every_founding_node_has_the_restored_state(FAIL_SWITCHED_IN, END_CUT, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restored_state_reaches_every_node_once_its_snapshot_is_served() {
    every_founding_node_has_the_restored_state(HOLD_SNAPSHOT, release_build, false).await;
}

/// A cluster founded again from backups, held before its organization's restore.
struct HeldRestore {
    store: tempfile::TempDir,
    peers: std::collections::BTreeMap<u64, String>,
    dirs: [tempfile::TempDir; 3],
    founder: calimero_node::Running,
    /// The founder's without the backups.
    config: calimero_node::Config,
    others: [calimero_node::Running; 2],
    /// A write of the organization made before the backup.
    used: SystemCmd,
    /// An invite to the organization made before the backup.
    invite: String,
    org: String,
    /// When its last operator's statement was taken.
    time: u64,
}

/// `org`'s state in its own group, as `node` holds it.
fn tenant_state(node: &calimero_node::node::Node, org: &str) -> SystemState {
    let name = format!("tenant:{org}");
    let states = node.system_family_states();
    let held = states.into_iter().find(|(n, _)| *n == name);
    held.map(|(_, state)| state).unwrap_or_default()
}

async fn held_before_its_restore() -> HeldRestore {
    use calimero_node::proof::{Consent, Statement};
    use calimero_node::system::OrgSettings;
    let mut old = Cluster::start_dense(1).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let org = home_org(&alice).await;
    let invite = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let settings = OrgSettings {
        allow_guests: Some(false),
        ..OrgSettings::default()
    };
    let statement = Statement::new(
        &format!("org:{org}"),
        "__set_org_settings",
        &serde_json::to_value(&settings).unwrap(),
    );
    let consent = Consent {
        assertion: pk.assert(&statement.challenge().unwrap()),
        statement,
        at: 0,
    };
    let used = SystemCmd::SetOrgSettings {
        org: org.clone(),
        settings,
        actor: alice.auth().me().await.map(wire).unwrap()["accountId"]
            .as_str()
            .unwrap()
            .to_owned(),
        consent: serde_json::to_value(consent).unwrap(),
    };
    let node = old.nodes[0].as_ref().unwrap().node.clone();
    let _set = node.sys_write(&used).await.unwrap();
    // An operator's statement about an app moves its organization's time.
    let app = deploy(&alice, "kv").await;
    let args = node.sys(|s| s.app_statement(&app, json!({ "replicas": [1] })));
    let proof = signed(&node, &app, "__set_replicas", &args);
    let begins = MoveStep::Begin {
        org: org.clone(),
        epoch: 0,
    };
    move_write(&node, &app, &[1], begins, &proof).await;
    let time = tenant_state(&node, &org).operator_time;
    assert!(*time > 0);
    let store = tempfile::tempdir().unwrap();
    let _n = node.backup().await.unwrap();
    drop(node);
    collect(&backup_dir(&old, 0), store.path());
    old.stop(0).await;

    let peers: std::collections::BTreeMap<u64, String> = (1..=3)
        .map(|id| (id, format!("http://127.0.0.1:{}/", harness::free_port())))
        .collect();
    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let config = |id: u64| {
        let mut config = harness::node_config(id, &peers, dirs[id as usize - 1].path());
        config.cluster.clone_from(&old.name);
        config
    };
    testing::cut_founding(dirs[0].path(), Some(("tenant restore", true)));
    let mut from_backups = config(1);
    from_backups.restore_from = Some(store.path().to_owned());
    let founder = calimero_node::run(from_backups).await.unwrap();
    let (second, third) =
        tokio::join!(calimero_node::run(config(2)), calimero_node::run(config(3)));
    let others = [second.unwrap(), third.unwrap()];
    harness::poll::until(Duration::from_secs(60), "every node has the state", || {
        others
            .iter()
            .all(|n| n.node.sys(|s| s.accounts.records.len() == 1))
    })
    .await;
    HeldRestore {
        config: config(1),
        store,
        peers,
        dirs,
        founder,
        others,
        used,
        invite,
        org,
        time: *time,
    }
}

/// An organization of a cluster founded again takes changes once all of its state is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_takes_changes_once_its_state_is_back() {
    let held = held_before_its_restore().await;
    let write = |n: &calimero_node::Running| {
        let node = Arc::clone(&n.node);
        let used = held.used.clone();
        async move {
            let started = std::time::Instant::now();
            (node.sys_write(&used).await, started.elapsed())
        }
    };
    let [second, third] = &held.others;
    let answers = tokio::join!(write(&held.founder), write(second), write(third));
    for (id, (taken, waited)) in (1..).zip([answers.0, answers.1, answers.2]) {
        assert!(taken.is_err(), "node {id}: {taken:?}");
        // Long enough for another node to form the group in the founder's place.
        assert!(waited > Duration::from_secs(8), "node {id}: {waited:?}");
    }
}

/// A founder stopped before an organization's restore brings its state
/// back without the backups, however many writes it takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_stopped_before_an_organizations_restore_ends_it_without_the_backups() {
    let HeldRestore {
        store,
        peers,
        dirs,
        founder,
        config,
        others: _others,
        used,
        invite,
        org,
        time,
    } = held_before_its_restore().await;
    founder.stop().await;
    std::fs::remove_dir_all(store.path()).unwrap();

    testing::cut_founding(dirs[0].path(), None);
    // Its two writes together take longer than one write may.
    let pause = calimero_node::node::SYSTEM_WRITE_TIMEOUT * 3 / 5;
    testing::slow_tenant_restore(dirs[0].path(), pause);
    let founder = calimero_node::run(config).await.unwrap();
    // The organization's group holds the cluster version before anything of the organization.
    let version = founder.node.sys(|s| (*s.cluster_version).clone());
    assert!(version.is_some());
    let first = harness::poll::found(EVENTUALLY, "its restore begins", || {
        let state = tenant_state(&founder.node, &org);
        (!state.orgs.invites.is_empty()).then_some(state)
    })
    .await;
    assert!(!first.orgs.records.contains_key(&org));
    assert_eq!(*first.cluster_version, version);
    let policy = calimero_client::Policy {
        allow_mock: true,
        ..calimero_client::Policy::default()
    };
    let bob = Client::connect(&peers[&2], policy).unwrap();
    let mut bob_pk =
        calimero_identity::testing::SoftAuthenticator::new("localhost", harness::ORIGIN);
    let mut joined = Err(String::new());
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(90) {
        joined = match bob.sign_up_invited(&mut bob_pk, "bob", Some(&invite)).await {
            Ok(_) => Ok(()),
            Err(e) => Err(e.to_string()),
        };
        if joined.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    joined.expect("bob signs up with the invite made before the backup");
    let e = founder.node.sys_write(&used).await.unwrap_err();
    assert!(e.message.contains("used already"), "{e:?}");
    // What the operator signed before the backup has expired by the time it had there.
    assert_eq!(*tenant_state(&founder.node, &org).operator_time, time);
}

/// A node behind the system backups in its directory writes nothing there, and backs up once it
/// caught up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_its_backups_backs_up_once_it_caught_up() {
    let c = Cluster::start_dense(3).await;
    let _alice = signed_up(&c, 0, "alice").await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let system = calimero_node::node::SYSTEM_GROUP;
    let ahead = harness::poll::found(harness::poll::EVENTUALLY, "a leader", || {
        (0..3).find(|i| node(*i).system.status().is_leader)
    })
    .await;
    let behind = (ahead + 1) % 3;
    calimero_node::testing::hold_raft(&c.urls[behind], system, true);
    let _null = node(ahead).sys_write(&no_op()).await.unwrap();
    let _written = node(ahead).backup_everything().await.unwrap();
    let dir = backup_dir(&c, behind);
    collect(&backup_dir(&c, ahead), &dir);
    let before = backup_files(&dir).len();
    let e = node(behind).backup_everything().await.unwrap_err();
    assert!(e.to_string().contains("still catching up"), "{e:#}");
    assert_eq!(backup_files(&dir).len(), before);

    calimero_node::testing::hold_raft(&c.urls[behind], system, false);
    let started = std::time::Instant::now();
    while let Err(e) = node(behind).backup_everything().await {
        assert!(started.elapsed() < harness::poll::EVENTUALLY, "{e:#}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A system command that changes nothing.
pub(crate) fn no_op() -> SystemCmd {
    SystemCmd::UnbindInvite {
        invite_key: "none".to_owned(),
        org: "none".to_owned(),
    }
}

/// A cluster founded again that keeps its old backup directory backs up into it once its system
/// group is past the backups there. Where it is not clear which of an app's backups is the newest,
/// a restore names both and takes only the one it is given. A group whose newest backup is not clear is said
/// to be so, and stops another founding.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_names_the_backups_where_the_newest_is_not_clear() {
    let mut old = Cluster::start(1).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let _i = set(&alice, &kv, "a", "first").await;
    // Her organization's group goes further than in the next cluster.
    let org = home_org(&alice).await;
    for n in 0..30 {
        let about = json!({ "logo": n.to_string() });
        let _set = alice.orgs().metadata(&org, about).await.unwrap();
    }
    let node = &old.nodes[0].as_ref().unwrap().node;
    let _report = node.backup_everything().await.unwrap();
    let (store, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    collect(&backup_dir(&old, 0), store.path());
    next_second().await;
    let before = restore(&old, 0, &kv, json!({})).await.unwrap();
    for n in 0..30 {
        let _i = set(&alice, &kv, "a", &format!("old{n}")).await;
    }
    let _report = node.backup_everything().await.unwrap();
    let past = node.system.applied();
    node.back_up_sessions().await.unwrap();
    collect(&backup_dir(&old, 0), kept.path());
    let names = || -> std::collections::BTreeSet<String> {
        let files = std::fs::read_dir(kept.path().join(&kv)).unwrap();
        let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
        names.filter(|f| f.ends_with(".snap")).collect()
    };
    let old_names = names();
    let name = old.name.clone();
    old.stop(0).await;
    next_second().await;

    let mut new = Cluster::start_with(1, |config| {
        config.cluster.clone_from(&name);
        config.restore_from = Some(store.path().to_owned());
        config.backup_dir = Some(kept.path().to_owned());
    })
    .await;
    let cl = new.client(0);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    let again = restore(&new, 0, &kv, json!({})).await.unwrap();
    assert_eq!(again["group"], before["group"], "{again}");
    let _i = set(&cl, &kv, "a", "new").await;
    let node = &new.nodes[0].as_ref().unwrap().node;
    let e = node.backup_everything().await.unwrap_err();
    assert!(e.to_string().contains("give this node a new one"), "{e:#}");
    assert!(!session_backups(kept.path()).is_empty(), "another's: kept");
    while node.system.applied() <= past {
        let _null = node.sys_write(&no_op()).await.unwrap();
    }
    let _report = node.backup_everything().await.unwrap();
    let highest = newest_backup(kept.path(), &kv);
    let groups = ops_at(&new, 0).await.ops().groups(None, None).await;
    let groups = groups.map(wire).unwrap();
    let mut items = groups["items"].as_array().unwrap().iter();
    assert!(
        items.any(|g| g["backup"]["reason"] == "unclear"),
        "{groups}"
    );

    let since = names().difference(&old_names).next().unwrap().clone();
    let e = restore(&new, 0, &kv, json!({})).await.unwrap_err();
    assert_eq!(e.code(), Some("BAD_BACKUP"), "{e}");
    let named = e.to_string();
    assert!(
        named.contains(&highest) && named.contains(&since),
        "{named}"
    );
    let _out = restore(&new, 0, &kv, json!({ "backup": since }))
        .await
        .unwrap();
    let index = set(&cl, &kv, "b", "1").await;
    assert_eq!(on_replica(&new, 0, &cl, &kv, "a", index).await, "new");
    new.stop(0).await;

    let data = tempfile::tempdir().unwrap();
    let founder = calimero_node::run(founder_config(&name, kept.path(), data.path()));
    let founder = founder.await.unwrap();
    let why = harness::poll::found(harness::poll::EVENTUALLY, "it says why not", || {
        calimero_node::testing::founding_warning(data.path())
    })
    .await;
    assert!(
        why.contains("does not say which backup is the newest"),
        "{why}"
    );
    assert!(account_names(&founder.node).is_empty());
    founder.stop().await;
}

/// A cluster founded again from its backups keeps what only an organization's
/// tenant group held, and no session: an invite made before the backup is redeemed after it, and
/// neither a refresh token already exchanged before the backup nor the one it was exchanged for
/// opens a session
/// ([design note](https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md),
/// "snapshots, backup, recovery").
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_founded_again_keeps_invites_and_ends_every_session() {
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
    let about = json!({ "logo": "acme.svg" });
    let _set = (alice.orgs())
        .metadata(&org, about.clone())
        .await
        .map(wire)
        .unwrap();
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

    let read = bob.orgs().get(&org, None, None).await.map(wire).unwrap();
    assert_eq!(read["metadata"], about, "{read}");

    is_over(&new, &first).await;
    is_over(&new, &alice.session().await.unwrap()).await;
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

/// A restore takes the place of a move cut short, also through a node that still joins the app's
/// group, whose copy is empty: the app is on the nodes its record names, each with what the backup
/// holds, and no move is under way.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_takes_the_place_of_a_move_cut_short() {
    let c = Cluster::start_dense(4).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    for through in ["its leader", "a node that joins"] {
        let (kv, leader, name, on) = cut_a_move_short(&c, &alice).await;
        let (at, body) = if through == "its leader" {
            (leader, json!({ "backup": name }))
        } else {
            let joins = (0..4).find(|i| !on.contains(&(*i as u64 + 1))).unwrap();
            let node = &c.nodes[joins].as_ref().unwrap().node;
            let empty = || (node.hosted_even_empty(&kv)).is_some_and(|g| g.applied() == 0);
            crate::harness::poll::until(crate::harness::poll::EVENTUALLY, "it joins", empty).await;
            let to = backup_dir(&c, joins).join(&kv);
            std::fs::create_dir_all(&to).unwrap();
            for file in [name.clone(), format!("{name}.manifest")] {
                let from = backup_dir(&c, leader).join(&kv).join(&file);
                let _bytes = std::fs::copy(from, to.join(file)).unwrap();
            }
            (joins, json!({}))
        };

        let out = restore(&c, at, &kv, body).await;
        let out = out.unwrap_or_else(|e| panic!("through {through}: {e}"));
        let voters = &out["status"]["voters"];
        assert_eq!(voters, &json!([1, 2, 3, 4]), "through {through}: {out}");
        let node = &c.nodes[at].as_ref().unwrap().node;
        let now = node.sys(|s| s.apps.records[&kv].clone());
        let is = (now.replicas.len(), now.moving, now.restore);
        assert_eq!(is, (4, None, None), "through {through}");
        let index = set(&alice, &kv, "b", "2").await;
        for i in 0..4 {
            let restored = on_replica(&c, i, &alice, &kv, "a", index).await;
            assert_eq!(restored, json!("1"), "through {through}, node {i}");
        }
    }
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

/// `client`'s refresh, asked again while its node answers `503`: it has not caught up yet.
pub(crate) async fn refresh_caught_up(
    client: &Client,
) -> Result<calimero_client::Session, calimero_client::Error> {
    for _ in 0..100 {
        match client.refresh().await {
            Err(e) if e.to_string().starts_with("503") => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            answered => return answered,
        }
    }
    client.refresh().await
}

/// Back up the only node of `c` and stop it: the cluster's name and its backups.
async fn backed_up_and_stopped(c: &mut Cluster) -> (String, tempfile::TempDir) {
    let node = Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let _report = node.backup_everything().await.unwrap();
    let store = tempfile::tempdir().unwrap();
    collect(&backup_dir(c, 0), store.path());
    let name = node.config.cluster.clone();
    drop(node);
    c.stop(0).await;
    (name, store)
}

/// [`backed_up_and_stopped`], for a cluster that root holds the sessions of once it is founded
/// again: what an earlier release founded.
async fn backed_up_with_sessions(c: &mut Cluster) -> (String, tempfile::TempDir) {
    testing::keep_sessions(&c.nodes[0].as_ref().unwrap().node);
    backed_up_and_stopped(c).await
}

/// Cluster `name` founded again by the first of `n` nodes.
async fn founded(name: &str, store: &std::path::Path, n: u64, rotate_after: Duration) -> Cluster {
    Cluster::start_with(n, |config| {
        restored(config, name, store);
        config.refresh_rotate_after = rotate_after;
    })
    .await
}

/// `config` of a node of cluster `name` founded again from `store`.
fn restored(config: &mut calimero_node::Config, name: &str, store: &std::path::Path) {
    config.cluster = name.to_owned();
    if config.node_id == 1 {
        config.restore_from = Some(store.to_owned());
    }
}

/// A cluster founded again from its backups with alice signed in.
struct Founded {
    c: Cluster,
    /// A client on alice's session, as her backup kept it.
    alice: Client,
    pk: calimero_identity::testing::SoftAuthenticator,
    session: String,
    /// When root's copy of her session expires.
    expires_at: u64,
    /// Her refresh tokens exchanged before the backup, as many as root remembers.
    exchanged: Vec<calimero_client::Session>,
}

/// Found a cluster again whose refresh tokens are exchanged once older than `rotate_after`.
async fn founded_with_alice(rotate_after: Duration) -> Founded {
    founded_with_alice_on(1, rotate_after).await
}

/// [`founded_with_alice`] with `n` nodes.
async fn founded_with_alice_on(n: u64, rotate_after: Duration) -> Founded {
    founded_with_alice_waiting(n, rotate_after, Duration::from_secs(2)).await
}

/// ... whose nodes wait `read_wait` for what they read.
async fn founded_with_alice_waiting(
    n: u64,
    rotate_after: Duration,
    read_wait: Duration,
) -> Founded {
    let mut old =
        Cluster::start_with(1, |config| config.refresh_rotate_after = Duration::ZERO).await;
    let (alice, pk) = signed_up(&old, 0, "alice").await;
    let mut exchanged = Vec::new();
    for _ in 0..calimero_node::system::MAX_ROTATED_PER_SESSION - 1 {
        exchanged.push(alice.session().await.unwrap());
        let _next = alice.refresh().await.unwrap();
    }
    exchanged.push(alice.session().await.unwrap());
    // The last one, which the backup keeps live, expires later than those before it.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let _next = alice.refresh().await.unwrap();
    let (name, store) = backed_up_with_sessions(&mut old).await;
    let c = Cluster::start_with(n, |config| {
        restored(config, &name, store.path());
        config.refresh_rotate_after = rotate_after;
        config.read_wait = read_wait;
    })
    .await;
    let kept = alice.session().await.unwrap();
    let copy = c.nodes[0].as_ref().unwrap().node.sys(|s| {
        let mut records = s.sessions.refresh.values();
        records.find(|r| r.account == kept.account_id)
    });
    let copy = copy.expect("root holds the session the backup kept");
    let alice = c.client(0);
    alice.use_session(kept).await;
    Founded {
        c,
        alice,
        pk,
        session: copy.session,
        expires_at: copy.expires_at,
        exchanged,
    }
}

impl Founded {
    fn node(&self) -> &Arc<calimero_node::Node> {
        &self.c.nodes[0].as_ref().unwrap().node
    }

    /// Whether `session`'s refresh token still opens a session.
    async fn refreshes(&self, session: &calimero_client::Session) -> bool {
        self.refreshes_on(0, session).await
    }

    /// [`Self::refreshes`] on node `i`.
    async fn refreshes_on(&self, i: usize, session: &calimero_client::Session) -> bool {
        let cl = self.c.client(i);
        cl.use_session(session.clone()).await;
        match refresh_caught_up(&cl).await {
            Ok(_) => true,
            Err(e) if e.to_string().starts_with("401") => false,
            Err(e) => panic!("neither opened nor refused: {e}"),
        }
    }

    /// Has the session's group forget what it forgets by `now`, as its next write then does.
    async fn forgets_by(&self, now: u64) {
        use calimero_node::system::shard::session_shard;
        let other = (0..)
            .map(|n| format!("other-{n}"))
            .find(|s| session_shard(s) == session_shard(&self.session))
            .unwrap();
        let cmd = calimero_node::system::SystemCmd::RevokeSession {
            session: other,
            actor: "nobody".into(),
            now,
        };
        let _pruned = self.node().sys_write(&cmd).await.unwrap();
    }

    /// Waits until `n` refreshes wait where `testing::hold_refreshes` holds them.
    async fn waiting(&self, n: u32) {
        let url = &self.c.urls[0];
        crate::harness::poll::until(crate::harness::poll::EVENTUALLY, "refreshes wait", || {
            calimero_node::testing::refreshes_waiting(url) == n
        })
        .await;
    }

    /// Lets them go on once `n` wait.
    async fn lets_go(&self, n: u32) {
        self.waiting(n).await;
        calimero_node::testing::release_refreshes(&self.c.urls[0]);
    }

    /// Root's copy of the session: its token's hash and record.
    fn copy(&self) -> (String, calimero_node::types::RefreshRecord) {
        let copy = self.node().sys(|s| {
            let mut copies = s.sessions.refresh.iter();
            copies.find(|(_, r)| r.session == self.session)
        });
        copy.expect("root holds a copy")
    }

    /// Waits until every node votes in the session's group and every such group has a leader: a
    /// write then takes no election's time.
    async fn settles(&self) {
        let k = calimero_node::system::shard::session_shard(&self.session);
        let nodes: Vec<_> = self.c.nodes.iter().flatten().map(|r| &r.node).collect();
        crate::harness::poll::until(crate::harness::poll::EVENTUALLY, "all vote", || {
            let mut each = nodes.iter().map(|n| n.session_status(k));
            each.all(|s| s.is_some_and(|s| s.voters.len() == nodes.len()))
        })
        .await;
        self.c.session_groups_led().await;
    }

    /// Moves `copy` into the session's group, as a refresh that read it a moment ago does.
    async fn moves(&self, copy: (String, calimero_node::types::RefreshRecord)) {
        let _moved = self.moves_all(vec![copy]).await;
    }

    /// ... or all of `tokens`: whether they moved.
    async fn moves_all(&self, tokens: Vec<(String, calimero_node::types::RefreshRecord)>) -> bool {
        let session = self.session.clone();
        let cmd = calimero_node::system::SystemCmd::MoveSession { session, tokens };
        self.node().sys_write(&cmd).await.unwrap()["moved"] == serde_json::json!(true)
    }

    /// Root's copies of the session's tokens, every app's.
    fn copies(&self) -> Vec<(String, calimero_node::types::RefreshRecord)> {
        self.node().sys(|s| s.sessions.live_of(&self.session))
    }

    /// [`Self::moves`] on three nodes, one of which takes nothing of the group once it holds
    /// `copy`: the group's leader and that node.
    async fn moves_with_one_behind(
        &self,
        copy: (String, calimero_node::types::RefreshRecord),
    ) -> (usize, usize) {
        use calimero_node::system::shard::{session_group, session_shard};

        self.moves(copy).await;
        let k = session_shard(&self.session);
        let of = |i: usize| self.c.nodes[i].as_ref().unwrap().node.session_status(k);
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            "all three hold it",
            || {
                let applied = of(0).map(|s| s.applied);
                (0..3).all(|i| {
                    of(i).is_some_and(|s| s.voters.len() == 3 && Some(s.applied) == applied)
                })
            },
        )
        .await;
        self.c.session_groups_led().await;
        let leads = |i: &usize| of(*i).is_some_and(|s| s.is_leader);
        let leader = (0..3).find(leads).unwrap();
        let behind = (leader + 1) % 3;
        calimero_node::testing::hold_raft(&self.c.urls[behind], session_group(k), true);
        (leader, behind)
    }

    /// `token`'s session is over, now and once its group has forgotten that it ended, and no
    /// other one lists it.
    async fn stays_over(&mut self, token: &calimero_client::Session) {
        assert!(!self.refreshes(token).await, "right after");
        self.forgets_by(self.expires_at - 1).await;
        assert!(!self.refreshes(token).await, "long after");
        let listed = self.listed().await;
        assert!(!listed.contains(&self.session), "{listed:?}");
    }

    /// The sessions of alice's account, as a new session of hers lists them.
    async fn listed(&mut self) -> Vec<String> {
        let cl = self.c.client(0);
        let _new = cl.sign_in(&mut self.pk).await.unwrap();
        let list = cl.auth().sessions_list(None, None).await.unwrap();
        let org = harness::home_org(&cl).await;
        let detail = Some(calimero_client::types::OrgMembersDetail::Security);
        let members = cl.orgs().members(&org, detail, None, None).await.unwrap();
        assert_eq!(members.items[0].sessions, list.items.len() as u64);
        list.items.into_iter().map(|v| v.session).collect()
    }
}

const KEEP: Duration = Duration::from_secs(3600);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_signed_out_after_a_founding_stays_signed_out() {
    let mut f = founded_with_alice(KEEP).await;
    let _kept = f.alice.refresh().await.unwrap();
    let kept = f.alice.session().await.unwrap();
    let _out = f.alice.auth().logout().await.unwrap();
    f.stays_over(&kept).await;
}

/// The app [`with_an_opened_app`] opened.
const OPENED: &str = "com.example.opened";

/// How long the opened app's token lasts: far less than the first one's.
const OPENED_SECS: u64 = 600;

/// [`founded_with_alice_on`], her session holding a second live token, of an app it opened: each
/// call of what it answers founds a cluster from the same backups.
async fn with_an_opened_app() -> (
    impl AsyncFn(u64, Duration) -> Founded,
    calimero_client::Session,
) {
    use calimero_node::system::shard::{refresh_prefix, session_shard};

    let mut old = Cluster::start(1).await;
    let (alice, pk) = signed_up(&old, 0, "alice").await;
    let first = alice.session().await.unwrap();
    let node = Arc::clone(&old.nodes[0].as_ref().unwrap().node);
    let hash = token_hash(&first.refresh_token);
    let record = node
        .refresh_sys(&first.refresh_token, |s| s.sessions.refresh.get(&hash))
        .unwrap();
    let (session, expires_at) = (record.session.clone(), record.expires_at);
    let token = format!("{}opened", refresh_prefix(session_shard(&session)));
    let put = calimero_node::system::SystemCmd::PutSession {
        hash: token_hash(&token),
        record: calimero_node::types::RefreshRecord {
            key: calimero_node::proof::refresh_key(&token),
            app: Some(OPENED.to_owned()),
            expires_at: calimero_node::types::now_secs() + OPENED_SECS,
            ..record
        },
        exchanged: false,
    };
    let _put = node.sys_write(&put).await.unwrap();
    drop(node);
    let (name, store) = backed_up_with_sessions(&mut old).await;
    let opened = calimero_client::Session {
        refresh_token: token,
        ..first.clone()
    };
    let found = async move |n, rotate_after| {
        let c = founded(&name, store.path(), n, rotate_after).await;
        let alice = c.client(0);
        alice.use_session(first.clone()).await;
        Founded {
            c,
            alice,
            pk: pk.clone(),
            session: session.clone(),
            expires_at,
            exchanged: Vec::new(),
        }
    };
    (found, opened)
}

/// A sign-in of `pk` on `cl`: what finishes it, and the session it opened.
async fn finished_sign_in(
    cl: &Client,
    pk: &mut SoftAuthenticator,
) -> (
    (String, calimero_identity::Assertion),
    calimero_client::Session,
) {
    let begin = cl.auth().login_begin(None, None, None, None).await;
    let begin = begin.map(wire).unwrap();
    let challenge = begin["options"]["challenge"].as_str().unwrap();
    let assertion = pk.get(&calimero_identity::from_b64url(challenge).unwrap());
    let id = begin["challengeId"].as_str().unwrap().to_owned();
    let session = cl.auth().login_finish(&id, assertion.clone()).await;
    ((id, assertion), session.unwrap())
}

/// A founding from the backups an earlier release wrote, its session groups' among them, reads none
/// of these and brings no session back: not a sign-up's, an exchanged, a kept or a revoked one, and
/// no sign-in finished before it finishes again. Passkeys, API keys and recovery codes work on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founding_from_an_earlier_releases_backups_brings_no_session_back() {
    let mut old = Cluster::start(1).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let mut sessions = vec![alice.session().await.unwrap()];
    let (early, session) = finished_sign_in(&old.client(0), &mut pk).await;
    let phone = old.client(0);
    phone.use_session(session.clone()).await;
    sessions.extend([session, phone.refresh().await.unwrap()]);
    let gone = old.client(0);
    let revoked = gone.sign_in(&mut pk).await.unwrap();
    let _out = gone.auth().logout().await.unwrap();
    sessions.push(revoked);
    let code = alice.auth().recovery_create(Some(&mut pk)).await;
    let code = code.map(wire).unwrap()["code"].as_str().unwrap().to_owned();
    let label = typed(json!({ "label": "ci" }));
    let key = alice.auth().apikey_create(label, Some(&mut pk)).await;
    let key = key.unwrap().key;

    let node = Arc::clone(&old.nodes[0].as_ref().unwrap().node);
    let _report = node.backup_everything().await.unwrap();
    node.back_up_sessions().await.unwrap();
    let store = tempfile::tempdir().unwrap();
    collect(&backup_dir(&old, 0), store.path());
    assert!(session_backups(store.path()).len() >= 8, "of four groups");
    let kept = backup_files(store.path());
    // One no backup has.
    let (late, session) = finished_sign_in(&old.client(0), &mut pk).await;
    sessions.push(session);
    let name = old.name.clone();
    drop(node);
    old.stop(0).await;

    let new = found_again(&name, store.path()).await;
    let founder = &new.nodes[0].as_ref().unwrap().node;
    assert!(holds_no_session(founder));
    for session in &sessions {
        is_over(&new, session).await;
    }
    for (id, assertion) in [early, late] {
        for i in 0..3 {
            let on = new.client(i);
            let again = on.auth().login_finish(&id, assertion.clone());
            let e = again.await.unwrap_err();
            assert_eq!(e.code(), Some("UNKNOWN_CHALLENGE"), "node {i}: {e}");
        }
    }

    let machine = new.client(1);
    machine.use_api_key(&key).await;
    let me = machine.auth().me().await.map(wire).unwrap();
    assert_eq!(me["name"], "alice");
    let _begun = new.client(2).auth().account_recovery_begin(&code).await;
    let _begun = _begun.unwrap();
    let again = new.client(0);
    let _s = again.sign_in(&mut pk).await.unwrap();
    let _next = refresh_caught_up(&again).await.unwrap();
    let _report = founder.backup_everything().await.unwrap();
    assert_eq!(backup_files(store.path()), kept, "it is only read");
}

/// Backups hold nothing of the session groups, and those an earlier release left are deleted,
/// also after a founding or a pass cut short, while sessions go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_groups_are_not_backed_up_and_their_old_backups_go() {
    let c = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _next = alice.refresh().await.unwrap();
    let node = &c.nodes[0].as_ref().unwrap().node;
    let dir = backup_dir(&c, 0);
    let everything = node.backup_everything().await.unwrap();
    let report = node.backup().await.unwrap();
    for subject in everything.backed_up.iter().chain(&report.backed_up) {
        assert!(!subject.starts_with("session-"), "{subject}");
    }
    assert!(session_backups(&dir).is_empty());

    let others = backup_files(&dir);
    node.back_up_sessions().await.unwrap();
    let old = session_backups(&dir);
    assert!(old.len() >= 8, "of four groups: {old:?}");
    // As if a pass had stopped here: a backup's file goes before its manifest.
    std::fs::remove_file(&old[0]).unwrap();
    let _report = node.backup().await.unwrap();
    assert!(session_backups(&dir).is_empty());
    for k in 0..calimero_node::system::shard::SESSION_SHARDS {
        assert!(!dir.join(calimero_node::backup::session_subject(k)).exists());
    }
    let left = backup_files(&dir);
    assert!(
        others.iter().all(|f| left.contains(f)),
        "{others:?} {left:?}"
    );
    let _next = alice.refresh().await.unwrap();
}

/// One cluster of [`with_an_opened_app`].
async fn founded_with_an_opened_app(
    n: u64,
    rotate_after: Duration,
) -> (Founded, calimero_client::Session) {
    let (found, opened) = with_an_opened_app().await;
    (found(n, rotate_after).await, opened)
}

fn token_hash(token: &str) -> String {
    calimero_identity::b64url(&calimero_identity::sha256(token.as_bytes()))
}

/// A session that opened another app holds a token for each: both go on after a founding, on every
/// node (also one that votes in no session group), whether the two come first at once or one
/// comes while the other's move is under way.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn every_app_a_session_opened_goes_on_after_a_founding() {
    let (found, opened) = with_an_opened_app().await;
    for (nodes, rotate_after) in [(5, KEEP), (3, Duration::ZERO)] {
        let mut f = found(nodes, rotate_after).await;
        let first = f.alice.session().await.unwrap();
        let both = tokio::join!(f.refreshes_on(0, &first), f.refreshes_on(1, &opened));
        assert_eq!(both, (true, true), "both at once, {rotate_after:?}");
        // Kept, not exchanged, it opens a session on each node.
        for i in (0..f.c.nodes.len()).filter(|_| rotate_after == KEEP) {
            assert!(f.refreshes_on(i, &first).await, "node {i}");
        }
        // The next founding is refused while a node of this cluster has an address of the old one.
        for i in 0..f.c.nodes.len() {
            f.c.stop(i).await;
        }
    }
    for order in ["the first app first", "the opened app first"] {
        let mut f = found(1, KEEP).await;
        let first = f.alice.session().await.unwrap();
        let mut tokens = [&first, &opened];
        if order == "the opened app first" {
            tokens.reverse();
        }
        let copies = f.copies();
        assert!(f.refreshes(tokens[0]).await, "{order}: the earlier");
        assert!(!f.moves_all(copies).await, "{order}: it moved whole");
        assert!(f.refreshes(tokens[1]).await, "{order}: the later");
        f.c.stop(0).await;
    }
}

/// A move that arrives late brings no exchanged token back: its second use ends the session for
/// both apps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_after_an_exchange_changes_nothing() {
    let (f, opened) = founded_with_an_opened_app(1, Duration::ZERO).await;
    let first = f.alice.session().await.unwrap();
    let copies = f.copies();
    let _next = refresh_caught_up(&f.alice).await.unwrap();
    assert!(!f.moves_all(copies).await);
    let on = f.c.client(0);
    on.use_session(opened).await;
    let _next = refresh_caught_up(&on).await.unwrap();
    assert!(!f.refreshes(&first).await, "an exchanged token");
    for cl in [&on, &f.alice] {
        let e = refresh_caught_up(cl).await.unwrap_err().to_string();
        assert!(e.starts_with("401"), "the session is over: {e}");
    }
}

/// ... nor a session that ended, for any of its apps, whether signed out by itself or with all
/// the others, and whether it had moved by then or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_after_a_sign_out_changes_nothing() {
    for (everywhere, moved_before) in [(false, true), (true, true), (true, false)] {
        let (mut f, opened) = founded_with_an_opened_app(1, KEEP).await;
        let copies = f.copies();
        let other = f.c.client(0);
        let _new = other.sign_in(&mut f.pk).await.unwrap();
        if moved_before {
            assert!(f.moves_all(copies.clone()).await);
        }
        if everywhere {
            let _out = other.auth().logout_all().await.unwrap();
        } else {
            let _out = f.alice.auth().logout().await.unwrap();
        }
        assert!(!f.moves_all(copies).await, "{everywhere} {moved_before}");
        f.stays_over(&opened).await;
    }
}

/// A session ended from the list before it moved stays over for each of its apps, also when a move
/// was under way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_opened_app_of_a_session_ended_before_it_moved_stays_signed_out() {
    let (mut f, opened) = founded_with_an_opened_app(1, KEEP).await;
    let copies = f.copies();
    let other = f.c.client(0);
    let _new = other.sign_in(&mut f.pk).await.unwrap();
    let _ended = other.auth().session_revoke(&f.session).await.unwrap();
    assert!(!f.moves_all(copies).await);
    f.stays_over(&opened).await;
}

/// A move the log did not take leaves nothing behind and is made again whole: the other app goes
/// on however long it stays away. A replica that applies that move and what followed it later
/// holds what the others hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_that_failed_is_made_again_whole() {
    use calimero_node::error::ApiError;
    use calimero_node::system::shard::{session_group, session_shard};
    use calimero_node::system::{SystemCmd, MAX_ROTATED_PER_SESSION};

    let (f, opened) = founded_with_an_opened_app(3, Duration::ZERO).await;
    f.settles().await;
    let k = session_shard(&f.session);
    let node = |i: usize| &f.c.nodes[i].as_ref().unwrap().node;
    let leads = |i: &usize| node(*i).session_status(k).is_some_and(|s| s.is_leader);
    let leader = (0..3).find(leads).unwrap();
    let (asked, late) = ((leader + 1) % 3, (leader + 2) % 3);
    let first = f.c.client(asked);
    first.use_session(f.alice.session().await.unwrap()).await;
    let refused: testing::WriteFilter = |cmd| {
        let moves = matches!(cmd, SystemCmd::MoveSession { .. });
        moves.then(|| ApiError::new(409, "REJECTED", "a test refuses this write"))
    };
    testing::refuse_writes(&f.c.urls[leader], Some(refused));
    let _refused = first.refresh().await.unwrap_err();
    testing::refuse_writes(&f.c.urls[leader], None);
    let held = node(leader).refresh_sys(&opened.refresh_token, |s| s.sessions.holds(&f.session));
    assert!(!held, "the failed move left something behind");

    let again = SystemCmd::MoveSession {
        session: f.session.clone(),
        tokens: f.copies(),
    };
    let rows = |i: usize| node(i).refresh_sys(&opened.refresh_token, |s| s.to_rows().unwrap());
    let dir = &node(late).config.data_dir;
    // Nothing fails while it is held: the process would not end.
    calimero_log::testing::hold_apply(dir, session_group(k));
    let next = refresh_caught_up(&first).await;
    let same = node(leader).sys_write(&again).await;
    let behind = rows(late) != rows(leader);
    calimero_log::testing::release_apply(dir, session_group(k));
    let (_next, _same) = (next.expect("the move is made again"), same.unwrap());
    assert!(behind, "a replica had yet to apply the move");
    let caught_up = "the replica that was behind holds the same";
    crate::harness::poll::until(EVENTUALLY, caught_up, || rows(late) == rows(leader)).await;

    for _ in 0..MAX_ROTATED_PER_SESSION {
        let _next = refresh_caught_up(&first).await.unwrap();
    }
    assert!(f.refreshes(&opened).await, "the other app goes on");
}

/// A node whose move came second and that has not seen the first one yet calls no token unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_on_the_move_before_its_own_calls_no_token_unknown() {
    use calimero_node::error::ApiError;
    use calimero_node::system::shard::{session_group, session_shard};
    use calimero_node::system::SystemCmd;

    let (f, opened) = founded_with_an_opened_app(3, KEEP).await;
    f.settles().await;
    let k = session_shard(&f.session);
    let node = |i: usize| &f.c.nodes[i].as_ref().unwrap().node;
    let leads = |i: &usize| node(*i).session_status(k).is_some_and(|s| s.is_leader);
    let leader = (0..3).find(leads).unwrap();
    let late = (leader + 1) % 3;
    let (url, dir) = (&f.c.urls[leader], &node(late).config.data_dir);
    testing::limit_refresh_writes(&f.c.urls[late], Duration::from_secs(5));
    // Its move waits here, once the node judged that the group holds nothing.
    let refused: testing::WriteFilter =
        |cmd| matches!(cmd, SystemCmd::MoveSession { .. }).then(|| ApiError::unavailable("a test"));
    testing::refuse_writes(url, Some(refused));
    let on = f.c.client(late);
    on.use_session(opened.clone()).await;
    let first = async {
        crate::harness::poll::until(crate::harness::poll::EVENTUALLY, "it asks", || {
            !testing::refused_writes(url).is_empty()
        })
        .await;
        calimero_log::testing::hold_apply(dir, session_group(k));
        let moves = SystemCmd::MoveSession {
            session: f.session.clone(),
            tokens: f.copies(),
        };
        let _moved = node(leader).sys_write(&moves).await.unwrap();
        testing::refuse_writes(url, None);
    };
    let (second, ()) = tokio::join!(on.refresh(), first);
    calimero_log::testing::release_apply(dir, session_group(k));
    let e = second.unwrap_err().to_string();
    assert!(e.starts_with("503"), "{e}");
    assert!(f.refreshes_on(late, &opened).await);
}

/// Founded from an older release's backups, the first refresh raises the cluster version a move
/// needs by itself. While one node is on that release, or does not answer, a refresh is to be
/// tried again, and the session is as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_moves_once_every_node_can_apply_a_move() {
    use calimero_node::system::cluster_version::Feature;

    const OLDER: &str = "1.0.2";
    let older = |config: &calimero_node::Config| {
        testing::advertise_cluster_version(&config.public_url, Some(OLDER));
    };
    let mut old = Cluster::start_with(1, |config| older(config)).await;
    let (alice, _pk) = signed_up(&old, 0, "alice").await;
    let session = alice.session().await.unwrap();
    let (name, store) = backed_up_with_sessions(&mut old).await;
    for held_back in [false, true] {
        let mut c = Cluster::start_with(3, |config| {
            restored(config, &name, store.path());
            if held_back && config.node_id == 3 {
                older(config);
            }
        })
        .await;
        let alice = c.client(0);
        alice.use_session(session.clone()).await;
        if held_back {
            let e = alice.refresh().await.unwrap_err().to_string();
            assert!(e.starts_with("503"), "{e}");
            testing::advertise_cluster_version(&c.urls[2], None);
            c.stop(2).await;
            let e = alice.refresh().await.unwrap_err().to_string();
            assert!(e.starts_with("503"), "{e}");
            c.restart(2).await;
        }
        let _next = refresh_caught_up(&alice).await.unwrap();
        let node = &c.nodes[0].as_ref().unwrap().node;
        assert!(node.sys(|s| s.cluster_brings(Feature::SessionMoves)));
    }
}

/// ... and one the group has forgotten since stays refused, however few exchanged tokens of the
/// session the group still keeps: those of another app that expired made room.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_the_group_forgot_is_refused_once_another_apps_expired() {
    let (f, opened) = founded_with_an_opened_app(1, Duration::ZERO).await;
    let first = f.alice.session().await.unwrap();
    let _next = refresh_caught_up(&f.alice).await.unwrap();
    let on = f.c.client(0);
    on.use_session(opened).await;
    let _next = refresh_caught_up(&on).await.unwrap();
    for _ in 1..calimero_node::system::MAX_ROTATED_PER_SESSION {
        let _next = f.alice.refresh().await.unwrap();
    }
    f.forgets_by(calimero_node::types::now_secs() + OPENED_SECS + 1)
        .await;
    assert!(!f.refreshes(&first).await, "its successors go on");
    assert!(f.alice.refresh().await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_exchanged_long_ago_after_a_founding_is_refused() {
    let f = founded_with_alice(Duration::ZERO).await;
    let first = f.alice.session().await.unwrap();
    for _ in 0..10 {
        let _next = f.alice.refresh().await.unwrap();
    }
    assert!(!f.refreshes(&first).await);
    assert!(f.alice.refresh().await.is_ok(), "the session goes on");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_ended_by_a_reuse_after_a_founding_outlasts_the_token() {
    let f = founded_with_alice(Duration::ZERO).await;
    let first = f.alice.session().await.unwrap();
    let _next = f.alice.refresh().await.unwrap();
    assert!(!f.refreshes(&first).await, "it ends the session");
    // Pruned by a node whose clock runs ahead of this one's.
    f.forgets_by(f.expires_at).await;
    assert!(!f.refreshes(&first).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_reused_first_after_a_founding_ends_its_session_for_good() {
    let mut f = founded_with_alice(KEEP).await;
    let live = f.alice.session().await.unwrap();
    assert!(!f.refreshes(&f.exchanged[0]).await, "it ends the session");
    f.stays_over(&live).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_is_ended_from_the_list_before_its_first_refresh_after_a_founding() {
    let mut f = founded_with_alice(KEEP).await;
    let live = f.alice.session().await.unwrap();
    assert!(f.listed().await.contains(&f.session));
    let other = f.c.client(0);
    let _new = other.sign_in(&mut f.pk).await.unwrap();
    let _ended = other.auth().session_revoke(&f.session).await.unwrap();
    f.stays_over(&live).await;
}

/// ... and when it is asked for again after the log did not take its end, which was noted first.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_whose_end_the_log_did_not_take_is_ended_when_asked_again() {
    use calimero_node::error::ApiError;
    use calimero_node::system::shard::session_shard;
    use calimero_node::system::SystemCmd;

    let mut f = founded_with_alice_on(3, KEEP).await;
    f.settles().await;
    let live = f.alice.session().await.unwrap();
    let k = session_shard(&f.session);
    let mut each = f.c.nodes.iter().flatten().map(|r| r.node.session_status(k));
    let leader = each.position(|s| s.is_some_and(|s| s.is_leader)).unwrap();
    let other = f.c.client((leader + 1) % 3);
    let _new = other.sign_in(&mut f.pk).await.unwrap();
    let refused: testing::WriteFilter = |cmd| {
        matches!(cmd, SystemCmd::RevokeSession { .. }).then(|| ApiError::unavailable("a test"))
    };
    testing::refuse_writes(&f.c.urls[leader], Some(refused));
    let e = other.auth().session_revoke(&f.session).await.unwrap_err();
    assert!(e.to_string().starts_with("503"), "{e}");
    testing::refuse_writes(&f.c.urls[leader], None);
    let _ended = other.auth().session_revoke(&f.session).await.unwrap();
    f.stays_over(&live).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tokens_exchanged_before_a_founding_open_no_session_that_ended() {
    let mut f = founded_with_alice(KEEP).await;
    let live = f.alice.session().await.unwrap();
    let _kept = f.alice.refresh().await.unwrap();
    let _out = f.alice.auth().logout().await.unwrap();
    for old in &f.exchanged {
        // Its end is forgotten, which leaves room for the old token.
        f.forgets_by(calimero_node::types::now_secs() + 60 * 60 + 60)
            .await;
        assert!(!f.refreshes(old).await);
    }
    f.stays_over(&live).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_reaches_its_group_after_a_sign_out_everywhere_is_over() {
    let mut f = founded_with_alice(KEEP).await;
    let live = f.alice.session().await.unwrap();
    let copy = f.copy();
    let other = f.c.client(0);
    let _new = other.sign_in(&mut f.pk).await.unwrap();
    let _out = other.auth().logout_all().await.unwrap();
    // A refresh under way read root's copy before that.
    f.moves(copy).await;
    f.stays_over(&live).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_exchanged_twice_at_once_after_a_founding_ends_its_session_for_good() {
    let f = founded_with_alice(Duration::ZERO).await;
    let live = f.alice.session().await.unwrap();
    f.moves(f.copy()).await;
    // Both read the token live, and the log exchanges it once.
    calimero_node::testing::hold_refreshes(&f.c.urls[0], 2);
    let (one, other, ()) = tokio::join!(f.refreshes(&live), f.refreshes(&live), f.lets_go(2));
    assert!(one != other, "{one} {other}");
    f.forgets_by(f.expires_at).await;
    assert!(!f.refreshes(&live).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reuse_after_a_founding_ends_a_session_that_remembers_as_many_tokens_as_it_can() {
    let f = founded_with_alice(Duration::ZERO).await;
    let first = f.alice.session().await.unwrap();
    for _ in 0..calimero_node::system::MAX_ROTATED_PER_SESSION {
        let _next = f.alice.refresh().await.unwrap();
    }
    assert!(!f.refreshes(&first).await, "it ends the session");
    let live = f.alice.session().await.unwrap();
    assert!(!f.refreshes(&live).await);
}

/// A token a refresh read as live, exchanged by others before that refresh asks the log: its
/// session ends, also where the group remembers no more of its tokens, or this one no longer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_used_by_others_while_a_refresh_held_it_live_ends_its_session() {
    let most = calimero_node::system::MAX_ROTATED_PER_SESSION;
    for exchanges in [most, most + 2] {
        let mut f = founded_with_alice(Duration::ZERO).await;
        let first = f.alice.session().await.unwrap();
        f.moves(f.copy()).await;
        calimero_node::testing::hold_refreshes(&f.c.urls[0], 1);
        let others = async {
            f.waiting(1).await;
            for _ in 0..exchanges {
                let _next = f.alice.refresh().await.unwrap();
            }
            f.lets_go(1).await;
        };
        let (opened, ()) = tokio::join!(f.refreshes(&first), others);
        assert!(!opened, "after {exchanges}");
        let live = f.alice.session().await.unwrap();
        f.stays_over(&live).await;
    }
}

/// ... and one whose session ended meanwhile, by its end alone, stays over once the group forgot
/// that end: it guards the note the refusal leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_ended_and_forgotten_while_a_refresh_held_it_live_stays_over() {
    let mut f = founded_with_alice(Duration::ZERO).await;
    let live = f.alice.session().await.unwrap();
    let copy = f.copy();
    f.moves(copy.clone()).await;
    calimero_node::testing::hold_refreshes(&f.c.urls[0], 1);
    let ended = async {
        f.waiting(1).await;
        let now = calimero_node::types::now_secs();
        let end = calimero_node::system::SystemCmd::RevokeSession {
            session: f.session.clone(),
            actor: copy.1.account.clone(),
            now,
        };
        let _ended = f.node().sys_write(&end).await.unwrap();
        f.forgets_by(now + 60 * 60 + 60).await;
        f.lets_go(1).await;
    };
    let (opened, ()) = tokio::join!(f.refreshes(&live), ended);
    assert!(!opened);
    f.stays_over(&live).await;
}

/// A refresh on a node that has not opened its session groups yet waits for them, rather than
/// judge the session on root's copy. Where they stay closed it is answered `503`, which leaves the
/// session as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refresh_before_the_session_groups_open_waits_for_them() {
    // Far longer than the groups stay closed here, however slow this machine is.
    let f = founded_with_alice_waiting(1, Duration::ZERO, Duration::from_secs(60)).await;
    let url = &f.c.urls[0];
    testing::close_session_groups(url, true);
    testing::limit_refreshes(url, Some(Duration::from_secs(2)));
    let e = f.alice.refresh().await.expect_err("they stay closed");
    assert!(e.to_string().starts_with("503"), "they stay closed: {e}");
    testing::limit_refreshes(url, None);

    testing::hold_refreshes(url, 1);
    let open = async {
        // One judged on root's copy waits at the hold.
        for _ in 0..100 {
            if testing::refreshes_waiting(url) > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        testing::close_session_groups(url, false);
        testing::release_refreshes(url);
    };
    let (early, ()) = tokio::join!(f.alice.refresh(), open);
    let _opened = early.expect("the session is as it was, and waits until they open");
    let _again = f.alice.refresh().await.unwrap();
}

/// A token no node issued ends nothing, and leaves nothing in a session group.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_token_ends_no_session() {
    use calimero_node::system::shard::{refresh_prefix, session_shard};

    let f = founded_with_alice(KEEP).await;
    let live = f.alice.session().await.unwrap();
    let k = session_shard(&f.session);
    let mut unknown = live.clone();
    for token in [
        format!("{}{}", refresh_prefix(k), "A".repeat(43)),
        format!("rt_{}", "A".repeat(43)),
    ] {
        unknown.refresh_token = token;
        assert!(!f.refreshes(&unknown).await);
        let node = f.node();
        let (noted, ended) = node.refresh_sys(&live.refresh_token, |s| {
            let sessions = &s.sessions;
            let ended = sessions.is_revoked(&f.session);
            (sessions.exchanged_of(&f.session).len(), ended)
        });
        assert_eq!((noted, ended), (0, false));
    }
    assert!(f.refreshes(&live).await, "the session goes on");
}

/// A node that cannot catch up on the session's group leaves a second use to the log, and the
/// session it ends stays over.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_token_used_twice_on_a_node_that_is_behind_ends_its_session_for_good() {
    let f = founded_with_alice_on(3, Duration::ZERO).await;
    let live = f.alice.session().await.unwrap();
    let (leader, behind) = f.moves_with_one_behind(f.copy()).await;
    testing::limit_refresh_writes(&f.c.urls[behind], Duration::from_secs(3));
    let other = f.c.client(leader);
    other.use_session(live.clone()).await;
    let next = refresh_caught_up(&other).await.unwrap();
    assert!(!f.refreshes_on(behind, &live).await, "the log knows it");
    // Pruned by a node whose clock runs ahead of this one's.
    f.forgets_by(f.expires_at).await;
    assert!(!f.refreshes_on(leader, &live).await);
    assert!(!f.refreshes_on(leader, &next).await, "nor its successor");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_token_is_refused_as_expired() {
    let f = founded_with_alice(Duration::ZERO).await;
    f.settles().await;
    let (hash, mut record) = f.copy();
    record.expires_at = calimero_node::types::now_secs() + 1;
    f.moves((hash, record)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let e = f.alice.refresh().await.unwrap_err().to_string();
    assert!(e.contains("refresh token expired"), "{e}");
}

/// ... but one that was exchanged before it expired is a second use, which a node that has not
/// seen the exchange yet does not call expired.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_expired_token_that_was_exchanged_ends_its_session() {
    use calimero_node::system::shard::{session_group, session_shard};

    let f = founded_with_alice_on(3, Duration::ZERO).await;
    let live = f.alice.session().await.unwrap();
    f.settles().await;
    let (hash, mut record) = f.copy();
    let expires_at = calimero_node::types::now_secs() + 6;
    record.expires_at = expires_at;
    let (leader, behind) = f.moves_with_one_behind((hash, record)).await;
    let other = f.c.client(leader);
    other.use_session(live.clone()).await;
    let next = refresh_caught_up(&other).await.unwrap();
    while calimero_node::types::now_secs() <= expires_at {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let copy = f.c.client(behind);
    copy.use_session(live).await;
    let e = copy.refresh().await.unwrap_err().to_string();
    assert!(e.starts_with("503"), "{e}");
    let group = session_group(session_shard(&f.session));
    calimero_node::testing::hold_raft(&f.c.urls[behind], group, false);
    let e = refresh_caught_up(&copy).await.unwrap_err().to_string();
    assert!(e.contains("already used"), "{e}");
    assert!(!f.refreshes_on(leader, &next).await, "the session is over");
}

/// A node that is behind on root does not call an origin removed that it may not know yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_origin_a_node_does_not_know_yet_is_not_taken_for_removed() {
    use calimero_node::node::SYSTEM_GROUP;

    let f = founded_with_alice_on(3, Duration::ZERO).await;
    f.settles().await;
    let (hash, mut record) = f.copy();
    record.app = Some("com.test.site".into());
    record.origin = Some("https://site.example".into());
    f.moves((hash, record)).await;
    let node = |i: usize| &f.c.nodes[i].as_ref().unwrap().node;
    let leader = (0..3).find(|i| node(*i).system.status().is_leader);
    let leader = leader.unwrap();
    let behind = (leader + 1) % 3;
    let owner = f.c.client(behind);
    owner.use_session(f.alice.session().await.unwrap()).await;
    calimero_node::testing::hold_raft(&f.c.urls[behind], SYSTEM_GROUP, true);
    let _late = signed_up(&f.c, leader, "late").await;
    let e = owner.refresh().await.unwrap_err().to_string();
    assert!(
        e.starts_with("503") && e.contains("behind the cluster"),
        "{e}"
    );
    calimero_node::testing::hold_raft(&f.c.urls[behind], SYSTEM_GROUP, false);
    let e = refresh_caught_up(&owner).await.unwrap_err().to_string();
    assert!(e.contains("no longer registered"), "{e}");
}

/// The two writes that end a session only root holds share one write's time.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sign_out_takes_no_longer_than_one_write() {
    use std::sync::atomic::{AtomicU32, Ordering};

    use calimero_node::error::ApiError;
    use calimero_node::system::SystemCmd;

    static NOTES: AtomicU32 = AtomicU32::new(0);
    let mut f = founded_with_alice_on(3, KEEP).await;
    f.settles().await;
    let k = calimero_node::system::shard::session_shard(&f.session);
    let leads = |i: &usize| {
        let node = &f.c.nodes[*i].as_ref().unwrap().node;
        node.session_status(k).is_some_and(|s| s.is_leader)
    };
    let leader = (0..3).find(leads).unwrap();
    let other = f.c.client((leader + 1) % 3);
    let _new = other.sign_in(&mut f.pk).await.unwrap();
    // The first tries of the note are lost, and every one of the end.
    calimero_node::testing::refuse_writes(
        &f.c.urls[leader],
        Some(|cmd| {
            let lost = match cmd {
                SystemCmd::PutSession { hash, .. } if hash.starts_with("moved:") => {
                    NOTES.fetch_add(1, Ordering::Relaxed) < 5
                }
                SystemCmd::RevokeSession { .. } => true,
                _ => false,
            };
            lost.then(|| ApiError::unavailable("a test refuses this write"))
        }),
    );
    let ended = other.auth().session_revoke(&f.session).await;
    let e = ended.unwrap_err().to_string();
    assert!(e.starts_with("503"), "{e}");
    assert_eq!(NOTES.load(Ordering::Relaxed), 6);
    let given = calimero_node::testing::refused_writes(&f.c.urls[leader]);
    assert!(
        given.len() > 5 && given.is_sorted_by(|a, b| a >= b),
        "each was given what the one before left: {given:?}"
    );
}

/// A token that expires while its refresh is on its way was in time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_that_expires_while_it_is_exchanged_is_no_second_use() {
    let f = founded_with_alice(Duration::ZERO).await;
    f.settles().await;
    let (hash, mut record) = f.copy();
    let expires_at = calimero_node::types::now_secs() + 10;
    record.expires_at = expires_at;
    f.moves((hash, record)).await;
    calimero_node::testing::hold_refreshes(&f.c.urls[0], 1);
    let expires = async {
        f.waiting(1).await;
        while calimero_node::types::now_secs() <= expires_at {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        f.lets_go(1).await;
    };
    let (opened, ()) = tokio::join!(f.alice.refresh(), expires);
    let _next = opened.unwrap();
    let _again = f.alice.refresh().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ended_session_stays_over_when_the_cluster_is_founded_a_second_time() {
    let mut f = founded_with_alice(KEEP).await;
    let live = f.alice.session().await.unwrap();
    let _kept = f.alice.refresh().await.unwrap();
    let _out = f.alice.auth().logout().await.unwrap();
    f.forgets_by(f.expires_at - 1).await;
    let (name, store) = backed_up_with_sessions(&mut f.c).await;
    f.c = founded(&name, store.path(), 1, KEEP).await;
    f.stays_over(&live).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_ended_on_one_node_after_a_founding_is_over_on_another() {
    let f = founded_with_alice_on(3, KEEP).await;
    let live = f.alice.session().await.unwrap();
    let _kept = refresh_caught_up(&f.alice).await.unwrap();
    let _out = f.alice.auth().logout().await.unwrap();
    f.forgets_by(f.expires_at - 1).await;
    for i in 0..3 {
        assert!(!f.refreshes_on(i, &live).await, "node {i}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_is_behind_opens_no_session_from_roots_copy() {
    opens_none_while_silent(|_| calimero_node::node::SYSTEM_GROUP).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_its_session_group_opens_no_session_from_roots_copy() {
    let group = |session: &str| {
        let k = calimero_node::system::shard::session_shard(session);
        calimero_node::Node::session_group_ids()[k as usize]
    };
    opens_none_while_silent(group).await;
}

/// A session only root holds is not opened while no leader of the group `of` gives for it answers.
async fn opens_none_while_silent(of: impl Fn(&str) -> u64) {
    let f = founded_with_alice_on(3, KEEP).await;
    let node = Arc::clone(f.node());
    crate::harness::poll::until(crate::harness::poll::EVENTUALLY, "two more voters", || {
        let sessions = node.session_voters();
        node.system.status().voters.len() == 3 && sessions.iter().all(|(_, v)| v.len() == 3)
    })
    .await;
    let group = of(&f.session);
    for url in &f.c.urls {
        calimero_node::testing::silence_raft(url, group, true);
    }
    // Past the leader's lease, within which it still answers.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let e = f.alice.refresh().await.unwrap_err().to_string();
    assert!(e.starts_with("503"), "{e}");
    assert!(e.contains("behind the cluster"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_whose_passkey_is_removed_before_its_first_refresh_is_over() {
    let mut f = founded_with_alice(KEEP).await;
    let live = f.alice.session().await.unwrap();
    let copy = f.copy();
    let removed = copy.1.passkey.clone().unwrap();
    let device = f.c.client(0);
    let _s = device.sign_in(&mut f.pk).await.unwrap();
    let mut other =
        calimero_identity::testing::SoftAuthenticator::new("localhost", harness::ORIGIN);
    let _id = device.add_passkey(&mut other, &mut f.pk).await.unwrap();
    let _s = device.sign_in(&mut other).await.unwrap();
    let _gone = device
        .auth()
        .passkey_remove(&removed, Some(&mut other))
        .await
        .unwrap();
    // It waits, and is then finished.
    let wait = calimero_node::types::ACCOUNT_CHANGE_DELAY_SECS * 1000;
    f.node().advance_clock(i64::try_from(wait).unwrap());
    let _s = device.sign_in(&mut other).await.unwrap();
    let change = json!({ "kind": "removePasskey", "credentialId": removed });
    let _finished = device.auth().change_finish(typed(change)).await.unwrap();
    f.moves(copy).await;
    f.pk = other;
    f.stays_over(&live).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recovered_accounts_session_is_over_before_its_first_refresh() {
    let mut f = founded_with_alice(KEEP).await;
    let live = f.alice.session().await.unwrap();
    let copy = f.copy();
    let device = f.c.client(0);
    let _s = device.sign_in(&mut f.pk).await.unwrap();
    let code = device.auth().recovery_create(Some(&mut f.pk)).await;
    let code = code.map(wire).unwrap()["code"].as_str().unwrap().to_owned();
    let begin = device.auth().account_recovery_begin(&code).await;
    let begin = begin.map(wire).unwrap();
    let mut laptop =
        calimero_identity::testing::SoftAuthenticator::new("localhost", harness::ORIGIN);
    let registration = laptop.create(&begin["options"]);
    let challenge = begin["challengeId"].as_str().unwrap();
    let _started = device
        .auth()
        .account_recovery_start(challenge, &code, registration)
        .await
        .unwrap();
    let ms = i64::try_from(calimero_node::types::RECOVERY_DELAY_SECS * 1000).unwrap();
    f.node().advance_clock(ms);
    let _finished = device
        .auth()
        .account_recovery_finish(Some(&copy.1.account), Some(&mut laptop))
        .await
        .unwrap();
    f.moves(copy).await;
    f.pk = laptop;
    f.stays_over(&live).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_bound_to_a_device_key_stays_over_after_a_founding() {
    use crate::refresh::{now, refresh_raw, sign_in_held, Holder};
    let mut old = Cluster::start(1).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let device = Holder::new();
    let token = sign_in_held(&alice, &mut pk, &device).await.refresh_token;
    let (name, store) = backed_up_with_sessions(&mut old).await;
    let c = founded(&name, store.path(), 1, KEEP).await;
    let mut f = Founded {
        alice: c.client(0),
        c,
        pk,
        session: String::new(),
        expires_at: 0,
        exchanged: Vec::new(),
    };
    let copy = f.node().sys(|s| {
        let mut records = s.sessions.refresh.values();
        records.find(|r| r.holder.is_some())
    });
    let copy = copy.unwrap();
    (f.session, f.expires_at) = (copy.session, copy.expires_at);

    let e = refresh_raw(&f.c, 0, json!({ "refreshToken": token })).await;
    let e = e.unwrap_err();
    assert!(e.starts_with("401 HOLDER_PROOF_REQUIRED"), "{e}");
    let proven = || json!({ "refreshToken": token, "holderProof": device.proof(&token, now()) });
    let _kept = refresh_raw(&f.c, 0, proven()).await.unwrap();
    let _new = f.alice.sign_in(&mut f.pk).await.unwrap();
    let _ended = f.alice.auth().session_revoke(&f.session).await.unwrap();
    f.forgets_by(f.expires_at - 1).await;
    let e = refresh_raw(&f.c, 0, proven()).await.unwrap_err();
    assert!(e.starts_with("401"), "{e}");
    assert!(!f.listed().await.contains(&f.session));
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
        testing::advertise_cluster_version(&config.public_url, Some("1.0.13"));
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

/// `method` of `app` with `args`, signed by the operator of `node`'s cluster.
fn signed(node: &calimero_node::node::Node, app: &str, method: &str, args: &Value) -> Value {
    let statement = harness::operator_statement(app, method, args);
    let signature = harness::operator_sign(&statement.operator_message(&node.config.cluster));
    json!(calimero_node::proof::OperatorProof {
        statement,
        signature: hex::encode(signature),
        at: calimero_node::types::now_secs(),
    })
}

/// A move of an app whose stopped restore is being ended is refused `409 MOVE_IN_PROGRESS`; sent
/// again after the restore, it runs, and the app's record names its group's voters.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_waits_for_a_resumed_restore() {
    use calimero_node::node::PeerBlobs;
    use calimero_node::testing::hold_raft;
    use harness::poll::{until, EVENTUALLY};
    let (w, at) = stopped_restore(4).await;
    let node = &w.c.nodes[at].as_ref().unwrap().node;
    let record = || node.sys(|s| s.apps.records[&w.app].clone());
    let (group, replicas) = (record().group, record().replicas);
    let url = w.c.configs[usize::try_from(replicas[2]).unwrap() - 1]
        .public_url
        .clone();
    hold_raft(&url, group, true);
    for r in w.c.nodes.iter().flatten() {
        r.node.set_peer_blobs(PeerBlobs::Accept);
    }
    until(EVENTUALLY, "the restore waits on its last replica", || {
        let learners = node.hosted(&w.app).unwrap().status().learners;
        learners.contains(&replicas[2])
    })
    .await;

    let fourth = (1..=4).find(|id| !replicas.contains(id)).unwrap();
    let target = vec![replicas[0], replicas[1], fourth];
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let e = ops
        .ops()
        .set_replicas(&w.app, target.clone(), Some(&harness::operator_sign))
        .await
        .expect_err("the restore holds the app");
    assert_eq!(e.code(), Some("MOVE_IN_PROGRESS"), "{e}");

    hold_raft(&url, group, false);
    until(EVENTUALLY, "the restore ended", || {
        record().restore.is_none() && node.begin_move(&w.app).is_some()
    })
    .await;
    let voters = node.hosted(&w.app).unwrap().status().voters;
    assert_eq!(sorted(voters), sorted(replicas.clone()));
    assert_eq!(sorted(record().replicas), sorted(replicas));
    let _moved = ops
        .ops()
        .set_replicas(&w.app, target.clone(), Some(&harness::operator_sign))
        .await
        .unwrap();
    until(
        EVENTUALLY,
        "the record and the group name the target",
        || {
            record().replicas == target
                && sorted(node.hosted(&w.app).unwrap().status().voters) == sorted(target.clone())
        },
    )
    .await;

    // The restore is over: one more try writes nothing to the group.
    let last = node.hosted(&w.app).unwrap().status().last_log;
    let e = node.resume_restore_now(&w.app).await.unwrap_err();
    assert_eq!(e.status, 409, "{}", e.message);
    assert_eq!(node.hosted(&w.app).unwrap().status().last_log, last);
}

fn sorted(mut ids: Vec<u64>) -> Vec<u64> {
    ids.sort_unstable();
    ids
}

/// Log `step` of the move of `app` that `proof` signs through `node`, as the move's leader does.
async fn move_write(
    node: &calimero_node::node::Node,
    app: &str,
    replicas: &[u64],
    step: MoveStep,
    proof: &Value,
) {
    let write = calimero_node::system::SystemCmd::SetReplicas {
        app_id: app.to_owned(),
        replicas: replicas.to_vec(),
        step: Some(step),
        proof: proof.clone(),
    };
    let _out = node.sys_write(&write).await.unwrap();
}

/// A move of `w`'s app to `target` on its leader `at`, up to its last write, which is left:
/// answers the operator's signature it is sent under.
async fn move_but_its_last_write(
    w: &crate::common::egress::World,
    at: usize,
    target: &[u64],
) -> Value {
    let node = &w.c.nodes[at].as_ref().unwrap().node;
    let mut union = node.sys(|s| s.apps.records[&w.app].replicas.clone());
    let joining: Vec<u64> = (target.iter().copied())
        .filter(|id| !union.contains(id))
        .collect();
    union.extend(joining);
    let args = node.sys(|s| s.app_statement(&w.app, json!({ "replicas": target })));
    let proof = signed(node, &w.app, "__set_replicas", &args);
    let begins = node.sys(|s| MoveStep::Begin {
        org: s.apps.records[&w.app].org.clone(),
        epoch: s.apps.records[&w.app].replicas_epoch,
    });
    move_write(node, &w.app, &union, begins, &proof).await;
    let g = node.hosted(&w.app).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    for id in target {
        let addr = w.c.configs[usize::try_from(*id).unwrap() - 1]
            .public_url
            .clone();
        if !g.status().voters.contains(id) {
            g.add_learner(*id, addr, deadline).await.unwrap();
        }
    }
    g.change_voters(target.iter().copied().collect(), deadline)
        .await
        .unwrap();
    proof
}

/// A stopped restore stays as it is while a move holds the app, and ends after it on the voters
/// the move chose, also where the move voted the restore's seed out. The move's last write,
/// applied after that, names those voters.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_restore_ends_on_the_voters_a_move_chose() {
    use crate::common::egress::{file_bytes, stream};
    use calimero_node::node::PeerBlobs;
    use harness::poll::{found, until, EVENTUALLY};
    let (w, at) = stopped_restore(4).await;
    let node = |i: usize| &w.c.nodes[i].as_ref().unwrap().node;
    let seed = node(at).config.node_id;
    let moving = found(EVENTUALLY, "the app is free to move", || {
        node(at).begin_move(&w.app)
    })
    .await;
    for i in 0..4 {
        node(i).set_peer_blobs(PeerBlobs::Accept);
    }
    // Three times what a stopped restore waits here before it is taken up again.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let st = node(at).hosted(&w.app).unwrap().status();
    assert_eq!((st.voters, st.learners), (vec![seed], vec![]));

    let target: Vec<u64> = (1..=4).filter(|id| *id != seed).collect();
    let proof = move_but_its_last_write(&w, at, &target).await;
    drop(moving);

    let voters = || {
        let lead = w.c.app_leader(&w.app)?;
        Some(sorted(node(lead).hosted(&w.app)?.status().voters))
    };
    until(EVENTUALLY, "the restore ended", || {
        node(at).sys(|s| s.apps.records[&w.app].restore.is_none())
    })
    .await;
    until(EVENTUALLY, "the move's target votes", || {
        voters() == Some(target.clone())
    })
    .await;
    move_write(node(at), &w.app, &target, MoveStep::Finish, &proof).await;
    until(EVENTUALLY, "the seed drops its copy", || {
        node(at).hosted_even_empty(&w.app).is_none()
    })
    .await;
    assert_eq!(voters(), Some(target.clone()));
    for id in target {
        let on_node = w.c.client(usize::try_from(id).unwrap() - 1);
        on_node.use_session(w.alice.session().await.unwrap()).await;
        assert_eq!(stream(&w, &on_node).await.unwrap(), file_bytes());
    }
    // Answers whether the backup's row that keeps the file was there.
    let kept = (w.alice.apps())
        .call(
            &w.app,
            "forgetFile",
            Some(json!({ "id": w.file })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(kept.result, json!(true));
}

/// A stopped restore waits while a move under way left one voter, which the record does not name
/// alone yet: grown to the record's nodes, the group would lose them at the move's last write.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_restore_waits_while_a_move_left_one_voter() {
    use calimero_node::node::PeerBlobs;
    use harness::poll::{found, until, EVENTUALLY};
    let (w, at) = stopped_restore(4).await;
    let node = |i: usize| &w.c.nodes[i].as_ref().unwrap().node;
    let moving = found(EVENTUALLY, "the app is free to move", || {
        node(at).begin_move(&w.app)
    })
    .await;
    for i in 0..4 {
        node(i).set_peer_blobs(PeerBlobs::Accept);
    }
    let on = (0..4).find(|i| *i != at).unwrap();
    let target = vec![node(on).config.node_id];
    let proof = move_but_its_last_write(&w, at, &target).await;
    drop(moving);
    until(EVENTUALLY, "the voter leads", || {
        node(on)
            .hosted(&w.app)
            .is_some_and(|g| g.status().is_leader)
    })
    .await;
    let voters = || node(on).hosted(&w.app).unwrap().status().voters;
    // Four times what a stopped restore waits here before it is taken up again.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(voters(), target);
    assert!(node(on).sys(|s| s.apps.records[&w.app].restore.is_some()));

    move_write(node(on), &w.app, &target, MoveStep::Finish, &proof).await;
    until(EVENTUALLY, "the restore ended", || {
        node(on).sys(|s| s.apps.records[&w.app].restore.is_none())
    })
    .await;
    assert_eq!(voters(), target);
}

/// No other node records where an app is while its restore is under way; its leader takes the
/// move, and the restore ends there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn where_an_app_is_is_not_recorded_while_its_restore_is_under_way() {
    use calimero_node::node::PeerBlobs;
    use harness::poll::{found, until, EVENTUALLY};
    let (w, at) = stopped_restore(4).await;
    let node = |i: usize| &w.c.nodes[i].as_ref().unwrap().node;
    let seed = node(at).config.node_id;
    let moving = found(EVENTUALLY, "the app is free to move", || {
        node(at).begin_move(&w.app)
    })
    .await;
    // A replica that follows the restored group already: it never forms one.
    let record = || node(at).sys(|s| s.apps.records[&w.app].clone());
    let named = *record().replicas.iter().find(|id| **id != seed).unwrap();
    let third = (1..=4).find(|id| ![seed, named].contains(id)).unwrap();
    let target = vec![seed, named, third];
    let args = json!({ "replicas": [named], "org": record().org });
    let proof = signed(node(at), &w.app, "__set_replicas", &args);
    let begins = MoveStep::Begin {
        org: record().org,
        epoch: record().replicas_epoch,
    };
    let union = record().replicas;
    move_write(node(at), &w.app, &union, begins, &proof).await;
    move_write(node(at), &w.app, &[named], MoveStep::Finish, &proof).await;

    let ops = w.c.client(usize::try_from(named).unwrap() - 1);
    ops.use_api_key("ops-secret").await;
    // Its seed votes alone only until the restore's other nodes follow.
    let few = (ops.ops())
        .set_replicas(&w.app, vec![seed], Some(&harness::operator_sign))
        .await
        .unwrap_err();
    assert_eq!(few.code(), Some("TOO_FEW"), "{few}");
    let e = ops
        .ops()
        .set_replicas(&w.app, target.clone(), Some(&harness::operator_sign))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_LEADER"), "{e}");
    assert_eq!(record().replicas, [named]);
    assert!(record().restore.is_some());

    for i in 0..4 {
        node(i).set_peer_blobs(PeerBlobs::Accept);
    }
    drop(moving);
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let _moved = (ops.ops())
        .set_replicas(&w.app, target.clone(), Some(&harness::operator_sign))
        .await
        .unwrap();
    assert_eq!(sorted(record().replicas), sorted(target.clone()));
    until(EVENTUALLY, "the restore ended", || {
        record().restore.is_none()
    })
    .await;
    let voters = node(at).hosted(&w.app).unwrap().status().voters;
    assert_eq!(sorted(voters), sorted(target));
}

/// A restore whose seed votes with others ends though the app's record names a node that is gone:
/// one a move voted out before it stopped short of its last write.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_restore_ends_while_the_record_names_a_node_that_is_gone() {
    use calimero_node::node::PeerBlobs;
    use harness::poll::{found, until, EVENTUALLY};
    let (mut w, at) = stopped_restore(4).await;
    let node = |w: &crate::common::egress::World| w.c.nodes[at].as_ref().unwrap().node.clone();
    let seed = node(&w).config.node_id;
    let moving = found(EVENTUALLY, "the app is free to move", || {
        node(&w).begin_move(&w.app)
    })
    .await;
    for r in w.c.nodes.iter().flatten() {
        r.node.set_peer_blobs(PeerBlobs::Accept);
    }
    let replicas = node(&w).sys(|s| s.apps.records[&w.app].replicas.clone());
    let gone = *replicas.iter().find(|id| **id != seed).unwrap();
    let target: Vec<u64> = (1..=4).filter(|id| *id != gone).collect();
    let _proof = move_but_its_last_write(&w, at, &target).await;
    w.c.stop(usize::try_from(gone).unwrap() - 1).await;
    drop(moving);

    until(EVENTUALLY, "the restore ended", || {
        node(&w).sys(|s| s.apps.records[&w.app].restore.is_none())
    })
    .await;
    let record = node(&w).sys(|s| s.apps.records[&w.app].replicas.clone());
    assert!(record.contains(&gone), "{record:?}");
    let voters = node(&w).hosted(&w.app).unwrap().status().voters;
    assert_eq!(sorted(voters), target);
}

/// A move of an app under restore is refused while the restore's seed does not hold the backup
/// yet, and adds no node to the group, so the restore still loads the backup and ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_waits_until_a_restores_seed_holds_the_backup() {
    use harness::poll::{until, EVENTUALLY};
    let c = Cluster::start_with(4, |cfg| {
        calimero_node::testing::restore_resume_after(&cfg.data_dir, Duration::from_secs(3600));
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let _i = set(&alice, &kv, "a", "1").await;
    let (at, name) = back_up(&c, &kv).await;
    let node = &c.nodes[at].as_ref().unwrap().node;
    let me = node.config.node_id;
    let backup =
        calimero_node::backup::find(&backup_dir(&c, at), node.cluster_key(), &kv, &name).unwrap();
    let app = node.sys(|s| s.apps.records[&kv].clone());
    let mut replicas = vec![me];
    replicas.extend(app.replicas.iter().filter(|id| **id != me));
    let source = calimero_node::types::RestoreSource {
        name,
        sha256: backup.sha256,
        index: backup.index,
    };
    let args = node.sys(|s| {
        s.restore_args(
            &kv,
            &source,
            (&app.bundle, None),
            (app.group, &replicas),
            false,
        )
    });
    // Logged as a restore logs it, by a seed that stops there.
    let _group = node
        .hold_secrets_for_test(&kv, &source.sha256)
        .await
        .unwrap();
    let out = node
        .sys_write(&calimero_node::system::SystemCmd::RestoreApp {
            left: None,
            app_id: kv.clone(),
            replicas: replicas.clone(),
            bundle: app.bundle,
            compute_bundle: None,
            source,
            use_backup_secrets: false,
            proof: signed(node, &kv, "__restore_app", &args),
        })
        .await
        .unwrap();
    let status = || node.hosted_even_empty(&kv).map(|g| g.status());
    until(EVENTUALLY, "the seed leads the new group", || {
        status().is_some_and(|st| json!(st.group) == out["group"] && st.is_leader)
    })
    .await;

    let fourth = (1..=4).find(|id| !replicas.contains(id)).unwrap();
    let target = vec![me, replicas[1], fourth];
    let e = ops_at(&c, at)
        .await
        .ops()
        .set_replicas(&kv, target, Some(&harness::operator_sign))
        .await
        .expect_err("the seed does not hold the backup yet");
    assert_eq!(e.code(), Some("MOVE_IN_PROGRESS"), "{e}");
    let st = status().unwrap();
    assert_eq!((st.voters, st.learners), (vec![me], vec![]));

    calimero_node::testing::restore_resume_after(&node.config.data_dir, Duration::from_secs(1));
    until(EVENTUALLY, "the restore ended", || {
        node.sys(|s| s.apps.records[&kv].restore.is_none())
    })
    .await;
    assert_eq!(sorted(status().unwrap().voters), sorted(replicas));
    let index = set(&alice, &kv, "after", "1").await;
    assert_eq!(
        on_replica(&c, at, &alice, &kv, "a", index).await,
        json!("1")
    );
}

/// The voters of `app`'s group and its record's replicas, as node `i` holds them.
fn voters_and_record(c: &Cluster, i: usize, app: &str) -> (Vec<u64>, Vec<u64>) {
    let node = &c.nodes[i].as_ref().unwrap().node;
    let voters = node
        .hosted(app)
        .map_or_else(Vec::new, |g| g.status().voters);
    let named = node.sys(|s| s.apps.records[app].replicas.clone());
    (sorted(voters), sorted(named))
}

/// What a held replica move does with the app's nodes besides adding one.
#[derive(Clone, Copy, PartialEq)]
enum Leaves {
    Nobody,
    AFollower,
    ItsLeader,
}

/// Hold a replica move at `point`, one that adds a node and takes `leaves` out, and let its app go
/// to another organization with the record from before the move: the node that joins keeps its
/// copy, and the move ends on its target. A cluster held at 1.0.13 is raised between the two writes of
/// the app's move, to `raised_to` or this build's version, where the operator's statement names the
/// organization the app left and the move is sent again; one at this build's version all along (`None`)
/// refuses such a record, and the app stays.
async fn a_move_whose_app_leaves_ends(
    point: &'static str,
    leaves: Leaves,
    version: Option<&'static str>,
    raised_to: Option<&'static str>,
) {
    use crate::common::egress::{lands_before_root_knows, raise_between_the_writes};
    use calimero_node::testing::{advertise_cluster_version, hold_org_moves, parked_org_moves};
    use harness::poll::{until, EVENTUALLY};
    let c = Cluster::start_with(4, |cfg| {
        if version.is_some() {
            lands_before_root_knows(cfg);
        }
        advertise_cluster_version(&cfg.public_url, version);
    })
    .await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let kv = deploy(&alice, "kv").await;
    let _i = set(&alice, &kv, "a", "1").await;
    let at = leader_of(&c, &kv).await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let me = node(at).config.node_id;
    let mut target = node(at).sys(|s| s.apps.records[&kv].replicas.clone());
    let joins = (1..=4).find(|id| !target.contains(id)).unwrap();
    if leaves != Leaves::Nobody {
        let out = (target.iter()).position(|id| (*id == me) == (leaves == Leaves::ItsLeader));
        let _out = target.remove(out.unwrap());
    }
    target.push(joins);
    let acme = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap();
    let acme = acme["orgId"].as_str().unwrap().to_owned();
    until(EVENTUALLY, "Acme's group leads and holds Acme", || {
        (0..4).any(|i| {
            node(i).tenant_status(&acme).is_some_and(|st| st.is_leader)
                && node(i).tenant_seed(&acme, "").is_some_and(|(held, _)| held)
        })
    })
    .await;
    let dirs: Vec<PathBuf> = (0..4).map(|i| node(i).config.data_dir.clone()).collect();
    for dir in &dirs {
        hold_org_moves(dir, 0, true);
    }
    let mover = c.client(0);
    mover.use_session(alice.session().await.unwrap()).await;
    let leaving = tokio::spawn({
        let (kv, acme) = (kv.clone(), acme.clone());
        async move { mover.apps().app_move(&kv, &acme, None, Some(&mut pk)).await }
    });
    until(EVENTUALLY, "the organization move read the record", || {
        leaving.is_finished() || dirs.iter().any(|dir| parked_org_moves(dir, 0) == 1)
    })
    .await;
    assert!(!leaving.is_finished(), "{:?}", leaving.await);

    node(at).set_move_hold_limit(Duration::from_secs(60));
    node(at).stop_move_at(Some(point), false);
    let ops = ops_at(&c, at).await;
    let moving = tokio::spawn({
        let (kv, target) = (kv.clone(), target.clone());
        async move {
            ops.ops()
                .set_replicas(&kv, target, Some(&harness::operator_sign))
                .await
        }
    });
    until(EVENTUALLY, point, || node(at).move_held_at() == Some(point)).await;
    let raised = version == Some("1.0.13");
    for dir in &dirs {
        hold_org_moves(dir, 1, raised);
        hold_org_moves(dir, 0, false);
    }
    if raised {
        let nodes: Vec<_> = (0..4).map(|i| Arc::clone(node(i))).collect();
        raise_between_the_writes(&nodes, raised_to).await;
    }
    let left = leaving.await.unwrap();
    let leaves = version.is_some();
    match left {
        Ok(_) => assert!(leaves, "a record from before the replica move went along"),
        Err(e) => assert!(!leaves && e.to_string().contains("changed while"), "{e}"),
    }
    let joined = usize::try_from(joins).unwrap() - 1;
    until(EVENTUALLY, "the older record is Acme's, or none is", || {
        [at, joined].iter().all(|i| {
            node(*i).sys(|s| {
                let app = &s.apps.records[&kv];
                (app.org == acme) == leaves && !(leaves && app.replicas.contains(&joins))
            })
        })
    })
    .await;
    // Several passes of a node that drops what it holds no more.
    for _ in 0..20 {
        let copy = node(joined).hosted_even_empty(&kv);
        assert!(copy.is_some(), "a member's copy");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    node(at).stop_move_at(None, false);
    let moved = moving.await.unwrap();
    if raised && raised_to.is_none() {
        let e = moved.unwrap_err();
        assert_eq!(e.code(), Some("REJECTED"), "{e}");
        let ops = ops_at(&c, at).await;
        let ops = ops.ops();
        let again = ops.set_replicas(&kv, target.clone(), Some(&harness::operator_sign));
        let _moved = again.await.unwrap();
    } else {
        let _moved = moved.unwrap();
    }
    let both = (sorted(target.clone()), sorted(target.clone()));
    until(
        EVENTUALLY,
        "the move ended and its replicas hold the app",
        || {
            let ended = node(joined).sys(|s| s.apps.records[&kv].moving.is_none());
            ended && voters_and_record(&c, joined, &kv) == both
        },
    )
    .await;
    let index = set(&alice, &kv, "after", "1").await;
    for id in &target {
        let i = usize::try_from(*id).unwrap() - 1;
        let got = on_replica(&c, i, &alice, &kv, "a", index).await;
        assert_eq!(got, json!("1"), "node {id}");
    }
}

/// The newest cluster version whose operator statements name no organization.
const UNNAMED_ORG: Option<&str> = Some(Feature::CompressedSystemBackups.since());

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_ends_though_its_app_went_to_another_organization_after_its_voter_change() {
    a_move_whose_app_leaves_ends("voted", Leaves::AFollower, Some("1.0.13"), UNNAMED_ORG).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_ends_though_its_app_went_to_another_organization_before_its_voter_change() {
    a_move_whose_app_leaves_ends("voting", Leaves::AFollower, Some("1.0.13"), UNNAMED_ORG).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_that_adds_a_node_ends_though_its_app_went_to_another_organization() {
    a_move_whose_app_leaves_ends("voted", Leaves::Nobody, Some("1.0.13"), UNNAMED_ORG).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_that_votes_its_leader_out_ends_though_its_app_went_to_another_organization() {
    a_move_whose_app_leaves_ends("voted", Leaves::ItsLeader, Some("1.0.13"), UNNAMED_ORG).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_signed_for_the_organization_its_app_left_ends_when_sent_again() {
    a_move_whose_app_leaves_ends("voting", Leaves::AFollower, Some("1.0.13"), None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_that_voted_ends_when_sent_again_though_its_app_went_to_another_organization() {
    a_move_whose_app_leaves_ends("voted", Leaves::AFollower, Some("1.0.13"), None).await;
}

/// Below the cluster version that names moves too, where such a move writes the record once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_without_steps_that_adds_a_node_ends_though_its_app_went_to_another_organization() {
    a_move_whose_app_leaves_ends("voted", Leaves::Nobody, Some("1.0.0"), None).await;
}

/// At this build's version the older record does not go along, wherever the replica move is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_stays_when_its_replicas_move_before_its_organization_lets_go() {
    a_move_whose_app_leaves_ends("voting", Leaves::AFollower, None, None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_stays_when_its_leader_is_voted_out_before_its_organization_lets_go() {
    a_move_whose_app_leaves_ends("voted", Leaves::ItsLeader, None, None).await;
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
    let _let_go = LetGo(at.to_owned(), release);
    hold(at, SYSTEM_GROUP);
    let mut founder = calimero_node::run(config(1)).await.unwrap();
    let seeded = "the founder holds the state of the backup";
    harness::poll::until(EVENTUALLY, seeded, || holds_the_state(&founder)).await;
    if second_start {
        stop_at_a_held_step(founder, at, release).await;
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
    let hold = |dir: &std::path::Path, group| hold_build(dir, group, BuildPoint::Read);
    each_node_holds_the_state(hold, release_build, true).await;
}
