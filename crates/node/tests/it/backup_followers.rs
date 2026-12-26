//! A follower that is up to date backs an app up, and its leader only while no backup of that
//! follower comes
//! ([who backs an app up](https://calimero-network.github.io/core/protocol/operator/#who-backs-an-app-up)).

#![allow(clippy::disallowed_methods, reason = "a test may block its thread")]

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use calimero_client::{Client, Policy};
use calimero_node::backup::BackupReport;
use calimero_node::node::{Node, SEGMENT_GRACE};
use calimero_node::system::cluster_version::Feature;
use calimero_node::{backup, testing, Config};
use serde_json::{json, Value};
use tokio::task::JoinHandle;

use crate::backup_dropped_groups::{nodes, tenant_leaders_back_up, Nodes};
use crate::common::egress::{applied_everywhere, file_bytes, open_with, World};
use crate::common::sha256_hex;
use crate::harness::poll::{found, until, EVENTUALLY};
use crate::harness::{kv_wasm, signed_up, typed, wire, Cluster};

/// Three nodes and an app; `leader` and `writer` are places in `nodes`.
struct App {
    c: Cluster,
    nodes: Nodes,
    alice: Client,
    id: String,
    leader: usize,
    writer: usize,
}

fn quick(config: &mut Config) {
    config.read_wait = Duration::from_millis(500);
}

/// A client of `node` with its operator's token.
async fn ops(node: &Node) -> Client {
    let policy = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    let ops = Client::connect(&node.config.public_url, policy).unwrap();
    ops.use_api_key("ops-secret").await;
    ops
}

async fn status(node: &Node, app: &str) -> Value {
    let ops = ops(node).await;
    let status = wire(ops.ops().status(None, None).await.unwrap());
    let items = status["items"].as_array().unwrap();
    items.iter().find(|i| i["app"] == app).unwrap().clone()
}

fn leader(nodes: &Nodes, app: &str) -> Option<usize> {
    let leads = |n: &Arc<Node>| n.hosted(app).is_some_and(|g| g.status().is_leader);
    nodes.iter().position(leads)
}

/// The places of the app's leader and of the node that backs it up, as its leader says.
async fn roles(nodes: &Nodes, app: &str) -> (usize, usize) {
    let leader = found(EVENTUALLY, "the app has a leader", || leader(nodes, app)).await;
    let by = status(&nodes[leader], app).await["backedUpBy"]
        .as_u64()
        .unwrap();
    (leader, usize::try_from(by).unwrap() - 1)
}

impl App {
    async fn new(configure: impl Fn(&mut Config)) -> Self {
        Self::written_by(configure, |_| true).await
    }

    /// An app whose backups the node at a place `writer` takes is to write.
    async fn written_by(configure: impl Fn(&mut Config), writer: impl Fn(usize) -> bool) -> Self {
        let c = Cluster::start_dense_with(3, |config| {
            quick(config);
            configure(config);
        })
        .await;
        let (alice, _pk) = signed_up(&c, 0, "alice").await;
        let _org = crate::harness::home_org(&alice).await;
        let nodes = nodes(&c);
        tenant_leaders_back_up(&nodes).await;
        let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
        for i in 0..30 {
            let kv = json!({ "name": format!("kv{i}"), "bundle": &bundle });
            let id = alice.apps().create(typed(kv)).await.unwrap().app_id;
            let (leader, by) = roles(&nodes, &id).await;
            if writer(by) {
                let app = Self {
                    c,
                    nodes,
                    alice,
                    id,
                    leader,
                    writer: by,
                };
                app.write("first").await;
                return app;
            }
        }
        panic!("no app written by such a node");
    }

    async fn set(&self, value: &str) -> u64 {
        let args = json!({ "key": "a", "value": value });
        let apps = self.alice.apps();
        let set = apps.call(&self.id, "set", Some(args), None, None, None);
        set.await.unwrap().index
    }

    /// A write every node applied.
    async fn write(&self, value: &str) {
        let index = self.set(value).await;
        until(EVENTUALLY, "every node applied the write", || {
            let applied = |n: &Arc<Node>| n.hosted(&self.id).is_none_or(|g| g.applied() >= index);
            self.nodes.iter().all(applied)
        })
        .await;
    }

    fn dir(&self, at: usize) -> PathBuf {
        let dir = self.nodes[at].config.backup_dir.clone().unwrap();
        dir.join(&self.id)
    }

    fn backups(&self, at: usize) -> usize {
        std::fs::read_dir(self.dir(at)).map_or(0, |d| {
            let names = d.map(|e| e.unwrap().file_name().into_string().unwrap());
            names.filter(|n| n.ends_with(".snap")).count()
        })
    }

    /// Whether the node's own backup takes the app.
    async fn backs_up(&self, at: usize) -> bool {
        let report = self.nodes[at].backup().await.unwrap();
        report.backed_up.contains(&self.id)
    }

    /// `n` rounds of the leader asking the others for their digests and backups.
    async fn rounds(&self, n: usize) {
        for _ in 0..n {
            let _compared = self.nodes[self.leader].compare_digests().await;
        }
    }

    /// The leader backs the app up once a third round found no backup of what the first saw.
    async fn leader_stands_in(&self) {
        self.rounds(2).await;
        assert!(!self.backs_up(self.leader).await, "a backup may yet come");
        self.rounds(1).await;
        assert!(self.backs_up(self.leader).await);
        let me = self.nodes[self.leader].config.node_id;
        let said = status(&self.nodes[self.leader], &self.id).await;
        assert_eq!(said["backedUpBy"], me, "{said}");
        assert_eq!(said["newestBackup"]["node"], me, "{said}");
    }

    /// The writer's backup, held in `dir`, the app's, before it reads the state.
    async fn held_backup(&self, dir: &Path) -> JoinHandle<eyre::Result<BackupReport>> {
        testing::hold_backups(dir);
        let node = Arc::clone(&self.nodes[self.writer]);
        let held = tokio::spawn(async move { node.backup().await });
        until(EVENTUALLY, "the writer's backup began", || {
            testing::backup_held(dir)
        })
        .await;
        held
    }

    /// The index of the newest backup in every node's directory together.
    fn newest_of_all(&self) -> u64 {
        let store = tempfile::tempdir().unwrap();
        let all = store.path().join(&self.id);
        std::fs::create_dir(&all).unwrap();
        for dir in (0..3).filter_map(|at| std::fs::read_dir(self.dir(at)).ok()) {
            for file in dir.flatten() {
                if file.file_type().unwrap().is_file() {
                    let _n = std::fs::copy(file.path(), all.join(file.file_name())).unwrap();
                }
            }
        }
        let key = self.nodes[0].cluster_key();
        let newest = backup::find_newest(store.path(), key, &self.id, |_, _| true);
        newest.unwrap().index
    }

    /// The node every node names for the app's newest backup, with its index.
    async fn newest_named(&self) -> Option<(u64, u64)> {
        let mut named = Vec::new();
        for node in &self.nodes {
            let said = status(node, &self.id).await;
            let newest = said.get("newestBackup");
            named.push(newest.map(|b| (b["node"].as_u64().unwrap(), b["index"].as_u64().unwrap())));
        }
        assert!(named.iter().all(|n| *n == named[0]), "{named:?}");
        named[0]
    }

    fn applied(&self, at: usize) -> u64 {
        self.nodes[at].hosted(&self.id).unwrap().applied()
    }

    fn node_id(&self, at: usize) -> u64 {
        self.nodes[at].config.node_id
    }
}

/// Where a pass of `node` holds before it ends.
fn pass_end(node: &Node) -> PathBuf {
    let dir = node.config.backup_dir.clone().unwrap();
    dir.join(testing::PASS_END)
}

/// Backups are told apart by the second they were begun in.
async fn next_second() {
    tokio::time::sleep(Duration::from_millis(1100)).await;
}

async fn metrics(node: &Node) -> String {
    let ops = ops(node).await;
    ops.ops().metrics().await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_backs_an_app_up_and_its_leader_does_not() {
    let app = App::new(|_| {}).await;
    let writer = app.nodes[app.writer].config.node_id;
    assert_ne!(app.leader, app.writer);
    for value in ["second", "third"] {
        app.write(value).await;
        for at in 0..3 {
            assert_eq!(app.backs_up(at).await, at == app.writer, "node {at}");
        }
        app.rounds(1).await;
    }
    app.rounds(3).await;
    assert!(!app.backs_up(app.leader).await);
    assert_eq!((app.backups(app.leader), app.backups(app.writer)), (0, 2));

    // Every node says who wrote the newest backup, and when.
    let newest = status(&app.nodes[app.writer], &app.id).await;
    let (backup, group) = (&newest["backup"], &newest["status"]["group"]);
    assert_eq!(backup["good"], true, "{newest}");
    for at in 0..3 {
        let said = status(&app.nodes[at], &app.id).await;
        let want =
            json!({ "node": writer, "index": backup["index"], "writtenAt": backup["writtenAt"] });
        assert_eq!(said["newestBackup"], want, "node {at}: {said}");
        assert_eq!(said["backedUpBy"], writer, "node {at}: {said}");
        let text = metrics(&app.nodes[at]).await;
        let labels = format!("{{group=\"{group}\",node=\"{writer}\"}} ");
        assert!(text.contains(&format!("calimero_app_backup_writer{labels}1\n")));
        assert!(text.contains(&format!("calimero_app_backup_age_seconds{labels}")));
        assert!(text.contains("calimero_backups_stood_in 0\n"));
    }

    // A node that is no replica of the app is told nothing of its backups.
    let group = group.as_u64().unwrap();
    let told = |to| json!(app.nodes[app.writer].digests_for(to, &[group]))["backups"].clone();
    assert_eq!(told(9), Value::Null);
    let leader = app.nodes[app.leader].config.node_id;
    assert_eq!(told(leader)[group.to_string()]["node"], writer);

    // Asked for every group it holds, the leader backs the app up too.
    let all = app.nodes[app.leader].backup_everything().await.unwrap();
    assert!(all.backed_up.contains(&app.id), "{all:?}");
    let behind = all.behind.iter().any(|b| b.subject == app.id);
    assert!(!behind, "{all:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_leader_stands_in_for_a_writer_without_a_backup_directory() {
    let without = |config: &mut Config| {
        if config.node_id == 3 {
            config.backup_dir = None;
        }
    };
    let app = App::written_by(without, |at| at == 2).await;
    assert!(!app.backs_up(app.writer).await);
    app.leader_stands_in().await;
    let text = metrics(&app.nodes[app.leader]).await;
    assert!(text.contains("calimero_backups_stood_in 1\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_leader_stands_in_until_the_writers_directory_takes_backups_again() {
    let app = App::new(|_| {}).await;
    let dir = app.dir(app.writer);
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::fs::write(&dir, b"").unwrap();
    let e = app.nodes[app.writer].backup().await.unwrap_err();
    assert!(format!("{e:#}").contains(&app.id), "{e:#}");
    app.leader_stands_in().await;

    std::fs::remove_file(&dir).unwrap();
    app.write("second").await;
    assert!(app.backs_up(app.writer).await);
    app.rounds(1).await;
    assert!(!app.backs_up(app.leader).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_leader_stands_in_for_a_silent_writer_at_once_and_only_for_an_app_with_a_new_entry() {
    // The first node takes the writes.
    let mut app = App::written_by(|_| {}, |writer| writer != 0).await;
    assert!(app.backs_up(app.writer).await);
    app.rounds(1).await;
    assert!(!app.backs_up(app.leader).await);
    // The other two keep the majority, and with it the leader.
    app.c.stop(app.writer).await;
    app.rounds(3).await;
    assert!(!app.backs_up(app.leader).await);
    assert_eq!(app.backups(app.leader), 0);

    let index = app.set("second").await;
    until(EVENTUALLY, "the leader applied the write", || {
        app.applied(app.leader) >= index
    })
    .await;
    app.rounds(1).await;
    assert!(app.backs_up(app.leader).await);
}

/// A writer whose pass takes long and the leader in its place both back the app up: of the two
/// directories together it is clear which backup is the newest, also where the writer began first
/// and has the later state.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_leader_stands_in_for_a_slow_writer_and_both_backups_stay_clear() {
    let app = App::new(|_| {}).await;
    let dir = app.dir(app.writer);
    let slow = app.held_backup(&dir).await;
    next_second().await;
    app.leader_stands_in().await;
    app.rounds(1).await;
    app.write("second").await;
    testing::release_backups(&dir);
    let _report = slow.await.unwrap().unwrap();

    let applied = app.nodes[app.leader].hosted(&app.id).unwrap().applied();
    assert_eq!(app.newest_of_all(), applied);
}

/// A leader does not stand in for a writer whose pass is not over: it hears of each backup as soon as
/// that one is checked.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_is_told_before_the_pass_that_wrote_it_ends() {
    let app = App::new(|_| {}).await;
    let node = &app.nodes[app.writer];
    let end = pass_end(node);
    let held = app.held_backup(&end).await;
    app.rounds(3).await;
    assert!(!app.backs_up(app.leader).await);
    let said = status(&app.nodes[app.leader], &app.id).await;
    let written = node.hosted(&app.id).unwrap().applied();
    assert_eq!(said["newestBackup"]["node"], node.config.node_id, "{said}");
    assert_eq!(said["newestBackup"]["index"], written, "{said}");
    testing::release_backups(&end);
    let _report = held.await.unwrap().unwrap();
}

/// The writer asks nothing about an app with nothing to write while the leader's word is there, and
/// catches up first where that word names a later entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_writer_asks_about_an_idle_app_only_without_word_that_it_is_idle() {
    let app = App::new(|_| {}).await;
    let node = &app.nodes[app.writer];
    let asked = || node.app_read_rounds.load(Ordering::SeqCst);
    assert!(app.backs_up(app.writer).await);
    let before = asked();
    assert!(app.backs_up(app.writer).await);
    assert!(asked() > before, "no leader told it an index yet");

    // Every node, as others lead the apps made before this one.
    for n in &app.nodes {
        let _compared = n.compare_digests().await;
    }
    let before = asked();
    assert!(app.backs_up(app.writer).await);
    assert_eq!(asked(), before);

    let group = node.hosted(&app.id).unwrap();
    testing::hold_raft(&node.config.public_url, group.id(), true);
    let index = app.set("unseen").await;
    app.rounds(1).await;
    assert!(!app.backs_up(app.writer).await, "the leader is ahead");
    testing::hold_raft(&node.config.public_url, group.id(), false);
    until(EVENTUALLY, "the writer hears of the group", || {
        group.applied() >= index
    })
    .await;
    assert!(app.backs_up(app.writer).await);
    assert_eq!(app.backups(app.writer), 2);
}

/// The leader's word never lets a new state be written: the leader may have moved on since, and
/// backed up a later one in the writer's place.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_writer_with_a_new_state_asks_though_the_leaders_word_is_fresh() {
    let app = App::new(|_| {}).await;
    app.rounds(1).await;
    let node = &app.nodes[app.writer];
    let group = node.hosted(&app.id).unwrap().id();
    testing::hold_raft(&node.config.public_url, group, true);
    let _index = app.set("unseen").await;
    assert!(!app.backs_up(app.writer).await);
    assert_eq!(app.backups(app.writer), 0);
    testing::hold_raft(&node.config.public_url, group, false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_leader_stands_in_at_once_for_a_writer_it_knows_no_address_of() {
    let app = App::new(|_| {}).await;
    assert!(app.backs_up(app.writer).await);
    app.rounds(1).await;
    assert!(!app.backs_up(app.leader).await);
    let leader = &app.nodes[app.leader].config;
    testing::forget_address(&leader.public_url, app.nodes[app.writer].config.node_id);
    app.write("second").await;
    app.rounds(1).await;
    assert!(app.backs_up(app.leader).await);
}

/// The leader's backup stays the newest of all directories together when the writer, cut off after it
/// caught up, ends its own of an older state later.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_older_state_a_slow_writer_ends_later_does_not_count_as_newer() {
    let app = App::new(|_| {}).await;
    let node = &app.nodes[app.writer];
    let group = node.hosted(&app.id).unwrap().id();
    let dir = app.dir(app.writer);
    let slow = app.held_backup(&dir).await;
    testing::hold_raft(&node.config.public_url, group, true);
    let index = app.set("unseen").await;
    next_second().await;
    app.leader_stands_in().await;
    next_second().await;
    testing::release_backups(&dir);
    let report = slow.await.unwrap().unwrap();
    testing::hold_raft(&node.config.public_url, group, false);
    assert!(report.backed_up.contains(&app.id), "{report:?}");
    assert!(app.newest_of_all() >= index);
}

/// A follower whose copy of the app stopped says so, not that it is behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_whose_copy_stopped_writes_no_backup_and_says_so() {
    let app = App::new(|_| {}).await;
    let node = &app.nodes[app.writer];
    let group = node.hosted(&app.id).unwrap();
    calimero_log::testing::fail_applies(&node.config.data_dir, group.id(), u32::MAX);
    let _index = app.set("unseen").await;
    until(EVENTUALLY, "the follower's copy stops", || {
        group.stopped().is_some()
    })
    .await;
    assert!(!app.backs_up(app.writer).await);
    let said = status(node, &app.id).await;
    assert_eq!(said["backup"]["reason"], "stopped", "{said}");
    app.leader_stands_in().await;
}

/// No node goes on naming a backup that is gone from its directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_gone_from_its_directory_is_the_newest_on_no_node() {
    let app = App::new(|_| {}).await;
    assert!(app.backs_up(app.writer).await);
    app.rounds(2).await;
    let writer = app.nodes[app.writer].config.node_id;
    for node in &app.nodes {
        let said = status(node, &app.id).await;
        assert_eq!(said["newestBackup"]["node"], writer, "{said}");
    }
    let dir = app.dir(app.writer);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, b"").unwrap(); // it takes no other
    let _e = app.nodes[app.writer].backup().await.unwrap_err();
    app.rounds(2).await;
    for node in &app.nodes {
        let said = status(node, &app.id).await;
        assert_eq!(said.get("newestBackup"), None, "{said}");
    }
}

/// An election adds an entry to the log and changes nothing of the app: whoever leads, the backup
/// that holds all of it stays the newest, and no node writes another until the app changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_election_alone_makes_no_backup() {
    let mut app = App::new(|_| {}).await;
    assert!(app.backs_up(app.writer).await);
    let (first, third) = (app.writer, 3 - app.leader - app.writer);
    let written = Some((app.node_id(first), app.applied(first)));
    app.rounds(2).await; // the followers hear of it
    for to in [third, first] {
        let before = app.applied(to);
        lead(&app.nodes, &app.id, to).await;
        until(EVENTUALLY, "the election's entry is applied", || {
            (0..3).all(|at| app.applied(at) > before)
        })
        .await;
        (app.leader, app.writer) = roles(&app.nodes, &app.id).await;
        assert_eq!((app.leader, app.writer), (to, first));
        for _ in 0..4 {
            for at in 0..3 {
                assert_eq!(app.backs_up(at).await, at == first, "node {at}");
            }
            app.rounds(1).await;
        }
        assert_eq!([0, 1, 2].map(|at| app.backups(at)).iter().sum::<usize>(), 1);
        assert_eq!(app.newest_named().await, written);
        let said = status(&app.nodes[first], &app.id).await;
        assert_eq!(said["backup"]["good"], true, "{said}");
    }

    app.write("second").await;
    let (_leader, writer) = roles(&app.nodes, &app.id).await;
    assert_ne!(writer, first, "it leads the app");
    for at in 0..3 {
        assert_eq!(app.backs_up(at).await, at == writer, "node {at}");
    }
    assert_eq!(app.backups(writer), 1);
}

/// A backup whose node came to lead the app counts only while its directory has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leaders_own_backup_that_is_gone_spares_the_others_none() {
    let mut app = App::new(|_| {}).await;
    assert!(app.backs_up(app.writer).await);
    app.rounds(2).await;
    lead(&app.nodes, &app.id, app.writer).await;
    (app.leader, app.writer) = roles(&app.nodes, &app.id).await;
    let dir = app.dir(app.leader);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, b"").unwrap(); // it takes no other
    let _e = app.nodes[app.leader].backup().await.unwrap_err();
    app.rounds(2).await;
    assert_eq!(app.newest_named().await, None);
    let (leader, writer) = roles(&app.nodes, &app.id).await;
    assert_ne!(leader, writer);
    assert!(app.backs_up(writer).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_good_backup_stays_the_newest_while_its_node_cannot_write_another() {
    let app = App::new(|_| {}).await;
    assert!(app.backs_up(app.writer).await);
    let written = Some((app.node_id(app.writer), app.applied(app.writer)));
    let node = &app.nodes[app.writer];
    let group = node.hosted(&app.id).unwrap().id();
    testing::hold_raft(&node.config.public_url, group, true);
    let _index = app.set("unseen").await;
    assert!(!app.backs_up(app.writer).await);
    app.rounds(2).await;
    assert_eq!(app.newest_named().await, written);

    // Not while the cluster key's copy beside it does not open.
    let keys = app.dir(app.writer).with_file_name(backup::KEYS);
    let copy = (std::fs::read_dir(keys).unwrap().next().unwrap().unwrap()).path();
    std::fs::write(&copy, b"damaged").unwrap();
    let _e = app.nodes[app.writer].backup().await.unwrap_err();
    app.rounds(2).await;
    assert_eq!(app.newest_named().await, None);
    std::fs::remove_file(copy).unwrap();
    assert!(!app.backs_up(app.writer).await);
    app.rounds(2).await;
    assert_eq!(app.newest_named().await, written);

    // One at a higher index that does not read: nothing says which is the newest.
    let above = backup::file_name(u64::MAX, group, "above") + backup::MANIFEST_SUFFIX;
    std::fs::write(app.dir(app.writer).join(above), b"").unwrap();
    assert!(!app.backs_up(app.writer).await);
    app.rounds(2).await;
    assert_eq!(app.newest_named().await, None);
    testing::hold_raft(&node.config.public_url, group, false);
}

/// A leader the others replaced while it was cut off from them writes no older state after theirs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_cut_off_from_the_others_does_not_stand_in() {
    let mut app = App::new(|_| {}).await;
    if app.leader == 0 {
        // The writes below go through node 0.
        lead(&app.nodes, &app.id, 1).await;
        (app.leader, app.writer) = roles(&app.nodes, &app.id).await;
    }
    let old = &app.nodes[app.leader];
    let group = old.hosted(&app.id).unwrap().id();
    testing::silence_raft(&old.config.public_url, group, true);
    for at in (0..3).filter(|at| *at != app.leader) {
        let url = &app.nodes[at].config.public_url;
        testing::hold_raft_from(url, old.config.node_id, true);
    }
    let leads = |at: usize| app.nodes[at].hosted(&app.id).unwrap().status().is_leader;
    let new = found(EVENTUALLY, "the others elect one of them", || {
        (0..3).find(|at| *at != app.leader && leads(*at))
    })
    .await;
    assert!(leads(app.leader), "it does not know");
    let index = app.set("unseen").await;
    let _report = app.nodes[new].backup_everything().await.unwrap();
    assert_eq!(app.newest_of_all(), app.applied(new));
    assert!(app.applied(new) >= index);

    next_second().await;
    testing::forget_address(&old.config.public_url, app.node_id(app.writer));
    app.rounds(1).await;
    assert!(!app.backs_up(app.leader).await);
    assert!(leads(app.leader), "it still does not know");
    let said = status(old, &app.id).await;
    assert_eq!(said["backup"]["reason"], "behind", "{said}");
    assert_eq!(app.newest_of_all(), app.applied(new));
}

/// A follower that cannot catch up with the leader writes nothing, and its status says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_that_is_behind_writes_no_backup() {
    let app = App::new(|_| {}).await;
    let node = &app.nodes[app.writer];
    let group = node.hosted(&app.id).unwrap().id();
    testing::hold_raft(&node.config.public_url, group, true);
    let _index = app.set("unseen").await;
    let report = node.backup().await.unwrap();
    assert!(report.skipped.contains(&app.id), "{report:?}");
    assert!(!report.backed_up.contains(&app.id), "{report:?}");
    assert_eq!(app.backups(app.writer), 0);
    let said = status(&app.nodes[app.writer], &app.id).await;
    assert_eq!(said["backup"]["reason"], "behind", "{said}");
    app.leader_stands_in().await;

    testing::hold_raft(&node.config.public_url, group, false);
    until(EVENTUALLY, "the follower hears of the group", || {
        node.hosted(&app.id).unwrap().applied()
            >= app.nodes[app.leader].hosted(&app.id).unwrap().applied()
    })
    .await;
    assert!(app.backs_up(app.writer).await);
}

/// Asked for everything it holds, as before a node is given up, a follower backs an app up also
/// when no leader confirms what it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_that_is_behind_backs_an_app_up_when_asked_for_everything() {
    let app = App::new(|_| {}).await;
    let node = &app.nodes[app.writer];
    let group = node.hosted(&app.id).unwrap().id();
    testing::hold_raft(&node.config.public_url, group, true);
    let _index = app.set("unseen").await;
    assert!(!app.backs_up(app.writer).await);
    let report = node.backup_everything().await.unwrap();
    testing::hold_raft(&node.config.public_url, group, false);
    assert!(report.backed_up.contains(&app.id), "{report:?}");
    let behind = report.behind.iter().any(|b| b.subject == app.id);
    assert!(behind, "nothing says it may be an old state: {report:?}");
    let said = status(node, &app.id).await;
    assert_eq!(said["backup"]["reason"], "behind", "{said}");
    assert_eq!(app.backups(app.writer), 1);
}

/// Has the node at `to` lead the app `id`.
async fn lead(nodes: &Nodes, id: &str, to: usize) {
    for _ in 0..10 {
        let group = nodes[to].hosted(id).unwrap();
        let _asked = group.raft().trigger().elect(false).await;
        // Asked again too soon, it breaks off the election under way.
        for _ in 0..20 {
            if leader(nodes, id) == Some(to) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    panic!("node {to} does not lead the app");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn another_follower_backs_an_app_up_once_the_writer_leads_it() {
    let app = App::new(|_| {}).await;
    assert!(app.backs_up(app.writer).await);
    app.write("second").await;
    let dir = app.dir(app.writer);
    let under_way = app.held_backup(&dir).await;
    lead(&app.nodes, &app.id, app.writer).await;
    app.write("third").await;
    testing::release_backups(&dir);
    let report = under_way.await.unwrap().unwrap();
    assert!(report.skipped.contains(&app.id), "{report:?}");

    let (leader, writer) = roles(&app.nodes, &app.id).await;
    assert_eq!(leader, app.writer);
    assert_ne!(writer, leader);
    for at in 0..3 {
        assert_eq!(app.backs_up(at).await, at == writer, "node {at}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_leader_backs_an_app_up_until_every_node_is_upgraded() {
    let c = Cluster::start_dense_with(3, |config| {
        quick(config);
        if config.node_id == 3 {
            let before = Feature::TenantLeaderBackups.since();
            testing::advertise_cluster_version(&config.public_url, Some(before));
        }
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = crate::harness::home_org(&alice).await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let kv = json!({ "name": "kv", "bundle": bundle });
    let id = alice.apps().create(typed(kv)).await.unwrap().app_id;
    let nodes = nodes(&c);
    let (leader, by) = roles(&nodes, &id).await;
    assert_eq!(by, leader);
    for (at, n) in nodes.iter().enumerate() {
        let report = n.backup().await.unwrap();
        assert_eq!(report.backed_up.contains(&id), at == leader, "node {at}");
    }

    testing::advertise_cluster_version(&c.urls[2], None);
    tenant_leaders_back_up(&nodes).await;
    // Its backup of before still holds all of the app.
    assert_eq!(roles(&nodes, &id).await, (leader, leader));
    let args = json!({ "key": "a", "value": "1" });
    let apps = alice.apps();
    let set = apps.call(&id, "set", Some(args), None, None, None);
    let index = set.await.unwrap().index;
    until(EVENTUALLY, "every node applied the write", || {
        (nodes.iter()).all(|n| n.hosted(&id).is_some_and(|g| g.applied() >= index))
    })
    .await;
    let (leader, by) = roles(&nodes, &id).await;
    assert_ne!(by, leader);
    for (at, n) in nodes.iter().enumerate() {
        let report = n.backup().await.unwrap();
        assert_eq!(report.backed_up.contains(&id), at == by, "node {at}");
    }
}

/// A world with a file whose writer is known, as [`App`]'s.
async fn with_a_file() -> (World, Nodes, usize, usize) {
    let w = open_with(false, quick).await;
    let running = w.c.nodes.iter().flatten();
    let nodes: Nodes = running.map(|r| Arc::clone(&r.node)).collect();
    tenant_leaders_back_up(&nodes).await;
    let (leader, writer) = roles(&nodes, &w.app).await;
    (w, nodes, leader, writer)
}

fn segments_dir(w: &World, at: usize) -> PathBuf {
    let dir = w.c.configs[at].backup_dir.clone().unwrap();
    dir.join(&w.app).join("segments")
}

fn copied(w: &World, at: usize) -> usize {
    std::fs::read_dir(segments_dir(w, at)).map_or(0, |d| {
        let names = d.map(|e| e.unwrap().file_name().into_string().unwrap());
        names.filter(|n| !n.starts_with('.')).count()
    })
}

fn holds_the_file(node: &Node) -> bool {
    let hash = sha256_hex(&file_bytes());
    node.engine.get_segment(&hash).unwrap().is_some()
}

/// Deletes the app's file, and has every node sweep what no app lists.
async fn delete_the_file(w: &World, nodes: &Nodes) {
    let apps = w.alice.apps();
    for (method, args) in [
        ("forgetFile", json!({ "id": w.file })),
        ("putUnkept", json!({ "len": "8", "seed": "99" })),
    ] {
        let done = apps.call(&w.app, method, Some(args), None, None, None);
        applied_everywhere(&w.c, &w.app, done.await.unwrap().index).await;
        w.c.advance_all(3_700_000); // past the idle time of an unreferenced file
    }
    let now = std::time::Instant::now();
    for n in nodes {
        n.sweep_segments_at(now);
        n.sweep_segments_at(now + SEGMENT_GRACE + Duration::from_secs(1));
    }
}

/// The follower that backs an app up holds the bytes of a file its backup lists after the app
/// deleted it, and copies them also once another node backs the app up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deleted_files_bytes_wait_on_the_follower_and_outlast_a_change_of_writer() {
    let (w, nodes, leader, writer) = with_a_file().await;
    let blocked = segments_dir(&w, writer);
    std::fs::create_dir_all(blocked.parent().unwrap()).unwrap();
    std::fs::write(&blocked, b"").unwrap();
    let e = nodes[writer].backup().await.unwrap_err();
    assert!(format!("{e:#}").contains(&w.app), "{e:#}");
    delete_the_file(&w, &nodes).await;
    assert!(holds_the_file(&nodes[writer]), "its backup waits for them");
    assert!(!holds_the_file(&nodes[leader]), "no backup of it does");

    lead(&nodes, &w.app, writer).await;
    std::fs::remove_file(&blocked).unwrap();
    let report = nodes[writer].backup().await.unwrap();
    assert!(!report.backed_up.contains(&w.app), "{report:?}");
    assert_eq!(copied(&w, writer), 1);
    let more = json!({ "len": "8", "seed": "98" });
    let apps = w.alice.apps();
    let put = apps.call(&w.app, "putUnkept", Some(more), None, None, None);
    applied_everywhere(&w.c, &w.app, put.await.unwrap().index).await;
    let (_leader, next) = roles(&nodes, &w.app).await;
    assert_ne!(next, writer);
    let report = nodes[next].backup().await.unwrap();
    assert!(report.backed_up.contains(&w.app), "{report:?}");
    for at in [writer, next] {
        let text = metrics(&nodes[at]).await;
        assert!(text.contains("calimero_backup_segments_lost_total 0\n"));
        assert!(text.contains("calimero_backup_segments_waiting 0\n"));
    }
}

/// A backup without the bytes of its files restores nothing, so it does not count: here the
/// writer's disk is too full to take them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_leader_stands_in_for_a_writer_whose_disk_takes_no_file_bytes() {
    let (w, nodes, leader, writer) = with_a_file().await;
    let dir = w.c.configs[writer].backup_dir.clone().unwrap();
    testing::low_disk(&dir, true);
    let report = nodes[writer].backup().await.unwrap();
    assert!(report.backed_up.contains(&w.app), "{report:?}");
    for _ in 0..3 {
        let _compared = nodes[leader].compare_digests().await;
    }
    let report = nodes[leader].backup().await.unwrap();
    assert!(report.backed_up.contains(&w.app), "{report:?}");
    assert_eq!((copied(&w, writer), copied(&w, leader)), (0, 1));
}

/// A backup is not told before the directory has the bytes of its files.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_without_its_files_bytes_is_not_told_while_the_pass_goes_on() {
    let (w, nodes, leader, writer) = with_a_file().await;
    let end = pass_end(&nodes[writer]);
    testing::hold_backups(&end);
    let node = Arc::clone(&nodes[writer]);
    let held = tokio::spawn(async move { node.backup().await });
    until(EVENTUALLY, "the pass checked every group", || {
        testing::backup_held(&end)
    })
    .await;
    assert_eq!(copied(&w, writer), 0);
    for _ in 0..3 {
        let _compared = nodes[leader].compare_digests().await;
    }
    let report = nodes[leader].backup().await.unwrap();
    assert!(report.backed_up.contains(&w.app), "{report:?}");
    testing::release_backups(&end);
    let _report = held.await.unwrap().unwrap();
}
