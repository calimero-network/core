//! `GET /ops/status` says whether what `--backup-dir` holds would open: the cluster key's copy
//! for this node's release, and each group's newest backup, good only while that copy is
//! ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).

use calimero_client::Client;
use serde_json::{json, Value};

use crate::harness;
use harness::{home_org, kv_wasm, signed_up, typed, wire, Cluster};

async fn status(ops: &Client) -> Value {
    ops.ops().status(None, None).await.map(wire).unwrap()
}

/// The newest backup of each control-plane group, by group id.
async fn control_groups(ops: &Client) -> Vec<Value> {
    let page = ops.ops().groups(None, None).await.map(wire).unwrap();
    page["items"].as_array().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_status_says_whether_the_backups_and_the_key_copy_open() {
    let c = Cluster::start_dense(1).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let dir = node.config.backup_dir.clone().unwrap();
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    assert_eq!(
        status(&ops).await["backups"],
        json!({ "checkedAt": null, "keyCopy": null, "groups": 0, "good": 0 }),
        "no pass has ended yet"
    );

    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = home_org(&alice).await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let created = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap();

    let _report = node.backup_everything().await.unwrap();
    let s = status(&ops).await;
    let (groups, checked_at) = (&s["backups"]["groups"], &s["backups"]["checkedAt"]);
    assert_eq!(s["backups"]["good"], *groups, "{s}");
    assert!(checked_at.as_u64().unwrap() > 0, "{s}");
    let copy = &s["backups"]["keyCopy"];
    assert_eq!(
        (&copy["release"], &copy["good"]),
        (&json!("test"), &json!(true)),
        "{s}"
    );
    assert!(copy["writtenAt"].as_u64().unwrap() > 0, "{s}");
    let item = &s["items"][0];
    assert_eq!(item["app"], app, "{s}");
    assert_eq!(item["backup"]["good"], true, "{s}");
    assert_eq!(item["backup"]["index"], item["status"]["applied"], "{s}");
    assert!(item["backup"]["writtenAt"].as_u64().unwrap() > 0, "{s}");
    let control = control_groups(&ops).await;
    for g in &control {
        assert_eq!(g["backup"]["good"], true, "{g}");
    }
    assert_eq!(groups.as_u64().unwrap() as usize, control.len() + 1, "{s}");

    // A copy of the cluster key that does not open: no backup is good, and the backup says so.
    let copy = dir.join("cluster-key").join("test");
    std::fs::write(&copy, b"damaged").unwrap();
    let e = node.backup_everything().await.unwrap_err();
    assert!(format!("{e:#}").contains("cluster-key"), "{e:#}");
    assert_eq!(std::fs::read(&copy).unwrap(), b"damaged", "left as it is");
    let s = status(&ops).await;
    assert_eq!(s["backups"]["keyCopy"]["good"], false, "{s}");
    assert_eq!(s["backups"]["good"], 0, "{s}");
    assert_eq!(s["items"][0]["backup"]["good"], false, "{s}");
    assert_eq!(s["items"][0]["backup"]["reason"], "keyCopy", "{s}");
    assert_eq!(control_groups(&ops).await[0]["backup"]["good"], false);

    // Moved away, it is written again; the app's backup then loses its manifest.
    std::fs::remove_file(&copy).unwrap();
    for entry in std::fs::read_dir(dir.join(app)).unwrap().flatten() {
        if entry.path().extension().is_some_and(|x| x == "manifest") {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    let _report = node.backup_everything().await.unwrap();
    let s = status(&ops).await;
    let b = &s["backups"];
    assert_eq!(b["keyCopy"]["good"], true, "{s}");
    assert_eq!(
        b["good"].as_u64().unwrap() + 1,
        b["groups"].as_u64().unwrap(),
        "{s}"
    );
    let backup = &s["items"][0]["backup"];
    assert_eq!(
        (&backup["good"], &backup["reason"]),
        (&json!(false), &json!("unreadable")),
        "{s}"
    );
}

/// A group whose backup fails is not reported good on the strength of an earlier one.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_whose_backup_fails_is_not_good() {
    use std::os::unix::fs::PermissionsExt;

    let c = Cluster::start_dense(1).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let dir = node.config.backup_dir.clone().unwrap();
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _account = signed_up(&c, 0, "alice").await;
    let _report = node.backup_everything().await.unwrap();
    let s = status(&ops).await;
    assert_eq!(s["backups"]["good"], s["backups"]["groups"], "{s}");
    let earlier = control_groups(&ops).await[0]["backup"].clone();

    let _account = signed_up(&c, 0, "bob").await;
    let system = dir.join("system");
    let mode = |m| std::fs::set_permissions(&system, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o500);
    let e = node.backup_everything().await.unwrap_err();
    mode(0o700);
    assert!(format!("{e:#}").contains("system"), "{e:#}");
    let s = status(&ops).await;
    let (good, groups) = (&s["backups"]["good"], &s["backups"]["groups"]);
    assert_eq!(good.as_u64().unwrap() + 1, groups.as_u64().unwrap(), "{s}");
    let root = control_groups(&ops).await[0]["backup"].clone();
    assert_eq!(root["good"], false, "{root}");
    assert_eq!(root["reason"], "failed", "{root}");
    assert_eq!(root["index"], earlier["index"], "{root}");
    assert_eq!(root["writtenAt"], earlier["writtenAt"], "{root}");
}

/// A group whose Raft core stopped on a node stays where it stopped: its backup there is whole and
/// at what the node applied, and still not good.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_group_s_backup_is_not_good() {
    let c = Cluster::start(3).await;
    let _account = signed_up(&c, 0, "alice").await;
    let leading = |i: &usize| c.nodes[*i].as_ref().unwrap().node.system.status().is_leader;
    let leader = (0..3).find(leading).unwrap();
    let follower = (leader + 1) % 3;
    let node = &c.nodes[follower].as_ref().unwrap().node;
    let ops = c.client(follower);
    ops.use_api_key("ops-secret").await;
    let _report = node.backup_everything().await.unwrap();
    let root = control_groups(&ops).await[0]["backup"].clone();
    assert_eq!(root["good"], true, "{root}");

    let system = calimero_node::node::SYSTEM_GROUP;
    calimero_log::testing::fail_applies(c._dirs[follower].path(), system, u32::MAX);
    let _account = signed_up(&c, leader, "bob").await;
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the follower's system group stops",
        || node.system.stopped().is_some(),
    )
    .await;
    let _report = node.backup_everything().await;
    let root = control_groups(&ops).await[0]["backup"].clone();
    assert_eq!(
        (&root["good"], &root["reason"]),
        (&json!(false), &json!("stopped")),
        "{root}"
    );
}

/// A node that cannot confirm it holds what a group's leader committed backs up what it has, and
/// does not call it good: the copy may be an old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_of_a_group_no_leader_confirms_is_not_good() {
    let mut c = Cluster::start_with(3, |config| {
        config.read_wait = std::time::Duration::from_millis(500);
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = home_org(&alice).await;
    let node = std::sync::Arc::clone(&c.nodes[2].as_ref().unwrap().node);
    let ops = c.client(2);
    ops.use_api_key("ops-secret").await;
    let mut groups = Vec::new();
    for _ in 0..50 {
        let _report = node.backup_everything().await.unwrap();
        groups = control_groups(&ops).await;
        if groups.len() > 5 && groups.iter().all(|g| g["backup"]["good"] == true) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(groups.len() > 5, "{groups:?}");
    for g in &groups {
        assert_eq!(g["backup"]["good"], true, "{g}");
    }

    c.stop(0).await;
    c.stop(1).await;
    let _report = node.backup_everything().await.unwrap();
    for g in control_groups(&ops).await {
        assert_eq!(
            (&g["backup"]["good"], &g["backup"]["reason"]),
            (&json!(false), &json!("behind")),
            "{g}"
        );
    }
}
