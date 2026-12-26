//! An append carries a bounded number of bytes, and its time limit follows its size.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use calimero_log::{
    testing, BoxFuture, Config, Engine, Group, GroupId, Machine, NodeId, RpcRequest, RpcResponse,
    StateTx, Transport, MAX_APPEND_TIME, MAX_ENTRY_BYTES,
};

const KEY: [u8; 32] = [9; 32];
const PATIENCE: Duration = Duration::from_secs(25); // under nextest's limit
const CHUNK: usize = 4 * 1024; // what one request sends before the next one's turn on a shared link
const BUDGET: usize = 24 * 1024 * 1024; // two full appends as a node counts them, twice their JSON

/// Keeps the numbers its commands start with.
struct Sink(Arc<Mutex<Vec<u16>>>);

impl Machine for Sink {
    const IN_MEMORY: bool = true;

    fn apply(&mut self, _index: u64, command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        if let Some(number) = command.first_chunk() {
            self.0.lock().unwrap().push(u16::from_be_bytes(*number));
        }
        Vec::new()
    }

    fn snapshot(&self) -> eyre::Result<Vec<u8>> {
        Ok(vec![1])
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }
}

/// An append that was taken: what it carried and the last log index the follower named.
#[derive(Clone, Debug)]
struct Answer {
    group: GroupId,
    target: NodeId,
    entries: usize,
    last_sent: Option<u64>,
    matching: Option<u64>,
}

#[derive(Default)]
struct Net {
    engines: RwLock<HashMap<NodeId, Arc<Engine>>>,
    /// Nodes no request reaches or leaves.
    down: Mutex<BTreeSet<NodeId>>,
    /// Nodes that take appends with entries and never answer them.
    silent: Mutex<BTreeSet<NodeId>>,
    /// The most entries an append may carry for its answer to come back; 0: any number.
    takes: AtomicUsize,
    answers: Mutex<Vec<Answer>>,
    /// Bytes of requests a node (second) holds of another; past [`BUDGET`] it refuses.
    holds: Mutex<HashMap<(NodeId, NodeId), usize>>,
    refused: AtomicUsize,
    /// How many appends of each node a silent node has taken.
    unanswered: Mutex<HashMap<NodeId, usize>>,
    /// Bytes a second each link carries; `None`: as fast as asked.
    rate: Option<f64>,
    /// Bytes a second that all appends with entries to node 3 share, and when it is free again.
    shared: Mutex<Option<(f64, tokio::time::Instant)>>,
}

struct Wire(Arc<Net>, NodeId);

struct Held(Arc<Net>, (NodeId, NodeId), usize);

impl Drop for Held {
    fn drop(&mut self) {
        *self.0.holds.lock().unwrap().get_mut(&self.1).unwrap() -= self.2;
    }
}

impl Net {
    /// Carry `bytes` over the shared link, a chunk each turn, beside the other requests on it.
    async fn share(&self, bytes: usize) {
        for _ in 0..bytes.div_ceil(CHUNK) {
            let sent = match self.shared.lock().unwrap().as_mut() {
                Some((rate, free)) => {
                    let took = Duration::from_secs_f64(CHUNK as f64 / *rate);
                    *free = (*free).max(tokio::time::Instant::now()) + took;
                    *free
                }
                None => return,
            };
            tokio::time::sleep_until(sent).await;
        }
    }

    fn hold(self: &Arc<Self>, link: (NodeId, NodeId), bytes: usize) -> Result<Held, String> {
        let mut holds = self.holds.lock().unwrap();
        let held = holds.entry(link).or_default();
        if *held + bytes > BUDGET {
            let _count = self.refused.fetch_add(1, Ordering::SeqCst);
            return Err("busy".into());
        }
        *held += bytes;
        Ok(Held(Arc::clone(self), link, bytes))
    }
}

impl Transport for Wire {
    fn send(
        &self,
        target: NodeId,
        _addr: String,
        group: GroupId,
        request: RpcRequest,
    ) -> BoxFuture<Result<RpcResponse, String>> {
        let (net, me) = (Arc::clone(&self.0), self.1);
        Box::pin(async move {
            let down = |id| net.down.lock().unwrap().contains(id);
            if down(&me) || down(&target) {
                return Err("down".into());
            }
            let (entries, last_sent) = match &request {
                RpcRequest::Append(a) => (a.entries.len(), a.last_log_id().map(|id| id.index)),
                _ => (0, None),
            };
            let takes = net.takes.load(Ordering::SeqCst);
            let silent = net.silent.lock().unwrap().contains(&target);
            if entries > 0 && silent {
                *net.unanswered.lock().unwrap().entry(me).or_default() += 1;
                std::future::pending::<()>().await;
            }
            let sent = serde_json::to_vec(&request).unwrap().len();
            let _held = net.hold((me, target), 2 * sent)?;
            if let Some(rate) = net.rate {
                tokio::time::sleep(Duration::from_secs_f64(sent as f64 / rate)).await;
            }
            if entries > 0 && target == 3 {
                net.share(sent).await;
            }
            let engine = net.engines.read().unwrap().get(&target).cloned();
            let answer = engine.unwrap().handle_rpc(group, request).await;
            if takes > 0 && entries > takes {
                std::future::pending::<()>().await;
            }
            if let RpcResponse::Append(Ok(matching)) = &answer {
                net.answers.lock().unwrap().push(Answer {
                    group,
                    target,
                    entries,
                    last_sent,
                    matching: matching.map(|id| id.index),
                });
            }
            Ok(answer)
        })
    }
}

/// One group's handle on each node.
type Replicas = HashMap<NodeId, Arc<Group<Sink>>>;

struct Cluster {
    net: Arc<Net>,
    groups: Replicas,
    applied: HashMap<NodeId, Arc<Mutex<Vec<u16>>>>,
    dirs: Vec<tempfile::TempDir>,
}

/// Three nodes with a node's own timings, and no snapshot to catch a follower up instead.
async fn cluster(rate: Option<f64>) -> Cluster {
    let net = Arc::new(Net {
        rate,
        ..Net::default()
    });
    let config = Config {
        snapshot_every: 1_000_000,
        ..Config::default()
    };
    let (mut groups, mut applied, mut dirs) = (HashMap::new(), HashMap::new(), Vec::new());
    for id in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let wire = Arc::new(Wire(Arc::clone(&net), id));
        let engine = Engine::open(id, dir.path(), &KEY, wire, config.clone()).unwrap();
        let numbers = Arc::default();
        let sink = Sink(Arc::clone(&numbers));
        let _new = applied.insert(id, numbers);
        let _new = groups.insert(id, engine.start_group(1, sink).await.unwrap());
        let _new = net.engines.write().unwrap().insert(id, engine);
        dirs.push(dir);
    }
    groups[&1].initialize(voters()).await.unwrap();
    Cluster {
        net,
        groups,
        applied,
        dirs,
    }
}

fn voters() -> BTreeMap<NodeId, String> {
    (1..=3).map(|i| (i, format!("node-{i}"))).collect()
}

/// `n` more groups, each with `entries` of `bytes` that node 3, away since, has not got.
async fn backlogs(c: &Cluster, n: u64, entries: usize, bytes: usize) -> Vec<(Replicas, u64)> {
    let engines = c.net.engines.read().unwrap().clone();
    let mut groups = Vec::new();
    for id in 2..n + 2 {
        let mut replicas = Replicas::new();
        for (node, engine) in &engines {
            let group = engine.start_group(id, Sink(Arc::default())).await;
            let _new = replicas.insert(*node, group.unwrap());
        }
        replicas[&1].initialize(voters()).await.unwrap();
        let _leader = leader(&replicas).await;
        groups.push(replicas);
    }
    assert!(c.net.down.lock().unwrap().insert(3));
    let mut behind = Vec::new();
    for replicas in groups {
        let last = write_many(&replicas, entries, bytes).await;
        behind.push((replicas, last));
    }
    behind
}

async fn leader(groups: &Replicas) -> Arc<Group<Sink>> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(g) = groups.values().find(|g| g.status().is_leader) {
            return Arc::clone(g);
        }
        assert!(Instant::now() < deadline, "no leader");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Writes `command` to whichever node leads; its index.
async fn write(groups: &Replicas, command: Vec<u8>) -> u64 {
    for _ in 0..5 {
        let sent = leader(groups)
            .await
            .write(command.clone(), testing::soon())
            .await;
        if let Ok((index, _)) = sent {
            return index;
        }
    }
    panic!("a write failed five times");
}

/// `n` of the largest entries, written at once; the last index.
async fn write_large(groups: &Replicas, n: usize) -> u64 {
    write_many(groups, n, MAX_ENTRY_BYTES).await
}

/// `n` entries of `bytes`, written at once; the last index.
async fn write_many(groups: &Replicas, n: usize, bytes: usize) -> u64 {
    let writes = (0..n).map(|_| write(groups, vec![7; bytes]));
    let written = futures_util::future::join_all(writes).await;
    written.into_iter().max().unwrap()
}

/// The link's rate makes the size-based part of the time limit matter.
#[tokio::test(flavor = "multi_thread")]
async fn an_appends_time_follows_its_size() {
    let c = cluster(Some(5e6)).await;
    let _index = write_large(&c.groups, 8).await;
}

/// The first time limit of the largest entry (0.7 s) is under what the link takes (1.2 s).
#[tokio::test(flavor = "multi_thread")]
async fn an_append_gets_more_time_after_a_timeout() {
    let c = cluster(Some(1.2e6)).await;
    let _index = write_large(&c.groups, 1).await;
}

/// Past openraft's 300 entries in one append, over a link that loses the answer to more than 150.
#[tokio::test(flavor = "multi_thread")]
async fn a_backlog_arrives_in_order_in_shorter_appends() {
    let c = cluster(None).await;
    let lead = leader(&c.groups).await.node_id();
    let away = (1..=3).find(|id| *id != lead).unwrap();
    assert!(c.net.down.lock().unwrap().insert(away));
    let command = |n: u16| [&n.to_be_bytes()[..], &[7; 8192]].concat();
    let writes = (0..320).map(|n| write(&c.groups, command(n)));
    let written = futures_util::future::join_all(writes).await;
    let last = written.into_iter().max().unwrap();
    c.net.takes.store(150, Ordering::SeqCst);
    assert!(c.net.down.lock().unwrap().remove(&away));
    let there = &c.groups[&away];
    assert!(
        there.wait_applied(last, Duration::from_secs(20)).await,
        "at {}",
        there.applied()
    );

    // A write tried again can be in the log twice: the leader says what is right.
    let applied = |id| c.applied[&id].lock().unwrap().clone();
    assert!(applied(lead).len() >= 320);
    assert_eq!(applied(away), applied(lead));
    let answers = c.net.answers.lock().unwrap().clone();
    let to_away: Vec<_> = answers.iter().filter(|a| a.target == away).collect();
    assert!(to_away.iter().any(|a| a.entries > 1));
    assert!(
        to_away.iter().all(|a| a.matching == a.last_sent),
        "{to_away:?}"
    );
}

/// Its syncs take longer than a small append's time, in eight groups one after the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_follower_on_a_slow_disk_catches_up_with_small_writes() {
    let c = cluster(None).await;
    let behind = backlogs(&c, 8, 1, 100).await;
    assert!(c.net.down.lock().unwrap().remove(&3));
    for (groups, last) in &behind {
        assert!(groups[&3].wait_applied(*last, PATIENCE).await);
    }
    for group in 2..10 {
        testing::slow_synced_writes(c.dirs[2].path(), group, Duration::from_millis(250));
    }
    c.net.answers.lock().unwrap().clear();
    let from = Instant::now();
    let mut last = Vec::new();
    for (groups, _) in &behind {
        let mut index = 0;
        for _ in 0..20 {
            index = write(groups, vec![7; 100]).await;
        }
        last.push(index);
    }
    for ((groups, _), last) in behind.iter().zip(last) {
        let lead = leader(groups).await;
        let synced = || {
            let by_node = lead.metrics().replication?;
            by_node.get(&3)?.as_ref().map(|id| id.index)
        };
        while synced() < Some(last) {
            assert!(from.elapsed() < PATIENCE, "at {:?}", synced());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    let answers = c.net.answers.lock().unwrap();
    let to_it = |a: &&Answer| a.target == 3 && a.entries > 0;
    let appends = answers.iter().filter(to_it).count();
    println!("caught up after {:?}, {appends} appends", from.elapsed());
    assert!(appends <= 40, "{appends} appends for 160 entries");
}

/// `groups` with `entries` of `bytes` each to catch up over one link of `rate` bytes a second.
async fn catch_up_over_a_shared_link(groups: u64, entries: usize, bytes: usize, rate: f64) {
    let c = cluster(None).await;
    let behind = backlogs(&c, groups, entries, bytes).await;
    *c.net.shared.lock().unwrap() = Some((rate, tokio::time::Instant::now()));
    assert!(c.net.down.lock().unwrap().remove(&3));
    let from = Instant::now();
    for (groups, last) in &behind {
        let left = PATIENCE.saturating_sub(from.elapsed());
        assert!(groups[&3].wait_applied(*last, left).await, "not caught up");
    }
    println!("caught up after {:?}", from.elapsed());
}

/// One append takes the link 1.7 s, over eight times a heartbeat interval.
#[tokio::test(flavor = "multi_thread")]
async fn small_entries_catch_up_over_a_slow_link() {
    catch_up_over_a_shared_link(1, 60, 1000, 5e4).await;
}

/// All the groups' appends together take the link 2.2 s.
#[tokio::test(flavor = "multi_thread")]
async fn many_groups_catch_up_with_small_entries_over_one_link() {
    catch_up_over_a_shared_link(40, 60, 1000, 1.5e6).await;
}

/// Each entry takes the 10 Mbit/s link 1.1 s alone, and past the longest append time beside seven.
#[tokio::test(flavor = "multi_thread")]
async fn a_few_groups_catch_up_with_large_entries_over_one_link() {
    catch_up_over_a_shared_link(8, 1, MAX_ENTRY_BYTES, 1.25e6).await;
}

/// Node 3 is needed for the majority, and the other groups' full appends to it wait their turn:
/// ten writes behind them would each see most of them answered first.
#[tokio::test(flavor = "multi_thread")]
async fn a_group_commits_small_writes_while_others_catch_a_needed_node_up() {
    let c = cluster(None).await;
    let behind = backlogs(&c, 16, 4, MAX_ENTRY_BYTES).await;
    let _index = write(&c.groups, vec![0, 0]).await; // so that node 3 cannot win this group either
    let lead = leader(&c.groups).await.node_id();
    *c.net.shared.lock().unwrap() = Some((1e7, tokio::time::Instant::now()));
    assert!(c.net.down.lock().unwrap().insert(3 - lead));
    assert!(c.net.down.lock().unwrap().remove(&3));
    tokio::time::sleep(Duration::from_millis(600)).await; // past openraft's wait after an error
    let led = || {
        let here = |(groups, _): &&(Replicas, u64)| groups[&lead].status().is_leader;
        behind.iter().filter(here).count()
    };
    let from = Instant::now();
    while led() < 12 {
        assert!(from.elapsed() < PATIENCE, "leads {}", led());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let of_others = || {
        let answers = c.net.answers.lock().unwrap();
        let theirs = |a: &&Answer| a.target == 3 && a.group != 1 && a.entries > 0;
        answers.iter().filter(theirs).count()
    };
    let before = of_others();
    for _ in 0..10 {
        let _index = write(&c.groups, vec![7; 5_000]).await;
    }
    let meanwhile = of_others() - before;
    let left = |(groups, last): &&(Replicas, u64)| groups[&3].applied() < *last;
    let left = behind.iter().filter(left).count();
    println!(
        "{meanwhile} appends of others answered meanwhile, {before} before, {left} groups left"
    );
    assert!(meanwhile <= 4, "{meanwhile}");
    assert!(left > 0, "no other group was still behind");
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_go_on_while_one_follower_is_silent() {
    let c = cluster(None).await;
    let lead = leader(&c.groups).await.node_id();
    let silent = (1..=3).find(|id| *id != lead).unwrap();
    assert!(c.net.silent.lock().unwrap().insert(silent));
    let from = Instant::now();
    while from.elapsed() < Duration::from_secs(3) {
        let at = Instant::now();
        let _index = write_large(&c.groups, 4).await;
        assert!(at.elapsed() < Duration::from_secs(5), "{:?}", at.elapsed());
    }
}

/// Together the backlogs are far over what node 3 holds at once.
#[tokio::test(flavor = "multi_thread")]
async fn many_groups_catch_one_follower_up_and_small_writes_reach_it_meanwhile() {
    let c = cluster(Some(2e7)).await;
    let behind = backlogs(&c, 12, 4, MAX_ENTRY_BYTES).await;
    assert!(c.net.down.lock().unwrap().remove(&3));
    let caught_up = |(groups, last): &(Replicas, u64)| groups[&3].applied() >= *last;
    let by = Instant::now() + PATIENCE;
    let mut meanwhile = 0;
    loop {
        let index = write(&c.groups, vec![1, 1]).await;
        let left = by.saturating_duration_since(Instant::now());
        assert!(c.groups[&3].wait_applied(index, left).await, "not there");
        if behind.iter().all(caught_up) {
            break;
        }
        meanwhile += 1;
    }
    assert!(meanwhile > 1, "small writes waited for the large ones");
    assert_eq!(c.net.refused.load(Ordering::SeqCst), 0);
}

/// Until a silent node has taken `n` appends of `from`.
async fn open_appends(c: &Cluster, from: NodeId, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let open = || c.net.unanswered.lock().unwrap().get(&from).copied();
    while open().unwrap_or(0) < n {
        assert!(Instant::now() < deadline, "no open append");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Eight groups or more wait at one node, where two appends may be open: the store closes with
/// those two, not after four turns.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_stops_closes_its_store_while_appends_are_open() {
    let c = cluster(None).await;
    let behind = backlogs(&c, 16, 4, MAX_ENTRY_BYTES).await;
    let leads = |id: &NodeId| {
        let led = |(groups, _): &&(Replicas, u64)| groups[id].status().is_leader;
        behind.iter().filter(led).count()
    };
    let busiest = (1..=2).max_by_key(leads).unwrap();
    assert!(c.net.silent.lock().unwrap().insert(3));
    assert!(c.net.down.lock().unwrap().remove(&3));
    open_appends(&c, busiest, 2).await;
    tokio::time::sleep(Duration::from_millis(600)).await; // past openraft's wait after an error
    let engine = c.net.engines.write().unwrap().remove(&busiest).unwrap();
    let store = engine.store_watch();
    let from = Instant::now();
    engine.shutdown().await;
    drop((engine, behind, c));
    while store.is_open() {
        assert!(from.elapsed() < MAX_APPEND_TIME, "the store is still open");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!("closed after {:?}", from.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_is_cut_while_an_append_is_open_and_the_follower_catches_up() {
    let c = cluster(None).await;
    let lead = leader(&c.groups).await;
    let silent = (1..=3).find(|id| *id != lead.node_id()).unwrap();
    assert!(c.net.silent.lock().unwrap().insert(silent));
    let last = write_large(&c.groups, 4).await;
    open_appends(&c, lead.node_id(), 1).await;
    let wait = Duration::from_secs(15);
    lead.snapshot_through(last, wait).await.unwrap();
    lead.purge_log_through(last, wait).await.unwrap();
    assert!(c.net.silent.lock().unwrap().remove(&silent));
    assert!(c.groups[&silent].wait_applied(last, wait).await);
}
