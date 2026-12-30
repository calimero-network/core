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
use std::sync::Arc;
use std::time::Duration;

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Policy, Request};
use calimero_control_plane::system::shard::SYSTEM_GROUP;
use calimero_log::testing::{build_waiting, hold_build, release_build, BuildPoint};
use calimero_node::backup;
use calimero_node::cluster_key::{self, Founding};
use calimero_node::recovery_disk::{self as disk, Kind};
use calimero_node::system::{Authority, BackupHolder, SystemState};
use calimero_node::testing;
use futures_util::StreamExt;
use reqwest::Method;
use serde_json::{json, Value};

use crate::common::egress::{self, join, post};
use crate::common::ExportFile;
use crate::harness;

use harness::poll::EVENTUALLY;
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

/// A pass writes what changed since the last file, though both changes fell within one second.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_change_in_the_second_of_the_last_recovery_file_is_in_the_next() {
    let c = Cluster::start_with(1, operator_upgrades).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (secret, public) = disk::new_keypair();
    let _set = ops(&c.urls[0])
        .await
        .ops()
        .set_backup_key(&hex::encode(public), Some(&operator_sign))
        .await
        .unwrap();
    let node = &c.nodes[0].as_ref().unwrap().node;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let into_second = Duration::from_nanos(now.unwrap().subsec_nanos().into());
    tokio::time::sleep(Duration::from_secs(1) - into_second).await;
    for name in ["first", "second"] {
        let _org = alice.orgs().create(name, None, None).await.unwrap();
        let _pass = node.write_recovery().await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let _pass = node.write_recovery().await.unwrap();

    let at = disk::holder_dir(
        node.config.recovery_dir.as_deref().unwrap(),
        &BackupHolder::Operator,
    );
    let file = disk::read(&at.join(newest(&at, "system."))).unwrap();
    let key = disk::open_key(&file.header, &secret).unwrap();
    let state: SystemState = serde_json::from_slice(&file.whole(&key).unwrap()).unwrap();
    let names: Vec<_> = state
        .orgs
        .records
        .values()
        .map(|o| o.name.clone())
        .collect();
    assert!(
        ["first", "second"]
            .iter()
            .all(|n| names.contains(&(*n).to_owned())),
        "{names:?}"
    );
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
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let kv = deploy(&alice).await;
    for (k, v) in [("a", "1"), ("b", "2")] {
        put(&alice, &kv, k, v).await;
    }
    let plain = vec![7; 5_000];
    let uploaded = alice
        .call_with_body(&kv, "putBody", &json!({}), None, plain.clone())
        .await
        .unwrap();
    let file_id = uploaded.result.as_str().unwrap().to_owned();

    // Without a key nothing is written.
    // A replica that does not lead the app: it keeps no snapshot file.
    let survivor = (old.app_leader(&kv).unwrap() + 1) % 3;
    let survivor = old.nodes[survivor].as_ref().unwrap().node.clone();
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
    let recovery: PathBuf = survivor.config.recovery_dir.clone().unwrap();
    let at = disk::holder_dir(&recovery, &BackupHolder::Operator);
    let app = format!("app-{kv}.");
    let written = |kind: &str| disk::files_of(&at, kind).is_ok_and(|files| !files.is_empty());
    let what =
        "the system, the app and its code are written, and a pass with nothing new writes nothing";
    harness::poll::eventually(harness::poll::EVENTUALLY, what, || async {
        // A file is named by the second it was written in.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let wrote = survivor.write_recovery().await.unwrap().written;
        let whole = ["system.", &app, "code-"].into_iter().all(written);
        (whole && wrote == 0).then_some(()).ok_or((whole, wrote))
    })
    .await;
    // A second pass, or backup, with nothing new writes nothing, and seals no file to find that
    // out: not even when the state came by an install that `applied` does not show yet.
    let g = survivor.hosted(&kv).unwrap();
    let (group, applied) = (g.id(), g.applied());
    let (data, backups) = (
        &survivor.config.data_dir,
        survivor.config.backup_dir.as_ref(),
    );
    let _full = survivor.backup_everything().await.unwrap();
    let kept = || {
        let files = std::fs::read_dir(backups.unwrap().join(&kv)).unwrap();
        let mut names: Vec<_> = files.flatten().map(|f| f.file_name()).collect();
        names.sort();
        names
    };
    let before = kept();
    assert!(!before.is_empty());
    hold_build(data, group, BuildPoint::Read);
    g.lag_applied(applied - 1);
    let both = async {
        let pass = survivor.write_recovery().await;
        (pass, survivor.backup_everything().await)
    };
    let both = tokio::time::timeout(Duration::from_secs(20), both).await;
    g.lag_applied(applied);
    release_build(data, group);
    let (pass, full) = both.expect("no file is sealed");
    assert_eq!(pass.unwrap().written, 0);
    assert!(full.unwrap().backed_up.contains(&kv));
    assert_eq!(kept(), before);
    // Only the holder's key opens a file.
    let app_file = newest(&at, &app);
    let header = disk::read(&at.join(&app_file)).unwrap().header;
    assert_eq!(header.kind, Kind::App);
    let (stranger, _) = disk::new_keypair();
    assert!(disk::open_key(&header, &stranger).is_err());

    let name = old.name.clone();
    let disk_copy = tempfile::tempdir().unwrap();
    copy_dir(&recovery, disk_copy.path());
    // The app's files are on another disk: they are copied beside the others before its restore.
    let other_disk = tempfile::tempdir().unwrap();
    let disk_at = disk::holder_dir(disk_copy.path(), &BackupHolder::Operator);
    for prefix in [app.clone(), format!("seg-{kv}.")] {
        assert!(move_files(&disk_at, other_disk.path(), &prefix) > 0);
    }
    drop((survivor, g)); // a node's stop waits for whoever still holds its store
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
    let mut others = Vec::new();
    for id in [2, 3] {
        others.push(calimero_node::run(config(id)).await.unwrap());
    }
    let op = ops(&peers[&1]).await;
    let e = founder.node.backup().await.unwrap_err();
    assert!(e.to_string().contains("holds no cluster yet"), "{e:#}");
    assert_eq!(founder.node.founding_id(), None);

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
    // The other nodes, up already, get the founder's state by snapshot.
    let at_founder = dirs[0].path();
    hold_build(at_founder, SYSTEM_GROUP, BuildPoint::Read);
    let building = async {
        let waiting = || build_waiting(at_founder, SYSTEM_GROUP);
        harness::poll::until(EVENTUALLY, "the founder builds its snapshot", waiting).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        release_build(at_founder, SYSTEM_GROUP);
    };
    let ops_api = op.ops();
    let system_file = typed(opened(&disk_at, &system, &secret));
    let recovering = ops_api.recover(system_file, Some(typed(json!(code))));
    let (out, ()) = tokio::join!(recovering, building);
    let out = out.map(wire).unwrap();
    assert_eq!(out["apps"], 1, "{out}");
    let first = calimero_node::backup::first_founding(founder.node.cluster_key());
    crate::harness::poll::until(
        Duration::from_secs(30),
        "the founding answers an id of its own",
        || founder.node.founding_id().is_some_and(|id| id != first),
    )
    .await;
    let again = founder.node.sys(|s| *s.founded_again).unwrap();
    let written_at: u64 = system.split('.').nth(2).unwrap().parse().unwrap();
    assert_eq!(again.backup_at, written_at, "as {system} says");
    assert!(again.at >= written_at, "{again:?}");
    let full = founder.node.backup_everything().await.unwrap();
    assert!(full.written > 0, "{full:?}");
    let founded = calimero_node::backup::find_newest(
        backups.path(),
        founder.node.cluster_key(),
        "system",
        |_, _| true,
    );
    assert!(founded.unwrap().manifest.is_some());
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

    crate::harness::poll::until(
        EVENTUALLY,
        "each other node holds the founder's state",
        || {
            others.iter().all(|r| {
                r.node
                    .sys(|s| s.fleet.nodes.len() == 3 && s.apps.records.contains_key(&kv))
            })
        },
    )
    .await;

    // Alice signs in with her passkey; her app waits for its file.
    let cl = Client::connect(
        &peers[&1],
        Policy {
            allow_mock: true,
            ..Policy::default()
        },
    )
    .unwrap();
    let _s = cl.sign_in(&mut pk).await.unwrap();
    let e = get(&cl, &kv, "a").await.unwrap_err();
    assert_eq!(e.code(), Some("APP_RESTORING"), "{e}");

    copy_dir(other_disk.path(), &disk_at);
    let mut asked = json!({ "recovery": opened(&disk_at, &app_file, &secret), "group": 1 });
    let refused = op.ops().restore(&kv, typed(asked.clone()), None).await;
    assert_eq!(
        refused.unwrap_err().code(),
        Some("BAD_REQUEST"),
        "it names no group"
    );
    let _group = asked.as_object_mut().unwrap().remove("group");
    let restored = op
        .ops()
        .restore(&kv, typed(asked), Some(&operator_sign))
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
    assert!(cl.export_file(&kv, &file_id).await.unwrap() == plain);
    put(&cl, &kv, "after", "1").await;

    founder.stop().await;
    for r in others {
        r.stop().await;
    }
}

/// What is left of a cluster whose apps the operator upgrades: its name, one node's recovery
/// disk and the operator's backup key.
struct Lost {
    name: String,
    disk: tempfile::TempDir,
    secret: [u8; 32],
}

impl Lost {
    /// A cluster of one node, where alice signed up and deployed an app.
    async fn cluster() -> Self {
        let mut old = Cluster::start_with(1, operator_upgrades).await;
        let (alice, _pk) = signed_up(&old, 0, "alice").await;
        let _kv = deploy(&alice).await;
        let survivor = old.nodes[0].as_ref().unwrap().node.clone();
        let (secret, public) = disk::new_keypair();
        let _set = ops(&old.urls[0])
            .await
            .ops()
            .set_backup_key(&hex::encode(public), Some(&operator_sign))
            .await
            .unwrap();
        let mut written = 0;
        for _ in 0..100 {
            written += survivor.write_recovery().await.unwrap().written;
            if written >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let recovery: PathBuf = survivor.config.recovery_dir.clone().unwrap();
        drop(survivor);
        let copy = tempfile::tempdir().unwrap();
        copy_dir(&recovery, copy.path());
        old.stop(0).await;
        Self {
            name: old.name.clone(),
            disk: copy,
            secret: *secret,
        }
    }

    /// The configuration of a founder of it alone, on `dir`, with none of the options that say
    /// what it is founded from.
    fn founder(&self, dir: &Path) -> calimero_node::Config {
        let url = format!("http://127.0.0.1:{}/", harness::free_port());
        let mut config = harness::node_config(1, &[(1, url)].into(), dir);
        config.cluster.clone_from(&self.name);
        operator_upgrades(&mut config);
        config
    }

    /// The operator's `POST /ops/recover` to the node at `url`, with the newest system file.
    async fn recover(&self, url: &str) -> Result<Value, calimero_client::Error> {
        let at = disk::holder_dir(self.disk.path(), &BackupHolder::Operator);
        let system = opened(&at, &newest(&at, "system."), &self.secret);
        ops(url)
            .await
            .ops()
            .recover(typed(system), None)
            .await
            .map(wire)
    }
}

/// A founder that waits for its state, once it leads the system group.
async fn waiting_founder(config: &calimero_node::Config) -> calimero_node::Running {
    let founder = calimero_node::run(config.clone()).await.unwrap();
    harness::poll::until(Duration::from_secs(60), "the founder leads", || {
        founder.node.system.status().is_leader
    })
    .await;
    founder
}

/// A cluster that an earlier release founded again holds sessions in its system group: its recovery
/// file has none of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_recovery_file_has_no_session_an_earlier_founding_brought_back() {
    let mut old = Cluster::start_with(1, operator_upgrades).await;
    let (_alice, _pk) = signed_up(&old, 0, "alice").await;
    let (secret, public) = disk::new_keypair();
    let ops_at = ops(&old.urls[0]).await;
    let public = hex::encode(public);
    let set = ops_at.ops();
    let set = set.set_backup_key(&public, Some(&operator_sign));
    let _set = set.await.unwrap();
    let node = Arc::clone(&old.nodes[0].as_ref().unwrap().node);
    testing::keep_sessions(&node);
    let _report = node.backup_everything().await.unwrap();
    let store = tempfile::tempdir().unwrap();
    crate::restore::collect(node.config.backup_dir.as_ref().unwrap(), store.path());
    let name = old.name.clone();
    drop(node);
    old.stop(0).await;

    let new = Cluster::start_with(1, |config| {
        operator_upgrades(config);
        config.cluster.clone_from(&name);
        config.restore_from = Some(store.path().to_owned());
    })
    .await;
    let node = &new.nodes[0].as_ref().unwrap().node;
    assert_eq!(node.sys(|s| s.sessions.refresh.len()), 1);
    let _pass = node.write_recovery().await.unwrap();
    let recovery = node.config.recovery_dir.as_deref().unwrap();
    let at = disk::holder_dir(recovery, &BackupHolder::Operator);
    let file = disk::read(&at.join(newest(&at, "system."))).unwrap();
    let key = disk::open_key(&file.header, &secret).unwrap();
    let state: SystemState = serde_json::from_slice(&file.whole(&key).unwrap()).unwrap();
    assert_eq!(state.accounts.records.len(), 1);
    assert!(state.sessions.refresh.is_empty());
}

/// A recovery file of an earlier release holds the cluster's sessions: a founding from it brings
/// back none, live or exchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_recovery_file_with_sessions_in_it_brings_none_back() {
    let mut old = Cluster::start_with(1, operator_upgrades).await;
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let mut sessions = vec![alice.session().await.unwrap()];
    sessions.push(alice.refresh().await.unwrap());
    let node = Arc::clone(&old.nodes[0].as_ref().unwrap().node);
    let state = testing::state_with_sessions(&node);
    assert_eq!(state.sessions.refresh.len(), 1);
    assert_eq!(state.sessions.rotated_refresh.len(), 1);
    let (secret, public) = disk::new_keypair();
    let lost = Lost {
        name: old.name.clone(),
        disk: tempfile::tempdir().unwrap(),
        secret: *secret,
    };
    let subject = disk::Subject {
        kind: Kind::System,
        holder: BackupHolder::Operator,
        cluster: old.name.clone(),
        app: None,
        org: None,
        hash: None,
        group: SYSTEM_GROUP,
        index: node.system.applied(),
        written_at: 1,
        merod: "1.0.0-rc.49".into(),
        release: String::new(),
        node: 1,
    };
    let (key, attestation) = node.recovery_signer().await.unwrap();
    let signer = disk::NodeSigner {
        key: &key,
        attestation: &attestation,
    };
    let at = disk::holder_dir(lost.disk.path(), &BackupHolder::Operator);
    let body = serde_json::to_vec(&state).unwrap();
    let file = disk::write(&at, subject, &public, &signer, |out| out(&body));
    assert!(file.unwrap().is_some());
    drop(node);
    old.stop(0).await;

    let dir = tempfile::tempdir().unwrap();
    let mut config = lost.founder(dir.path());
    config.recover_from = Some(lost.disk.path().to_owned());
    let founder = waiting_founder(&config).await;
    let _done = lost.recover(&config.public_url).await.unwrap();
    founder.node.sys(|s| {
        assert!(s.accounts.records.len() == 1);
        assert!(s.sessions.refresh.is_empty() && s.sessions.rotated_refresh.is_empty());
    });
    let policy = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    let cl = Client::connect(&config.public_url, policy).unwrap();
    for session in sessions {
        cl.use_session(session).await;
        let e = crate::restore::refresh_caught_up(&cl).await.unwrap_err();
        assert!(e.to_string().starts_with("401"), "{e}");
    }
    let _s = cl.sign_in(&mut pk).await.unwrap();
    founder.stop().await;
}

/// A founder that took its key from backups takes no recovery file, whatever it is started again
/// with: its key is that of the cluster backed up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_with_a_key_from_backups_takes_no_recovery_file() {
    let lost = Lost::cluster().await;
    let (dir, backups) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut config = lost.founder(dir.path());
    let kept = backup::keep_cluster_key(backups.path(), "test", &config.storage_key, &[9; 32]);
    assert!(kept.unwrap());
    config.restore_from = Some(backups.path().to_owned());
    waiting_founder(&config).await.stop().await;

    config.restore_from = None;
    config.recover_from = Some(lost.disk.path().to_owned());
    let founder = waiting_founder(&config).await;
    assert_eq!(founder.node.cluster_key(), &[9; 32]);
    let e = lost.recover(&config.public_url).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_RECOVERING"), "{e}");
    assert!(founder.node.sys(cluster_key::is_being_founded));
}

/// A founder that waits for a recovery file takes the state from nothing else, and still takes
/// the file after a start with other options.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_that_waits_for_a_recovery_file_takes_no_backups() {
    let lost = Lost::cluster().await;
    let (dir, backups) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut config = lost.founder(dir.path());
    config.recover_from = Some(lost.disk.path().to_owned());
    let founder = waiting_founder(&config).await;
    let key = *founder.node.cluster_key();
    assert_eq!(founder.node.founding().unwrap(), Some(Founding::Recovering));
    founder.stop().await;

    // Backups its own key opens, so nothing but its record keeps it from them.
    let copy = tempfile::tempdir().unwrap();
    copy_dir(dir.path(), copy.path());
    let mut copied = config.clone();
    copied.data_dir = copy.path().to_owned();
    copied.backup_dir = Some(backups.path().to_owned());
    let twin = waiting_founder(&copied).await;
    let _done = lost.recover(&copied.public_url).await.unwrap();
    let _n = twin.node.backup().await.unwrap();
    twin.stop().await;
    let read = backup::find_newest(backups.path(), &key, backup::SYSTEM, |_, _| true);
    assert!(read.is_ok(), "{:?}", read.err());

    config.recover_from = None;
    config.restore_from = Some(backups.path().to_owned());
    let founder = waiting_founder(&config).await;
    // Several passes (one each 500 ms).
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(founder.node.sys(cluster_key::is_being_founded));
    assert_eq!(founder.node.cluster_key(), &key);
    let e = lost.recover(&config.public_url).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_RECOVERING"), "{e}");
    founder.stop().await;

    config.restore_from = None;
    config.recover_from = Some(lost.disk.path().to_owned());
    let founder = waiting_founder(&config).await;
    let done = lost.recover(&config.public_url).await.unwrap();
    assert_eq!(done["accounts"], 1, "{done}");
    assert_eq!(founder.node.founding().unwrap(), Some(Founding::Founded));
}

/// A record of a founding that this release does not know founds nothing and takes no recovery
/// file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[allow(clippy::disallowed_methods)] // written on a thread of its own
async fn an_unknown_founding_takes_no_recovery() {
    let lost = Lost::cluster().await;
    let dir = tempfile::tempdir().unwrap();
    let mut config = lost.founder(dir.path());
    config.recover_from = Some(lost.disk.path().to_owned());
    let founder = waiting_founder(&config).await;
    let engine = std::sync::Arc::clone(&founder.node.engine);
    let written = std::thread::spawn(move || engine.put_node_meta("founding", &"Later"));
    written.join().unwrap().unwrap();
    let e = lost.recover(&config.public_url).await.unwrap_err();
    assert_eq!(e.code(), Some("INTERNAL"), "{e}");
    // Several passes (one each 500 ms).
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(founder.node.sys(cluster_key::is_being_founded));
}

/// Of two recoveries sent at once one founds the cluster, and the other changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_of_two_recoveries_at_once_founds_the_cluster() {
    let lost = std::sync::Arc::new(Lost::cluster().await);
    let dir = tempfile::tempdir().unwrap();
    let mut config = lost.founder(dir.path());
    config.recover_from = Some(lost.disk.path().to_owned());
    let founder = waiting_founder(&config).await;
    // The first is held with its state switched in while the other is sent.
    calimero_node::testing::cut_founding(dir.path(), Some(("switched in", false)));
    let send = || {
        let (sent, url) = (std::sync::Arc::clone(&lost), config.public_url.clone());
        tokio::spawn(async move { sent.recover(&url).await })
    };
    let one = send();
    harness::poll::until(Duration::from_secs(60), "the state is switched in", || {
        founder.node.sys(|s| s.accounts.records.len() == 1)
    })
    .await;
    let other = send();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!one.is_finished() && !other.is_finished());
    calimero_node::testing::cut_founding(dir.path(), None);
    let done = one.await.unwrap().unwrap();
    let refused = other.await.unwrap().unwrap_err();
    assert_eq!(done["accounts"], 1, "{done}");
    assert_eq!(refused.code(), Some("NOT_RECOVERING"), "{refused}");
    assert_eq!(founder.node.sys(|s| s.accounts.records.len()), 1);
}

/// Nodes that start while the operator's recovery is being put in place join once it is, and hold
/// it too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_joins_a_recovered_cluster_with_its_state() {
    let lost = std::sync::Arc::new(Lost::cluster().await);
    let peers: BTreeMap<u64, String> = (1..=3)
        .map(|id| (id, format!("http://127.0.0.1:{}/", harness::free_port())))
        .collect();
    let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let config = |id: u64| {
        let mut c = harness::node_config(id, &peers, dirs[id as usize - 1].path());
        c.cluster.clone_from(&lost.name);
        c.storage_key = [44; 32];
        operator_upgrades(&mut c);
        c.recover_from = (id == 1).then(|| lost.disk.path().to_owned());
        c
    };
    calimero_node::testing::cut_founding(dirs[0].path(), Some(("switched in", false)));
    let founder = waiting_founder(&config(1)).await;
    let url = peers[&1].clone();
    let sent = std::sync::Arc::clone(&lost);
    let recovering = tokio::spawn(async move { sent.recover(&url).await });
    let accounts = |n: &calimero_node::Node| n.sys(|s| s.accounts.records.len());
    crate::harness::poll::until(Duration::from_secs(60), "the state is switched in", || {
        accounts(&founder.node) == 1
    })
    .await;
    // Held after the switch while the others join.
    let (second, third) =
        tokio::join!(calimero_node::run(config(2)), calimero_node::run(config(3)));
    let others = [second.unwrap(), third.unwrap()];
    // Several passes (one each 500 ms), with both nodes there to be added.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let status = founder.node.system.status();
    assert_eq!(status.voters, [1], "{status:?}");
    assert!(status.learners.is_empty(), "{status:?}");
    calimero_node::testing::cut_founding(dirs[0].path(), None);
    let _recovered = recovering.await.unwrap().unwrap();
    crate::harness::poll::until(Duration::from_secs(60), "every node has it", || {
        others.iter().all(|r| accounts(&r.node) == 1)
            && founder.node.system.status().voters.len() == 3
    })
    .await;
    for n in others.into_iter().chain([founder]) {
        n.stop().await;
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

/// Moves the files of `from` whose name starts `prefix` to `to`; answers how many.
fn move_files(from: &Path, to: &Path, prefix: &str) -> usize {
    let entries: Vec<_> = std::fs::read_dir(from).unwrap().flatten().collect();
    let named = |name: &std::ffi::OsStr| name.to_string_lossy().starts_with(prefix);
    let moved = entries.iter().filter(|e| named(&e.file_name()));
    moved
        .map(|e| std::fs::rename(e.path(), to.join(e.file_name())).unwrap())
        .count()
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
    drop(survivor); // a node's stop waits for whoever still holds its store
    for i in 0..3 {
        old.stop(i).await;
    }

    // Another cluster, which never held the account; the disk is attached to
    // a node that joins it.
    let copy = disk_copy.path().to_owned();
    let new = Cluster::start_with(3, move |c| {
        if c.node_id == 2 {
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
    let device = new.client(1);
    // The cluster has not admitted it yet.
    let e = recover_holder(&device, &body, false).await.unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    // An app another import holds is left to it, before anything is logged.
    let importer = &new.nodes[1].as_ref().unwrap().node;
    let claimed = importer.begin_move(&kv).unwrap();
    let e = recover_holder(&device, &body, true).await.unwrap_err();
    assert!(e.is_unavailable(), "{e}");
    assert!(importer.sys(|s| !s.apps.records.contains_key(&kv)));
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
    drop(survivor); // a node's stop waits for whoever still holds its store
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
                if c.node_id == 2 {
                    c.recovery_dir = Some(copy.clone());
                }
            })
            .await;
            for i in [0, 2] {
                new.nodes[i].as_ref().unwrap().node.set_peer_blobs(peers);
            }
            new
        }
    };
    let ended = |c: &Cluster, app: &str| {
        let node = &c.nodes[1].as_ref().unwrap().node;
        node.sys(|s| (s.apps.records.get(app)).is_some_and(|a| a.restore.is_none()))
            && (node.hosted(app)).is_some_and(|g| g.status().voters.len() == 3)
    };

    let new = fresh(PeerBlobs::RefuseSegments).await;
    let e = recover_holder(&new.client(1), &body, true)
        .await
        .unwrap_err();
    assert!(e.is_unavailable(), "{e}");
    assert!(e.to_string().contains(&filed), "{e}");
    assert!(!ended(&new, &filed));
    assert!(ended(&new, &plain));
    // The one that did not come back does from the file the import named, one that did does not.
    for i in [0, 2] {
        let node = &new.nodes[i].as_ref().unwrap().node;
        node.set_peer_blobs(PeerBlobs::Accept);
    }
    let again = |id: String, recovery: Value| {
        let url = new.urls[1].clone();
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
    let device = new.client(1);
    let import = tokio::spawn(async move { recover_holder(&device, &body, true).await });
    let importer = &new.nodes[1].as_ref().unwrap().node;
    until(EVENTUALLY, "the import is logged", || {
        importer.sys(|s| s.apps.records.contains_key(&filed))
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

/// A restored app is in a new group, whose log starts again: it is written to the recovery disk
/// at once, and stays there beside the files of before at higher indexes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restored_app_is_written_to_the_recovery_disk_beside_its_older_files() {
    let c = Cluster::start_with(3, operator_upgrades).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let kv = deploy(&alice).await;
    let (_secret, public) = disk::new_keypair();
    let _set = ops(&c.urls[0])
        .await
        .ops()
        .set_backup_key(&hex::encode(public), Some(&operator_sign))
        .await
        .unwrap();
    let leader = c.app_leader(&kv).unwrap();
    let node = c.nodes[leader].as_ref().unwrap().node.clone();
    let at = disk::holder_dir(
        &node.config.recovery_dir.clone().unwrap(),
        &BackupHolder::Operator,
    );
    let prefix = format!("app-{kv}.");
    let groups = || {
        let files = disk::files_of(&at, &prefix).unwrap();
        let group = |p: &PathBuf| disk::read(p).unwrap().header.group;
        files.iter().map(group).collect::<Vec<_>>()
    };
    for n in 0..20 {
        put(&alice, &kv, "n", &n.to_string()).await;
        let _pass = node.write_recovery().await.unwrap();
        if groups().len() == 3 && n >= 10 {
            break;
        }
    }
    let old = node.hosted(&kv).unwrap().id();
    assert_eq!(groups(), [old; 3]);
    // Files are kept by the second they were written in.
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let _written = node.backup().await.unwrap();
    let _out = crate::restore::restore(&c, leader, &kv, json!({}))
        .await
        .unwrap();
    for _ in 0..100 {
        let _pass = node.write_recovery().await.unwrap();
        if groups().iter().any(|g| *g != old) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let new = node.hosted(&kv).unwrap().id();
    assert!(new != old && groups().contains(&new), "{:?}", groups());
}

/// A recovery file at the app's index stands for it only when this node wrote it, for this
/// cluster, to the holder's present key: an old cluster's disk may be attached here.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_this_nodes_own_recovery_file_stands_for_an_app() {
    let c = Cluster::start_with(3, operator_upgrades).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let kv = deploy(&alice).await;
    put(&alice, &kv, "a", "1").await;
    let keys = [disk::new_keypair().1, disk::new_keypair().1];
    let set_key = async |public: &[u8; 32]| {
        let _set = ops(&c.urls[0])
            .await
            .ops()
            .set_backup_key(&hex::encode(public), Some(&operator_sign))
            .await
            .unwrap();
    };

    let node = c.nodes[c.app_leader(&kv).unwrap()].as_ref().unwrap();
    let node = node.node.clone();
    let config = &node.config;
    let at = disk::holder_dir(
        &config.recovery_dir.clone().unwrap(),
        &BackupHolder::Operator,
    );
    let g = node.hosted(&kv).unwrap();
    let signer = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
    let signer = disk::NodeSigner {
        key: &signer,
        attestation: &Value::Null,
    };
    let foreign = |cluster: &str, id: u64, written_at: u64| {
        let subject = disk::Subject {
            kind: Kind::App,
            holder: BackupHolder::Operator,
            cluster: cluster.to_owned(),
            app: Some(kv.clone()),
            org: None,
            hash: None,
            group: g.id(),
            index: g.applied(),
            written_at,
            merod: "1.0.0".to_owned(),
            release: "1.0.0".to_owned(),
            node: id,
        };
        let path = disk::write(&at, subject, &keys[0], &signer, |out| out(b"rows"));
        path.unwrap().unwrap()
    };
    let own = |public: &[u8; 32]| {
        let files = disk::files_of(&at, &format!("app-{kv}.")).unwrap();
        files.iter().any(|p| {
            let h = disk::read(p).unwrap().header;
            let ours = h.cluster == config.cluster && h.node == config.node_id;
            ours && h.recipient == hex::encode(public)
        })
    };
    let written = async |public: &[u8; 32]| {
        for _ in 0..50 {
            let _pass = node.write_recovery().await.unwrap();
            if own(public) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    };

    let _another_cluster = foreign("another", config.node_id, 1);
    set_key(&keys[0]).await;
    assert!(written(&keys[0]).await, "beside another cluster's file");

    // The same app, still idle, for the holder's new key.
    set_key(&keys[1]).await;
    assert!(written(&keys[1]).await, "for the new key");

    put(&alice, &kv, "a", "2").await;
    for old in disk::files_of(&at, &format!("app-{kv}.")).unwrap() {
        std::fs::remove_file(old).unwrap();
    }
    set_key(&keys[0]).await;
    let _another_node = foreign(&config.cluster, config.node_id + 10, 2);
    assert!(written(&keys[0]).await, "beside another node's file");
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
    g.read_local(|m, _| m.listed_segments().cloned().collect())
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

/// A pass that fails on an app's code, after it listed the app's segments, drops none of them,
/// not even one no list names; the next pass that ends does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pass_that_fails_after_it_listed_an_apps_segments_drops_none_of_them() {
    let c = Cluster::start(1).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let mine = home_org(&alice).await;
    let (_secret, public) = disk::new_keypair();
    let _set = alice
        .orgs()
        .set_backup_key(&mine, &hex::encode(public), Some(&mut pk))
        .await
        .unwrap();
    let app = deploy(&alice).await;
    let _file = alice
        .call_with_body(&app, "putBody", &json!({}), None, vec![7; 5_000])
        .await
        .unwrap();
    let node = c.nodes[0].as_ref().unwrap().node.clone();
    write_all(&node).await;

    let at = disk::holder_dir(
        node.config.recovery_dir.as_deref().unwrap(),
        &BackupHolder::Org(mine),
    );
    let segment = at.join(format!("seg-{app}.{}", segments_of(&node, &app)[0]));
    let unlisted = at.join(format!("seg-{app}.{}", "0".repeat(64)));
    let _bytes = std::fs::copy(&segment, &unlisted).unwrap();
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
    for file in [&segment, &unlisted] {
        let opened = std::fs::File::options().write(true).open(file).unwrap();
        opened.set_modified(long_ago).unwrap();
    }

    // A directory where the code's file is made: that write fails.
    let code = newest(&at, "code-");
    std::fs::remove_file(at.join(&code)).unwrap();
    let in_the_way = at.join(format!(".{code}.body"));
    std::fs::create_dir(&in_the_way).unwrap();
    let _failed = node.write_recovery().await.unwrap_err();
    assert!(segment.exists() && unlisted.exists());

    std::fs::remove_dir(&in_the_way).unwrap();
    write_all(&node).await;
    assert!(at.join(&code).exists());
    assert!(segment.exists() && !unlisted.exists());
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
        .restore(&kv, Default::default(), Some(&operator_sign))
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

/// Every file each node holds for `holder`, segments included, by name.
fn files_on_each_node(c: &Cluster, holder: &BackupHolder) -> Vec<BTreeMap<String, Vec<u8>>> {
    c.nodes
        .iter()
        .flatten()
        .map(|n| {
            let dir = n.node.config.recovery_dir.clone().unwrap();
            std::fs::read_dir(disk::holder_dir(&dir, holder))
                .into_iter()
                .flatten()
                .map(|entry| {
                    let entry = entry.unwrap();
                    let name = entry.file_name().to_string_lossy().into_owned();
                    (name, std::fs::read(entry.path()).unwrap())
                })
                .collect()
        })
        .collect()
}

/// Whether the key or a value of any row of any of `app`'s files in `files`, opened with
/// `secret`, holds `marker`.
fn app_files_hold(
    files: &BTreeMap<String, Vec<u8>>,
    app: &str,
    secret: &[u8; 32],
    marker: &str,
) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let mut held = false;
    for (name, bytes) in files {
        if !name.starts_with(&format!("app-{app}.")) {
            continue;
        }
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let file = disk::read(&path).unwrap();
        let key = disk::open_key(&file.header, secret).unwrap();
        let _meta = file
            .app(&key, |row| {
                let (calimero_log::PortableRow::Plain { key, value }
                | calimero_log::PortableRow::Hidden { key, value, .. }) = row;
                held |= [key, value]
                    .iter()
                    .any(|b| b.windows(marker.len()).any(|w| w == marker.as_bytes()));
                Ok(())
            })
            .unwrap();
    }
    held
}

/// Waits until every replica of `app` has applied as much as the furthest one.
async fn replicas_caught_up(c: &Cluster, app: &str) {
    let applied = || -> Vec<u64> {
        c.nodes
            .iter()
            .flatten()
            .filter_map(|n| n.node.hosted(app))
            .map(|g| g.applied())
            .collect()
    };
    let target = applied().into_iter().max().unwrap();
    harness::poll::until(
        Duration::from_secs(10),
        "every replica applies the write",
        || applied().iter().all(|i| *i >= target),
    )
    .await;
}

/// An organization's owner sets its backup key, then hands the organization and its app to
/// a joint account: what is written from then on reaches no recovery file, so the earlier
/// owner's key opens only what was there before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_set_before_an_organization_went_joint_gets_no_new_recovery_file() {
    const OLD: &str = "written-before-the-handover";
    const NEW: &str = "written-after-the-handover";
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (dave, mut dave_pk) = signed_up(&c, 1, "dave").await;
    let made = wire(alice.orgs().create("host org", None, None).await.unwrap());
    let org = made["orgId"].as_str().unwrap().to_owned();
    join(&alice, &mut alice_pk, &org, "member", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let created = alice
        .apps()
        .create(typed(json!({ "name": "kv", "org": org, "bundle": bundle })))
        .await
        .map(wire)
        .unwrap();
    let kv = created["appId"].as_str().unwrap().to_owned();
    let (secret, public) = disk::new_keypair();
    let _set = alice
        .orgs()
        .set_backup_key(&org, &hex::encode(public), Some(&mut alice_pk))
        .await
        .unwrap();

    put(&alice, &kv, "old", OLD).await;
    let _up = alice
        .call_with_body(&kv, "putBody", &json!({}), None, vec![1; 5_000])
        .await
        .unwrap();
    replicas_caught_up(&c, &kv).await;
    let holder = BackupHolder::Org(org.clone());
    // Control: before the handover every node writes the app's file, and the key opens it.
    let mut before = Vec::new();
    for _ in 0..100 {
        for n in c.nodes.iter().flatten() {
            let _pass = n.node.write_recovery().await.unwrap();
        }
        before = files_on_each_node(&c, &holder);
        if before.iter().all(|f| app_files_hold(f, &kv, &secret, OLD)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(before.iter().all(|f| app_files_hold(f, &kv, &secret, OLD)));
    // Control: the listing sees the uploaded file's segment too.
    assert!(before
        .iter()
        .all(|f| f.keys().any(|n| n.starts_with("seg-"))));

    let id = |me: Value| me["accountId"].as_str().unwrap().to_owned();
    let alice_id = id(wire(alice.auth().me().await.unwrap()));
    let dave_id = id(wire(dave.auth().me().await.unwrap()));
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let sign = Some(&operator_sign as &calimero_client::OperatorSigner);
    let _ok = ops.ops().joint_accounts_set(true, sign).await.unwrap();
    let both = json!({ "name": "A & B", "members": [alice_id, dave_id] });
    let joint = id(post(&alice, &mut alice_pk, "joint-accounts", both)
        .await
        .unwrap());
    let accept = format!("joint-accounts/{joint}/accept");
    let _ok = (post(&dave, &mut dave_pk, &accept, json!({})).await).unwrap();
    let members = format!("orgs/{org}/members");
    let owns = json!({ "account": joint, "role": "owner" });
    let _ok = (post(&alice, &mut alice_pk, &members, owns).await).unwrap();
    let transfer = format!("apps/{kv}/transfer");
    let _ok = (post(&alice, &mut alice_pk, &transfer, json!({ "to": joint })).await).unwrap();
    let record = wire(alice.apps().get(&kv).await.unwrap());
    assert_eq!(record["owner"], json!(joint), "{record}");

    put(&alice, &kv, "new", NEW).await;
    let _up = alice
        .call_with_body(&kv, "putBody", &json!({}), None, vec![2; 5_000])
        .await
        .unwrap();
    replicas_caught_up(&c, &kv).await;
    assert_eq!(get(&alice, &kv, "new").await.unwrap(), json!(NEW));
    for n in c.nodes.iter().flatten() {
        let _pass = n.node.write_recovery().await.unwrap();
        let forgotten = || {
            n.node
                .sys(|s| !s.recovery.backup_keys.contains_key(&holder.key()))
        };
        harness::poll::until(
            Duration::from_secs(10),
            "the handover's key goes",
            forgotten,
        )
        .await;
        let _pass = n.node.write_recovery().await.unwrap();
    }

    let after = files_on_each_node(&c, &holder);
    let names = |all: &[BTreeMap<String, Vec<u8>>]| -> Vec<Vec<String>> {
        all.iter().map(|f| f.keys().cloned().collect()).collect()
    };
    assert_eq!(names(&after), names(&before), "a new recovery file");
    assert!(after == before, "a recovery file was rewritten");
    for files in &after {
        assert!(app_files_hold(files, &kv, &secret, OLD));
        assert!(!app_files_hold(files, &kv, &secret, NEW));
    }
}
