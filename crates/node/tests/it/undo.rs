//! Undoing an upgrade of an app with files (`POST /apps/{app}/undo`): the restore point holds
//! all the app wrote before the upgrade, and an undo that could not end is refused before
//! anything changes. Runs the component file fixture `apps/fixture-files`.
#![allow(clippy::disallowed_methods)]
#![expect(
    clippy::result_large_err,
    reason = "a helper hands the client's own error on"
)]

use std::sync::Arc;
use std::time::Duration;

use calimero_client::Client;
use calimero_identity::testing::SoftAuthenticator;
use calimero_log::testing::BuildPoint;
use calimero_node::node::{Node, PeerBlobs, SEGMENT_GRACE, SYSTEM_GROUP};
use calimero_node::system::cluster_version::Feature;
use calimero_node::testing::{hold_mirror, hold_undos, undo_waits, UndoStep};
use calimero_node::types::RestorePointFile;
use serde_json::{json, Value};

use crate::common::{self, egress, typed, wire};
use crate::harness::poll;

/// A world whose release has a second version, of the same component under another custom section.
async fn upgradable() -> egress::World {
    let w = upgradable_in(common::Cluster::start(3).await).await;
    // What `runs_code` answers from here on is some code.
    let _first = poll::found(poll::EVENTUALLY, "node 0 runs the app", || runs_code(&w)).await;
    w
}

async fn upgradable_in(c: common::Cluster) -> egress::World {
    let w = egress::open_in(c, true).await;
    release(&w, "1.1.0").await;
    w
}

/// Uploads `version`: the same component under another custom section.
async fn release(w: &egress::World, version: &str) {
    let mut wasm = common::component("fixture-files").to_vec();
    wasm.extend_from_slice(&[0, 6, 5]);
    wasm.extend_from_slice(version.as_bytes());
    release_of(w, version, &wasm).await;
}

async fn release_of(w: &egress::World, version: &str, wasm: &[u8]) {
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let mpk = common::mpk_with_bytes_egress(egress::PACKAGE, version, wasm, &key);
    let _ok = w.alice.packages().upload(mpk, Some(&w.org)).await.unwrap();
}

/// Dave, signed in on node `i`, who is an admin of the organization as Alice is.
async fn second_admin(w: &mut egress::World, i: usize) -> (Client, SoftAuthenticator) {
    let (dave, mut pk) = common::signed_up(&w.c, i, "dave").await;
    egress::join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut pk).await;
    (dave, pk)
}

fn node(w: &egress::World, i: usize) -> &Arc<Node> {
    &w.c.nodes[i].as_ref().unwrap().node
}

/// Alice's client on node `i`.
async fn alice_on(w: &egress::World, i: usize) -> Client {
    let client = w.c.client(i);
    client.use_session(w.alice.session().await.unwrap()).await;
    client
}

async fn upgrade(w: &mut egress::World, on: &Client) -> Result<Value, calimero_client::Error> {
    upgrade_as(w, on, json!({ "version": "1.1.0" })).await
}

async fn upgrade_as(
    w: &mut egress::World,
    on: &Client,
    body: Value,
) -> Result<Value, calimero_client::Error> {
    let body = typed(body);
    let upgraded = on.apps().upgrade(&w.app, body, Some(&mut w.alice_pk));
    upgraded.await.map(wire)
}

/// The app's restore point, once node 0 knows of the upgrade.
async fn restore_point(w: &egress::World) -> RestorePointFile {
    poll::found(
        poll::EVENTUALLY,
        "the upgrade logged a restore point",
        || {
            node(w, 0).sys(|s| {
                let point = s.apps.records[&w.app].restore_point.clone();
                point.and_then(|p| p.file)
            })
        },
    )
    .await
}

/// Why the replica the upgrade runs on has no snapshot of all the app wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Late {
    Nothing,
    SlowSnapshot,
    BehindReplica,
    StoppedReplica,
}

/// Writes three files just before an upgrade and undoes it: all three are back.
async fn undo_after_late_writes(late: Late) {
    let mut w = upgradable().await;
    let leader = poll::found(poll::EVENTUALLY, "the app has a leader", || {
        w.c.app_leader(&w.app)
    })
    .await;
    let at = (leader + 1) % 3;
    let here = Arc::clone(node(&w, at));
    let group = here.hosted(&w.app).unwrap().id();
    let on_node = alice_on(&w, at).await;
    let _snapshot = here.backup_everything().await.unwrap();
    if late == Late::BehindReplica {
        calimero_node::testing::hold_raft(&w.c.urls[at], group, true);
    }
    if late == Late::StoppedReplica {
        calimero_log::testing::fail_applies(&here.config.data_dir, group, 3);
    }
    let mut files = Vec::new();
    for n in 0..3_u8 {
        let bytes = vec![n; 100];
        let none = json!({});
        let put = (w.alice).call_with_body(&w.app, "putBody", &none, None, bytes.clone());
        let put = put.await.unwrap();
        files.push((put.index, put.result.as_str().unwrap().to_owned(), bytes));
    }
    let last = files[2].0;
    if late == Late::StoppedReplica {
        let g = here.hosted(&w.app).unwrap();
        poll::until(poll::EVENTUALLY, "it stops", || g.stopped().is_some()).await;
    } else if late != Late::BehindReplica {
        egress::applied_everywhere(&w.c, &w.app, last).await;
    }
    if late == Late::SlowSnapshot {
        let data = &here.config.data_dir;
        calimero_node::testing::restore_point_wait(data, Duration::from_secs(2));
        calimero_log::testing::hold_build(data, group, BuildPoint::Read);
    }
    let _up = upgrade(&mut w, &on_node).await.unwrap();
    calimero_log::testing::release_build(&here.config.data_dir, group);
    calimero_node::testing::hold_raft(&w.c.urls[at], group, false);
    let point = restore_point(&w).await;
    assert!(
        point.source.index >= last,
        "{late:?}: {point:?}, last write {last}"
    );
    let own = point.node == here.config.node_id;
    assert_eq!(
        own,
        late == Late::Nothing,
        "{late:?}: taken on {}",
        point.node
    );

    let undone = w
        .alice
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    assert_eq!(undone.map(wire).unwrap()["restored"], true, "{late:?}");
    for (index, id, bytes) in files {
        w.file = id;
        let got = egress::stream(&w, &w.alice).await.unwrap();
        assert_eq!(got, bytes, "{late:?}: the write at {index}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_brings_back_all_written_before_the_upgrade() {
    undo_after_late_writes(Late::Nothing).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_is_taken_elsewhere_while_the_snapshot_here_is_late() {
    undo_after_late_writes(Late::SlowSnapshot).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_is_taken_elsewhere_while_the_replica_here_is_behind() {
    undo_after_late_writes(Late::BehindReplica).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_is_taken_elsewhere_while_the_replica_here_has_stopped() {
    undo_after_late_writes(Late::StoppedReplica).await;
}

/// Runs every node's segment sweep as if [`SEGMENT_GRACE`] had passed.
fn sweep(w: &egress::World) {
    let now = std::time::Instant::now();
    for i in 0..3 {
        node(w, i).sweep_segments_at(now);
        node(w, i).sweep_segments_at(now + SEGMENT_GRACE + Duration::from_secs(1));
    }
}

/// The segments of the app's file as node `i` records it.
fn recorded(w: &egress::World, i: usize) -> Option<Vec<String>> {
    let raw = <[u8; 32]>::try_from(hex::decode(&w.file).unwrap()).unwrap();
    let hosted = node(w, i).hosted(&w.app)?;
    hosted.read_local(|m, _| {
        let records = &m.state.component.blobs.records;
        records.get(&raw).map(|r| r.file.segments.clone())
    })
}

/// Says every node's disk is low, so no bytes are held for an undo.
fn low_disks(w: &egress::World) {
    for i in 0..3 {
        calimero_node::testing::low_disk(&node(w, i).config.data_dir, true);
    }
}

/// Upgrades the app, then deletes its file on every replica, its bytes still stored. Answers
/// the file's segments.
async fn upgraded_then_file_deleted(w: &mut egress::World) -> Vec<String> {
    let segments = recorded(w, 0).expect("the file's record");
    let on = alice_on(w, 0).await;
    let _up = upgrade(w, &on).await.unwrap();
    for (method, args) in [
        ("forgetFile", json!({ "id": w.file })),
        ("putUnkept", json!({ "len": "8", "seed": "99" })),
    ] {
        let call = (w.alice.apps()).call(&w.app, method, Some(args), None, None, None);
        let index = call.await.unwrap().index;
        egress::applied_everywhere(&w.c, &w.app, index).await;
        w.c.advance_all(3_700_000); // past the idle time of an unreferenced file
    }
    assert!((0..3).all(|i| recorded(w, i).is_none()), "a record is left");
    segments
}

fn holders(w: &egress::World, segments: &[String]) -> usize {
    let holds = |i: &usize| {
        segments
            .iter()
            .all(|h| node(w, *i).engine.has_segment(h).unwrap())
    };
    (0..3).filter(holds).count()
}

/// An undo whose restore could never end leaves the app as it is, and the plan says so before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_is_refused_while_a_file_it_needs_is_on_no_node() {
    let mut w = upgradable().await;
    let segments = upgraded_then_file_deleted(&mut w).await;
    low_disks(&w);
    poll::until(
        poll::EVENTUALLY,
        "the bytes are gone from every node",
        || {
            sweep(&w);
            holders(&w, &segments) == 0
        },
    )
    .await;
    let lost = "a file of the restore point is no longer on any node";
    let why = check(&w, &w.alice).await.unwrap_err();
    assert!(why.contains(lost), "{why}");
    for i in 0..3 {
        let view = alice_on(&w, i).await.apps().undo_view(&w.app).await;
        let view = view.map(wire).unwrap();
        assert_eq!(view["available"], false, "node {i}: {view}");
        assert_eq!(
            view["reason"]["code"], "RESTORE_POINT_UNAVAILABLE",
            "{view}"
        );
        let why = view["reason"]["message"].as_str().unwrap();
        assert!(why.starts_with(lost), "node {i}: {why}");
        assert_eq!(view["apps"][0]["files"]["state"], "missing", "{view}");
    }
    let refused = w
        .alice
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    let refused = refused.unwrap_err();
    assert_eq!(
        refused.code(),
        Some("RESTORE_POINT_UNAVAILABLE"),
        "{refused}"
    );
    assert!(refused.to_string().contains(lost), "{refused}");
    let app = node(&w, 0).sys(|s| s.apps.records[&w.app].clone());
    assert!(app.restore.is_none(), "{:?}", app.restore);
    let none = json!({});
    let put = (w.alice).call_with_body(&w.app, "putBody", &none, None, vec![7; 9]);
    let _still_answers = put.await.unwrap();
}

/// What the undo's check saw is still there when the person confirms, a sweep in between or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_brings_back_a_deleted_file_whose_bytes_are_held() {
    let mut w = upgradable().await;
    let segments = upgraded_then_file_deleted(&mut w).await;
    low_disks(&w);
    assert_eq!(holders(&w, &segments), 3);
    check(&w, &w.alice).await.unwrap();
    sweep(&w);
    assert_eq!(
        holders(&w, &segments),
        1,
        "the restore point's node holds them"
    );
    let undone = w
        .alice
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    assert_eq!(undone.map(wire).unwrap()["restored"], true);
    for i in 0..3 {
        let got = egress::stream(&w, &alice_on(&w, i).await).await;
        assert_eq!(got.unwrap(), egress::file_bytes(), "node {i}");
    }
}

/// The bytes of a file deleted since the upgrade stay on the restore point's node with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_brings_back_a_file_swept_everywhere_else() {
    let mut w = upgradable().await;
    let segments = upgraded_then_file_deleted(&mut w).await;
    sweep(&w);
    sweep(&w);
    assert_eq!(holders(&w, &segments), 1);
    let undone = w
        .alice
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    assert_eq!(undone.map(wire).unwrap()["restored"], true);
    for i in 0..3 {
        let got = egress::stream(&w, &alice_on(&w, i).await).await;
        assert_eq!(got.unwrap(), egress::file_bytes(), "node {i}");
    }
}

/// Bytes an undo's check pins while a sweep runs stay, though the sweep found them unpinned.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn bytes_pinned_while_a_sweep_runs_stay() {
    let mut w = upgradable().await;
    let segments = upgraded_then_file_deleted(&mut w).await;
    let point = restore_point(&w).await;
    let other = (0..3).find(|i| node(&w, *i).config.node_id != point.node);
    let other = Arc::clone(node(&w, other.unwrap()));
    let (at, wanted) = (Arc::downgrade(&other), segments.clone());
    let pins = std::sync::Mutex::new(Vec::new());
    let pin = move || {
        let pin = at.upgrade().unwrap().pin_segments(&wanted);
        pins.lock().unwrap().push(pin);
    };
    calimero_node::testing::before_segment_deletion(&other.config.data_dir, Arc::new(pin));
    sweep(&w);
    let kept = |h: &String| other.engine.has_segment(h).unwrap();
    assert!(segments.iter().all(kept), "swept while pinned");
}

/// The bytes of a file that no node serves any more are taken from beside the backups of the node
/// that holds the restore point.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_takes_a_files_bytes_from_beside_the_backups() {
    let mut w = upgradable().await;
    let bytes = egress::file_bytes();
    let _report = node(&w, 0).backup_everything().await.unwrap();
    let kept = node(&w, 0).config.backup_dir.clone().unwrap();
    let kept = std::fs::read_dir(kept.join(&w.app).join("segments")).unwrap();
    assert!(kept.count() > 0, "the backup has the bytes");
    let segments = upgraded_then_file_deleted(&mut w).await;
    assert_eq!(restore_point(&w).await.node, node(&w, 0).config.node_id);
    low_disks(&w);
    poll::until(
        poll::EVENTUALLY,
        "the bytes are gone from every node",
        || {
            sweep(&w);
            holders(&w, &segments) == 0
        },
    )
    .await;
    let undone = (w.alice.apps()).undo(&w.app, None, None, Some(&mut w.alice_pk));
    let undone = undone.await.map(wire).unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    assert_eq!(egress::stream(&w, &w.alice).await.unwrap(), bytes);
}

/// The bytes a restore point lists stay when another app that has the same file is deleted, also
/// after a restart, when the node no longer knows that two apps stored them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn bytes_a_restore_point_lists_stay_when_another_app_with_them_is_deleted() {
    let mut w = upgradable().await;
    let body = json!({ "name": "twin", "org": w.org, "package": egress::PACKAGE,
        "version": "1.0.0" });
    let twin = w.alice.apps().create(typed(body)).await.unwrap().app_id;
    let none = json!({});
    let put = (w.alice).call_with_body(&twin, "putBody", &none, None, egress::file_bytes());
    let put = put.await.unwrap();
    egress::applied_everywhere(&w.c, &twin, put.index).await;
    let segments = upgraded_then_file_deleted(&mut w).await;
    let at = holder(&w, &restore_point(&w).await);
    w.c.restart(at, |_| {}).await;
    let back = || node(&w, at).hosted(&twin).is_some() && node(&w, at).hosted(&w.app).is_some();
    poll::until(poll::EVENTUALLY, "the apps are back", back).await;
    let group = node(&w, at).hosted(&twin).unwrap().id();
    let _deleted = w.alice.apps().delete(&twin).await.unwrap();
    let gone = || !node(&w, at).holds_app_group(group);
    poll::until(poll::EVENTUALLY, "the other app is gone", gone).await;
    let read = |h: &String| node(&w, at).engine.get_segment(h).unwrap().is_some();
    assert!(segments.iter().all(read), "the restore point lists them");
    let undone = (w.alice.apps()).undo(&w.app, None, None, Some(&mut w.alice_pk));
    assert_eq!(undone.await.map(wire).unwrap()["restored"], true);
    assert_eq!(
        egress::stream(&w, &w.alice).await.unwrap(),
        egress::file_bytes()
    );
}

/// Takes the bytes of `segments` from `at`, which still lists them.
fn lose_bytes(at: &Node, segments: &[String]) {
    for hash in segments {
        at.engine.delete_blob(&format!("seg.{hash}")).unwrap();
        assert!(at.engine.has_segment(hash).unwrap());
    }
}

fn holder(w: &egress::World, point: &RestorePointFile) -> usize {
    let mut nodes = 0..w.c.nodes.len();
    nodes
        .find(|i| node(w, *i).config.node_id == point.node)
        .unwrap()
}

/// Alice's undo through `on`, until 3 s after it is logged; `at` lost the bytes of `segments`
/// between its check and that.
async fn undo_with_bytes_lost(
    w: &mut egress::World,
    (at, on): (usize, &Client),
    segments: &[String],
) {
    let (first, seed) = (Arc::clone(node(w, 0)), Arc::clone(node(w, at)));
    let app = w.app.clone();
    let data = first.config.data_dir.clone();
    let before = group_of(w, 0);
    hold_undos(&data, Some(UndoStep::Write));
    let logged = async {
        poll::until(poll::EVENTUALLY, "the undo waits", || undo_waits(&data)).await;
        lose_bytes(&seed, segments);
        hold_undos(&data, None);
        let logged = || first.sys(|s| s.apps.records[&app].group) != before;
        poll::until(poll::EVENTUALLY, "the undo is logged", logged).await;
        tokio::time::sleep(Duration::from_secs(3)).await; // longer than the seed takes with them
    };
    tokio::select! {
        undone = on.apps().undo(&app, None, None, Some(&mut w.alice_pk)) => panic!("{undone:?}"),
        () = logged => {}
    }
}

/// Bytes the restore point's node lists and cannot read are taken from another replica before the
/// undo is logged: after it, none serves them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_takes_bytes_that_do_not_read_from_another_replica() {
    let mut w = upgradable().await;
    let segments = recorded(&w, 0).expect("the file's record");
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let at = holder(&w, &restore_point(&w).await);
    lose_bytes(node(&w, at), &segments);
    let undone = on.apps().undo(&w.app, None, None, Some(&mut w.alice_pk));
    assert_eq!(undone.await.map(wire).unwrap()["restored"], true);
    assert_eq!(egress::stream(&w, &on).await.unwrap(), egress::file_bytes());
}

/// Alice's undo through `on` without her passkey: its check of the files, and why it refused.
async fn check(w: &egress::World, on: &Client) -> Result<(), String> {
    let asked = on.apps().undo(&w.app, None, None, None).await.unwrap_err();
    match asked.code() {
        Some("CONFIRM_REQUIRED") => Ok(()),
        _ => Err(asked.to_string()),
    }
}

/// How far the check of the app's restore point is, as `on` is told.
async fn files(w: &egress::World, on: &Client) -> Value {
    let view = on.apps().undo_view(&w.app).await.map(wire).unwrap();
    view["apps"][0]["files"].clone()
}

async fn checked(w: &egress::World, on: &Client) {
    let all = || async {
        let files = files(w, on).await;
        (files["state"] == "checked").then_some(()).ok_or(files)
    };
    poll::eventually(poll::EVENTUALLY, "the files are checked", all).await;
}

/// An upgraded app with two files, whose bytes the node of its restore point lost and the others
/// serve after `slow`; that node, and Alice's client of the first one.
async fn two_files_lost(slow: Duration) -> (egress::World, Arc<Node>, Client) {
    let (w, me, on, _segments) = two_files_and_segments_lost(slow).await;
    (w, me, on)
}

/// [`two_files_lost`], with the segments of both.
async fn two_files_and_segments_lost(
    slow: Duration,
) -> (egress::World, Arc<Node>, Client, Vec<String>) {
    let mut w = upgradable().await;
    let second = put(&w, &[3; 60]).await;
    let mut segments = recorded(&w, 0).expect("the file's record");
    let _first = std::mem::replace(&mut w.file, second);
    segments.extend(recorded(&w, 0).expect("the second file's record"));
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let at = holder(&w, &restore_point(&w).await);
    lose_bytes(node(&w, at), &segments);
    for i in (0..3).filter(|i| *i != at) {
        let url = &node(&w, i).config.public_url;
        calimero_node::testing::slow_segment_reads(url, slow);
    }
    let me = Arc::clone(node(&w, at));
    (w, me, on, segments)
}

/// A check that takes longer than the undo that asked for it waits goes on without another request,
/// and the undo sent once it ended goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_check_of_the_files_goes_on_after_its_undo_was_answered() {
    let (mut w, me, on) = two_files_lost(Duration::from_millis(1200)).await;
    calimero_node::testing::files_wait(&me.config.data_dir, Duration::from_secs(2));
    let before = me.segment_reads();
    let none = json!({ "state": "notChecked", "read": 0, "of": null });
    assert_eq!(files(&w, &on).await, none);
    assert_eq!(me.segment_reads(), before, "a look reads nothing");
    let why = check(&w, &on).await.unwrap_err();
    assert!(why.contains("1 of 2 segments so far; try again"), "{why}");
    let reading = json!({ "state": "reading", "read": 1, "of": 2 });
    assert_eq!(files(&w, &on).await, reading);
    checked(&w, &on).await;
    assert_eq!(me.segment_reads() - before, 2, "each looked for here once");
    let undone = on
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    let undone = undone.map(wire).unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
}

/// Undos that come at once share one check, and looks beside it read nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn undos_at_once_read_each_segment_once() {
    let (w, me, on) = two_files_lost(Duration::from_millis(500)).await;
    let before = me.segment_reads();
    let undos = futures_util::future::join_all((0..4).map(|_| check(&w, &on)));
    let looks = futures_util::future::join_all((0..4).map(|_| files(&w, &on)));
    let (undos, _looks) = tokio::join!(undos, looks);
    assert_eq!(undos, vec![Ok(()); 4]);
    assert_eq!(me.segment_reads() - before, 2, "once for each of the two");
}

/// Reading the files off a slow disk holds no call up, also on a node with one worker thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_check_of_the_files_holds_no_call_up() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    let _second = put(&w, &[3; 60]).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let data = node(&w, 0).config.data_dir.clone();
    calimero_node::testing::files_wait(&data, Duration::from_millis(1));
    calimero_node::testing::slow_disk(&data, Duration::from_secs(3));
    let why = check(&w, &on).await.unwrap_err();
    assert!(why.contains("still reading its files"), "{why}");
    let (mut calls, mut last) = (0, std::time::Instant::now());
    loop {
        let none = Some(json!({ "id": "none" }));
        let call = (on.apps()).call(&w.app, "forgetFile", none, None, None, None);
        let _written = call.await.unwrap();
        let files = files(&w, &on).await;
        // The pause too: a held worker wakes nobody.
        let took = last.elapsed();
        assert!(took < Duration::from_secs(2), "held up for {took:?}");
        last = std::time::Instant::now();
        if files["state"] == "checked" {
            break;
        }
        calls += 1;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(calls > 5, "beside the check");
}

/// A check ends at the first segment that no node has: an undo needs them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_check_of_the_files_ends_at_the_first_one_lost() {
    let (w, me, on, segments) = two_files_and_segments_lost(Duration::ZERO).await;
    let others = (0..3).map(|i| node(&w, i));
    for other in others.filter(|n| !Arc::ptr_eq(n, &me)) {
        lose_bytes(other, &segments);
    }
    let before = me.segment_reads();
    let why = check(&w, &on).await.unwrap_err();
    assert!(why.contains("no longer on any node"), "{why}");
    assert_eq!(me.segment_reads() - before, 1, "of one segment");
}

/// Three upgraded apps on one node, and Alice's client of it.
async fn three_upgraded() -> (egress::World, Client, Vec<String>) {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    let on = alice_on(&w, 0).await;
    let mut apps = vec![w.app.clone()];
    for _ in 0..2 {
        egress::with_grants(&mut w, json!([{ "kind": "anyone" }])).await;
        apps.push(w.app.clone());
    }
    for app in &apps {
        w.app.clone_from(app);
        let _up = upgrade(&mut w, &on).await.unwrap();
        let _point = restore_point(&w).await;
    }
    (w, on, apps)
}

/// A node checks two restore points at once; a third one waits its turn and says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_checks_two_restore_points_at_once() {
    let (mut w, on, apps) = three_upgraded().await;
    let data = node(&w, 0).config.data_dir.clone();
    calimero_node::testing::files_wait(&data, Duration::from_millis(500));
    calimero_node::testing::slow_disk(&data, Duration::from_secs(6));
    for (app, state) in apps.iter().zip(["reading", "reading", "waiting"]) {
        w.app.clone_from(app);
        let why = check(&w, &on).await.unwrap_err();
        assert_eq!(
            why.contains("waits for its turn"),
            state == "waiting",
            "{why}"
        );
        assert_eq!(files(&w, &on).await["state"], state);
    }
}

/// An undo whose files were all read waits for no other app's check.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_checked_undo_waits_for_no_turn() {
    let (mut w, on, apps) = three_upgraded().await;
    w.app.clone_from(&apps[0]);
    check(&w, &on).await.unwrap();
    let data = node(&w, 0).config.data_dir.clone();
    calimero_node::testing::files_wait(&data, Duration::from_millis(500));
    calimero_node::testing::slow_disk(&data, Duration::from_secs(15));
    for app in &apps[1..] {
        w.app.clone_from(app);
        let _reading = check(&w, &on).await.unwrap_err();
    }
    w.app.clone_from(&apps[0]);
    assert_eq!(check(&w, &on).await, Ok(()));
}

/// A node that is down is not taken for one that lacks the bytes: once it is back they are found.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_is_down_makes_no_file_missing() {
    let mut w = upgradable().await;
    let segments = recorded(&w, 0).expect("the file's record");
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let at = holder(&w, &restore_point(&w).await);
    let down = if at == 2 { 1 } else { 2 };
    for i in (0..3).filter(|i| *i != down) {
        lose_bytes(node(&w, i), &segments);
    }
    w.c.stop(down).await;
    let refused = || async {
        let why = check(&w, &on).await.unwrap_err();
        let silent = why.contains("1 node(s) gave no usable answer");
        silent.then_some(()).ok_or(why)
    };
    poll::eventually(poll::EVENTUALLY, "it says that one is silent", refused).await;
    assert_eq!(files(&w, &on).await["state"], "notChecked");
    w.c.restart(down, |_| {}).await;
    poll::eventually(poll::EVENTUALLY, "its bytes are found", || async {
        check(&w, &on).await
    })
    .await;
    assert_eq!(files(&w, &on).await["state"], "checked");
}

/// Bytes that another node has and the restore point's node cannot store are not lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_file_that_cannot_be_stored_is_not_missing() {
    let (w, me, on) = two_files_lost(Duration::ZERO).await;
    calimero_node::testing::keep_no_segments(&me.config.data_dir, true);
    let why = check(&w, &on).await.unwrap_err();
    assert!(why.contains("could not be stored on its node"), "{why}");
    assert_eq!(files(&w, &on).await["state"], "notChecked");
    calimero_node::testing::keep_no_segments(&me.config.data_dir, false);
    check(&w, &on).await.unwrap();
}

/// What a check found is known for a while after it, which looks do not extend, and no sweep ends a
/// check that runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_a_check_found_is_known_for_a_while() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let me = Arc::clone(node(&w, 0));
    let data = &me.config.data_dir;
    calimero_node::testing::checked_hold(data, Duration::from_secs(2));
    calimero_node::testing::files_wait(data, Duration::from_millis(100));
    calimero_node::testing::slow_disk(data, Duration::from_secs(5));
    let _reading = check(&w, &on).await.unwrap_err();
    tokio::time::sleep(Duration::from_secs(3)).await;
    me.sweep_restore_points().await;
    assert_eq!(files(&w, &on).await["state"], "reading");
    checked(&w, &on).await;
    me.sweep_restore_points().await;
    assert_eq!(files(&w, &on).await["state"], "checked");
    for _ in 0..12 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let _look = files(&w, &on).await;
    }
    me.sweep_restore_points().await;
    assert_eq!(files(&w, &on).await["state"], "notChecked");
}

/// Changes a byte of the restore point's file, with the time it was written kept where `unseen`.
fn damage(w: &egress::World, point: &RestorePointFile, unseen: bool) {
    let dir = data_dir(w, holder(w, point)).join(calimero_node::node::RESTORE_POINTS_DIR);
    let path = dir.join(&w.app).join(&point.source.name);
    let written = std::fs::metadata(&path).unwrap().modified().unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let time = if unseen {
        written
    } else {
        written + Duration::from_secs(1)
    };
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(time).unwrap();
}

/// A restore point damaged after its check is read again, and the undo is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_that_changed_since_its_check_is_read_again() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let point = restore_point(&w).await;
    check(&w, &on).await.unwrap();
    let before = group_of(&w, 0);
    damage(&w, &point, false);
    let why = check(&w, &on).await.unwrap_err();
    assert!(why.contains("the restore point is gone"), "{why}");
    let undone = on
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    let refused = undone.unwrap_err();
    assert_eq!(
        refused.code(),
        Some("RESTORE_POINT_UNAVAILABLE"),
        "{refused}"
    );
    assert_eq!(group_of(&w, 0), before, "nothing is logged");
}

/// Where the fill of an undo's group fails on its restore point, the next check reads that again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fill_that_failed_forgets_what_the_check_found() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    resume_after(&w, Duration::from_secs(3600));
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let point = restore_point(&w).await;
    damage(&w, &point, false);
    let why = check(&w, &on).await.unwrap_err();
    assert!(why.contains("the restore point is gone"), "{why}");
    damage(&w, &point, false); // the same byte: whole again
    check(&w, &on).await.unwrap();
    damage(&w, &point, true);
    undo_with_bytes_lost(&mut w, (0, &on), &[]).await;
    let forgotten = json!({ "state": "notChecked", "read": 0, "of": null });
    assert_eq!(files(&w, &on).await, forgotten);
    let why = check(&w, &on).await.unwrap_err();
    assert!(why.contains("the restore point is gone"), "{why}");
}

/// A fill that fails while the files are checked again leaves that check without an answer: what it
/// read before is not all there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_check_beside_a_fill_that_failed_does_not_pass() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    resume_after(&w, Duration::from_secs(3600));
    let mut segments = recorded(&w, 0).expect("the file's record");
    let second = put(&w, &[3; 60]).await;
    let first = std::mem::replace(&mut w.file, second);
    segments.extend(recorded(&w, 0).expect("the second file's record"));
    w.file = first;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let (me, app) = (Arc::clone(node(&w, 0)), w.app.clone());
    let data = &me.config.data_dir;
    let bytes: Vec<_> = (segments.iter())
        .map(|h| me.engine.get_segment(h).unwrap().unwrap())
        .collect();
    undo_with_bytes_lost(&mut w, (0, &on), &segments).await;
    for (hash, bytes) in segments.iter().zip(&bytes) {
        me.engine.put_segment(hash, bytes).unwrap();
    }
    calimero_node::testing::slow_disk(data, Duration::from_secs(3));
    let failed_beside = async {
        poll::eventually(poll::EVENTUALLY, "one of two is read", || async {
            let files = files(&w, &on).await;
            (files["read"] == 1).then_some(()).ok_or(files)
        })
        .await;
        calimero_node::testing::slow_disk(data, Duration::ZERO);
        lose_bytes(&me, &segments);
        let _refused = me.resume_restore_now(&app).await.unwrap_err();
        for (hash, bytes) in segments.iter().zip(&bytes) {
            me.engine.put_segment(hash, bytes).unwrap();
        }
    };
    let (checked, ()) = tokio::join!(check(&w, &on), failed_beside);
    let why = checked.unwrap_err();
    assert!(why.contains("lost while they were checked"), "{why}");
    assert_eq!(files(&w, &on).await["state"], "notChecked");
}

/// Below the cluster version that brings the look, another node asks for the check itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_look_from_another_node_checks_below_the_cluster_version_that_brings_it() {
    let c = common::Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.9"));
    });
    let mut w = upgradable_in(c.await).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let at = holder(&w, &restore_point(&w).await);
    let other = alice_on(&w, (at + 1) % 3).await;
    assert_eq!(files(&w, &other).await["state"], "checked");
}

/// An undo whose files' bytes are lost between its check and its seed fills nothing and is not
/// noted as done, also where the app is on one node alone; it ends once the bytes are there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_does_not_end_while_its_files_bytes_do_not_read() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    resume_after(&w, Duration::from_secs(3600));
    let segments = recorded(&w, 0).expect("the file's record");
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let (me, app) = (Arc::clone(node(&w, 0)), w.app.clone());
    let bytes: Vec<_> = (segments.iter())
        .map(|h| me.engine.get_segment(h).unwrap().unwrap())
        .collect();
    undo_with_bytes_lost(&mut w, (0, &on), &segments).await;
    let restoring = || me.sys(|s| s.apps.records[&app].restore.is_some());
    assert!(restoring(), "noted as done");
    let refused = me.resume_restore_now(&app).await.unwrap_err();
    assert_eq!(refused.code, "RECOVERY_SEGMENTS_MISSING");
    let filled = me.hosted_even_empty(&app).unwrap();
    assert!(filled.read_local(|m, _| m.state.bundle.is_none()), "filled");
    let why = check(&w, &on).await.unwrap_err();
    assert!(why.contains("no longer on any node"), "{why}");

    let give_back = || {
        for (hash, bytes) in segments.iter().zip(&bytes) {
            me.engine.put_segment(hash, bytes).unwrap();
        }
    };
    give_back();
    check(&w, &on).await.unwrap();
    lose_bytes(&me, &segments);
    let _refused = me.resume_restore_now(&app).await.unwrap_err();
    assert_eq!(files(&w, &on).await["state"], "notChecked");
    give_back();
    me.resume_restore_now(&app).await.unwrap();
    assert!(!restoring());
    assert_eq!(egress::stream(&w, &on).await.unwrap(), egress::file_bytes());
}

/// The time a try to fill an undone app's group fetches bytes counts as its try: the next one
/// waits its turn after it, so an operator's restore of the app gets in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_next_try_waits_after_one_that_fetched_for_long() {
    let mut w = upgradable().await;
    let segments = recorded(&w, 0).expect("the file's record");
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let at = holder(&w, &restore_point(&w).await);
    resume_after(&w, Duration::from_secs(4));
    for i in (0..3).filter(|i| *i != at) {
        let url = &node(&w, i).config.public_url;
        calimero_node::testing::slow_segment_reads(url, Duration::from_millis(3500));
    }
    undo_with_bytes_lost(&mut w, (at, &on), &segments).await;
    let me = Arc::clone(node(&w, at));
    let free = || me.begin_move(&w.app).is_some();
    assert!(!free(), "the first try fetches");
    poll::until(poll::EVENTUALLY, "the first try ends", free).await;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(free(), "another try began at once");
    }
}

/// A file the restore point's node lost, and another node still serves, is fetched first.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_fetches_a_file_its_node_lost() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let point = restore_point(&w).await;
    let at = holder(&w, &point);
    let segments = recorded(&w, at).unwrap();
    for hash in &segments {
        node(&w, at).engine.delete_segment(hash).unwrap();
    }
    check(&w, &w.alice).await.unwrap();
    assert_eq!(holders(&w, &segments), 3);
}

/// Holds the snapshots of the app on every node, each giving up soon, or lets them go on.
fn hold_snapshots(w: &egress::World, hold: bool) {
    for i in 0..3 {
        let data = &node(w, i).config.data_dir;
        calimero_node::testing::restore_point_wait(data, Duration::from_secs(1));
    }
    hold_builds(w, hold);
}

/// Puts `bytes` into the app, on every replica, and answers the file's id.
async fn put(w: &egress::World, bytes: &[u8]) -> String {
    let none = json!({});
    let put = (w.alice).call_with_body(&w.app, "putBody", &none, None, bytes.to_vec());
    let put = put.await.unwrap();
    egress::applied_everywhere(&w.c, &w.app, put.index).await;
    put.result.as_str().unwrap().to_owned()
}

/// The app is as it was while its newest state cannot be kept, and is undone without it only
/// when asked for so.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_that_cannot_keep_the_newest_state_is_refused_unless_asked_for() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _file = put(&w, &[1; 50]).await;
    hold_snapshots(&w, true);
    let e = w
        .alice
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    let e = e.unwrap_err();
    assert_eq!(e.code(), Some("NEWEST_STATE_NOT_KEPT"), "{e}");
    let app = node(&w, 0).sys(|s| s.apps.records[&w.app].clone());
    assert!(app.restore.is_none() && app.restore_point.is_some_and(|p| p.undone_at.is_none()));
    let undone = w
        .alice
        .apps()
        .undo(&w.app, Some(true), None, Some(&mut w.alice_pk))
        .await;
    let undone = undone.map(wire).unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    assert_eq!(undone["kept"], json!([]), "{undone}");
}

/// An operator brings the state an undo took back from the node that kept it, which has no
/// other backup of it; where that stops half way, sent again without a name it takes the same state.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_newest_state_an_undo_took_back_can_be_restored() {
    kept_state_restored(upgradable().await).await;
}

/// ... also on nodes without a backup directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_newest_state_an_undo_took_back_can_be_restored_without_a_backup_directory() {
    let c = common::Cluster::start_with(3, |cfg| cfg.backup_dir = None);
    kept_state_restored(upgradable_in(c.await).await).await;
}

async fn kept_state_restored(mut w: egress::World) {
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let newest = vec![5; 70];
    let file = put(&w, &newest).await;
    let old = std::mem::replace(&mut w.file, file.clone());
    let segments = recorded(&w, 0).unwrap();
    w.file = old;
    let undone = w
        .alice
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    let undone = undone.map(wire).unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    let old = std::mem::replace(&mut w.file, file);
    assert!(egress::stream(&w, &w.alice).await.is_err(), "undone");
    poll::until(
        poll::EVENTUALLY,
        "only the kept state's node has the bytes",
        || {
            sweep(&w);
            holders(&w, &segments) == 1
        },
    )
    .await;

    let kept = &undone["kept"][0];
    assert_eq!(kept["app"], w.app.as_str(), "{undone}");
    let at = (0..3)
        .find(|i| kept["node"] == node(&w, *i).config.node_id)
        .unwrap();
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let path = format!("ops/apps/{}/restore", w.app);
    let body = json!({ "backup": kept["backup"] });
    let others = |blobs| {
        let others = (0..3).filter(|i| *i != at);
        others.for_each(|i| node(&w, i).set_peer_blobs(blobs));
    };
    resume_after(&w, Duration::from_secs(3600));
    others(PeerBlobs::Refuse);
    let stopped = egress::restore_undone(&ops, &path, body).await;
    let stopped = stopped.unwrap_err();
    assert!(stopped.is_unavailable(), "{stopped}");
    others(PeerBlobs::Accept);
    let _restored = common::ops_signed(&ops, &path, json!({})).await.unwrap();
    for i in 0..3 {
        let client = alice_on(&w, i).await;
        assert_eq!(
            egress::stream(&w, &client).await.unwrap(),
            newest,
            "node {i}"
        );
    }
    w.file = old;
    let got = egress::stream(&w, &w.alice).await.unwrap();
    assert_eq!(got, egress::file_bytes(), "the older file too");
}

/// A kept state goes after its week, and at once with its app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_kept_state_is_swept_after_its_week_or_with_its_app() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let undone = w
        .alice
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    let undone = undone.map(wire).unwrap();
    let kept = &undone["kept"][0];
    let at = (0..3)
        .find(|i| kept["node"] == node(&w, *i).config.node_id)
        .unwrap();
    let at = Arc::clone(node(&w, at));
    let dir = at
        .config
        .data_dir
        .join(calimero_node::node::KEPT_STATES_DIR);
    let state = dir.join(&w.app).join(kept["backup"].as_str().unwrap());
    let aged = async |by: Duration| {
        let file = std::fs::File::options().write(true).open(&state).unwrap();
        file.set_modified(std::time::SystemTime::now() - by)
            .unwrap();
        at.sweep_restore_points().await;
        state.exists()
    };
    let week = calimero_node::node::KEPT_STATE_FOR;
    assert!(
        aged(week - Duration::from_secs(60)).await,
        "within its week"
    );
    assert!(!aged(week).await, "after it");

    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(&state, b"kept").unwrap();
    assert!(aged(Duration::ZERO).await);
    let _gone = w.alice.apps().delete(&w.app).await.unwrap();
    poll::until(poll::EVENTUALLY, "the deletion reached the node", || {
        at.sys(|s| !s.apps.records.contains_key(&w.app))
    })
    .await;
    assert!(!aged(Duration::ZERO).await, "with its app");
}

/// A restore point an upgrade that did not run left is kept as a new one is when the next upgrade
/// takes it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_taken_again_is_not_swept_before_its_upgrade_is_recorded() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _file = put(&w, &[1; 50]).await;
    let refused = json!({ "version": "1.1.0", "migrate": "none" });
    let _e = upgrade_as(&mut w, &on, refused).await.unwrap_err();
    let at = Arc::clone(node(&w, 0));
    let data = at.config.data_dir.clone();
    let dir = data.join("restore-points").join(&w.app);
    let files = || -> Vec<_> {
        let all = std::fs::read_dir(&dir).unwrap();
        let mut all: Vec<_> = all.map(|f| f.unwrap().path()).collect();
        all.sort();
        all
    };
    let left = files();
    assert_eq!(left.len(), 2, "the file and its manifest: {left:?}");
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(2 * 3600);
    for path in &left {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(long_ago).unwrap();
    }
    calimero_node::testing::hold_upgrade_records(&data, true);
    let was = runs_code(&w);
    let hosted = at.hosted(&w.app).unwrap();
    let swept = async {
        poll::until(poll::EVENTUALLY, "the app switched", || {
            hosted.read_local(|m, _| m.state.bundle.clone()) != was
        })
        .await;
        let taken = files();
        at.sweep_restore_points().await;
        let kept = dir.exists().then(&files).unwrap_or_default();
        calimero_node::testing::hold_upgrade_records(&data, false);
        (taken, kept)
    };
    let (up, (taken, kept)) = tokio::join!(upgrade(&mut w, &on), swept);
    let _up = up.unwrap();
    assert_eq!(taken, left, "the same files");
    assert_eq!(kept, left);
    let view = w.alice.apps().undo_view(&w.app).await.map(wire).unwrap();
    assert_eq!(view["available"], true, "{view}");
}

/// An upgrade that could not be undone runs only when it is asked for so.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_without_a_restore_point_is_refused_unless_asked_for() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _file = put(&w, &[1; 50]).await;
    hold_snapshots(&w, true);
    let e = upgrade(&mut w, &on).await.unwrap_err();
    assert_eq!(e.code(), Some("RESTORE_POINT_NOT_TAKEN"), "{e}");
    let app = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(app["release"]["version"], "1.0.0", "{app}");
    assert!(app["lastUpgrade"].is_null(), "{app}");
    let anyway = json!({ "version": "1.1.0", "withoutRestorePoint": true });
    let _up = upgrade_as(&mut w, &on, anyway).await.unwrap();
    hold_snapshots(&w, false);
    let view = w.alice.apps().undo_view(&w.app).await.map(wire).unwrap();
    assert_eq!(view["reason"]["code"], "NO_RESTORE_POINT", "{view}");
}

/// Moves the app off a node of its organization, which so judges an upgrade itself but has no
/// replica to take the restore point; one without the organization relays the request.
async fn moved_off(w: &egress::World) -> usize {
    let replicas = node(w, 0).sys(|s| s.apps.records[&w.app].replicas.clone());
    let id = |i: usize| node(w, i).config.node_id;
    let leader = poll::found(poll::EVENTUALLY, "the app has a leader", || {
        w.c.app_leader(&w.app)
    })
    .await;
    let out = (0..4)
        .find(|i| *i != leader && replicas.contains(&id(*i)))
        .unwrap();
    let to: Vec<u64> = (0..4).filter(|i| *i != out).map(id).collect();
    let ops = w.c.client(leader);
    ops.use_api_key("ops-secret").await;
    let path = format!("ops/apps/{}/replicas", w.app);
    let _moved = common::ops_signed(&ops, &path, json!({ "replicas": to }))
        .await
        .unwrap();
    poll::until(poll::EVENTUALLY, "the others alone hold a copy", || {
        (0..4).all(|i| node(w, i).hosted(&w.app).is_some() == (i != out))
    })
    .await;
    assert!(node(w, out).tenant_status(&w.org).is_some());
    out
}

/// A replica that has no snapshot yet may answer index 0: no restore point.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_from_before_all_the_app_wrote_is_refused() {
    let mut w = upgradable_in(common::Cluster::start(4).await).await;
    let out = moved_off(&w).await;
    for i in 0..4 {
        calimero_node::testing::answer_starting_restore_points(&node(&w, i).config.data_dir);
    }
    let on = alice_on(&w, out).await;
    let e = upgrade(&mut w, &on).await.unwrap_err();
    assert_eq!(e.code(), Some("RESTORE_POINT_NOT_TAKEN"), "{e}");
}

/// The code the app's own group runs on node 0, whatever the directory names.
fn runs_code(w: &egress::World) -> Option<String> {
    code_on(w, 0)
}

fn code_on(w: &egress::World, i: usize) -> Option<String> {
    let hosted = node(w, i).hosted(&w.app)?;
    hosted.read_local(|m, _| m.state.bundle.clone())
}

/// The code the app runs on node 0 once that is no longer `was`.
async fn code_after(w: &egress::World, was: &Option<String>) -> String {
    poll::found(poll::EVENTUALLY, "the app switched", || {
        runs_code(w).filter(|now| Some(now) != was.as_ref())
    })
    .await
}

/// Undoes the upgrade: the code `was` and the file with `bytes`, deleted since, are back.
async fn undone(w: &mut egress::World, was: Option<String>, bytes: &[u8]) {
    let undone = w
        .alice
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    assert_eq!(undone.map(wire).unwrap()["restored"], true);
    poll::until(poll::EVENTUALLY, "the app runs its old code", || {
        runs_code(w) == was
    })
    .await;
    assert_eq!(egress::stream(w, &w.alice).await.unwrap(), bytes);
}

/// Upgrades the app, whose answer is lost, and deletes the file it had: the code before.
async fn upgraded_unanswered(w: &mut egress::World, on: &Client, bytes: &[u8]) -> Option<String> {
    w.file = put(w, bytes).await;
    let was = runs_code(w);
    node(w, 0).lose_next_upgrade_answer();
    let _lost = upgrade(w, on).await.unwrap_err();
    let _point = restore_point(w).await;
    let _now = code_after(w, &was).await;
    let id = json!({ "id": w.file });
    let apps = w.alice.apps();
    let deleted = apps.call(&w.app, "forgetFile", Some(id), None, None, None);
    let _deleted = deleted.await.unwrap();
    was
}

/// An upgrade sent again because its answer was lost changes nothing: it can still be undone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_sent_again_keeps_its_undo() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let bytes = [5; 70];
    let was = upgraded_unanswered(&mut w, &on, &bytes).await;
    let again = upgrade(&mut w, &on).await.unwrap();
    assert_eq!(again["status"], "ok", "{again}");
    assert!(again["index"].as_u64().is_some_and(|i| i > 0), "{again}");
    undone(&mut w, was, &bytes).await;
}

/// An upgrade to the release the record still names is refused where the app's group runs a later
/// one already, whose record is not written yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_to_the_recorded_release_is_refused_while_the_app_runs_another() {
    let mut w = upgradable().await;
    release(&w, "1.2.0").await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let was = runs_code(&w);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let recorded = Some(code_after(&w, &was).await);

    let data = node(&w, 0).config.data_dir.clone();
    calimero_node::testing::hold_upgrade_records(&data, true);
    let hosted = node(&w, 0).hosted(&w.app).unwrap();
    let code = || hosted.read_local(|m, _| m.state.bundle.clone());
    let apps = on.apps();
    let later = typed(json!({ "version": "1.2.0" }));
    let later = apps.upgrade(&w.app, later, Some(&mut w.alice_pk));
    let back = async {
        poll::until(poll::EVENTUALLY, "the app switched", || code() != recorded).await;
        let body = typed(json!({ "version": "1.1.0" }));
        let back = dave.apps().upgrade(&w.app, body, Some(&mut dave_pk)).await;
        calimero_node::testing::hold_upgrade_records(&data, false);
        back.map(wire)
    };
    let (later, back) = tokio::join!(later, back);
    let refused = back.unwrap_err();
    assert_eq!(refused.code(), Some("UPGRADE_FAILED"), "{refused}");
    let details = refused.details().unwrap();
    assert_eq!(details["error"]["code"], "BundleMoved", "{refused}");
    let _up = later.unwrap();
    let app = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(app["release"]["version"], "1.2.0", "{app}");
}

/// An upgrade recorded while the same one waited for its restore point leaves the app's group as it
/// is where that runs other code than the record names: a switch now would have no restore point.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_recorded_meanwhile_does_not_switch_the_app_without_a_restore_point() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _file = put(&w, &[1; 50]).await;
    let was = runs_code(&w);
    hold_builds(&w, true);
    let (at, app) = (Arc::clone(node(&w, 0)), w.app.clone());
    let waits = waits_for_snapshot(&w);
    let data =
        w.c.nodes
            .iter()
            .flatten()
            .map(|r| r.node.config.data_dir.clone());
    let data: Vec<_> = data.collect();
    let group = at.sys(|s| s.apps.records[&app].group);
    let same = common::upgrade_only_recorded(&at, &app, "1.1.0", &mut w.alice_pk);
    let recorded = async {
        waits.await;
        let _ok = at.sys_write(&same).await.unwrap();
        for dir in &data {
            calimero_log::testing::release_build(dir, group);
        }
    };
    let (up, ()) = tokio::join!(upgrade(&mut w, &on), recorded);
    let refused = up.unwrap_err();
    let details = refused.details().unwrap();
    assert_eq!(details["error"]["code"], "BundleMoved", "{refused}");
    assert_eq!(runs_code(&w), was);
}

/// Starts a run of the organization to `version` on node 0: the run once it finished.
async fn run_to_its_end(
    w: &mut egress::World,
    on: &Client,
    version: &str,
) -> calimero_node::types::UpgradeRun {
    let body = typed(json!({ "package": egress::PACKAGE, "version": version }));
    let run = on.orgs().upgrade(&w.org, body, Some(&mut w.alice_pk)).await;
    let run = egress::s(&run.map(wire).unwrap()["runId"]);
    poll::found(Duration::from_secs(60), "the run finished", || {
        let org = node(w, 0).org_of(&w.org)?;
        org.upgrade_runs.get(&run).filter(|r| r.finished).cloned()
    })
    .await
}

/// ... nor does a run that comes to the app after it: the app is done in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_over_an_upgraded_app_keeps_its_undo() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let bytes = [6; 70];
    let was = upgraded_unanswered(&mut w, &on, &bytes).await;
    let run = run_to_its_end(&mut w, &on, "1.1.0").await;
    assert_eq!(run.done, std::slice::from_ref(&w.app), "{run:?}");
    undone(&mut w, was, &bytes).await;
}

/// A run says of an app that another upgrade was at it, and the app's own record says nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_names_an_app_another_upgrade_is_at() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _file = put(&w, &[1; 50]).await;
    hold_builds(&w, true);
    let waits = waits_for_snapshot(&w);
    tokio::select! {
        up = upgrade(&mut w, &on) => panic!("it did not wait: {up:?}"),
        () = waits => {}
    }
    let run = run_to_its_end(&mut w, &on, "1.1.0").await;
    let why = run.failed.get(&w.app).map(|e| e["code"].clone());
    assert_eq!(why, Some(json!("UPGRADE_IN_PROGRESS")), "{run:?}");
    let app = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert!(app["lastUpgrade"].is_null(), "{app}");
    hold_builds(&w, false);
    let _point = restore_point(&w).await;
}

/// ... and of one that got no restore point, once it stops going back to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_names_an_app_that_got_no_restore_point() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _file = put(&w, &[1; 50]).await;
    node(&w, 0).retry_runs_for(Duration::ZERO);
    hold_snapshots(&w, true);
    let run = run_to_its_end(&mut w, &on, "1.1.0").await;
    let why = run.failed.get(&w.app).map(|e| e["code"].clone());
    assert_eq!(why, Some(json!("RESTORE_POINT_NOT_TAKEN")), "{run:?}");
    let app = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert!(app["lastUpgrade"].is_null(), "{app}");
    hold_snapshots(&w, false);
}

/// Holds every build of a snapshot of the app, or lets them go on.
fn hold_builds(w: &egress::World, hold: bool) {
    let group = node(w, 0).sys(|s| s.apps.records[&w.app].group);
    for i in 0..3 {
        let data = &node(w, i).config.data_dir;
        if hold {
            calimero_log::testing::hold_build(data, group, BuildPoint::Read);
        } else {
            calimero_log::testing::release_build(data, group);
        }
    }
}

/// Once node 0 waits for the snapshot of the app a restore point is copied from.
fn waits_for_snapshot(w: &egress::World) -> impl std::future::Future<Output = ()> {
    let at = Arc::clone(node(w, 0));
    let group = at.sys(|s| s.apps.records[&w.app].group);
    async move {
        poll::until(poll::EVENTUALLY, "a snapshot build waits", || {
            calimero_log::testing::build_waiting(&at.config.data_dir, group)
        })
        .await;
    }
}

/// An upgrade whose caller went away while it waited for the restore point ends as any other,
/// and no second one runs beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_ends_whole_though_its_caller_went_away() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _file = put(&w, &[1; 50]).await;
    hold_builds(&w, true);
    let waits = waits_for_snapshot(&w);
    tokio::select! {
        up = upgrade(&mut w, &on) => panic!("it did not wait: {up:?}"),
        () = waits => {}
    }
    tokio::time::sleep(Duration::from_millis(500)).await; // the node sees the caller go
    let second = upgrade(&mut w, &on).await.unwrap_err();
    assert_eq!(second.code(), Some("UPGRADE_IN_PROGRESS"), "{second}");
    hold_builds(&w, false);
    let _point = restore_point(&w).await;
    let app = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(app["release"]["version"], "1.1.0", "{app}");
}

/// The same upgrade through two nodes at once: the one that finds the app switched already leaves
/// the record, and with it the undo, to the one that switched it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_upgrades_through_two_nodes_at_once_keep_the_restore_point() {
    upgrades_through_two_nodes(false).await;
}

/// ... also where that record comes while the other one still takes its own restore point.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_recorded_while_another_takes_its_restore_point_keeps_its_own() {
    upgrades_through_two_nodes(true).await;
}

async fn upgrades_through_two_nodes(recorded_early: bool) {
    let mut w = upgradable().await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let _file = put(&w, &[1; 50]).await;
    let hold = |i: usize, on: bool| {
        let at = &w.c.nodes[i].as_ref().unwrap().node;
        calimero_node::testing::hold_upgrade_records(&at.config.data_dir, on);
    };
    hold(0, true);
    hold(1, true);
    let hosted = node(&w, 0).hosted(&w.app).unwrap();
    let code = || hosted.read_local(|m, _| m.state.bundle.clone());
    let at = Arc::clone(node(&w, 0));
    let recorded = || at.sys(|s| s.apps.records[&w.app].bundle.clone());
    let other = node(&w, 1).config.data_dir.clone();
    let points = other.join("restore-points").join(&w.app);
    let group = at.sys(|s| s.apps.records[&w.app].group);
    let before = code();
    let body = || typed(json!({ "version": "1.1.0" }));
    let on = alice_on(&w, 0).await;
    let first = on.apps();
    let first = first.upgrade(&w.app, body(), Some(&mut w.alice_pk));
    let second = async {
        poll::until(poll::EVENTUALLY, "the app switched", || code() != before).await;
        if recorded_early {
            calimero_log::testing::hold_build(&other, group, BuildPoint::Read);
        }
        let apps = dave.apps();
        let second = apps.upgrade(&w.app, body(), Some(&mut dave_pk));
        let records = async {
            // Its own restore point is the last it does before it finds the app switched.
            poll::until(poll::EVENTUALLY, "the second one's restore point", || {
                if recorded_early {
                    calimero_log::testing::build_waiting(&other, group)
                } else {
                    std::fs::read_dir(&points).is_ok_and(|d| d.count() > 0)
                }
            })
            .await;
            assert_eq!(Some(recorded()), before, "no record yet");
            // A record may take as long as a system write does.
            tokio::time::sleep(Duration::from_secs(8)).await;
            hold(0, false);
            poll::until(poll::EVENTUALLY, "the first one's record", || {
                Some(recorded()) != before
            })
            .await;
            calimero_log::testing::release_build(&other, group);
            hold(1, false);
        };
        tokio::join!(second, records).0
    };
    let (first, second) = tokio::join!(first, second);
    let _up = first.unwrap();
    let _up = second.unwrap();
    let view = w.alice.apps().undo_view(&w.app).await.map(wire).unwrap();
    assert_eq!(view["available"], true, "{view}");
}

/// Who may upgrade is judged again once the restore point is taken, on the organization's own group
/// and not on root's mirror of it: nothing ran on the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_by_one_who_may_no_longer_does_not_run() {
    let mut w = upgradable().await;
    let (dave, mut dave_pk) = second_admin(&mut w, 0).await;
    let dave_id = egress::s(&dave.auth().me().await.map(wire).unwrap()["accountId"]);
    let _file = put(&w, &[1; 50]).await;
    let ran = |w: &egress::World| {
        let hosted = node(w, 0).hosted(&w.app).unwrap();
        hosted.read_local(|m, _| m.state.bundle.clone())
    };
    let before = ran(&w);
    hold_builds(&w, true);
    let waits = waits_for_snapshot(&w);
    let app = w.app.clone();
    let upgrading = tokio::spawn(async move {
        let body = typed(json!({ "version": "1.1.0" }));
        let up = dave.apps().upgrade(&app, body, Some(&mut dave_pk)).await;
        up.map(wire).map_err(|e| e.to_string())
    });
    waits.await;
    let hold_mirrors = |hold: bool| {
        for url in &w.c.urls {
            calimero_node::testing::hold_mirror(url, hold);
        }
    };
    hold_mirrors(true);
    let orgs = w.alice.orgs();
    let _gone = orgs
        .remove_member(&w.org, &dave_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    hold_builds(&w, false);
    let refused = upgrading.await.unwrap();
    let mirrored = node(&w, 0).sys(|s| s.may_upgrade(&s.apps.records[&w.app], &dave_id));
    assert!(mirrored, "root still has Dave in it");
    hold_mirrors(false);
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(ran(&w), before, "the app's group switched its code");
}

/// A leader that cannot be told for a moment does not cost the upgrade its restore point.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_is_taken_though_no_leader_answers_at_first() {
    let mut w = upgradable().await;
    let _file = put(&w, &[1; 50]).await;
    let leader = poll::found(poll::EVENTUALLY, "the app has a leader", || {
        w.c.app_leader(&w.app)
    })
    .await;
    let (at, other) = ((leader + 1) % 3, (leader + 2) % 3);
    let on = alice_on(&w, at).await;
    let (url, wrong) = (w.c.urls[at].clone(), w.c.urls[other].clone());
    calimero_node::testing::mislead_read_rounds(&url, Some((&wrong, Duration::ZERO)));
    let clear = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        calimero_node::testing::mislead_read_rounds(&url, None);
    });
    let up = upgrade(&mut w, &on).await;
    clear.await.unwrap();
    let _up = up.unwrap();
    let point = restore_point(&w).await;
    assert_eq!(point.node, node(&w, at).config.node_id, "{point:?}");
}

/// A node that hosts none of the app's replicas has one of them take the restore point.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_through_a_node_without_a_replica_can_be_undone() {
    let mut w = upgradable_in(common::Cluster::start(4).await).await;
    let out = moved_off(&w).await;
    let replicas = node(&w, 0).sys(|s| s.apps.records[&w.app].replicas.clone());
    let on = alice_on(&w, out).await;
    let newest = vec![4; 60];
    let file = put(&w, &newest).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let point = restore_point(&w).await;
    assert!(replicas.contains(&point.node), "{point:?}");
    let undone = w
        .alice
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    assert_eq!(undone.map(wire).unwrap()["restored"], true);
    w.file = file;
    assert_eq!(egress::stream(&w, &w.alice).await.unwrap(), newest);
}

/// The node that takes a restore point fetches the bytes it lacks while others serve them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_points_node_fetches_the_bytes_it_lacks_at_once() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let segments = recorded(&w, 0).unwrap();
    for hash in &segments {
        node(&w, 0).engine.delete_segment(hash).unwrap();
    }
    let _up = upgrade(&mut w, &on).await.unwrap();
    let point = restore_point(&w).await;
    assert_eq!(point.node, node(&w, 0).config.node_id);
    poll::until(poll::EVENTUALLY, "the bytes are on every node", || {
        holders(&w, &segments) == 3
    })
    .await;
}

/// A node that does not answer holds an undo's check up once, and is not taken for one that
/// lacks the bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undos_check_goes_past_a_node_that_does_not_answer() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let point = restore_point(&w).await;
    let segments = recorded(&w, 0).unwrap();
    let id = |i: usize| node(&w, i).config.node_id;
    let holder = (0..3).find(|i| id(*i) == point.node).unwrap();
    for hash in &segments {
        node(&w, holder).engine.delete_segment(hash).unwrap();
    }
    let replicas = node(&w, 0).sys(|s| s.apps.records[&w.app].replicas.clone());
    let mut others = replicas.iter().filter(|r| **r != point.node);
    let mut next = || {
        let of = others.next().unwrap();
        w.c.urls[(0..3).find(|i| id(*i) == *of).unwrap()].clone()
    };
    let (first, second) = (next(), next());
    for url in [&first, &second] {
        calimero_node::testing::slow_segment_reads(url, Duration::from_secs(60));
    }
    let why = check(&w, &w.alice).await.unwrap_err();
    assert!(why.contains("2 node(s) gave no usable answer"), "{why}");
    assert_eq!(files(&w, &w.alice).await["state"], "notChecked");
    calimero_node::testing::slow_segment_reads(&second, Duration::ZERO);
    check(&w, &w.alice).await.unwrap();
    assert_eq!(holders(&w, &segments), 3);
}

/// Cuts a move of the app short as the one node it was not on joins its group, whose copy is empty
/// and which no leader reached: that node.
async fn cut_short_as_a_node_joins(w: &egress::World) -> usize {
    let replicas = node(w, 0).sys(|s| s.apps.records[&w.app].replicas.clone());
    let id = |i: usize| node(w, i).config.node_id;
    let joins = (0..4).find(|i| !replicas.contains(&id(*i))).unwrap();
    let leader = poll::found(poll::EVENTUALLY, "the app has a leader", || {
        w.c.app_leader(&w.app)
    })
    .await;
    let to: Vec<u64> = (0..4).map(id).filter(|n| *n != replicas[0]).collect();
    node(w, leader).stop_move_at(Some("joining"), true);
    let ops = w.c.client(leader);
    ops.use_api_key("ops-secret").await;
    let path = format!("ops/apps/{}/replicas", w.app);
    let cut = common::ops_signed(&ops, &path, json!({ "replicas": to })).await;
    assert!(cut.is_err(), "{cut:?}");
    node(w, leader).stop_move_at(None, false);
    poll::until(poll::EVENTUALLY, "the node hosts the app's group", || {
        node(w, joins).hosted_even_empty(&w.app).is_some()
    })
    .await;
    let group = node(w, joins).hosted_even_empty(&w.app).unwrap();
    assert_eq!((group.applied(), group.status().leader), (0, None));
    joins
}

/// A node that still joins the app's group has the others copy the newest state, and the undo
/// takes the place of the move.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_through_a_node_that_still_joins_the_app_ends() {
    let mut w = upgradable_in(common::Cluster::start(4).await).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _newest = put(&w, &[8; 50]).await;
    let joins = cut_short_as_a_node_joins(&w).await;
    let through = alice_on(&w, joins).await;
    let undone = (through.apps()).undo(&w.app, None, None, Some(&mut w.alice_pk));
    let undone = undone.await.map(wire).unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    assert_ne!(undone["kept"][0]["node"], node(&w, joins).config.node_id);
    let app = node(&w, joins).sys(|s| s.apps.records[&w.app].clone());
    assert_eq!((app.moving, app.restore), (None, None));
    let got = egress::stream(&w, &through).await.unwrap();
    assert_eq!(got, egress::file_bytes());
}

/// The group the directory says the app is in, on node `i`.
fn group_of(w: &egress::World, i: usize) -> u64 {
    node(w, i).sys(|s| s.apps.records[&w.app].group)
}

fn data_dir(w: &egress::World, i: usize) -> std::path::PathBuf {
    node(w, i).config.data_dir.clone()
}

/// Has every running node leave a stopped restore alone for `after`.
fn resume_after(w: &egress::World, after: Duration) {
    for running in w.c.nodes.iter().flatten() {
        calimero_node::testing::restore_resume_after(&running.node.config.data_dir, after);
    }
}

/// Alice's undo through `on`, which `meanwhile` runs beside once it waits before `step` on node
/// `i`; it goes on after that. The undo's answer, with the group node `i` then says the app is in.
async fn undo_held<T>(
    w: &mut egress::World,
    (i, on): (usize, &Client),
    step: UndoStep,
    meanwhile: impl std::future::Future<Output = T>,
) -> (Result<Value, calimero_client::Error>, u64, T) {
    let (at, app) = (Arc::clone(node(w, i)), w.app.clone());
    let data = &at.config.data_dir;
    hold_undos(data, Some(step));
    let undo = async {
        let undone = on
            .apps()
            .undo(&app, None, None, Some(&mut w.alice_pk))
            .await;
        let group = at.sys(|s| s.apps.records[&app].group);
        (undone.map(wire), group)
    };
    let beside = async {
        poll::until(poll::EVENTUALLY, "the undo waits", || undo_waits(data)).await;
        let out = meanwhile.await;
        hold_undos(data, None);
        out
    };
    let ((undone, group), out) = tokio::join!(undo, beside);
    (undone, group, out)
}

/// The system group's leader.
async fn system_leader(w: &egress::World) -> usize {
    poll::found(poll::EVENTUALLY, "the system group has a leader", || {
        (0..w.c.nodes.len()).find(|i| node(w, *i).system.status().is_leader)
    })
    .await
}

/// A restore point of another group of the app than the directory names is none for an upgrade.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_is_of_the_apps_present_group() {
    let mut w = upgradable_in(common::Cluster::start(4).await).await;
    let out = moved_off(&w).await;
    for i in 0..4 {
        calimero_node::testing::answer_other_groups_restore_points(&data_dir(&w, i));
    }
    let on = alice_on(&w, out).await;
    let e = upgrade(&mut w, &on).await.unwrap_err();
    assert_eq!(e.code(), Some("RESTORE_POINT_NOT_TAKEN"), "{e}");
    assert!(e.to_string().contains("another group"), "{e}");
}

/// ... and where only the first replica to answer names another group, the next one's is taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_of_another_group_does_not_hide_the_next_replicas() {
    let mut w = upgradable_in(common::Cluster::start(4).await).await;
    let out = moved_off(&w).await;
    let _file = put(&w, &[1; 50]).await;
    let group = group_of(&w, out);
    let mut replicas = (0..4).filter(|i| *i != out);
    let first = replicas.next().unwrap();
    calimero_node::testing::answer_other_groups_restore_points(&data_dir(&w, first));
    let others: Vec<_> = replicas.map(|i| data_dir(&w, i)).collect();
    for data in &others {
        calimero_log::testing::hold_build(data, group, BuildPoint::Read);
    }
    let on = alice_on(&w, out).await;
    let release = async {
        let waits = |data: &std::path::PathBuf| calimero_log::testing::build_waiting(data, group);
        poll::until(poll::EVENTUALLY, "the others are asked", || {
            others.iter().any(waits)
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await; // the first one answered by then
        for data in &others {
            calimero_log::testing::release_build(data, group);
        }
    };
    let (up, ()) = tokio::join!(upgrade(&mut w, &on), release);
    let _up = up.unwrap();
    let point = restore_point(&w).await;
    assert_ne!(point.node, node(&w, first).config.node_id, "{point:?}");
    assert_eq!(point.group, group, "{point:?}");
}

/// An upgrade whose record comes after an undo gave the app another group is refused: the
/// directory names the release the app's group runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_recorded_after_an_undo_is_refused() {
    let mut w = upgradable().await;
    release(&w, "1.2.0").await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let was = runs_code(&w);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let first = Some(code_after(&w, &was).await);

    let data = data_dir(&w, 0);
    calimero_node::testing::hold_upgrade_records(&data, true);
    let hosted = node(&w, 0).hosted(&w.app).unwrap();
    let app = w.app.clone();
    let undo = async {
        poll::until(poll::EVENTUALLY, "the app switched", || {
            hosted.read_local(|m, _| m.state.bundle.clone()) != first
        })
        .await;
        let undone = dave.apps().undo(&app, None, None, Some(&mut dave_pk)).await;
        calimero_node::testing::hold_upgrade_records(&data, false);
        undone.map(wire)
    };
    let later = json!({ "version": "1.2.0" });
    let (late, undone) = tokio::join!(upgrade_as(&mut w, &on, later), undo);
    let undone = undone.unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    let e = late.unwrap_err();
    assert!(e.to_string().contains("to a new group"), "{e}");
    let app = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(app["release"]["version"], "1.0.0", "{app}");
    poll::until(poll::EVENTUALLY, "the app runs its old code", || {
        runs_code(&w) == was
    })
    .await;
}

/// An undo is done where it was asked for once that node has the app in its new group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_is_not_done_on_a_node_behind_on_the_system_log() {
    let mut w = upgradable().await;
    let leader = system_leader(&w).await;
    let (at, other) = ((leader + 1) % 3, (leader + 2) % 3);
    let through = alice_on(&w, other).await;
    let _up = upgrade(&mut w, &through).await.unwrap();
    let point = restore_point(&w).await;
    assert_eq!(point.node, node(&w, other).config.node_id, "{point:?}");
    let on = alice_on(&w, at).await;
    common::another_leads_org(&w.c.nodes, at, &w.org).await;
    let data = data_dir(&w, at);
    let (seed, app) = (Arc::clone(node(&w, other)), w.app.clone());
    let release = async {
        let before = seed.sys(|s| s.apps.records[&app].group);
        calimero_log::testing::hold_apply(&data, SYSTEM_GROUP);
        let data = data.clone();
        let _released = tokio::spawn(async move {
            let filled = || {
                let group = seed.sys(|s| s.apps.records[&app].group);
                let has_state = |g: Arc<calimero_log::Group<calimero_node::app::AppMachine>>| {
                    g.read_local(|m, _| m.state.bundle.is_some())
                };
                group != before && seed.hosted(&app).is_some_and(has_state)
            };
            poll::until(poll::EVENTUALLY, "the seed has the state", filled).await;
            tokio::time::sleep(seed.config.read_wait * 2).await; // the undo read this node by then
            calimero_log::testing::release_apply(&data, SYSTEM_GROUP);
        });
    };
    let (undone, group, ()) = undo_held(&mut w, (at, &on), UndoStep::Write, release).await;
    let undone = undone.unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    assert_eq!(undone["groups"][&w.app], group, "{undone}");
}

/// An undo whose seed does not know of it yet is taken up there once it does, and is done then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_is_done_though_its_seed_is_behind_on_the_system_log() {
    let mut w = upgradable().await;
    resume_after(&w, Duration::from_secs(1));
    let leader = system_leader(&w).await;
    let (at, other) = ((leader + 1) % 3, (leader + 2) % 3);
    let bytes = [5; 70];
    w.file = put(&w, &bytes).await;
    let was = runs_code(&w);
    let through = alice_on(&w, other).await;
    let _up = upgrade(&mut w, &through).await.unwrap();
    let point = restore_point(&w).await;
    assert_eq!(point.node, node(&w, other).config.node_id, "{point:?}");
    let on = alice_on(&w, at).await;
    common::another_leads_org(&w.c.nodes, other, &w.org).await;
    let (asks, seed) = (Arc::clone(node(&w, at)), data_dir(&w, other));
    let (app, before) = (w.app.clone(), group_of(&w, at));
    let behind = async {
        calimero_log::testing::hold_apply(&seed, SYSTEM_GROUP);
        let _released = tokio::spawn(async move {
            poll::until(poll::EVENTUALLY, "the undo is logged", || {
                asks.sys(|s| s.apps.records[&app].group) != before
            })
            .await;
            tokio::time::sleep(asks.config.read_wait * 3).await; // the seed refused it by then
            calimero_log::testing::release_apply(&seed, SYSTEM_GROUP);
        });
    };
    let (undone, _, ()) = undo_held(&mut w, (at, &on), UndoStep::Write, behind).await;
    let undone = undone.unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    brought_back(&w, at, &was, &bytes).await;
}

/// The files of the states kept of `app` before an undo, on the nodes of `dirs`.
fn kept_states(dirs: &[std::path::PathBuf], app: &str) -> Vec<std::path::PathBuf> {
    let of = |dir: &std::path::PathBuf| dir.join(calimero_node::node::KEPT_STATES_DIR).join(app);
    let files = dirs
        .iter()
        .filter_map(|dir| std::fs::read_dir(of(dir)).ok());
    let mut files: Vec<_> = files.flatten().map(|f| f.unwrap().path()).collect();
    files.sort();
    files
}

/// An undo overtaken by another before it copied the app's state is told so, though root's mirror
/// does not show the other one yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_overtaken_by_one_root_does_not_show_is_told_so() {
    let mut w = upgradable().await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let (app, org, before) = (w.app.clone(), w.org.clone(), group_of(&w, 0));
    let at = Arc::clone(node(&w, 0));
    let first = async {
        hold_mirror(&org, true);
        // Answered once root names the group it made, which the end of this test lets it.
        let undo = tokio::spawn({
            let app = app.clone();
            async move { dave.apps().undo(&app, None, None, Some(&mut dave_pk)).await }
        });
        poll::until(poll::EVENTUALLY, "the first undo is logged", || {
            at.sys_org(&org, |s| s.apps.records[&app].group) != before
        })
        .await;
        undo.abort_handle()
    };
    let (second, group, first) = undo_held(&mut w, (0, &on), UndoStep::Keep, first).await;
    hold_mirror(&org, false);
    first.abort();
    assert_eq!(group, before, "root's mirror is held");
    let e = second.unwrap_err();
    assert!(e.is_unavailable(), "{e}");
    assert!(e.to_string().contains("to a new group"), "{e}");
}

/// Of two undos at once the later one keeps nothing of the group the first one made.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_overtaken_by_another_keeps_no_state() {
    let mut w = upgradable().await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let app = w.app.clone();
    let dirs: Vec<_> = (0..3).map(|i| data_dir(&w, i)).collect();
    let kept = || kept_states(&dirs, &app);
    let first = async {
        let undone = dave.apps().undo(&app, None, None, Some(&mut dave_pk)).await;
        (undone.map(wire).unwrap(), kept())
    };
    let (second, group, (first, kept_by_first)) =
        undo_held(&mut w, (0, &on), UndoStep::Keep, first).await;
    assert_eq!(first["restored"], true, "{first}");
    let e = second.unwrap_err();
    assert!(e.is_unavailable(), "{e}");
    assert!(e.to_string().contains("to a new group"), "{e}");
    assert_eq!(first["groups"][&w.app], group, "{first}");
    assert!(!kept_by_first.is_empty(), "the first one kept a state");
    assert_eq!(kept(), kept_by_first);
}

/// A replica that takes another one for the leader learns from the others what the app wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_is_taken_through_a_replica_that_remembers_an_old_leader() {
    restore_point_past_an_old_leader(Duration::ZERO).await;
}

/// ... also where the one it remembers does not answer at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_is_taken_though_the_remembered_leader_is_silent() {
    restore_point_past_an_old_leader(Duration::from_secs(60)).await;
}

/// Upgrades through a replica whose first question for the leader goes to another replica, and
/// takes `silent` before that.
async fn restore_point_past_an_old_leader(silent: Duration) {
    let mut w = upgradable().await;
    let _file = put(&w, &[1; 50]).await;
    let leader = poll::found(poll::EVENTUALLY, "the app has a leader", || {
        w.c.app_leader(&w.app)
    })
    .await;
    let (at, other) = ((leader + 1) % 3, (leader + 2) % 3);
    let on = alice_on(&w, at).await;
    let (url, wrong) = (w.c.urls[at].clone(), w.c.urls[other].clone());
    calimero_node::testing::mislead_read_rounds(&url, Some((&wrong, silent)));
    let up = upgrade(&mut w, &on).await;
    calimero_node::testing::mislead_read_rounds(&url, None);
    let _up = up.unwrap();
    let point = restore_point(&w).await;
    assert_eq!(point.node, node(&w, at).config.node_id, "{point:?}");
}

/// Who may undo is judged again when the undo is written, on the organization's own group and not
/// on root's mirror of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_by_one_who_may_no_longer_is_refused() {
    let mut w = upgradable().await;
    let (dave, mut dave_pk) = second_admin(&mut w, 0).await;
    let dave_id = egress::s(&dave.auth().me().await.map(wire).unwrap()["accountId"]);
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let group = group_of(&w, 0);
    let at = Arc::clone(node(&w, 0));
    let data = data_dir(&w, 0);
    let hold_mirrors = |hold: bool| {
        for url in &w.c.urls {
            calimero_node::testing::hold_mirror(url, hold);
        }
    };
    hold_undos(&data, Some(UndoStep::Write));
    let removal = async {
        poll::until(poll::EVENTUALLY, "the undo waits", || undo_waits(&data)).await;
        hold_mirrors(true);
        let orgs = w.alice.orgs();
        let gone = orgs.remove_member(&w.org, &dave_id, Some(&mut w.alice_pk));
        let _gone = gone.await.unwrap();
        let mirrored = at.sys(|s| s.may_upgrade(&s.apps.records[&w.app], &dave_id));
        assert!(mirrored, "root still has Dave in it");
        hold_undos(&data, None);
    };
    let apps = dave.apps();
    let undo = apps.undo(&w.app, None, None, Some(&mut dave_pk));
    let (undone, ()) = tokio::join!(undo, removal);
    hold_mirrors(false);
    let e = undone.unwrap_err().to_string();
    assert!(
        e.contains(calimero_node::system::NOT_AN_UPGRADE_APPROVER),
        "{e}"
    );
    let app = node(&w, 0).sys(|s| s.apps.records[&w.app].clone());
    assert!(app.restore.is_none() && app.group == group, "{app:?}");
}

/// The organization's group holds an upgrade before root's mirror of it does: a second node offers
/// its undo and does it meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_root_does_not_show_yet_is_undone_on_another_node() {
    let mut w = upgradable().await;
    let was = runs_code(&w);
    let (first, second) = (alice_on(&w, 0).await, alice_on(&w, 1).await);
    let org = w.org.clone();
    hold_mirror(&org, true);
    let _up = upgrade(&mut w, &first).await.unwrap();
    let root = node(&w, 1).sys(|s| s.apps.records[&w.app].restore_point.clone());
    assert_eq!(root, None, "root's mirror is held");
    let view = second.apps().undo_view(&w.app).await.map(wire).unwrap();
    assert_eq!(view["available"], true, "{view}");
    // The undone app is hosted once root names its new group.
    let mirrored = async { hold_mirror(&org, false) };
    let (undone, _group, ()) = undo_held(&mut w, (1, &second), UndoStep::Write, mirrored).await;
    assert_eq!(undone.unwrap()["restored"], true);
    poll::until(poll::EVENTUALLY, "the app runs its old code", || {
        runs_code(&w) == was
    })
    .await;
}

/// The undo of an app that moved is that of the last upgrade its new organization holds, never of
/// the one before that root's mirror still names.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_is_offered_for_the_last_upgrade_of_the_organization_the_app_moved_to() {
    let mut w = upgradable().await;
    release(&w, "1.2.0").await;
    let (first, second) = (alice_on(&w, 0).await, alice_on(&w, 1).await);
    let _up = upgrade(&mut w, &first).await.unwrap();
    let acme = acme(&w).await;
    let moved = first
        .apps()
        .app_move(&w.app, &acme, None, Some(&mut w.alice_pk));
    let _moved = moved.await.unwrap();
    let versions = |view: &Value| {
        let part = &view["apps"][0];
        (
            part["from"]["version"].clone(),
            part["to"]["version"].clone(),
        )
    };
    let view = second.apps().undo_view(&w.app).await.map(wire).unwrap();
    assert_eq!(versions(&view), (json!("1.1.0"), json!("1.0.0")), "{view}");
    hold_mirror(&acme, true);
    let _up = upgrade_as(&mut w, &first, json!({ "version": "1.2.0" }))
        .await
        .unwrap();
    let view = second.apps().undo_view(&w.app).await.map(wire).unwrap();
    hold_mirror(&acme, false);
    assert_eq!(versions(&view), (json!("1.2.0"), json!("1.1.0")), "{view}");
}

/// An undo puts the app only on nodes whose release its organization approves.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_is_refused_while_a_replica_runs_a_release_no_longer_approved() {
    let c = common::Cluster::start_with(3, |cfg| {
        cfg.tee_release = Some(if cfg.node_id == 3 { "1.1.0" } else { "1.0.0" }.into());
    })
    .await;
    let mut w = upgradable_in(c).await;
    let on = alice_on(&w, 0).await;
    for release in ["1.0.0", "1.1.0"] {
        approve(&mut w, &on, release, true).await;
    }
    let ops = w.c.client(0);
    ops.use_api_key("ops-secret").await;
    let path = format!("ops/apps/{}/replicas", w.app);
    let moved = common::ops_signed(&ops, &path, json!({ "replicas": [1, 2, 3] }));
    let _moved = moved.await.unwrap();
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let org = w.org.clone();
    hold_mirror(&org, true);
    approve(&mut w, &on, "1.1.0", false).await;
    let undo = on.apps().undo(&w.app, None, None, Some(&mut w.alice_pk));
    let undone = undo.await;
    hold_mirror(&org, false);
    let e = undone.unwrap_err().to_string();
    assert!(e.contains("node 3 runs release 1.1.0"), "{e}");
}

/// Whether the app's organization approves `release` from now on.
async fn approve(w: &mut egress::World, on: &Client, release: &str, yes: bool) {
    let pk = Some(&mut w.alice_pk as _);
    let approved = on.orgs().release_approval(&w.org, release, Some(yes), pk);
    let _approved = approved.await.unwrap();
}

/// An undo sent again because its answer was lost ends what the first one began.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_sent_again_ends_the_first() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let bytes = [8; 70];
    let was = upgraded_unanswered(&mut w, &on, &bytes).await;
    node(&w, 0).lose_next_upgrade_answer();
    let lost = on
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    let lost = lost.unwrap_err();
    assert!(lost.to_string().contains("the answer was lost"), "{lost}");
    let again = on
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    let again = again.map(wire).unwrap();
    assert_eq!(again["restored"], true, "{again}");
    assert_eq!(again["kept"], json!([]), "{again}");
    poll::until(poll::EVENTUALLY, "the app runs its old code", || {
        runs_code(&w) == was
    })
    .await;
    assert_eq!(egress::stream(&w, &w.alice).await.unwrap(), bytes);
}

/// A replica move is refused while the group an undo made holds no state yet, and the undo sent
/// again ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_waits_until_an_undos_seed_holds_its_state() {
    let mut w = upgradable_in(common::Cluster::start(4).await).await;
    resume_after(&w, Duration::from_secs(3600));
    let replicas = node(&w, 0).sys(|s| s.apps.records[&w.app].replicas.clone());
    let id = |i: usize| node(&w, i).config.node_id;
    let at = (0..4).find(|i| replicas.contains(&id(*i))).unwrap();
    let fourth = (0..4).map(id).find(|n| !replicas.contains(n)).unwrap();
    let me = id(at);
    let on = alice_on(&w, at).await;
    let bytes = [7; 70];
    w.file = put(&w, &bytes).await;
    let was = node(&w, at).hosted(&w.app).unwrap();
    let was = was.read_local(|m, _| m.state.bundle.clone());
    let _up = upgrade(&mut w, &on).await.unwrap();
    assert_eq!(restore_point(&w).await.node, me);
    let before = group_of(&w, at);
    node(&w, at).lose_next_upgrade_answer();
    let lost = on
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    let _lost = lost.unwrap_err();
    let status = || node(&w, at).hosted_even_empty(&w.app).map(|g| g.status());
    poll::until(poll::EVENTUALLY, "the seed leads the new group", || {
        status().is_some_and(|s| s.group > before && s.is_leader)
    })
    .await;

    let other = *replicas.iter().find(|n| **n != me).unwrap();
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let path = format!("ops/apps/{}/replicas", w.app);
    let to = json!({ "replicas": [me, other, fourth] });
    let e = common::ops_signed(&ops, &path, to).await.unwrap_err();
    assert_eq!(e.code(), Some("MOVE_IN_PROGRESS"), "{e}");
    assert_eq!(status().unwrap().voters, [me]);

    let again = on
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    assert_eq!(again.map(wire).unwrap()["restored"], true);
    w.alice = on;
    brought_back(&w, at, &was, &bytes).await;
}

/// The system group's lead handed on once an undo kept the newest state: the undo ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_ends_though_the_leader_changes_after_the_copy() {
    let mut w = upgradable().await;
    let leader = system_leader(&w).await;
    let on = alice_on(&w, leader).await;
    let bytes = [9; 70];
    w.file = put(&w, &bytes).await;
    let was = runs_code(&w);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let from = Arc::clone(node(&w, leader));
    let to = node(&w, (leader + 1) % 3).config.node_id;
    let change = async {
        from.system.hand_lead_to(to).await.unwrap();
        poll::until(poll::EVENTUALLY, "another node leads", || {
            !from.system.status().is_leader
        })
        .await;
    };
    let (undone, _, ()) = undo_held(&mut w, (leader, &on), UndoStep::Write, change).await;
    let undone = undone.unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    assert_eq!(undone["kept"].as_array().map(Vec::len), Some(1), "{undone}");
    poll::until(poll::EVENTUALLY, "the app runs its old code", || {
        runs_code(&w) == was
    })
    .await;
    assert_eq!(egress::stream(&w, &w.alice).await.unwrap(), bytes);
}

/// Once no restore of the app is under way on node `i`: it runs `was`, and the file has `bytes`.
async fn brought_back(w: &egress::World, i: usize, was: &Option<String>, bytes: &[u8]) {
    poll::until(poll::EVENTUALLY, "the restore ended", || {
        node(w, i).sys(|s| s.apps.records[&w.app].restore.is_none())
    })
    .await;
    poll::until(poll::EVENTUALLY, "the app runs its old code", || {
        code_on(w, i) == *was
    })
    .await;
    assert_eq!(egress::stream(w, &w.alice).await.unwrap(), bytes);
}

/// Has the app's group switch to release 1.1.0 through node 0, for an upgrade judged on `group`.
async fn switched(w: &egress::World, group: Option<u64>) -> Result<(), u16> {
    let to = node(w, 0).sys(|s| {
        let release = &s.packages.records[egress::PACKAGE].versions["1.1.0"];
        release.app_parts()[""].clone()
    });
    let call = json!({
        "appId": w.app, "method": "__upgrade", "caller": { "kind": "system" }, "host": true,
        "args": { "bundle": to, "group": group },
    });
    let call = serde_json::from_value(call).unwrap();
    let ran = node(w, 0).call(&call).await;
    ran.map(drop).map_err(|e| e.status)
}

/// The app's group takes an upgrade's code only where that is the group the upgrade was judged on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_takes_no_code_judged_on_another() {
    let w = upgradable().await;
    let was = runs_code(&w);
    let group = group_of(&w, 0);
    assert_eq!(switched(&w, Some(group + 1)).await, Err(503));
    assert_eq!(runs_code(&w), was);
    assert_eq!(switched(&w, Some(group)).await, Ok(()));
    poll::until(poll::EVENTUALLY, "the app switched", || {
        runs_code(&w) != was
    })
    .await;
}

/// ... and none, whoever sends it, while an undo has yet to fill it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_an_undo_fills_takes_no_code() {
    let mut w = upgradable().await;
    resume_after(&w, Duration::from_secs(3600));
    let on = alice_on(&w, 0).await;
    let bytes = [2; 70];
    w.file = put(&w, &bytes).await;
    let was = runs_code(&w);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let point = restore_point(&w).await;
    assert_eq!(point.node, node(&w, 0).config.node_id, "{point:?}");
    let data = data_dir(&w, 0);
    hold_undos(&data, Some(UndoStep::Seed));
    let app = w.app.clone();
    tokio::select! {
        undone = on.apps().undo(&app, None, None, Some(&mut w.alice_pk)) => panic!("{undone:?}"),
        () = poll::until(poll::EVENTUALLY, "the undo waits", || undo_waits(&data)) => {}
    }
    poll::until(poll::EVENTUALLY, "the new group leads", || {
        let hosted = node(&w, 0).hosted(&w.app);
        hosted.is_some_and(|g| g.status().is_leader)
    })
    .await;
    assert_eq!(switched(&w, None).await, Err(503));
    resume_after(&w, Duration::from_secs(1));
    brought_back(&w, 0, &was, &bytes).await;
}

/// An upgrade sent while an undo has yet to fill the app's new group is refused, and the undo
/// brings back the release and the state it goes back to.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_waits_for_an_undo_to_fill_its_group() {
    let mut w = upgradable().await;
    resume_after(&w, Duration::from_secs(3600));
    release(&w, "1.2.0").await;
    let (dave, mut dave_pk) = second_admin(&mut w, 0).await;
    let on = alice_on(&w, 0).await;
    let bytes = [3; 70];
    w.file = put(&w, &bytes).await;
    let was = runs_code(&w);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let point = restore_point(&w).await;
    assert_eq!(point.node, node(&w, 0).config.node_id, "{point:?}");
    let app = w.app.clone();
    let later = async {
        let body = typed(json!({ "version": "1.2.0", "withoutRestorePoint": true }));
        let up = dave.apps().upgrade(&app, body, Some(&mut dave_pk)).await;
        up.map(wire)
    };
    let (undone, _, up) = undo_held(&mut w, (0, &on), UndoStep::Seed, later).await;
    let undone = undone.unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    let last = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(last["release"]["version"], "1.0.0", "{last}, {up:?}");
    assert_eq!(last["lastUpgrade"]["undo"], true, "{last}");
    assert_eq!(up.unwrap_err().code(), Some("APP_RESTORING"));
    brought_back(&w, 0, &was, &bytes).await;
}

/// ... also where the node that wrote the undo stopped before it had the group filled.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_waits_for_an_undo_whose_node_stopped() {
    let mut w = upgradable_in(common::Cluster::start(4).await).await;
    resume_after(&w, Duration::from_secs(3600));
    release(&w, "1.2.0").await;
    let bytes = [4; 70];
    w.file = put(&w, &bytes).await;
    let out = moved_off(&w).await;
    // A replica hides its copy until it applied the move's last change of the voters.
    let here = || node(&w, (out + 1) % 4).hosted(&w.app);
    let was = poll::found(poll::EVENTUALLY, "a replica shows its copy", here).await;
    let was = was.read_local(|m, _| m.state.bundle.clone());
    let on = alice_on(&w, out).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let point = restore_point(&w).await;
    let holds = |i: &usize| node(&w, *i).config.node_id == point.node;
    let seen = (0..4).find(holds).unwrap();

    let before = group_of(&w, seen);
    let data = data_dir(&w, out);
    hold_undos(&data, Some(UndoStep::Seed));
    let app = w.app.clone();
    tokio::select! {
        undone = on.apps().undo(&app, None, None, Some(&mut w.alice_pk)) => panic!("{undone:?}"),
        () = poll::until(poll::EVENTUALLY, "the undo waits", || undo_waits(&data)) => {}
    }
    w.c.stop(out).await;
    hold_undos(&data, None);
    poll::until(poll::EVENTUALLY, "the undo is known", || {
        group_of(&w, seen) != before
    })
    .await;
    let through = alice_on(&w, seen).await;
    let body = json!({ "version": "1.2.0", "withoutRestorePoint": true });
    let up = upgrade_as(&mut w, &through, body).await;
    resume_after(&w, Duration::from_secs(1));
    w.alice = through;
    brought_back(&w, seen, &was, &bytes).await;
    assert_eq!(up.unwrap_err().code(), Some("APP_RESTORING"));
}

/// The organization's own group gets another leader once an undo is committed and before it is
/// answered: the undo goes on to its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_ends_though_its_organizations_leader_changes_before_the_answer() {
    let mut w = upgradable().await;
    let leader = poll::found(poll::EVENTUALLY, "the organization has a leader", || {
        (0..3).find(|i| {
            let tenant = node(&w, *i).tenant_status(&w.org);
            tenant.is_some_and(|s| s.is_leader)
        })
    })
    .await;
    let at = (leader + 1) % 3;
    let on = alice_on(&w, at).await;
    let bytes = [9; 70];
    w.file = put(&w, &bytes).await;
    let was = runs_code(&w);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let from = node(&w, leader).tenant_replica(&w.org).unwrap();
    let here = node(&w, at).tenant_replica(&w.org).unwrap();
    let (to, data) = (node(&w, at).config.node_id, data_dir(&w, leader));
    hold_undos(&data, Some(UndoStep::Answer));
    let change = async {
        poll::until(poll::EVENTUALLY, "the undo is written", || {
            undo_waits(&data)
        })
        .await;
        from.hand_lead_to(to).await.unwrap();
        poll::until(poll::EVENTUALLY, "another node leads", || {
            here.status().is_leader
        })
        .await;
    };
    let undo = async {
        let undone = on
            .apps()
            .undo(&w.app, None, None, Some(&mut w.alice_pk))
            .await;
        hold_undos(&data, None);
        undone
    };
    let (undone, ()) = tokio::join!(undo, change);
    let undone = undone.map(wire).unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    brought_back(&w, 0, &was, &bytes).await;
}

/// A run whose upgrade an undo overtook failed in the run; the app's own record keeps the undo.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_an_undo_overtook_leaves_the_undos_record() {
    let mut w = upgradable().await;
    release(&w, "1.2.0").await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let was = runs_code(&w);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let first = Some(code_after(&w, &was).await);

    let data = data_dir(&w, 0);
    calimero_node::testing::hold_upgrade_records(&data, true);
    let hosted = node(&w, 0).hosted(&w.app).unwrap();
    let app = w.app.clone();
    let undo = async {
        poll::until(poll::EVENTUALLY, "the app switched", || {
            hosted.read_local(|m, _| m.state.bundle.clone()) != first
        })
        .await;
        let undone = dave.apps().undo(&app, None, None, Some(&mut dave_pk)).await;
        calimero_node::testing::hold_upgrade_records(&data, false);
        undone.map(wire).unwrap()
    };
    let (run, undone) = tokio::join!(run_to_its_end(&mut w, &on, "1.2.0"), undo);
    assert_eq!(undone["restored"], true, "{undone}");
    let app = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(app["lastUpgrade"]["undo"], true, "{app}");
    let why = run.failed.get(&w.app).map(|e| e["code"].clone());
    assert_eq!(why, Some(json!("UPGRADED_GROUP_GONE")), "{run:?}");
}

/// An undo another one overtook says so at once: the group it made is not the app's any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_overtaken_after_its_commit_says_so() {
    let mut w = upgradable().await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let app = w.app.clone();
    let second = async {
        let undone = dave.apps().undo(&app, None, None, Some(&mut dave_pk)).await;
        (undone.map(wire).unwrap(), std::time::Instant::now())
    };
    let (first, _, (second, at)) = undo_held(&mut w, (0, &on), UndoStep::Seed, second).await;
    assert_eq!(second["restored"], true, "{second}");
    assert!(second["overtaken"].is_null(), "{second}");
    let first = first.unwrap();
    assert_eq!(first["overtaken"], true, "{first}");
    assert_eq!(first["restored"], false, "{first}");
    assert!(at.elapsed() < Duration::from_secs(20), "it did not wait");
}

/// An undo beside an earlier one is not taken for overtaken while root still has the earlier one's
/// group: the organization's own group says whose the app's is. From `Feature::PresentSecrets` an
/// undo that waited at its entry is refused instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_is_not_overtaken_by_the_one_before_it() {
    let before_present_secrets = |config: &mut calimero_node::Config| {
        let version = Some(Feature::WholeUndos.since());
        calimero_node::testing::advertise_cluster_version(&config.public_url, version);
    };
    let c = common::Cluster::start_with(3, before_present_secrets).await;
    let mut w = upgradable_in(c).await;
    resume_after(&w, Duration::from_secs(3600));
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let (app, before) = (w.app.clone(), group_of(&w, 0));
    let (at, other) = (Arc::clone(node(&w, 0)), data_dir(&w, 1));
    let nodes: Vec<_> = (0..3)
        .map(|i| (data_dir(&w, i), w.c.urls[i].clone()))
        .collect();
    let hold = move |hold| {
        for (_, url) in &nodes {
            calimero_node::testing::hold_mirror(url, hold);
        }
        if !hold {
            for (data, _) in &nodes {
                calimero_node::testing::restore_resume_after(data, Duration::from_secs(1));
            }
        }
    };
    // Logged, and stopped before it fills its group.
    let first = async {
        hold_undos(&other, Some(UndoStep::Seed));
        let logged = || at.sys(|s| s.apps.records[&app].group) != before;
        tokio::select! {
            undone = dave.apps().undo(&app, None, None, Some(&mut dave_pk)) => panic!("{undone:?}"),
            () = poll::until(poll::EVENTUALLY, "the first undo is logged", logged) => {}
        }
        hold(true);
        let _later = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            hold(false);
        });
    };
    let (second, _, ()) = undo_held(&mut w, (0, &on), UndoStep::Write, first).await;
    let second = second.unwrap();
    assert!(second["overtaken"].is_null(), "{second}");
    assert_eq!(second["restored"], true, "{second}");
}

/// The file an unfinished restore fills its app from stays, however old it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_points_file_is_not_swept_while_an_undo_fills_from_it() {
    let mut w = upgradable().await;
    resume_after(&w, Duration::from_secs(3600));
    let on = alice_on(&w, 0).await;
    let bytes = [6; 70];
    w.file = put(&w, &bytes).await;
    let was = runs_code(&w);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let point = restore_point(&w).await;
    let at = Arc::clone(node(&w, 0));
    assert_eq!(point.node, at.config.node_id, "{point:?}");
    let file = (at.config.data_dir)
        .join("restore-points")
        .join(&w.app)
        .join(&point.source.name);
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(30 * 86_400);
    let swept = async {
        let aged = std::fs::File::options().write(true).open(&file).unwrap();
        aged.set_modified(long_ago).unwrap();
        at.sweep_restore_points().await;
    };
    let (undone, _, ()) = undo_held(&mut w, (0, &on), UndoStep::Seed, swept).await;
    let undone = undone.unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    brought_back(&w, 0, &was, &bytes).await;
    at.sweep_restore_points().await;
    assert!(!file.exists(), "it is swept once the restore ended");
}

/// A run of the organization to `version` begun while an undo has yet to fill the app's group,
/// which it does once the run waits for it, or only after the run gave up; with the app's code
/// before all of it.
async fn run_beside_an_undo(
    version: &str,
    ends_in_time: bool,
) -> (
    egress::World,
    calimero_node::types::UpgradeRun,
    Option<String>,
) {
    let mut w = upgradable().await;
    release(&w, "1.2.0").await;
    release_of(&w, "1.0.1", &common::component("fixture-files")).await;
    resume_after(&w, Duration::from_secs(3600));
    let (dave, mut dave_pk) = second_admin(&mut w, 0).await;
    let on = alice_on(&w, 0).await;
    let was = runs_code(&w);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let (at, app) = (Arc::clone(node(&w, 0)), w.app.clone());
    if !ends_in_time {
        at.retry_runs_for(Duration::ZERO);
    }
    let data = data_dir(&w, 0);
    hold_undos(&data, Some(UndoStep::Seed));
    let undo = async {
        let undone = dave.apps().undo(&app, None, None, Some(&mut dave_pk)).await;
        undone.map(wire).unwrap()
    };
    let run = async {
        poll::until(poll::EVENTUALLY, "the undo waits", || undo_waits(&data)).await;
        tokio::time::sleep(Duration::from_millis(1100)).await; // begun in a later second
        let passes = at.run_passes();
        let let_go = async {
            if ends_in_time {
                poll::until(poll::EVENTUALLY, "the run waits for the app", || {
                    at.run_passes() > passes
                })
                .await;
                hold_undos(&data, None);
            }
        };
        let (run, ()) = tokio::join!(run_to_its_end(&mut w, &on, version), let_go);
        hold_undos(&data, None);
        run
    };
    let (undone, run) = tokio::join!(undo, run);
    assert!(
        undone["restored"] == true || undone["overtaken"] == true,
        "{undone}"
    );
    (w, run, was)
}

/// A run comes back to an app a restore fills, and upgrades it once that ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_upgrades_an_app_once_its_restore_ended() {
    run_after_an_undo("1.2.0").await;
}

/// ... also to a release of the code the app runs, which runs nothing on its group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_records_an_app_once_its_restore_ended() {
    run_after_an_undo("1.0.1").await;
}

async fn run_after_an_undo(version: &str) {
    let (w, run, _was) = run_beside_an_undo(version, true).await;
    assert_eq!(run.done, std::slice::from_ref(&w.app), "{run:?}");
    let app = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(app["release"]["version"], version, "{app}");
}

/// ... and where it does not end in time, the app failed in the run alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_notes_an_app_whose_restore_did_not_end() {
    let (w, run, was) = run_beside_an_undo("1.2.0", false).await;
    let why = run.failed.get(&w.app).map(|e| e["code"].clone());
    assert_eq!(why, Some(json!("APP_RESTORING")), "{run:?}");
    let app = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(app["lastUpgrade"]["undo"], true, "{app}");
    poll::until(poll::EVENTUALLY, "the app runs its old code", || {
        runs_code(&w) == was
    })
    .await;
}

/// An undo made while a run waits for the app's restore point wins: the run fails the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_leaves_an_app_an_undo_took_back_since_it_began() {
    run_before_an_undo_of("1.1.0", false).await;
}

/// ... also where the undone release is of the same code, so that the app keeps its group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_leaves_an_app_taken_back_in_its_group_since_it_began() {
    run_before_an_undo_of("1.0.1", false).await;
}

/// ... and where the run began after the undo was asked for, but before it was written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_leaves_an_app_whose_undo_was_asked_for_before_it_began() {
    run_before_an_undo_of("1.1.0", true).await;
}

/// Undoes the app's upgrade to `first` while a run to 1.2.0 waits for its restore point; with
/// `asked_first` the undo was asked for before the run began, and is written then.
async fn run_before_an_undo_of(first: &str, asked_first: bool) {
    let mut w = upgradable().await;
    release_of(&w, "1.0.1", &common::component("fixture-files")).await;
    release(&w, "1.2.0").await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let was = runs_code(&w);
    let _up = upgrade_as(&mut w, &on, json!({ "version": first }))
        .await
        .unwrap();
    poll::until(poll::EVENTUALLY, "node 0 knows of the upgrade", || {
        node(&w, 0).sys(|s| s.apps.records[&w.app].restore_point.is_some())
    })
    .await;
    let _file = put(&w, &[7; 50]).await;
    let app = w.app.clone();
    hold_builds(&w, true);
    let waits = waits_for_snapshot(&w);
    let old = group_of(&w, 0);
    let dirs: Vec<_> = (0..3).map(|i| data_dir(&w, i)).collect();
    let hold = |step| dirs.iter().for_each(|data| hold_undos(data, step));
    let (run_waits, run_waiting) = tokio::sync::oneshot::channel();
    if asked_first {
        hold(Some(UndoStep::Write));
    }
    let undo = async {
        if !asked_first {
            run_waiting.await.unwrap();
        }
        let undone = dave.apps().undo(&app, Some(true), None, Some(&mut dave_pk));
        let undone = undone.await.map(wire).unwrap();
        for data in &dirs {
            calimero_log::testing::release_build(data, old);
        }
        undone
    };
    let run = async {
        if asked_first {
            let held = || dirs.iter().any(|data| undo_waits(data));
            poll::until(poll::EVENTUALLY, "the undo waits", held).await;
            // Logged times are whole seconds, and an undo of the run's own second wins anyway.
            tokio::time::sleep(Duration::from_millis(1100)).await;
        }
        run_to_its_end(&mut w, &on, "1.2.0").await
    };
    let let_go = async {
        waits.await;
        hold(None);
        let _sent = run_waits.send(());
    };
    let (run, undone, ()) = tokio::join!(run, undo, let_go);
    assert_eq!(undone["restored"], true, "{undone}");
    let why = run.failed.get(&w.app).map(|e| e["message"].clone());
    let undone = calimero_node::system::RUN_UNDONE;
    assert_eq!(why, Some(json!(undone)), "{run:?}");
    let app = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(app["lastUpgrade"]["undo"], true, "{app}");
    assert_eq!(app["release"]["version"], "1.0.0", "{app}");
    poll::until(poll::EVENTUALLY, "the app runs its old code", || {
        runs_code(&w) == was
    })
    .await;
}

/// An undo that keeps the app's group and lands once a run switched the app is followed by the
/// run's release, which the app's record names, and which can be undone again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_while_a_run_switches_the_app_is_followed_by_the_runs_release() {
    let mut w = upgradable().await;
    release_of(&w, "1.0.1", &common::component("fixture-files")).await;
    release(&w, "1.2.0").await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let was = runs_code(&w);
    let to = json!({ "version": "1.0.1" });
    let _up = upgrade_as(&mut w, &on, to).await.unwrap();
    poll::until(poll::EVENTUALLY, "node 0 knows of the upgrade", || {
        node(&w, 0).sys(|s| s.apps.records[&w.app].restore_point.is_some())
    })
    .await;
    let data = data_dir(&w, 0);
    calimero_node::testing::hold_upgrade_records(&data, true);
    let hosted = node(&w, 0).hosted(&w.app).unwrap();
    let app = w.app.clone();
    let undo = async {
        poll::until(poll::EVENTUALLY, "the app switched", || {
            hosted.read_local(|m, _| m.state.bundle.clone()) != was
        })
        .await;
        let undone = dave.apps().undo(&app, None, None, Some(&mut dave_pk)).await;
        calimero_node::testing::hold_upgrade_records(&data, false);
        undone.map(wire).unwrap()
    };
    let (run, undone) = tokio::join!(run_to_its_end(&mut w, &on, "1.2.0"), undo);
    assert_eq!(undone["restored"], true, "{undone}");
    assert_eq!(run.done, std::slice::from_ref(&w.app), "{run:?}");
    let shown = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(shown["release"]["version"], "1.2.0", "{shown}");
    let last = &shown["lastUpgrade"];
    assert_eq!(last["toRelease"]["version"], "1.2.0", "{shown}");
    assert_eq!(last["fromRelease"]["version"], "1.0.0", "{shown}");
    assert_eq!(last["run"], run.run_id, "{shown}");
    assert!(last["undo"].is_null(), "{shown}");
    assert!(last["at"].as_u64().unwrap() >= run.started_at, "{shown}");
    assert_ne!(shown["bundle"], json!(was), "{shown}");
    poll::until(poll::EVENTUALLY, "the app runs its record's code", || {
        json!(runs_code(&w)) == shown["bundle"]
    })
    .await;

    let again = w.alice.apps().undo_view(&w.app).await.map(wire).unwrap();
    assert_eq!(again["available"], true, "{again}");
    let undone = on
        .apps()
        .undo(&w.app, None, None, Some(&mut w.alice_pk))
        .await;
    let undone = undone.map(wire).unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    let shown = w.alice.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(shown["release"]["version"], "1.0.0", "{shown}");
    poll::until(poll::EVENTUALLY, "the app runs its old code", || {
        runs_code(&w) == was
    })
    .await;
}

/// Alice's second organization, once its group is up.
async fn acme(w: &egress::World) -> calimero_node::types::OrgId {
    let acme = w.alice.orgs().create("Acme", None, None).await;
    let acme = acme.unwrap().org_id;
    let nodes = egress::nodes_of(&w.c);
    poll::until(poll::EVENTUALLY, "Acme's group holds Acme", || {
        let led = |n: &Arc<Node>| n.tenant_status(&acme).is_some_and(|s| s.is_leader);
        let seeded = |n: &Arc<Node>| n.tenant_seed(&acme, "").is_some_and(|(held, _)| held);
        nodes.iter().any(|n| led(n) && seeded(n))
    })
    .await;
    acme
}

/// An app that moves to another organization while its undo has yet to fill its new group: the undo
/// ends there, with its file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_ends_in_the_organization_its_app_moved_to_before_its_seed() {
    let mut w = upgradable().await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let bytes = egress::stream(&w, &w.alice).await.unwrap();
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let acme = acme(&w).await;
    let nodes = egress::nodes_of(&w.c);
    let (app, before, data) = (w.app.clone(), group_of(&w, 0), data_dir(&w, 1));
    hold_undos(&data, Some(UndoStep::Seed));
    let undo = dave.apps().undo(&app, None, None, Some(&mut dave_pk));
    let moved = async {
        poll::until(poll::EVENTUALLY, "the undo waits", || undo_waits(&data)).await;
        let moved = on.apps().app_move(&app, &acme, None, Some(&mut w.alice_pk));
        let _moved = moved.await.unwrap();
        let theirs = |n: &Arc<Node>| n.sys(|s| s.apps.records[&app].org == acme);
        poll::until(poll::EVENTUALLY, "the app is Acme's", || {
            nodes.iter().all(theirs)
        })
        .await;
        let fills = nodes[0].sys(|s| s.apps.records[&app].restore.is_some());
        hold_undos(&data, None);
        fills
    };
    let (undone, fills) = tokio::join!(undo, moved);
    assert!(fills, "the undo filled its group before the move");
    let undone = undone.unwrap();
    assert!(undone.restored, "{undone:?}");
    poll::until(poll::EVENTUALLY, "the undo is done", || {
        let record = nodes[0].sys(|s| s.apps.records[&app].clone());
        record.org == acme && record.group != before && record.restore.is_none()
    })
    .await;
    assert_eq!(egress::stream(&w, &w.alice).await.unwrap(), bytes);
}

/// An undo that read its app just before the app moved to another organization is judged and done
/// in that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_follows_its_app_to_the_organization_it_just_moved_to() {
    let mut w = upgradable().await;
    let was = runs_code(&w);
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let acme = acme(&w).await;
    egress::join(&w.alice, &mut w.alice_pk, &acme, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let (app, nodes, data) = (w.app.clone(), egress::nodes_of(&w.c), data_dir(&w, 1));
    hold_undos(&data, Some(UndoStep::Judge));
    let undo = dave.apps().undo(&app, None, None, Some(&mut dave_pk));
    let moved = async {
        poll::until(poll::EVENTUALLY, "the undo waits", || undo_waits(&data)).await;
        let moved = on.apps().app_move(&app, &acme, None, Some(&mut w.alice_pk));
        let _moved = moved.await.unwrap();
        poll::until(poll::EVENTUALLY, "the app is Acme's", || {
            let theirs = |n: &Arc<Node>| n.sys(|s| s.apps.records[&app].org == acme);
            nodes.iter().all(theirs)
        })
        .await;
        hold_undos(&data, None);
    };
    let (undone, ()) = tokio::join!(undo, moved);
    let undone = undone.unwrap();
    assert!(undone.restored, "{undone:?}");
    poll::until(poll::EVENTUALLY, "the app runs its old code", || {
        runs_code(&w) == was
    })
    .await;
}

/// An undo beside a move to another organization that has read the app's record: the move is refused
/// and goes through once sent again, and the app keeps the state and the file the undo brought back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_beside_a_move_to_another_organization_is_kept() {
    use calimero_node::testing::{hold_org_moves, parked_org_moves};
    let mut w = upgradable().await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let bytes = egress::stream(&w, &w.alice).await.unwrap();
    let _up = upgrade(&mut w, &on).await.unwrap();
    let _point = restore_point(&w).await;
    let acme = acme(&w).await;
    let nodes = egress::nodes_of(&w.c);
    let hold = |on| (nodes.iter()).for_each(|n| hold_org_moves(&n.config.data_dir, 0, on));
    hold(true);
    let app = w.app.clone();
    let moved = on.apps().app_move(&app, &acme, None, Some(&mut w.alice_pk));
    let beside = async {
        let read = |n: &Arc<Node>| parked_org_moves(&n.config.data_dir, 0) == 1;
        poll::until(poll::EVENTUALLY, "the move read the record", || {
            nodes.iter().any(read)
        })
        .await;
        let undone = dave.apps().undo(&app, None, None, Some(&mut dave_pk)).await;
        let undone = undone.unwrap();
        assert!(undone.restored, "{undone:?}");
        hold(false);
        undone.groups[&app]
    };
    let (moved, group) = tokio::join!(moved, beside);
    let refused = moved.unwrap_err();
    assert!(
        refused.to_string().contains("changed while it moved"),
        "{refused}"
    );
    let again = on.apps().app_move(&app, &acme, None, Some(&mut w.alice_pk));
    let _moved = again.await.unwrap();
    poll::until(poll::EVENTUALLY, "the app is Acme's", || {
        let theirs = |n: &Arc<Node>| n.sys(|s| s.apps.records[&app].org == acme);
        nodes.iter().all(theirs)
    })
    .await;
    let record = nodes[0].sys(|s| s.apps.records[&app].clone());
    assert_eq!((Some(record.group), record.restore), (group, None));
    assert_eq!(egress::stream(&w, &w.alice).await.unwrap(), bytes);
}

/// Upgrades the app to `version` through node 0, which never hears that its group took the code:
/// the record stays behind. The code before, and the restore point the switch named.
async fn switched_unanswered(
    w: &mut egress::World,
    on: &Client,
    version: &str,
) -> (Option<String>, Option<RestorePointFile>) {
    let was = runs_code(w);
    for r in w.c.nodes.iter().flatten() {
        calimero_node::testing::record_wait(&r.node.config.data_dir, Duration::from_secs(1));
    }
    node(w, 0).lose_next_switch_answer();
    let lost = upgrade_as(w, on, json!({ "version": version })).await;
    assert!(lost.unwrap_err().is_unavailable());
    let _now = code_after(w, &was).await;
    let hosted = node(w, 0).hosted(&w.app).unwrap();
    let head = hosted.read_local(|m, _| m.state.component.head.switched.clone());
    (was, head.map(|s| s.restore_point))
}

async fn record(w: &egress::World) -> Value {
    w.alice.apps().get(&w.app).await.map(wire).unwrap()
}

/// Where the manifest of the restore point `file` is on the node that holds it.
fn manifest_of(w: &egress::World, file: &RestorePointFile) -> std::path::PathBuf {
    let dir = data_dir(w, holder(w, file)).join(calimero_node::node::RESTORE_POINTS_DIR);
    let name = &file.source.name;
    let manifest = format!("{name}{}", calimero_node::backup::MANIFEST_SUFFIX);
    dir.join(&w.app).join(manifest)
}

/// Makes the restore point `file` look `days` old on node `at` and sweeps: whether it is there still.
async fn stays(w: &egress::World, file: &RestorePointFile, days: f64) -> bool {
    let at = holder(w, file);
    let dir = data_dir(w, at).join(calimero_node::node::RESTORE_POINTS_DIR);
    let path = dir.join(&w.app).join(&file.source.name);
    let then = std::time::SystemTime::now() - Duration::from_secs_f64(days * 86_400.0);
    let manifest = manifest_of(w, file);
    for path in [&path, &manifest] {
        let aged = std::fs::File::options().write(true).open(path).unwrap();
        aged.set_modified(then).unwrap();
    }
    node(w, at).sweep_restore_points().await;
    path.exists() && manifest.exists()
}

/// An upgrade whose group switched unheard is recorded by the next try with the restore point taken
/// before the switch, which stays until then and for the whole window of its undo after.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_recorded_late_is_undone_to_before_its_switch() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    let on = alice_on(&w, 0).await;
    let bytes = [5; 70];
    w.file = put(&w, &bytes).await;
    let (was, point) = switched_unanswered(&mut w, &on, "1.1.0").await;
    let point = point.expect("the switch names its restore point");
    assert_eq!(record(&w).await["release"]["version"], "1.0.0");
    assert!(
        stays(&w, &point, 0.1).await,
        "past the hour of an unnamed one"
    );
    // Tries that end before they record anything take newer ones.
    for i in 0..5 {
        let _file = put(&w, &[i; 10]).await;
        let refused = json!({ "version": "1.1.0", "migrate": "none" });
        let _e = upgrade_as(&mut w, &on, refused).await.unwrap_err();
    }
    assert!(stays(&w, &point, 7.0).await, "beside newer ones");

    let id = json!({ "id": w.file });
    let forgotten = (w.alice.apps()).call(&w.app, "forgetFile", Some(id), None, None, None);
    let _forgotten = forgotten.await.unwrap();
    let _up = upgrade(&mut w, &on).await.unwrap();
    assert_eq!(restore_point(&w).await, point);
    assert!(stays(&w, &point, 14.0).await, "kept from its record on");
    let plan = w.alice.apps().undo_view(&w.app).await.map(wire).unwrap();
    let lost = &plan["apps"][0]["lostWrites"];
    assert_eq!(lost["any"], true, "{plan}");
    assert!(lost["entriesSince"].as_u64().unwrap() >= 6, "{plan}");
    undone(&mut w, was, &bytes).await;
}

/// The restore point of a switch that is never recorded goes after its window, or with its app; a
/// person's upgrade then repairs the record without an undo.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_unrecorded_restore_point_is_not_kept_for_ever() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    release(&w, "1.2.0").await;
    let on = alice_on(&w, 0).await;
    let (_was, point) = switched_unanswered(&mut w, &on, "1.1.0").await;
    let point = point.unwrap();
    assert!(stays(&w, &point, 7.9).await);
    assert!(!stays(&w, &point, 8.1).await);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let app = record(&w).await;
    assert_eq!(app["release"]["version"], "1.1.0", "{app}");
    assert!(app["restorePoint"].is_null(), "{app}");

    let (_was, point) = switched_unanswered(&mut w, &on, "1.2.0").await;
    let point = point.unwrap();
    assert!(stays(&w, &point, 0.1).await);
    let _gone = w.alice.apps().delete(&w.app).await.unwrap();
    poll::until(poll::EVENTUALLY, "the app is gone", || {
        node(&w, 0).sys(|s| !s.apps.records.contains_key(&w.app))
    })
    .await;
    assert!(!stays(&w, &point, 0.1).await, "with its app");
}

/// The restore point of a try that never switched the app is no later try's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_of_a_try_that_did_not_run_is_not_recorded() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    let on = alice_on(&w, 0).await;
    let refused = json!({ "version": "1.1.0", "migrate": "none" });
    let _e = upgrade_as(&mut w, &on, refused).await.unwrap_err();
    let dir = data_dir(&w, 0).join(calimero_node::node::RESTORE_POINTS_DIR);
    let files = std::fs::read_dir(dir.join(&w.app)).unwrap();
    let left: Vec<_> = files
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    let bytes = [6; 70];
    w.file = put(&w, &bytes).await;
    let (was, point) = switched_unanswered(&mut w, &on, "1.1.0").await;
    assert!(!left.contains(&point.unwrap().source.name));
    let _up = upgrade(&mut w, &on).await.unwrap();
    undone(&mut w, was, &bytes).await;
}

/// An undo of the upgrade before gives the app a new group while its record is behind: the next
/// upgrade records a restore point of that group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_while_the_record_is_behind_leaves_no_stale_restore_point() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    release(&w, "1.2.0").await;
    let on = alice_on(&w, 0).await;
    let bytes = [7; 70];
    w.file = put(&w, &bytes).await;
    let first = runs_code(&w);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let (_was, stale) = switched_unanswered(&mut w, &on, "1.2.0").await;
    undone(&mut w, first.clone(), &bytes).await;
    let _up = upgrade_as(&mut w, &on, json!({ "version": "1.2.0" })).await;
    let _up = _up.unwrap();
    let point = restore_point(&w).await;
    assert_eq!(point.group, group_of(&w, 0));
    assert_ne!(point.group, stale.unwrap().group);
    undone(&mut w, first, &bytes).await;
}

/// ... also where the undo lands while that upgrade waits for the record of the switch: it is to be
/// tried again, on the new group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_while_an_upgrade_waits_for_the_record_has_it_tried_again() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    release(&w, "1.2.0").await;
    let (dave, mut dave_pk) = second_admin(&mut w, 0).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let (_was, _stale) = switched_unanswered(&mut w, &on, "1.2.0").await;
    calimero_node::testing::record_wait(&data_dir(&w, 0), Duration::from_secs(8));
    let app = w.app.clone();
    let undo = async {
        tokio::time::sleep(Duration::from_secs(2)).await; // the upgrade waits by then
        dave.apps().undo(&app, None, None, Some(&mut dave_pk)).await
    };
    let late = json!({ "version": "1.2.0" });
    let (up, undone) = tokio::join!(upgrade_as(&mut w, &on, late), undo);
    assert_eq!(undone.map(wire).unwrap()["restored"], true);
    let up = up.unwrap_err();
    assert!(up.is_unavailable(), "{up}");
    assert!(up.to_string().contains("moved to a new group"), "{up}");
    let app = record(&w).await;
    assert_eq!(app["release"]["version"], "1.0.0", "{app}");
}

/// A backup taken while the record is behind, on a node short of disk, restores the app on the code
/// its group ran, with nothing left of the switch in the group it left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_whose_record_is_behind_is_backed_up_and_restored() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    let on = alice_on(&w, 0).await;
    let bytes = [8; 70];
    w.file = put(&w, &bytes).await;
    let (_was, point) = switched_unanswered(&mut w, &on, "1.1.0").await;
    let point = point.unwrap();
    let switched = runs_code(&w);
    calimero_node::testing::low_disk(&data_dir(&w, 0), true);
    let report = node(&w, 0).backup_everything().await.unwrap();
    assert!(stays(&w, &point, 0.1).await, "{report:?}");
    calimero_node::testing::low_disk(&data_dir(&w, 0), false);

    let ops = w.c.client(0);
    ops.use_api_key("ops-secret").await;
    let path = format!("ops/apps/{}/restore", w.app);
    let _restored = common::ops_signed(&ops, &path, json!({})).await.unwrap();
    brought_back(&w, 0, &switched, &bytes).await;
    let app = record(&w).await;
    assert_eq!(app["bundle"].as_str(), switched.as_deref(), "{app}");
    assert!(app["restorePoint"].is_null(), "{app}");
    assert!(!stays(&w, &point, 0.1).await, "its group is gone");
}

/// The next try on another node asks the one that holds the restore point: named while it is there,
/// and no undo once it is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_recorded_late_through_another_node_asks_for_its_restore_point() {
    let mut w = upgradable().await;
    release(&w, "1.2.0").await;
    let on = alice_on(&w, 0).await;
    let (_was, point) = switched_unanswered(&mut w, &on, "1.1.0").await;
    let at = holder(&w, point.as_ref().unwrap());
    let other = alice_on(&w, (at + 1) % 3).await;
    let _up = upgrade(&mut w, &other).await.unwrap();
    assert_eq!(Some(restore_point(&w).await), point);

    let (_was, point) = switched_unanswered(&mut w, &on, "1.2.0").await;
    let at = holder(&w, &point.unwrap());
    let other = alice_on(&w, (at + 1) % 3).await;
    let dir = data_dir(&w, at).join(calimero_node::node::RESTORE_POINTS_DIR);
    std::fs::remove_dir_all(dir.join(&w.app)).unwrap();
    let _up = upgrade_as(&mut w, &other, json!({ "version": "1.2.0" })).await;
    let _up = _up.unwrap();
    let app = record(&w).await;
    assert_eq!(app["release"]["version"], "1.2.0", "{app}");
    assert!(app["restorePoint"].is_null(), "{app}");
}

/// A person's upgrade waits for no node: the record names the restore point of one that is down,
/// and the undo works once that is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_recorded_late_names_the_restore_point_of_a_node_that_is_down() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let bytes = [4; 70];
    w.file = put(&w, &bytes).await;
    let (_was, point) = switched_unanswered(&mut w, &on, "1.1.0").await;
    let at = holder(&w, point.as_ref().unwrap());
    let other = alice_on(&w, (at + 1) % 3).await;
    w.c.stop(at).await;
    // The others elect a leader first.
    for tries in 0.. {
        match upgrade(&mut w, &other).await {
            Ok(_) => break,
            Err(e) => assert!(tries < 40, "{e}"),
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let app = other.apps().get(&w.app).await.map(wire).unwrap();
    assert_eq!(app["release"]["version"], "1.1.0", "{app}");
    assert_eq!(app["restorePoint"]["file"], json!(point), "{app}");
}

/// An app moved to another organization while its record is behind keeps its way back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_moved_while_its_record_is_behind_is_recorded_with_its_restore_point() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    let on = alice_on(&w, 0).await;
    let bytes = [9; 70];
    w.file = put(&w, &bytes).await;
    let (was, point) = switched_unanswered(&mut w, &on, "1.1.0").await;
    let to = w.alice.orgs().create("Target", None, None).await;
    let to = to.map(wire).unwrap()["orgId"].clone();
    let to = to.as_str().unwrap().to_owned();
    let moved = (w.alice.apps()).app_move(&w.app, &to, Some(true), Some(&mut w.alice_pk));
    let _moved = moved.await.unwrap();
    let _up = upgrade(&mut w, &on).await.unwrap();
    assert_eq!(Some(restore_point(&w).await), point);
    undone(&mut w, was, &bytes).await;
}

/// Below the cluster version that brings it no entry names a restore point, so nothing is recorded
/// with the later one, which holds the new code's state.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_switch_names_no_restore_point_below_the_cluster_version_that_brings_it() {
    let c = common::Cluster::start_with(1, |cfg| {
        let below = Some(Feature::PresentSecrets.since());
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, below);
    });
    let mut w = upgradable_in(c.await).await;
    let on = alice_on(&w, 0).await;
    let (_was, point) = switched_unanswered(&mut w, &on, "1.1.0").await;
    assert_eq!(point, None);
    let _up = upgrade(&mut w, &on).await.unwrap();
    let app = record(&w).await;
    assert_eq!(app["release"]["version"], "1.1.0", "{app}");
    assert!(app["restorePoint"].is_null(), "{app}");
}

/// Two releases of the same code, upgraded to at once through two nodes: the second is recorded
/// once the first is, and undoing it leaves the app on the code its record names.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_releases_of_one_code_at_once_leave_the_record_on_the_groups_code() {
    let mut w = upgradable().await;
    let mut wasm = common::component("fixture-files").to_vec();
    wasm.extend_from_slice(&[0, 6, 5]);
    wasm.extend_from_slice(b"1.1.0");
    release_of(&w, "1.1.1", &wasm).await;
    let (dave, mut dave_pk) = second_admin(&mut w, 1).await;
    let on = alice_on(&w, 0).await;
    let was = runs_code(&w);
    // The second gives up on its own release's record after this, and has yet to look again.
    let waits = Duration::from_secs(4);
    calimero_node::testing::record_wait(&data_dir(&w, 1), waits);
    let first = data_dir(&w, 0);
    calimero_node::testing::hold_upgrade_records(&first, true);
    let hosted = node(&w, 0).hosted(&w.app).unwrap();
    let app = w.app.clone();
    let second = async {
        poll::until(poll::EVENTUALLY, "it switched", || {
            hosted.read_local(|m, _| m.state.bundle.clone()) != was
        })
        .await;
        let apps = dave.apps();
        let up = apps.upgrade(
            &app,
            typed(json!({ "version": "1.1.1" })),
            Some(&mut dave_pk),
        );
        let recorded = async {
            tokio::time::sleep(waits / 2).await;
            calimero_node::testing::hold_upgrade_records(&first, false);
        };
        tokio::join!(up, recorded).0
    };
    let (one, two) = tokio::join!(upgrade(&mut w, &on), second);
    let _both = (one.unwrap(), two.unwrap());
    let app = record(&w).await;
    assert_eq!(app["release"]["version"], "1.1.1", "{app}");
    let from = &app["restorePoint"]["fromRelease"]["version"];
    assert_eq!(from, "1.1.0", "{app}");
    assert!(app["restorePoint"]["file"].is_null(), "{app}");
    let undone = (w.alice.apps()).undo(&w.app, None, None, Some(&mut w.alice_pk));
    let _undone = undone.await.unwrap();
    let app = record(&w).await;
    assert_eq!(app["release"]["version"], "1.1.0", "{app}");
    assert_eq!(app["bundle"].as_str(), runs_code(&w).as_deref(), "{app}");
    let _up = upgrade_as(&mut w, &on, json!({ "version": "1.1.1" })).await;
    let _up = _up.unwrap();
}

/// A restore point that does not read as an upgrade is recorded late is not one that is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_recorded_late_keeps_a_restore_point_that_does_not_read_now() {
    let mut w = upgradable().await;
    let on = alice_on(&w, 0).await;
    let (_was, point) = switched_unanswered(&mut w, &on, "1.1.0").await;
    let point = point.unwrap();
    let other = alice_on(&w, (holder(&w, &point) + 1) % 3).await;
    let manifest = manifest_of(&w, &point);
    let aside = manifest.with_extension("aside");
    std::fs::rename(&manifest, &aside).unwrap();
    std::fs::create_dir(&manifest).unwrap(); // reads as an error
    let up = upgrade(&mut w, &other).await;
    std::fs::remove_dir(&manifest).unwrap();
    std::fs::rename(&aside, &manifest).unwrap();
    let _up = up.unwrap();
    assert_eq!(restore_point(&w).await, point);
}

/// The node that holds a switch's restore point does not know of the switch, cut off from the app's
/// group and then while it installs a snapshot: it keeps the file, until it caught up and no switch
/// names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_is_behind_keeps_the_restore_points_it_took() {
    use calimero_node::component::{encode_entry, ComponentCmd};
    let mut w = upgradable().await;
    let leader = poll::found(poll::EVENTUALLY, "a leader", || w.c.app_leader(&w.app)).await;
    let at = (leader + 1) % 3;
    let on = alice_on(&w, at).await;
    let dir = data_dir(&w, at).join(calimero_node::node::RESTORE_POINTS_DIR);
    let group = group_of(&w, at);
    let mut points: Vec<RestorePointFile> = Vec::new();
    for i in 0..2 {
        let _file = put(&w, &[i; 10]).await;
        let refused = json!({ "version": "1.1.0", "migrate": "none" });
        let _e = upgrade_as(&mut w, &on, refused).await.unwrap_err();
        let names = std::fs::read_dir(dir.join(&w.app)).unwrap();
        let mut names = names.map(|f| f.unwrap().file_name().into_string().unwrap());
        let new = names.find(|n| {
            !n.ends_with(calimero_node::backup::MANIFEST_SUFFIX)
                && points.iter().all(|p| p.source.name != *n)
        });
        let source = json!({ "name": new.unwrap(), "sha256": "", "index": 1 });
        let of = json!({ "node": node(&w, at).config.node_id, "group": group, "source": source });
        points.push(typed(of));
    }
    let [point, unnamed] = &points[..] else {
        panic!("{points:?}")
    };

    calimero_node::testing::hold_raft(&w.c.urls[at], group, true);
    let bundle = node(&w, leader).sys(|s| {
        let release = &s.packages.records[egress::PACKAGE].versions["1.1.0"];
        release.app_parts()[""].clone()
    });
    let leads = node(&w, leader).hosted(&w.app).unwrap();
    let switch = |m: &calimero_node::app::AppMachine, _: u64| {
        calimero_log::Proposal::Append(encode_entry(&ComponentCmd::Upgrade {
            bundle: bundle.clone(),
            compute_bundle: None,
            job_delivery: None,
            base_index: m.state.last_index,
            restore_point: Some(point.clone()),
            ts_ms: 1,
        }))
    };
    let switched = leads.propose(switch, calimero_log::testing::soon());
    let index = switched.await.unwrap().index;
    assert!(stays(&w, point, 0.1).await, "cut off");

    for i in [leader, (leader + 2) % 3] {
        common::cut_log(&*node(&w, i).hosted(&w.app).unwrap(), index).await;
    }
    let behind = Arc::clone(node(&w, at));
    let copy = behind.hosted(&w.app).unwrap();
    let stop_reading = common::read_until_told(Arc::clone(&copy));
    calimero_node::testing::hold_raft(&w.c.urls[at], group, false);
    poll::until(poll::EVENTUALLY, "it installs", || copy.installing()).await;
    assert!(stays(&w, point, 0.1).await, "installing");
    stop_reading();

    poll::until(poll::EVENTUALLY, "it caught up", || {
        (behind.hosted(&w.app)).is_some_and(|g| g.applied() >= index)
    })
    .await;
    assert!(!stays(&w, unnamed, 0.1).await, "no switch names it");
    assert!(stays(&w, point, 7.9).await, "the switch names it");
    assert!(!stays(&w, point, 8.1).await);
}

/// A restore point only the organization's own group names yet, where root's mirror has an earlier
/// upgrade to the same code: neither newer ones nor the sweep drop it, nor does a node that reads
/// the organization from its leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_root_does_not_know_of_yet_is_kept() {
    let mut w = upgradable_in(common::Cluster::start(1).await).await;
    release(&w, "1.2.0").await;
    let mut wasm = common::component("fixture-files").to_vec();
    wasm.extend_from_slice(&[0, 6, 5]);
    wasm.extend_from_slice(b"1.1.0");
    release_of(&w, "1.3.0", &wasm).await;
    let on = alice_on(&w, 0).await;
    let _up = upgrade(&mut w, &on).await.unwrap();
    let at = Arc::clone(node(&w, 0));
    let mirrored = |at: &Node| at.sys(|s| s.apps.records[&w.app].restore_point.clone());
    let _first = poll::found(poll::EVENTUALLY, "root knows of it", || mirrored(&at)).await;
    calimero_node::testing::hold_mirror(&at.config.public_url, true);
    for version in ["1.2.0", "1.3.0"] {
        let _file = put(&w, version.as_bytes()).await;
        let up = upgrade_as(&mut w, &on, json!({ "version": version })).await;
        let _up = up.unwrap();
    }
    let named = |s: &calimero_node::system::SystemState| {
        let point = s.apps.records[&w.app].restore_point.clone();
        point.and_then(|p| p.file).unwrap()
    };
    let point = at.sys_org(&w.org, named);
    let mirror = at.sys(named);
    assert_ne!(mirror, point, "root knows of it already");
    for i in 0..5 {
        let _file = put(&w, &[i; 10]).await;
        let refused = json!({ "version": "1.2.0", "migrate": "none" });
        let _e = upgrade_as(&mut w, &on, refused).await.unwrap_err();
    }
    assert!(manifest_of(&w, &point).exists(), "beside newer ones");
    assert!(stays(&w, &point, 8.1).await, "kept from its record on");
    at.read_org_remotely(&w.org, true);
    assert!(stays(&w, &point, 0.1).await, "read from the leader");
    calimero_node::testing::hold_mirror(&at.config.public_url, false);
}
