//! The packs of apps' log entries a node writes every minute, on a real cluster whose backups go
//! by a clock the test sets
//! ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#pieces)).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::{Client, Error};
use calimero_log::types::LogId;
use calimero_log::{Group, LogRead, Machine, StateDigest};
use calimero_node::backup::build::{Asked, Build, BuildError, Builds, Built, Room};
use calimero_node::backup::chain::Want;
use calimero_node::backup::copy::{self, Copy, CopyManifest};
use calimero_node::backup::pack::{Content, Doubt, History, Pack, Proving, Row};
use calimero_node::backup::GroupBackup;
use calimero_node::node::digests::{DigestsAsk, Heard, Packed};
use calimero_node::node::pieces::Step;
use calimero_node::node::proof::{prove, Outcome};
use calimero_node::system::cluster_version::Feature;
use calimero_node::system::SystemCmd;
use calimero_node::testing::EndsAsked;
use calimero_node::{testing, Config, Node, Running};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::backup_dropped_groups::{nodes, tenant_leaders_back_up};
use crate::common::egress;
use crate::harness::poll::{eventually, found, until, EVENTUALLY};
use crate::harness::{kv_wasm, ops_signed, signed_up, typed, wire, Cluster};
use crate::tenant_shards::raise_cluster_version;
use crate::undo;

mod clean_up;

/// A minute that no row of every app is due in, if the last was in the one before.
const START: u64 = 29_000_001;

struct World {
    c: Cluster,
    alice: Client,
    pk: calimero_identity::testing::SoftAuthenticator,
    app: String,
}

/// A pack as it reads: its minute, its node, and its rows, each piece read to its end.
#[derive(Debug)]
struct Read {
    minute: u64,
    node: u64,
    rows: Vec<Row>,
}

impl World {
    async fn new() -> Self {
        Self::on_nodes(3).await
    }

    async fn on_nodes(nodes: u64) -> Self {
        // Dense: the test names the nodes that hold the app.
        let c = Cluster::start_dense_with(nodes, uploads).await;
        let (alice, pk) = signed_up(&c, 0, "alice").await;
        // Left to itself the cluster checks for it only seconds after the last node joined.
        raise_cluster_version(&c).await;
        for r in c.nodes.iter().flatten() {
            answered(&r.node, START * 60);
        }
        let app = deploy(&alice, "kv").await;
        Self { c, alice, pk, app }
    }

    async fn leader(&self) -> Arc<Node> {
        leader_of(&self.c, &self.app).await
    }

    async fn write(&self, value: u64) {
        set(&self.alice, &self.app, value).await;
    }
}

/// Has a program copy the node's backup directory away.
fn uploads(config: &mut Config) {
    testing::hold_copies(&config.data_dir, true);
    config.backup_upload_state = Some(config.data_dir.join("uploaded.json"));
    config.backup_upload_url = Some("https://manager.test".into());
}

const DAY: u64 = 24 * 60;

/// The program that copies the node's backup directory says when it was answered, Unix seconds.
fn answered(node: &Node, at: u64) {
    let (state, url) = (
        &node.config.backup_upload_state,
        &node.config.backup_upload_url,
    );
    let said = json!({ "format": 1, "url": url, "answeredAt": at, "done": {} });
    std::fs::write(state.as_ref().unwrap(), said.to_string()).unwrap();
}

/// The operator's client of that node.
async fn ops_of(w: &World, node: &Arc<Node>) -> Client {
    let ours = |r: &Option<_>| {
        r.as_ref()
            .is_some_and(|r: &Running| Arc::ptr_eq(&r.node, node))
    };
    let ops = w.c.client(w.c.nodes.iter().position(ours).unwrap());
    ops.use_api_key("ops-secret").await;
    ops
}

/// The app's backup as `GET /ops/status` tells it.
async fn status(w: &World, node: &Arc<Node>) -> GroupBackup {
    let all = wire(
        ops_of(w, node)
            .await
            .ops()
            .status(None, None)
            .await
            .unwrap(),
    );
    let mut items = all["items"].as_array().unwrap().iter();
    let of = items.find(|i| i["app"] == json!(w.app)).unwrap();
    serde_json::from_value(of["backup"].clone()).unwrap()
}

/// What is wrong with the program that takes the pieces away, as `GET /ops/status` tells it.
async fn fault(w: &World, node: &Arc<Node>) -> serde_json::Value {
    let ops = ops_of(w, node).await;
    wire(ops.ops().status(None, None).await.unwrap())["backups"]["piecesFault"].clone()
}

/// The value `/ops/metrics` of the node shows.
async fn metric(w: &World, node: &Arc<Node>, name: &str) -> String {
    let text = ops_of(w, node).await.ops().metrics().await.unwrap();
    let mut values = text
        .lines()
        .filter_map(|l| l.strip_prefix(name)?.strip_prefix(' '));
    values.next().unwrap().to_owned()
}

/// How often the node's packs of an app did not go on from its last one: `began`, `limit`, `other`.
async fn gaps(w: &World, node: &Arc<Node>) -> [String; 3] {
    let name = |cause| format!("calimero_backup_pack_gaps_total{{cause=\"{cause}\"}}");
    [
        metric(w, node, &name("began")).await,
        metric(w, node, &name("limit")).await,
        metric(w, node, &name("other")).await,
    ]
}

async fn deploy(cl: &Client, name: &str) -> String {
    let bundle = cl.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let body = typed(json!({ "name": name, "bundle": bundle }));
    let created = wire(cl.apps().create(body).await.unwrap());
    created["appId"].as_str().unwrap().to_owned()
}

async fn set(cl: &Client, app: &str, value: u64) {
    let args = json!({ "key": format!("k{}", value % 5), "value": value.to_string() });
    let apps = cl.apps();
    let _done = (apps.call(app, "set", Some(args), None, None, None).await).unwrap();
}

async fn leader_of(c: &Cluster, app: &str) -> Arc<Node> {
    let at = found(EVENTUALLY, "the app has a leader", || c.app_leader(app)).await;
    Arc::clone(&c.nodes[at].as_ref().unwrap().node)
}

fn packs_of(node: &Node) -> PathBuf {
    node.config.backup_dir.as_ref().unwrap().join("pieces")
}

/// The files in the node's directory of packs, also those not finished.
fn files(node: &Node) -> BTreeSet<String> {
    std::fs::read_dir(packs_of(node))
        .map(|d| (d.map(|f| f.unwrap().file_name().into_string().unwrap())).collect())
        .unwrap_or_default()
}

/// The backup pass of `minute`.
async fn pass(node: &Node, minute: u64) -> eyre::Result<()> {
    testing::backup_clock(&node.config.data_dir, minute * 60);
    node.backup().await.map(drop)
}

/// Every pack of the node, the oldest first.
fn read(node: &Node) -> Vec<Read> {
    let mut all = Vec::new();
    for name in files(node).iter().filter(|n| !n.starts_with('.')) {
        let file = std::fs::File::open(packs_of(node).join(name)).unwrap();
        let mut pack = Pack::open(file, node.cluster_key(), name, "99.0.0").unwrap();
        let rows: Vec<Row> = (0..pack.apps())
            .map(|n| pack.row(n).unwrap().clone())
            .collect();
        for (n, row) in rows.iter().enumerate() {
            for (p, piece) in row.pieces.iter().enumerate() {
                let mut entries = 0;
                let each = |c: Content| {
                    if let Content::Entries(e) = c {
                        entries += e.len() as u64;
                    }
                    Ok(())
                };
                pack.piece(n, p, each).unwrap();
                assert_eq!(entries, piece.entries);
            }
        }
        all.push(Read {
            minute: pack.head.minute,
            node: pack.head.node,
            rows,
        });
    }
    all.sort_by_key(|r| r.minute);
    all
}

/// The first and the last index of each piece of `app`, and the minute of its pack.
fn pieces(node: &Node, app: &str) -> Vec<(u64, u64, u64)> {
    let packs = read(node);
    let rows = packs
        .iter()
        .flat_map(|p| p.rows.iter().map(|r| (p.minute, r)));
    let of_app = rows.filter(|(_, r)| r.of.app == app);
    let mut all: Vec<_> = of_app
        .flat_map(|(minute, r)| {
            let of =
                move |p: &calimero_node::backup::pack::Piece| (minute, p.first.index, p.last.index);
            r.pieces.iter().map(of)
        })
        .collect();
    // The names do not tell which of one minute came first.
    all.sort_unstable();
    all
}

/// That the pieces hold every entry of the app's log once, up to the last applied one.
fn assert_whole(node: &Node, app: &str) {
    let mut next = 0;
    for (_, first, last) in pieces(node, app) {
        assert_eq!(first, next, "{:?}", pieces(node, app));
        next = last + 1;
    }
    assert_eq!(next, node.hosted(app).unwrap().applied() + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_minute_has_the_entries_since_the_last_and_a_quiet_one_no_file() {
    let w = World::new().await;
    let node = w.leader().await;
    let quiet = deploy(&w.alice, "quiet").await;
    until(EVENTUALLY, "one node leads both apps", || {
        w.c.app_leader(&quiet).is_some()
    })
    .await;
    let mut minute = START;
    for value in 0..3 {
        w.write(value).await;
        pass(&node, minute).await.unwrap();
        assert_whole(&node, &w.app);
        minute += 1;
    }
    assert_eq!(pieces(&node, &w.app).len(), 3);
    for pack in read(&node) {
        assert_eq!(pack.node, node.config.node_id);
        let row = pack.rows.iter().find(|r| r.of.app == w.app).unwrap();
        assert!(row.complete, "{row:?}");
        assert_eq!(row.committed, Some(row.pieces[0].last));
    }
    // Nothing happens until every app is due: the ninth minute after the first.
    let before = files(&node);
    while minute < START + 9 {
        pass(&node, minute).await.unwrap();
        minute += 1;
    }
    assert_eq!(files(&node), before);
    pass(&node, minute).await.unwrap();
    let all = read(&node);
    let last = all.last().unwrap();
    assert_eq!(
        (last.minute, files(&node).len()),
        (minute, before.len() + 1)
    );
    let row = last.rows.iter().find(|r| r.of.app == w.app).unwrap();
    assert!(row.complete && row.pieces.is_empty());
    assert_eq!(
        row.committed.unwrap().index,
        node.hosted(&w.app).unwrap().applied()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_crash_at_any_step_loses_no_entry() {
    let w = World::new().await;
    let node = w.leader().await;
    pass(&node, START).await.unwrap();
    let steps = [
        Step::Written,
        Step::FileSynced,
        Step::Renamed,
        Step::Synced,
        Step::ReadBack,
    ];
    for (n, step) in steps.into_iter().enumerate() {
        let minute = START + 1 + 2 * n as u64;
        w.write(minute).await;
        let before = files(&node);
        testing::stop_pieces(&packs_of(&node), Some(step));
        let _stopped = pass(&node, minute).await.unwrap_err();
        testing::stop_pieces(&packs_of(&node), None);
        assert_eq!(
            files(&node).len(),
            before.len() + 1,
            "{step:?} leaves its file"
        );
        node.forget_pieces();
        w.write(minute + 1).await;
        pass(&node, minute + 1).await.unwrap();
        assert!(files(&node).iter().all(|f| !f.starts_with('.')), "{step:?}");
        // What was written before the crash is not written again.
        assert_whole(&node, &w.app);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pack_that_does_not_read_back_is_written_again_and_the_third_in_a_row_is_an_error() {
    let w = World::new().await;
    let node = w.leader().await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    let before = files(&node);
    testing::damage_packs(&packs_of(&node), true);
    for n in 1..=3 {
        w.write(n).await;
        let e = pass(&node, START + n).await.unwrap_err();
        assert!(format!("{e:#}").contains("pieces"), "{e:#}");
        assert_eq!(files(&node), before, "nothing of it stays");
        let told = (n == 3).then_some("failed");
        assert_eq!(status(&w, &node).await.reason.as_deref(), told);
    }
    testing::damage_packs(&packs_of(&node), false);
    pass(&node, START + 4).await.unwrap();
    assert_eq!(status(&w, &node).await.reason, None);
    assert_whole(&node, &w.app);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_fails_keeps_no_other_waiting() {
    let w = World::new().await;
    let node = w.leader().await;
    let other = another_app(&w, &node).await;
    testing::fail_piece(&w.app, true);
    let e = pass(&node, START).await.unwrap_err();
    assert!(format!("{e:#}").contains(&w.app), "{e:#}");
    assert_eq!(pieces(&node, &w.app), []);
    assert_whole(&node, &other);
    assert_eq!(files(&node).len(), 1, "the void one is gone");
    testing::fail_piece(&w.app, false);
    pass(&node, START + 1).await.unwrap();
    assert_whole(&node, &w.app);
}

/// Another app `node` leads.
async fn another_app(w: &World, node: &Node) -> String {
    let app = deploy(&w.alice, "other").await;
    hand_lead_of(w, &app, node).await;
    app
}

/// `to` takes the lead of `app` from whichever replica has it.
async fn hand_lead_of(w: &World, app: &str, to: &Node) {
    let id = to.config.node_id;
    until(EVENTUALLY, "the lead moves", || {
        let nodes = w.c.nodes.iter().flatten();
        let hosts = nodes.filter_map(|r| r.node.hosted(app));
        for g in hosts.filter(|g| g.status().is_leader && g.status().leader != Some(id)) {
            drop(tokio::spawn(async move { g.hand_lead_to(id).await }));
        }
        to.hosted(app).is_some_and(|g| g.status().is_leader)
    })
    .await;
}

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// The rows of the app's state on the node now.
fn live_rows(node: &Node, app: &str) -> Rows {
    let mut rows = Vec::new();
    let each = |k: &[u8], v: &[u8]| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(true)
    };
    node.hosted(app).unwrap().state().scan(&[], each).unwrap();
    rows
}

/// The state of the app in `minute`, built from the node's backups, and what the build says of it.
fn build(node: &Node, app: &str, minute: u64) -> Result<(Built, Rows), BuildError> {
    build_as(node, app, minute, false)
}

fn build_as(
    node: &Node,
    app: &str,
    minute: u64,
    unproven: bool,
) -> Result<(Built, Rows), BuildError> {
    build_knowing(node, app, minute, unproven, &node.doubts_of(app))
}

/// [`build_as`], with `known` of differences beside what the files say.
fn build_knowing(
    node: &Node,
    app: &str,
    minute: u64,
    unproven: bool,
    known: &[(History, Doubt)],
) -> Result<(Built, Rows), BuildError> {
    let to = tempfile::tempdir().unwrap();
    let want = Want {
        minute,
        founding: None,
        unproven,
    };
    let asked = Asked {
        app: app.to_owned(),
        minute,
        ..Asked::default()
    };
    let built = Build {
        dir: node.config.backup_dir.as_ref().unwrap(),
        cluster_key: node.cluster_key(),
        app,
        want: &want,
        own: calimero_node::RELEASE_VERSION,
        release: "test",
        node: node.config.node_id,
        to: to.path(),
        stopping: &CancellationToken::new(),
        until: Instant::now() + EVENTUALLY,
        known,
    }
    .run(&Builds::default().start(asked).unwrap(), Room::default())?;
    let key = node.cluster_key();
    let found = calimero_node::backup::find(to.path(), key, app, &built.name).unwrap();
    let mut rows = Vec::new();
    let (group, id) = (built.plan.copy.manifest.of.group, &found.snapshot_id);
    calimero_log::read_snapshot_file(key, group, id, &found.path, |k, v| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(())
    })
    .unwrap();
    Ok((built, rows))
}

/// The manifests of the full copies of `app` the node has, the oldest first.
fn copies(node: &Node, app: &str) -> Vec<CopyManifest> {
    let dir = node.config.backup_dir.as_ref().unwrap();
    let names = copy::names(&dir.join(app)).unwrap();
    // The manifest comes last: without it a copy is not written yet.
    let written = |name: &&String| dir.join(app).join(format!("{name}.manifest")).exists();
    let look = |name: &String| Copy::look(dir, node.cluster_key(), app, name, "99.0.0").unwrap();
    names.iter().filter(written).filter_map(look).collect()
}

/// [`pass`], and the full copies that are due after it.
async fn pass_and_copies(node: &Node, minute: u64) {
    pass(node, minute).await.unwrap();
    let failed = node.write_due_copies().await;
    assert!(failed.is_empty(), "{failed:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_minute_is_built_with_the_rows_the_app_had() {
    let w = World::new().await;
    let node = w.leader().await;
    let mut had = Vec::new();
    // Quiet from the third minute to the ninth, in which every app has a row.
    for minute in START..=START + 10 {
        if !(START + 2..=START + 9).contains(&minute) {
            for value in 0..6 {
                w.write(minute * 10 + value).await;
            }
        }
        applied_everywhere(&w).await;
        pass_and_copies(&node, minute).await;
        had.push((minute, live_rows(&node, &w.app)));
    }
    // The last state is proven by the row of the next pack.
    pass_and_copies(&node, START + 11).await;
    let of = copies(&node, &w.app);
    assert_eq!(
        of.len(),
        1,
        "a new group has one at once, and then one a week"
    );
    assert_eq!(of[0].node, node.config.node_id);
    for (minute, rows) in had {
        let (built, got) = build(&node, &w.app, minute).unwrap();
        assert_eq!((built.plan.minute, built.plan.proven), (minute, true));
        assert!(
            got == rows,
            "minute {minute}: {} rows, {}",
            got.len(),
            rows.len()
        );
        assert!(built.unread.files.is_empty(), "{:?}", built.unread);
    }
    let after = build(&node, &w.app, START + 12).unwrap_err();
    assert_eq!(after.code(), "MINUTE_NOT_BACKED_UP");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_week_of_an_app_makes_one_copy_and_an_idle_one_none() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass_and_copies(&node, START).await;
    assert_eq!(copies(&node, &w.app).len(), 1);
    let week = 7 * DAY;
    // Idle since the copy.
    answered(&node, (START + 2 * week) * 60);
    pass_and_copies(&node, START + 2 * week).await;
    assert_eq!(copies(&node, &w.app).len(), 1);
    w.write(2).await;
    pass_and_copies(&node, START + 2 * week + 1).await;
    // What the node knows of it is in the directory.
    node.forget_pieces();
    answered(&node, (START + 3 * week) * 60);
    pass_and_copies(&node, START + 3 * week).await;
    assert_eq!(copies(&node, &w.app).len(), 1);
    pass_and_copies(&node, START + 3 * week + 1).await;
    let of = copies(&node, &w.app);
    assert_eq!(of.len(), 2);
    // Its last entry is the one of a week ago, as the node's own pack says.
    let times = (of[1].at, of[1].confirmed_at);
    let minute = |at| (START + at * week + 1) * 60;
    assert_eq!(times, (minute(2), Some(minute(3))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pass_has_the_full_copies_written_that_are_due() {
    let w = World::new().await;
    let node = w.leader().await;
    testing::hold_copies(&node.config.data_dir, false);
    w.write(1).await;
    pass(&node, START).await.unwrap();
    let copied = || copies(&node, &w.app).len() == 1;
    until(EVENTUALLY, "the copy is written", copied).await;
}

/// The log is cut past the last pack while the node writes none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn after_a_gap_a_copy_is_due_at_once_and_what_follows_is_built() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass_and_copies(&node, START).await;
    for value in 2..8 {
        w.write(value).await;
    }
    let g = node.hosted(&w.app).unwrap();
    let cut = g.applied() - 1;
    g.snapshot_through(cut, EVENTUALLY).await.unwrap();
    g.purge_log_through(cut, EVENTUALLY).await.unwrap();
    pass(&node, START + 1).await.unwrap();
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("gap"));
    assert_eq!(gaps(&w, &node).await, ["0", "0", "1"]);
    // One that fails is still due.
    let dir = node.config.backup_dir.as_ref().unwrap();
    std::fs::rename(dir.join(&w.app), dir.join("aside")).unwrap();
    std::fs::write(dir.join(&w.app), b"in the way").unwrap();
    assert_eq!(node.write_due_copies().await.len(), 1);
    std::fs::remove_file(dir.join(&w.app)).unwrap();
    std::fs::rename(dir.join("aside"), dir.join(&w.app)).unwrap();
    assert_eq!(node.write_due_copies().await.len(), 0);
    pass_and_copies(&node, START + 1).await;
    assert_eq!(status(&w, &node).await.reason, None);
    let of = pieces(&node, &w.app);
    let last = of.last().unwrap();
    assert!(last.1 > of[of.len() - 2].2 + 1, "a gap: {of:?}");
    assert_eq!(copies(&node, &w.app).len(), 2);
    w.write(9).await;
    pass_and_copies(&node, START + 2).await;
    let (_, got) = build_as(&node, &w.app, START + 2, true).unwrap();
    assert!(got == live_rows(&node, &w.app));
}

/// The app's lead goes to another node and comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_writer_that_comes_back_goes_on_from_its_mark() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass_and_copies(&node, START).await;
    let own = node.config.node_id;
    let other =
        w.c.nodes
            .iter()
            .flatten()
            .find(|r| r.node.config.node_id != own);
    let other = Arc::clone(&other.unwrap().node);
    hand_lead(&w, &node, &other).await;
    w.write(2).await;
    pass_and_copies(&node, START + 1).await;
    pass_and_copies(&other, START + 1).await;
    assert_eq!(
        pieces(&node, &w.app).len(),
        1,
        "it writes for the app no more"
    );
    assert_whole(&other, &w.app);
    assert_eq!(copies(&other, &w.app).len(), 1, "none of its own before");
    hand_lead(&w, &other, &node).await;
    w.write(3).await;
    pass_and_copies(&node, START + 2).await;
    assert_whole(&node, &w.app);
    assert_eq!(copies(&node, &w.app).len(), 1);
    hand_lead(&w, &node, &other).await;
    w.write(4).await;
    pass_and_copies(&other, START + 11).await;
    assert_eq!(copies(&other, &w.app).len(), 1, "it goes on from its own");
}

async fn hand_lead(w: &World, from: &Node, to: &Node) {
    let id = to.config.node_id;
    eventually(EVENTUALLY, "the lead moves", || async {
        if to.hosted(&w.app).unwrap().status().is_leader {
            return Ok(());
        }
        // An election may have given a third node the lead.
        let leads = w.c.app_leader(&w.app).and_then(|i| w.c.nodes[i].as_ref());
        let group = leads.map_or(from, |r| &r.node).hosted(&w.app).unwrap();
        let by = tokio::time::Instant::now() + Duration::from_secs(2);
        let term = (group.transfer_leader(id, by).await).map_err(|e| e.to_string())?;
        let led = group.led_by_another(term, by).await;
        Err(format!("asked in term {term}, then led by {led:?}"))
    })
    .await;
    until(EVENTUALLY, "every node knows it", || {
        let mut nodes = w.c.nodes.iter().flatten();
        nodes.all(|r| r.node.hosted(&w.app).unwrap().status().leader == Some(id))
    })
    .await;
}

async fn applied_everywhere(w: &World) {
    let applied = |n: &Node| n.hosted(&w.app).map(|g| g.applied());
    let holds = |n: &Node| n.sys(|s| s.apps.records[&w.app].replicas.contains(&n.config.node_id));
    until(EVENTUALLY, "every replica applied the same", || {
        let all: BTreeSet<Option<u64>> = (w.c.nodes.iter().flatten())
            .filter(|r| holds(&r.node))
            .map(|r| applied(&r.node))
            .collect();
        all.len() == 1 && !all.contains(&None)
    })
    .await;
}

/// The index each row of the app in the node's packs is proven at, by minute.
fn proofs(node: &Node, app: &str) -> Vec<(u64, Option<u64>)> {
    let packs = read(node);
    let rows = packs
        .iter()
        .flat_map(|p| p.rows.iter().map(|r| (p.minute, r)));
    rows.filter(|(_, r)| r.of.app == app)
        .map(|(minute, r)| (minute, r.proof.as_ref().map(|p| p.at.index)))
        .collect()
}

/// The app's rows in the node's packs, the oldest first, with their minutes.
fn rows_of(node: &Node, app: &str) -> Vec<(u64, Row)> {
    let of = read(node).into_iter();
    let of = of.flat_map(|p| p.rows.into_iter().map(move |r| (p.minute, r)));
    of.filter(|(_, r)| r.of.app == app).collect()
}

/// How the proof of the app's newest row ended.
fn proving(node: &Node, app: &str) -> Proving {
    rows_of(node, app).pop().unwrap().1.proving
}

/// The public URLs of the nodes that do not write for the app.
fn others(w: &World, writer: &Arc<Node>) -> Vec<String> {
    let nodes = w.c.nodes.iter().flatten();
    nodes
        .filter(|r| !Arc::ptr_eq(&r.node, writer))
        .map(|r| r.node.config.public_url.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_went_idle_is_proven_by_a_row_of_its_own() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    let last = node.hosted(&w.app).unwrap().applied();
    assert_eq!(proofs(&node, &w.app), [(START, Some(last))]);
    // No other node says what it has: the state is not proven, and the pieces go on.
    let others = others(&w, &node);
    others
        .iter()
        .for_each(|url| testing::hide_digests(url, true));
    w.write(2).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START + 1).await;
    pass_and_copies(&node, START + 2).await;
    assert_eq!(proofs(&node, &w.app)[1..], [(START + 1, Some(last))]);
    assert_eq!(proving(&node, &w.app), Proving::NotYet);
    let e = build(&node, &w.app, START + 1).unwrap_err();
    assert_eq!(e.code(), "NOT_PROVEN");
    others
        .iter()
        .for_each(|url| testing::hide_digests(url, false));
    pass_and_copies(&node, START + 3).await;
    pass_and_copies(&node, START + 4).await;
    assert_eq!(proofs(&node, &w.app)[2..], [(START + 3, Some(last + 1))]);
    assert_eq!(proving(&node, &w.app), Proving::Proven);
    let rows = live_rows(&node, &w.app);
    // After a start too a row carries the last there is.
    node.forget_pieces();
    others
        .iter()
        .for_each(|url| testing::hide_digests(url, true));
    w.write(3).await;
    pass_and_copies(&node, START + 5).await;
    let of = proofs(&node, &w.app).pop();
    assert_eq!(of, Some((START + 5, Some(last + 1))));
    let (built, got) = build(&node, &w.app, START + 2).unwrap();
    assert!(built.plan.proven && got == rows);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_full_copy_waits_for_its_proof_and_an_app_that_differs_gets_none() {
    let w = World::new().await;
    let node = w.leader().await;
    let others = others(&w, &node);
    let proven = || {
        let dir = node.config.backup_dir.as_ref().unwrap();
        let files = std::fs::read_dir(dir.join(&w.app)).unwrap();
        let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
        names.filter(|n| n.ends_with(".proof")).count()
    };
    others
        .iter()
        .for_each(|url| testing::hide_digests(url, true));
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    assert_eq!((copies(&node, &w.app).len(), proven()), (1, 0));
    others
        .iter()
        .for_each(|url| testing::hide_digests(url, false));
    // Now by what the replicas recorded on both sides of the copy.
    for value in 2..20 {
        w.write(value).await;
    }
    applied_everywhere(&w).await;
    pass_and_copies(&node, START + 1).await;
    assert_eq!(proven(), 1);
    pass_and_copies(&node, START + 2).await;
    assert!(build(&node, &w.app, START + 1).unwrap().0.plan.proven);
}

/// The replicas agree with each other on another state than the writer has.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn nothing_of_an_app_that_differs_is_proven_until_the_operator_decides() {
    let w = World::new().await;
    let node = w.leader().await;
    let others = others(&w, &node);
    others
        .iter()
        .for_each(|url| testing::tell_other_digests(url, true));
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    let row = rows_of(&node, &w.app).pop().unwrap().1;
    let known = (row.proving, row.doubt.map(|d| (d.open, d.decided_at)));
    let expected = (Proving::Differ, Some((true, None)));
    assert_eq!(known, expected, "root knows none yet");
    pass_and_copies(&node, START + 1).await;
    let group = node.hosted(&w.app).unwrap().id();
    assert!(node.differs(group));
    // They agree again, and which state was right is still not known.
    others
        .iter()
        .for_each(|url| testing::tell_other_digests(url, false));
    let dir = node.config.backup_dir.as_ref().unwrap().join(&w.app);
    let before = copies_of(&node, &w.app).remove(0);
    std::fs::remove_file(dir.join(&before)).unwrap();
    w.write(2).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START + 2).await;
    assert_eq!(proving(&node, &w.app), Proving::Differ, "root holds it");
    // Another copy, of a state that they have alike.
    pass_and_copies(&node, START + 13).await;
    assert!(copies_of(&node, &w.app).iter().any(|name| *name != before));
    assert!(proofs(&node, &w.app).iter().all(|(_, p)| p.is_none()));
    let files = std::fs::read_dir(&dir).unwrap();
    let mut names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
    assert!(names.all(|n| !n.ends_with(".proof")));
    assert_whole(&node, &w.app);
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("differs"));
    let not_good = metric(&w, &node, "calimero_backup_groups_not_good").await;
    assert_ne!(not_good, "0");
}

/// Has root's log record that the `nth` other replica had another state than `node` at `index`.
async fn differ(w: &World, node: &Node, index: u64, nth: usize) {
    let mut nodes = w.c.nodes.iter().flatten();
    let root = nodes.find(|r| r.node.system.status().is_leader).unwrap();
    let voters = root.node.sys(|s| s.apps.records[&w.app].replicas.clone());
    let own = node.config.node_id;
    let wrong = *voters.iter().filter(|id| **id != own).nth(nth).unwrap();
    let digest = |id: &u64| (*id, hex::encode([u8::from(*id == wrong); 32]));
    let report = SystemCmd::ReportDifference {
        app_id: w.app.clone(),
        group: root.node.sys(|s| s.apps.records[&w.app].group),
        index,
        version: calimero_log::DIGEST_VERSION,
        digests: voters.iter().map(digest).collect(),
        more: false,
        founding: root.node.sys(|s| s.founding_id.clone()),
        agreed: [].into(),
        confirmed: Some(root.node.config.node_id),
        by: root.node.config.node_id,
        at: calimero_node::types::now_ms(),
    };
    let _reported = root.node.sys_write(&report).await.unwrap();
}

/// The operator's decision on that: the state most of them had was right.
async fn decide(w: &World, node: &Arc<Node>) {
    let ops = ops_of(w, node).await;
    let open = wire(ops.ops().differences().await.unwrap());
    let sighting = &open["items"][0]["sightings"][0];
    let body = json!({
        "group": open["items"][0]["group"], "index": sighting["index"], "seen": sighting["seen"],
        "right": sighting["sides"][0]["digest"],
    });
    let path = format!("ops/apps/{}/digest-difference", w.app);
    let _decided = ops_signed(&ops, &path, body).await.unwrap();
}

/// The whole way, over the operator's routes: packs each minute and a full copy, the state of an
/// earlier minute built from them and restored, and the app has what it had then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_earlier_minute_is_built_from_what_was_written_and_restored() {
    let w = World::new().await;
    let (node, had) = with_a_copy_and_packs(&w).await;
    let group = node.hosted(&w.app).unwrap().id();

    let ops = ops_of(&w, &node).await;
    let built = ops.ops().build(&w.app, START + 1, None, None, None).await;
    let built = wire(built.unwrap());
    assert_eq!(built["proven"], json!(true), "{built}");
    let body = json!({ "built": built["name"] });
    let path = format!("ops/apps/{}/restore", w.app);
    let _restored = ops_signed(&ops, &path, body).await.unwrap();
    let now = w.leader().await;
    assert_ne!(now.hosted(&w.app).unwrap().id(), group);
    let rows = live_rows(&now, &w.app);
    let given = crate::builds::given_back;
    assert!(given(&rows) == given(&had[1]), "not as it was");
    assert!(given(&rows) != given(&had[3]), "it went on since");
    w.write(1).await;
}

/// Four minutes of the app with a full copy and packs, and the rows it had at the end of each.
async fn with_a_copy_and_packs(w: &World) -> (Arc<Node>, Vec<Rows>) {
    let node = w.leader().await;
    let mut had = Vec::new();
    for minute in START..START + 4 {
        for value in 0..6 {
            w.write(minute * 10 + value).await;
        }
        applied_everywhere(w).await;
        pass_and_copies(&node, minute).await;
        had.push(live_rows(&node, &w.app));
    }
    pass_and_copies(&node, START + 4).await;
    assert_eq!(copies(&node, &w.app).len(), 1);
    (node, had)
}

/// That a restore was refused for the full copy, and says how the app is restored.
fn refused_for_a_copy(e: &Error, app: &str) {
    assert_eq!(e.code(), Some("UNKNOWN_BACKUP_FORMAT"), "{e}");
    let said = e.to_string();
    for part in [
        "is a full copy",
        &format!("ops build {app} --minute"),
        &format!("ops restore {app} --built"),
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("newer one"), "{said}");
}

/// Neither named nor as the newest backup is a full copy restored, also with a whole state of the
/// app beside it: the older state would come back without a word.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_refuses_a_full_copy_and_says_how_to_restore_it() {
    let w = World::new().await;
    let (node, _had) = with_a_copy_and_packs(&w).await;
    let ops = ops_of(&w, &node).await;
    let path = format!("ops/apps/{}/restore", w.app);
    let group = node.hosted(&w.app).unwrap().id();
    let copy = copies_of(&node, &w.app).remove(0);
    for body in [json!({}), json!({ "backup": copy })] {
        let e = ops_signed(&ops, &path, body).await.unwrap_err();
        refused_for_a_copy(&e, &w.app);
    }
    let _all = node.backup_everything().await.unwrap();
    let whole = snapshot(&node, &w.app);
    let e = ops_signed(&ops, &path, json!({})).await.unwrap_err();
    refused_for_a_copy(&e, &w.app);
    assert_eq!(node.hosted(&w.app).unwrap().id(), group, "nothing changed");
    let named = ops_signed(&ops, &path, json!({ "backup": whole })).await;
    assert_eq!(named.unwrap()["backup"]["name"], json!(whole));
}

/// The old cluster's backups, as an upload of every node's directory leaves them.
async fn collected(nodes: &[Option<Running>], minute: u64) -> tempfile::TempDir {
    let store = tempfile::tempdir().unwrap();
    for r in nodes.iter().flatten() {
        pass(&r.node, minute).await.unwrap();
        let dir = r.node.config.backup_dir.as_ref().unwrap();
        crate::restore::collect(dir, store.path());
    }
    store
}

/// Every file under `dir`, with its bytes.
pub(crate) fn all_files(dir: &std::path::Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(all_files(&path));
        } else {
            let bytes = std::fs::read(&path).unwrap();
            let _new = all.insert(path, bytes);
        }
    }
    all
}

/// A cluster founded again from backups with a full copy and packs of an app: the founder builds
/// the app's state from the directory it was founded from, also once its own holds later ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_comes_back_from_a_copy_and_packs_after_a_founding() {
    let mut w = World::new().await;
    let (_node, had) = with_a_copy_and_packs(&w).await;
    let name = w.c.name.clone();
    let store = collected(&w.c.nodes, START + 5).await;
    for i in 0..3 {
        w.c.stop(i).await;
    }
    let before = all_files(store.path());

    let new = crate::restore::found_again(&name, store.path()).await;
    let founder = Arc::clone(&new.nodes[0].as_ref().unwrap().node);
    let ops = new.client(0);
    ops.use_api_key("ops-secret").await;
    let path = format!("ops/apps/{}/restore", w.app);
    let e = ops_signed(&ops, &path, json!({})).await.unwrap_err();
    assert_eq!(e.code(), Some("UNKNOWN_BACKUP_FORMAT"), "{e}");

    let built = ops.ops().build(&w.app, START + 1, None, None, None).await;
    let built = wire(built.unwrap());
    assert_eq!(built["proven"], json!(true), "{built}");
    let body = json!({ "built": built["name"] });
    let _restored = ops_signed(&ops, &path, body).await.unwrap();
    let now = leader_of(&new, &w.app).await;
    let given = crate::builds::given_back;
    assert!(
        given(&live_rows(&now, &w.app)) == given(&had[1]),
        "not as it was"
    );

    let alice = new.client(0);
    let _s = alice.sign_in(&mut w.pk).await.unwrap();
    set(&alice, &w.app, 1).await;
    let _own = founder.backup().await.unwrap();

    // Once the founder's own directory has a copy of the app, it is asked first.
    let own = founder.config.backup_dir.as_ref().unwrap();
    crate::builds::copy_now(&now, &w.app, own, START + 9).await;
    let e = ops.ops().build(&w.app, START + 2, None, None, None).await;
    assert_eq!(e.unwrap_err().code(), Some("MINUTE_NOT_BACKED_UP"));
    let founding = built["founding"].as_str();
    let built = ops
        .ops()
        .build(&w.app, START + 2, founding, None, None)
        .await;
    let built = wire(built.unwrap());
    assert_eq!(built["proven"], json!(true), "{built}");
    assert_eq!(built["founding"].as_str(), founding);
    assert!(all_files(store.path()) == before, "written to");
}

/// The bytes of a built state's files come from beside the backups the cluster was founded from.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_files_of_a_built_state_come_back_after_a_founding() {
    let (mut w, node) = with_a_file().await;
    for minute in START..START + 3 {
        pass_and_copies(&node, minute).await;
    }
    assert_eq!(copies(&node, &w.app).len(), 1);
    drop(node);
    let name = w.c.configs[0].cluster.clone();
    let store = collected(&w.c.nodes, START + 3).await;
    for i in 0..3 {
        w.c.stop(i).await;
    }
    let before = all_files(store.path());

    w.c = crate::common::Cluster::start_with(3, |config| {
        config.cluster.clone_from(&name);
        if config.node_id == 1 {
            config.restore_from = Some(store.path().to_owned());
        }
    })
    .await;
    let ops = w.c.client(0);
    ops.use_api_key("ops-secret").await;
    let built = ops.ops().build(&w.app, START + 1, None, None, None).await;
    let built = wire(built.unwrap());
    assert_eq!(built["proven"], json!(true), "{built}");
    assert_eq!(built["missingSegments"], json!([]), "{built}");
    let path = format!("ops/apps/{}/restore", w.app);
    let body = json!({ "built": built["name"] });
    let _restored = ops_signed(&ops, &path, body).await.unwrap();

    let alice = w.c.client(0);
    let _s = alice.sign_in(&mut w.alice_pk).await.unwrap();
    let streamed = egress::stream(&w, &alice).await.unwrap();
    assert!(streamed == egress::file_bytes(), "not the file's bytes");
    assert!(all_files(store.path()) == before, "written to");
}

/// The code a request for the app's state in `minute` ends with, `None` once it is built.
async fn asked(w: &World, node: &Arc<Node>, minute: u64) -> Option<String> {
    let ops = ops_of(w, node).await;
    let built = ops.ops().build(&w.app, minute, None, None, None).await;
    match built {
        Ok(b) => {
            assert!(wire(b)["proven"] == json!(true), "built, and not as proven");
            None
        }
        Err(Error::Api { code, .. }) => Some(code),
        Err(e) => panic!("{e}"),
    }
}

/// A difference found after its copy was proven takes that proof away, first by root's log alone
/// and then by the packs alone, until it is decided and the state proven anew.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_late_difference_takes_the_proof_of_an_earlier_state_away() {
    let w = World::new().await;
    let node = w.leader().await;
    let code = |built: Result<_, BuildError>| built.err().map(|e| e.code().to_owned());
    // A cluster founded from the files alone has no root to ask.
    let by_files = || code(build_knowing(&node, &w.app, START, false, &[]));
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    pass(&node, START + 1).await.unwrap();
    let refused = Some("NOT_PROVEN".to_owned());
    assert_eq!((asked(&w, &node, START).await, by_files()), (None, None));

    differ(&w, &node, 1, 0).await;
    assert_eq!(by_files(), None, "no pack says it yet");
    assert_eq!(asked(&w, &node, START).await, refused);
    pass(&node, START + 2).await.unwrap();
    assert_eq!(by_files(), refused);

    decide(&w, &node).await;
    assert_eq!(asked(&w, &node, START).await, refused, "proven before it");
    pass(&node, START + 3).await.unwrap();
    assert_eq!((asked(&w, &node, START).await, by_files()), (None, None));
}

/// A build on the node that found a difference counts it before root's log has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_only_this_node_knows_counts_against_its_apps_log() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    pass(&node, START + 1).await.unwrap();
    let code = || {
        let built = build(&node, &w.app, START);
        built.err().map(|e| e.code().to_owned())
    };
    assert_eq!(code(), None);
    node.set_system_outage(true);
    let digests = [
        (node.config.node_id, StateDigest::default()),
        (9, StateDigest::of_row(b"k", b"v")),
    ];
    let group = node.hosted(&w.app).unwrap().id();
    node.note_difference(group, 1, &digests.into());
    assert_eq!(code().as_deref(), Some("NOT_PROVEN"));
    assert_eq!(node.doubts_of("another"), []);
    node.set_system_outage(false);
}

/// ... also of one only root's log tells of, and no answer from before the decision counts after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_proof_is_of_the_time_after_the_last_decision() {
    let w = World::new().await;
    let node = w.leader().await;
    let last = |minute| {
        let of = proofs(&node, &w.app).pop().unwrap();
        assert_eq!(of.0, minute, "no row of that minute");
        of.1
    };
    let applied = || Some(node.hosted(&w.app).unwrap().applied());
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    assert_eq!(last(START), applied(), "none was ever found");

    // An idle app's packs say so within a minute, and which decisions there were since.
    let doubt = |minute| {
        let (of, row) = rows_of(&node, &w.app).pop().unwrap();
        assert_eq!(of, minute, "no row of that minute");
        let doubt = row.doubt.unwrap();
        (doubt.from, doubt.open, doubt.decided_at)
    };
    differ(&w, &node, 1, 0).await;
    pass(&node, START + 1).await.unwrap();
    assert_eq!((last(START + 1), doubt(START + 1)), (None, (1, true, None)));
    assert_eq!(proving(&node, &w.app), Proving::Differ);
    decide(&w, &node).await;
    pass(&node, START + 2).await.unwrap();
    assert_eq!(last(START + 2), applied(), "an idle app is proven anew");
    let (from, open, first) = doubt(START + 2);
    assert_eq!((from, open), (1, false));
    let proof = rows_of(&node, &w.app).pop().unwrap().1.proof.unwrap();
    assert!(first.is_some() && proof.decided_at == first);
    let rows = rows_of(&node, &w.app).len();
    pass(&node, START + 3).await.unwrap();
    assert_eq!(rows_of(&node, &w.app).len(), rows, "nothing new");

    w.write(2).await;
    applied_everywhere(&w).await;
    differ(&w, &node, applied().unwrap(), 1).await;
    pass(&node, START + 4).await.unwrap();
    assert_eq!(last(START + 4), None, "one is open");
    assert_eq!(doubt(START + 4), (1, true, first));
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("differs"));

    w.write(3).await;
    applied_everywhere(&w).await;
    let dir = &node.config.data_dir;
    testing::hold_proofs(dir, true);
    let passes = tokio::spawn({
        let node = Arc::clone(&node);
        async move { pass(&node, START + 5).await }
    });
    until(EVENTUALLY, "it is about to ask", || {
        testing::holds_proofs(dir)
    })
    .await;
    decide(&w, &node).await;
    testing::hold_proofs(dir, false);
    passes.await.unwrap().unwrap();
    assert_eq!(last(START + 5), None, "it was decided meanwhile");
    pass(&node, START + 6).await.unwrap();
    let proven = applied();
    assert_eq!(last(START + 6), proven);
    assert!(doubt(START + 6).2 > first);

    // After a start the packs say which decision it was given after.
    node.forget_pieces();
    let others = others(&w, &node);
    others
        .iter()
        .for_each(|url| testing::hide_digests(url, true));
    w.write(4).await;
    applied_everywhere(&w).await;
    pass(&node, START + 7).await.unwrap();
    assert_eq!(last(START + 7), proven);

    // Decided on, but the wrong replica is as it was: they still differ.
    others
        .iter()
        .for_each(|url| testing::hide_digests(url, false));
    testing::tell_other_digests(&others[1], true);
    w.write(5).await;
    applied_everywhere(&w).await;
    pass(&node, START + 8).await.unwrap();
    assert_eq!(proving(&node, &w.app), Proving::Differ);
    assert!(!doubt(START + 8).1);
}

/// A node that root's leader does not answer does not know whether the replicas differ.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn without_an_answer_of_root_nothing_is_proven() {
    let w = World::new().await;
    let node = w.leader().await;
    let good = || async {
        let found = status(&w, &node).await;
        (found.good, found.reason)
    };
    let cut_off = |minute| {
        let node = Arc::clone(&node);
        async move {
            node.set_system_outage(true);
            let _root_fails = pass(&node, minute).await;
            node.set_system_outage(false);
        }
    };
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    // Proven, and idle since: for ten minutes that is enough.
    cut_off(START + 1).await;
    assert_eq!(good().await, (true, None));
    cut_off(START + 11).await;
    assert_eq!(good().await, (false, Some("notProven".into())));
    w.write(2).await;
    applied_everywhere(&w).await;
    cut_off(START + 12).await;
    assert_eq!(proofs(&node, &w.app).pop(), Some((START + 12, None)));
    assert_eq!(proving(&node, &w.app), Proving::NotYet);
    pass(&node, START + 13).await.unwrap();
    let applied = node.hosted(&w.app).unwrap().applied();
    assert_eq!(
        proofs(&node, &w.app).pop(),
        Some((START + 13, Some(applied)))
    );
    assert_eq!(good().await, (true, None));

    // Of a difference it knows of it still tells, and of one root's log does not have yet.
    differ(&w, &node, applied, 0).await;
    let group = node.hosted(&w.app).unwrap().id();
    pass(&node, START + 14).await.unwrap();
    let digests = [
        (node.config.node_id, StateDigest::default()),
        (9, StateDigest::of_row(b"k", b"v")),
    ];
    node.note_difference(group, 1, &digests.into());
    assert_eq!(
        node.doubt_of(&w.app, group).map(|d| (d.from, d.open)),
        Some((1, true))
    );
    w.write(3).await;
    applied_everywhere(&w).await;
    cut_off(START + 15).await;
    let (minute, row) = rows_of(&node, &w.app).pop().unwrap();
    assert_eq!((minute, row.proving), (START + 15, Proving::Differ));
}

/// A row and a copy say when the app's last entry was applied, not when they were written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_row_and_a_copy_say_when_their_last_entry_was_applied() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    let wrote = std::time::Instant::now();
    tokio::time::sleep(Duration::from_secs(3)).await;
    pass_and_copies(&node, START).await;
    let most = wrote.elapsed().as_secs() + 1;
    let (_, row) = rows_of(&node, &w.app).pop().unwrap();
    let at = row.at.unwrap();
    assert!(
        (START * 60 - most..=START * 60 - 3).contains(&at),
        "{at} for a pass at {}",
        START * 60
    );
    assert_eq!(row.confirmed_at, Some(START * 60));
    let copy = copies(&node, &w.app).remove(0);
    assert_eq!((copy.at, copy.confirmed_at), (at, Some(START * 60)));
    assert!(!row.guessed && !row.pieces[0].end.guessed && !copy.guessed);

    // ... and so does the row a quiet app has every hour.
    pass(&node, START + 60).await.unwrap();
    let (minute, row) = rows_of(&node, &w.app).pop().unwrap();
    assert_eq!((minute, row.pieces.len()), (START + 60, 0));
    assert_eq!(row.at, Some(at));
    assert_eq!(row.confirmed_at, Some((START + 60) * 60));
}

/// The pass begins in one minute and reads the log in the next: the pack has the first one's name.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pass_over_the_end_of_a_minute_dates_what_it_read_after_it() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    let dir = &node.config.data_dir;
    testing::hold_proofs(dir, true);
    let passes = tokio::spawn({
        let node = Arc::clone(&node);
        async move { pass(&node, START).await }
    });
    until(EVENTUALLY, "it is about to ask", || {
        testing::holds_proofs(dir)
    })
    .await;
    let next = (START + 1) * 60 + 5;
    testing::backup_clock(dir, next);
    w.write(2).await;
    applied_everywhere(&w).await;
    testing::hold_proofs(dir, false);
    passes.await.unwrap().unwrap();
    let (minute, row) = rows_of(&node, &w.app).pop().unwrap();
    let applied = node.hosted(&w.app).unwrap().applied();
    assert_eq!((minute, row.committed.unwrap().index), (START, applied));
    // The entry came after the clock moved, and what moved with it passed since.
    assert!(row.at > Some((START + 1) * 60), "{:?}", row.at);
    assert_eq!(row.confirmed_at, Some(next));
    pass(&node, START + 1).await.unwrap();
    assert_whole(&node, &w.app);
}

/// An entry comes while the node asks where the log ends, a minute after it took the time. What it
/// writes says nothing of that minute, unless the entry is in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_row_and_no_copy_is_confirmed_past_an_entry_it_lacks() {
    for at in [EndsAsked::Before, EndsAsked::Answered] {
        let w = World::new().await;
        let node = w.leader().await;
        let dir = &node.config.data_dir;
        let applied = || node.hosted(&w.app).unwrap().applied();
        // Writes `value` a minute after `writes` took the time, while it waits.
        let meanwhile = |value, writes: tokio::task::JoinHandle<()>, minute: u64| {
            let w = &w;
            async move {
                until(EVENTUALLY, "it asks", || testing::holds_ends(dir)).await;
                testing::backup_clock(dir, (minute + 1) * 60 + 5);
                w.write(value).await;
                applied_everywhere(w).await;
                testing::hold_ends(dir, None);
                writes.await.unwrap();
            }
        };
        w.write(1).await;
        applied_everywhere(&w).await;
        testing::hold_ends(dir, Some(at));
        let passes = tokio::spawn({
            let node = Arc::clone(&node);
            async move { pass(&node, START).await.unwrap() }
        });
        meanwhile(2, passes, START).await;
        let (_, row) = rows_of(&node, &w.app).pop().unwrap();
        assert_eq!(row.committed.unwrap().index, applied(), "{at:?}");
        assert_eq!(row.confirmed_at, Some(START * 60), "{at:?}");

        let last = applied();
        testing::backup_clock(dir, (START + 2) * 60);
        testing::hold_ends(dir, Some(at));
        let copy = tokio::spawn({
            let node = Arc::clone(&node);
            async move { assert!(node.write_due_copies().await.is_empty()) }
        });
        meanwhile(3, copy, START + 2).await;
        let copy = copies(&node, &w.app).remove(0);
        assert_eq!(copy.last.index, last, "{at:?}");
        let confirmed = (at == EndsAsked::Answered).then_some((START + 2) * 60);
        assert_eq!(copy.confirmed_at, confirmed, "{at:?}");
    }
}

/// An idle app's leader changes to a node that started after the last write: the minutes before are
/// built as they were, also from its files.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn minutes_before_a_change_of_leader_are_built_of_an_idle_app() {
    let mut w = World::new().await;
    let first = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&first, START).await;
    pass(&first, START + 10).await.unwrap();
    let (last, had) = (
        first.hosted(&w.app).unwrap().applied(),
        live_rows(&first, &w.app),
    );

    let ours = |r: &Option<Running>| !r.as_ref().is_some_and(|r| Arc::ptr_eq(&r.node, &first));
    let i = w.c.nodes.iter().position(ours).unwrap();
    let mut config = w.c.nodes[i].as_ref().unwrap().node.config.clone();
    config.bootstrap = false;
    w.c.stop(i).await;
    let mut started = calimero_node::run(config.clone()).await;
    // The stopped node's tasks may hold its store for a moment.
    for _ in 0..100 {
        if started.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        started = calimero_node::run(config.clone()).await;
    }
    w.c.nodes[i] = Some(started.unwrap());
    let second = Arc::clone(&w.c.nodes[i].as_ref().unwrap().node);
    until(EVENTUALLY, "it has the app again", || {
        let g = second.hosted(&w.app);
        g.is_some_and(|g| g.applied() >= last && g.status().leader.is_some())
    })
    .await;
    answered(&second, START * 60);
    hand_lead(&w, &first, &second).await;
    applied_everywhere(&w).await;
    pass_and_copies(&second, START + 30).await;
    pass(&second, START + 40).await.unwrap();
    // One directory, as the operator has them.
    let (from, to) = (&second.config.backup_dir, &first.config.backup_dir);
    let (from, to) = (from.as_ref().unwrap(), to.as_ref().unwrap());
    let mut both = 0;
    for f in std::fs::read_dir(from.join("pieces")).unwrap() {
        let f = f.unwrap();
        both += std::fs::copy(f.path(), to.join("pieces").join(f.file_name())).unwrap();
    }
    assert_ne!(both, 0);
    for minute in [START + 1, START + 10] {
        let (built, rows) = build(&first, &w.app, minute).unwrap();
        assert_eq!((built.plan.end.index, &rows), (last, &had), "{minute}");
    }
}

/// A restore during a difference between the replicas brings a state nobody decided on into the
/// app's next group: nothing there is proven until the operator decided.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_open_difference_goes_with_the_app_into_its_next_group() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    w.write(2).await;
    applied_everywhere(&w).await;
    pass(&node, START + 1).await.unwrap();
    let left = node.hosted(&w.app).unwrap().id();
    let ops = ops_of(&w, &node).await;
    let built = ops.ops().build(&w.app, START, None, None, None).await;
    let body = json!({ "built": wire(built.unwrap())["name"] });
    differ(&w, &node, node.hosted(&w.app).unwrap().applied(), 0).await;
    let path = format!("ops/apps/{}/restore", w.app);
    let _restored = ops_signed(&ops, &path, body).await.unwrap();

    let node = w.leader().await;
    let group = node.hosted(&w.app).unwrap().id();
    assert_ne!(group, left);
    answered(&node, START * 60);
    w.write(3).await;
    applied_everywhere(&w).await;
    let newest = |minute| {
        let (of, row) = rows_of(&node, &w.app).pop().unwrap();
        assert_eq!((of, row.of.group), (minute, group));
        row
    };
    pass_and_copies(&node, START + 2).await;
    let row = newest(START + 2);
    assert_eq!((row.proving, row.proof), (Proving::Differ, None));
    assert_eq!(row.doubt.map(|d| (d.from, d.open)), Some((0, true)));
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("differs"));

    // Of the group the app left no replica is there to be named right.
    let ops = ops_of(&w, &node).await;
    let open = node.open_differences().remove(&left).unwrap();
    let path = format!("ops/apps/{}/digest-difference", w.app);
    let body = json!({ "group": left, "seen": open.seen(left) });
    let _decided = ops_signed(&ops, &path, body).await.unwrap();
    pass(&node, START + 3).await.unwrap();
    let row = newest(START + 3);
    let (proof, doubt) = (row.proof.unwrap(), row.doubt.unwrap());
    assert_eq!(proof.at.index, node.hosted(&w.app).unwrap().applied());
    assert_eq!((doubt.from, doubt.open), (0, false));
    assert!(doubt.decided_at.is_some() && proof.decided_at == doubt.decided_at);
    let built = build(&node, &w.app, START + 3).unwrap().0;
    assert_eq!(built.plan.not_proven, None);
}

/// Two nodes write a pack of one minute, each the log as far as it had it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn both_leaders_of_a_minute_date_the_end_each_wrote() {
    let w = World::new().await;
    let first = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    pass(&first, START).await.unwrap();
    let (_, before) = rows_of(&first, &w.app).pop().unwrap();
    let second = {
        let mut nodes = w.c.nodes.iter().flatten();
        Arc::clone(&nodes.find(|r| !Arc::ptr_eq(&r.node, &first)).unwrap().node)
    };
    hand_lead(&w, &first, &second).await;
    w.write(2).await;
    applied_everywhere(&w).await;
    testing::backup_clock(&second.config.data_dir, START * 60 + 40);
    second.backup().await.map(drop).unwrap();
    let (minute, after) = rows_of(&second, &w.app).pop().unwrap();
    assert_eq!(minute, START);
    assert!(before.complete && after.complete);
    assert!(before.committed < after.committed && before.at < after.at);
    assert!(after.at <= after.confirmed_at);
    assert_eq!(after.confirmed_at, Some(START * 60 + 40));
    assert_whole(&second, &w.app);
}

/// A leader without its majority may hold entries that another leader's replace.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_cut_off_from_its_majority_says_no_minute_is_complete() {
    let mut w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    let confirmed = node.hosted(&w.app).unwrap().applied();
    let complete = |node: &Node| -> Vec<(u64, bool)> {
        let of = read(node).into_iter();
        let of = of.flat_map(|p| p.rows.into_iter().map(move |r| (p.minute, r)));
        let ours = of.filter(|(_, r)| r.of.app == w.app);
        ours.map(|(minute, r)| (minute, r.complete)).collect()
    };
    assert_eq!(complete(&node), [(START, true)]);
    w.write(2).await;
    applied_everywhere(&w).await;
    let own = node.config.node_id;
    let away: Vec<usize> = (0..3).filter(|i| *i as u64 + 1 != own).collect();
    let mut configs = Vec::new();
    for i in &away {
        configs.push(w.c.nodes[*i].as_ref().unwrap().node.config.clone());
        w.c.stop(*i).await;
    }
    let _behind = pass(&node, START + 1).await;
    assert_eq!(complete(&node), [(START, true), (START + 1, false)]);
    let built = build_as(&node, &w.app, START + 1, true).unwrap().0;
    assert_eq!(
        (built.plan.end.index, built.plan.later.is_some()),
        (confirmed, true)
    );
    // The next minute cannot be built, and the status says so.
    let _behind = pass(&node, START + 2).await;
    let e = build_as(&node, &w.app, START + 2, true).unwrap_err();
    assert_eq!(e.code(), "MINUTE_NOT_BACKED_UP");
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("notProven"));
    for (i, config) in away.iter().zip(configs) {
        w.c.nodes[*i] = Some(calimero_node::run(config).await.unwrap());
    }
    until(EVENTUALLY, "the app has a leader again", || {
        w.c.app_leader(&w.app).is_some()
    })
    .await;
    // Whoever leads now, the minute it could not confirm stays open.
    let _done = pass(&node, START + 3).await;
    let minute = complete(&node).into_iter().find(|(m, _)| *m == START + 1);
    assert_eq!(minute, Some((START + 1, false)));
}

/// A row that is not what the log wrote: the digest the node keeps still says what it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_copy_is_written_of_rows_the_nodes_digest_is_not_of() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    let g = node.hosted(&w.app).unwrap();
    let mut tx = calimero_log::StateTx::new(g.state());
    tx.put(b"another".to_vec(), b"row".to_vec());
    tx.commit().unwrap();
    pass(&node, START).await.unwrap();
    let failed = node.write_due_copies().await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(copies(&node, &w.app).len(), 0);
    pass(&node, START + 1).await.unwrap();
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("failed"));
}

/// A node that is told of no program that copies its backups away says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_an_uploader_says_that_it_writes_whole_states() {
    let c = Cluster::start_dense_with(3, |config| {
        config.backup_upload_state = Some(config.data_dir.join("uploaded.json"));
    })
    .await;
    let (alice, pk) = signed_up(&c, 0, "alice").await;
    let app = deploy(&alice, "kv").await;
    until(EVENTUALLY, "the cluster could write pieces", || {
        let mut nodes = c.nodes.iter().flatten();
        nodes.all(|r| r.node.sys(|s| s.cluster_brings(Feature::BackupPieces)))
    })
    .await;
    let node = leader_of(&c, &app).await;
    let w = World { c, alice, pk, app };
    pass(&node, START).await.unwrap();
    assert_eq!(fault(&w, &node).await, json!("noUploader"));
    assert_eq!(states(&node, &w.app), 1);
}

/// The names of the full copies of the app the node has.
fn copies_of(node: &Node, app: &str) -> Vec<String> {
    let all = copies(node, app);
    let names = all.iter().map(|m| m.name(node.cluster_key()).unwrap());
    names.collect()
}

/// The files of whole states the node has of the app, the oldest first.
fn snapshots(node: &Node, app: &str) -> Vec<String> {
    let dir = node.config.backup_dir.as_ref().unwrap().join(app);
    let mut names = copy::names(&dir).unwrap();
    let copies = copies_of(node, app);
    names.retain(|n| !copies.contains(n));
    names
}

fn snapshot(node: &Node, app: &str) -> String {
    snapshots(node, app).pop().unwrap()
}

fn states(node: &Node, app: &str) -> usize {
    snapshots(node, app).len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn without_a_program_that_takes_them_away_no_pieces_are_begun() {
    let w = World::new().await;
    let node = w.leader().await;
    // It was last answered more than a week ago.
    answered(&node, (START - 7 * DAY) * 60 - 1);
    w.write(1).await;
    pass_and_copies(&node, START).await;
    assert_eq!((files(&node).len(), states(&node, &w.app)), (0, 1));
    assert_eq!(status(&w, &node).await.pieces, None);
    assert_eq!(fault(&w, &node).await, json!("uploaderSilent"));
    assert_eq!(metric(&w, &node, "calimero_backup_pieces_on").await, "0");
    let state = node.config.backup_upload_state.as_ref().unwrap();
    let other = json!({ "format": 1, "url": "https://bucket.test", "answeredAt": START * 60 });
    std::fs::write(state, other.to_string()).unwrap();
    pass(&node, START).await.unwrap();
    assert_eq!(fault(&w, &node).await, json!("otherUrl"));
    // Lately, and the pieces take the place of the states.
    answered(&node, START * 60);
    w.write(2).await;
    pass_and_copies(&node, START + 1).await;
    // One more, as there was no full copy yet.
    assert_eq!((files(&node).len(), states(&node, &w.app)), (1, 2));
    assert_eq!(fault(&w, &node).await, json!(null));
    assert_eq!(metric(&w, &node, "calimero_backup_pieces_on").await, "1");
    // It stops: they go on while the disk has room.
    answered(&node, 0);
    w.write(3).await;
    pass_and_copies(&node, START + 2).await;
    assert_whole(&node, &w.app);
    assert_eq!((files(&node).len(), states(&node, &w.app)), (2, 2));
    assert!(
        status(&w, &node).await.good,
        "{:?}",
        status(&w, &node).await
    );
}

/// The first copy is written, the later ones wait until files are taken away again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn while_uploads_fail_an_app_with_a_copy_gets_no_other() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass(&node, START).await.unwrap();
    let week = 7 * DAY;
    // No answer for more than an hour: uploads fail from here on; the packs go on.
    pass_and_copies(&node, START + 61).await;
    assert_eq!(copies(&node, &w.app).len(), 1, "the first");
    w.write(2).await;
    pass_and_copies(&node, START + 62).await;
    pass_and_copies(&node, START + 3 * week).await;
    assert_eq!(copies(&node, &w.app).len(), 1);
    assert_eq!(fault(&w, &node).await, json!("uploaderSilent"));
    assert_whole(&node, &w.app);
    answered(&node, (START + 3 * week) * 60);
    pass(&node, START + 3 * week + 1).await.unwrap();
    assert_eq!(node.write_due_copies().await.len(), 0);
    assert_eq!(copies(&node, &w.app).len(), 2);
}

/// Written while the app is: at an entry the replicas keep a digest of, so it is proven at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_copy_of_a_busy_app_is_proven_at_its_own_entry() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(0).await;
    // On its own clock: with a test's, an app counts as quiet after 100 ms without an entry.
    answered(&node, calimero_node::types::now_ms() / 1000);
    node.backup().await.unwrap();
    let g = node.hosted(&w.app).unwrap();
    let at_digest = || {
        let at = g.read_local(|_, applied| applied);
        at.is_multiple_of(calimero_log::digest::DIGEST_EVERY)
    };
    while at_digest() {
        w.write(0).await;
    }
    // The copy looks first, then the app is written to until it stands at such an entry.
    let writes = async {
        while !at_digest() {
            w.write(1).await;
        }
    };
    let (failed, ()) = tokio::join!(biased; node.write_due_copies(), writes);
    assert!(failed.is_empty(), "{failed:?}");
    let made = copies(&node, &w.app).remove(0);
    assert_eq!(made.last.index % calimero_log::digest::DIGEST_EVERY, 0);
    // Later entries came before the clock was read, or it is known when this one did.
    assert!(!made.guessed || made.at >= START * 60, "{made:?}");
    let dir = node.config.backup_dir.as_ref().unwrap();
    let name = made.name(node.cluster_key()).unwrap();
    let found = Copy::find(dir, node.cluster_key(), &w.app, &name, "99.0.0").unwrap();
    let proof = found.proof(node.cluster_key()).unwrap().unwrap();
    assert_eq!(proof.at.index, made.last.index);
}

/// A crash between a full copy and its manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_start_deletes_a_copy_a_crash_left_unfinished_and_another_is_written() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass(&node, START).await.unwrap();
    let app_dir = node.config.backup_dir.as_ref().unwrap().join(&w.app);
    testing::stop_pieces(&app_dir, Some(Step::Renamed));
    assert_eq!(node.write_due_copies().await.len(), 1);
    testing::stop_pieces(&app_dir, None);
    let left = copy::names(&app_dir).unwrap().remove(0);
    let manifest = app_dir.join(format!("{left}.manifest"));
    assert!(app_dir.join(&left).exists() && !manifest.exists());
    // The uploader works no more.
    std::fs::remove_file(node.config.backup_upload_state.as_ref().unwrap()).unwrap();
    pass(&node, START + 1).await.unwrap();
    assert!(app_dir.join(&left).exists(), "one may be written meanwhile");
    node.forget_pieces();
    pass(&node, START + 2).await.unwrap();
    assert_eq!(copy::names(&app_dir).unwrap(), [""; 0]);
    answered(&node, (START + 13) * 60);
    w.write(2).await;
    pass_and_copies(&node, START + 13).await;
    assert_eq!(copies(&node, &w.app).len(), 1);
}

/// A crash between the system group's full copy and its manifest, on a node that writes whole states
/// of its apps: what it left would keep every older backup of the group from going.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_system_copy_a_crash_left_unfinished_goes_and_uploaded_older_backups_do() {
    let c = Cluster::start_dense_with(1, |config| {
        config.backup_upload_state = Some(config.data_dir.join("uploaded.json"));
        testing::advertise_cluster_version(&config.public_url, Some("1.0.18"));
    })
    .await;
    let node = Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let dir = node.config.backup_dir.clone().unwrap().join("system");
    let _account = signed_up(&c, 0, "alice").await;
    pass(&node, START).await.unwrap();
    let snapshot = copy::names(&dir).unwrap().remove(0);

    testing::advertise_cluster_version(&c.urls[0], None);
    tenant_leaders_back_up(&nodes(&c)).await;
    testing::stop_pieces(&dir, Some(Step::Renamed));
    assert!(pass(&node, START + 1).await.is_err());
    testing::stop_pieces(&dir, None);
    let left = copy::names(&dir).unwrap().pop().unwrap();
    assert!(!dir.join(format!("{left}.manifest")).exists());

    let nanos = |t: std::time::SystemTime| {
        let since = t.duration_since(std::time::UNIX_EPOCH).unwrap();
        u64::try_from(since.as_nanos()).unwrap()
    };
    let now = nanos(std::time::SystemTime::now()) / 1_000_000_000;
    let done = |name: String| {
        let m = dir.join(&name).metadata().unwrap();
        let written = nanos(m.modified().unwrap());
        (format!("system/{name}"), json!([m.len(), written, now]))
    };
    let files = [snapshot.clone(), format!("{snapshot}.manifest")];
    let done: serde_json::Map<_, _> = files.map(done).into_iter().collect();
    let said = json!({
        "format": 1,
        "answeredAt": now,
        "done": done,
        "parts": { "keptBefore": now, "at": now },
    });
    let state = node.config.backup_upload_state.as_ref().unwrap();
    std::fs::write(state, said.to_string()).unwrap();
    let _account = signed_up(&c, 0, "bob").await;
    node.forget_pieces();
    // Backups are told apart by the second they were written in.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    pass(&node, START + 2).await.unwrap();
    pass(&node, START + 3).await.unwrap();
    let names = copy::names(&dir).unwrap();
    assert!(!names.contains(&left), "{names:?}");
    assert!(!names.contains(&snapshot), "{names:?}");
    assert!(!names.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_copy_that_is_gone_is_written_again_though_the_app_is_quiet() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass_and_copies(&node, START).await;
    let name = copies_of(&node, &w.app).remove(0);
    let file = (node.config.backup_dir.as_ref().unwrap())
        .join(&w.app)
        .join(&name);
    let whole = copies(&node, &w.app)[0].file_bytes;
    let cut = std::fs::File::options().write(true).open(&file).unwrap();
    cut.set_len(whole - 1).unwrap();
    pass_and_copies(&node, START + 1).await;
    assert_eq!(status(&w, &node).await.pieces.unwrap().copy, None);
    pass_and_copies(&node, START + 11).await;
    assert_eq!(copies_of(&node, &w.app), [name], "the same state");
    let whole = copies(&node, &w.app)[0].file_bytes;
    assert_eq!(std::fs::metadata(&file).unwrap().len(), whole);
    // Cut while the node is down.
    let cut = std::fs::File::options().write(true).open(&file).unwrap();
    cut.set_len(whole - 1).unwrap();
    node.forget_pieces();
    pass(&node, START + 12).await.unwrap();
    let found = status(&w, &node).await;
    assert_eq!(found.reason.as_deref(), Some("gap"));
    assert_eq!(found.pieces.unwrap().copy, None);
    pass_and_copies(&node, START + 13).await;
    let whole = copies(&node, &w.app)[0].file_bytes;
    assert_eq!(std::fs::metadata(&file).unwrap().len(), whole);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn packs_stop_below_fifteen_percent_of_free_disk_and_copies_below_five() {
    let w = World::new().await;
    let node = w.leader().await;
    let dir = node.config.backup_dir.clone().unwrap();
    w.write(1).await;
    // The program that takes the files away works all along.
    testing::disk_free(&dir, 4);
    assert!(pass(&node, START).await.is_err(), "no whole state fits");
    assert_eq!(files(&node).len(), 0);
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("lowDisk"));
    let stopped = "calimero_backup_pieces_stopped";
    let not_good = "calimero_backup_groups_not_good";
    assert_eq!(metric(&w, &node, stopped).await, "1");
    assert_ne!(metric(&w, &node, not_good).await, "0");
    testing::disk_free(&dir, 15);
    pass(&node, START + 1).await.unwrap();
    assert_eq!(files(&node).len(), 1);
    // The copy that is due has no room, and is tried again.
    testing::disk_free(&dir, 4);
    assert_eq!(node.write_due_copies().await.len(), 1);
    assert_eq!(copies(&node, &w.app).len(), 0);
    testing::disk_free(&dir, 15);
    pass(&node, START + 2).await.unwrap();
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("lowDisk"));
    // Where the packs stop, it goes on.
    testing::disk_free(&dir, 6);
    w.write(2).await;
    pass(&node, START + 3).await.unwrap();
    assert_eq!(files(&node).len(), 1);
    assert_eq!(node.write_due_copies().await.len(), 0);
    assert_eq!(copies(&node, &w.app).len(), 1);
    // Of that minute the copy knows no more than up to when it was written.
    let last = node.hosted(&w.app).unwrap().applied();
    let built = build_as(&node, &w.app, START + 3, true).unwrap().0;
    assert_eq!(
        (built.plan.end.index, built.plan.as_of),
        (last, (START + 3) * 60)
    );
    let e = build_as(&node, &w.app, START + 5, true).unwrap_err();
    assert_eq!(e.code(), "MINUTE_NOT_BACKED_UP");
    testing::disk_free(&dir, 100);
    applied_everywhere(&w).await;
    pass_and_copies(&node, START + 4).await;
    assert_whole(&node, &w.app);
    pass_and_copies(&node, START + 5).await;
    assert_eq!(status(&w, &node).await.reason, None);
    assert_eq!(metric(&w, &node, stopped).await, "0");
    assert_eq!(metric(&w, &node, not_good).await, "0");
}

/// A node that let its logs go for want of room, or started again, has written for the app before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_gap_after_a_pause_or_a_start_is_not_told_as_a_new_writers() {
    let w = World::new().await;
    let node = w.leader().await;
    let dir = node.config.backup_dir.clone().unwrap();
    w.write(1).await;
    pass_and_copies(&node, START).await;
    let write_and_cut = async || {
        for value in 2..8 {
            w.write(value).await;
        }
        let g = node.hosted(&w.app).unwrap();
        let cut = g.applied() - 1;
        g.snapshot_through(cut, EVENTUALLY).await.unwrap();
        g.purge_log_through(cut, EVENTUALLY).await.unwrap();
    };
    testing::disk_free(&dir, 6);
    pass(&node, START + 1).await.unwrap();
    write_and_cut().await;
    testing::disk_free(&dir, 100);
    pass(&node, START + 2).await.unwrap();
    assert_eq!(gaps(&w, &node).await, ["0", "0", "1"]);
    // As after a start in a pause; the count begins at zero.
    node.forget_pieces();
    testing::disk_free(&dir, 6);
    pass(&node, START + 3).await.unwrap();
    write_and_cut().await;
    testing::disk_free(&dir, 100);
    pass(&node, START + 4).await.unwrap();
    assert_eq!(gaps(&w, &node).await, ["0", "0", "1"]);
}

/// Whole states of the old format go by the same limit as full copies.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_state_leaves_five_percent_of_the_disk() {
    let w = World::new().await;
    let node = w.leader().await;
    answered(&node, 0);
    let dir = node.config.backup_dir.clone().unwrap();
    testing::disk_free(&dir, 4);
    w.write(1).await;
    assert!(pass(&node, START).await.is_err());
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("lowDisk"));
    testing::disk_free(&dir, 6);
    pass(&node, START + 1).await.unwrap();
    assert!(status(&w, &node).await.good);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_status_tells_the_last_piece_the_proof_and_the_copy() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    pass_and_copies(&node, START + 1).await;
    let applied = node.hosted(&w.app).unwrap().applied();
    let of = status(&w, &node).await;
    let at = Some(START * 60);
    assert_eq!(
        (of.index, of.written_at, of.reason),
        (Some(applied), at, None)
    );
    let pieces = of.pieces.unwrap();
    assert_eq!((pieces.proven, pieces.copy), (Some(applied), Some(applied)));
    assert_eq!(pieces.copy_written_at, at);

    let others = others(&w, &node);
    others
        .iter()
        .for_each(|url| testing::hide_digests(url, true));
    w.write(2).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START + 2).await;
    pass_and_copies(&node, START + 11).await;
    assert_eq!(status(&w, &node).await.reason, None);
    pass_and_copies(&node, START + 12).await;
    let of = status(&w, &node).await;
    assert_eq!((of.good, of.reason.as_deref()), (false, Some("notProven")));
    others
        .iter()
        .for_each(|url| testing::hide_digests(url, false));
    others
        .iter()
        .for_each(|url| testing::tell_other_digests(url, true));
    w.write(3).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START + 13).await;
    let last = proofs(&node, &w.app).pop();
    assert_eq!(last, Some((START + 13, None)), "nor an earlier one");
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("differs"));
    others
        .iter()
        .for_each(|url| testing::tell_other_digests(url, false));
    testing::fail_piece(&w.app, true);
    w.write(3).await;
    let _failed = pass(&node, START + 14).await.unwrap_err();
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("failed"));
    testing::fail_piece(&w.app, false);
}

/// A restore moves the app into a new group, and the node drops the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_that_goes_leaves_its_last_entries_in_a_pack() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass_and_copies(&node, START).await;
    let _states = node.backup_everything().await.unwrap();
    let state = snapshot(&node, &w.app);
    w.write(2).await;
    let old = node.hosted(&w.app).unwrap();
    let (group, last) = (old.id(), old.applied());
    // Given up at once, it says so, and the group can go.
    let packs = files(&node).len();
    node.write_last_pieces(&[Arc::clone(&old)], Duration::ZERO)
        .await;
    assert_eq!(files(&node).len(), packs);
    pass_and_copies(&node, START).await;
    w.write(3).await;
    let nodes = &w.c.nodes;
    let at = nodes
        .iter()
        .position(|r| Arc::ptr_eq(&r.as_ref().unwrap().node, &node));
    let body = json!({ "backup": state });
    testing::keep_app_groups(&node.config.data_dir, true);
    let _done = crate::restore::restore(&w.c, at.unwrap(), &w.app, body)
        .await
        .unwrap();
    until(EVENTUALLY, "the app is in its new group", || {
        node.hosted(&w.app).is_some_and(|g| g.id() != group)
    })
    .await;
    // A pass before the node drops the old one.
    let _done = pass(&node, START + 1).await;
    testing::keep_app_groups(&node.config.data_dir, false);
    let ends = || {
        let rows = read(&node).into_iter().flat_map(|p| p.rows);
        let of = rows.filter(|r| r.of.group == group);
        of.flat_map(|r| r.pieces).map(|p| p.last.index).max()
    };
    until(EVENTUALLY, "its last entry is in a pack", || {
        ends() == Some(last + 1)
    })
    .await;
    // The new group begins a chain of its own, with a full copy at once.
    let writer = w.leader().await;
    pass_and_copies(&writer, START + 2).await;
    let of = copies(&writer, &w.app);
    let new = node.hosted(&w.app).unwrap().id();
    assert_eq!(of.last().unwrap().of.group, new);
}

/// Restores the app to a state from before its last writes, and answers the node that led the group
/// it left, that group, and its last entry.
async fn restored_with_late_writes(w: &World, packs_fail: bool) -> (Arc<Node>, u64, u64) {
    let node = w.leader().await;
    w.write(1).await;
    pass_and_copies(&node, START).await;
    let _states = node.backup_everything().await.unwrap();
    let state = snapshot(&node, &w.app);
    w.write(2).await;
    w.write(3).await;
    let old = node.hosted(&w.app).unwrap();
    let (group, last) = (old.id(), old.applied());
    drop(old);
    let ours = |r: &Option<Running>| Arc::ptr_eq(&r.as_ref().unwrap().node, &node);
    let at = w.c.nodes.iter().position(ours).unwrap();
    testing::fail_piece(&w.app, packs_fail);
    let body = json!({ "backup": state });
    let _done = crate::restore::restore(&w.c, at, &w.app, body)
        .await
        .unwrap();
    gone_everywhere(&w.c.nodes, group).await;
    (node, group, last)
}

/// The last entry of `group` in the node's packs.
fn ends_at(node: &Node, group: u64) -> Option<u64> {
    let rows = read(node).into_iter().flat_map(|p| p.rows);
    let of = rows.filter(|r| r.of.group == group);
    of.flat_map(|r| r.pieces).map(|p| p.last.index).max()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_was_written_last_before_a_restore_is_in_a_pack() {
    let w = World::new().await;
    let (node, group, last) = restored_with_late_writes(&w, false).await;
    let ends = ends_at(&node, group);
    assert!(ends >= Some(last), "{ends:?}, last write {last}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_ends_though_the_last_pack_of_the_group_left_fails() {
    let w = World::new().await;
    let (node, group, last) = restored_with_late_writes(&w, true).await;
    assert!(ends_at(&node, group) < Some(last));
    testing::fail_piece(&w.app, false);
    w.write(4).await;
}

/// Waits until no node holds `group`.
async fn gone_everywhere(nodes: &[Option<Running>], group: u64) {
    until(EVENTUALLY, "the group left is gone from every node", || {
        let mut nodes = nodes.iter().flatten();
        nodes.all(|r| !r.node.engine.hosts(group))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_was_written_last_before_an_undo_is_in_a_pack() {
    let (mut w, _node) = with_a_file().await;
    undo::release(&w, "1.1.0").await;
    let on = undo::alice_on(&w, 0).await;
    let _up = undo::upgrade(&mut w, &on).await.unwrap();
    let node = found(EVENTUALLY, "the app has a leader", || {
        let mut nodes = w.c.nodes.iter().flatten();
        let leads = |r: &&Running| r.node.hosted(&w.app).is_some_and(|g| g.status().is_leader);
        nodes.find(leads).map(|r| Arc::clone(&r.node))
    })
    .await;
    pass_and_copies(&node, START).await;
    let none = json!({});
    let put = (w.alice).call_with_body(&w.app, "putBody", &none, None, vec![1; 100]);
    let last = put.await.unwrap().index;
    let group = node.hosted(&w.app).unwrap().id();
    let undone = w.alice.apps();
    let undone = undone.undo(&w.app, None, None, Some(&mut w.alice_pk)).await;
    assert_eq!(undone.map(wire).unwrap()["restored"], true);
    gone_everywhere(&w.c.nodes, group).await;
    let ends = ends_at(&node, group);
    assert!(ends >= Some(last), "{ends:?}, last write {last}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_was_written_last_before_an_app_is_deleted_is_in_a_pack() {
    let w = World::new().await;
    let node = w.leader().await;
    pass_and_copies(&node, START).await;
    w.write(1).await;
    let old = node.hosted(&w.app).unwrap();
    let (group, last) = (old.id(), old.applied());
    drop(old);
    let _gone = w.alice.apps().delete(&w.app).await.unwrap();
    gone_everywhere(&w.c.nodes, group).await;
    let ends = ends_at(&node, group);
    assert!(ends >= Some(last), "{ends:?}, last write {last}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_was_written_last_before_an_app_moves_off_its_leader_is_in_a_pack() {
    let w = World::on_nodes(4).await;
    let node = w.leader().await;
    pass_and_copies(&node, START).await;
    w.write(1).await;
    let old = node.hosted(&w.app).unwrap();
    let (group, last) = (old.id(), old.applied());
    drop(old);
    let me = node.config.node_id;
    let others: Vec<u64> = (1..=4).filter(|id| *id != me).collect();
    let ops = ops_of(&w, &node).await;
    let moved = (ops.ops()).set_replicas(&w.app, others, Some(&crate::harness::operator_sign));
    let _moved = moved.await.unwrap();
    until(EVENTUALLY, "the node dropped the group", || {
        !node.engine.hosts(group)
    })
    .await;
    let ends = ends_at(&node, group);
    assert!(ends >= Some(last), "{ends:?}, last write {last}");
}

/// The group left waits for a seed that fills nothing, and goes at last.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pass_while_the_group_left_waits_for_the_seed_keeps_its_log_for_the_last_pack() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass_and_copies(&node, START).await;
    let _states = node.backup_everything().await.unwrap();
    let state = snapshot(&node, &w.app);
    w.write(2).await;
    let old = node.hosted(&w.app).unwrap();
    let (group, last) = (old.id(), old.applied());
    drop(old);
    let ours = |r: &Option<Running>| Arc::ptr_eq(&r.as_ref().unwrap().node, &node);
    let at = w.c.nodes.iter().position(ours).unwrap();
    testing::hold_seeds(&node.config.data_dir, true);
    let sent = crate::restore::restore(&w.c, at, &w.app, json!({ "backup": state }));
    let gone = async {
        let waits = || node.left_group(&w.app).is_some();
        until(EVENTUALLY, "the group left waits", waits).await;
        pass(&node, START + 1).await.unwrap();
        assert!(waits(), "the pass came while it waits");
        until(EVENTUALLY * 3, "it is gone", || !node.engine.hosts(group)).await;
    };
    tokio::select! {
        answer = sent => panic!("the seed is held: {answer:?}"),
        () = gone => {}
    }
    testing::hold_seeds(&node.config.data_dir, false);
    let ends = ends_at(&node, group);
    assert!(ends >= Some(last), "{ends:?}, last write {last}");
}

/// A second restore on another node, while the group the first one left still waits for its seed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_second_restore_leaves_the_last_pack_of_the_group_the_first_one_left() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    let ours = |r: &Option<Running>| Arc::ptr_eq(&r.as_ref().unwrap().node, &node);
    let at = w.c.nodes.iter().position(ours).unwrap();
    let next = (at + 1) % 3;
    let other = Arc::clone(&w.c.nodes[next].as_ref().unwrap().node);
    for n in [&node, &other] {
        let _states = n.backup_everything().await.unwrap();
    }
    let body = |n: &Node| json!({ "backup": snapshot(n, &w.app), "useBackupSecrets": true });
    let (first, second) = (body(&node), body(&other));
    w.write(2).await;
    let old = node.hosted(&w.app).unwrap();
    let (group, last) = (old.id(), old.applied());
    drop(old);
    testing::hold_seeds(&node.config.data_dir, true);
    let both = async {
        let waits = || node.left_group(&w.app).is_some_and(|g| g.id() == group);
        until(EVENTUALLY, "the group left waits", waits).await;
        let again = crate::restore::restore(&w.c, next, &w.app, second);
        let _done = again.await.unwrap();
    };
    tokio::select! {
        answer = crate::restore::restore(&w.c, at, &w.app, first) => panic!("held: {answer:?}"),
        () = both => {}
    }
    gone_everywhere(&w.c.nodes, group).await;
    testing::hold_seeds(&node.config.data_dir, false);
    let ends = ends_at(&node, group);
    assert!(ends >= Some(last), "{ends:?}, last write {last}");
}

/// The group a first restore left is stopped while a backup runs, and a second restore leaves another
/// one meanwhile: that one still waits for its own seed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_left_while_the_one_before_it_is_stopped_goes_on_waiting() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    pass_and_copies(&node, START).await;
    let ours = |r: &Option<Running>| Arc::ptr_eq(&r.as_ref().unwrap().node, &node);
    let at = w.c.nodes.iter().position(ours).unwrap();
    let next = (at + 1) % 3;
    let other = Arc::clone(&w.c.nodes[next].as_ref().unwrap().node);
    for n in [&node, &other] {
        let _states = n.backup_everything().await.unwrap();
        testing::hold_seeds(&n.config.data_dir, true);
    }
    let body = |n: &Node| json!({ "backup": snapshot(n, &w.app), "useBackupSecrets": true });
    let (first, second) = (body(&node), body(&other));
    let group = node.hosted(&w.app).unwrap().id();
    let left = || node.left_group(&w.app).map(|g| g.id());
    let dir = node.config.backup_dir.clone().unwrap();
    let stopped = async {
        until(EVENTUALLY, "the first group waits", || {
            left() == Some(group)
        })
        .await;
        testing::hold_backups(&dir);
        let running = Arc::clone(&node);
        let backup = tokio::spawn(async move { running.backup_everything().await });
        until(EVENTUALLY, "a backup runs", || testing::backup_held(&dir)).await;
        let again = async {
            until(EVENTUALLY, "the second group waits", || {
                left().is_some_and(|id| id != group)
            })
            .await;
            testing::release_backups(&dir);
        };
        let both = async { tokio::join!(node.stop_left_group(&w.app), again) };
        tokio::select! {
            answer = crate::restore::restore(&w.c, next, &w.app, second) => panic!("held: {answer:?}"),
            _stopped = both => {}
        }
        assert!(left().is_some_and(|id| id != group), "{:?}", left());
        let _report = backup.await.unwrap();
    };
    tokio::select! {
        answer = crate::restore::restore(&w.c, at, &w.app, first) => panic!("held: {answer:?}"),
        () = stopped => {}
    }
    for n in [&node, &other] {
        testing::hold_seeds(&n.config.data_dir, false);
    }
}

/// The groups many restores left share one time for their last pack: the pass that writes it also
/// starts apps and tends every other group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn many_groups_that_go_while_a_backup_runs_hold_the_pass_up_only_once() {
    const APPS: usize = 6;
    const WITHIN: Duration = Duration::from_secs(4);
    let w = World::on_nodes(1).await;
    let node = w.leader().await;
    let (dir, data) = (
        node.config.backup_dir.clone().unwrap(),
        &node.config.data_dir,
    );
    testing::last_pieces_within(data, WITHIN);
    let mut apps = Vec::new();
    for n in 0..APPS {
        apps.push(deploy(&w.alice, &format!("kv{n}")).await);
    }
    for backup_runs in [true, false] {
        for app in &apps {
            set(&w.alice, app, 1).await;
        }
        pass_and_copies(&node, START + u64::from(!backup_runs)).await;
        let _states = node.backup_everything().await.unwrap();
        let states: Vec<_> = apps.iter().map(|app| snapshot(&node, app)).collect();
        let mut left = Vec::new();
        for app in &apps {
            set(&w.alice, app, 2).await;
            let g = node.hosted(app).unwrap();
            left.push((g.id(), g.applied()));
        }
        let running = Arc::clone(&node);
        let backup = backup_runs.then(|| {
            testing::hold_backups(&dir);
            tokio::spawn(async move { running.backup_everything().await })
        });
        if backup.is_some() {
            until(EVENTUALLY, "a backup runs", || testing::backup_held(&dir)).await;
        }
        testing::hold_seeds(data, true);
        let restores = apps
            .iter()
            .zip(states)
            .map(|(app, state)| crate::restore::restore(&w.c, 0, app, json!({ "backup": state })));
        let restores = futures_util::future::join_all(restores);
        let gone = async {
            let all_wait = || apps.iter().all(|app| node.left_group(app).is_some());
            until(EVENTUALLY, "every group left waits", all_wait).await;
            testing::hold_seeds(data, false);
            let began = Instant::now();
            let none = || left.iter().all(|(group, _)| !node.engine.hosts(*group));
            until(EVENTUALLY * 4, "all are gone", none).await;
            began.elapsed()
        };
        let (done, took) = tokio::join!(restores, gone);
        let _done: Vec<_> = done.into_iter().map(Result::unwrap).collect();
        if let Some(backup) = backup {
            assert!(took < WITHIN * 3, "{took:?}");
            testing::release_backups(&dir);
            let _report = backup.await.unwrap().unwrap();
            continue;
        }
        for (group, last) in left {
            let ends = ends_at(&node, group);
            assert!(ends >= Some(last), "{ends:?}, last write {last}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn below_the_cluster_version_that_brings_them_no_pieces_are_written() {
    let c = Cluster::start_dense_with(3, |config| {
        uploads(config);
        testing::advertise_cluster_version(&config.public_url, Some("1.0.16"));
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = deploy(&alice, "kv").await;
    let node = leader_of(&c, &app).await;
    answered(&node, START * 60);
    pass(&node, START).await.unwrap();
    assert_eq!((files(&node).len(), states(&node, &app)), (0, 1));
}

/// An app with a file, whose backups are pieces.
async fn with_a_file() -> (egress::World, Arc<Node>) {
    let w = egress::open_with(true, uploads).await;
    let mut nodes = w.c.nodes.iter().flatten();
    until(EVENTUALLY, "the cluster writes pieces", || {
        let mut nodes = w.c.nodes.iter().flatten();
        nodes.all(|r| r.node.sys(|s| s.cluster_brings(Feature::BackupPieces)))
    })
    .await;
    let leads = |r: &&Running| r.node.hosted(&w.app).is_some_and(|g| g.status().is_leader);
    let node = Arc::clone(&nodes.find(leads).unwrap().node);
    answered(&node, START * 60);
    (w, node)
}

/// The bytes of an app's files wait for the backup before the piece that lists them is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_piece_is_written_whose_files_cannot_be_kept() {
    let (w, node) = with_a_file().await;
    let dir = node.config.backup_dir.as_ref().unwrap().join(&w.app);
    let note = dir.join("segments").join(".unlisted");
    std::fs::create_dir_all(dir.join("segments")).unwrap();
    std::fs::create_dir(&note).unwrap();
    let e = pass(&node, START).await.unwrap_err();
    assert!(format!("{e:#}").contains(&w.app), "{e:#}");
    assert_eq!(pieces(&node, &w.app), []);
    std::fs::remove_dir(&note).unwrap();
    pass(&node, START + 1).await.unwrap();
    assert_eq!(pieces(&node, &w.app).len(), 1);
    // Copied beside the packs as beside whole states.
    let kept = std::fs::read_dir(dir.join("segments")).unwrap();
    let names = kept.map(|f| f.unwrap().file_name().into_string().unwrap());
    assert_eq!(names.filter(|n| !n.starts_with('.')).count(), 1);
}

/// A segment that no whole state lists may be one that a pack lists.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn whole_states_beside_the_packs_drop_no_file_bytes() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass_and_copies(&node, START).await;
    // Beside a full copy the newest whole state is found.
    let _states = node.backup_everything().await.unwrap();
    let of = status(&w, &node).await;
    let applied = node.hosted(&w.app).unwrap().applied();
    assert_eq!(
        (of.index, of.reason, of.pieces),
        (Some(applied), None, None)
    );
    for name in copies_of(&node, &w.app) {
        let app_dir = node.config.backup_dir.as_ref().unwrap().join(&w.app);
        for name in [format!("{name}.manifest"), name] {
            std::fs::remove_file(app_dir.join(name)).unwrap();
        }
    }
    let dir = node.config.backup_dir.as_ref().unwrap().join(&w.app);
    let segment = dir.join("segments").join("ab".repeat(32));
    std::fs::create_dir_all(dir.join("segments")).unwrap();
    std::fs::write(&segment, b"sealed").unwrap();
    let _states = node.backup_everything().await.unwrap();
    for file in std::fs::read_dir(&dir).unwrap() {
        let path = file.unwrap().path();
        if path.to_string_lossy().contains(".snap") {
            std::fs::remove_file(path).unwrap();
        }
    }
    // Whole seconds tell which was written first.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    w.write(2).await;
    let _states = node.backup_everything().await.unwrap();
    assert!(segment.exists());
}

/// Two other voters differ at an entry the writer has no digest of any more. Root takes no report of
/// it from the writer, so it holds nothing up once they agree.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_the_writer_had_no_part_in_is_not_kept() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    applied_everywhere(&w).await;
    let g = node.hosted(&w.app).unwrap();
    let heard = |id, index, of: &[u8]| Heard {
        node: id,
        digests: calimero_log::Digests {
            version: calimero_log::DIGEST_VERSION,
            applied: calimero_log::DigestAt {
                index,
                digest: StateDigest::of_row(b"k", of),
            },
            recorded: Vec::new(),
            installed: Some(0),
        },
        committed: None,
        last: None,
        voters: Vec::new(),
        proven: None,
    };
    let me = node.config.node_id;
    let ids: BTreeSet<u64> = (w.c.nodes.iter().flatten())
        .map(|r| r.node.config.node_id)
        .collect();
    let others = ids.iter().filter(|id| **id != me).zip([b"one", b"two"]);
    let others = others.map(|(id, of)| (*id, heard(*id, g.applied(), of)));
    let own = heard(me, g.applied() - 1, b"before");
    let found = prove(&own, &others.collect(), std::slice::from_ref(&ids));
    let Outcome::Differ { index, digests } = found else {
        panic!("{found:?}")
    };
    node.note_difference(g.id(), index, &digests);
    assert_eq!(node.unreported_differences(), [].into());
    pass(&node, START).await.unwrap();
    let row = rows_of(&node, &w.app).pop().unwrap().1;
    assert_eq!((row.proving, row.doubt), (Proving::Proven, None));
}

/// A named pipe under a name of this node's among the packs is no pack, and no pass waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_named_pipe_among_the_packs_holds_no_pass_up() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass(&node, START).await.unwrap();
    let id = node.config.node_id;
    let pipe = packs_of(&node).join(format!("{}.{id}.0123456789abcdef.pack", START + 1));
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    node.forget_pieces();
    let again = Arc::clone(&node);
    let passes = tokio::spawn(async move { pass(&again, START + 2).await });
    let ended = tokio::time::timeout(EVENTUALLY, passes).await;
    if ended.is_err() {
        // Lets go of the one that waits, for the test to end.
        drop(std::fs::File::options().write(true).open(&pipe).unwrap());
    }
    ended.expect("the pass waits").unwrap().unwrap();
    // The test reads every file there is.
    let _gone = std::fs::remove_file(&pipe);
    w.write(2).await;
    pass(&node, START + 3).await.unwrap();
    assert_whole(&node, &w.app);
}

/// Whether the node says that the app's backup is good, and that it is not of a `minute`, the newest,
/// that its files do not build.
async fn is_good(w: &World, node: &Arc<Node>, minute: u64) -> bool {
    let of = status(w, node).await;
    let built = build_as(node, &w.app, minute, true);
    assert!(!of.good || built.is_ok(), "good, and {built:?}");
    if !of.good {
        assert_eq!(of.reason.as_deref(), Some("gap"));
    }
    of.good
}

/// The lead goes to a node that wrote nothing for the app and whose log no longer has its start.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_leader_whose_log_was_cut_is_not_good_before_its_own_copy() {
    let w = World::new().await;
    let first = w.leader().await;
    let others = others(&w, &first);
    let mut nodes = w.c.nodes.iter().flatten();
    let node = nodes.find(|r| r.node.config.public_url == others[0]);
    let node = Arc::clone(&node.unwrap().node);
    w.write(1).await;
    pass_and_copies(&first, START).await;
    pass(&node, START).await.unwrap();
    for value in 2..8 {
        w.write(value).await;
    }
    hand_lead(&w, &first, &node).await;
    let g = node.hosted(&w.app).unwrap();
    let cut = g.applied() - 1;
    g.snapshot_through(cut, EVENTUALLY).await.unwrap();
    g.purge_log_through(cut, EVENTUALLY).await.unwrap();
    w.write(8).await;
    applied_everywhere(&w).await;

    pass(&node, START + 1).await.unwrap();
    assert!(!is_good(&w, &node, START + 1).await);
    let from = pieces(&node, &w.app)[0].1;
    assert_eq!(from, cut + 1, "the start is there");
    assert_eq!(gaps(&w, &node).await, ["1", "0", "0"]);
    // A pass that writes nothing leaves it so.
    pass(&node, START + 2).await.unwrap();
    assert!(!is_good(&w, &node, START + 2).await);
    assert!(node.write_due_copies().await.is_empty());
    w.write(9).await;
    applied_everywhere(&w).await;
    pass(&node, START + 3).await.unwrap();
    assert!(is_good(&w, &node, START + 3).await);
    let (_, got) = build_as(&node, &w.app, START + 3, true).unwrap();
    assert!(got == live_rows(&node, &w.app));
}

/// The cluster version that brings the pieces comes while an app's backups are whole states.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn whole_states_go_on_until_the_first_full_copy() {
    let c = Cluster::start_dense_with(3, |config| {
        uploads(config);
        testing::advertise_cluster_version(&config.public_url, Some("1.0.16"));
    })
    .await;
    let (alice, pk) = signed_up(&c, 0, "alice").await;
    let app = deploy(&alice, "kv").await;
    let w = World { c, alice, pk, app };
    applied_everywhere(&w).await;
    for r in w.c.nodes.iter().flatten() {
        answered(&r.node, START * 60);
        pass(&r.node, START).await.unwrap();
        testing::advertise_cluster_version(&r.node.config.public_url, None);
    }
    until(EVENTUALLY, "the cluster writes pieces", || {
        let mut nodes = w.c.nodes.iter().flatten();
        nodes.all(|r| r.node.sys(|s| s.cluster_brings(Feature::BackupPieces)))
    })
    .await;
    let node = w.leader().await;
    let before = states(&node, &w.app);
    for minute in 1..=2 {
        w.write(minute).await;
        applied_everywhere(&w).await;
        pass(&node, START + minute).await.unwrap();
        assert_eq!(states(&node, &w.app), before + minute as usize);
        assert!(!is_good(&w, &node, START + minute).await);
    }
    assert_whole(&node, &w.app);
    assert!(node.write_due_copies().await.is_empty());
    w.write(3).await;
    applied_everywhere(&w).await;
    pass(&node, START + 3).await.unwrap();
    assert_eq!(states(&node, &w.app), before + 2);
    assert!(is_good(&w, &node, START + 3).await);
}

/// Runs `backup` of `subject`, whose group is `g`; once its state is sealed, `write` comes and the
/// log is cut past both. The id of the sealed state's last entry.
async fn overtaken_once_sealed<M: Machine>(
    node: &Node,
    (subject, g): (&str, &Group<M>),
    backup: impl Future<Output = ()>,
    write: impl Future<Output = ()>,
) -> LogId {
    let dir = node.config.backup_dir.as_ref().unwrap();
    let at = dir.join(subject).join("sealed");
    testing::hold_backups(&at);
    let overtake = async {
        let held = || testing::backup_held(&at);
        until(EVENTUALLY, "the state is sealed", held).await;
        let (sealed, ..) = node.engine.snapshot_file(g.id()).unwrap().unwrap();
        let read = (node.engine.applied_entries(g.id(), Some(sealed - 1), 1)).unwrap();
        let LogRead::Entries { entries, .. } = read else {
            panic!("{read:?}");
        };
        write.await;
        assert!(g.wait_applied(sealed + 1, EVENTUALLY).await);
        let cut = g.applied();
        g.snapshot_through(cut, EVENTUALLY).await.unwrap();
        g.purge_log_through(cut, EVENTUALLY).await.unwrap();
        testing::release_backups(&at);
        entries[0].log_id
    };
    tokio::join!(backup, overtake).1
}

/// What the log keeps by then is no matter: a copy knows the last entry of its state.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_copy_of_the_system_group_is_written_though_its_log_moved_on() {
    let w = World::new().await;
    let mut nodes = w.c.nodes.iter().flatten();
    let leads = nodes.find(|r| r.node.system.status().is_leader);
    let node = Arc::clone(&leads.unwrap().node);
    until(
        EVENTUALLY,
        "the system group is backed up as a copy",
        || node.sys(|s| s.cluster_brings(Feature::CompressedSystemBackups)),
    )
    .await;
    let system = calimero_node::backup::SYSTEM;
    let backup = async { pass(&node, START).await.unwrap() };
    let write = async { drop(node.sys_write(&crate::restore::no_op()).await.unwrap()) };
    let last = overtaken_once_sealed(&node, (system, &node.system), backup, write).await;
    let of = copies(&node, system);
    assert_eq!(of.iter().map(|m| m.last).collect::<Vec<_>>(), [last]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_copy_of_an_app_is_written_though_its_log_moved_on() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass(&node, START).await.unwrap();
    let g = node.hosted(&w.app).unwrap();
    let backup = async {
        let failed = node.write_due_copies().await;
        assert!(failed.is_empty(), "{failed:?}");
    };
    let last = overtaken_once_sealed(&node, (&w.app, &g), backup, w.write(2)).await;
    let of = copies(&node, &w.app);
    assert_eq!(of.iter().map(|m| m.last).collect::<Vec<_>>(), [last]);
}

/// The time an app was quiet before its copy is due counts too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_copy_of_an_app_that_is_quiet_already_waits_no_more() {
    let w = World::new().await;
    let node = w.leader().await;
    let g = node.hosted(&w.app).unwrap();
    w.write(1).await;
    while g.applied() % calimero_log::digest::DIGEST_EVERY == 0 {
        w.write(2).await;
    }
    let quiet = Duration::from_secs(5);
    tokio::time::sleep(quiet).await;
    let began = Instant::now();
    let _sealed = g
        .sealed_snapshot_at_digest(EVENTUALLY, quiet)
        .await
        .unwrap();
    assert!(began.elapsed() < quiet, "{:?}", began.elapsed());
}

/// Both copies are due and neither has room: the order they are tried in shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_without_a_full_copy_comes_before_one_that_has_one() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass_and_copies(&node, START).await;
    w.write(2).await;
    pass(&node, START + 1).await.unwrap();
    let other = another_app(&w, &node).await;
    let later = START + 1 + 7 * DAY;
    answered(&node, later * 60);
    pass(&node, later).await.unwrap();
    testing::disk_free(node.config.backup_dir.as_ref().unwrap(), 4);
    let tried = node.write_due_copies().await;
    let tried: Vec<_> = tried.into_iter().map(|(app, _)| app).collect();
    assert_eq!(tried, [other, w.app.clone()]);
}

/// How many parts of files each of the app's pieces adds and removes, and whether it says that it
/// adds all there are, by minute.
fn parts_of(node: &Node, app: &str) -> Vec<(u64, usize, usize, bool)> {
    let mut of = Vec::new();
    for name in files(node) {
        let file = std::fs::File::open(packs_of(node).join(&name)).unwrap();
        let mut pack = Pack::open(file, node.cluster_key(), &name, "99.0.0").unwrap();
        for n in 0..pack.apps() {
            let row = pack.row(n).unwrap();
            if row.of.app != app || row.pieces.is_empty() {
                continue;
            }
            let whole = row.pieces[0].whole_parts;
            let (mut added, mut removed) = (0, 0);
            let each = |c: Content| {
                match c {
                    Content::Added(p) => added += p.len(),
                    Content::Removed(p) => removed += p.len(),
                    _ => {}
                }
                Ok(())
            };
            pack.piece(n, 0, each).unwrap();
            of.push((pack.head.minute, added, removed, whole));
        }
    }
    of.sort_unstable();
    of
}

/// A piece lists every part of a file when what the pieces before it list may not be all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_piece_after_a_start_or_a_gap_lists_every_part_of_the_files() {
    let (mut w, node) = with_a_file().await;
    pass(&node, START).await.unwrap();
    egress::set(&mut w, false).await;
    pass(&node, START + 1).await.unwrap();
    node.forget_pieces();
    egress::set(&mut w, true).await;
    pass(&node, START + 2).await.unwrap();
    egress::set(&mut w, false).await;
    let g = node.hosted(&w.app).unwrap();
    let cut = g.applied();
    g.snapshot_through(cut, EVENTUALLY).await.unwrap();
    g.purge_log_through(cut, EVENTUALLY).await.unwrap();
    egress::set(&mut w, true).await;
    pass(&node, START + 3).await.unwrap();
    let of = parts_of(&node, &w.app);
    let all = of[0].1;
    assert_ne!(all, 0);
    let expected = [(all, true), (0, false), (all, true), (all, true)];
    let expected = expected.into_iter().zip(START..);
    let expected: Vec<_> = expected.map(|((n, whole), at)| (at, n, 0, whole)).collect();
    assert_eq!(of, expected);
}

/// What a node may keep of an app's log for its packs in the tests of a busy app.
const KEPT: u64 = 8 << 20;

/// Has the app log 64 KB as text under one of a few keys.
async fn write_large(w: &World, n: usize) {
    let value: String = (0..32)
        .map(|_| hex::encode(calimero_identity::random::<1000>()))
        .collect();
    let args = json!({ "key": format!("big{n}"), "value": value });
    let _done = (w
        .alice
        .apps()
        .call(&w.app, "put", Some(args), None, None, None)
        .await)
        .unwrap();
}

/// Has the app log about 1.5 MiB, in calls of 64 KB.
async fn write_much(w: &World) {
    for _ in 0..2 {
        let _all = futures_util::future::join_all((0..6).map(|n| write_large(w, n))).await;
    }
}

async fn broken_holds(w: &World, node: &Arc<Node>) -> String {
    let group = node.hosted(&w.app).unwrap().id();
    let name = "calimero_group_log_holds_broken_total";
    metric(
        w,
        node,
        &format!("{name}{{group=\"{group}\",reason=\"backup\"}}"),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_writes_more_in_a_minute_than_the_log_keeps_has_no_hole() {
    let w = World::new().await;
    let node = w.leader().await;
    node.engine.keep_for_backup_at_most(KEPT);
    w.write(1).await;
    pass_and_copies(&node, START).await;
    let early = || pieces(&node, &w.app).len() - 1;
    // Well over what is kept, and on until a second early pack is written.
    let mut rounds = 0;
    while rounds < 8 || early() < 2 {
        assert!(rounds < 24, "{} early packs", early());
        write_much(&w).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        rounds += 1;
    }
    assert_eq!(broken_holds(&w, &node).await, "0");
    assert!(early() <= rounds, "{} early packs of {rounds}", early());
    pass(&node, START + 1).await.unwrap();
    assert_whole(&node, &w.app);
    assert_eq!(status(&w, &node).await.reason, None);
    assert_eq!(gaps(&w, &node).await, ["0", "0", "0"]);
    let _started = build_as(&node, &w.app, START, true).unwrap();
    let (_, got) = build_as(&node, &w.app, START + 1, true).unwrap();
    assert!(got == live_rows(&node, &w.app));
    // As after a start, it finds its mark among the packs of one minute.
    node.forget_pieces();
    w.write(2).await;
    pass(&node, START + 2).await.unwrap();
    assert_whole(&node, &w.app);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_early_pack_that_fails_ends_in_a_gap_that_is_told_and_a_full_copy() {
    let w = World::new().await;
    let node = w.leader().await;
    node.engine.keep_for_backup_at_most(KEPT);
    w.write(1).await;
    pass_and_copies(&node, START).await;
    testing::fail_piece(&w.app, true);
    let mut rounds = 0;
    while broken_holds(&w, &node).await == "0" {
        rounds += 1;
        assert!(rounds < 60, "the log is kept without a limit");
        write_much(&w).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(pieces(&node, &w.app).len(), 1);
    // The minute's pack fails as well, and the cause is still known after it.
    testing::damage_packs(&packs_of(&node), true);
    let _failed = pass(&node, START + 1).await.unwrap_err();
    testing::damage_packs(&packs_of(&node), false);
    assert_eq!(gaps(&w, &node).await, ["0", "0", "0"]);
    // Told though the log still does not read: what is left of it is not needed.
    pass(&node, START + 2).await.unwrap();
    testing::fail_piece(&w.app, false);
    assert_eq!(status(&w, &node).await.reason.as_deref(), Some("gap"));
    assert_eq!(gaps(&w, &node).await, ["0", "1", "0"]);
    let lost = build_as(&node, &w.app, START + 2, true).unwrap_err();
    assert_eq!(lost.code(), "BACKUP_GAP");
    assert!(node.write_due_copies().await.is_empty());
    w.write(2).await;
    pass(&node, START + 3).await.unwrap();
    assert_eq!(status(&w, &node).await.reason, None);
    assert_eq!(gaps(&w, &node).await, ["0", "1", "0"], "told once");
    let (_, got) = build_as(&node, &w.app, START + 3, true).unwrap();
    assert!(got == live_rows(&node, &w.app));
}

/// Longer than from one cut check to the next.
const SLOW_READ: Duration = Duration::from_millis(1200);

/// [`pass`] in a task of its own, so that its blocking reads hold up nothing else.
async fn pass_apart(node: &Arc<Node>, minute: u64) -> eyre::Result<()> {
    let node = Arc::clone(node);
    tokio::spawn(async move { pass(&node, minute).await })
        .await
        .unwrap()
}

/// Runs `other` while the app logs about 1 MiB a second.
async fn while_it_writes<T>(w: &World, other: impl Future<Output = T>) -> T {
    let ended = Cell::new(false);
    let writes = async {
        while !ended.get() {
            write_large(w, 0).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let other = async {
        let done = other.await;
        ended.set(true);
        done
    };
    tokio::join!(other, writes).0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_past_its_limit_that_writes_on_is_backed_up_again_while_reads_are_slow() {
    let w = World::new().await;
    let node = w.leader().await;
    node.engine.keep_for_backup_at_most(KEPT);
    w.write(1).await;
    pass_and_copies(&node, START).await;
    testing::fail_piece(&w.app, true);
    let mut rounds = 0;
    while broken_holds(&w, &node).await == "0" {
        rounds += 1;
        assert!(rounds < 60, "the log is kept without a limit");
        write_much(&w).await;
    }
    testing::fail_piece(&w.app, false);
    testing::slow_pieces(&node.config.data_dir, SLOW_READ);
    while_it_writes(&w, async {
        pass_apart(&node, START + 1).await.unwrap();
        assert_eq!(status(&w, &node).await.reason.as_deref(), Some("gap"));
        assert_eq!(gaps(&w, &node).await, ["0", "1", "0"]);
        assert!(node.write_due_copies().await.is_empty());
        w.write(2).await;
        pass_apart(&node, START + 2).await.unwrap();
        assert_eq!(status(&w, &node).await.reason, None);
    })
    .await;
    // Of a minute in which it writes on, the last entry is not certain.
    pass(&node, START + 3).await.unwrap();
    assert_eq!(gaps(&w, &node).await, ["0", "1", "0"], "told once");
    let (_, got) = build_as(&node, &w.app, START + 3, true).unwrap();
    assert!(got == live_rows(&node, &w.app));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_limit_reached_while_the_log_is_read_is_told_as_one() {
    let w = World::new().await;
    let node = w.leader().await;
    node.engine.keep_for_backup_at_most(KEPT);
    w.write(1).await;
    pass_and_copies(&node, START).await;
    w.write(2).await;
    let g = node.hosted(&w.app).unwrap();
    let first = g.applied();
    testing::slow_pieces(&node.config.data_dir, EVENTUALLY * 2);
    let outgrown = async {
        let begun = || files(&node).iter().any(|f| f.starts_with('.'));
        until(EVENTUALLY, "it reads the log", begun).await;
        let mut rounds = 0;
        while g.purged() < Some(first) {
            rounds += 1;
            assert!(rounds < 60, "the log is kept without a limit");
            write_much(&w).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        testing::slow_pieces(&node.config.data_dir, Duration::ZERO);
    };
    let (read, ()) = tokio::join!(pass_apart(&node, START + 1), outgrown);
    let _cut = read.unwrap_err();
    pass(&node, START + 2).await.unwrap();
    assert_eq!(gaps(&w, &node).await, ["0", "1", "0"]);
}

/// Cuts the app's log past its last pack, for no cause the node knows.
async fn cut_past_the_pack(w: &World, node: &Node) {
    w.write(2).await;
    let g = node.hosted(&w.app).unwrap();
    let cut = g.applied();
    g.snapshot_through(cut, EVENTUALLY).await.unwrap();
    g.purge_log_through(cut, EVENTUALLY).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_is_left_of_a_log_after_a_gap_is_kept_while_it_is_read() {
    let w = World::new().await;
    let node = w.leader().await;
    w.write(1).await;
    pass_and_copies(&node, START).await;
    cut_past_the_pack(&w, &node).await;
    for _ in 0..3 {
        write_much(&w).await;
    }
    // No cut goes past the last snapshot.
    let g = node.hosted(&w.app).unwrap();
    g.snapshot_through(g.applied(), EVENTUALLY).await.unwrap();
    testing::slow_pieces(&node.config.data_dir, SLOW_READ);
    let done = while_it_writes(&w, pass_apart(&node, START + 1)).await;
    done.unwrap();
    assert_eq!(gaps(&w, &node).await, ["0", "0", "1"]);
    assert_eq!(pieces(&node, &w.app).len(), 2);
}

/// While passes fail one after another, what they keep of a log has a limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_log_kept_after_a_gap_is_cut_at_its_limit() {
    let w = World::new().await;
    let node = w.leader().await;
    node.engine.keep_for_backup_at_most(KEPT);
    w.write(1).await;
    pass_and_copies(&node, START).await;
    cut_past_the_pack(&w, &node).await;
    testing::fail_piece(&w.app, true);
    write_much(&w).await;
    let mut minute = START;
    while broken_holds(&w, &node).await == "0" {
        minute += 1;
        assert!(
            minute < START + 20,
            "the log is not kept, or without a limit"
        );
        if pass(&node, minute).await.is_ok() {
            // The limit was reached since the look above: the pass tells the gap, and reads nothing.
            assert_eq!(gaps(&w, &node).await, ["0", "1", "0"]);
            break;
        }
        for _ in 0..2 {
            write_much(&w).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let group = node.hosted(&w.app).unwrap().id();
    let bytes = || node.engine.log_bytes(group).unwrap();
    until(EVENTUALLY, "the log is cut to its limit", || {
        bytes().is_some_and(|b| b <= KEPT)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_early_pack_is_written_to_a_disk_that_is_nearly_full() {
    let w = World::new().await;
    let node = w.leader().await;
    let dir = node.config.backup_dir.clone().unwrap();
    node.engine.keep_for_backup_at_most(KEPT);
    w.write(1).await;
    pass_and_copies(&node, START).await;
    testing::disk_free(&dir, 6);
    // Over half of what is kept, and not all of it.
    for _ in 0..4 {
        write_much(&w).await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(pieces(&node, &w.app).len(), 1);
    assert_eq!(broken_holds(&w, &node).await, "0");
    testing::disk_free(&dir, 100);
    pass(&node, START + 1).await.unwrap();
    assert_whole(&node, &w.app);
}

/// Of an app a node leads again, and whose log it has whole, a later gap is not of its beginning.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_gap_after_a_whole_beginning_is_not_told_as_a_new_writers() {
    let w = World::new().await;
    let node = w.leader().await;
    let other = others(&w, &node).remove(0);
    let mut nodes = w.c.nodes.iter().flatten();
    let other = nodes.find(|r| r.node.config.public_url == other).unwrap();
    let other = Arc::clone(&other.node);
    w.write(1).await;
    pass_and_copies(&node, START).await;
    hand_lead(&w, &node, &other).await;
    pass(&node, START + 1).await.unwrap();
    w.write(2).await;
    hand_lead(&w, &other, &node).await;
    // It finds no gap, though the pack fails.
    testing::fail_piece(&w.app, true);
    let _failed = pass(&node, START + 2).await;
    testing::fail_piece(&w.app, false);
    for value in 3..8 {
        w.write(value).await;
    }
    let g = node.hosted(&w.app).unwrap();
    let cut = g.applied() - 1;
    g.snapshot_through(cut, EVENTUALLY).await.unwrap();
    g.purge_log_through(cut, EVENTUALLY).await.unwrap();
    pass(&node, START + 3).await.unwrap();
    assert_eq!(gaps(&w, &node).await, ["0", "0", "1"]);
}

/// The program that copies the backup directory of `node` has uploaded its `packs`.
fn uploaded(node: &Node, packs: &BTreeSet<String>) {
    use std::os::unix::fs::MetadataExt as _;
    let now = std::time::SystemTime::now();
    let now = now.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let done = packs.iter().map(|name| {
        let m = std::fs::metadata(packs_of(node).join(name)).unwrap();
        let written = m.mtime() * 1_000_000_000 + m.mtime_nsec();
        (format!("pieces/{name}"), json!([m.len(), written, now]))
    });
    let said = json!({
        "format": 1,
        "url": node.config.backup_upload_url,
        "answeredAt": START * 60,
        "parts": { "keptBefore": now, "at": now },
        "done": done.collect::<serde_json::Map<_, _>>(),
    });
    let state = node.config.backup_upload_state.as_ref().unwrap();
    std::fs::write(state, said.to_string()).unwrap();
}

/// From which entry on `node`, which does not lead the app, keeps its log for a backup.
fn keeps_after(w: &World, node: &Node) -> Option<u64> {
    let group = node.hosted(&w.app).unwrap().id();
    node.engine.log_held_after(group)
}

fn followers(w: &World, leader: &Arc<Node>) -> Vec<Arc<Node>> {
    let nodes = w.c.nodes.iter().flatten().map(|r| &r.node);
    let others = nodes.filter(|n| !Arc::ptr_eq(n, leader));
    others.cloned().collect()
}

/// Copies the packs and full copies in `from` beside those of `to`, as an operator collects them.
fn collect(from: &std::path::Path, to: &Node, app: &str) {
    let into = to.config.backup_dir.as_ref().unwrap();
    for part in ["pieces", app] {
        for file in std::fs::read_dir(from.join(part)).unwrap() {
            let file = file.unwrap();
            if file.file_type().unwrap().is_file() {
                let _bytes =
                    std::fs::copy(file.path(), into.join(part).join(file.file_name())).unwrap();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Handed,
    Crash,
    /// To a node with packs of its own, from long ago.
    Back,
    /// As of a leader on an earlier release, which says nothing of its packs.
    Untold,
}

/// Moves the lead of an app that wrote more since its last pack than a follower's log keeps by
/// itself. Answers whether each minute from before that to after is built from all nodes' files.
async fn minutes_after(change: Change) -> Vec<Result<(), &'static str>> {
    let (told, crash) = (change != Change::Untold, change == Change::Crash);
    let mut w = World::new().await;
    let mut old = w.leader().await;
    w.write(1).await;
    if old.config.node_id == 1 {
        // The client talks to the first node, which has to outlive a crash of the leader.
        let other = followers(&w, &old).remove(0);
        hand_lead(&w, &old, &other).await;
        old = other;
    }
    if change == Change::Back {
        let next = followers(&w, &old).remove(0);
        hand_lead(&w, &old, &next).await;
        pass_and_copies(&next, START).await;
        assert!(!pieces(&next, &w.app).is_empty());
        hand_lead(&w, &next, &old).await;
    }
    pass_and_copies(&old, START).await;
    w.write(2).await;
    pass_and_copies(&old, START + 1).await;
    applied_everywhere(&w).await;
    if told {
        uploaded(&old, &files(&old));
        let _compared = old.compare_digests().await;
    }
    let packed = pieces(&old, &w.app).last().unwrap().2;
    let follower = followers(&w, &old).remove(0);
    let is_cut = || follower.hosted(&w.app).unwrap().purged() > Some(packed);
    if change == Change::Back {
        // Its own packs end before its log begins.
        let g = follower.hosted(&w.app).unwrap();
        g.snapshot_through(packed, EVENTUALLY).await.unwrap();
        g.purge_log_through(packed, EVENTUALLY).await.unwrap();
    }
    for _ in 0..4 {
        write_much(&w).await;
        applied_everywhere(&w).await;
        // The followers look whether to cut every second.
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        if !told && is_cut() {
            break;
        }
    }
    assert_eq!(is_cut(), !told, "the log after the last pack is kept");
    drop(follower);
    w.write(3).await;
    let files_of_old = old.config.backup_dir.clone().unwrap();
    let new = if crash {
        let own = |r: &Option<Running>| r.as_ref().is_some_and(|r| Arc::ptr_eq(&r.node, &old));
        let i = w.c.nodes.iter().position(own).unwrap();
        drop(old);
        w.c.crash(i).await;
        // Its client may have been that node's.
        w.leader().await
    } else {
        let new = followers(&w, &old).remove(0);
        hand_lead(&w, &old, &new).await;
        new
    };
    let g = new.hosted(&w.app).unwrap();
    let last = g.applied();
    until(EVENTUALLY, "it leads", || g.status().is_leader).await;
    // Its first pass is slow, its pack fails, and the log is looked at again each time.
    testing::fail_piece(&w.app, true);
    let dir = &new.config.data_dir;
    testing::hold_proofs(dir, true);
    let into = new.config.backup_dir.as_ref().unwrap();
    testing::hold_backups(into);
    let slow = async {
        until(EVENTUALLY, "it begins", || testing::backup_held(into)).await;
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        testing::release_backups(into);
        until(EVENTUALLY, "it asks", || testing::holds_proofs(dir)).await;
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        testing::hold_proofs(dir, false);
    };
    let (_failed, ()) = tokio::join!(pass(&new, START + 2), slow);
    testing::fail_piece(&w.app, false);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    pass(&new, START + 2).await.unwrap();
    assert!(pieces(&new, &w.app).last().unwrap().2 >= last);
    assert_eq!(status(&w, &new).await.reason.as_deref(), Some("gap"));
    assert_eq!(gaps(&w, &new).await[1], "0");
    // After it, for the copy not to be the state that minute ended with.
    w.write(4).await;
    assert!(new.write_due_copies().await.is_empty());
    pass(&new, START + 3).await.unwrap();
    assert_eq!(status(&w, &new).await.reason, None);
    collect(&files_of_old, &new, &w.app);
    let built = (START..=START + 3).map(|minute| build_as(&new, &w.app, minute, true));
    let built: Vec<_> = built.collect();
    let (_, newest) = built.last().unwrap().as_ref().unwrap();
    assert!(*newest == live_rows(&new, &w.app));
    built
        .into_iter()
        .map(|b| b.map(drop).map_err(|e| e.code()))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_busy_app_loses_no_minute_when_its_lead_is_handed_on() {
    let minutes = minutes_after(Change::Handed).await;
    assert_eq!(minutes, [Ok(()); 4]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_busy_app_loses_no_minute_when_its_leader_crashes() {
    let minutes = minutes_after(Change::Crash).await;
    assert_eq!(minutes, [Ok(()); 4]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_busy_app_loses_no_minute_when_its_lead_goes_back() {
    let minutes = minutes_after(Change::Back).await;
    assert_eq!(minutes, [Ok(()); 4]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_leader_that_was_told_nothing_has_a_gap_until_its_full_copy() {
    let minutes = minutes_after(Change::Untold).await;
    let lost = Err("BACKUP_GAP");
    assert_eq!(minutes, [Ok(()), lost, Ok(()), Ok(())]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn followers_keep_the_log_after_what_the_leader_has_uploaded() {
    let w = World::new().await;
    let leader = w.leader().await;
    let follower = followers(&w, &leader).remove(0);
    let tell = async || drop(leader.compare_digests().await);
    let last = |n: usize| pieces(&leader, &w.app)[n].2;
    w.write(1).await;
    pass(&leader, START).await.unwrap();
    applied_everywhere(&w).await;
    uploaded(&leader, &files(&leader));
    tell().await;
    assert_eq!(keeps_after(&w, &follower), None, "no full copy yet");
    assert!(leader.write_due_copies().await.is_empty());
    tell().await;
    assert_eq!(keeps_after(&w, &follower), Some(last(0)));
    w.write(2).await;
    pass(&leader, START + 1).await.unwrap();
    w.write(3).await;
    pass(&leader, START + 2).await.unwrap();
    applied_everywhere(&w).await;
    tell().await;
    assert_eq!(keeps_after(&w, &follower), Some(last(0)), "not uploaded");
    // The one between is not: what is uploaded after it does not count.
    let all = files(&leader);
    let between = |n: &String| n.starts_with(&format!("{}.", START + 1));
    uploaded(
        &leader,
        &all.iter().filter(|n| !between(n)).cloned().collect(),
    );
    tell().await;
    assert_eq!(keeps_after(&w, &follower), Some(last(0)), "a hole");
    // As after a start, which reads from the directory what is there.
    leader.forget_pieces();
    pass(&leader, START + 3).await.unwrap();
    tell().await;
    assert_eq!(keeps_after(&w, &follower), Some(last(0)), "a hole");
    uploaded(&leader, &files(&leader));
    tell().await;
    assert_eq!(keeps_after(&w, &follower), Some(last(2)));
    // A leader that says nothing for ten minutes may never say anything again.
    testing::backup_clock(&follower.config.data_dir, START * 60);
    tell().await;
    pass(&follower, START + 9).await.unwrap();
    assert_eq!(keeps_after(&w, &follower), Some(last(2)));
    pass(&follower, START + 10).await.unwrap();
    assert_eq!(keeps_after(&w, &follower), None);
    // The leader before is told before its next pass, which leaves that as it is.
    w.write(4).await;
    hand_lead(&w, &leader, &follower).await;
    pass_and_copies(&follower, START + 11).await;
    applied_everywhere(&w).await;
    uploaded(&follower, &files(&follower));
    let _compared = follower.compare_digests().await;
    let last = pieces(&follower, &w.app).last().unwrap().2;
    assert_eq!(keeps_after(&w, &leader), Some(last));
    pass(&leader, START + 11).await.unwrap();
    assert_eq!(keeps_after(&w, &leader), Some(last));
}

/// The passes of a node may be more than ten minutes apart, when one takes long.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_leader_keeps_its_log_until_its_first_pass_however_late_that_is() {
    let w = World::new().await;
    let leader = w.leader().await;
    let follower = followers(&w, &leader).remove(0);
    let packed = tell_of_a_pack(&w, &leader, &follower, START).await;
    w.write(2).await;
    hand_lead(&w, &leader, &follower).await;
    let into = follower.config.backup_dir.as_ref().unwrap();
    testing::hold_backups(into);
    let kept = async {
        until(EVENTUALLY, "it begins", || testing::backup_held(into)).await;
        let kept = keeps_after(&w, &follower);
        testing::release_backups(into);
        kept
    };
    let (done, kept) = tokio::join!(pass(&follower, START + 11), kept);
    done.unwrap();
    assert_eq!(kept, Some(packed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_whose_clock_goes_back_counts_the_ten_minutes_from_there() {
    let w = World::new().await;
    let leader = w.leader().await;
    let follower = followers(&w, &leader).remove(0);
    let packed = tell_of_a_pack(&w, &leader, &follower, START + 5).await;
    for minute in [START, START + 9] {
        pass(&follower, minute).await.unwrap();
        assert_eq!(keeps_after(&w, &follower), Some(packed));
    }
    pass(&follower, START + 10).await.unwrap();
    assert_eq!(keeps_after(&w, &follower), None);
}

/// Has `leader` upload a pack and say so to `follower`, whose clock says `minute`. Answers the last
/// entry in it.
async fn tell_of_a_pack(w: &World, leader: &Node, follower: &Node, minute: u64) -> u64 {
    w.write(1).await;
    pass_and_copies(leader, START).await;
    applied_everywhere(w).await;
    uploaded(leader, &files(leader));
    testing::backup_clock(&follower.config.data_dir, minute * 60);
    let _compared = leader.compare_digests().await;
    let packed = pieces(leader, &w.app).last().unwrap().2;
    assert_eq!(keeps_after(w, follower), Some(packed));
    packed
}

/// As in a rolling upgrade, which moves leads to nodes that have just started.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_starts_again_keeps_its_log_for_its_first_pack() {
    let mut w = World::new().await;
    let leader = w.leader().await;
    let follower = followers(&w, &leader).remove(0);
    w.write(1).await;
    pass_and_copies(&leader, START).await;
    applied_everywhere(&w).await;
    uploaded(&leader, &files(&leader));
    let _compared = leader.compare_digests().await;
    let packed = pieces(&leader, &w.app).last().unwrap().2;
    for _ in 0..4 {
        write_much(&w).await;
    }
    applied_everywhere(&w).await;
    let g = follower.hosted(&w.app).unwrap();
    g.snapshot_through(g.applied(), EVENTUALLY).await.unwrap();
    until(EVENTUALLY, "its log is cut to the last pack", || {
        g.purged() == Some(packed)
    })
    .await;
    let i = usize::try_from(follower.config.node_id).unwrap() - 1;
    let config = Config::clone(&follower.config);
    drop((g, follower));
    w.c.stop(i).await;
    w.c.start_again_as(i, config).await;
    let follower = Arc::clone(&w.c.nodes[i].as_ref().unwrap().node);
    until(EVENTUALLY, "it hosts the app", || {
        follower
            .hosted(&w.app)
            .is_some_and(|g| g.purged() >= Some(packed))
    })
    .await;
    // Two looks at whether to cut.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    // It takes no lead before its leader sent it something.
    w.write(2).await;
    applied_everywhere(&w).await;
    hand_lead(&w, &leader, &follower).await;
    pass(&follower, START + 1).await.unwrap();
    let first = pieces(&follower, &w.app)[0].1;
    assert!(first <= packed + 1, "{first} after {packed}");
}

/// Nothing reads what a node keeps that writes no packs, also of an app it leads.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_without_packs_keeps_its_log_for_ten_minutes_after_a_start() {
    let mut w = World::new().await;
    let follower = followers(&w, &w.leader().await).remove(0);
    w.write(1).await;
    applied_everywhere(&w).await;
    let mut config = Config::clone(&follower.config);
    config.backup_upload_state = None;
    config.backup_upload_url = None;
    let i = usize::try_from(config.node_id).unwrap() - 1;
    drop(follower);
    w.c.stop(i).await;
    testing::backup_clock(&config.data_dir, START * 60);
    w.c.start_again_as(i, config).await;
    let node = Arc::clone(&w.c.nodes[i].as_ref().unwrap().node);
    until(EVENTUALLY, "it hosts the app", || {
        node.hosted(&w.app).is_some_and(|g| g.applied() > 0)
    })
    .await;
    // It takes no lead before its leader sent it something.
    w.write(2).await;
    applied_everywhere(&w).await;
    hand_lead(&w, &*w.leader().await, &node).await;
    pass(&node, START + 1).await.unwrap();
    assert!(keeps_after(&w, &node).is_some());
    pass(&node, START + 11).await.unwrap();
    assert_eq!(keeps_after(&w, &node), None);
}

/// The next leader said nothing yet when the lead comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_that_lost_the_lead_keeps_its_log_until_another_has_packs() {
    let w = World::new().await;
    let first = w.leader().await;
    let second = followers(&w, &first).remove(0);
    w.write(1).await;
    pass_and_copies(&first, START).await;
    hand_lead(&w, &first, &second).await;
    pass(&first, START + 1).await.unwrap();
    for _ in 0..4 {
        write_much(&w).await;
    }
    applied_everywhere(&w).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    w.write(2).await;
    hand_lead(&w, &second, &first).await;
    pass(&first, START + 2).await.unwrap();
    assert_whole(&first, &w.app);
    assert_eq!(gaps(&w, &first).await, ["0", "0", "0"]);
}

/// Without a leader there is nobody to say anything, and this node may lead next.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_keeps_its_log_while_there_is_no_leader() {
    let mut w = World::new().await;
    let leader = w.leader().await;
    let follower = followers(&w, &leader).remove(0);
    w.write(1).await;
    pass_and_copies(&leader, START).await;
    applied_everywhere(&w).await;
    uploaded(&leader, &files(&leader));
    testing::backup_clock(&follower.config.data_dir, START * 60);
    let _compared = leader.compare_digests().await;
    let kept = keeps_after(&w, &follower);
    assert!(kept.is_some());
    drop(leader);
    let is_other = |r: &Option<Running>| !Arc::ptr_eq(&r.as_ref().unwrap().node, &follower);
    let others: Vec<_> = (0..3).filter(|i| is_other(&w.c.nodes[*i])).collect();
    for i in others {
        w.c.crash(i).await;
    }
    let g = follower.hosted(&w.app).unwrap();
    until(EVENTUALLY, "there is no leader", || {
        g.status().leader.is_none()
    })
    .await;
    let _failed = pass(&follower, START + 30).await;
    assert_eq!(keeps_after(&w, &follower), kept);
}

/// A pack that went before it was uploaded is in no backup.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pack_that_is_gone_counts_as_uploaded_only_if_the_uploader_has_it() {
    let w = World::new().await;
    let leader = w.leader().await;
    let follower = followers(&w, &leader).remove(0);
    let tell = async || {
        let _compared = leader.compare_digests().await;
        keeps_after(&w, &follower)
    };
    w.write(1).await;
    pass_and_copies(&leader, START).await;
    applied_everywhere(&w).await;
    w.write(2).await;
    pass(&leader, START + 1).await.unwrap();
    applied_everywhere(&w).await;
    let of_first = files(&leader);
    uploaded(&leader, &of_first);
    let first = pieces(&leader, &w.app)[1].2;
    for name in &of_first {
        std::fs::remove_file(packs_of(&leader).join(name)).unwrap();
    }
    assert_eq!(tell().await, Some(first), "uploaded, then gone");
    w.write(3).await;
    pass(&leader, START + 2).await.unwrap();
    applied_everywhere(&w).await;
    for name in files(&leader) {
        std::fs::remove_file(packs_of(&leader).join(name)).unwrap();
    }
    assert_eq!(tell().await, Some(first), "gone");
    // A full copy after it is all there will be of it.
    for name in copies_of(&leader, &w.app) {
        let dir = leader.config.backup_dir.as_ref().unwrap().join(&w.app);
        std::fs::remove_file(dir.join(name)).unwrap();
    }
    pass_and_copies(&leader, START + 3).await;
    pass_and_copies(&leader, START + 14).await;
    let copied = copies(&leader, &w.app).last().unwrap().last.index;
    assert_eq!(tell().await, Some(copied));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_believes_only_its_leader_of_an_entry_it_has_too() {
    let w = World::new().await;
    let leader = w.leader().await;
    let follower = followers(&w, &leader).remove(0);
    for value in 1..6 {
        w.write(value).await;
    }
    applied_everywhere(&w).await;
    let g = follower.hosted(&w.app).unwrap();
    let last = g.metrics().last_applied.unwrap();
    let own = follower.config.node_id;
    let third = (1..=3).find(|id| *id != own && *id != leader.config.node_id);
    let leads = leader.config.node_id;
    let founding = follower.founding_id().unwrap();
    let tell = async |by: u64, last: LogId, founding: &str| {
        let founding = founding.to_owned();
        let ask = DigestsAsk {
            packed: [(g.id(), Packed { last, founding })].into(),
            ..DigestsAsk::default()
        };
        let _answer = follower.digests_for(by, &ask).await;
        keeps_after(&w, &follower)
    };
    let mut of_old_term = last;
    of_old_term.leader_id.term += 1;
    let mut beyond = last;
    beyond.index = u64::MAX;
    let bad = [
        (third.unwrap(), last, founding.as_str()),
        (leads, last, "another"),
        (leads, of_old_term, founding.as_str()),
        (leads, beyond, founding.as_str()),
    ];
    for (by, last, of) in bad {
        assert_eq!(tell(by, last, of).await, None);
    }
    assert_eq!(tell(leads, last, &founding).await, Some(last.index));
    for (by, last, of) in bad {
        let kept = tell(by, last, of).await;
        assert_eq!(kept, Some(g.applied()), "as it was");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_changes_how_much_log_a_running_node_keeps_for_backups() {
    let w = World::new().await;
    let node = w.leader().await;
    let allowed = || node.engine.held_logs_allowed();
    pass(&node, START).await.unwrap();
    assert_eq!(allowed(), (256 << 20, 4 << 30));
    clean_up::set_quota(&w, &node, "backupLogBytesPerApp", 1 << 30).await;
    clean_up::set_quota(&w, &node, "backupLogBytesPerNode", 2 << 30).await;
    pass(&node, START + 1).await.unwrap();
    assert_eq!(allowed(), (1 << 30, 2 << 30));
}

/// Every replica keeps logs now: past its limit for all of them a node lets go, and serves on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_over_its_limit_lets_the_log_go_and_serves_on() {
    let w = World::new().await;
    let leader = w.leader().await;
    let follower = followers(&w, &leader).remove(0);
    follower.engine.keep_all_for_backup_at_most(2 << 20);
    w.write(1).await;
    pass_and_copies(&leader, START).await;
    applied_everywhere(&w).await;
    uploaded(&leader, &files(&leader));
    let _compared = leader.compare_digests().await;
    let kept = keeps_after(&w, &follower).unwrap();
    assert_eq!(broken_holds(&w, &follower).await, "0");
    for _ in 0..5 {
        write_much(&w).await;
    }
    until(EVENTUALLY, "it lets go", || {
        follower.hosted(&w.app).unwrap().purged() > Some(kept)
    })
    .await;
    assert_ne!(broken_holds(&w, &follower).await, "0");
    w.write(7).await;
    applied_everywhere(&w).await;
    assert!(live_rows(&follower, &w.app) == live_rows(&leader, &w.app));
    assert_eq!(keeps_after(&w, &follower), None);
    pass(&leader, START + 1).await.unwrap();
    uploaded(&leader, &files(&leader));
    let _compared = leader.compare_digests().await;
    let last = pieces(&leader, &w.app).last().unwrap().2;
    assert_eq!(keeps_after(&w, &follower), Some(last), "kept again");
    w.write(9).await;
    hand_lead(&w, &leader, &follower).await;
    w.write(8).await;
}

/// The lead goes to another node and comes back between two passes of the first, which hears the
/// other's word meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_that_heard_another_s_word_between_two_passes_keeps_its_log() {
    let w = World::new().await;
    let first = w.leader().await;
    let second = followers(&w, &first).remove(0);
    w.write(1).await;
    pass_and_copies(&first, START).await;
    hand_lead(&w, &first, &second).await;
    pass_and_copies(&second, START).await;
    applied_everywhere(&w).await;
    uploaded(&second, &files(&second));
    let _compared = second.compare_digests().await;
    hand_lead(&w, &second, &first).await;
    for minute in [START + 1, START + 11] {
        w.write(minute).await;
        pass(&first, minute).await.unwrap();
        assert_eq!(
            keeps_after(&w, &first),
            pieces(&first, &w.app).last().map(|p| p.2),
            "after the pass of minute {minute}"
        );
    }
}

/// By their sizes alone the backups of an app say how well its content compresses.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_s_backups_stay_uncompressed_while_the_operator_wants_it() {
    let w = World::new().await;
    let node = w.leader().await;
    let org = node.sys(|s| s.apps.records[&w.app].org.to_string());
    let set = async |value: serde_json::Value| {
        let body = json!({ "org": &org, "uncompressedBackups": value });
        let ops = ops_of(&w, &node).await;
        let _set = ops_signed(&ops, "ops/quotas", body).await.unwrap();
        until(EVENTUALLY, "the node knows it", || {
            let known = |s: &calimero_node::system::SystemState| {
                (s.fleet.org_quotas.get(&*org)).and_then(|q| q.uncompressed_backups)
            };
            node.sys(known) == value.as_bool()
        })
        .await;
    };
    let ops = ops_of(&w, &node).await;
    let body = json!({ "org": "none", "uncompressedBackups": true });
    let e = ops_signed(&ops, "ops/quotas", body).await.unwrap_err();
    assert_eq!(e.code(), Some("REJECTED"), "{e}");

    let large = 60_000;
    let write = async || {
        let args = json!({ "key": "large", "value": "v".repeat(large) });
        let apps = w.alice.apps();
        let _done = (apps.call(&w.app, "put", Some(args), None, None, None).await).unwrap();
    };
    let piece = |minute: u64| {
        let ours = |r: &Row| r.of.app == w.app;
        let of = read(&node).into_iter().find(|p| p.minute == minute);
        let of = of.unwrap();
        let n = of.rows.iter().position(ours).unwrap();
        let name = files(&node)
            .into_iter()
            .find(|f| f.starts_with(&minute.to_string()))
            .unwrap();
        let file = std::fs::File::open(packs_of(&node).join(&name)).unwrap();
        Pack::open(file, node.cluster_key(), &name, "99.0.0")
            .unwrap()
            .piece_bytes(n)
    };

    write().await;
    pass(&node, START).await.unwrap();
    assert!(piece(START) < large as u64 / 4, "{}", piece(START));
    set(json!(true)).await;
    write().await;
    pass_and_copies(&node, START + 1).await;
    assert!(piece(START + 1) >= large as u64, "{}", piece(START + 1));
    let copy = copies_of(&node, &w.app).pop().unwrap();
    let dir = node.config.backup_dir.as_ref().unwrap();
    let bytes = dir.join(&w.app).join(copy).metadata().unwrap().len();
    assert!(bytes >= large as u64, "{bytes}");
    set(json!(null)).await;
    write().await;
    pass(&node, START + 2).await.unwrap();
    assert!(piece(START + 2) < large as u64 / 4, "{}", piece(START + 2));
}
