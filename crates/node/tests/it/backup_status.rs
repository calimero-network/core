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
        (&backup["good"], &backup["writtenAt"]),
        (&json!(false), &Value::Null),
        "{s}"
    );
}
