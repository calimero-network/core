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
    StateTx, Transport, MAX_ENTRY_BYTES,
};

const KEY: [u8; 32] = [9; 32];
const BUDGET: usize = 24 * 1024 * 1024; // two full appends as a node counts them, twice their JSON
const STOP_WAIT: Duration = Duration::from_secs(10); // a node's own, for its store to close

/// Keeps the numbers of the small commands it applied.
struct Sink(Arc<Mutex<Vec<u16>>>);

impl Machine for Sink {
    const IN_MEMORY: bool = true;

    fn apply(&mut self, _index: u64, command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        if let Ok(number) = command.try_into() {
            self.0.lock().unwrap().push(u16::from_be_bytes(number));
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
    /// Bytes of requests each node holds; past [`BUDGET`] it refuses and counts it.
    holds: Mutex<HashMap<NodeId, usize>>,
    refused: AtomicUsize,
    /// Appends a silent node holds open.
    unanswered: AtomicUsize,
    /// Bytes a second each link carries; `None`: as fast as asked.
    rate: Option<f64>,
}

struct Wire(Arc<Net>, NodeId);

struct Held(Arc<Net>, NodeId, usize);

impl Drop for Held {
    fn drop(&mut self) {
        *self.0.holds.lock().unwrap().get_mut(&self.1).unwrap() -= self.2;
    }
}

impl Net {
    fn hold(self: &Arc<Self>, target: NodeId, bytes: usize) -> Result<Held, String> {
        let mut holds = self.holds.lock().unwrap();
        let held = holds.entry(target).or_default();
        if *held + bytes > BUDGET {
            let _count = self.refused.fetch_add(1, Ordering::SeqCst);
            return Err("busy".into());
        }
        *held += bytes;
        Ok(Held(Arc::clone(self), target, bytes))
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
                let _open = net.unanswered.fetch_add(1, Ordering::SeqCst);
                std::future::pending::<()>().await;
            }
            let sent = serde_json::to_vec(&request).unwrap().len();
            let _held = net.hold(target, 2 * sent)?;
            if let Some(rate) = net.rate {
                tokio::time::sleep(Duration::from_secs_f64(sent as f64 / rate)).await;
            }
            let engine = net.engines.read().unwrap().get(&target).cloned();
            let answer = engine.unwrap().handle_rpc(group, request).await;
            if takes > 0 && entries > takes {
                std::future::pending::<()>().await;
            }
            if let RpcResponse::Append(Ok(matching)) = &answer {
                net.answers.lock().unwrap().push(Answer {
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
    _dirs: Vec<tempfile::TempDir>,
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
        _dirs: dirs,
    }
}

fn voters() -> BTreeMap<NodeId, String> {
    (1..=3).map(|i| (i, format!("node-{i}"))).collect()
}

/// `n` more groups, each with a full append that node 3, away since, has not got.
async fn backlogs(c: &Cluster, n: u64) -> Vec<(Replicas, u64)> {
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
        let last = write_large(&replicas, 4).await;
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
    let writes = (0..n).map(|_| write(groups, vec![7; MAX_ENTRY_BYTES]));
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

/// Past openraft's 300 entries in one append, over a link that loses the answer to more than 40.
#[tokio::test(flavor = "multi_thread")]
async fn a_backlog_arrives_in_order_in_shorter_appends() {
    let c = cluster(None).await;
    let lead = leader(&c.groups).await.node_id();
    let away = (1..=3).find(|id| *id != lead).unwrap();
    assert!(c.net.down.lock().unwrap().insert(away));
    let writes = (0_u16..320).map(|n| write(&c.groups, n.to_be_bytes().to_vec()));
    let written = futures_util::future::join_all(writes).await;
    let last = written.into_iter().max().unwrap();
    c.net.takes.store(40, Ordering::SeqCst);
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
    let behind = backlogs(&c, 12).await;
    assert!(c.net.down.lock().unwrap().remove(&3));
    let caught_up = |(groups, last): &(Replicas, u64)| groups[&3].applied() >= *last;
    let from = Instant::now();
    let mut meanwhile = 0;
    while !behind.iter().all(caught_up) {
        let index = write(&c.groups, vec![1, 1]).await;
        let there = &c.groups[&3];
        assert!(there.wait_applied(index, Duration::from_secs(2)).await);
        assert!(from.elapsed() < Duration::from_secs(25), "not caught up");
        meanwhile += 1;
    }
    assert!(meanwhile > 1);
    assert_eq!(c.net.refused.load(Ordering::SeqCst), 0);
}

/// Until `n` appends wait at a silent node.
async fn open_appends(c: &Cluster, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while c.net.unanswered.load(Ordering::SeqCst) < n {
        assert!(Instant::now() < deadline, "no open append");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// More appends than may be open at once: one waiting for its turn must not outlast the stop.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_stops_closes_its_store_while_appends_are_open() {
    let c = cluster(None).await;
    let behind = backlogs(&c, 12).await;
    assert!(c.net.silent.lock().unwrap().insert(3));
    assert!(c.net.down.lock().unwrap().remove(&3));
    open_appends(&c, 2).await;
    let engine = c.net.engines.write().unwrap().remove(&1).unwrap();
    let store = engine.store_watch();
    engine.shutdown().await;
    drop((engine, behind, c));
    let from = Instant::now();
    while store.is_open() {
        assert!(from.elapsed() < STOP_WAIT, "the store is still open");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_is_cut_while_an_append_is_open_and_the_follower_catches_up() {
    let c = cluster(None).await;
    let lead = leader(&c.groups).await;
    let silent = (1..=3).find(|id| *id != lead.node_id()).unwrap();
    assert!(c.net.silent.lock().unwrap().insert(silent));
    let last = write_large(&c.groups, 4).await;
    open_appends(&c, 1).await;
    let wait = Duration::from_secs(15);
    lead.snapshot_through(last, wait).await.unwrap();
    lead.purge_log_through(last, wait).await.unwrap();
    assert!(c.net.silent.lock().unwrap().remove(&silent));
    assert!(c.groups[&silent].wait_applied(last, wait).await);
}
