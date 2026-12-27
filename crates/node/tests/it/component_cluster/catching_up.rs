//! Requests through a replica that takes a newer copy of an app over go on to another one, and
//! nothing on its node waits for it
//! ([Forwards are bounded](https://calimero-network.github.io/core/protocol/write-path/#forwards-are-bounded)).

use std::path::PathBuf;

use calimero_node::app::{AppMachine, Status};
use calimero_node::error::ApiError;
use calimero_node::node::{CallRequest, Node, PeerBlobs, ViewRequest};
use calimero_node::recovery_disk;
use calimero_node::system::BackupHolder;
use calimero_node::types::Caller;
use futures_util::StreamExt;

use crate::harness::poll::{self, EVENTUALLY};

use super::joining::{
    account, at_once, command, create, cut_log, no_pass_waits, node, operator_upgrades,
    read_until_told, set_recovery_key, shared_node, signed_in,
};
use super::*;

/// Longer than two rounds of a node's timers, compute runs and upload sessions.
const ROUNDS: Duration = Duration::from_secs(2);

/// An app on three nodes: its leader and a follower.
struct World {
    c: Cluster,
    clients: Vec<Client>,
    app: String,
    leader: usize,
    follower: usize,
}

impl World {
    async fn start() -> Self {
        let (c, clients, _pk) = signed_in(3).await;
        let app = create(&clients[0], json!({})).await;
        Self::of(c, clients, app).await
    }

    async fn of(c: Cluster, clients: Vec<Client>, app: String) -> Self {
        for i in 0..3 {
            poll::until(EVENTUALLY, "every replica has its copy", || {
                node(&c, i).hosted(&app).is_some()
            })
            .await;
        }
        let leader = c.app_leader(&app).unwrap();
        Self {
            follower: (leader + 1) % 3,
            c,
            clients,
            app,
            leader,
        }
    }

    fn node(&self, i: usize) -> &Node {
        node(&self.c, i)
    }

    fn group(&self, i: usize) -> Arc<calimero_log::Group<AppMachine>> {
        self.node(i).hosted_even_empty(&self.app).unwrap()
    }

    /// The follower misses three writes that only a snapshot has. Answers the newest one's index.
    async fn fall_behind(&self) -> u64 {
        let g = self.group(self.follower);
        calimero_node::testing::hold_raft(&self.c.urls[self.follower], g.id(), true);
        for i in 0..3 {
            let value = format!("missed {i}");
            (set(&self.clients[self.leader], &self.app, &value).await).unwrap();
        }
        let holders = (0..3).filter(|i| *i != self.follower);
        cut_log(&self.c, &self.app, holders).await
    }

    fn view(&self, strong: bool, min_index: u64, caller: &Caller) -> ViewRequest {
        let args = json!({ "key": "k" });
        ViewRequest {
            strong,
            min_index,
            ..ViewRequest::new(self.app.clone(), "get".into(), args, caller.clone())
        }
    }
}

/// A follower that fell behind and gets the leader's snapshot: from the moment the snapshot takes
/// the place of its copy, which a reader holds up here, a write, views and a command through it
/// are answered by another replica, and it refuses at once what a peer passed on to it. No other
/// node leads or votes than before, and once the install ends it answers itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_passes_requests_on_while_it_installs_a_snapshot() {
    let w = World::start().await;
    let (at, g) = (shared_node(&w.c, w.follower), w.group(w.follower));
    let caller = account(&w.clients[0]).await;
    let url = &w.c.urls[w.follower];

    let through = w.fall_behind().await;
    let stop_reading = read_until_told(Arc::clone(&g));
    calimero_node::testing::hold_raft(url, g.id(), false);
    poll::until(EVENTUALLY, "the snapshot takes the copy's place", || {
        g.installing()
    })
    .await;
    let roles = || {
        let s = w.group(w.leader).status();
        (s.leader, s.term, s.voters, s.learners)
    };
    let before = roles();

    let args = json!({ "key": "k", "value": "during" });
    let write = CallRequest::new(w.app.clone(), "set".into(), args, caller.clone());
    let (n, req) = (Arc::clone(&at), write.clone());
    let ran = at_once("a write", async move { n.call_component(&req).await });
    let ran = ran.await.unwrap();
    assert_eq!(ran.status, Status::Ok, "{:?}", ran.error);
    for (strong, min_index) in [(true, 0), (false, ran.index), (false, 0)] {
        let (n, view) = (Arc::clone(&at), w.view(strong, min_index, &caller));
        let read = at_once("a view", async move { n.view(&view).await });
        let read = read.await.unwrap();
        // Without either, whatever the replica it reaches holds.
        if strong || min_index > 0 {
            assert_eq!(read.result, json!("during"), "strong {strong}");
        }
    }
    let command = command(&w.app);
    let (n, req) = (Arc::clone(&at), command.clone());
    let ran = at_once("a command", async move { n.call(&req).await });
    let ran = ran.await.unwrap();
    assert_eq!(ran.status, Status::Ok, "{:?}", ran.error);

    let of_app = json!({ "app": w.app });
    let body = |v: &ViewRequest| serde_json::to_value(v).unwrap();
    for (path, body) in [
        ("internal/storage", of_app.clone()),
        ("internal/last-write", of_app.clone()),
        ("internal/xcalls", of_app),
        ("internal/view", body(&w.view(true, 0, &caller))),
        ("internal/view", body(&w.view(false, 0, &caller))),
        ("internal/call", serde_json::to_value(&command).unwrap()),
        ("internal/call", serde_json::to_value(&write).unwrap()),
    ] {
        // A wait for the install, held up until below, outlasts the request.
        let asked = w.node(w.leader).peer_forward(url, path, &body);
        let refused = asked.await.unwrap_err().downcast::<ApiError>().unwrap();
        let why = (refused.status, refused.code.as_str());
        assert_eq!(why, (503, "UNAVAILABLE"), "{path}");
    }
    assert!(g.installing(), "the install ended before the requests");
    assert_eq!(roles(), before);

    stop_reading();
    poll::until(EVENTUALLY, "the replica answers from its new copy", || {
        at.hosted(&w.app).is_some() && g.applied() > through
    })
    .await;
    let read = at.view(&w.view(true, 0, &caller)).await.unwrap();
    assert_eq!(read.result, json!("during"));
}

/// A strong view that waits for its read index as the install begins does not wait for the
/// install: another replica answers it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_under_way_does_not_wait_for_an_install_that_begins() {
    let w = World::start().await;
    let (at, g) = (shared_node(&w.c, w.follower), w.group(w.follower));
    set(&w.clients[0], &w.app, "v").await.unwrap();
    let caller = account(&w.clients[0]).await;
    let (url, leads) = (&w.c.urls[w.follower], &w.c.urls[w.leader]);
    let round = Duration::from_millis(1500);
    calimero_node::testing::mislead_read_rounds(url, Some((leads, round)));
    let view = w.view(true, 0, &caller);
    let read = tokio::spawn(async move { at.view(&view).await });
    tokio::time::sleep(round / 3).await;
    let _installing = g.hold_state();
    let read = at_once("the view", read).await.unwrap();
    calimero_node::testing::mislead_read_rounds(url, None);
    assert_eq!(read.unwrap().result, json!("v"));
}

/// What a node does for all its apps goes on while one of its replicas, a follower or the leader,
/// installs a newer copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_pass_waits_for_a_replica_that_takes_a_newer_copy_over() {
    let c = Cluster::start_with(3, operator_upgrades).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = create(&alice, json!({})).await;
    set_recovery_key(&c).await;
    let w = World::of(c, vec![alice], app).await;
    for i in [w.follower, w.leader] {
        no_pass_waits(&w.c, i, &w.app).await;
    }
}

/// A segment on the recovery disk of an app whose replica installs a newer copy stays however old
/// it is, when another app of the holder is written and the holder's directory is pruned.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_installing_apps_old_segments_stay_on_the_recovery_disk() {
    let c = Cluster::start_with(3, operator_upgrades).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let installing = create(&alice, json!({})).await;
    set_recovery_key(&c).await;
    let other = create(&alice, json!({})).await;
    let w = World::of(c, vec![alice], installing).await;
    set(&w.clients[0], &other, "v").await.unwrap();
    let node = shared_node(&w.c, w.follower);
    poll::until(EVENTUALLY, "the other app is here", || {
        node.hosted(&other).is_some()
    })
    .await;

    let [kept, gone] = [w.app.as_str(), "deleted"].map(|app| old_segment(&node, app));
    let g = w.group(w.follower);
    let n = Arc::clone(&node);
    {
        let _installing = g.hold_state();
        let pass = async move { n.write_recovery().await.unwrap() };
        assert!(at_once("the recovery disk", pass).await.written > 0);
        assert!(kept.exists(), "the app may still list it");
        assert!(!gone.exists(), "no app here lists it");
    }
}

/// An app whose restore is under way keeps its old segments on the recovery disk of a node that is
/// no replica of it, when another app of the holder is written there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restoring_apps_old_segments_stay_on_every_recovery_disk() {
    let c = Cluster::start_with(4, operator_upgrades).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let restoring = create(&alice, json!({})).await;
    set_recovery_key(&c).await;
    let other = create(&alice, json!({})).await;
    let replicas = |app: &str| node(&c, 0).sys(|s| s.apps.records[app].replicas.clone());
    let (held, moved) = (replicas(&restoring), replicas(&other));
    let outside = (1..=4).find(|id| !held.contains(id)).unwrap();
    let here = shared_node(&c, outside as usize - 1);
    let sign = Some(&common::operator_sign as &calimero_client::OperatorSigner<'_>);
    if !moved.contains(&outside) {
        let leader = c.app_leader(&other).unwrap();
        let stay = moved.iter().filter(|id| **id != leader as u64 + 1).skip(1);
        let to: Vec<u64> = stay.copied().chain([leader as u64 + 1, outside]).collect();
        let ops = c.client(leader);
        ops.use_api_key("ops-secret").await;
        let set = (ops.ops()).set_replicas(&other, typed(json!(to)), sign);
        let _moved = set.await.unwrap();
    }
    poll::until(EVENTUALLY, "the other app is here", || {
        here.hosted(&other).is_some()
    })
    .await;

    // No replica takes the restored app's code, so the restore stops half way.
    let seed = c.app_leader(&restoring).unwrap();
    let _backup = node(&c, seed).backup_everything().await.unwrap();
    for i in 0..4 {
        node(&c, i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let ops = c.client(seed);
    ops.use_api_key("ops-secret").await;
    let newest = common::newest_backup(node(&c, seed), &restoring);
    let restored = (ops
        .ops()
        .restore(&restoring, Some(&newest), None, None, sign))
    .await;
    let _stopped = restored.expect_err("the restore ended");
    poll::until(EVENTUALLY, "the restore is known here", || {
        here.sys(|s| s.apps.records[&restoring].restore.is_some())
    })
    .await;
    assert!(!here.sys(|s| s.apps.records[&restoring].replicas.contains(&outside)));

    let [kept, gone] = [restoring.as_str(), "deleted"].map(|app| old_segment(&here, app));
    assert!(here.write_recovery().await.unwrap().written > 0);
    assert!(kept.exists(), "the app's file may list it");
    assert!(!gone.exists(), "no app lists it");
}

/// Puts a segment of `app` that no app lists on the recovery disk of `node`, written a month ago.
fn old_segment(node: &Node, app: &str) -> PathBuf {
    let disk = node.config.recovery_dir.clone().unwrap();
    let at = recovery_disk::holder_dir(&disk, &BackupHolder::Operator);
    std::fs::create_dir_all(&at).unwrap();
    let path = at.join(format!("seg-{app}.{}", "0".repeat(64)));
    let old = std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
    let made = std::fs::File::create(&path).and_then(|f| f.set_modified(old));
    made.unwrap();
    path
}

/// An app that did not start on a node, because its state could not be read, keeps its old segments
/// on the recovery disk when another app of the holder is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_old_segments_of_an_app_that_did_not_start_stay() {
    let c = Cluster::start_with(3, operator_upgrades).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let unread = create(&alice, json!({})).await;
    set_recovery_key(&c).await;
    let other = create(&alice, json!({})).await;
    let mut w = World::of(c, vec![alice], unread).await;
    let (group, i) = (w.group(w.follower).id(), w.follower);
    let dir = w.c.configs[i].data_dir.clone();
    calimero_log::testing::fail_state_reads(&dir, group);
    w.c.restart(i, |_| {}).await;
    let node = shared_node(&w.c, i);
    poll::until(EVENTUALLY, "the other app is here", || {
        node.hosted(&other).is_some()
    })
    .await;
    assert!(node.hosted_even_empty(&w.app).is_none(), "it started");

    let [kept, gone] = [w.app.as_str(), "deleted"].map(|app| old_segment(&node, app));
    let pass = node.write_recovery().await.unwrap();
    assert!(pass.written > 0);
    assert!(kept.exists(), "the app may still list it");
    assert!(!gone.exists(), "no app here lists it");
    calimero_log::testing::heal_state_reads(&dir, group);
}

/// An app that never started holds up no other app's pruning.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_never_started_keeps_no_other_apps_segments() {
    let c = Cluster::start_with(3, operator_upgrades).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = create(&alice, json!({})).await;
    set_recovery_key(&c).await;
    let w = World::of(c, vec![alice], app).await;
    for (i, url) in w.c.urls.iter().enumerate() {
        calimero_node::testing::slow_prepares(url, Duration::from_secs(60));
        w.node(i).set_app_start_wait(Duration::from_millis(500));
    }
    // The same module under another custom section, which no node has prepared.
    let mut module = kv_wasm();
    module.extend_from_slice(&[0, 4, 3, b'v', b'1', b'2']);
    let bundle = (w.clients[0].packages().bundle_put(module).await).unwrap();
    let body = json!({ "name": "kv", "bundle": bundle.hash });
    let _not_started = w.clients[0].apps().create(typed(body)).await;
    let other = |s: &calimero_node::system::SystemState| {
        s.apps.records.keys().find(|a| **a != w.app).cloned()
    };
    let empty = w.node(0).sys(other).unwrap();
    let leader = poll::found(EVENTUALLY, "the app's leader", || w.c.app_leader(&empty)).await;
    let node = shared_node(&w.c, (leader + 1) % 3);
    poll::until(EVENTUALLY, "the app is here, without a state", || {
        node.hosted_even_empty(&empty).is_some()
    })
    .await;
    assert!(node.hosted(&empty).is_none(), "it started");

    let gone = old_segment(&node, "deleted");
    let pass = node.write_recovery().await.unwrap();
    assert!(pass.written > 0);
    assert!(!gone.exists(), "no app here lists it");
}

/// A recovery file written right after an install, before the snapshot's own file is recorded, is of
/// the newer copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_recovery_file_right_after_an_install_is_of_the_newer_copy() {
    let c = Cluster::start_with(3, operator_upgrades).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let app = create(&alice, json!({})).await;
    set_recovery_key(&c).await;
    let mut clients = vec![alice];
    for i in 1..3 {
        let client = c.client(i);
        let _s = client.sign_in(&mut pk).await.unwrap();
        clients.push(client);
    }
    let w = World::of(c, clients, app).await;
    let (node, g) = (shared_node(&w.c, w.follower), w.group(w.follower));
    assert!(node.write_recovery().await.unwrap().written > 0);
    let through = w.fall_behind().await;

    // The record of the snapshot's file is the first of the group's synced writes in an install.
    let dir = &w.c.configs[w.follower].data_dir;
    calimero_log::testing::slow_synced_writes(dir, g.id(), Duration::from_secs(3));
    calimero_node::testing::hold_raft(&w.c.urls[w.follower], g.id(), false);
    poll::until(EVENTUALLY, "the state can be read, its file not", || {
        g.read_local(|_, applied| applied) >= through
    })
    .await;
    assert!(g.applied() < through, "the install ended");
    let _pass = node.write_recovery().await.unwrap();
    let disk = node.config.recovery_dir.clone().unwrap();
    let at = recovery_disk::holder_dir(&disk, &BackupHolder::Operator);
    let files = recovery_disk::files_of(&at, &format!("app-{}.", w.app)).unwrap();
    let newest = files.last().unwrap().file_name().unwrap().to_string_lossy();
    let index: u64 = newest.split('.').nth(1).unwrap().parse().unwrap();
    assert!(index >= through, "{newest} is older than {through}");
    calimero_log::testing::heal_synced_writes(dir, g.id());
}

/// A backup of everything takes an app whose replica installs a newer copy last, once that ended.
/// When it does not end in time the backup fails naming the app, with every other app written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_waits_for_an_install() {
    let w = World::start().await;
    let node = shared_node(&w.c, w.follower);
    let mut others = Vec::new();
    for _ in 0..3 {
        let other = create(&w.clients[0], json!({})).await;
        poll::until(EVENTUALLY, "the other app is here", || {
            node.hosted(&other).is_some()
        })
        .await;
        others.push(other);
    }
    let written = |app: &str| {
        let dir = node.config.backup_dir.clone().unwrap().join(app);
        std::fs::read_dir(dir).map_or(0, Iterator::count)
    };
    let g = w.group(w.follower);
    let n = Arc::clone(&node);
    let backup = {
        let _installing = g.hold_state();
        let backup = tokio::spawn(async move { n.backup_everything().await });
        poll::until(EVENTUALLY, "the other apps are backed up", || {
            others.iter().all(|a| written(a) > 0)
        })
        .await;
        assert!(!backup.is_finished(), "it left the app out");
        backup
    };
    let report = backup.await.unwrap().unwrap();
    assert!(report.backed_up.contains(&w.app), "{report:?}");

    node.set_request_wait(Duration::from_millis(500));
    let other = &others[0];
    let before = written(other);
    set(&w.clients[0], other, "later").await.unwrap();
    let index = w.c.applied_on(w.c.app_leader(other).unwrap(), other);
    poll::until(EVENTUALLY, "the other app's write is here", || {
        w.c.applied_on(w.follower, other) >= index
    })
    .await;
    let _installing = g.hold_state();
    let n = Arc::clone(&node);
    let backup = async move { n.backup_everything().await };
    let failed = at_once("the backup", backup).await.unwrap_err();
    assert!(failed.to_string().contains(&w.app), "{failed:#}");
    assert!(written(other) > before, "the other app was not written");
}

/// A backup does not wait for the install of an app that was deleted meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_waits_for_no_app_that_is_gone() {
    let w = World::start().await;
    let node = shared_node(&w.c, w.follower);
    let g = w.group(w.follower);
    let installing = g.hold_state();
    let n = Arc::clone(&node);
    let backup = tokio::spawn(async move { n.backup_everything().await.unwrap() });
    let dir = node.config.backup_dir.clone().unwrap();
    poll::until(EVENTUALLY, "the system is backed up", || {
        dir.join(calimero_node::backup::SYSTEM).exists()
    })
    .await;
    let _deleted = w.clients[w.leader].apps().delete(&w.app).await.unwrap();
    let report = at_once("the backup", async move { backup.await.unwrap() }).await;
    assert_eq!(report.skipped, std::slice::from_ref(&w.app));
    drop(installing);
}

/// A backup does not wait for a replica that left with its state unread, though the app is back in
/// the same group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_waits_for_no_replica_that_was_replaced() {
    let (c, clients, _pk) = signed_in(4).await;
    let app = &create(&clients[0], json!({})).await;
    let replicas = node(&c, 0).sys(|s| s.apps.records[app].replicas.clone());
    let leader = c.app_leader(app).unwrap();
    let mut others = replicas.iter().filter(|id| **id != leader as u64 + 1);
    let leaving = *others.next().unwrap();
    let spare = (1..=4).find(|id| !replicas.contains(id)).unwrap();
    let node = shared_node(&c, leaving as usize - 1);
    let g = poll::found(EVENTUALLY, "the replica's copy", || node.hosted(app)).await;
    let dir = node.config.data_dir.clone();
    calimero_log::testing::fail_state_reads(&dir, g.id());
    calimero_log::testing::fail_applies(&dir, g.id(), 1);
    set(&clients[leader], app, "v").await.unwrap();
    poll::until(EVENTUALLY, "the state is unread", || g.installing()).await;

    let backups = node.config.backup_dir.clone().unwrap();
    calimero_node::testing::hold_backups(&backups);
    let n = Arc::clone(&node);
    let backup = tokio::spawn(async move { n.backup_everything().await.unwrap() });
    poll::until(EVENTUALLY, "the backup has its list", || {
        calimero_node::testing::backup_held(&backups)
    })
    .await;
    let ops = c.client(leader);
    ops.use_api_key("ops-secret").await;
    let stay = replicas.iter().filter(|id| **id != leaving);
    let without: Vec<u64> = stay.copied().chain([spare]).collect();
    let sign = Some(&common::operator_sign as &calimero_client::OperatorSigner<'_>);
    let left = (ops.ops()).set_replicas(app, typed(json!(without)), sign);
    let _left = left.await.unwrap();
    poll::until(EVENTUALLY, "the replica left", || {
        node.hosted_even_empty(app).is_none()
    })
    .await;
    calimero_log::testing::heal_state_reads(&dir, g.id());
    let back = (ops.ops()).set_replicas(app, typed(json!(replicas)), sign);
    let _back = back.await.unwrap();
    let again = poll::found(EVENTUALLY, "the app is back", || node.hosted(app)).await;
    assert_eq!(again.id(), g.id());
    assert!(g.installing(), "the replica that left is unread as before");

    calimero_node::testing::release_backups(&backups);
    let report = at_once("the backup", async move { backup.await.unwrap() }).await;
    assert_eq!(report.skipped, std::slice::from_ref(app));
}

/// A change noticed as an install begins is not lost to a watched view: it runs once the install
/// ends. A watch added meanwhile is refused for now.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_watched_view_runs_after_the_install() {
    let w = World::start().await;
    let g = w.group(w.follower);
    let (through, args) = (&w.clients[w.follower], json!({ "key": "k" }));
    let mut s = through.watch_stream(&w.app, None).await.unwrap();
    let holder = format!("{}.", w.follower + 1);
    assert!(s.id.starts_with(&holder), "{} is not here", s.id);
    let interval = u64::try_from(ROUNDS.as_millis()).unwrap();
    let watched = through.add_watch(&w.app, &s.id, "get", args, Some(interval));
    let _watch = watched.await.unwrap();
    let writer = &w.clients[w.leader];
    set(writer, &w.app, "first").await.unwrap();
    let mut next = async || {
        let frame = tokio::time::timeout(EVENTUALLY, s.frames.next()).await;
        let (_id, _kind, data) = frame.expect("no frame came").unwrap();
        data["answer"].clone()
    };
    assert_eq!(next().await, json!("first"));
    // Its interval has begun: the next run waits for its end, when the install is under way.
    set(writer, &w.app, "second").await.unwrap();
    let applied = w.group(w.leader).applied();
    assert!(g.wait_applied(applied, EVENTUALLY).await);
    {
        let _installing = g.hold_state();
        let other = through.add_watch(&w.app, &s.id, "get", json!({ "key": "o" }), None);
        let e = other.await.expect_err("a watch of a state none can read");
        assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
        assert!(
            e.to_string().contains("no copy of the app to read now"),
            "{e}"
        );
        tokio::time::sleep(ROUNDS * 2).await;
    }
    assert_eq!(next().await, json!("second"));
}

/// A leader elected while it still installs leads as any other: a move is judged by it, and an
/// upload it took lives on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_that_installs_keeps_its_moves_and_uploads() {
    let w = World::start().await;
    let (at, g) = (w.node(w.leader), w.group(w.leader));
    let url = &w.c.urls[w.leader];
    let me = w.clients[0].auth().me().await.unwrap().account_id;
    let from = w.node(w.follower);
    let begin = format!("internal/upload-begin-body/{}/{me}/9", w.app);
    let begun = from.peer_forward(url, &begin, &json!({})).await.unwrap();
    let upload = begun["uploadId"].as_str().unwrap();
    let ops = w.c.client(w.leader);
    ops.use_api_key("ops-secret").await;
    let replicas = at.sys(|s| s.apps.records[&w.app].replicas.clone());
    {
        let _installing = g.hold_state();
        let app = w.app.clone();
        let same = at_once("the move", async move {
            let to = typed(json!(replicas));
            (ops.ops()
                .set_replicas(&app, to, Some(&common::operator_sign)))
            .await
        });
        let moved = wire(same.await.unwrap());
        assert_eq!(moved["unchanged"], true, "{moved}");
        tokio::time::sleep(ROUNDS).await;
        // Whether the app holds the bodies its budget counts cannot be read now.
        let another = from.peer_forward(url, &begin, &json!({})).await;
        let e = another.unwrap_err().downcast::<ApiError>().unwrap();
        assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"));
    }
    let complete = format!("internal/upload/{}/{me}/{upload}/complete", w.app);
    let done = from.peer_forward(url, &complete, &json!({})).await;
    let e = done.unwrap_err().downcast::<ApiError>().unwrap();
    assert_ne!(e.status, 404, "the upload is gone: {}", e.message);
}
