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

type Pass = tokio::task::JoinHandle<eyre::Result<()>>;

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
    delete_app(&w, &node).await;
    assert!(holds(&node), "a backup still waits for the bytes");
    std::fs::remove_file(&blocked).unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!(copied(&w, at), 1);
}

/// Deletes the app, and waits until its files are gone from the other nodes.
async fn delete_app(w: &World, node: &Arc<Node>) {
    let _deleted = w.alice.apps().delete(&w.app).await.unwrap();
    let dropped = || {
        let mut others = (w.c.nodes.iter().flatten()).filter(|r| !Arc::ptr_eq(&r.node, node));
        node.hosted(&w.app).is_none() && others.all(|r| !holds(&r.node))
    };
    until(EVENTUALLY, "the app and its files are gone", dropped).await;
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
/// than the first. Answers the pass and that file's segment.
async fn held_at_the_copy(w: &World, at: usize, node: &Arc<Node>) -> (Pass, String) {
    let dir = w.c.configs[at].backup_dir.clone().unwrap();
    let _report = node.backup_everything().await.unwrap();
    assert_eq!((backups(w, at).len(), copied(w, at)), (1, 1));
    // Backups are told apart by the second they were written in.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let before = node.engine.list_segments().unwrap();
    write(w, "putUnkept", json!({ "len": "8", "seed": "96" })).await;
    let mut new = node.engine.list_segments().unwrap();
    new.retain(|hash| !before.contains(hash));
    // Long enough to be seen here, and short for the groups before the app's.
    calimero_node::testing::slow_backup_files(&dir, Duration::from_secs(1));
    let pass = tokio::spawn({
        let node = Arc::clone(node);
        async move { node.backup_everything().await.map(drop) }
    });
    let writes = || {
        let mut names = std::fs::read_dir(app_dir(w, at)).unwrap().flatten();
        names.any(|e| e.path().extension().is_some_and(|x| x == "tmp"))
    };
    until(EVENTUALLY, "the app's copy is held", writes).await;
    calimero_node::testing::slow_backup_files(&dir, Duration::from_secs(60));
    (pass, new.pop().expect("a new segment"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_deleted_while_its_backup_is_written_leaves_the_bytes_it_lists() {
    let w = open(false).await;
    let (at, node) = leader(&w).await;
    let (pass, _new) = held_at_the_copy(&w, at, &node).await;
    delete_app(&w, &node).await;
    calimero_node::testing::heal_backup_files(w.c.configs[at].backup_dir.as_ref().unwrap());
    pass.await.unwrap().unwrap();
    assert_eq!((backups(&w, at).len(), copied(&w, at)), (2, 2));
}

/// The directory as a stop between the copy and the end of the pass leaves it: the backup is
/// there, and beside it what was written down before the copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_stopped_before_its_pass_ended_still_holds_what_the_backup_lists() {
    let mut w = open(false).await;
    let (at, node) = leader(&w).await;
    let (pass, new) = held_at_the_copy(&w, at, &node).await;
    let segments = app_dir(&w, at).join("segments");
    let noted = std::fs::read(segments.join(".waiting"));
    calimero_node::testing::heal_backup_files(w.c.configs[at].backup_dir.as_ref().unwrap());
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

    let names = backups(&w, at);
    assert_eq!(names.len(), 3);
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
