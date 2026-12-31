//! A slow disk under one group does not hold up the node's other groups.
//!
//! Every group of a node shares the node's async workers. A synced write (a log
//! append, a vote) or snapshot file I/O run inline on one would hold it for as
//! long as the disk takes, and every other group's heartbeats, elections and
//! RPCs wait behind it. The runtime here has one worker, so any blocking call
//! shows as the whole of its delay.
//!
//! An unsynced write waits for the disk too: RocksDB writes in groups, and a
//! write that arrives while a synced one is in its fsync joins or queues
//! behind it. `testing::slow_synced_writes` holds the node's write path for its
//! delay as that fsync would, so a write left on a worker shows as a stall.
//! The stall is told by order rather than latency (a loaded runner's own fsync
//! or a descheduled thread can take as long): a synced write of the slow group
//! held on a node, the healthy group's commit reaching that node must leave
//! this test's only worker running while the same write still waits.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use calimero_log::{
    testing, BoxFuture, Config, Engine, Group, GroupId, Machine, NodeId, Proposal, RpcRequest,
    RpcResponse, StateTx, Transport, WriteError,
};

const KEY: [u8; 32] = [5; 32];
const SLOW: GroupId = 1;
const HEALTHY: GroupId = 2;
/// How long each synced write of the slow group takes: longer than the
/// election timeout's lower bound would allow a worker to stall.
const SYNC_DELAY: Duration = Duration::from_millis(250);
/// The most a 10 ms tick may run late while the slow group writes.
const MAX_LATE: Duration = Duration::from_millis(100);
/// The longest a held synced write of the slow group waits: far past any
/// write's own disk time or a descheduled thread, so a worker that waits for
/// it cannot run again first.
const HOLD: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Kv(BTreeMap<String, String>);

impl Machine for Kv {
    const IN_MEMORY: bool = true;

    fn apply(&mut self, _index: u64, command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        let s = String::from_utf8_lossy(command);
        let (k, v) = s.split_once('=').unwrap_or((&s, ""));
        let _prev = self.0.insert(k.to_owned(), v.to_owned());
        Vec::new()
    }

    fn snapshot(&self) -> eyre::Result<Vec<u8>> {
        Ok(serde_json::to_vec(&self.0)?)
    }

    fn restore(&mut self, data: &[u8]) -> eyre::Result<()> {
        self.0 = if data.is_empty() {
            BTreeMap::new()
        } else {
            serde_json::from_slice(data)?
        };
        Ok(())
    }
}

#[derive(Default)]
struct Net {
    engines: RwLock<HashMap<NodeId, Arc<Engine>>>,
    /// Requests to these (node, group) wait before they are delivered.
    paused: Mutex<HashSet<(NodeId, GroupId)>>,
    /// Replies from these (node, group) wait before they are returned.
    held_replies: Mutex<HashSet<(NodeId, GroupId)>>,
}

impl Net {
    async fn wait_while(set: &Mutex<HashSet<(NodeId, GroupId)>>, at: (NodeId, GroupId)) {
        while set.lock().unwrap().contains(&at) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    fn set(set: &Mutex<HashSet<(NodeId, GroupId)>>, at: (NodeId, GroupId), on: bool) {
        let mut s = set.lock().unwrap();
        let _changed = if on { s.insert(at) } else { s.remove(&at) };
    }
}

struct Wire(Arc<Net>);

impl Transport for Wire {
    fn send(
        &self,
        target: NodeId,
        _addr: String,
        group: GroupId,
        request: RpcRequest,
    ) -> BoxFuture<Result<RpcResponse, String>> {
        let net = Arc::clone(&self.0);
        Box::pin(async move {
            Net::wait_while(&net.paused, (target, group)).await;
            let engine = net.engines.read().unwrap().get(&target).cloned();
            let reply = match engine {
                Some(e) => Ok(e.handle_rpc(group, request).await),
                None => Err("no such node".into()),
            };
            Net::wait_while(&net.held_replies, (target, group)).await;
            reply
        })
    }
}

type Groups = HashMap<NodeId, Arc<Group<Kv>>>;

async fn leader(groups: &Groups) -> NodeId {
    for _ in 0..200 {
        if let Some(g) = groups.values().find(|g| g.status().is_leader) {
            return g.node_id();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no leader");
}

/// Write `key` through the group's leader; the index it was appended at.
async fn put(groups: &Groups, key: &str) -> u64 {
    for _ in 0..50 {
        let id = leader(groups).await;
        let cmd = format!("{key}=v").into_bytes();
        match groups[&id]
            .propose(
                |_m, _applied| Proposal::Append(cmd.clone()),
                calimero_log::testing::soon(),
            )
            .await
        {
            Ok(p) => return p.index,
            Err(WriteError::NotLeader { .. } | WriteError::Unavailable(_)) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => panic!("{e}"),
        }
    }
    panic!("write never succeeded");
}

fn terms(groups: &Groups) -> Vec<u64> {
    let mut t: Vec<u64> = groups.values().map(|g| g.status().term).collect();
    t.sort_unstable();
    t
}

/// One worker thread, as a node under load has none to spare: before synced
/// writes left the workers, every append of the slow group stopped the ticker
/// (and every other group) for the whole fsync. Then the commit index, an
/// unsynced write, lands on a node while a synced write holds
/// its write path: saved on the worker, it stopped the runtime until that
/// write went on.
#[tokio::test(flavor = "current_thread")]
async fn a_slow_disk_under_one_group_does_not_stall_the_others() {
    let net = Arc::new(Net::default());
    let config = Config {
        heartbeat_ms: 50,
        election_min_ms: 300,
        election_max_ms: 600,
        snapshot_every: 1000,
        snapshot_scale_bytes: None,
        log_budget: Default::default(),
        memory: Default::default(),
        ordered_tags: &[],
    };
    let mut dirs = Vec::new();
    let mut slow = Groups::new();
    let mut healthy = Groups::new();
    for id in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(
            id,
            dir.path(),
            &KEY,
            Arc::new(Wire(Arc::clone(&net))),
            config.clone(),
        )
        .unwrap();
        let _s = slow.insert(id, engine.start_group(SLOW, Kv::default()).await.unwrap());
        let _h = healthy.insert(
            id,
            engine.start_group(HEALTHY, Kv::default()).await.unwrap(),
        );
        let _prev = net.engines.write().unwrap().insert(id, engine);
        dirs.push(dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
    slow[&1].initialize(voters.clone()).await.unwrap();
    healthy[&1].initialize(voters).await.unwrap();
    let _index = put(&slow, "warm").await;
    let _index = put(&healthy, "warm").await;
    // Let every follower learn the healthy group's leader before its terms are taken.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let healthy_terms = terms(&healthy);

    for dir in &dirs {
        testing::slow_synced_writes(dir.path(), SLOW, SYNC_DELAY);
    }
    let ticking = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let ticker = {
        let ticking = Arc::clone(&ticking);
        tokio::spawn(async move {
            let mut late = Duration::ZERO;
            while ticking.load(std::sync::atomic::Ordering::Relaxed) {
                let at = Instant::now();
                tokio::time::sleep(Duration::from_millis(10)).await;
                late = late.max(at.elapsed().saturating_sub(Duration::from_millis(10)));
            }
            late
        })
    };
    let started = Instant::now();
    let ((), ()) = tokio::join!(
        async {
            for i in 0..4 {
                let _index = put(&slow, &format!("slow{i}")).await;
            }
        },
        async {
            while started.elapsed() < SYNC_DELAY * 6 {
                let _index = put(&healthy, "beside").await;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    );
    ticking.store(false, std::sync::atomic::Ordering::Relaxed);
    let late = ticker.await.unwrap();
    for dir in &dirs {
        testing::heal_synced_writes(dir.path(), SLOW);
    }
    assert!(
        late < MAX_LATE,
        "a worker stalled {late:?} on the slow group's disk (at most {MAX_LATE:?})"
    );

    // A follower of the healthy group appends an entry the leader does not
    // hear of (its replies held, the other follower cut off), so the entry
    // commits only later. A synced write then holds that
    // follower's write path, and the commit reaches it: openraft saves the
    // commit index from the group's core, on the worker. The held write must
    // still be the one waiting when this test runs again.
    let lead = leader(&healthy).await;
    let mut followers = (1..=3).filter(|id| *id != lead);
    let (x, y) = (followers.next().unwrap(), followers.next().unwrap());
    let dir = dirs[usize::try_from(x).unwrap() - 1].path();
    Net::set(&net.paused, (y, HEALTHY), true);
    Net::set(&net.held_replies, (x, HEALTHY), true);
    let appended = healthy[&x].status().last_log.unwrap_or(0);
    let write = {
        let healthy = healthy.clone();
        tokio::spawn(async move { put(&healthy, "committed-later").await })
    };
    let at = Instant::now();
    while healthy[&x].status().last_log.unwrap_or(0) <= appended {
        assert!(
            at.elapsed() < HOLD,
            "node {x} never appended the healthy write"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let engine = Arc::clone(&net.engines.read().unwrap()[&x]);
    let (holder, held) = hold_disk(&engine, dir);
    Net::set(&net.held_replies, (x, HEALTHY), false);
    let index = write.await.unwrap();
    // The leader tells node `x` the commit with its next heartbeat or two.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        testing::synced_write_waiting(dir, NODE_ROWS),
        Some(held),
        "this test's only worker ran again only after node {x}'s held synced write \
         went on: the healthy group's commit index ({index}) was saved on it"
    );
    testing::heal_synced_writes(dir, NODE_ROWS);
    Net::set(&net.paused, (y, HEALTHY), false);
    holder.join().unwrap().unwrap();
    for g in healthy.values() {
        assert!(
            g.wait_applied(index, HOLD).await,
            "node {} never applied the healthy write",
            g.node_id()
        );
    }

    assert_eq!(
        terms(&healthy),
        healthy_terms,
        "the healthy group elected a new leader while the other's disk was slow or held"
    );
}

/// A machine that keeps its state on the disk: every applied batch commits a
/// write (the applied index at least).
#[derive(Default)]
struct OnDisk(u64);

impl Machine for OnDisk {
    fn apply(&mut self, _index: u64, _command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        self.0 += 1;
        Vec::new()
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }
}

/// The group id of a node's own rows (`store::NODE_ROWS`), whose synced write
/// `Engine::put_node_meta` makes.
const NODE_ROWS: GroupId = u64::MAX;

/// An apply holds the group's applied state locked while its batch commits,
/// so no reader sees a state the disk does not hold. That commit queues behind
/// another group's fsync like any write, so a read of the state
/// (`Group::read_local`, what the node's `Node::sys` and every handler call)
/// waits for the disk too. On an async worker that wait stopped the worker,
/// every group's heartbeats and the node's HTTP with it, for as long as the
/// fsync took: CI's one-worker `a_blob_put_waiting_for_the_disk_leaves_the_async_worker_free`
/// ticked 0 times in 300 ms when a system apply was in flight as the disk was
/// held. Told by order: while one held write still waits, and the apply's
/// commit and the read wait behind it, the ticker must keep ticking.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_state_read_waiting_for_an_apply_behind_the_disk_leaves_the_worker_free() {
    const GROUP: GroupId = 3;
    const WATCH: Duration = Duration::from_millis(300);
    const MIN_TICKS: u64 = 10;
    let net = Arc::new(Net::default());
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(
        1,
        dir.path(),
        &KEY,
        Arc::new(Wire(Arc::clone(&net))),
        Config::default(),
    )
    .unwrap();
    let group = engine.start_group(GROUP, OnDisk::default()).await.unwrap();
    let _prev = net.engines.write().unwrap().insert(1, Arc::clone(&engine));
    group
        .initialize(BTreeMap::from([(1, "node-1".to_owned())]))
        .await
        .unwrap();
    let propose = |g: Arc<Group<OnDisk>>, key: &'static str| async move {
        for _ in 0..200 {
            match g
                .propose(
                    |_m, _applied| Proposal::Append(key.as_bytes().to_vec()),
                    calimero_log::testing::soon(),
                )
                .await
            {
                Ok(p) => return p.index,
                Err(WriteError::NotLeader { .. } | WriteError::Unavailable(_)) => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) => panic!("{e}"),
            }
        }
        panic!("write never succeeded");
    };
    let warm = propose(Arc::clone(&group), "warm").await;
    assert!(group.wait_applied(warm, HOLD).await);

    // An entry commits but does not apply yet.
    testing::hold_apply(dir.path(), GROUP);
    let appended = group.status().last_log.unwrap_or(0);
    let write = tokio::spawn(propose(Arc::clone(&group), "applied-behind-the-disk"));
    let at = Instant::now();
    while group.status().last_log.unwrap_or(0) <= appended {
        assert!(at.elapsed() < HOLD, "the write never appended");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // Its apply waits at the hold, so the commit and its saved index are behind it:
    // the append returns before its own fsync (openraft 0.10), and an entry that had
    // only appended could still commit, and save its commit index, behind the held
    // write below, before the apply took the state's lock.
    let at = Instant::now();
    while !testing::apply_waiting(dir.path(), GROUP) {
        assert!(at.elapsed() < HOLD, "the apply never reached the hold");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    // The disk is held; the apply then takes the state's lock and its commit
    // queues behind the held write.
    testing::slow_synced_writes(dir.path(), NODE_ROWS, HOLD);
    let holder = {
        let engine = Arc::clone(&engine);
        std::thread::spawn(move || engine.put_node_meta("slow-disk-test", &1_u8))
    };
    let at = Instant::now();
    let held = loop {
        if let Some(n) = testing::synced_write_waiting(dir.path(), NODE_ROWS) {
            break n;
        }
        assert!(at.elapsed() < HOLD, "the node row's write never waited");
        std::thread::sleep(Duration::from_millis(1));
    };
    testing::release_apply(dir.path(), GROUP);
    let at = Instant::now();
    while testing::writes_queued(dir.path()) == 0 {
        assert!(
            at.elapsed() < HOLD,
            "the apply's commit never queued behind the held write"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    let ticking = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let ticker = {
        let (ticking, ticks) = (Arc::clone(&ticking), Arc::clone(&ticks));
        tokio::spawn(async move {
            while ticking.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let _n = ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        })
    };
    // On the worker, as a request handler's read is (this test's body runs on
    // the thread that blocks on it, not on a worker).
    let read = {
        let group = Arc::clone(&group);
        tokio::spawn(async move { group.read_local(|m, applied| (m.0, applied)) })
    };
    // This thread sleeps, not the runtime: a worker that blocks would stop the
    // runtime's timers too.
    std::thread::sleep(Duration::from_millis(50));
    let before = ticks.load(std::sync::atomic::Ordering::Relaxed);
    std::thread::sleep(WATCH);
    let during = ticks.load(std::sync::atomic::Ordering::Relaxed) - before;
    let still_held = testing::synced_write_waiting(dir.path(), NODE_ROWS) == Some(held);
    let waited = !read.is_finished();
    eprintln!("the worker ticked {during} times in {WATCH:?} while a state read waited");

    testing::heal_synced_writes(dir.path(), NODE_ROWS);
    holder.join().unwrap().unwrap();
    let index = write.await.unwrap();
    let (applied_count, applied_at) = read.await.unwrap();
    ticking.store(false, std::sync::atomic::Ordering::Relaxed);
    ticker.await.unwrap();

    assert!(still_held, "the held write ended before the test looked");
    assert!(
        waited,
        "the read did not wait for the apply behind the held disk"
    );
    assert!(
        during >= MIN_TICKS,
        "the async worker ticked {during} times in {WATCH:?} while a state read waited for an \
         apply behind the disk (at least {MIN_TICKS}): the read blocked it"
    );
    assert_eq!(
        (applied_count, applied_at),
        (2, index),
        "the read sees the apply it waited for, never the state before its commit"
    );
}

/// A one-node group of an [`OnDisk`] machine on a new engine at `dir`, with
/// one entry applied.
async fn one_node(
    dir: &std::path::Path,
    group: GroupId,
) -> (Arc<Net>, Arc<Engine>, Arc<Group<OnDisk>>) {
    let net = Arc::new(Net::default());
    let engine = Engine::open(
        1,
        dir,
        &KEY,
        Arc::new(Wire(Arc::clone(&net))),
        Config::default(),
    )
    .unwrap();
    let _prev = net.engines.write().unwrap().insert(1, Arc::clone(&engine));
    let g = lone_group(&engine, group).await;
    (net, engine, g)
}

/// A group of `engine`'s node alone, with one entry applied.
async fn lone_group(engine: &Arc<Engine>, group: GroupId) -> Arc<Group<OnDisk>> {
    let g = engine.start_group(group, OnDisk::default()).await.unwrap();
    g.initialize(BTreeMap::from([(1, "node-1".to_owned())]))
        .await
        .unwrap();
    for _ in 0..200 {
        match g
            .propose(
                |_m, _applied| Proposal::Append(b"warm".to_vec()),
                calimero_log::testing::soon(),
            )
            .await
        {
            Ok(p) => {
                assert!(g.wait_applied(p.index, HOLD).await);
                return g;
            }
            Err(WriteError::NotLeader { .. } | WriteError::Unavailable(_)) => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(e) => panic!("{e}"),
        }
    }
    panic!("write never succeeded");
}

/// Hold the disk of the node at `dir`: a synced write of the node's own rows
/// waits, holding the write path, until [`testing::heal_synced_writes`]. The
/// thread that made it, and the number the held write took.
fn hold_disk(
    engine: &Arc<Engine>,
    dir: &std::path::Path,
) -> (std::thread::JoinHandle<eyre::Result<()>>, u64) {
    testing::slow_synced_writes(dir, NODE_ROWS, HOLD);
    let holder = {
        let engine = Arc::clone(engine);
        std::thread::spawn(move || engine.put_node_meta("slow-disk-test", &1_u8))
    };
    let at = Instant::now();
    loop {
        if let Some(n) = testing::synced_write_waiting(dir, NODE_ROWS) {
            return (holder, n);
        }
        assert!(at.elapsed() < HOLD, "the node row's write never waited");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Wait (on this thread) until a write of the node at `dir` queues behind the
/// held one.
fn until_queued(dir: &std::path::Path, what: &str) {
    let at = Instant::now();
    while testing::writes_queued(dir) == 0 {
        assert!(
            at.elapsed() < HOLD,
            "{what} never queued behind the held write"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Removing a group deletes its rows, a write like any other: it queues behind
/// another write's fsync. `Engine::remove_group` deleted them on the async
/// worker that awaited it (the node's reconcile, which stops the groups this
/// node no longer replicates), so that worker, every group's heartbeats and the
/// node's HTTP with it, stopped for as long as the disk took. Told by order:
/// while one held write still waits, and the removal waits behind it, the
/// ticker must keep ticking. The removal then completes, a retry of it is a
/// no-op, and the group starts again with nothing of the old state.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn removing_a_group_behind_the_disk_leaves_the_worker_free() {
    const GROUP: GroupId = 4;
    const WATCH: Duration = Duration::from_millis(300);
    const MIN_TICKS: u64 = 10;
    let dir = tempfile::tempdir().unwrap();
    let (_net, engine, group) = one_node(dir.path(), GROUP).await;
    assert_eq!(group.read_local(|m, _| m.0), 1);

    let (holder, held) = hold_disk(&engine, dir.path());
    let ticking = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let ticker = {
        let (ticking, ticks) = (Arc::clone(&ticking), Arc::clone(&ticks));
        tokio::spawn(async move {
            while ticking.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let _n = ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        })
    };
    // On the worker, as the node's reconcile awaits it.
    let removal = {
        let engine = Arc::clone(&engine);
        tokio::spawn(async move { engine.remove_group(GROUP).await })
    };
    until_queued(dir.path(), "the removal's delete");
    // This thread sleeps, not the runtime: a worker that blocks would stop the
    // runtime's timers too.
    std::thread::sleep(Duration::from_millis(50));
    let before = ticks.load(std::sync::atomic::Ordering::Relaxed);
    std::thread::sleep(WATCH);
    let during = ticks.load(std::sync::atomic::Ordering::Relaxed) - before;
    let still_held = testing::synced_write_waiting(dir.path(), NODE_ROWS) == Some(held);
    let waited = !removal.is_finished();
    eprintln!("the worker ticked {during} times in {WATCH:?} while a group's removal waited");

    testing::heal_synced_writes(dir.path(), NODE_ROWS);
    holder.join().unwrap().unwrap();
    removal.await.unwrap().unwrap();
    ticking.store(false, std::sync::atomic::Ordering::Relaxed);
    ticker.await.unwrap();

    assert!(still_held, "the held write ended before the test looked");
    assert!(waited, "the removal did not wait for the held disk");
    assert!(
        during >= MIN_TICKS,
        "the async worker ticked {during} times in {WATCH:?} while a group's removal waited \
         behind the disk (at least {MIN_TICKS}): the removal blocked it"
    );
    assert!(!engine.hosts(GROUP));
    engine.remove_group(GROUP).await.unwrap();
    drop(group);
    let again = engine.start_group(GROUP, OnDisk::default()).await.unwrap();
    assert_eq!(
        again.read_local(|m, applied| (m.0, applied)),
        (0, 0),
        "the removed group's state is gone"
    );
    assert!(
        again.status().last_log.is_none(),
        "the removed group's log is gone"
    );
}

/// While a group's removal waits for the disk, the group is out of the engine
/// but its rows are not yet deleted: a start of the group then (a peer's RPC
/// reaching the group factory) would open a state the removal is deleting
/// under it. It is refused until the removal has finished.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_being_removed_does_not_start_again_until_its_data_is_gone() {
    const GROUP: GroupId = 5;
    let dir = tempfile::tempdir().unwrap();
    let (_net, engine, group) = one_node(dir.path(), GROUP).await;
    drop(group);

    let (holder, _held) = hold_disk(&engine, dir.path());
    let removal = {
        let engine = Arc::clone(&engine);
        tokio::spawn(async move { engine.remove_group(GROUP).await })
    };
    until_queued(dir.path(), "the removal's delete");
    let during = tokio::time::timeout(HOLD, engine.start_group(GROUP, OnDisk::default())).await;
    let refused = matches!(during, Ok(Err(_)));
    testing::heal_synced_writes(dir.path(), NODE_ROWS);
    holder.join().unwrap().unwrap();
    removal.await.unwrap().unwrap();
    if let Ok(Ok(g)) = during {
        drop(g);
        engine.remove_group(GROUP).await.unwrap();
    }
    assert!(
        refused,
        "the group started again while its removal waited for the disk"
    );

    let again = engine.start_group(GROUP, OnDisk::default()).await.unwrap();
    assert_eq!(again.read_local(|m, applied| (m.0, applied)), (0, 0));
}

/// A node that stops while one append's sync runs and another group's append waits for the next
/// keeps the store open until the disk has answered both, so a power loss takes neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_stays_open_while_an_append_waits_for_its_sync() {
    const SYNCING: GroupId = 6;
    const QUEUED: GroupId = 7;
    let dir = tempfile::tempdir().unwrap();
    let (net, engine, first) = one_node(dir.path(), SYNCING).await;
    let second = lone_group(&engine, QUEUED).await;
    let mut held = Vec::new();
    for group in [first, second] {
        testing::slow_synced_writes(dir.path(), group.id(), HOLD);
        let last = group.status().last_log;
        let writer = Arc::clone(&group);
        let write = tokio::spawn(async move {
            let append = |_m: &OnDisk, _applied| Proposal::Append(b"held".to_vec());
            writer.propose(append, testing::soon()).await
        });
        let at = Instant::now();
        while group.status().last_log <= last
            || testing::synced_write_waiting(dir.path(), SYNCING).is_none()
        {
            assert!(at.elapsed() < HOLD, "the append never waited for its sync");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        held.push((group.id(), last, write));
    }
    assert_eq!(testing::synced_write_waiting(dir.path(), QUEUED), None);

    let store = engine.store_watch();
    net.engines.write().unwrap().clear();
    engine.shutdown().await;
    drop(engine);
    let mut appended = Vec::new();
    for (group, last, write) in held {
        let _stopped = write.await.unwrap().unwrap_err();
        appended.push((group, last));
    }
    testing::heal_synced_writes(dir.path(), SYNCING);
    let at = Instant::now();
    while testing::synced_write_waiting(dir.path(), QUEUED).is_none() {
        assert!(at.elapsed() < HOLD, "the append behind it got no sync");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(store.is_open(), "the store closed under a waiting append");

    testing::heal_synced_writes(dir.path(), QUEUED);
    let at = Instant::now();
    while store.is_open() {
        assert!(at.elapsed() < HOLD, "the store never closed");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    testing::lose_unsynced_log(dir.path()).unwrap();
    let engine = Engine::open(1, dir.path(), &KEY, Arc::new(Wire(net)), Config::default()).unwrap();
    for (id, last) in appended {
        let group = engine.start_group(id, OnDisk::default()).await.unwrap();
        let at = Instant::now();
        while group.status().last_log <= last {
            assert!(at.elapsed() < HOLD, "group {id}'s entry is gone");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// A follower whose disk takes [`SYNC_DELAY`] a sync keeps up in all its groups at once:
/// their appends share its syncs, where a sync each took them in turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_on_a_slow_disk_catches_up_in_every_group_at_once() {
    const GROUPS: u32 = 8;
    let net = Arc::new(Net::default());
    let mut dirs = Vec::new();
    let mut groups = vec![Groups::new(); GROUPS as usize];
    for id in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let wire = Arc::new(Wire(Arc::clone(&net)));
        let engine = Engine::open(id, dir.path(), &KEY, wire, Config::default()).unwrap();
        for (g, nodes) in (1..).zip(&mut groups) {
            let group = engine.start_group(g, Kv::default()).await.unwrap();
            let _new = nodes.insert(id, group);
        }
        let _prev = net.engines.write().unwrap().insert(id, engine);
        dirs.push(dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
    for group in &groups {
        group[&1].initialize(voters.clone()).await.unwrap();
        let warm = put(group, "warm").await;
        assert_ne!(leader(group).await, 3, "the slow node only follows");
        assert!(group[&3].wait_applied(warm, HOLD).await);
    }

    for (g, _) in (1..).zip(&groups) {
        testing::slow_synced_writes(dirs[2].path(), g, SYNC_DELAY);
    }
    // Every group written at once, so the follower has appends of all of them to sync together.
    let from = Instant::now();
    let last = futures_util::future::join_all(groups.iter().map(|group| async move {
        let mut index = 0;
        for n in 0..20 {
            index = put(group, &format!("k{n}")).await;
        }
        index
    }))
    .await;
    // Timed from the last write: how long the writes take is the healthy disks' speed.
    let written = Instant::now();
    // What a leader counts as synced on the follower; it applies an entry before that.
    for (group, last) in groups.iter().zip(last) {
        let lead = &group[&leader(group).await];
        let synced = || {
            let by_node = lead.metrics().replication?;
            by_node.get(&3)?.as_ref().map(|id| id.index)
        };
        while synced() < Some(last) {
            assert!(
                written.elapsed() < SYNC_DELAY * GROUPS * 8,
                "{:?}",
                synced()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    let took = written.elapsed();
    eprintln!(
        "caught up {took:?} after the writes, which took {:?}",
        written - from
    );
    assert!(
        took < SYNC_DELAY * GROUPS / 2,
        "{took:?}: a sync for each group's append"
    );
}

/// An append returns once its entries are written and readable, before they are synced:
/// a leader replicates them while its own fsync runs. The node counts them as its own (a
/// follower's answer, the leader's share of the commit) only once they are synced. With
/// both followers' syncs held, the entry reaches every log and still does not commit (the
/// leader's own sync is one of three); once their disks answer, it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_append_is_acknowledged_only_once_synced() {
    let net = Arc::new(Net::default());
    let config = Config {
        heartbeat_ms: 50,
        election_min_ms: 2_000,
        election_max_ms: 4_000,
        snapshot_every: 1000,
        snapshot_scale_bytes: None,
        log_budget: Default::default(),
        memory: Default::default(),
        ordered_tags: &[],
    };
    let mut dirs = Vec::new();
    let mut groups = Groups::new();
    for id in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(
            id,
            dir.path(),
            &KEY,
            Arc::new(Wire(Arc::clone(&net))),
            config.clone(),
        )
        .unwrap();
        let _g = groups.insert(id, engine.start_group(SLOW, Kv::default()).await.unwrap());
        let _prev = net.engines.write().unwrap().insert(id, engine);
        dirs.push(dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
    groups[&1].initialize(voters).await.unwrap();
    let warm = put(&groups, "warm").await;
    let lead = leader(&groups).await;
    for g in groups.values() {
        assert!(g.wait_applied(warm, HOLD).await);
    }

    let followers: Vec<_> = (1..=3_u64)
        .filter(|id| *id != lead)
        .map(|id| dirs[usize::try_from(id).unwrap() - 1].path().to_owned())
        .collect();
    for dir in &followers {
        testing::slow_synced_writes(dir, SLOW, HOLD);
    }
    let write = {
        let groups = groups.clone();
        tokio::spawn(async move {
            groups[&lead]
                .propose(
                    |_m, _applied| Proposal::Append(b"held=v".to_vec()),
                    calimero_log::testing::soon(),
                )
                .await
                .map(|p| p.index)
        })
    };
    let index = warm + 1;
    let at = Instant::now();
    while groups
        .values()
        .any(|g| g.status().last_log.unwrap_or(0) < index)
    {
        assert!(at.elapsed() < HOLD, "the entry never reached every log");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Every node holds it, only the leader has synced it: no majority counts it yet.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let committed = groups[&lead]
        .metrics()
        .cluster_committed
        .map_or(0, |l| l.index);
    assert!(
        committed < index,
        "committed through {committed} with entry {index} synced on the leader alone"
    );
    assert!(
        !write.is_finished(),
        "the write answered before a majority had it on disk"
    );

    for dir in &followers {
        testing::heal_synced_writes(dir, SLOW);
    }
    let written = tokio::time::timeout(HOLD, write).await.unwrap().unwrap();
    assert_eq!(written.unwrap(), index);
}

/// A strong read on a leader whose applies stall answers `Unavailable` within the longest
/// election timeout, never waits for the stalled apply: openraft 0.10's `ensure_linearizable`
/// waits for this node to apply the read index with no time limit, so a node's access check
/// (a session group's fresh read) held a request forever while that group's apply was
/// stuck (the node's
/// `refresh::sign_out_everywhere_is_not_answered_while_a_session_group_has_not_taken_it`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_strong_read_on_a_leader_whose_applies_stall_answers_unavailable_in_time() {
    const GROUP: GroupId = 4;
    let net = Arc::new(Net::default());
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(
        1,
        dir.path(),
        &KEY,
        Arc::new(Wire(Arc::clone(&net))),
        Config::default(),
    )
    .unwrap();
    let group = engine.start_group(GROUP, OnDisk::default()).await.unwrap();
    let _prev = net.engines.write().unwrap().insert(1, Arc::clone(&engine));
    group
        .initialize(BTreeMap::from([(1, "node-1".to_owned())]))
        .await
        .unwrap();
    let propose = |g: Arc<Group<OnDisk>>, key: &'static str| async move {
        for _ in 0..200 {
            match g
                .propose(
                    |_m, _applied| Proposal::Append(key.as_bytes().to_vec()),
                    calimero_log::testing::soon(),
                )
                .await
            {
                Ok(p) => return p.index,
                Err(WriteError::NotLeader { .. } | WriteError::Unavailable(_)) => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) => panic!("{e}"),
            }
        }
        panic!("write never succeeded");
    };
    let warm = propose(Arc::clone(&group), "warm").await;
    assert!(group.wait_applied(warm, HOLD).await);

    // An entry commits; its apply waits at the hold.
    testing::hold_apply(dir.path(), GROUP);
    let write = tokio::spawn(propose(Arc::clone(&group), "stalled"));
    let at = Instant::now();
    while !testing::apply_waiting(dir.path(), GROUP) {
        assert!(at.elapsed() < HOLD, "the apply never reached the hold");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let bound = Duration::from_millis(Config::default().election_max_ms) + Duration::from_secs(1);
    let at = Instant::now();
    let read = tokio::time::timeout(bound * 3, group.read_strong(|_m, applied| applied)).await;
    let took = at.elapsed();
    testing::release_apply(dir.path(), GROUP);
    let _index = write.await.unwrap();

    let read = read.unwrap_or_else(|_| panic!("the strong read still waited after {took:?}"));
    assert!(
        matches!(read, Err(WriteError::Unavailable(_))),
        "a read the stalled apply has not reached answered {read:?}"
    );
    assert!(took < bound, "answered after {took:?}, past {bound:?}");
}

/// A core that starts again finds the entries whose sync failed, or still runs, in the log. It
/// answers for them only once they are synced, so the leader commits nothing meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_core_answers_for_no_entry_that_is_not_synced() {
    for fails in [false, true] {
        let net = Arc::new(Net::default());
        let config = Config {
            heartbeat_ms: 50,
            election_min_ms: 2_000,
            election_max_ms: 4_000,
            ..Config::default()
        };
        let mut dirs = BTreeMap::new();
        let mut groups = Groups::new();
        for id in 1..=3 {
            let dir = tempfile::tempdir().unwrap();
            let wire = Arc::new(Wire(Arc::clone(&net)));
            let engine = Engine::open(id, dir.path(), &KEY, wire, config.clone()).unwrap();
            let _g = groups.insert(id, engine.start_group(SLOW, Kv::default()).await.unwrap());
            let _prev = net.engines.write().unwrap().insert(id, engine);
            let _prev = dirs.insert(id, dir);
        }
        let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
        groups[&1].initialize(voters).await.unwrap();
        let warm = put(&groups, "warm").await;
        for g in groups.values() {
            assert!(g.wait_applied(warm, HOLD).await);
        }
        let lead = leader(&groups).await;
        let mut followers = (1..=3).filter(|id| *id != lead);
        let (x, cut) = (followers.next().unwrap(), followers.next().unwrap());
        let dir = dirs[&x].path();
        let term = groups[&lead].status().term;
        assert_eq!(groups[&x].status().restarts, 0);

        Net::set(&net.paused, (cut, SLOW), true);
        if fails {
            testing::fail_syncs(dir);
        } else {
            testing::slow_synced_writes(dir, SLOW, HOLD);
        }
        let write = {
            let g = Arc::clone(&groups[&lead]);
            let append = |_m: &Kv, _applied| Proposal::Append(b"unsynced=v".to_vec());
            tokio::spawn(async move { g.propose(append, testing::soon()).await })
        };
        let at = Instant::now();
        while groups[&x].status().last_log <= Some(warm) {
            assert!(at.elapsed() < HOLD, "the entry never reached node {x}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        if !fails {
            // A failed sync stops the core by itself.
            let _stopped = groups[&x].raft().shutdown().await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        let restarts = groups[&x].status().restarts;
        assert!(restarts > 0, "node {x}'s core was not started again");
        let now = groups[&lead].status();
        assert!(now.is_leader && now.term == term, "{now:?}");
        let committed = groups[&lead].metrics().cluster_committed;
        assert_eq!(
            committed.map(|id| id.index),
            Some(warm),
            "node {x} answered for an entry it has not synced (its sync fails: {fails})"
        );

        testing::heal_syncs(dir);
        testing::heal_synced_writes(dir, SLOW);
        let written = tokio::time::timeout(HOLD * 4, write).await;
        let _index = written.expect("never committed").unwrap().unwrap();
    }
}

/// How often a machine applied an entry or read its state back.
type Used = Arc<AtomicU64>;

/// [`Kv`], counting in [`Used`].
struct Counted(Kv, Used);

impl Machine for Counted {
    const IN_MEMORY: bool = true;

    fn apply(&mut self, index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
        let _n = self.1.fetch_add(1, Ordering::Relaxed);
        self.0.apply(index, command, state)
    }

    fn snapshot(&self) -> eyre::Result<Vec<u8>> {
        self.0.snapshot()
    }

    fn restore(&mut self, data: &[u8]) -> eyre::Result<()> {
        let _n = self.1.fetch_add(1, Ordering::Relaxed);
        self.0.restore(data)
    }
}

/// A group removed while its stopped core is about to start again, and started anew, runs once: the
/// removed one opens no core on the log and reads and writes nothing of the new one's state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_removed_while_its_core_restarts_leaves_the_log_to_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let wire = Arc::new(Wire(Arc::default()));
    let engine = Engine::open(1, dir.path(), &KEY, wire, Config::default()).unwrap();
    let start = || async {
        let used = Used::default();
        let machine = Counted(Kv::default(), Arc::clone(&used));
        let g = engine.start_group(SLOW, machine).await.unwrap();
        let voters = BTreeMap::from([(1, "node-1".to_owned())]);
        g.initialize(voters).await.unwrap();
        (g, used)
    };
    let write = |g: Arc<Group<Counted>>| async move {
        let at = Instant::now();
        while !g.status().is_leader {
            assert!(
                at.elapsed() < HOLD,
                "the group's only node does not lead it"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let append = |_m: &Counted, _applied| Proposal::Append(b"k=v".to_vec());
        g.propose(append, testing::soon()).await.unwrap().index
    };
    let (old, used) = start().await;
    let _index = write(Arc::clone(&old)).await;

    testing::slow_synced_writes(dir.path(), SLOW, HOLD * 4);
    let _stopped = old.raft().shutdown().await;
    let at = Instant::now();
    while testing::synced_write_waiting(dir.path(), SLOW).is_none() {
        assert!(at.elapsed() < HOLD, "the restart never synced the log");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    engine.remove_group(SLOW).await.unwrap();
    let before = used.load(Ordering::Relaxed);
    // The held sync keeps its delay; the new group's have none.
    testing::slow_synced_writes(dir.path(), SLOW, Duration::ZERO);
    let (new, _used) = start().await;
    let mut last = 0;
    for _ in 0..5 {
        last = write(Arc::clone(&new)).await;
    }
    assert!(new.wait_applied(last, HOLD).await);
    let term = new.status().term;

    assert!(
        Arc::strong_count(&old) > 1,
        "the restart ended before its sync"
    );
    testing::heal_synced_writes(dir.path(), SLOW);
    let at = Instant::now();
    while Arc::strong_count(&old) > 1 {
        assert!(
            at.elapsed() < HOLD,
            "the removed group's restart never ended"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(old.stopped().is_some());
    assert!(
        !old.restart_for_test().await,
        "a removed group says its core runs"
    );
    let after = used.load(Ordering::Relaxed);
    assert_eq!(after, before, "the removed group used the new one's state");
    let next = write(Arc::clone(&new)).await;
    assert!(new.wait_applied(next, HOLD).await);
    let status = new.status();
    assert!(
        status.is_leader && status.term == term && next == last + 1,
        "{status:?}"
    );
}
