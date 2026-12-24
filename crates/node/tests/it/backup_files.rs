//! The bytes of an app's files reach the backup directory for every backup that lists them, also
//! where the app deletes the file first
//! ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).

#![allow(clippy::disallowed_methods, reason = "a test may block its thread")]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use calimero_node::node::{Node, SEGMENT_GRACE};
use serde_json::{json, Value};

use crate::common::egress::{applied_everywhere, file_bytes, open, stream, World};
use crate::common::{ops_signed, sha256_hex};
use crate::harness::poll::{found, until, EVENTUALLY};

const PAST_IDLE_MS: i64 = 3_700_000; // past the idle time of an unreferenced file

/// The app's leader, which backs it up.
async fn leader(w: &World) -> (usize, Arc<Node>) {
    let at = found(EVENTUALLY, "the app has a leader", || {
        w.c.app_leader(&w.app)
    })
    .await;
    (at, Arc::clone(&w.c.nodes[at].as_ref().unwrap().node))
}

fn app_dir(w: &World, at: usize) -> PathBuf {
    w.c.configs[at].backup_dir.clone().unwrap().join(&w.app)
}

/// The app's backups in node `at`'s directory, oldest first.
fn backups(w: &World, at: usize) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(app_dir(w, at))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".snap"))
        .collect();
    names.sort();
    names
}

/// How many segments node `at`'s directory keeps.
fn copied(w: &World, at: usize) -> usize {
    std::fs::read_dir(app_dir(w, at).join("segments")).map_or(0, |d| {
        d.filter(|e| {
            !e.as_ref()
                .unwrap()
                .file_name()
                .as_encoded_bytes()
                .starts_with(b".")
        })
        .count()
    })
}

/// One write of the app, applied on every node.
async fn write(w: &World, method: &str, args: Value) {
    let apps = w.alice.apps();
    let done = apps.call(&w.app, method, Some(args), None, None, None);
    applied_everywhere(&w.c, &w.app, done.await.unwrap().index).await;
}

/// Deletes the world's file, and waits until no node lists it. The entry that does so lists a
/// file of its own, of eight bytes.
async fn delete_file(w: &World) {
    write(w, "forgetFile", json!({ "id": w.file })).await;
    w.c.advance_all(PAST_IDLE_MS);
    write(w, "putUnkept", json!({ "len": "8", "seed": "99" })).await;
}

fn sweep_past_grace(node: &Node) {
    let now = std::time::Instant::now();
    node.sweep_segments_at(now);
    node.sweep_segments_at(now + SEGMENT_GRACE + Duration::from_secs(1));
}

fn holds(node: &Node) -> bool {
    let hash = sha256_hex(&file_bytes());
    node.engine.get_segment(&hash).unwrap().is_some()
}

async fn metric(w: &World, at: usize, name: &str) -> u64 {
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let text = ops.ops().metrics().await.unwrap();
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{name} ")));
    line.unwrap_or_else(|| panic!("no {name}")).parse().unwrap()
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn restore(w: &World, at: usize, name: &str) -> Result<Value, calimero_client::Error> {
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let path = format!("ops/apps/{}/restore", w.app);
    ops_signed(&ops, &path, json!({ "backup": name })).await
}

/// A backup is taken while the directory takes no segments. Answers what keeps them out.
async fn backed_up_while_blocked(w: &World, at: usize, node: &Node) -> PathBuf {
    let blocked = app_dir(w, at).join("segments");
    std::fs::create_dir_all(app_dir(w, at)).unwrap();
    std::fs::write(&blocked, b"").unwrap();
    let e = node.backup_everything().await.unwrap_err();
    assert!(format!("{e:#}").contains(&w.app), "{e:#}");
    blocked
}

/// [`backed_up_while_blocked`], and the app then deletes its file. Answers the backup that lists
/// the file.
async fn backed_up_without_its_file(w: &World, at: usize, node: &Node) -> String {
    let blocked = backed_up_while_blocked(w, at, node).await;
    let name = backups(w, at).pop().expect("a backup of the app");
    // Backups are told apart by the second they were written in.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    delete_file(w).await;
    let _failed = node.backup_everything().await.unwrap_err();
    assert_eq!(backups(w, at).len(), 2, "one more, without the file");
    std::fs::remove_file(&blocked).unwrap();
    name
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_file_deleted_before_its_bytes_were_backed_up_is_held_until_they_are() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let name = backed_up_without_its_file(&w, at, &node).await;

    sweep_past_grace(&node);
    assert!(holds(&node), "a backup still waits for the bytes");
    assert_eq!(metric(&w, at, "calimero_backup_segments_held").await, 1);
    assert_eq!(metric(&w, at, "calimero_backup_segments_waiting").await, 2);
    for r in
        w.c.nodes
            .iter()
            .flatten()
            .filter(|r| !Arc::ptr_eq(&r.node, &node))
    {
        sweep_past_grace(&r.node);
        assert!(!holds(&r.node), "no backup of that node waits for them");
    }

    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 2);
    assert_eq!(metric(&w, at, "calimero_backup_segments_waiting").await, 0);
    sweep_past_grace(&node);
    assert!(!holds(&node), "nothing waits for them any more");
    assert_eq!(metric(&w, at, "calimero_backup_segments_held").await, 0);

    let _restored = restore(&w, at, &name).await.unwrap();
    let on_node = w.c.client(at);
    on_node.use_session(w.alice.session().await.unwrap()).await;
    assert_eq!(stream(&w, &on_node).await.unwrap(), file_bytes());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_whose_bytes_a_low_disk_took_refuses_and_names_the_next_complete_one() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let name = backed_up_without_its_file(&w, at, &node).await;
    calimero_node::testing::low_disk(&node.config.data_dir, true);
    for r in w.c.nodes.iter().flatten() {
        sweep_past_grace(&r.node);
        assert!(!holds(&r.node));
    }
    assert_eq!(metric(&w, at, "calimero_backup_segments_held").await, 0);
    assert_eq!(metric(&w, at, "calimero_backup_segments_waiting").await, 2);

    // A later backup, complete too, is not the one named.
    write(&w, "putUnkept", json!({ "len": "8", "seed": "98" })).await;
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(metric(&w, at, "calimero_backup_segments_waiting").await, 0);
    assert_eq!(
        metric(&w, at, "calimero_backup_segments_lost_total").await,
        1
    );
    let mut later = backups(&w, at).into_iter().filter(|n| *n > name);
    let next = later.next().unwrap();
    let last = later.next().unwrap();
    let manifest = app_dir(&w, at).join(format!("{last}.manifest"));
    std::fs::write(manifest, b"of a later release").unwrap();
    let group = node.hosted(&w.app).unwrap().id();
    let e = restore(&w, at, &name).await.unwrap_err();
    assert_eq!(e.code(), Some("RECOVERY_SEGMENTS_MISSING"), "{e}");
    assert_eq!(e.details().unwrap()["completeBackup"], next, "{e}");
    assert_eq!(e.details().unwrap()["unreadBackups"], json!([last]), "{e}");
    assert_eq!(node.hosted(&w.app).unwrap().id(), group, "nothing changed");
    assert!(node.sys(|s| s.apps.records[&w.app].restore.is_none()));
    let _restored = restore(&w, at, &next).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_node_still_copies_what_an_older_backup_waits_for() {
    let mut w = open(false).await;
    let (at, node) = leader(&w).await;
    let hash = sha256_hex(&file_bytes());
    let bytes = node.engine.get_segment(&hash).unwrap().unwrap();
    for r in w.c.nodes.iter().flatten() {
        r.node.engine.delete_segment(&hash).unwrap();
    }
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 0);
    node.engine.put_segment(&hash, &bytes).unwrap();
    delete_file(&w).await;
    drop(node);
    w.c.stop(at).await;
    w.c.restart(at, |_| {}).await;
    let node = Arc::clone(&w.c.nodes[at].as_ref().unwrap().node);
    let hosted = || node.hosted(&w.app).is_some();
    until(EVENTUALLY, "the app is back", hosted).await;
    let _report = node.backup_everything().await.unwrap();
    assert_eq!((backups(&w, at).len(), copied(&w, at)), (2, 2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_takes_the_bytes_its_node_lacks_from_another_replica() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let hash = sha256_hex(&file_bytes());
    node.engine.delete_segment(&hash).unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deleted_apps_files_still_reach_the_backup_that_lists_them() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let blocked = backed_up_while_blocked(&w, at, &node).await;
    let _deleted = w.alice.apps().delete(&w.app).await.unwrap();
    let dropped = || {
        let others =
            w.c.nodes
                .iter()
                .flatten()
                .filter(|r| !Arc::ptr_eq(&r.node, &node));
        node.hosted(&w.app).is_none() && others.into_iter().all(|r| !holds(&r.node))
    };
    until(EVENTUALLY, "the app and its files are gone", dropped).await;
    assert!(holds(&node), "a backup still waits for the bytes");
    std::fs::remove_file(&blocked).unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
}
