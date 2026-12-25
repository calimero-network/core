//! The recovery disk (`--recovery-dir`): backups sealed to the key of whoever
//! upgrades each app, which open with that key alone. Where the operator
//! upgrades apps, its key opens everything: after every mero-kms the cluster
//! used is gone (so no node's K_r, and no copy of K_c, is left), one node's
//! recovery disk founds the cluster again under a new K_c
//! (`--bootstrap --recover-from`, `POST /ops/recover`), and each app comes back
//! from its own file (`POST /ops/apps/{app}/restore { recovery }`).
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

#![allow(
    clippy::result_large_err,
    reason = "the helpers pass on calimero_client::Error as the client returns it"
)]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Policy, Request};
use calimero_node::recovery_disk::{self as disk, Kind};
use calimero_node::system::{Authority, BackupHolder};
use futures_util::StreamExt;
use reqwest::Method;
use serde_json::{json, Value};

use crate::common::{egress, ExportFile};
use crate::harness;

use harness::{home_org, kv_wasm, operator_sign, signed_up, typed, wire, Cluster};

fn operator_upgrades(config: &mut calimero_node::Config) {
    config.governance.app_upgrades = Authority::Operator;
}

async fn ops(url: &str) -> Client {
    let cl = Client::connect(
        url,
        Policy {
            allow_mock: true,
            ..Policy::default()
        },
    )
    .unwrap();
    cl.use_api_key("ops-secret").await;
    cl
}

/// Deploy the kv fixture as `cl`; answers the app's id.
async fn deploy(cl: &Client) -> String {
    let bundle = cl.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let created = cl
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle })))
        .await
        .map(wire)
        .unwrap();
    created["appId"].as_str().unwrap().to_owned()
}

async fn put(cl: &Client, app: &str, key: &str, value: &str) {
    let _i = cl
        .apps()
        .call(
            app,
            "set",
            Some(json!({ "key": key, "value": value })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
}

async fn get(cl: &Client, app: &str, key: &str) -> Result<Value, calimero_client::Error> {
    cl.apps()
        .view(
            app,
            "get",
            Some(json!({ "key": key })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .map(|v| v.result)
}

/// The newest file in `dir` whose name starts `prefix`.
fn newest(dir: &Path, prefix: &str) -> String {
    let mut names = disk::files_of(dir, prefix).unwrap();
    let last = names
        .pop()
        .unwrap_or_else(|| panic!("no {prefix} file in {}", dir.display()));
    last.file_name().unwrap().to_string_lossy().into_owned()
}

/// `{ file, key }` for `name` in `dir`: the data key the holder's secret opens.
fn opened(dir: &Path, name: &str, secret: &[u8; 32]) -> Value {
    let header = disk::read(&dir.join(name)).unwrap().header;
    let key = disk::open_key(&header, secret).unwrap();
    json!({ "file": name, "key": hex::encode(*key) })
}

/// Every mero-kms of a cluster is gone: no node's K_r, no copy of its K_c.
/// The operator, who upgrades its apps, holds the key one surviving recovery
/// disk opens with: the cluster is founded again from it under a new K_c,
/// people sign in again with what they had, and the app comes back with its
/// data and takes writes. Nothing on the disk opens without the key, and a
/// file of another app, or another holder's key, is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_comes_back_from_its_recovery_disk_after_every_kms_is_gone() {
    let mut old = Cluster::start_with(3, operator_upgrades).await;
    let (alice, _pk) = signed_up(&old, 0, "alice").await;
    let kv = deploy(&alice).await;
    for (k, v) in [("a", "1"), ("b", "2")] {
        put(&alice, &kv, k, v).await;
    }

    // Without a key nothing is written.
    let survivor = old.nodes[1].as_ref().unwrap().node.clone();
    let pass = survivor.write_recovery().await.unwrap();
    assert_eq!(pass.written, 0);
    assert!(pass.without_key >= 1, "{pass:?}");

    let (secret, public) = disk::new_keypair();
    let set = ops(&old.urls[0])
        .await
        .ops()
        .set_backup_key(&hex::encode(public), Some(&operator_sign))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(set["holder"], json!({ "kind": "operator" }));
    assert_eq!(set["apps"], 1);

    // The survivor's recovery disk, once it knows the key.
    let mut written = 0;
    for _ in 0..100 {
        written += survivor.write_recovery().await.unwrap().written;
        if written >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(written >= 3, "the system, the app and its code: {written}");
    let recovery: PathBuf = survivor.config.recovery_dir.clone().unwrap();
    let at = disk::holder_dir(&recovery, &BackupHolder::Operator);
    // A second pass with nothing new writes nothing.
    assert_eq!(survivor.write_recovery().await.unwrap().written, 0);
    // Only the holder's key opens a file.
    let app_file = newest(&at, &format!("app-{kv}."));
    let header = disk::read(&at.join(&app_file)).unwrap().header;
    assert_eq!(header.kind, Kind::App);
    let (stranger, _) = disk::new_keypair();
    assert!(disk::open_key(&header, &stranger).is_err());

    let name = old.name.clone();
    let disk_copy = tempfile::tempdir().unwrap();
    copy_dir(&recovery, disk_copy.path());
    for i in 0..3 {
        old.stop(i).await;
    }

    // A new cluster of the same name, governance and operator key, on a new
    // storage key: nothing of the old K_r or K_c is left.
    let ports: Vec<u16> = (0..3).map(|_| harness::free_port()).collect();
    let peers: BTreeMap<u64, String> = ports
        .iter()
        .enumerate()
        .map(|(i, p)| (i as u64 + 1, format!("http://127.0.0.1:{p}/")))
        .collect();
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let config = |id: u64| {
        let mut c = harness::node_config(id, &peers, dirs[id as usize - 1].path());
        c.cluster.clone_from(&name);
        c.storage_key = [44; 32];
        operator_upgrades(&mut c);
        c
    };
    let mut founder_config = config(1);
    founder_config.recover_from = Some(disk_copy.path().to_owned());
    let backups = tempfile::tempdir().unwrap();
    founder_config.backup_dir = Some(backups.path().to_owned());
    let founder = calimero_node::run(founder_config).await.unwrap();
    let op = ops(&peers[&1]).await;
    let e = founder.node.backup().await.unwrap_err();
    assert!(e.to_string().contains("waits to found"), "{e:#}");

    let disk_at = disk::holder_dir(disk_copy.path(), &BackupHolder::Operator);
    let system = newest(&disk_at, "system.");
    let code: Vec<Value> = disk::files_of(&disk_at, "code-")
        .unwrap()
        .iter()
        .map(|p| opened(&disk_at, &p.file_name().unwrap().to_string_lossy(), &secret))
        .collect();
    // A key that does not open the file is refused, and nothing changes.
    let mut wrong = opened(&disk_at, &system, &secret);
    wrong["key"] = json!(hex::encode([7_u8; 32]));
    let e = op
        .ops()
        .recover(typed(wrong), Some(typed(json!(code))))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_RECOVERY_FILE"), "{e}");
    let out = op
        .ops()
        .recover(
            typed(opened(&disk_at, &system, &secret)),
            Some(typed(json!(code))),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(out["apps"], 1, "{out}");
    // Once is all: the state is no longer empty.
    let e = op
        .ops()
        .recover(
            typed(opened(&disk_at, &system, &secret)),
            Some(typed(json!(code))),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_RECOVERING"), "{e}");

    let mut others = Vec::new();
    for id in [2, 3] {
        others.push(calimero_node::run(config(id)).await.unwrap());
    }
    crate::harness::poll::until(
        Duration::from_millis(30000),
        "the restarted nodes know all three nodes",
        || {
            others
                .iter()
                .all(|r| r.node.sys(|s| s.fleet.nodes.len() == 3))
        },
    )
    .await;

    // Alice is back with her refresh token; her app waits for its file.
    let cl = Client::connect(
        &peers[&1],
        Policy {
            allow_mock: true,
            ..Policy::default()
        },
    )
    .unwrap();
    cl.use_session(alice.session().await.unwrap()).await;
    let _fresh = cl.refresh().await.unwrap();
    let e = get(&cl, &kv, "a").await.unwrap_err();
    assert_eq!(e.code(), Some("APP_RESTORING"), "{e}");

    let restored = op
        .ops()
        .restore(
            &kv,
            None,
            Some(typed(opened(&disk_at, &app_file, &secret))),
            Some(&operator_sign),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        restored["status"]["voters"].as_array().unwrap().len(),
        3,
        "{restored}"
    );
    for (k, v) in [("a", "1"), ("b", "2")] {
        let got = get(&cl, &kv, k).await.unwrap();
        assert_eq!(got, json!(v), "{k}");
    }
    put(&cl, &kv, "after", "1").await;

    founder.stop().await;
    for r in others {
        r.stop().await;
    }
}

/// `POST /recover/holder` with `body`'s files, signed by the operator when `signed`.
async fn recover_holder(
    cl: &Client,
    body: &Value,
    signed: bool,
) -> Result<calimero_client::types::HolderRecovered, calimero_client::Error> {
    cl.public()
        .restore_recover_holder(
            body["holder"].as_str().unwrap(),
            typed(body["slice"].clone()),
            Some(typed(body["apps"].clone())),
            Some(typed(body["code"].clone())),
            signed.then_some(&operator_sign as &calimero_client::OperatorSigner<'_>),
        )
        .await
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().filter_map(Result::ok) {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            let _bytes = std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Where owners upgrade apps, an account's own apps (its personal
/// organization's, made at sign-up) open with that organization's key, which
/// the account sets: the operator holds none. On a new cluster, the account's
/// device opens its files and sends their keys; the operator admits the import
/// with its signature; the organization, the account, its passkey and its app
/// come back, and it signs in with the passkey it had.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_accounts_apps_come_back_with_its_own_key_on_a_new_cluster() {
    let mut old = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let kv = deploy(&alice).await;
    put(&alice, &kv, "a", "1").await;
    let account = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mine = home_org(&alice).await;
    let holder = BackupHolder::Org(mine.clone());
    // A file of the app: its segments go to the disk beside the app's file,
    // each sealed under a key of the app's.
    let plain: Vec<u8> = (0..5_000_u32).map(|i| (i % 251) as u8).collect();
    let uploaded = alice
        .call_with_body(&kv, "putBody", &json!({}), None, plain.clone())
        .await
        .unwrap();
    let file_id = uploaded.result.as_str().unwrap().to_owned();

    let (secret, public) = disk::new_keypair();
    let set = alice
        .orgs()
        .set_backup_key(&mine, &hex::encode(public), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(set["holder"], json!({ "kind": "org", "id": mine }));
    assert_eq!(set["apps"], 1);
    // Here the owner upgrades apps: the operator holds no key.
    let e = ops(&old.urls[0])
        .await
        .ops()
        .set_backup_key(&hex::encode(public), Some(&operator_sign))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");

    let survivor = old.nodes[2].as_ref().unwrap().node.clone();
    let mut written = 0;
    for _ in 0..100 {
        written += survivor.write_recovery().await.unwrap().written;
        if written >= 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        written >= 4,
        "the organization's slice, its app, code and a segment: {written}"
    );
    let disk_copy = tempfile::tempdir().unwrap();
    copy_dir(
        &survivor.config.recovery_dir.clone().unwrap(),
        disk_copy.path(),
    );
    for i in 0..3 {
        old.stop(i).await;
    }

    // Another cluster, which never held the account; the disk is attached to
    // its first node.
    let copy = disk_copy.path().to_owned();
    let new = Cluster::start_with(3, move |c| {
        if c.node_id == 1 {
            c.recovery_dir = Some(copy.clone());
        }
    })
    .await;
    egress::activate_nodes(&new.urls, &new.nodes).await;
    let at = disk::holder_dir(disk_copy.path(), &holder);
    let code: Vec<Value> = disk::files_of(&at, "code-")
        .unwrap()
        .iter()
        .map(|p| opened(&at, &p.file_name().unwrap().to_string_lossy(), &secret))
        .collect();
    let body = json!({
        "holder": holder.key(),
        "slice": opened(&at, &newest(&at, "holder."), &secret),
        "apps": [opened(&at, &newest(&at, &format!("app-{kv}.")), &secret)],
        "code": code,
    });
    let device = new.client(0);
    // The cluster has not admitted it yet.
    let e = recover_holder(&device, &body, false).await.unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    // An app another import holds is left to it, before anything is logged.
    let first = &new.nodes[0].as_ref().unwrap().node;
    let claimed = first.begin_move(&kv).unwrap();
    let e = recover_holder(&device, &body, true).await.unwrap_err();
    assert!(e.is_unavailable(), "{e}");
    assert!(first.sys(|s| !s.apps.records.contains_key(&kv)));
    drop(claimed);
    let out = recover_holder(&device, &body, true)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        out["apps"][0]["status"]["voters"].as_array().unwrap().len(),
        3,
        "{out}"
    );
    // Once: the account is here now.
    let e = recover_holder(&device, &body, true).await.unwrap_err();
    assert!(e.to_string().contains("holds that"), "{e}");

    let cl = new.client(1);
    let _session = cl.sign_in(&mut pk).await.unwrap();
    let info = cl
        .apps()
        .view(&kv, "file", Some(json!({ "name": file_id })), None, None)
        .await
        .map(|v| v.result)
        .unwrap();
    assert_eq!(info["size"], json!("5000"));
    // Its segment came back off the disk, opened under the old cluster's key.
    assert!(cl.export_file(&kv, &file_id).await.unwrap() == plain);
    assert_eq!(
        cl.auth().me().await.map(wire).unwrap()["accountId"],
        account
    );
    let got = get(&cl, &kv, "a").await.unwrap();
    assert_eq!(got, json!("1"));
    // The events of before stay behind, and a stream from the first entry missed none.
    let mut events = Box::pin(cl.events(&kv, 1).await.unwrap());
    put(&cl, &kv, "after", "1").await;
    let first = tokio::time::timeout(Duration::from_secs(20), events.next()).await;
    let (_id, kind, data) = first.unwrap().unwrap();
    assert_eq!((kind.as_str(), &data["key"]), ("Inserted", &json!("after")));
    // The organization's files keep going to the key they were sealed to.
    let key = cl.orgs().backup_key(&mine).await.map(wire).unwrap();
    assert_eq!(key["key"]["publicKey"], hex::encode(public));
}

/// An import brings back every app it can: one whose bytes the other nodes refuse is answered as
/// the import's failure, after the others are restored; and a caller that disconnects once the
/// import is logged leaves it to run to its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_import_goes_on_past_an_app_that_fails_and_a_caller_that_left() {
    use calimero_node::node::PeerBlobs;
    use harness::poll::{until, EVENTUALLY};
    let mut old = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let (filed, plain) = (deploy(&alice).await, deploy(&alice).await);
    put(&alice, &plain, "a", "1").await;
    let _file = alice
        .call_with_body(&filed, "putBody", &json!({}), None, vec![7; 5_000])
        .await
        .unwrap();
    let mine = home_org(&alice).await;
    let (secret, public) = disk::new_keypair();
    let _set = alice
        .orgs()
        .set_backup_key(&mine, &hex::encode(public), Some(&mut pk))
        .await
        .unwrap();
    let survivor = old.nodes[2].as_ref().unwrap().node.clone();
    let mut written = 0;
    for _ in 0..100 {
        written += survivor.write_recovery().await.unwrap().written;
        if written >= 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        written >= 5,
        "the slice, two apps, code, a segment: {written}"
    );
    let disk_copy = tempfile::tempdir().unwrap();
    let recovery_dir = survivor.config.recovery_dir.clone().unwrap();
    copy_dir(&recovery_dir, disk_copy.path());
    // An older file of the app stays beside the one the import names.
    put(&alice, &filed, "later", "1").await;
    until(EVENTUALLY, "the survivor applied the write", || {
        let applied = |i: usize| {
            let node = &old.nodes[i].as_ref().unwrap().node;
            node.hosted(&filed).unwrap().status().applied
        };
        applied(2) >= applied(0).max(applied(1))
    })
    .await;
    assert!(survivor.write_recovery().await.unwrap().written >= 1);
    copy_dir(&recovery_dir, disk_copy.path());
    for i in 0..3 {
        old.stop(i).await;
    }
    let holder = BackupHolder::Org(mine);
    let at = disk::holder_dir(disk_copy.path(), &holder);
    let file = |name: &str| opened(&at, name, &secret);
    let code: Vec<Value> = disk::files_of(&at, "code-")
        .unwrap()
        .iter()
        .map(|p| file(&p.file_name().unwrap().to_string_lossy()))
        .collect();
    let app = |id: &str| file(&newest(&at, &format!("app-{id}.")));
    let body = json!({
        "holder": holder.key(),
        "slice": file(&newest(&at, "holder.")),
        "apps": [app(&filed), app(&plain)],
        "code": code,
    });
    let fresh = |peers: PeerBlobs| {
        let copy = disk_copy.path().to_owned();
        async move {
            let new = Cluster::start_with(3, move |c| {
                // Only the import itself seeds what it brings back.
                calimero_node::testing::restore_resume_after(
                    &c.data_dir,
                    Duration::from_secs(3600),
                );
                if c.node_id == 1 {
                    c.recovery_dir = Some(copy.clone());
                }
            })
            .await;
            for i in 1..3 {
                new.nodes[i].as_ref().unwrap().node.set_peer_blobs(peers);
            }
            new
        }
    };
    let ended = |c: &Cluster, app: &str| {
        let node = &c.nodes[0].as_ref().unwrap().node;
        node.sys(|s| (s.apps.records.get(app)).is_some_and(|a| a.restore.is_none()))
            && (node.hosted(app)).is_some_and(|g| g.status().voters.len() == 3)
    };

    let new = fresh(PeerBlobs::RefuseSegments).await;
    let e = recover_holder(&new.client(0), &body, true)
        .await
        .unwrap_err();
    assert!(e.is_unavailable(), "{e}");
    assert!(e.to_string().contains(&filed), "{e}");
    assert!(!ended(&new, &filed));
    assert!(ended(&new, &plain));
    // The one that did not come back does from the file the import named, one that did does not.
    for i in 1..3 {
        let node = &new.nodes[i].as_ref().unwrap().node;
        node.set_peer_blobs(PeerBlobs::Accept);
    }
    let again = |id: String, recovery: Value| {
        let url = new.urls[0].clone();
        async move {
            let restore = Request::new(Method::POST, format!("ops/apps/{id}/restore"));
            let restore = restore.json(json!({ "recovery": recovery }));
            let ops = ops(&url).await;
            let transport = ops.transport();
            transport
                .approved(restore, None, Some(&operator_sign))
                .await
        }
    };
    let files = disk::files_of(&at, &format!("app-{filed}.")).unwrap();
    let older = files[0].file_name().unwrap().to_string_lossy().into_owned();
    assert_ne!(older, newest(&at, &format!("app-{filed}.")));
    for (id, other) in [(&plain, app(&plain)), (&filed, file(&older))] {
        let e = again(id.clone(), other).await.unwrap_err();
        assert_eq!(e.code(), Some("BAD_RECOVERY_FILE"), "{e}");
        assert!(e.to_string().contains("was written for"), "{e}");
    }
    let _restored = again(filed.clone(), app(&filed)).await.unwrap();
    until(EVENTUALLY, "the app came back from its file", || {
        ended(&new, &filed)
    })
    .await;
    drop(new);

    let new = fresh(PeerBlobs::Delay(1_000)).await;
    let device = new.client(0);
    let import = tokio::spawn(async move { recover_holder(&device, &body, true).await });
    let first = &new.nodes[0].as_ref().unwrap().node;
    until(EVENTUALLY, "the import is logged", || {
        first.sys(|s| s.apps.records.contains_key(&filed))
    })
    .await;
    import.abort();
    until(EVENTUALLY, "both apps came back", || {
        ended(&new, &filed) && ended(&new, &plain)
    })
    .await;
}

/// An import waits until every node runs this release, before any file is looked at: a file of a
/// newer cluster can hold state an older replica would not keep.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_import_waits_until_every_node_runs_this_release() {
    let recovery = tempfile::tempdir().unwrap();
    let dir = recovery.path().to_owned();
    let c = Cluster::start_with(3, move |cfg| {
        cfg.release = if cfg.node_id == 3 { "0.9.0" } else { "1.0.0" }.into();
        cfg.recovery_dir = Some(dir.clone());
    })
    .await;
    let file = json!({ "file": "holder.1", "key": "00".repeat(32) });
    let body = json!({ "holder": "org:gone", "slice": file, "apps": [], "code": [] });
    let e = recover_holder(&c.client(0), &body, false)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UPGRADE_PENDING"), "{e}");
    assert_eq!(e.details().unwrap()["nodes"][0]["release"], "0.9.0", "{e}");
}

/// Writes the recovery disk of `node` until a pass finds nothing more to write.
async fn write_all(node: &calimero_node::Node) {
    crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the recovery disk is written",
        || async {
            match node.write_recovery().await.unwrap().written {
                0 => Ok(()),
                n => Err(n),
            }
        },
    )
    .await;
}

/// The segments of `app`'s files as `node`'s state lists them.
fn segments_of(node: &calimero_node::Node, app: &str) -> Vec<String> {
    let g = node.hosted(app).unwrap();
    g.read_local(|m, _| m.listed_segments())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[allow(
    clippy::disallowed_methods,
    reason = "the test drops the node's stored bytes directly, off any runtime path"
)]
async fn a_pass_brings_the_file_an_earlier_one_lacked_and_keeps_an_unchanged_apps() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let mine = home_org(&alice).await;
    let (_secret, public) = disk::new_keypair();
    let _set = alice
        .orgs()
        .set_backup_key(&mine, &hex::encode(public), Some(&mut pk))
        .await
        .unwrap();
    let (idle, busy) = (deploy(&alice).await, deploy(&alice).await);
    let _file = alice
        .call_with_body(&idle, "putBody", &json!({}), None, vec![7; 5_000])
        .await
        .unwrap();

    let node = c.nodes[c.app_leader(&idle).unwrap()].as_ref().unwrap();
    let node = node.node.clone();
    let segments = segments_of(&node, &idle);
    let [hash] = segments.as_slice() else {
        panic!("one segment: {segments:?}");
    };
    let bytes = node.engine.get_segment(hash).unwrap().unwrap();
    let at = disk::holder_dir(
        node.config.recovery_dir.as_deref().unwrap(),
        &BackupHolder::Org(mine),
    );
    let on_disk = || -> Vec<PathBuf> {
        let entries = std::fs::read_dir(&at).unwrap();
        (entries.map(|e| e.unwrap().path()))
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("seg-"))
            .collect()
    };

    // The app's file is written while this node lacks the segment. A node fetches a listed
    // segment it lacks from another replica, so every node drops it until none holds it.
    let nodes: Vec<_> = c.nodes.iter().flatten().map(|n| n.node.clone()).collect();
    while nodes.iter().any(|n| n.engine.has_segment(hash).unwrap()) {
        for n in &nodes {
            n.engine.delete_segment(hash).unwrap();
        }
    }
    write_all(&node).await;
    let written = newest(&at, &format!("app-{idle}."));
    assert!(on_disk().is_empty());
    node.engine.put_segment(hash, &bytes).unwrap();
    write_all(&node).await;
    let [file] = &on_disk()[..] else {
        panic!("one segment on the disk: {:?}", on_disk());
    };
    assert_eq!(newest(&at, &format!("app-{idle}.")), written);

    // Another app of the holder changes long after: the idle one's segment is still needed.
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
    let opened = std::fs::File::options().write(true).open(file).unwrap();
    opened.set_modified(long_ago).unwrap();
    put(&alice, &busy, "a", "1").await;
    write_all(&node).await;
    // Its age shows that it is the same file.
    let age = file.metadata().unwrap().modified().unwrap().elapsed();
    assert!(
        age.unwrap() > Duration::from_secs(7 * 24 * 3600),
        "an unchanged app keeps its segment"
    );
}

/// An app restored into a new group is on the recovery disk at that group's low index, beside the
/// files of the group before, which stand at higher ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restored_app_stays_on_the_recovery_disk_at_its_new_groups_index() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let mine = home_org(&alice).await;
    let (_secret, public) = disk::new_keypair();
    let _set = alice
        .orgs()
        .set_backup_key(&mine, &hex::encode(public), Some(&mut pk))
        .await
        .unwrap();
    let kv = deploy(&alice).await;
    for n in 0..20 {
        put(&alice, &kv, "a", &n.to_string()).await;
    }
    let at = c.app_leader(&kv).unwrap();
    let node = c.nodes[at].as_ref().unwrap().node.clone();
    for n in 0..disk::KEEP {
        put(&alice, &kv, "b", &n.to_string()).await;
        write_all(&node).await;
    }
    let dir = disk::holder_dir(
        node.config.recovery_dir.as_deref().unwrap(),
        &BackupHolder::Org(mine),
    );
    let groups = || -> Vec<u64> {
        let files = disk::files_of(&dir, &format!("app-{kv}.")).unwrap();
        (files.iter().map(|f| disk::read(f).unwrap().header.group)).collect()
    };
    let before = node.hosted(&kv).unwrap().id();
    assert_eq!(groups(), [before; disk::KEEP]);

    let _written = node.backup_everything().await.unwrap();
    let restored = ops(&c.urls[at])
        .await
        .ops()
        .restore(&kv, None, None, Some(&operator_sign))
        .await
        .map(wire)
        .unwrap();
    let now = restored["group"].as_u64().unwrap();
    harness::poll::until(harness::poll::EVENTUALLY, "the restore ended here", || {
        node.sys(|s| s.apps.records[&kv].restore.is_none())
    })
    .await;
    write_all(&node).await;
    let kept = groups();
    assert!(kept.contains(&now), "{kept:?} holds none of group {now}");
}
