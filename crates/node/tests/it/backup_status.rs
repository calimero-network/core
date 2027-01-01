//! `GET /ops/status` says whether what `--backup-dir` holds would open: the cluster key's copy
//! for this node's release, and each group's newest backup, good only while that copy is
//! ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::Client;
use calimero_node::{backup, testing};
use serde_json::{json, Value};

use crate::backup_dropped_groups::holds_some_of;
use crate::harness;
use harness::{home_org, kv_wasm, signed_up, typed, wire, Cluster};

async fn status(ops: &Client) -> Value {
    ops.ops().status(None, None).await.map(wire).unwrap()
}

/// The newest backup of each control-plane group that is backed up, by group id: of all but the
/// session groups.
async fn control_groups(ops: &Client) -> Vec<Value> {
    let page = ops.ops().groups(None, None).await.map(wire).unwrap();
    let mut groups = page["items"].as_array().unwrap().clone();
    groups.retain(|g| g["family"] != "session" || !g["backup"].is_null());
    groups
}

/// The backup file at the highest log index in `subject`.
fn newest_file(subject: &Path) -> PathBuf {
    let files = std::fs::read_dir(subject).unwrap().flatten();
    let files = files.map(|f| f.path());
    let snapshots = files.filter(|f| f.extension().is_some_and(|x| x == "snap"));
    snapshots.max().unwrap()
}

/// A copy of the backup `file` at the highest index there is, with no manifest.
fn without_manifest_above(file: &Path) -> PathBuf {
    let name = file.file_name().unwrap().to_str().unwrap();
    let above = file.with_file_name(format!("{}{}", u64::MAX, &name[20..]));
    let _bytes = std::fs::copy(file, &above).unwrap();
    above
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
        json!({ "checkedAt": null, "keyCopy": null, "groups": 0, "good": 0, "pieces": false, "piecesFault": null }),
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

    // Moved away, it is written again; a backup of the app at a higher index has no manifest.
    std::fs::remove_file(&copy).unwrap();
    let _above = without_manifest_above(&newest_file(&dir.join(app)));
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

/// Backs up every group of `node` until it holds something of each and a pass writes nothing,
/// once the system group is done recording the groups formed at the start.
async fn back_up_until_idle(node: &calimero_node::Node) {
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "root records every system-family group's voters",
        || harness::root_records_groups(node),
    )
    .await;
    loop {
        let report = node.backup_everything().await.unwrap();
        if report.written == 0 && report.skipped.is_empty() {
            return;
        }
    }
}

/// What the operator is told of the system group's newest backup.
async fn system_backup(ops: &Client) -> Value {
    let groups = control_groups(ops).await;
    let root = groups.iter().find(|g| g["family"] == "root");
    root.unwrap()["backup"].clone()
}

/// Changes the last byte of `file`, which keeps its size and the time it was written.
fn damage(file: &Path) {
    let mut bytes = std::fs::read(file).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    write_as_before(file, &bytes);
}

/// Writes `bytes`, as many as `file` holds, and leaves the time it was written.
fn write_as_before(file: &Path, bytes: &[u8]) {
    let before = std::fs::metadata(file).unwrap();
    assert_eq!(before.len(), bytes.len() as u64);
    std::fs::write(file, bytes).unwrap();
    let opened = std::fs::File::options().write(true).open(file).unwrap();
    opened.set_modified(before.modified().unwrap()).unwrap();
}

/// Holds the cluster at a version whose backup of the system group is a snapshot file.
fn writes_snapshot_files(config: &mut calimero_node::Config) {
    testing::advertise_cluster_version(&config.public_url, Some("1.0.18"));
}

/// An idle group's backup that no longer opens is written again, though its file has the size and
/// time it was written with and the group has not moved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_group_s_backup_that_does_not_open_is_written_again() {
    let c = Cluster::start_dense(1).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let subject = node.config.backup_dir.clone().unwrap().join("system");
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    back_up_until_idle(node).await;
    assert_eq!(system_backup(&ops).await["good"], true);

    let file = newest_file(&subject);
    damage(&file);
    // A file that opened is read again only once the directory names no newest backup.
    let above = without_manifest_above(&file);
    let report = node.backup_everything().await.unwrap();
    assert_eq!(report.written, 0, "the group has not moved");
    assert_eq!(system_backup(&ops).await["reason"], "unreadable");
    std::fs::remove_file(&above).unwrap();

    let report = node.backup_everything().await.unwrap();
    assert_eq!(report.written, 1, "{report:?}");
    assert_eq!(system_backup(&ops).await["good"], true);
}

/// So is one that was found good while another file could be the newest, and is damaged after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backup_damaged_after_it_was_found_good_is_written_again() {
    let c = Cluster::start_dense(1).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let subject = node.config.backup_dir.clone().unwrap().join("system");
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    back_up_until_idle(node).await;

    let file = newest_file(&subject);
    let above = without_manifest_above(&file);
    let _report = node.backup_everything().await.unwrap();
    damage(&file);
    std::fs::remove_file(&above).unwrap();
    let report = node.backup_everything().await.unwrap();
    assert_eq!(report.written, 0, "the group has not moved");
    assert_eq!(system_backup(&ops).await["reason"], "unreadable");
    let report = node.backup_everything().await.unwrap();
    assert_eq!(report.written, 1, "{report:?}");
    assert_eq!(system_backup(&ops).await["good"], true);
}

/// So is one whose frames do not open, though it is the file its manifest names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backup_whose_frames_do_not_open_is_written_again() {
    let c = Cluster::start_dense_with(1, writes_snapshot_files).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let dir = node.config.backup_dir.clone().unwrap();
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    back_up_until_idle(node).await;

    let file = newest_file(&dir.join("system"));
    let name = file.file_name().unwrap().to_str().unwrap();
    let found = backup::find(&dir, node.cluster_key(), "system", name).unwrap();
    damage(&file);
    let mut manifest = found.manifest.unwrap();
    manifest.sha256 = backup::file_sha256(&file).unwrap();
    let sealed = backup::seal_manifest(node.cluster_key(), name, &manifest).unwrap();
    write_as_before(&file.with_extension("snap.manifest"), &sealed);
    let _found = backup::find(&dir, node.cluster_key(), "system", name).unwrap();

    let above = without_manifest_above(&file);
    let report = node.backup_everything().await.unwrap();
    assert_eq!(report.written, 0, "the group has not moved");
    std::fs::remove_file(&above).unwrap();
    let report = node.backup_everything().await.unwrap();
    assert_eq!(report.written, 1, "{report:?}");
    assert_eq!(system_backup(&ops).await["good"], true);
}

/// So is one on a survivor, whose groups no leader confirms.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_survivor_s_backup_that_does_not_open_is_written_again() {
    let mut c = Cluster::start_with(3, |config| {
        config.read_wait = Duration::from_millis(500);
    })
    .await;
    let node = Arc::clone(&c.nodes[2].as_ref().unwrap().node);
    let subject = node.config.backup_dir.clone().unwrap().join("system");
    let ops = c.client(2);
    ops.use_api_key("ops-secret").await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let tenant = backup::tenant_subject(&home_org(&alice).await);
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "it backs up the organization",
        || async {
            let report = node.backup_everything().await.unwrap();
            (report.backed_up.contains(&tenant))
                .then_some(())
                .ok_or(report)
        },
    )
    .await;
    back_up_until_idle(&node).await;
    c.crash(0).await;
    c.crash(1).await;
    back_up_until_idle(&node).await;

    for subject in [subject.clone(), subject.with_file_name(&tenant)] {
        let file = newest_file(&subject);
        damage(&file);
        let _above = without_manifest_above(&file);
    }
    let failed = ops.ops().backup(Some(true)).await.unwrap_err().to_string();
    assert!(
        failed.contains(&format!("system, {tenant}")),
        "{failed}, though neither group moved"
    );
    assert_eq!(system_backup(&ops).await["reason"], "behind");
    let report = node.backup_everything().await.unwrap();
    assert_eq!(report.written, 2, "{report:?}");
}

/// So is one whose manifest does not open the first time it is read back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backup_whose_manifest_never_opened_is_written_again() {
    let c = Cluster::start_dense(1).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let subject = node.config.backup_dir.clone().unwrap().join("system");
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    back_up_until_idle(node).await;

    // A pass that finds no newest backup checks the one it wrote last again.
    let file = newest_file(&subject);
    damage(&file.with_extension("snap.manifest"));
    let above = without_manifest_above(&file);
    let report = node.backup_everything().await.unwrap();
    assert_eq!(report.written, 0, "the group has not moved");
    std::fs::remove_file(&above).unwrap();
    assert_eq!(system_backup(&ops).await["reason"], "unreadable");
    let _report = node.backup_everything().await.unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(system_backup(&ops).await["good"], true);
}

/// One whose snapshot does not open either is told, and not written in every pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backup_of_a_damaged_snapshot_is_written_once() {
    let c = Cluster::start_dense_with(1, writes_snapshot_files).await;
    let file = without_a_snapshot_that_opens(&c).await;
    let stored = std::fs::metadata(&file).unwrap().modified().unwrap();
    is_told_unreadable(&c).await;
    let now = std::fs::metadata(&file).unwrap().modified().unwrap();
    assert_eq!(now, stored, "written again");
}

/// A full copy of it is not written at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_full_copy_of_a_damaged_snapshot_is_written() {
    let c = Cluster::start_dense(1).await;
    let file = without_a_snapshot_that_opens(&c).await;
    is_told_unreadable(&c).await;
    assert!(!file.exists());
}

/// Damages the system group's snapshots and removes its newest backup, and has a pass fail for it.
/// Answers where that backup was.
async fn without_a_snapshot_that_opens(c: &Cluster) -> PathBuf {
    let node = &c.nodes[0].as_ref().unwrap().node;
    let subject = node.config.backup_dir.clone().unwrap().join("system");
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    back_up_until_idle(node).await;

    let of_group = format!("g{}-", node.system.id());
    let snapshots = std::fs::read_dir(node.config.data_dir.join("snapshots")).unwrap();
    let snapshots = snapshots.flatten().filter(|f| {
        let name = f.file_name().into_string().unwrap();
        name.starts_with(&of_group)
    });
    for snapshot in snapshots {
        damage(&snapshot.path());
    }
    let file = newest_file(&subject);
    std::fs::remove_file(&file).unwrap();
    let failed = ops.ops().backup(Some(true)).await.unwrap_err();
    assert!(failed.to_string().contains("system"), "{failed}");
    file
}

async fn is_told_unreadable(c: &Cluster) {
    let node = &c.nodes[0].as_ref().unwrap().node;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    for _ in 0..3 {
        let failed = node.backup_everything().await.unwrap_err().to_string();
        assert!(failed.contains("system"), "{failed}");
        assert_eq!(system_backup(&ops).await["reason"], "unreadable");
    }
}

/// `plant`s files beside the system group's own newest backup: passes say `unreadable`, and store
/// nothing more. Tried again when the group moved meanwhile, which is then stored.
async fn is_not_written_again_for(
    node: &calimero_node::Node,
    ops: &Client,
    plant: impl Fn(&Path) -> Vec<PathBuf>,
) {
    let system = node.config.backup_dir.clone().unwrap().join("system");
    let files = || std::fs::read_dir(&system).unwrap().count();
    loop {
        back_up_until_idle(node).await;
        let own = newest_file(&system);
        let planted = plant(&own);
        let before = files();
        let mut told = Vec::new();
        for _ in 0..3 {
            let _report = node.backup_everything().await.unwrap();
            told.push(system_backup(ops).await["reason"].clone());
        }
        let after = files();
        for file in planted {
            std::fs::remove_file(file).unwrap();
        }
        let index: u64 = own.file_name().unwrap().to_str().unwrap()[..20]
            .parse()
            .unwrap();
        if node.system.applied() == index {
            assert_eq!(told, ["unreadable"; 3]);
            assert_eq!(after, before);
            return;
        }
    }
}

/// A follower seals a new file for each backup, so an idle group is not stored once more for a
/// file this node did not write: neither one at a higher index without a manifest, nor a damaged
/// one whose manifest says it was written last.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_group_is_not_written_again_for_another_s_file() {
    let c = Cluster::start_dense_with(3, writes_snapshot_files).await;
    let first = &c.nodes[0].as_ref().unwrap().node;
    let (leader, _addr) = first.system.leader().await.unwrap();
    let follower = usize::try_from(leader).unwrap() % 3;
    let node = &c.nodes[follower].as_ref().unwrap().node;
    let dir = node.config.backup_dir.clone().unwrap();
    let ops = c.client(follower);
    ops.use_api_key("ops-secret").await;

    is_not_written_again_for(node, &ops, |own| vec![without_manifest_above(own)]).await;
    is_not_written_again_for(node, &ops, |own| {
        let own_name = own.file_name().unwrap().to_str().unwrap();
        let written = backup::find(&dir, node.cluster_key(), "system", own_name).unwrap();
        let mut manifest = written.manifest.unwrap();
        manifest.written_at += 3_600;
        manifest.snapshot_id = format!("{}-9-9", manifest.index);
        let name = backup::file_name(manifest.index, manifest.group, &manifest.snapshot_id);
        let sealed = backup::seal_manifest(node.cluster_key(), &name, &manifest).unwrap();
        let later = own.with_file_name(name);
        let of_later = later.with_extension("snap.manifest");
        std::fs::write(&later, b"damaged").unwrap();
        std::fs::write(&of_later, sealed).unwrap();
        vec![later, of_later]
    })
    .await;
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
    // Nothing is applied from here on, so this leaves a snapshot of all the node applied.
    let _report = node.backup_everything().await;
    let _account = signed_up(&c, leader, "bob").await;
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the follower's system group stops",
        || node.system.stopped().is_some(),
    )
    .await;
    // The answer names the group: no leader confirmed it, or it stopped before that snapshot.
    match node.backup_everything().await {
        Ok(report) => assert!(
            report.behind.iter().any(|b| b.subject == "system"),
            "{report:?}"
        ),
        Err(e) => assert!(e.to_string().starts_with("backing up system"), "{e:#}"),
    }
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
        config.read_wait = Duration::from_millis(500);
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = home_org(&alice).await;
    let node = Arc::clone(&c.nodes[2].as_ref().unwrap().node);
    let ops = c.client(2);
    ops.use_api_key("ops-secret").await;
    let mut groups = Vec::new();
    for _ in 0..50 {
        let _report = node.backup_everything().await.unwrap();
        groups = control_groups(&ops).await;
        if groups.len() > 1 && groups.iter().all(|g| g["backup"]["good"] == true) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(groups.len() > 1, "{groups:?}");
    for g in &groups {
        assert_eq!(g["backup"]["good"], true, "{g}");
    }

    c.stop(0).await;
    c.stop(1).await;
    let report = node.backup_everything().await.unwrap();
    let groups = control_groups(&ops).await;
    for g in &groups {
        assert_eq!(
            (&g["backup"]["good"], &g["backup"]["reason"]),
            (&json!(false), &json!("behind")),
            "{g}"
        );
    }
    assert_eq!(report.behind.len(), groups.len(), "{report:?}");
    assert!(
        report.behind.iter().all(|b| b.index.is_some()),
        "{report:?}"
    );
}

/// A survivor asks every group's leader at once: a backup waits for the silent ones together, not
/// one after another, or it outlasts its caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_survivor_waits_once_for_every_silent_leader() {
    let wait = Duration::from_secs(5);
    let mut c = Cluster::start_with(3, |config| config.read_wait = wait).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let mut orgs = Vec::new();
    for name in ["One", "Two", "Three"] {
        orgs.push(alice.orgs().create(name, None, None).await.unwrap().org_id);
    }
    let node = Arc::clone(&c.nodes[2].as_ref().unwrap().node);
    harness::poll::until(harness::poll::EVENTUALLY, "node 3 holds them", || {
        holds_some_of(&node, &orgs)
    })
    .await;
    c.stop(0).await;
    c.stop(1).await;
    let started = Instant::now();
    let report = node.backup_everything().await.unwrap();
    let took = started.elapsed();
    assert!(report.behind.len() > 3, "{report:?}");
    assert!(took >= wait, "it waited for a leader: {took:?}");
    assert!(took < wait * 3, "one after another: {took:?}");
}

/// A backup asked for while one asked for earlier still runs is refused, not queued behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_backup_asked_for_is_refused_until_the_first_ends() {
    let c = Cluster::start_dense(1).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let dir = node.config.backup_dir.clone().unwrap();
    testing::hold_backups(&dir);
    let ask = || async {
        let ops = c.client(0);
        ops.use_api_key("ops-secret").await;
        ops.ops().backup(Some(true)).await
    };
    let second = async {
        let held = || testing::backup_held(&dir);
        let what = "the first backup listed its groups";
        harness::poll::until(harness::poll::EVENTUALLY, what, held).await;
        let refused = tokio::time::timeout(Duration::from_secs(5), ask()).await;
        testing::release_backups(&dir);
        refused
    };
    let (first, second) = tokio::join!(ask(), second);
    let refused = second.expect("answered at once").unwrap_err();
    assert_eq!(refused.code(), Some("BACKUP_IN_PROGRESS"), "{refused}");
    let _first = first.unwrap();
    let _third = ask().await.unwrap();
}

/// A caller of `POST /ops/backup` that disconnects does not end the backup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backup_goes_on_when_its_caller_leaves() {
    let c = Cluster::start_dense(1).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let dir = node.config.backup_dir.clone().unwrap();
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    testing::hold_backups(&dir);
    let caller = {
        let ops = c.client(0);
        ops.use_api_key("ops-secret").await;
        tokio::spawn(async move { ops.ops().backup(Some(true)).await })
    };
    let held = || testing::backup_held(&dir);
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the backup listed its groups",
        held,
    )
    .await;
    caller.abort();
    let _aborted = caller.await.unwrap_err();
    // Long enough for the node to see the connection close.
    tokio::time::sleep(Duration::from_secs(2)).await;
    testing::release_backups(&dir);
    let deadline = Instant::now() + Duration::from_secs(20);
    while status(&ops).await["backups"]["checkedAt"].is_null() {
        assert!(
            Instant::now() < deadline,
            "the backup ended with its caller"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
