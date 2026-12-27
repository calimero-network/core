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
use crate::common::{cut_log, operator_sign, put_a_row_of_no_entry, sha256_hex};
use crate::harness::poll::{eventually, found, until, EVENTUALLY};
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
        Self::on(3, configure, writer).await
    }

    /// [`Self::written_by`] with `n` nodes, up to three of them replicas.
    async fn on(n: u64, configure: impl Fn(&mut Config), writer: impl Fn(usize) -> bool) -> Self {
        let c = Cluster::start_dense_with(n, |config| {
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

    /// The file name of the newest backup in the node's own directory.
    fn newest_name(&self, at: usize) -> String {
        let files = std::fs::read_dir(self.dir(at)).unwrap().map(Result::unwrap);
        // Not by name: two of one entry differ by a random id.
        let written = files.map(|f| (f.metadata().unwrap().modified().unwrap(), f.file_name()));
        let written = written.map(|(at, name)| (at, name.into_string().unwrap()));
        let newest = written.filter(|(_, name)| name.ends_with(".snap")).max();
        newest.expect("a backup of the app").1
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
        self.rounds(1).await; // its backup counts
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

    /// Has the node at `at`, not the one that takes the calls, start again with a row in its state
    /// that no log entry wrote, or without it again; the first node leads after. Without it the state is
    /// the leader's only while no call came since: one that differs takes no call's effects.
    async fn restart_with_a_row_of_no_entry(&mut self, at: usize, put: bool) {
        self.restart_alone_with_a_row(at, put).await;
        self.all_applied_the_same(&[0, 1, 2]).await;
    }

    /// [`Self::restart_with_a_row_of_no_entry`] without the wait for the other nodes.
    async fn restart_alone_with_a_row(&mut self, at: usize, put: bool) {
        assert_ne!(at, 0);
        self.restart_with(at, Some(put)).await;
        lead(&self.nodes, &self.id, 0).await;
        self.leader = 0;
    }

    /// `row`: whether a row that no log entry wrote is put into its state meanwhile, or taken out.
    async fn restart_with(&mut self, at: usize, row: Option<bool>) {
        let group = self.nodes[at].hosted(&self.id).unwrap().id();
        let mut config = self.nodes[at].config.clone();
        config.bootstrap = false;
        // Dropped first: the node waits until nothing holds its store.
        drop(self.nodes.remove(at));
        self.c.stop(at).await;
        if let Some(put) = row {
            put_a_row_of_no_entry(&config.data_dir, config.node_id, group, put).await;
        }
        self.c.nodes[at] = Some(calimero_node::run(config).await.unwrap());
        self.nodes = nodes(&self.c);
    }

    /// Stops the node at place `at`, which those after it move up to.
    async fn stop(&mut self, at: usize) {
        drop(self.nodes.remove(at));
        self.c.stop(at).await;
        for place in [&mut self.leader, &mut self.writer] {
            *place -= usize::from(*place > at);
        }
    }

    /// States are compared at an entry both nodes applied.
    async fn all_applied_the_same(&self, nodes: &[usize]) {
        until(EVENTUALLY, "every node applied the same", || {
            let applied = |n: &Arc<Node>| Some(n.hosted(&self.id)?.applied());
            let first = applied(&self.nodes[0]);
            first.is_some() && nodes.iter().all(|at| applied(&self.nodes[*at]) == first)
        })
        .await;
    }

    async fn differs(&self, at: usize) -> Value {
        status(&self.nodes[at], &self.id).await["differs"].clone()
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

    // The leader has none to restore, and says where the newest is.
    let ops = ops(&app.nodes[app.leader]).await;
    let none = ops.ops().restore(&app.id, None, None, None, None).await;
    let none = none.unwrap_err();
    assert_eq!(none.code(), Some("BACKUP_NOT_FOUND"), "{none}");
    let index = backup["index"].as_u64().unwrap();
    let there = format!(
        "one on node {writer}, written at {}, whose name begins with {index:020}.{group}.",
        backup["writtenAt"]
    );
    assert!(none.to_string().contains(&there), "{none}");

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
    app.stop(app.writer).await;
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

    let same_from = |app: &App| {
        let digests = app.nodes[first].hosted(&app.id).unwrap().digests().unwrap();
        digests.copy.unwrap().same_from
    };
    assert_eq!(Some(same_from(&app)), written.map(|(_, index)| index));
    app.write("second").await;
    // An entry of the app counts as a change of its state also where it leaves every value as it was.
    app.write("second").await;
    assert_eq!(same_from(&app), app.applied(first));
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
    app.rounds(1).await;
    let written = Some((app.node_id(app.writer), app.applied(app.writer)));
    let node = &app.nodes[app.writer];
    let group = node.hosted(&app.id).unwrap().id();
    testing::hold_raft(&node.config.public_url, group, true);
    let index = app.set("unseen").await;
    until(EVENTUALLY, "the leader applied the write", || {
        app.applied(app.leader) >= index
    })
    .await;
    app.rounds(2).await;
    assert!(!app.backs_up(app.writer).await);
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

/// Has the node at `to` lead the app `id`: the one that leads hands it on. An election asked for at
/// `to` is refused while the voters heard the leader lately, and then any of them may win the next.
async fn lead(nodes: &Nodes, id: &str, to: usize) {
    let hosted = || nodes[to].hosted(id);
    let _group = found(EVENTUALLY, "the node hosts the app", hosted).await;
    eventually(EVENTUALLY, "the node leads the app", || async {
        let status = |n: &Arc<Node>| n.hosted(id).map(|g| g.status());
        let said = || format!("{:?}", nodes.iter().map(status).collect::<Vec<_>>());
        let now = leader(nodes, id).ok_or_else(said)?;
        if now == to {
            return Ok(());
        }
        let group = nodes[now].hosted(id).ok_or_else(said)?;
        let asked = group.hand_lead_to(nodes[to].config.node_id).await;
        asked.map_err(|e| e.to_string())?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        Err(said())
    })
    .await;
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
            let before = Feature::WholeUndos.since();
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
    // Its backup of before still holds all of the app, once a round found it right.
    let _compared = nodes[leader].compare_digests().await;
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

/// The backups of a replica count while its state is the leader's; another writes in its place.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_a_replica_that_agrees_with_the_leader_backs_an_app_up() {
    let leads_first = |by| by != 0;
    let mut app = App::written_by(|_| {}, leads_first).await;
    lead(&app.nodes, &app.id, 0).await;
    let (_, writer) = roles(&app.nodes, &app.id).await;
    let other = 3 - writer;
    app.restart_with_a_row_of_no_entry(writer, true).await;

    // Not compared yet, it writes, and what it wrote does not count.
    assert!(app.backs_up(writer).await);
    app.rounds(2).await;
    let want = json!({ "nodes": [writer + 1], "leaderConfirmed": true });
    for at in 0..3 {
        assert_eq!(app.differs(at).await, want, "node {at}");
        assert_eq!(app.backs_up(at).await, at == other, "node {at}");
    }
    app.rounds(2).await;
    let index = app.applied(0);
    assert_eq!(app.newest_named().await, Some((app.node_id(other), index)));

    // Its state is the leader's again: it writes the next one, and that counts.
    app.restart_with_a_row_of_no_entry(writer, false).await;
    app.rounds(2).await;
    assert_eq!(app.differs(0).await, Value::Null);
    app.write("agrees").await;
    app.rounds(1).await;
    assert!(app.backs_up(writer).await);
    app.rounds(2).await;
    let index = app.applied(0);
    assert_eq!(app.newest_named().await, Some((app.node_id(writer), index)));
}

/// With no replica to confirm the leader's state, the leader writes, every node keeps all its
/// backups, and a restore takes only one that is named.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn every_backup_stays_while_no_replica_agrees_with_the_leader() {
    let mut app = App::written_by(with_an_uploader, |_| true).await;
    lead(&app.nodes, &app.id, 0).await;
    app.leader = 0;
    app.rounds(1).await;
    let all = app.nodes[0].backup_everything().await.unwrap();
    assert!(all.backed_up.contains(&app.id), "{all:?}");
    let (before, counted) = (app.newest_name(0), app.applied(0));
    for at in [1, 2] {
        app.restart_with_a_row_of_no_entry(at, true).await;
    }
    app.write("while they differ").await;
    app.rounds(2).await;
    let want = json!({ "nodes": [2, 3], "leaderConfirmed": false });
    for at in 0..3 {
        assert_eq!(app.differs(at).await, want, "node {at}");
    }
    next_second().await;
    uploaded(&app.nodes[0], &app.id);
    assert!(app.backs_up(0).await);
    assert!(!app.backs_up(1).await && !app.backs_up(2).await);
    assert_eq!(app.backups(0), 2, "the first is uploaded and stays");
    app.rounds(1).await;
    assert_eq!(app.newest_named().await, Some((1, counted)));

    for (value, backups) in [("one", 3), ("two", 4), ("three", 5)] {
        next_second().await;
        app.write(value).await;
        uploaded(&app.nodes[0], &app.id);
        assert!(app.backs_up(0).await);
        assert_eq!(app.backups(0), backups, "{value}");
    }
    assert!(app.dir(0).join(&before).exists());

    let said = restore_refused(&app, 0).await;
    assert!(said.contains("states differ"), "{said}");
}

fn with_an_uploader(config: &mut Config) {
    config.backup_upload_state = Some(config.data_dir.join("upload-state.json"));
}

/// An app that every node has a backup of, with a row of its own in the state of the nodes at `differ`.
async fn backed_up_before_they_differ(differ: &[usize]) -> (App, String) {
    let mut app = App::written_by(with_an_uploader, |_| true).await;
    lead(&app.nodes, &app.id, 0).await;
    app.leader = 0;
    app.rounds(1).await;
    for node in &app.nodes {
        let all = node.backup_everything().await.unwrap();
        assert!(all.backed_up.contains(&app.id), "{all:?}");
    }
    let before = app.newest_name(1);
    for at in differ {
        app.restart_with_a_row_of_no_entry(*at, true).await;
    }
    (app, before)
}

/// The node at `at` writes a backup of everything, and `before`, uploaded, stays.
async fn deletes_nothing(app: &App, at: usize, before: &str) {
    next_second().await;
    let backups = app.backups(at);
    uploaded(&app.nodes[at], &app.id);
    let all = app.nodes[at].backup_everything().await.unwrap();
    assert!(all.backed_up.contains(&app.id), "{all:?}");
    assert!(app.backups(at) >= backups, "node {at}");
    assert!(app.dir(at).join(before).exists(), "node {at}");
}

/// A restore without a name takes what nodes 1 and 3 have, which was found right before node 2 differed,
/// until node 2 names a newer backup (`is_older`): then theirs is the first to choose from.
async fn restore_as_known_right(app: &App, is_older: bool) {
    for at in [0, 2] {
        if !is_older {
            restore_accepted(app, at).await;
            continue;
        }
        let said = restore_refused(app, at).await;
        let choice = format!(
            "Known to be right: {} on this node. At a later log entry but not known to be right: one on node 2,",
            app.newest_name(at)
        );
        assert!(said.contains(&choice), "{said}");
    }
    let _said = restore_refused(app, 1).await;
}

/// The lead goes from a node whose state differs to one that is right, as an operator has it go.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_a_leader_that_differs_compared_does_not_count_under_the_next() {
    let (mut app, before) = backed_up_before_they_differ(&[1]).await;
    lead(&app.nodes, &app.id, 1).await;
    app.leader = 1;
    app.all_applied_the_same(&[0, 1, 2]).await;
    app.rounds(1).await;
    // The answers of a round are known everywhere by its end.
    let want = json!({ "nodes": [1, 3], "leaderConfirmed": false });
    for at in 0..3 {
        assert_eq!(app.differs(at).await, want, "node {at}");
    }

    lead(&app.nodes, &app.id, 0).await;
    app.leader = 0;
    let want = json!({ "nodes": [2], "leaderConfirmed": false });
    until(EVENTUALLY, "every node knows the leader", || {
        let of = |n: &Arc<Node>| n.hosted(&app.id).unwrap().status().leader;
        app.nodes.iter().all(|n| of(n) == Some(1))
    })
    .await;
    for at in 0..3 {
        assert_eq!(app.differs(at).await, want, "node {at}");
    }
    restore_as_known_right(&app, false).await;
    deletes_nothing(&app, 1, &before).await;

    app.all_applied_the_same(&[0, 1, 2]).await;
    let want = json!({ "nodes": [2], "leaderConfirmed": true });
    let writes = [app.backups(0), app.backups(2)];
    for round in 1..3 {
        let asked = app.nodes[0].digest_asks();
        app.rounds(1).await;
        // Each replica twice in the round whose answers changed what the leader told.
        let asked = app.nodes[0].digest_asks() - asked;
        assert_eq!(asked, if round == 1 { 4 } else { 2 });
        for at in 0..3 {
            assert_eq!(app.differs(at).await, want, "node {at}, round {round}");
        }
        restore_as_known_right(&app, true).await;
        deletes_nothing(&app, 1, &before).await;

        // What nodes 1 and 3 wrote before still holds all of the app.
        for _ in 0..2 {
            next_second().await;
            for node in &app.nodes {
                let _report = node.backup().await.unwrap();
            }
        }
        assert_eq!([app.backups(0), app.backups(2)], writes);
    }
    app.rounds(1).await;
    let by = app.newest_named().await.map(|(by, _)| by);
    assert!(matches!(by, Some(1 | 3)), "{by:?}");
}

/// A node takes the lead from one it differs from, which is gone or up.
async fn a_node_that_differs_takes_the_lead(gone: bool) {
    let (mut app, before) = backed_up_before_they_differ(&[1, 2]).await;
    app.rounds(1).await;
    let want = json!({ "nodes": [2, 3], "leaderConfirmed": false });
    assert_eq!(app.differs(1).await, want);
    if gone {
        app.stop(0).await;
    }
    let at = usize::from(!gone);
    lead(&app.nodes, &app.id, at).await;
    app.leader = at;
    for round in 0..3 {
        let said = app.differs(at).await;
        assert_eq!(said["leaderConfirmed"], false, "round {round}: {said}");
        let _said = restore_refused(&app, at).await;
        deletes_nothing(&app, at, &before).await;
        app.rounds(1).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_differs_and_leads_is_not_confirmed_by_a_leader_that_is_gone() {
    a_node_that_differs_takes_the_lead(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_differs_and_leads_is_not_confirmed_by_the_leader_before_it() {
    a_node_that_differs_takes_the_lead(false).await;
}

/// All agreed with the first leader, node 3 began to differ, and the first round to show it is of the
/// next leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_a_leader_that_is_gone_compared_does_not_confirm_the_next() {
    let (mut app, before) = backed_up_before_they_differ(&[2]).await;
    app.write("while they differ").await;
    app.stop(0).await;
    lead(&app.nodes, &app.id, 0).await;
    app.leader = 0;
    // Its newest is from when all agreed; those it writes from now on no other agrees with.
    restore_accepted(&app, 0).await;
    for round in 0..3 {
        deletes_nothing(&app, 0, &before).await;
        let _said = restore_refused(&app, 0).await;
        app.rounds(1).await;
        let want = json!({ "nodes": [3], "leaderConfirmed": false });
        assert_eq!(app.differs(0).await, want, "round {round}");
    }
}

/// The leader asks again only for what a round compared otherwise than it told.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_round_that_changes_nothing_asks_each_replica_once() {
    let app = App::new(|_| {}).await;
    app.rounds(2).await;
    let mut sent = Vec::new();
    // The nodes' own rounds, one a minute, may come between once.
    for _ in 0..3 {
        let before = app.nodes[app.leader].digest_asks();
        app.rounds(1).await;
        sent.push(app.nodes[app.leader].digest_asks() - before);
    }
    sent.sort_unstable();
    assert_eq!(sent[..2], [2, 2]);
}

/// The writer hears in the round that names its backup that this one counts, and once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_round_that_first_counts_a_backup_asks_its_node_again() {
    let app = App::new(|_| {}).await;
    app.rounds(2).await;
    app.write("second").await;
    assert!(app.backs_up(app.writer).await);
    let mut sent = Vec::new();
    for _ in 0..4 {
        let before = app.nodes[app.leader].digest_asks();
        app.rounds(1).await;
        sent.push(app.nodes[app.leader].digest_asks() - before);
    }
    // The nodes' own rounds, one a minute, may come between once.
    assert!(sent[0] >= 3, "{sent:?}");
    restore_accepted(&app, app.writer).await;
    sent[1..].sort_unstable();
    assert_eq!(sent[1..3], [2, 2]);
}

/// Has the uploader of `node` say that every backup of `app` there is uploaded.
fn uploaded(node: &Node, app: &str) {
    use std::os::unix::fs::MetadataExt as _;

    let dir = node.config.backup_dir.clone().unwrap().join(app);
    let now = calimero_node::types::now_secs();
    let done: serde_json::Map<String, Value> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .map(|file| {
            let file = file.unwrap();
            let (name, m) = (file.file_name(), file.metadata().unwrap());
            let mtime_ns = m.mtime() * 1_000_000_000 + m.mtime_nsec();
            let path = format!("{app}/{}", name.to_str().unwrap());
            (path, json!([m.len(), mtime_ns, now]))
        })
        .collect();
    let said = json!({ "format": 1, "done": done, "parts": { "keptBefore": now, "at": now } });
    let state = node.config.backup_upload_state.as_ref().unwrap();
    std::fs::write(state, said.to_string()).unwrap();
}

/// The node at `at` takes its newest backup for a restore that names none: the operator's to sign.
async fn restore_accepted(app: &App, at: usize) {
    let ops = ops(&app.nodes[at]).await;
    let unsigned = ops.ops().restore(&app.id, None, None, None, None).await;
    let unsigned = unsigned.unwrap_err();
    assert_eq!(
        unsigned.code(),
        Some("OPERATOR_SIGNATURE_REQUIRED"),
        "{unsigned}"
    );
}

/// The first node, the leader, writes a backup of a new state, which the nodes at `up` get too, and
/// cleans up after the next round, with all uploaded. Answers how many it has then.
async fn backed_up_anew(app: &App, value: &str, up: &[usize]) -> usize {
    next_second().await;
    let _index = app.set(value).await;
    app.all_applied_the_same(up).await;
    for _ in 0..2 {
        let all = app.nodes[0].backup_everything().await.unwrap();
        assert!(all.backed_up.contains(&app.id), "{all:?}");
        app.rounds(1).await;
        uploaded(&app.nodes[0], &app.id);
    }
    app.backups(0)
}

/// Nobody can agree with a sole replica: it backs up, cleans up and restores as any app's leader,
/// also while another joins that never gets its copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sole_replica_counts_without_another_that_agrees() {
    let app = App::on(1, with_an_uploader, |_| true).await;
    for joining in [false, true] {
        if joining {
            let group = app.nodes[0].hosted(&app.id).unwrap();
            let soon = tokio::time::Instant::now() + EVENTUALLY;
            let nowhere = "http://127.0.0.1:1".to_owned();
            let _index = group.add_learner_unwaited(9, nowhere, soon).await.unwrap();
        }
        app.rounds(2).await;
        for value in ["one", "two"] {
            let backups = backed_up_anew(&app, value, &[0]).await;
            assert_eq!(backups, 1, "joining: {joining}");
            restore_accepted(&app, 0).await;
        }
        assert_eq!(app.newest_named().await, Some((1, app.applied(0))));
    }
}

/// A replica that is behind agrees only at an entry from before the one another differs at.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_that_is_behind_does_not_confirm_the_leader_until_it_caught_up() {
    let mut app = App::written_by(with_an_uploader, |_| true).await;
    lead(&app.nodes, &app.id, 0).await;
    app.leader = 0;
    app.rounds(1).await;
    assert_eq!(backed_up_anew(&app, "before", &[0, 1, 2]).await, 1);

    let group = app.nodes[0].hosted(&app.id).unwrap().id();
    let behind = app.nodes[2].config.public_url.clone();
    testing::hold_raft(&behind, group, true);
    app.restart_alone_with_a_row(1, true).await;
    let _index = app.set("while node 3 is behind").await;
    app.all_applied_the_same(&[0, 1]).await;
    app.rounds(1).await;
    let want = json!({ "nodes": [2], "leaderConfirmed": false });
    assert_eq!(app.differs(0).await, want);
    assert_eq!(backed_up_anew(&app, "still behind", &[0, 1]).await, 2);
    let _said = restore_refused(&app, 0).await;

    testing::hold_raft(&behind, group, false);
    app.all_applied_the_same(&[0, 1, 2]).await;
    app.rounds(1).await;
    let want = json!({ "nodes": [2], "leaderConfirmed": true });
    assert_eq!(app.differs(0).await, want);
    assert_eq!(backed_up_anew(&app, "caught up", &[0, 1, 2]).await, 1);
    restore_accepted(&app, 0).await;
}

/// While an install holds its state a node that differs deletes and restores no more than before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_differs_keeps_its_backups_while_an_install_holds_its_state() {
    let (app, before) = backed_up_before_they_differ(&[1]).await;
    app.rounds(1).await;
    let want = json!({ "nodes": [2], "leaderConfirmed": true });
    assert_eq!(app.differs(1).await, want);
    deletes_nothing(&app, 1, &before).await;

    let node = Arc::clone(&app.nodes[1]);
    let group = node.hosted(&app.id).unwrap();
    let _installing = group.hold_state();
    assert!(node.hosted(&app.id).is_none());
    uploaded(&node, &app.id);
    let backups = app.backups(1);
    node.set_request_wait(Duration::from_millis(500));
    let _e = node.backup_everything().await.unwrap_err();
    assert!(app.dir(1).join(&before).exists());
    assert!(app.backups(1) >= backups);
    let said = restore_refused(&app, 1).await;
    assert!(said.contains("states differ"), "{said}");
}

/// The log goes on to a node that no round's request comes to: what was found right stays so, and
/// nothing written since counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_a_node_writes_while_no_round_compares_it_does_not_count() {
    let (app, before) = backed_up_before_they_differ(&[2]).await;
    let before = [app.newest_name(0), before];
    let leader = app.nodes[0].config.public_url.clone();
    testing::forget_address(&leader, 2);
    app.write("while node 2 is not asked").await;
    app.rounds(1).await;
    let want = json!({ "nodes": [3], "leaderConfirmed": false });
    assert_eq!(app.differs(0).await, want);
    assert_eq!(app.differs(1).await, Value::Null, "it does not hear so");
    for (at, before) in before.iter().enumerate() {
        restore_accepted(&app, at).await;
        deletes_nothing(&app, at, before).await;
        let _said = restore_refused(&app, at).await;
    }

    testing::know_addresses(&leader);
    app.rounds(1).await;
    let want = json!({ "nodes": [3], "leaderConfirmed": true });
    for (at, before) in before.iter().enumerate() {
        assert_eq!(app.differs(at).await, want, "node {at}");
        restore_accepted(&app, at).await;
        uploaded(&app.nodes[at], &app.id);
        let _all = app.nodes[at].backup_everything().await.unwrap();
        assert!(!app.dir(at).join(before).exists(), "node {at}");
    }
}

/// A node writes a backup while its state differs, and has the leader's again later: that backup does
/// not count, and spares it no new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_from_before_a_node_had_the_right_state_does_not_count() {
    let (mut app, before) = backed_up_before_they_differ(&[1]).await;
    deletes_nothing(&app, 1, &before).await;
    let differing = app.newest_name(1);
    assert_ne!(differing, before);
    let index = app.applied(0);
    for to in [2, 0] {
        lead(&app.nodes, &app.id, to).await;
    }
    // An election's entry changes nothing of the app.
    until(EVENTUALLY, "an election's entry is applied", || {
        app.applied(0) > index
    })
    .await;
    app.all_applied_the_same(&[0, 1, 2]).await;
    app.restart_with_a_row_of_no_entry(1, false).await;
    app.rounds(1).await;
    assert_eq!(app.differs(1).await, Value::Null);
    let _said = restore_refused(&app, 1).await;

    next_second().await;
    let all = app.nodes[1].backup_everything().await.unwrap();
    assert!(all.backed_up.contains(&app.id), "{all:?}");
    assert_ne!(app.newest_name(1), differing);
    app.rounds(1).await;
    restore_accepted(&app, 1).await;
}

/// A node that differs writes a backup of the app's last entry, loses its replica and gets another, from
/// the leader's snapshot of that entry. What it wrote does not count by the new copy, though the state
/// is unchanged since then, and spares it no new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_from_before_a_node_lost_its_replica_does_not_count_by_the_next() {
    // The first node, which is to lead, is one of the three of four that hold a replica.
    let mut app = App::on(4, with_an_uploader, |writer| writer == 0).await;
    lead(&app.nodes, &app.id, 0).await;
    app.leader = 0;
    let holds = |at: &usize| app.nodes[*at].hosted(&app.id).is_some();
    let (replicas, others): (Vec<usize>, Vec<usize>) = (0..4).partition(holds);
    let (at, other) = (replicas[1], others[0]);
    app.all_applied_the_same(&replicas).await;
    app.rounds(1).await;
    let all = app.nodes[at].backup_everything().await.unwrap();
    assert!(all.backed_up.contains(&app.id), "{all:?}");
    let before = app.newest_name(at);

    app.restart_alone_with_a_row(at, true).await;
    app.all_applied_the_same(&replicas).await;
    next_second().await;
    for node in [&app.nodes[at], &app.nodes[0]] {
        let all = node.backup_everything().await.unwrap();
        assert!(all.backed_up.contains(&app.id), "{all:?}");
    }
    let (wrong, index) = (app.newest_name(at), app.applied(0));
    assert_ne!(wrong, before);
    cut_log(&app.nodes[0].hosted(&app.id).unwrap(), index).await;

    let there = |nodes: &[usize]| nodes.iter().map(|n| app.node_id(*n)).collect::<Vec<_>>();
    let without: Vec<usize> = vec![0, replicas[2], other];
    let ops = ops(&app.nodes[0]).await;
    let group = app.nodes[at].hosted(&app.id).unwrap().id();
    for (to, holds) in [(there(&without), false), (there(&replicas), true)] {
        let moved = ops.ops().set_replicas(&app.id, to, Some(&operator_sign));
        let _status = moved.await.unwrap();
        // It has no copy from when it votes no more, and its replica goes after that.
        until(EVENTUALLY, "the node holds a replica, or none", || {
            let node = &app.nodes[at];
            node.engine.hosts(group) == holds && node.hosted(&app.id).is_some() == holds
        })
        .await;
    }
    lead(&app.nodes, &app.id, 0).await;
    app.all_applied_the_same(&replicas).await;
    let digests = app.nodes[at].hosted(&app.id).unwrap().digests().unwrap();
    let same_from = digests.copy.unwrap().same_from;
    assert!(
        same_from <= index,
        "{same_from}, the log was cut at {index}"
    );
    app.rounds(1).await;
    assert_eq!(app.differs(0).await, Value::Null);
    let _said = restore_refused(&app, at).await;

    next_second().await;
    uploaded(&app.nodes[at], &app.id);
    let all = app.nodes[at].backup_everything().await.unwrap();
    assert!(all.backed_up.contains(&app.id), "{all:?}");
    let new = app.newest_name(at);
    assert!(new != wrong && new != before, "{new}");
    app.rounds(1).await;
    restore_accepted(&app, at).await;
}

/// Nobody tells a node of newer backups elsewhere while the app has no leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_without_a_name_is_refused_while_the_app_has_no_leader() {
    let mut app = App::new(|_| {}).await;
    assert!(app.backs_up(app.writer).await);
    app.rounds(1).await;
    restore_accepted(&app, app.writer).await;
    let group = app.nodes[app.writer].hosted(&app.id).unwrap();
    // Without its leader and with the others' votes held, the app elects none.
    for node in &app.nodes {
        testing::hold_raft(&node.config.public_url, group.id(), true);
    }
    app.stop(app.leader).await;
    until(EVENTUALLY, "the writer knows no leader", || {
        group.status().leader.is_none()
    })
    .await;
    let said = restore_refused(&app, app.writer).await;
    assert!(said.contains("has no leader"), "{said}");
}

/// A node that lost its replica of the app hears of no other's backups.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_a_replica_restores_no_backup_that_is_not_named() {
    let app = App::on(4, |_| {}, |_| true).await;
    assert!(app.backs_up(app.writer).await);
    app.rounds(1).await;
    let without = |at: &usize| app.nodes[*at].hosted(&app.id).is_none();
    let outside = (0..4).find(without).unwrap();
    std::fs::create_dir_all(app.dir(outside)).unwrap();
    for file in std::fs::read_dir(app.dir(app.writer)).unwrap() {
        let file = file.unwrap();
        if file.file_type().unwrap().is_file() {
            let _n = std::fs::copy(file.path(), app.dir(outside).join(file.file_name())).unwrap();
        }
    }
    let said = restore_refused(&app, outside).await;
    let own = app.newest_name(outside);
    let choice = format!("Known to be right: none. Not known to be right: {own} on this node.");
    assert!(said.contains("holds no replica"), "{said}");
    assert!(said.contains(&choice), "{said}");
}

/// Of two replicas one is replaced: the leader waits for the word of the new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_whose_only_other_replica_is_replaced_waits_until_the_new_one_agrees() {
    let mut app = App::written_by(with_an_uploader, |_| true).await;
    lead(&app.nodes, &app.id, 0).await;
    app.leader = 0;
    let group = app.nodes[0].hosted(&app.id).unwrap();
    let vote = |nodes: [u64; 2]| {
        let raft = group.raft();
        async move {
            let nodes = std::collections::BTreeSet::from(nodes);
            let _changed = raft.change_membership(nodes, false).await.unwrap();
        }
    };
    vote([1, 2]).await;
    app.rounds(1).await;
    let _first = backed_up_anew(&app, "with node 2", &[0, 1]).await;
    restore_accepted(&app, 0).await;

    let leader = app.nodes[0].config.public_url.clone();
    testing::forget_address(&leader, 3);
    let soon = tokio::time::Instant::now() + EVENTUALLY;
    let address = app.nodes[2].config.public_url.clone();
    let _index = group.add_learner_unwaited(3, address, soon).await.unwrap();
    vote([1, 3]).await;
    app.rounds(1).await;
    let backups = app.backups(0);
    assert_eq!(
        backed_up_anew(&app, "not compared", &[0]).await,
        backups + 1
    );
    let _said = restore_refused(&app, 0).await;

    testing::know_addresses(&leader);
    until(EVENTUALLY, "node 3 applied the same", || {
        app.nodes[2]
            .hosted(&app.id)
            .is_some_and(|g| g.applied() == app.applied(0))
    })
    .await;
    app.rounds(1).await;
    restore_accepted(&app, 0).await;
    assert_eq!(backed_up_anew(&app, "agrees", &[0, 2]).await, 1);
}

/// Why the node at `at` refuses to restore the app from a backup that is not named.
async fn restore_refused(app: &App, at: usize) -> String {
    let ops = ops(&app.nodes[at]).await;
    let refused = ops.ops().restore(&app.id, None, None, None, None).await;
    let refused = refused.unwrap_err();
    assert_eq!(refused.code(), Some("NAME_A_BACKUP"), "{refused}");
    // Named, it is the operator's to sign.
    let name = app.newest_name(at);
    let named = ops
        .ops()
        .restore(&app.id, Some(&name), None, None, None)
        .await;
    let named = named.unwrap_err();
    assert_eq!(named.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{named}");
    let refused = refused.to_string();
    assert!(refused.contains(&name), "{refused}");
    refused
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_without_a_name_is_refused_where_another_node_has_a_newer_backup() {
    let app = App::new(|_| {}).await;
    let all = app.nodes[app.leader].backup_everything().await.unwrap();
    assert!(all.backed_up.contains(&app.id), "{all:?}");
    app.write("second").await;
    app.rounds(1).await;
    assert!(app.backs_up(app.writer).await);
    app.rounds(1).await;
    let said = restore_refused(&app, app.leader).await;
    let group = app.nodes[0].hosted(&app.id).unwrap().id();
    let index = app.applied(app.writer);
    let named = format!("node {} has a newer one", app.node_id(app.writer));
    assert!(said.contains(&named), "{said}");
    assert!(said.contains(&format!("{index:020}.{group}.")), "{said}");
}

/// The leader starts again, leads again and cannot tell whether the writer's backup is right: the third
/// node, which heard of it before, goes on naming it instead of taking its own older one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_without_a_name_is_refused_after_the_leader_started_again() {
    let mut app = App::written_by(|_| {}, |_| true).await;
    lead(&app.nodes, &app.id, 1).await; // the first node takes the writes
    (app.leader, app.writer) = roles(&app.nodes, &app.id).await;
    let third = 3 - app.leader - app.writer;
    app.rounds(1).await;
    let all = app.nodes[third].backup_everything().await.unwrap();
    assert!(all.backed_up.contains(&app.id), "{all:?}");
    app.rounds(1).await;
    app.write("second").await;
    let all = app.nodes[app.writer].backup_everything().await.unwrap();
    assert!(all.backed_up.contains(&app.id), "{all:?}");
    app.rounds(2).await;
    let writer = app.node_id(app.writer);
    let named = format!("node {writer} has a newer one");
    let said = restore_refused(&app, third).await;
    assert!(said.contains(&named), "{said}");

    app.restart_with(app.leader, None).await;
    lead(&app.nodes, &app.id, app.leader).await;
    app.write("third").await;
    let own = app.newest_name(third);
    let choice = format!(
        "name the backup to restore. Known to be right: {own} on this node. At a later log entry but not known to be right: one on node {writer},"
    );
    for _ in 0..2 {
        app.rounds(1).await;
        let said = restore_refused(&app, third).await;
        assert!(said.contains(&choice), "{said}");
    }

    let group = app.nodes[third].hosted(&app.id).unwrap();
    for node in &app.nodes {
        testing::hold_raft(&node.config.public_url, group.id(), true);
    }
    let third = third - usize::from(third > app.leader);
    app.stop(app.leader).await;
    until(EVENTUALLY, "the third node knows no leader", || {
        group.status().leader.is_none()
    })
    .await;
    let said = restore_refused(&app, third).await;
    assert!(said.contains(&format!("has no leader; {choice}")), "{said}");
}

/// A peer that takes connections and answers nothing costs a round one wait, however many asks its
/// groups need, and counts as silent for each of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_silent_peer_costs_a_round_one_wait() {
    let mut app = App::written_by(|_| {}, |by| by != 0).await;
    lead(&app.nodes, &app.id, 0).await;
    (app.leader, app.writer) = roles(&app.nodes, &app.id).await;
    let address = app.nodes[app.writer].config.listen;
    app.stop(app.writer).await;
    let silent = found(EVENTUALLY, "the stopped node's port is free", || {
        std::net::TcpListener::bind(address).ok()
    })
    .await;
    app.nodes[0].limit_digest_asks(1);
    let began = std::time::Instant::now();
    app.rounds(1).await;
    let took = began.elapsed();
    drop(silent);
    assert!(took < Duration::from_secs(18), "{took:?}");
    assert!(app.backs_up(app.leader).await);
}
