//! Quiet groups ([`calimero_log::quiet`]): an idle group stops heartbeating once its
//! followers are caught up, keeps its leader and term while silent, wakes on a write, and its
//! followers elect a new leader when the old one's node goes silent.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use calimero_log::{
    BoxFuture, Config, Engine, Group, GroupId, Machine, NodeId, RpcRequest, RpcResponse, StateTx,
    Transport,
};
use tokio::sync::oneshot;

/// Counts the entries it applied.
#[derive(Default)]
struct Counter(u64);

impl Machine for Counter {
    const IN_MEMORY: bool = true;

    fn apply(&mut self, _index: u64, _command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        self.0 += 1;
        Vec::new()
    }

    fn snapshot(&self) -> eyre::Result<Vec<u8>> {
        Ok(self.0.to_le_bytes().to_vec())
    }

    fn restore(&mut self, data: &[u8]) -> eyre::Result<()> {
        self.0 = data.try_into().map(u64::from_le_bytes).unwrap_or_default();
        Ok(())
    }
}

#[derive(Default)]
struct Net {
    engines: RwLock<HashMap<NodeId, Arc<Engine>>>,
    /// Nodes cut off: nothing reaches them, nothing they send arrives.
    down: Mutex<BTreeSet<NodeId>>,
    /// Heartbeats (empty appends) delivered, alone or in a batch.
    heartbeats: AtomicU64,
    /// Alive notices delivered.
    alive: AtomicU64,
    /// How many alive notices from now on lose their answer.
    lose_alive: AtomicU64,
    /// How long an alive notice's answer takes.
    late_alive_ms: AtomicU64,
    /// Told when this group's next heartbeat leaves.
    first_heartbeat: Mutex<Option<(GroupId, oneshot::Sender<()>)>>,
    /// The next heartbeat of each of these groups to each of these nodes is lost on the way.
    lose_heartbeats: Mutex<Vec<(GroupId, NodeId)>>,
}

impl Net {
    fn loses_heartbeat(&self, group: GroupId, target: NodeId, request: &RpcRequest) -> bool {
        let empty = matches!(request, RpcRequest::Append(r) if r.entries.is_empty());
        let mut lose = self.lose_heartbeats.lock().unwrap();
        let at = lose.iter().position(|l| empty && *l == (group, target));
        at.map(|at| lose.remove(at)).is_some()
    }

    fn loses_alive(&self) -> bool {
        let one_less = |n: u64| n.checked_sub(1);
        self.lose_alive
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, one_less)
            .is_ok()
    }
}

/// One node's end of the in-memory network.
struct Wire {
    net: Arc<Net>,
    from: NodeId,
}

impl Wire {
    fn engine(&self, target: NodeId) -> Result<Arc<Engine>, String> {
        let down = self.net.down.lock().unwrap();
        if down.contains(&target) || down.contains(&self.from) {
            return Err("unreachable".to_owned());
        }
        drop(down);
        self.net
            .engines
            .read()
            .unwrap()
            .get(&target)
            .cloned()
            .ok_or_else(|| "no such node".to_owned())
    }

    fn count(&self, group: GroupId, request: &RpcRequest) {
        match request {
            RpcRequest::Append(r) if r.entries.is_empty() => {
                let mut first = self.net.first_heartbeat.lock().unwrap();
                if let Some((_, left)) = first.take_if(|(g, _)| *g == group) {
                    let _gone = left.send(());
                }
                let _n = self.net.heartbeats.fetch_add(1, Ordering::Relaxed);
            }
            RpcRequest::Alive(_) => {
                let _n = self.net.alive.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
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
        let engine = self.engine(target);
        if engine.is_ok() {
            self.count(group, &request);
        }
        let alive = matches!(request, RpcRequest::Alive(_));
        let lost = alive && self.net.loses_alive();
        let late = self.net.late_alive_ms.load(Ordering::Relaxed);
        Box::pin(async move {
            let answer = engine?.handle_rpc(group, request).await;
            if alive {
                tokio::time::sleep(Duration::from_millis(late)).await;
            }
            if lost {
                return Err("the answer is lost".to_owned());
            }
            Ok(answer)
        })
    }

    fn send_batch(
        &self,
        target: NodeId,
        _addr: String,
        items: Vec<(GroupId, RpcRequest)>,
    ) -> BoxFuture<Result<Vec<Result<RpcResponse, String>>, String>> {
        let engine = self.engine(target);
        if engine.is_ok() {
            for (g, r) in &items {
                self.count(*g, r);
            }
        }
        if items
            .iter()
            .any(|(g, r)| self.net.loses_heartbeat(*g, target, r))
        {
            return Box::pin(std::future::pending());
        }
        Box::pin(async move {
            let answers = engine?.handle_rpc_batch(items).await;
            Ok(answers.into_iter().map(Ok).collect())
        })
    }
}

const GROUPS: u64 = 12;
const HEARTBEAT_MS: u64 = 50;
const ELECTION_MAX_MS: u64 = 600;

struct Cluster {
    net: Arc<Net>,
    config: Config,
    dirs: BTreeMap<NodeId, tempfile::TempDir>,
    engines: BTreeMap<NodeId, Arc<Engine>>,
    replicas: HashMap<(NodeId, GroupId), Arc<Group<Counter>>>,
}

/// Three nodes hosting `GROUPS` groups, a third led by each node, quieting on.
async fn cluster() -> Cluster {
    cluster_losing(0).await
}

/// [`cluster`], whose first `alive` alive notices lose their answer.
async fn cluster_losing(alive: u64) -> Cluster {
    let config = Config {
        heartbeat_ms: HEARTBEAT_MS,
        election_min_ms: 300,
        election_max_ms: ELECTION_MAX_MS,
        snapshot_every: 1_000,
        snapshot_scale_bytes: None,
        log_budget: Default::default(),
        memory: Default::default(),
        ordered_tags: &[],
    };
    let net = Arc::new(Net {
        lose_alive: AtomicU64::new(alive),
        ..Net::default()
    });
    let (mut dirs, mut engines, mut replicas) = (BTreeMap::new(), BTreeMap::new(), HashMap::new());
    for id in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let wire = Wire {
            net: Arc::clone(&net),
            from: id,
        };
        let engine =
            Engine::open(id, dir.path(), &[7; 32], Arc::new(wire), config.clone()).unwrap();
        engine.set_quiet(true);
        let _prev = net.engines.write().unwrap().insert(id, Arc::clone(&engine));
        for g in 1..=GROUPS {
            let group = engine.start_group(g, Counter::default()).await.unwrap();
            let _prev = replicas.insert((id, g), group);
        }
        let _prev = engines.insert(id, engine);
        let _prev = dirs.insert(id, dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
    for g in 1..=GROUPS {
        let first = 1 + g % 3;
        replicas[&(first, g)]
            .initialize(voters.clone())
            .await
            .unwrap();
    }
    let c = Cluster {
        net,
        config,
        dirs,
        engines,
        replicas,
    };
    c.until("every group elects a leader", |c| {
        c.leaders(&[1, 2, 3]).len() == GROUPS as usize
    })
    .await;
    c
}

impl Cluster {
    /// Each group's leader and term among `nodes`, where one of them leads it and every one
    /// of them is in its term.
    fn leaders(&self, nodes: &[NodeId]) -> BTreeMap<GroupId, (NodeId, u64)> {
        (1..=GROUPS)
            .filter_map(|g| {
                let s: Vec<_> = nodes
                    .iter()
                    .map(|n| self.replicas[&(*n, g)].status())
                    .collect();
                let leader = s.iter().find(|s| s.is_leader)?;
                let id = leader.leader?;
                s.iter()
                    .all(|r| r.term == leader.term && r.leader == Some(id))
                    .then_some((g, (id, leader.term)))
            })
            .collect()
    }

    /// Whether every group is quiet on every node.
    fn all_quiet(&self) -> bool {
        (1..=GROUPS).all(|g| self.engines.values().all(|e| e.is_quiet(g)))
    }

    /// Every group goes quiet, and within a few ticks none heartbeats any more.
    async fn stays_quiet(&self, nodes: &[NodeId]) {
        let mut last = u64::MAX;
        for _ in 0..20 {
            self.until("every group goes quiet", Self::all_quiet).await;
            let (sent, leaders) = (self.heartbeats(), self.leaders(nodes));
            if sent == last {
                return;
            }
            last = sent;
            tokio::time::sleep(Duration::from_millis(ELECTION_MAX_MS)).await;
            assert_eq!(self.leaders(nodes), leaders, "a leader or term changed");
        }
        panic!("the groups never stay quiet");
    }

    async fn until(&self, what: &str, f: impl Fn(&Self) -> bool) {
        for _ in 0..400 {
            if f(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{what}: not within 10 s");
    }

    /// Turn quieting on or off on `nodes`. A follower it is off on keeps a group that woke awake.
    fn quieting(&self, nodes: &[NodeId], on: bool) {
        for id in nodes {
            self.engines[id].set_quiet(on);
        }
    }

    /// Wake group `g` with a write every replica holds, and keep it awake until
    /// [`Self::quieting`] is on again.
    async fn keep_awake(&self, g: GroupId, leader: NodeId) {
        self.quieting(&[1, 2, 3], false);
        let soon = calimero_log::testing::soon();
        let write = self.replicas[&(leader, g)].write(b"x".to_vec(), soon);
        let (index, _) = write.await.unwrap();
        self.until("every replica holds the write and is awake", |c| {
            let holds = |n| c.replicas[&(n, g)].status().applied >= index;
            (1..=3).all(|n| holds(n) && !c.engines[&n].is_quiet(g))
        })
        .await;
    }

    /// Stop node `id` and start it again on its data, quieting on.
    async fn restart(&mut self, id: NodeId) {
        let old = self.engines.remove(&id).unwrap();
        drop(self.net.engines.write().unwrap().remove(&id));
        for g in 1..=GROUPS {
            drop(self.replicas.remove(&(id, g)));
        }
        old.shutdown().await;
        drop(old);
        // Tasks of the stopped engine may hold the store a moment longer; reopen it once its
        // RocksDB lock is free.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match calimero_log::store::Db::open(self.dirs[&id].path(), &[7; 32]) {
                Ok(db) => {
                    drop(db);
                    break;
                }
                Err(_) if std::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => panic!("node {id}'s store is still held: {e}"),
            }
        }
        let wire = Wire {
            net: Arc::clone(&self.net),
            from: id,
        };
        let engine = Engine::open(
            id,
            self.dirs[&id].path(),
            &[7; 32],
            Arc::new(wire),
            self.config.clone(),
        )
        .unwrap();
        engine.set_quiet(true);
        let _prev = self
            .net
            .engines
            .write()
            .unwrap()
            .insert(id, Arc::clone(&engine));
        for g in 1..=GROUPS {
            let group = engine.start_group(g, Counter::default()).await.unwrap();
            let _prev = self.replicas.insert((id, g), group);
        }
        let _prev = self.engines.insert(id, engine);
    }

    fn heartbeats(&self) -> u64 {
        self.net.heartbeats.load(Ordering::Relaxed)
    }

    async fn shutdown(self) {
        for e in self.engines.values() {
            e.shutdown().await;
        }
    }
}

/// Idle groups go quiet, then send no heartbeat while every leader and term holds over
/// several election timeouts (each node sends one alive notice a tick instead). A write to
/// one wakes it: it commits on every replica, with the same leader and term, and the group
/// goes quiet again once idle.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_groups_go_quiet_keep_their_leaders_and_wake_on_a_write() {
    let c = cluster().await;
    let before = c.leaders(&[1, 2, 3]);
    c.until("every group goes quiet", Cluster::all_quiet).await;
    // A tick that was already sending when the last group went quiet ends first.
    tokio::time::sleep(Duration::from_millis(2 * HEARTBEAT_MS)).await;

    let (h0, a0) = (c.heartbeats(), c.net.alive.load(Ordering::Relaxed));
    tokio::time::sleep(Duration::from_millis(3 * ELECTION_MAX_MS)).await;
    let (h1, a1) = (c.heartbeats(), c.net.alive.load(Ordering::Relaxed));
    assert_eq!(h1 - h0, 0, "a quiet group sent heartbeats");
    assert!(a1 > a0, "no alive notice was sent");
    assert_eq!(
        c.leaders(&[1, 2, 3]),
        before,
        "a quiet group changed leader or term"
    );

    let g = 1;
    let (leader, term) = before[&g];
    let followers = [leader % 3 + 1, (leader + 1) % 3 + 1];
    c.quieting(&followers, false);
    let _written = c.replicas[&(leader, g)]
        .write(b"x".to_vec(), calimero_log::testing::soon())
        .await
        .unwrap();
    c.until("the write applies on every replica", |c| {
        (1..=3).all(|n| c.replicas[&(n, g)].read_local(|m, _| m.0) >= 1)
    })
    .await;
    // Its followers woke on the append; its leader on its next tick, seeing its log grew.
    c.until("the written group wakes on every node", |c| {
        c.engines.values().all(|e| !e.is_quiet(g))
    })
    .await;
    assert_eq!(c.leaders(&[1, 2, 3])[&g], (leader, term));
    c.quieting(&followers, true);
    c.until("the group goes quiet again", Cluster::all_quiet)
        .await;
    assert_eq!(c.leaders(&[1, 2, 3]), before);
    c.shutdown().await;
}

/// The node that leads quiet groups goes silent: the other two hear no alive notice for an
/// election timeout, wake the groups it quieted, and elect new leaders among themselves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_leaders_quiet_groups_elect_new_leaders() {
    let c = cluster().await;
    let before = c.leaders(&[1, 2, 3]);
    c.until("every group goes quiet", Cluster::all_quiet).await;
    let led_by_1: Vec<GroupId> = before
        .iter()
        .filter(|(_, (l, _))| *l == 1)
        .map(|(g, _)| *g)
        .collect();
    assert!(!led_by_1.is_empty());

    let _cut = c.net.down.lock().unwrap().insert(1);
    c.until(
        "the groups node 1 led elect leaders among nodes 2 and 3",
        |c| {
            let now = c.leaders(&[2, 3]);
            led_by_1
                .iter()
                .all(|g| now.get(g).is_some_and(|(l, t)| *l != 1 && *t > before[g].1))
        },
    )
    .await;
    // The others kept theirs.
    let now = c.leaders(&[2, 3]);
    for (g, (l, t)) in &before {
        if *l != 1 {
            assert_eq!(now[g], (*l, *t), "group {g} changed leader");
        }
    }
    let g = led_by_1[0];
    let (leader, _) = now[&g];
    let _written = c.replicas[&(leader, g)]
        .write(b"y".to_vec(), calimero_log::testing::soon())
        .await
        .unwrap();
    c.shutdown().await;
}

/// A follower restarts while every group is quiet: its cores start with elections on and no
/// heartbeat to reset them. The leaders see from its alive answer that it started again and
/// wake the groups they share with it, so their heartbeats reach it before its election timer
/// fires: no group changes leader or term, and they all go quiet again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_follower_does_not_start_elections_in_quiet_groups() {
    let mut c = cluster().await;
    c.until("every group goes quiet", Cluster::all_quiet).await;
    let before = c.leaders(&[1, 2, 3]);
    let followed_by_3: Vec<GroupId> = before
        .iter()
        .filter(|(_, (l, _))| *l != 3)
        .map(|(g, _)| *g)
        .collect();
    c.restart(3).await;
    tokio::time::sleep(Duration::from_millis(3 * ELECTION_MAX_MS)).await;
    let now = c.leaders(&[1, 2, 3]);
    for g in &followed_by_3 {
        assert_eq!(
            now.get(g),
            before.get(g),
            "group {g} changed leader or term"
        );
    }
    c.until("every group goes quiet again", Cluster::all_quiet)
        .await;
    c.shutdown().await;
}

/// A leader asks its followers when they started before it asks them to go quiet, so a restart
/// of a quiet group's follower shows: while the answers are lost every group keeps heartbeating,
/// and once they arrive all go quiet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_goes_quiet_once_its_followers_starts_are_known() {
    let c = cluster_losing(u64::MAX).await;
    // Three leaders with two followers each: more than once per pair.
    c.until("the leaders ask", |c| {
        c.net.alive.load(Ordering::Relaxed) >= 12
    })
    .await;
    for (id, e) in &c.engines {
        assert_eq!(e.quiet_counts(), (0, 0), "quiet groups on node {id}");
    }
    c.net.lose_alive.store(0, Ordering::Relaxed);
    c.until("every group goes quiet", Cluster::all_quiet).await;
    c.shutdown().await;
}

/// The engine leading quiet groups shuts down while its process lives on (its ticker task
/// outlives it): it must stop speaking for groups it no longer runs, so their followers stop
/// hearing its alive notices and elect new leaders among themselves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shut_down_leaders_quiet_groups_elect_new_leaders() {
    let c = cluster().await;
    let before = c.leaders(&[1, 2, 3]);
    c.until("every group goes quiet", Cluster::all_quiet).await;
    let led_by_1: Vec<GroupId> = before
        .iter()
        .filter(|(_, (l, _))| *l == 1)
        .map(|(g, _)| *g)
        .collect();
    c.engines[&1].shutdown().await;
    c.until(
        "the groups node 1 led elect leaders among nodes 2 and 3",
        |c| {
            let now = c.leaders(&[2, 3]);
            led_by_1
                .iter()
                .all(|g| now.get(g).is_some_and(|(l, t)| *l != 1 && *t > before[g].1))
        },
    )
    .await;
    c.shutdown().await;
}

/// The first alive answers are lost, then a leader's node goes silent and new leaders take its
/// groups: each time the groups go quiet, and stay quiet once every pair of nodes has met.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn groups_stay_quiet_after_lost_alive_answers_and_after_a_leader_change() {
    let mut c = cluster_losing(12).await;
    c.stays_quiet(&[1, 2, 3]).await;
    assert_eq!(c.net.lose_alive.load(Ordering::Relaxed), 0);

    let before = c.leaders(&[1, 2, 3]);
    let _cut = c.net.down.lock().unwrap().insert(1);
    c.until("nodes 2 and 3 lead every group", |c| {
        let now = c.leaders(&[2, 3]);
        now.len() == GROUPS as usize && now.values().all(|(l, _)| *l != 1)
    })
    .await;
    assert!(before.values().any(|(l, _)| *l == 1));
    let _back = c.net.down.lock().unwrap().remove(&1);
    c.restart(1).await;
    c.stays_quiet(&[1, 2, 3]).await;
    c.shutdown().await;
}

/// Alive answers take several ticks: a peer's start is known before the groups go quiet, so the
/// first answer wakes none of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_alive_answer_wakes_no_quiet_group() {
    let c = cluster().await;
    c.net
        .late_alive_ms
        .store(6 * HEARTBEAT_MS, Ordering::Relaxed);
    c.until("every group goes quiet", Cluster::all_quiet).await;
    tokio::time::sleep(Duration::from_millis(2 * HEARTBEAT_MS)).await;
    let sent = c.heartbeats();
    tokio::time::sleep(Duration::from_millis(ELECTION_MAX_MS)).await;
    assert_eq!(c.heartbeats(), sent, "a quiet group sent heartbeats");
    c.shutdown().await;
}

/// How long the first empty append of quiet group `g`, its leader's confirmation, waits once
/// `ask` runs. On a paused clock, which moves only when every task waits for a timer: a loaded
/// machine adds nothing, and a wait for the tick's batch shows as its 5 ms.
async fn confirm_leaves_after(c: &Cluster, g: GroupId, ask: impl Future) -> Duration {
    let (left, leaves) = oneshot::channel();
    *c.net.first_heartbeat.lock().unwrap() = Some((g, left));
    tokio::time::pause();
    let from = tokio::time::Instant::now();
    let waited = async {
        leaves.await.unwrap();
        let waited = from.elapsed();
        tokio::time::resume();
        waited
    };
    tokio::join!(ask, waited).1
}

/// The first strong read of a quiet group, and the first write to one, ask a follower whether
/// their node still leads: neither question waits for the tick's heartbeat batch.
#[tokio::test]
async fn a_quiet_groups_first_read_and_write_wait_for_no_batch() {
    let c = cluster().await;
    c.stays_quiet(&[1, 2, 3]).await;
    for (g, (leader, _)) in c.leaders(&[1, 2, 3]) {
        let group = &c.replicas[&(leader, g)];
        let waited = if g % 2 == 0 {
            let read = group.read_strong(|_, applied| applied);
            confirm_leaves_after(&c, g, async { read.await.unwrap() }).await
        } else {
            let write = group.write(b"+1".to_vec(), calimero_log::testing::soon());
            confirm_leaves_after(&c, g, async { write.await.unwrap() }).await
        };
        assert_eq!(waited, Duration::ZERO, "group {g}");
    }
    c.shutdown().await;
}

/// Take `out` off group `g`'s voters and bring them back as `leader` does in a move, each asked
/// to wait for the leader before. The group is awake: a copy taken off a quiet one waits for none.
async fn off_and_back(c: &Cluster, g: GroupId, leader: NodeId, out: &[NodeId], within: Duration) {
    let by = calimero_log::testing::soon;
    c.keep_awake(g, leader).await;
    let lead = &c.replicas[&(leader, g)];
    let all: BTreeSet<NodeId> = (1..=3).collect();
    let rest = all.iter().copied().filter(|id| !out.contains(id)).collect();
    lead.change_voters(rest, by()).await.unwrap();
    for id in out {
        let copy = &c.replicas[&(*id, g)];
        assert_eq!(copy.status().term, lead.status().term);
        assert!(copy.wait_for_leader(within).await.unwrap());
        let addr = format!("node-{id}");
        lead.add_learner(*id, addr, by()).await.unwrap();
    }
    lead.change_voters(all, by()).await.unwrap();
    c.quieting(&[1, 2, 3], true);
}

/// How long after `leader` is cut off another node leads group `g`.
async fn led_again_after(c: &Cluster, g: GroupId, leader: NodeId) -> Duration {
    let _new = c.net.down.lock().unwrap().insert(leader);
    let cut = std::time::Instant::now();
    let led = |id: &NodeId| *id != leader && c.replicas[&(*id, g)].status().is_leader;
    while !(1..=3).any(|id| led(&id)) {
        assert!(cut.elapsed() < Duration::from_secs(20), "nobody leads");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cut.elapsed()
}

/// A copy the leader it knew brings back keeps that leader, also when the time it was to wait is
/// over and the group is quiet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_back_under_the_leader_it_knew_keeps_it_in_a_quiet_group() {
    let c = cluster().await;
    let (lid, term) = c.leaders(&[1, 2, 3])[&1];
    let id = (1..=3).find(|id| *id != lid).unwrap();
    let within = Duration::from_secs(4);
    let began = std::time::Instant::now();
    off_and_back(&c, 1, lid, &[id], within).await;
    while began.elapsed() < within + Duration::from_millis(5 * ELECTION_MAX_MS) {
        let s = c.replicas[&(id, 1)].status();
        assert!(s.term == term && s.leader.is_none_or(|l| l == lid), "{s:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(c.engines.values().all(|e| e.is_quiet(1)));
    c.shutdown().await;
}

/// Copies the leader they knew brings back stand as soon as they heard it: they elect another
/// when it goes silent, long before the time they were to wait is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copies_back_under_the_leader_they_knew_elect_another_when_it_goes_silent() {
    let c = cluster().await;
    let (lid, _) = c.leaders(&[1, 2, 3])[&1];
    let out: Vec<NodeId> = (1..=3).filter(|id| *id != lid).collect();
    off_and_back(&c, 1, lid, &out, Duration::from_secs(15)).await;
    c.until("the copies hold the leader's log", |c| {
        let last = |id: &NodeId| c.replicas[&(*id, 1)].status().last_log;
        out.iter().all(|id| last(id) == last(&lid))
    })
    .await;
    let after = led_again_after(&c, 1, lid).await;
    assert!(after < Duration::from_secs(8), "{after:?}");
    c.shutdown().await;
}

/// A wait that begins after the leader was heard ends when its group goes quiet, and none begins
/// in a quiet group: its followers elect another leader when theirs goes silent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wait_ends_when_the_group_goes_quiet_and_none_begins_in_a_quiet_group() {
    let c = cluster().await;
    let (lid, _) = c.leaders(&[1, 2, 3])[&1];
    let followers = (1..=3).filter(|id| *id != lid);
    let copies: Vec<_> = followers
        .map(|id| Arc::clone(&c.replicas[&(id, 1)]))
        .collect();
    c.keep_awake(1, lid).await;
    for copy in &copies {
        assert!(copy.wait_for_leader(Duration::from_secs(15)).await.unwrap());
    }
    c.quieting(&[1, 2, 3], true);
    c.until("the group goes quiet", |c| {
        c.engines.values().all(|e| e.is_quiet(1))
    })
    .await;
    for copy in &copies {
        assert!(!copy.wait_for_leader(Duration::from_secs(15)).await.unwrap());
    }
    let after = led_again_after(&c, 1, lid).await;
    assert!(after < Duration::from_secs(8), "{after:?}");
    c.shutdown().await;
}

/// A quiet group that wakes on a node about to stop turns its elections on no more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_that_wakes_on_a_node_about_to_stop_stands_for_no_election() {
    let c = cluster().await;
    let g = 1;
    c.stays_quiet(&[1, 2, 3]).await;
    let (leader, term) = c.leaders(&[1, 2, 3])[&g];
    let others = [leader % 3 + 1, (leader + 1) % 3 + 1];
    for n in others {
        c.engines[&n].take_no_lead();
    }
    c.quieting(&others, false);
    let soon = calimero_log::testing::soon();
    let group = &c.replicas[&(leader, g)];
    let _written = group.write(b"x".to_vec(), soon).await.unwrap();
    c.until("the group wakes", |c| {
        others.iter().all(|n| !c.engines[n].is_quiet(g))
    })
    .await;
    let _new = c.net.down.lock().unwrap().insert(leader);
    tokio::time::sleep(Duration::from_millis(3 * ELECTION_MAX_MS)).await;
    let now = others.map(|n| c.replicas[&(n, g)].status().term);
    assert_eq!(now, [term; 2], "one of them stood");
    c.shutdown().await;
}

/// A leader check whose heartbeats are lost asks again after one heartbeat, in a quiet group as in
/// one in use; one whose heartbeats arrive asks each follower once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_check_asks_again_after_one_heartbeat() {
    let c = cluster().await;
    let g = 1;
    c.stays_quiet(&[1, 2, 3]).await;
    let (leader, _) = c.leaders(&[1, 2, 3])[&g];
    let group = &c.replicas[&(leader, g)];
    let (sent, rounds) = (c.heartbeats(), group.confirmations());
    let _read = group.read_strong(|_, i| i).await.unwrap();
    let rounds = group.confirmations() - rounds;
    assert!((1..=2 * rounds).contains(&(c.heartbeats() - sent)));

    let mut late = Vec::new();
    for (in_use, down) in [(false, false), (false, true), (true, false), (true, true)] {
        c.stays_quiet(&[1, 2, 3]).await;
        let (leader, _) = c.leaders(&[1, 2, 3])[&g];
        let group = &c.replicas[&(leader, g)];
        let (near, far) = (leader % 3 + 1, (leader + 1) % 3 + 1);
        c.quieting(&[near, far], !in_use);
        if in_use {
            let soon = calimero_log::testing::soon();
            let _written = group.write(b"x".to_vec(), soon).await.unwrap();
            c.until("the group wakes", |c| !c.engines[&leader].is_quiet(g))
                .await;
        }
        if down {
            let _new = c.net.down.lock().unwrap().insert(far);
        }
        let mut lost = vec![(g, near)];
        lost.extend((!down).then_some((g, far)));
        *c.net.lose_heartbeats.lock().unwrap() = lost;
        let asked = std::time::Instant::now();
        let read = group.read_strong(|_, i| i).await;
        let took = asked.elapsed();
        assert!(c.net.lose_heartbeats.lock().unwrap().is_empty());
        if read.is_err() || took > Duration::from_millis(ELECTION_MAX_MS / 2) {
            late.push(format!(
                "in use {in_use}, a node down {down}: {read:?} {took:?}"
            ));
        }
        c.net.down.lock().unwrap().clear();
        c.quieting(&[near, far], true);
    }
    assert!(late.is_empty(), "{late:#?}");
    c.shutdown().await;
}

/// A leader the others do not answer refuses a strong read within the longest election timeout,
/// also when they answered it right before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_without_a_majority_refuses_a_strong_read_in_time() {
    let c = cluster().await;
    let g = 1;
    for in_use in [true, false] {
        if !in_use {
            c.until("every group goes quiet", Cluster::all_quiet).await;
        }
        let (leader, _) = c.leaders(&[1, 2, 3])[&g];
        let group = &c.replicas[&(leader, g)];
        if in_use {
            let soon = calimero_log::testing::soon();
            let _written = group.write(b"x".to_vec(), soon).await.unwrap();
            let _read = group.read_strong(|_, i| i).await.unwrap();
        }
        let others = (1..=3).filter(|id| *id != leader);
        c.net.down.lock().unwrap().extend(others);
        let asked = std::time::Instant::now();
        let read = group.read_strong(|_, i| i).await;
        let took = asked.elapsed();
        assert!(
            matches!(read, Err(calimero_log::WriteError::Unavailable(_))),
            "in use {in_use}: {read:?}"
        );
        let limit = Duration::from_millis(ELECTION_MAX_MS + 200);
        assert!(took < limit, "in use {in_use}: {took:?}");
        c.net.down.lock().unwrap().clear();
        c.until("the group is led", |c| {
            c.leaders(&[1, 2, 3]).contains_key(&g)
        })
        .await;
    }
    c.shutdown().await;
}

/// A quiet group's leader sends no heartbeat by itself: the one that asks the voter to be handed
/// the lead is sent again when it is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_heartbeat_keeps_no_quiet_group_from_being_handed_on() {
    let c = cluster().await;
    for e in c.engines.values() {
        e.set_transfer_leader(true);
    }
    c.stays_quiet(&[1, 2, 3]).await;
    let g = 1;
    let (old, _) = c.leaders(&[1, 2, 3])[&g];
    let to = old % 3 + 1;
    c.net.lose_heartbeats.lock().unwrap().push((g, to));
    let soon = calimero_log::testing::soon();
    let term = c.replicas[&(old, g)].transfer_leader(to, soon).await;
    assert!(c.net.lose_heartbeats.lock().unwrap().is_empty());
    let next = c.replicas[&(old, g)].led_by_another(term.unwrap(), soon);
    assert_eq!(next.await.unwrap(), to);
    c.shutdown().await;
}
