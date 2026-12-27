//! The bytes of an app's files reach the backup directory for every backup that lists them, also
//! where the app deletes the file first
//! ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).

#![allow(clippy::disallowed_methods, reason = "a test may block its thread")]

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use calimero_node::node::{Node, SEGMENT_GRACE};
use calimero_node::testing;
use calimero_node::types::now_secs;
use serde_json::{json, Value};

use crate::common::egress::{
    applied_everywhere, file_bytes, open, open_in, open_with, s, stream, World, PACKAGE,
};
use crate::common::{ops_signed, sha256_hex, typed, wire, Cluster};
use crate::harness::poll::{found, until, EVENTUALLY};

type Pass = tokio::task::JoinHandle<eyre::Result<()>>;

const PAST_IDLE_MS: i64 = 3_700_000; // past the idle time of an unreferenced file

/// The app's leader, for backups of every group it holds.
async fn leader(w: &World) -> (usize, Arc<Node>) {
    let at = found(EVENTUALLY, "the app has a leader", || {
        w.c.app_leader(&w.app)
    })
    .await;
    (at, Arc::clone(&w.c.nodes[at].as_ref().unwrap().node))
}

fn backup_dir(w: &World, at: usize) -> PathBuf {
    w.c.configs[at].backup_dir.clone().unwrap()
}

fn app_dir(w: &World, at: usize) -> PathBuf {
    backup_dir(w, at).join(&w.app)
}

/// The app's backups in node `at`'s directory, oldest first. A pass may add one with nothing
/// written since: an election adds an entry too.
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
    copied_in(&app_dir(w, at))
}

fn copied_in(app_dir: &Path) -> usize {
    std::fs::read_dir(app_dir.join("segments")).map_or(0, |d| {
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
    let value = metric_if_there(w, at, name).await;
    value.unwrap_or_else(|| panic!("no {name}"))
}

async fn metric_if_there(w: &World, at: usize, name: &str) -> Option<u64> {
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let text = ops.ops().metrics().await.unwrap();
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{name} ")));
    line.map(|value| value.parse().unwrap())
}

/// What `ops status` of node `at` says of the app's newest backup.
async fn status(w: &World, at: usize) -> Value {
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    wire(ops.ops().status(None, None).await.unwrap())["items"][0]["backup"].clone()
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
    // Unlisted since the first sweep: the time a backup held it counts.
    node.sweep_segments_at(std::time::Instant::now() + SEGMENT_GRACE + Duration::from_secs(1));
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
    testing::low_disk(&node.config.data_dir, true);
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
    // What waits could not be written down at first.
    let blocked = backed_up_while_blocked(&w, at, &node).await;
    std::fs::remove_file(&blocked).unwrap();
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
    assert!(backups(&w, at).len() >= 2);
    assert_eq!(copied(&w, at), 2);
}

/// What `POST /ops/backup` answers of the files that still wait.
async fn asked(w: &World, at: usize) -> Value {
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    wire(ops.ops().backup(Some(true)).await.unwrap())["filesWaiting"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_asked_backup_says_how_many_segments_the_next_pass_copies() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    assert_eq!(asked(&w, at).await, 1);
    assert_eq!((backups(&w, at).len(), copied(&w, at)), (1, 0));
    let backup = status(&w, at).await;
    assert_eq!(backup["reason"], "files", "{backup}");

    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
    let backup = status(&w, at).await;
    assert_eq!(backup["good"], true, "{backup}");
    assert_eq!(asked(&w, at).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_state_is_backed_up_while_a_pass_waits_for_a_replicas_bytes() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let _here = new_segment(&w, &node, "95").await;
    (node.engine.delete_segment(&sha256_hex(&file_bytes()))).unwrap();
    let slow = |secs| {
        for config in &w.c.configs {
            testing::slow_segment_reads(&config.public_url, Duration::from_secs(secs));
        }
    };
    slow(60);
    let pass = spawn_pass(&node);
    let waiting = "calimero_backup_segments_waiting";
    let copies = async {
        // What is here is copied first, and counts no more.
        while copied(&w, at) == 0 || metric_if_there(&w, at, waiting).await != Some(1) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    (tokio::time::timeout(EVENTUALLY, copies).await).expect("the pass copies");
    let _new = new_segment(&w, &node, "96").await;
    assert_eq!(asked(&w, at).await, 2);
    assert!(!pass.is_finished());
    assert_eq!(backups(&w, at).len(), 2);

    // The pass keeps what was noted while it copied.
    pass.await.unwrap().unwrap();
    assert_eq!(metric(&w, at, waiting).await, 2);
    slow(0);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 3);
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
    delete_app(&w, &node).await;
    assert!(holds(&node), "a backup still waits for the bytes");
    std::fs::remove_file(&blocked).unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
}

/// Deletes the app, and waits until its group is gone from this node, and its files from the others.
async fn delete_app(w: &World, node: &Arc<Node>) {
    let group = node.hosted(&w.app).unwrap().id();
    let _deleted = w.alice.apps().delete(&w.app).await.unwrap();
    let dropped = || {
        let mut others = (w.c.nodes.iter().flatten()).filter(|r| !Arc::ptr_eq(&r.node, node));
        !node.holds_app_group(group) && others.all(|r| !holds(&r.node))
    };
    until(EVENTUALLY, "the app and its files are gone", dropped).await;
}

/// The node restarted while the app's file waits for the backup directory, where the note of that
/// does not read. Answers the note's path, and what it held.
async fn restarted_with_an_unread_note(
    w: &mut World,
    at: usize,
    node: Arc<Node>,
) -> (Arc<Node>, PathBuf, Vec<u8>) {
    testing::low_disk(&backup_dir(w, at), true);
    let _report = node.backup_everything().await.unwrap();
    drop(node);
    w.c.stop(at).await;
    let note = app_dir(w, at).join("segments/.waiting");
    let noted = std::fs::read(&note).unwrap();
    std::fs::remove_file(&note).unwrap();
    // A directory of that name does not read as a file.
    std::fs::create_dir(&note).unwrap();
    w.c.restart(at, |_| {}).await;
    testing::low_disk(&backup_dir(w, at), false);
    let node = Arc::clone(&w.c.nodes[at].as_ref().unwrap().node);
    let hosted = || node.hosted(&w.app).is_some();
    until(EVENTUALLY, "the app is back", hosted).await;
    (node, note, noted)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_deleted_while_what_waits_does_not_read_leaves_its_bytes() {
    let mut w = open(false).await;
    let (at, node) = leader(&w).await;
    let (node, note, noted) = restarted_with_an_unread_note(&mut w, at, node).await;
    delete_app(&w, &node).await;
    assert!(holds(&node), "a backup may wait for the bytes");
    std::fs::remove_dir(&note).unwrap();
    std::fs::write(&note, noted).unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn nothing_is_deleted_while_what_waits_for_a_backup_does_not_read() {
    let mut w = open(false).await;
    let (at, node) = leader(&w).await;
    let (node, note, noted) = restarted_with_an_unread_note(&mut w, at, node).await;
    delete_file(&w).await;
    sweep_past_grace(&node);
    assert!(holds(&node), "a backup may wait for the bytes");
    let _failed = node.backup_everything().await.unwrap_err();
    let backup = status(&w, at).await;
    assert_eq!(backup["reason"], "unreadable", "{backup}");
    let waiting = "calimero_backup_segments_waiting";
    assert_eq!(metric_if_there(&w, at, waiting).await, None);
    // The new backup and the bytes it lists are there; those of the old one are not known.
    assert_eq!((backups(&w, at).len(), copied(&w, at)), (2, 1));

    std::fs::remove_dir(&note).unwrap();
    std::fs::write(&note, noted).unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert!(backups(&w, at).len() >= 2);
    assert_eq!(copied(&w, at), 2);
    let backup = status(&w, at).await;
    assert_eq!(backup["good"], true, "{backup}");
    assert_eq!(metric_if_there(&w, at, waiting).await, Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_note_that_does_not_read_is_not_replaced() {
    let mut w = open(false).await;
    let (at, node) = leader(&w).await;
    let (node, note, noted) = restarted_with_an_unread_note(&mut w, at, node).await;
    delete_file(&w).await;
    sweep_past_grace(&node);
    std::fs::remove_dir(&note).unwrap();
    std::fs::write(&note, noted).unwrap();
    let mode = |m| std::fs::set_permissions(&note, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o000); // proves nothing as root, who reads it all the same
    let _failed = node.backup_everything().await;
    if note.exists() {
        mode(0o600);
    }
    let _report = node.backup_everything().await.unwrap();
    assert!(backups(&w, at).len() >= 2);
    assert_eq!(copied(&w, at), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_note_that_does_not_read_stops_no_other_apps_backup() {
    let mut w = open(false).await;
    let (at, node) = leader(&w).await;
    drop(node);
    w.c.stop(at).await;
    let other = backup_dir(&w, at).join("other/segments/.waiting");
    std::fs::create_dir_all(&other).unwrap();
    w.c.restart(at, |_| {}).await;
    let node = Arc::clone(&w.c.nodes[at].as_ref().unwrap().node);
    let hosted = || node.hosted(&w.app).is_some();
    until(EVENTUALLY, "the app is back", hosted).await;
    let failed = node.backup_everything().await.unwrap_err();
    assert!(
        format!("{failed:#}").contains("other/segments/.waiting"),
        "{failed:#}"
    );
    assert_eq!((backups(&w, at).len(), copied(&w, at)), (1, 1));
    let backup = status(&w, at).await;
    assert_eq!(backup["good"], true, "{backup}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn bytes_that_do_not_list_in_the_backup_directory_are_not_lost() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    testing::low_disk(&backup_dir(&w, at), true);
    let _report = node.backup_everything().await.unwrap();
    // The bytes are nowhere on this node, and what the directory has of them does not list.
    delete_file(&w).await;
    (node.engine.delete_segment(&sha256_hex(&file_bytes()))).unwrap();
    let segments = app_dir(&w, at).join("segments");
    std::fs::remove_dir_all(&segments).unwrap();
    std::fs::write(&segments, b"").unwrap();
    let _failed = node.backup_everything().await.unwrap_err();
    let lost = || metric(&w, at, "calimero_backup_segments_lost_total");
    assert_eq!(lost().await, 0);
    std::fs::remove_file(&segments).unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(lost().await, 1);
}

/// While an install holds the app's state nobody knows whether it lists the bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn bytes_waited_for_long_are_not_lost_while_an_install_holds_the_state() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let _name = backed_up_without_its_file(&w, at, &node).await;
    for r in w.c.nodes.iter().flatten() {
        let hash = sha256_hex(&file_bytes());
        r.node.engine.delete_segment(&hash).unwrap();
    }
    testing::backups_waited_more(&node.config.data_dir, 8 * 86_400);
    let lost = || metric(&w, at, "calimero_backup_segments_lost_total");
    let group = node.hosted(&w.app).unwrap();
    let installing = group.hold_state();
    node.set_request_wait(Duration::from_millis(500));
    let _failed = node.backup_everything().await;
    assert_eq!(lost().await, 0);
    drop(installing);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(lost().await, 1);
}

/// Without the app's own note, the pass after finds what its backup lists and the directory lacks.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn bytes_no_note_names_are_copied_once_the_directory_lists_again() {
    let mut w = open(false).await;
    // Not the leader: its restart brings no new entry, so no new backup either.
    let at = (leader(&w).await.0 + 1) % 3;
    let node = Arc::clone(&w.c.nodes[at].as_ref().unwrap().node);
    testing::low_disk(&backup_dir(&w, at), true);
    let _report = node.backup_everything().await.unwrap();
    drop(node);
    w.c.stop(at).await;
    std::fs::remove_file(app_dir(&w, at).join("segments/.waiting")).unwrap();
    let dir = backup_dir(&w, at);
    let mode = |m| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o300); // proves nothing as root, who lists it all the same
    w.c.restart(at, |_| {}).await;
    testing::low_disk(&backup_dir(&w, at), false);
    let node = Arc::clone(&w.c.nodes[at].as_ref().unwrap().node);
    let hosted = || node.hosted(&w.app).is_some();
    until(EVENTUALLY, "the app is back", hosted).await;
    // A directory changed a moment ago is listed again in any case.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let _failed = node.backup_everything().await;
    mode(0o700);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_deleted_right_after_a_restart_leaves_the_bytes_a_backup_waits_for() {
    let mut w = open(false).await;
    let (at, node) = leader(&w).await;
    let hash = sha256_hex(&file_bytes());
    let bytes = node.engine.get_segment(&hash).unwrap().unwrap();
    for r in w.c.nodes.iter().flatten() {
        r.node.engine.delete_segment(&hash).unwrap();
    }
    let _report = node.backup_everything().await.unwrap();
    node.engine.put_segment(&hash, &bytes).unwrap();
    drop(node);
    w.c.stop(at).await;
    w.c.restart(at, |_| {}).await;
    let node = Arc::clone(&w.c.nodes[at].as_ref().unwrap().node);
    let hosted = || node.hosted(&w.app).is_some();
    until(EVENTUALLY, "the app is back", hosted).await;

    delete_app(&w, &node).await;
    assert!(holds(&node), "a backup still waits for the bytes");
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
}

/// A pass held where it writes the app's backup, which is the second one and lists one file more
/// than the first: written before the pass, or `late`, just before the snapshot is taken. Answers
/// the pass and that file's segment.
async fn held_at_the_copy(w: &World, at: usize, node: &Arc<Node>, late: bool) -> (Pass, String) {
    let dir = backup_dir(w, at);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!((backups(w, at).len(), copied(w, at)), (1, 1));
    // Backups are told apart by the second they were written in.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let mut new = None;
    if late {
        // Without an entry since the first backup there is nothing to back up.
        write(w, "forgetFile", json!({ "id": "none" })).await;
    } else {
        new = Some(new_segment(w, node, "96").await);
    }
    testing::hold_backups(&app_dir(w, at));
    let pass = spawn_pass(node);
    let held = || testing::backup_held(&app_dir(w, at));
    until(EVENTUALLY, "the app's backup is held", held).await;
    if late {
        new = Some(new_segment(w, node, "96").await);
    }
    testing::slow_backup_files(&dir, Duration::from_secs(60));
    testing::release_backups(&app_dir(w, at));
    let writes = || testing::backup_file_waiting(&dir);
    until(EVENTUALLY, "the app's copy is held", writes).await;
    (pass, new.unwrap())
}

fn spawn_pass(node: &Arc<Node>) -> Pass {
    let node = Arc::clone(node);
    tokio::spawn(async move { node.backup_everything().await.map(drop) })
}

/// The segment of a file the app writes now.
async fn new_segment(w: &World, node: &Node, seed: &str) -> String {
    let before = node.engine.list_segments().unwrap();
    write(w, "putUnkept", json!({ "len": "8", "seed": seed })).await;
    let mut new = node.engine.list_segments().unwrap();
    new.retain(|hash| !before.contains(hash));
    new.pop().expect("a new segment")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_deleted_while_its_backup_is_written_leaves_the_bytes_it_lists() {
    deleted_while_written(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_that_failed_after_it_had_its_name_still_gets_its_bytes() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let dir = backup_dir(&w, at);
    let (pass, _new) = held_at_the_copy(&w, at, &node, false).await;
    delete_app(&w, &node).await;
    testing::fail_backup_sync(&dir, true);
    testing::heal_backup_files(&dir);
    pass.await.unwrap().unwrap();
    testing::fail_backup_sync(&dir, false);
    assert_eq!((backups(&w, at).len(), copied(&w, at)), (2, 2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_file_written_just_before_the_snapshot_is_held_for_the_backup_too() {
    deleted_while_written(true).await;
}

async fn deleted_while_written(late: bool) {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let (pass, _new) = held_at_the_copy(&w, at, &node, late).await;
    delete_app(&w, &node).await;
    testing::heal_backup_files(&backup_dir(&w, at));
    pass.await.unwrap().unwrap();
    assert_eq!((backups(&w, at).len(), copied(&w, at)), (2, 2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn nothing_waits_for_a_backup_that_was_not_written() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    testing::hold_backups(&app_dir(&w, at));
    let pass = spawn_pass(&node);
    let held = || testing::backup_held(&app_dir(&w, at));
    until(EVENTUALLY, "the app's backup is held", held).await;
    assert_eq!(metric(&w, at, "calimero_backup_segments_waiting").await, 1);
    delete_app(&w, &node).await;
    testing::release_backups(&app_dir(&w, at));
    pass.await.unwrap().unwrap();
    assert_eq!(metric(&w, at, "calimero_backup_segments_waiting").await, 0);
    assert!(!app_dir(&w, at).join("segments/.waiting").exists());
    assert_eq!(copied(&w, at), 0);
}

/// The first backup lists a segment, the second does not, and now the app lists it again. Answers
/// the segment.
async fn listed_again(w: &World, at: usize, node: &Node) -> String {
    let again = new_segment(w, node, "96").await;
    let _report = node.backup_everything().await.unwrap();
    // Backups are told apart by the second they were written in.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    w.c.advance_all(PAST_IDLE_MS);
    write(w, "putUnkept", json!({ "len": "8", "seed": "97" })).await;
    let _report = node.backup_everything().await.unwrap();
    let noted = app_dir(w, at).join("segments/.unlisted");
    assert_ne!(std::fs::read(&noted).unwrap(), b"{}");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    write(w, "putUnkept", json!({ "len": "8", "seed": "96" })).await;
    again
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_backup_is_written_while_its_segments_cannot_be_noted_as_listed_again() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let _again = listed_again(&w, at, &node).await;
    let blocked = app_dir(&w, at).join("segments/..unlisted.tmp");
    std::fs::create_dir(&blocked).unwrap();
    let e = node.backup_everything().await.unwrap_err();
    assert!(format!("{e:#}").contains(&w.app), "{e:#}");
    assert_eq!(backups(&w, at).len(), 2);
    std::fs::remove_dir(&blocked).unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(backups(&w, at).len(), 3);
}

/// The pass that writes the third backup ends before its clean-up. Once the first two are gone, the
/// third still has its bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_segment_listed_again_by_a_pass_cut_short_stays_for_that_backup() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let again = listed_again(&w, at, &node).await;

    // The third backup is there, and the pass ends where it copies the new segment.
    let _new = new_segment(&w, &node, "98").await;
    testing::hold_backups(&app_dir(&w, at));
    let pass = spawn_pass(&node);
    let held = || testing::backup_held(&app_dir(&w, at));
    until(EVENTUALLY, "the app's backup is held", held).await;
    testing::slow_backup_files(&backup_dir(&w, at), Duration::from_secs(2));
    testing::release_backups(&app_dir(&w, at));
    let copies = || {
        let names = backups(&w, at);
        let last = names.last().map(|n| format!("{n}.manifest"));
        names.len() == 3
            && last.is_some_and(|m| app_dir(&w, at).join(m).exists())
            && testing::backup_file_waiting(&backup_dir(&w, at))
    };
    until(EVENTUALLY, "the new segment's copy is held", copies).await;
    pass.abort();
    testing::heal_backup_files(&backup_dir(&w, at));
    assert!(pass.await.unwrap_err().is_cancelled());

    tokio::time::sleep(Duration::from_millis(1100)).await;
    w.c.advance_all(PAST_IDLE_MS);
    write(&w, "putUnkept", json!({ "len": "8", "seed": "99" })).await;
    let _report = node.backup_everything().await.unwrap();
    let names = backups(&w, at);
    assert_eq!(names.len(), 4);
    for old in &names[..2] {
        std::fs::remove_file(app_dir(&w, at).join(old)).unwrap();
        std::fs::remove_file(app_dir(&w, at).join(format!("{old}.manifest"))).unwrap();
    }
    let _report = node.backup_everything().await.unwrap();
    for r in w.c.nodes.iter().flatten() {
        r.node.engine.delete_segment(&again).unwrap();
    }
    let _restored = restore(&w, at, &names[2]).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn silent_replicas_do_not_keep_other_bytes_from_being_copied() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let others = |delay| {
        for config in
            w.c.configs
                .iter()
                .filter(|c| c.node_id != node.config.node_id)
        {
            testing::slow_segment_reads(&config.public_url, delay);
        }
    };
    let _here = new_segment(&w, &node, "96").await;
    others(Duration::from_secs(60));
    (node.engine.delete_segment(&sha256_hex(&file_bytes()))).unwrap();
    let started = std::time::Instant::now();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
    // Five seconds for each of the two, not all of the pass's time.
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
    others(Duration::ZERO);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_low_backup_disk_takes_the_backups_and_not_the_files_bytes() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    testing::low_disk(&backup_dir(&w, at), true);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!((backups(&w, at).len(), copied(&w, at)), (1, 0));
    assert_eq!(metric(&w, at, "calimero_backup_segments_waiting").await, 1);
    let backup = status(&w, at).await;
    assert_eq!(backup["reason"], "files", "{backup}");
    testing::low_disk(&backup_dir(&w, at), false);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
    let backup = status(&w, at).await;
    assert_eq!(backup["good"], true, "{backup}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deleted_apps_segments_go_with_its_last_backup() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
    delete_app(&w, &node).await;
    testing::orphaned_after(&node.config.data_dir, Duration::ZERO);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1, "its backup is still there");
    for name in backups(&w, at) {
        std::fs::remove_file(app_dir(&w, at).join(&name)).unwrap();
        std::fs::remove_file(app_dir(&w, at).join(format!("{name}.manifest"))).unwrap();
    }
    let _report = node.backup_everything().await.unwrap();
    assert!(!app_dir(&w, at).join("segments").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_whose_kept_bytes_are_damaged_is_not_offered() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    // The first two list the world's file, the third does not.
    for seed in ["96", "97", "98"] {
        if seed == "98" {
            delete_file(&w).await;
        }
        write(&w, "putUnkept", json!({ "len": "8", "seed": seed })).await;
        let _report = node.backup_everything().await.unwrap();
        // Backups are told apart by the second they were written in.
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
    let kept = std::fs::read_dir(app_dir(&w, at).join("segments")).unwrap();
    let largest = kept.flatten().max_by_key(|e| e.metadata().unwrap().len());
    std::fs::write(largest.unwrap().path(), b"damaged").unwrap();
    for r in w.c.nodes.iter().flatten() {
        (r.node.engine.delete_segment(&sha256_hex(&file_bytes()))).unwrap();
    }
    let names = backups(&w, at);
    let e = restore(&w, at, &names[0]).await.unwrap_err();
    assert_eq!(e.code(), Some("RECOVERY_SEGMENTS_MISSING"), "{e}");
    assert_eq!(e.details().unwrap()["completeBackup"], names[2], "{e}");
}

/// The directory as a stop between the copy and the end of the pass leaves it: the backup is
/// there, and beside it what was written down before the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_stopped_before_its_pass_ended_still_holds_what_the_backup_lists() {
    let mut w = open(false).await;
    let (at, node) = leader(&w).await;
    let (pass, new) = held_at_the_copy(&w, at, &node, false).await;
    let segments = app_dir(&w, at).join("segments");
    let noted = std::fs::read(segments.join(".waiting"));
    testing::heal_backup_files(&backup_dir(&w, at));
    pass.await.unwrap().unwrap();
    drop(node);
    w.c.stop(at).await;
    std::fs::remove_dir_all(&segments).unwrap();
    std::fs::create_dir(&segments).unwrap();
    if let Ok(noted) = noted {
        std::fs::write(segments.join(".waiting"), noted).unwrap();
    }
    w.c.restart(at, |_| {}).await;
    let node = Arc::clone(&w.c.nodes[at].as_ref().unwrap().node);
    let hosted = || node.hosted(&w.app).is_some();
    until(EVENTUALLY, "the app is back", hosted).await;

    delete_app(&w, &node).await;
    let held = || node.engine.get_segment(&new).unwrap().is_some();
    assert!(held(), "the backup still waits for the bytes");
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
    sweep_past_grace(&node);
    assert!(!held(), "nothing waits for them any more");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn copied_bytes_are_looked_at_again_only_once_the_apps_directory_changed() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let settled = Duration::from_secs(5); // a directory that changed just now is listed again
    let _report = node.backup_everything().await.unwrap();
    tokio::time::sleep(settled).await;
    let _report = node.backup_everything().await.unwrap();
    std::fs::remove_dir_all(app_dir(&w, at).join("segments")).unwrap();
    std::fs::create_dir(app_dir(&w, at).join("segments")).unwrap();
    tokio::time::sleep(settled).await;
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1, "the directory changed");

    tokio::time::sleep(settled).await;
    let _report = node.backup_everything().await.unwrap();
    for segment in std::fs::read_dir(app_dir(&w, at).join("segments")).unwrap() {
        std::fs::remove_file(segment.unwrap().path()).unwrap();
    }
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 0, "it did not");
}

/// Nothing is written between the passes, so the state is the one the last backup was of.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_deleted_after_its_pass_is_written_again_with_its_bytes() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let _report = node.backup_everything().await.unwrap();
    let there = (backups(&w, at), copied(&w, at));
    assert_eq!((there.0.len(), there.1), (1, 1));
    std::fs::remove_dir_all(app_dir(&w, at)).unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!((backups(&w, at), copied(&w, at)), there);
    assert_eq!(status(&w, at).await["good"], true);
}

/// As the directory comes back from where it is stored: without the node's own notes. What a
/// backup lacks then shows in its list and the files that are there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_without_the_nodes_notes_still_refuses_and_names_a_complete_backup() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let blocked = backed_up_while_blocked(&w, at, &node).await;
    for seed in ["96", "97"] {
        // Backups are told apart by the second they were written in.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        if seed == "97" {
            delete_file(&w).await;
        }
        write(&w, "putUnkept", json!({ "len": "8", "seed": seed })).await;
        let _failed = node.backup_everything().await.unwrap_err();
    }
    let names = backups(&w, at);
    assert_eq!(names.len(), 3, "{names:?}");
    std::fs::remove_file(&blocked).unwrap();
    // The first two list the deleted file, whose bytes are lost; the third does not.
    let hash = sha256_hex(&file_bytes());
    for r in w.c.nodes.iter().flatten() {
        r.node.engine.delete_segment(&hash).unwrap();
    }
    let _report = node.backup_everything().await.unwrap();
    for note in [".waiting", ".unlisted"] {
        let _none = std::fs::remove_file(app_dir(&w, at).join("segments").join(note));
    }

    let group = node.hosted(&w.app).unwrap().id();
    let e = restore(&w, at, &names[0]).await.unwrap_err();
    assert_eq!(e.code(), Some("RECOVERY_SEGMENTS_MISSING"), "{e}");
    assert_eq!(e.details().unwrap()["completeBackup"], names[2], "{e}");
    assert_eq!(node.hosted(&w.app).unwrap().id(), group, "nothing changed");
    let _restored = restore(&w, at, &names[2]).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pass_out_of_time_leaves_the_rest_of_the_bytes_to_the_next() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    node.limit_segment_copy(Duration::ZERO);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 0);
    assert_eq!(metric(&w, at, "calimero_backup_segments_waiting").await, 1);
    node.limit_segment_copy(calimero_node::node::SEGMENT_COPY_PER_PASS);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pass_rests_three_times_as_long_as_each_copy_took() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    node.limit_segment_copy(Duration::ZERO);
    for seed in ["94", "95"] {
        write(&w, "putUnkept", json!({ "len": "8", "seed": seed })).await;
    }
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(metric(&w, at, "calimero_backup_segments_waiting").await, 3);

    // Time for all three, but not with the rests between them.
    testing::slow_backup_files(&backup_dir(&w, at), Duration::from_millis(300));
    node.limit_segment_copy(Duration::from_secs(2));
    let _report = node.backup_everything().await.unwrap();
    let after_one_pass = copied(&w, at);
    assert!((1..3).contains(&after_one_pass), "{after_one_pass}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_app_gets_its_turn_in_a_pass_and_over_the_passes() {
    let mut w = open(false).await;
    let (at, node) = leader(&w).await;
    for seed in ["94", "95"] {
        write(&w, "putUnkept", json!({ "len": "8", "seed": seed })).await;
    }
    let first = app_dir(&w, at);

    let created = w.alice.apps().create(typed(json!({
        "name": "more files", "org": w.org, "package": PACKAGE, "version": "1.0.0",
    })));
    w.app = s(&created.await.map(wire).unwrap()["appId"]);
    for seed in ["96", "97", "98"] {
        write(&w, "putUnkept", json!({ "len": "8", "seed": seed })).await;
    }
    // One node backs both up.
    for _ in 0..30 {
        if leader(&w).await.0 == at {
            break;
        }
        let _r = (node.hosted(&w.app).unwrap().raft().trigger().elect(false)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_eq!(leader(&w).await.0, at, "one node leads both apps");
    let second = app_dir(&w, at);

    node.limit_segment_copy(Duration::ZERO);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!((copied_in(&first), copied_in(&second)), (0, 0));

    // A copy takes longer than a pass has: at most one each.
    testing::slow_backup_files(&backup_dir(&w, at), Duration::from_secs(2));
    node.limit_segment_copy(Duration::from_secs(1));
    let both = || (copied_in(&first), copied_in(&second));
    for _ in 0..20 {
        if both().0 + both().1 == 2 {
            break;
        }
        let _report = node.backup_everything().await.unwrap();
    }
    assert_eq!(both(), (1, 1));

    // The rest in one pass, apart by more than a file system's clock ticks.
    testing::slow_backup_files(&backup_dir(&w, at), Duration::from_millis(50));
    node.limit_segment_copy(Duration::from_secs(600));
    let _report = node.backup_everything().await.unwrap();
    let mut order: Vec<_> = [&first, &second]
        .into_iter()
        .flat_map(|app| std::fs::read_dir(app.join("segments")).unwrap().flatten())
        .filter(|e| !e.file_name().as_encoded_bytes().starts_with(b"."))
        .map(|e| (e.metadata().unwrap().modified().unwrap(), e.path()))
        .collect();
    order.sort();
    let apps: Vec<_> = order.iter().map(|(_, p)| p.starts_with(&first)).collect();
    assert_eq!(both(), (3, 3));
    assert!(apps.windows(2).all(|two| two[0] != two[1]), "{apps:?}");
}

/// [`open`] with an uploader beside each node.
async fn open_with_uploaders() -> World {
    let w = open_with(false, |config| {
        config.backup_upload_state = Some(config.data_dir.join("upload-state.json"));
    })
    .await;
    let (_at, node) = leader(&w).await;
    a_replica_agrees(&w, &node).await;
    w
}

/// Waits until `node`, the app's leader, compared its state with a replica that has the same at the
/// last entry: before that none of its backups there counts, and it deletes none.
async fn a_replica_agrees(w: &World, node: &Node) {
    let g = node.hosted(&w.app).unwrap();
    let group = g.id();
    for _ in 0..100 {
        let compared = node.compare_digests().await;
        let agrees =
            |o| matches!(o, calimero_log::Comparison::Agree { index } if index == g.applied());
        if (compared.iter()).any(|c| c.group == group && agrees(c.outcome)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no replica agrees with the leader");
}

/// The uploader's word that every segment last written before `kept_before` is uploaded, and the
/// app's backups as they are now.
fn uploaded(w: &World, at: usize, kept_before: u64) {
    let mut done = serde_json::Map::new();
    for file in std::fs::read_dir(app_dir(w, at)).into_iter().flatten() {
        let file = file.unwrap();
        let (name, m) = (
            file.file_name().into_string().unwrap(),
            file.metadata().unwrap(),
        );
        let mtime_ns = m.mtime() * 1_000_000_000 + m.mtime_nsec();
        let _none = done.insert(
            format!("{}/{name}", w.app),
            json!([m.len(), mtime_ns, now_secs()]),
        );
    }
    let state = json!({
        "format": 1,
        "done": done,
        "parts": { "keptBefore": kept_before, "at": now_secs() },
    });
    let path = w.c.configs[at].backup_upload_state.as_ref().unwrap();
    std::fs::write(path, state.to_string()).unwrap();
}

/// Removes the backup `name` of the app and its manifest.
fn remove_backup(w: &World, at: usize, name: &str) {
    for file in [name.to_owned(), format!("{name}.manifest")] {
        std::fs::remove_file(app_dir(w, at).join(file)).unwrap();
    }
}

/// A pass that lists the app's directory again.
async fn pass_after_a_change(w: &World, at: usize, node: &Node) -> eyre::Result<()> {
    let changed = app_dir(w, at).join(".changed");
    std::fs::write(&changed, b"").unwrap();
    std::fs::remove_file(&changed).unwrap();
    node.backup_everything().await.map(drop)
}

/// The app's directory with a segment that no backup left there lists. Answers how many it holds.
async fn with_an_unlisted_segment(w: &World, at: usize, node: &Node) -> usize {
    let _report = node.backup_everything().await.unwrap();
    for deleted in [true, false] {
        // Backups are told apart by the second they were written in.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        if deleted {
            delete_file(w).await;
        } else {
            write(w, "putUnkept", json!({ "len": "8", "seed": "98" })).await;
        }
        let _report = node.backup_everything().await.unwrap();
    }
    let names = backups(w, at);
    assert_eq!(names.len(), 3, "{names:?}");
    names[..2].iter().for_each(|n| remove_backup(w, at, n));
    copied(w, at)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn with_an_uploader_bytes_no_backup_lists_stay_until_they_are_uploaded() {
    let w = open_with_uploaders().await;
    let (at, node) = leader(&w).await;
    uploaded(&w, at, 0);
    let held = with_an_unlisted_segment(&w, at, &node).await;
    pass_after_a_change(&w, at, &node).await.unwrap();
    assert_eq!(copied(&w, at), held, "nothing is uploaded yet");

    tokio::time::sleep(Duration::from_millis(1100)).await;
    uploaded(&w, at, now_secs());
    pass_after_a_change(&w, at, &node).await.unwrap();
    assert_eq!(copied(&w, at), held - 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_backup_directory_loses_nothing_while_what_waits_does_not_read() {
    let mut w = open_with_uploaders().await;
    let (at, node) = leader(&w).await;
    uploaded(&w, at, 0);
    let _held = with_an_unlisted_segment(&w, at, &node).await;
    let old = backups(&w, at).pop().unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    write(&w, "putUnkept", json!({ "len": "8", "seed": "97" })).await;
    let _report = node.backup_everything().await.unwrap();
    let held = copied(&w, at);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    uploaded(&w, at, now_secs());
    testing::orphaned_after(&node.config.data_dir, Duration::ZERO);
    let orphan = backup_dir(&w, at).join("orphan/segments");
    std::fs::create_dir_all(&orphan).unwrap();
    let note = backup_dir(&w, at).join("other/segments/.waiting");
    std::fs::create_dir_all(&note).unwrap();
    drop(node);
    w.c.stop(at).await;
    w.c.restart(at, |_| {}).await;
    let node = Arc::clone(&w.c.nodes[at].as_ref().unwrap().node);
    let hosted = || node.hosted(&w.app).is_some();
    until(EVENTUALLY, "the app is back", hosted).await;

    let _unread = pass_after_a_change(&w, at, &node).await.unwrap_err();
    assert_eq!((copied(&w, at), orphan.exists()), (held, true));
    assert!(backups(&w, at).contains(&old));
    std::fs::remove_dir(&note).unwrap();
    // The leader tells what a round found in the next one.
    for _ in 0..2 {
        let (_at, leader) = leader(&w).await;
        a_replica_agrees(&w, &leader).await;
    }
    pass_after_a_change(&w, at, &node).await.unwrap();
    assert_eq!((copied(&w, at), orphan.exists()), (held - 1, false));
    assert!(!backups(&w, at).contains(&old));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_last_complete_backup_stays_while_the_newest_waits_for_its_bytes() {
    let w = open_with_uploaders().await;
    let (at, node) = leader(&w).await;
    let _report = node.backup_everything().await.unwrap();
    // Backups are told apart by the second they were written in.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    testing::low_disk(&backup_dir(&w, at), true);
    let _new = new_segment(&w, &node, "96").await;
    let _report = node.backup_everything().await.unwrap();
    a_replica_agrees(&w, &node).await;
    let both = backups(&w, at);
    assert_eq!((both.len(), copied(&w, at)), (2, 1));

    tokio::time::sleep(Duration::from_millis(1100)).await;
    uploaded(&w, at, now_secs());
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(backups(&w, at), both, "the newest lacks bytes");
    testing::low_disk(&backup_dir(&w, at), false);
    let _copied = node.backup_everything().await.unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(backups(&w, at), both[1..]);
    let _restored = restore(&w, at, &both[1]).await.unwrap();
}

/// A restore reads its backup before the app's record says that it is being restored.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_stays_while_a_restore_or_move_of_its_app_has_begun() {
    let w = open_with_uploaders().await;
    let (at, node) = leader(&w).await;
    let _report = node.backup_everything().await.unwrap();
    // Backups are told apart by the second they were written in.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    write(&w, "putUnkept", json!({ "len": "8", "seed": "95" })).await;
    let _report = node.backup_everything().await.unwrap();
    a_replica_agrees(&w, &node).await;
    let both = backups(&w, at);
    uploaded(&w, at, 1);
    let begun = node.begin_move(&w.app).unwrap();
    pass_after_a_change(&w, at, &node).await.unwrap();
    assert_eq!(backups(&w, at), both);
    drop(begun);
    pass_after_a_change(&w, at, &node).await.unwrap();
    assert_eq!(backups(&w, at), both[1..]);
    assert!(node.begin_move(&w.app).is_some(), "it is free again");
}

/// Bytes copied while the clock is behind do not count as uploaded once it is right again: the
/// uploader has not looked since.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn bytes_copied_while_the_clock_is_behind_are_as_new_as_the_uploaders_last_look() {
    let w = open_with_uploaders().await;
    let (at, node) = leader(&w).await;
    let look = now_secs() + 3600;
    let state = w.c.configs[at].backup_upload_state.as_ref().unwrap();
    let said = json!({ "format": 1, "parts": { "keptBefore": look, "at": look } });
    std::fs::write(state, said.to_string()).unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
    let segments = std::fs::read_dir(app_dir(&w, at).join("segments")).unwrap();
    let written: Vec<_> = segments
        .map(Result::unwrap)
        .filter(|f| !f.file_name().to_string_lossy().starts_with('.'))
        .map(|f| f.metadata().unwrap().mtime())
        .collect();
    assert_eq!(written, [i64::try_from(look).unwrap()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_stays_while_its_app_is_being_restored() {
    let w = open_with_uploaders().await;
    let (at, node) = leader(&w).await;
    let _report = node.backup_everything().await.unwrap();
    let old = backups(&w, at).pop().unwrap();
    // Backups are told apart by the second they were written in.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    write(&w, "forgetFile", json!({ "id": w.file })).await; // it still lists the file's bytes
    uploaded(&w, at, now_secs());
    testing::hold_backups(&app_dir(&w, at));
    let pass = spawn_pass(&node);
    let held = || testing::backup_held(&app_dir(&w, at));
    until(EVENTUALLY, "the app's backup is held", held).await;
    testing::slow_backup_files(&backup_dir(&w, at), Duration::from_secs(60));
    testing::release_backups(&app_dir(&w, at));
    let writes = || testing::backup_file_waiting(&backup_dir(&w, at));
    until(EVENTUALLY, "the app's copy is held", writes).await;

    // The new replicas get nothing, so the restore stays under way.
    let group = node.hosted(&w.app).unwrap().id() + 1;
    let hold = |on| {
        for url in w.c.urls.iter().filter(|u| **u != w.c.urls[at]) {
            testing::hold_raft(url, group, on);
        }
    };
    hold(true);
    let ends = async {
        let restores = || node.sys(|s| s.apps.records[&w.app].restore.is_some());
        until(EVENTUALLY, "the restore is under way", restores).await;
        testing::heal_backup_files(&backup_dir(&w, at));
        pass.await.unwrap().unwrap();
        let (left, still) = (backups(&w, at), restores());
        hold(false);
        assert!(still && left.len() == 2 && left.contains(&old), "{left:?}");
    };
    let (restored, ()) = tokio::join!(restore(&w, at, &old), ends);
    let _restored = restored.unwrap();
}

/// Takes the bytes of the app's file from every node; `node` still lists them.
fn lose_bytes(w: &World, node: &Arc<Node>) {
    let hash = sha256_hex(&file_bytes());
    for r in w.c.nodes.iter().flatten() {
        if Arc::ptr_eq(&r.node, node) {
            r.node.engine.delete_blob(&format!("seg.{hash}")).unwrap();
        } else {
            r.node.engine.delete_segment(&hash).unwrap();
        }
    }
    assert!(node.engine.has_segment(&hash).unwrap() && !holds(node));
}

fn restoring(w: &World, node: &Node) -> bool {
    node.sys(|s| s.apps.records[&w.app].restore.is_some())
}

/// Bytes this node lists and cannot read are taken from beside the backup.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_takes_bytes_that_do_not_read_here_from_beside_the_backup() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
    let name = backups(&w, at).pop().unwrap();
    lose_bytes(&w, &node);
    let _restored = restore(&w, at, &name).await.unwrap();
    assert!(!restoring(&w, &node) && holds(&node));
}

/// An app on one node alone, with no other to hand the bytes to, is not restored without them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_on_one_node_is_refused_while_the_bytes_do_not_read() {
    let w = open_in(Cluster::start(1).await, false).await;
    let (at, node) = leader(&w).await;
    node.limit_segment_copy(Duration::ZERO);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 0);
    let name = backups(&w, at).pop().unwrap();
    let group = node.hosted(&w.app).unwrap().id();
    lose_bytes(&w, &node);
    let e = restore(&w, at, &name).await.unwrap_err();
    assert_eq!(e.code(), Some("RECOVERY_SEGMENTS_MISSING"), "{e}");
    assert!(!restoring(&w, &node));
    assert_eq!(node.hosted(&w.app).unwrap().id(), group, "nothing changed");
}

/// Nodes that take six seconds for a segment, as on a slow link, still give it to a restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_waits_for_bytes_from_nodes_on_a_slow_link() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    node.limit_segment_copy(Duration::ZERO);
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 0);
    let name = backups(&w, at).pop().unwrap();
    slow_others(&w, &node, Duration::from_secs(6));
    let hash = sha256_hex(&file_bytes());
    node.engine.delete_segment(&hash).unwrap();
    let _restored = restore(&w, at, &name).await.unwrap();
    assert!(holds(&node));
}

fn slow_others(w: &World, node: &Node, delay: Duration) {
    let others = (w.c.configs.iter()).filter(|c| c.node_id != node.config.node_id);
    others.for_each(|c| testing::slow_segment_reads(&c.public_url, delay));
}

/// Where a node gives no usable answer, a restore says so and names no
/// other backup; sent again once it answers, it goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_names_no_other_backup_while_a_node_does_not_answer() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1, "a complete backup");
    tokio::time::sleep(Duration::from_millis(1100)).await; // backups differ by the second
    let new = new_segment(&w, &node, "98").await;
    node.limit_segment_copy(Duration::ZERO);
    let _report = node.backup_everything().await.unwrap();
    let name = backups(&w, at).pop().unwrap();
    assert_eq!((backups(&w, at).len(), copied(&w, at)), (2, 1));

    slow_others(&w, &node, Duration::from_secs(5));
    testing::segment_wait(&node.config.data_dir, Duration::from_secs(1));
    node.engine.delete_segment(&new).unwrap();
    let e = restore(&w, at, &name).await.unwrap_err();
    assert_eq!(e.code(), Some("RECOVERY_SEGMENTS_MISSING"), "{e}");
    assert!(e.to_string().contains("gave no usable answer"), "{e}");
    assert!(e.details().is_none_or(Value::is_null), "{e}");
    assert!(!restoring(&w, &node));
    slow_others(&w, &node, Duration::ZERO);
    let _restored = restore(&w, at, &name).await.unwrap();
}
