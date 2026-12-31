//! A seeded fault simulator for two groups on three engines in one process.
//!
//! The second group takes each write half a sync after the first, so its appends arrive while the
//! first one's sync runs.
//!
//! Each seed draws a plan of steps (writes, crashes that lose the unsynced
//! writes, restarts, partitions, dropped and delayed messages, snapshot builds
//! and log purges that make a lagging node install a snapshot) and runs it over
//! the in-memory transport, then heals everything and checks:
//!
//! - **no acknowledged write is lost**: every write a leader answered as
//!   committed is on every replica, with its value;
//! - **an answered append is on disk**: a node that crashes still holds every entry it
//!   told a leader it had;
//! - **strong reads see acknowledged writes**: right after a write is
//!   acknowledged, a strong read on its leader sees it;
//! - **replicas agree**: once every replica has applied the same index, their
//!   state digests (`calimero_log::digest`) are equal;
//! - **sizes are kept**: each time a node stops, the state and log sizes it kept
//!   are what a scan of its rows finds;
//! - **every log stays within its limit**: in the seeds that run with the snapshots and cuts a node
//!   makes by default ([`by_size`]).
//!
//! `cargo test -p calimero-log --test sim` runs the seeds in `ci_seeds!`, one test each.
//! `SIM_SEED=<n>` runs that seed alone (what a failure prints) in
//! `seeds_from_the_environment`, `SIM_RUNS=<n>` runs `n` more seeds drawn from
//! the clock there, each printed as it starts, and `SIM_TRACE=1` prints the
//! steps of a seed that passes too. The seed fixes the
//! plan and every fault decision, in the order messages are sent; the threads
//! and openraft's own election timeouts are not under its control, so a replay
//! runs the same faults, and may need a few runs to hit the same interleaving.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use calimero_log::store::{Db, LogStore};
use calimero_log::types::{LogId, Vote};
use calimero_log::{
    testing, BoxFuture, Comparison, Config, Digests, Engine, Group, GroupId, GroupState, LogBudget,
    Machine, NodeId, Proposal, RpcRequest, RpcResponse, StateTx, Transport,
};
use openraft::storage::RaftLogStorage as _;

/// Steps per seed: each seed runs in a few seconds, within CI's 15 s a test.
const STEPS: usize = 30;
/// How long a sync takes, so that crashes fall into one.
const SYNC: Duration = Duration::from_millis(10);
/// Nodes in each group.
const NODES: u64 = 3;
const KEY: [u8; 32] = [9; 32];
/// How long a write (or the strong read after it) may take before the plan goes
/// on without it: a write with no majority to reach waits for nothing.
const WRITE_WAIT: Duration = Duration::from_secs(1);
const GROUPS: [GroupId; 2] = [1, 2];

/// splitmix64: a small, seeded, reproducible generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`.
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    /// `true` `per_mille` times in a thousand.
    fn chance(&mut self, per_mille: u64) -> bool {
        self.below(1000) < per_mille
    }
}

/// A key-value machine kept in the group's rows.
struct Kv {
    state: Option<GroupState>,
}

impl Kv {
    fn get(&self, key: &str) -> Option<String> {
        let v = self.state.as_ref()?.get_hidden(b'k', key.as_bytes())?;
        Some(String::from_utf8(v).unwrap())
    }
}

impl Machine for Kv {
    fn attach(&mut self, state: GroupState) {
        self.state = Some(state);
    }

    fn apply(&mut self, _index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
        let s = String::from_utf8_lossy(command);
        let (k, v) = s.split_once('=').unwrap_or((&s, ""));
        state.put_hidden(b'k', k.as_bytes(), v.as_bytes());
        Vec::new()
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }
}

/// The faults the network applies now.
#[derive(Default)]
struct Faults {
    /// Links cut both ways.
    cut: BTreeSet<(NodeId, NodeId)>,
    /// Nodes stopped: nothing reaches them.
    down: BTreeSet<NodeId>,
    /// Requests (or their answers) lost, per thousand.
    drop_per_mille: u64,
    /// The most a message waits, in milliseconds.
    delay_max_ms: u64,
}

struct Net {
    engines: RwLock<HashMap<NodeId, Arc<Engine>>>,
    faults: Mutex<Faults>,
    /// The leader's term and the last entry of each replica's latest answer to an append.
    answered: Mutex<HashMap<(NodeId, GroupId), (u64, LogId)>>,
    /// Every fault decision, drawn in the order messages are sent.
    rng: Mutex<Rng>,
}

impl Net {
    fn cut(&self, a: NodeId, b: NodeId) -> bool {
        let f = self.faults.lock().unwrap();
        f.cut.contains(&(a.min(b), a.max(b))) || f.down.contains(&a) || f.down.contains(&b)
    }

    /// Keep what `target` told `leader` it has, unless it crashed before it could.
    fn note_answer(&self, target: (NodeId, GroupId), term: u64, answer: &RpcResponse) {
        let f = self.faults.lock().unwrap();
        if let (RpcResponse::Append(Ok(Some(last))), false) = (answer, f.down.contains(&target.0)) {
            let _before = self.answered.lock().unwrap().insert(target, (term, *last));
        }
    }

    /// Draw a message's fate: (lose the request, lose the answer, delay).
    fn fate(&self) -> (bool, bool, Duration) {
        let (per_mille, delay_max) = {
            let f = self.faults.lock().unwrap();
            (f.drop_per_mille, f.delay_max_ms)
        };
        let mut r = self.rng.lock().unwrap();
        let lose_request = r.chance(per_mille);
        let lose_answer = r.chance(per_mille);
        let delay = Duration::from_millis(r.below(delay_max + 1));
        (lose_request, lose_answer, delay)
    }
}

struct Wire(Arc<Net>, NodeId);

impl Transport for Wire {
    fn send(
        &self,
        target: NodeId,
        _addr: String,
        group: GroupId,
        request: RpcRequest,
    ) -> BoxFuture<Result<RpcResponse, String>> {
        let net = Arc::clone(&self.0);
        let me = self.1;
        Box::pin(async move {
            if net.cut(me, target) {
                return Err("cut".into());
            }
            let (lose_request, lose_answer, delay) = net.fate();
            tokio::time::sleep(delay).await;
            if lose_request || net.cut(me, target) {
                return Err("lost".into());
            }
            let engine = net.engines.read().unwrap().get(&target).cloned();
            let Some(engine) = engine else {
                return Err("no such node".into());
            };
            let term = match &request {
                RpcRequest::Append(a) => a.vote.leader_id.term,
                _ => 0,
            };
            let answer = engine.handle_rpc(group, request).await;
            net.note_answer((target, group), term, &answer);
            if lose_answer || net.cut(me, target) {
                return Err("answer lost".into());
            }
            Ok(answer)
        })
    }
}

/// About twenty small entries.
const SMALL_LOG: LogBudget = LogBudget {
    min: 4096,
    max: 1 << 20,
};

/// About six: every plan writes more.
const TINY_LOG: LogBudget = LogBudget {
    min: 512,
    max: 1 << 20,
};

/// Whether `seed` runs with the snapshots and cuts a node makes by default, by size. Every fourth
/// seed, by a remainder none of the recorded seeds has: they keep the set-up they failed in.
const fn by_size(seed: u64) -> bool {
    seed % 4 == 3
}

fn config(seed: u64) -> Config {
    Config {
        heartbeat_ms: 50,
        election_min_ms: 300,
        election_max_ms: 600,
        snapshot_every: 15,
        snapshot_scale_bytes: by_size(seed).then_some(4096),
        log_budget: if by_size(seed) { TINY_LOG } else { SMALL_LOG },
        memory: Default::default(),
        ordered_tags: &[],
    }
}

struct Sim {
    seed: u64,
    net: Arc<Net>,
    dirs: BTreeMap<NodeId, tempfile::TempDir>,
    groups: BTreeMap<(NodeId, GroupId), Arc<Group<Kv>>>,
    /// Stopped nodes' directories.
    stopped: BTreeMap<NodeId, tempfile::TempDir>,
    /// Writes a leader acknowledged: group and key -> value.
    acked: BTreeMap<(GroupId, String), String>,
    /// What happened, for the report of a failing seed.
    trace: String,
    began: std::time::Instant,
}

impl Sim {
    async fn start(seed: u64) -> Self {
        let net = Arc::new(Net {
            engines: RwLock::new(HashMap::new()),
            faults: Mutex::new(Faults::default()),
            answered: Mutex::default(),
            rng: Mutex::new(Rng(seed ^ 0x5EED)),
        });
        let mut s = Self {
            seed,
            net,
            dirs: BTreeMap::new(),
            groups: BTreeMap::new(),
            stopped: BTreeMap::new(),
            acked: BTreeMap::new(),
            trace: String::new(),
            began: std::time::Instant::now(),
        };
        for id in 1..=NODES {
            s.run_node(id, tempfile::tempdir().unwrap()).await;
        }
        let voters: BTreeMap<NodeId, String> =
            (1..=NODES).map(|i| (i, format!("node-{i}"))).collect();
        for group in GROUPS {
            s.groups[&(1, group)]
                .initialize(voters.clone())
                .await
                .unwrap();
        }
        s
    }

    fn note(&mut self, step: usize, what: impl std::fmt::Display) {
        let at = self.began.elapsed().as_millis();
        let _w = writeln!(self.trace, "  {step:>3} @{at:>6} ms: {what}");
    }

    async fn run_node(&mut self, id: NodeId, dir: tempfile::TempDir) {
        for group in GROUPS {
            testing::slow_synced_writes(dir.path(), group, SYNC);
        }
        let engine = Engine::open(
            id,
            dir.path(),
            &KEY,
            Arc::new(Wire(Arc::clone(&self.net), id)),
            Config {
                // A cluster's nodes need not lay their rows out alike.
                ordered_tags: if id.is_multiple_of(2) { b"k" } else { &[] },
                ..config(self.seed)
            },
        )
        .unwrap();
        for group in GROUPS {
            let started = engine.start_group(group, Kv { state: None }).await.unwrap();
            let _prev = self.groups.insert((id, group), started);
        }
        let _prev = self
            .net
            .engines
            .write()
            .unwrap()
            .insert(id, Arc::clone(&engine));
        let _prev = self.dirs.insert(id, dir);
        let _was = self.net.faults.lock().unwrap().down.remove(&id);
    }

    /// Stop node `id`, losing its unsynced writes when `lose` (a crash before
    /// they reached the disk).
    async fn crash(&mut self, id: NodeId, lose: bool) {
        let _new = self.net.faults.lock().unwrap().down.insert(id);
        let engine = self.net.engines.write().unwrap().remove(&id).unwrap();
        if lose {
            for group in GROUPS {
                engine.lose_unsynced_writes(group);
            }
        }
        let store = engine.store_watch();
        engine.shutdown().await;
        drop(engine);
        self.groups.retain(|(node, _), _| *node != id);
        let dir = self.dirs.remove(&id).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while store.is_open() {
            assert!(
                std::time::Instant::now() < deadline,
                "node {id}'s store stays held"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        for group in GROUPS {
            testing::heal_synced_writes(dir.path(), group);
        }
        if lose {
            testing::lose_unsynced_log(dir.path()).unwrap();
        }
        let db = Db::open(dir.path(), &KEY).unwrap();
        for group in GROUPS {
            self.check_answered((id, group), &db).await;
            self.check_sizes((id, group), &db, lose);
        }
        drop(db);
        let _prev = self.stopped.insert(id, dir);
    }

    /// Replica `at` holds the entries it told its last leader it had. A later leader may have cut
    /// them off, which the node's vote says.
    async fn check_answered(&self, at: (NodeId, GroupId), db: &Arc<Db>) {
        let (id, group) = at;
        let answered = self.net.answered.lock().unwrap().remove(&at);
        let vote: Option<Vote> = db.get_meta(group, "vote").unwrap();
        let (Some((term, last)), Some(vote)) = (answered, vote) else {
            assert!(answered.is_none(), "node {id} answered and lost its vote");
            return;
        };
        let mut log = LogStore::open(&db.bench_state(group)).unwrap();
        let held = log.get_log_state().await.unwrap().last_log_id;
        assert!(
            vote.leader_id.term > term || held >= Some(last),
            "seed {}: node {id} answered {last} of group {group} and holds {held:?}\n{}",
            self.seed,
            self.trace
        );
    }

    /// The sizes replica `at` kept are what a scan of its rows finds. One that crashed within a
    /// purge knows its log's no more, and counts it again as it starts.
    fn check_sizes(&self, at: (NodeId, GroupId), db: &Db, crashed: bool) {
        let (id, group) = at;
        // A node that crashed before its first sync kept nothing.
        let Some(scanned) = db.summary().unwrap().groups.remove(&group) else {
            return;
        };
        for (what, kept, scanned) in [
            ("state", db.state_bytes(group), scanned.state_bytes),
            ("log", db.log_bytes(group), scanned.log_bytes),
        ] {
            let kept = kept.unwrap();
            if crashed && what == "log" && kept.is_none() {
                continue;
            }
            assert_eq!(
                kept,
                Some(scanned),
                "seed {}: group {group}'s {what} size on node {id} is not its rows'\n{}",
                self.seed,
                self.trace
            );
        }
    }

    async fn restart(&mut self, id: NodeId) {
        let dir = self.stopped.remove(&id).unwrap();
        self.run_node(id, dir).await;
    }

    fn leader(&self, group: GroupId) -> Option<Arc<Group<Kv>>> {
        (self.groups.values())
            .find(|g| g.id() == group && g.status().is_leader)
            .cloned()
    }

    /// The nodes that run.
    fn running(&self) -> Vec<NodeId> {
        self.dirs.keys().copied().collect()
    }

    /// One write to each group, through whoever leads it, the second within the sync of the first;
    /// acknowledged writes are kept.
    /// A strong read on that leader must then see it.
    async fn write(&mut self, step: usize, key: &str, value: u64) {
        let writes = GROUPS.map(|group| {
            let leader = self.leader(group);
            let after = if group == GROUPS[0] {
                Duration::ZERO
            } else {
                SYNC / 2
            };
            async move {
                tokio::time::sleep(after).await;
                let value = format!("v{value} of {group}");
                let wrote = match &leader {
                    Some(g) => write_and_read(g, key, &value).await,
                    None => Err("no leader".to_owned()),
                };
                (group, value, wrote)
            }
        });
        for (group, value, wrote) in futures_util::future::join_all(writes).await {
            let what = format!("write {key} to group {group}");
            let (id, index, read) = match wrote {
                Ok(written) => written,
                Err(why) => {
                    self.note(step, format!("{what}: {why}"));
                    continue;
                }
            };
            let at = (group, key.to_owned());
            let _prev = self.acked.insert(at, value.clone());
            self.note(step, format!("{what} on node {id}: index {index}"));
            if let Some(seen) = read {
                assert_eq!(
                    seen.as_deref(),
                    Some(value.as_str()),
                    "seed {}: a strong read on node {id} right after {what} missed it\n{}",
                    self.seed,
                    self.trace
                );
            }
        }
    }

    /// Build a snapshot of `group` on `id` and purge its log behind it, so a node that
    /// lags it has to install the snapshot.
    async fn snapshot_and_purge(&mut self, step: usize, id: NodeId, group: GroupId) {
        let g = Arc::clone(&self.groups[&(id, group)]);
        let applied = g.applied();
        let built = g.snapshot_through(applied, Duration::from_secs(2)).await;
        let purged = match built {
            Ok(()) => g.purge_log_through(applied, Duration::from_secs(2)).await,
            Err(e) => Err(e),
        };
        self.note(
            step,
            format!("snapshot and purge group {group} on node {id} through {applied}: {purged:?}"),
        );
    }

    async fn run_plan(&mut self, rng: &mut Rng) {
        for step in 0..STEPS {
            match rng.below(100) {
                0..=54 => {
                    let key = format!("k{step}");
                    self.write(step, &key, rng.below(1_000_000)).await;
                }
                55..=64 => {
                    // Crash a running node, if that leaves a majority running
                    // and reachable (no partition on top of it).
                    let running = self.running();
                    let partitioned = !self.net.faults.lock().unwrap().cut.is_empty();
                    if running.len() as u64 > NODES / 2 + 1 && !partitioned {
                        let id = running[rng.below(running.len() as u64) as usize];
                        let lose = rng.chance(500);
                        self.note(
                            step,
                            format!("crash node {id}, losing unsynced writes: {lose}"),
                        );
                        self.crash(id, lose).await;
                    }
                }
                65..=74 => {
                    let stopped: Vec<NodeId> = self.stopped.keys().copied().collect();
                    if !stopped.is_empty() {
                        let id = stopped[rng.below(stopped.len() as u64) as usize];
                        self.note(step, format!("restart node {id}"));
                        self.restart(id).await;
                    }
                }
                75..=82 => {
                    let id = 1 + rng.below(NODES);
                    let mut f = self.net.faults.lock().unwrap();
                    f.cut.clear();
                    for other in 1..=NODES {
                        if other != id {
                            let _new = f.cut.insert((id.min(other), id.max(other)));
                        }
                    }
                    drop(f);
                    self.note(step, format!("partition node {id} off"));
                }
                83..=87 => {
                    self.net.faults.lock().unwrap().cut.clear();
                    self.note(step, "heal partitions");
                }
                88..=93 => {
                    let drop = [0, 20, 100][rng.below(3) as usize];
                    let delay = [0, 20, 80][rng.below(3) as usize];
                    {
                        let mut f = self.net.faults.lock().unwrap();
                        f.drop_per_mille = drop;
                        f.delay_max_ms = delay;
                    }
                    self.note(
                        step,
                        format!("messages: drop {drop}‰, delay up to {delay} ms"),
                    );
                }
                _ => {
                    let running = self.running();
                    let id = running[rng.below(running.len() as u64) as usize];
                    for group in GROUPS {
                        self.snapshot_and_purge(step, id, group).await;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(rng.below(150))).await;
        }
    }

    /// Heal everything, bring every node back, and wait until every replica has
    /// applied the same index of each group: the last of each.
    async fn settle(&mut self) -> Vec<(GroupId, u64)> {
        {
            let mut f = self.net.faults.lock().unwrap();
            f.cut.clear();
            f.drop_per_mille = 0;
            f.delay_max_ms = 0;
        }
        let stopped: Vec<NodeId> = self.stopped.keys().copied().collect();
        for id in stopped {
            self.restart(id).await;
        }
        let mut settled = Vec::new();
        for group in GROUPS {
            settled.push((group, self.settle_group(group).await));
        }
        settled
    }

    async fn settle_group(&self, group: GroupId) -> u64 {
        // One more write commits through the current term, so every earlier
        // entry is committed and applied wherever it is applied.
        let mut last = 0;
        for _ in 0..100 {
            if let Some(g) = self.leader(group) {
                if let Ok(p) = g
                    .propose(
                        |_m, _| Proposal::Append(b"settled=yes".to_vec()),
                        calimero_log::testing::soon(),
                    )
                    .await
                {
                    last = p.index;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            last > 0,
            "seed {}: no write to group {group} commits once healed\n{}",
            self.seed,
            self.trace
        );
        for (id, g) in self.replicas(group) {
            assert!(
                g.wait_applied(last, Duration::from_secs(20)).await,
                "seed {}: node {id} never applied {last} of group {group} once healed\n{}",
                self.seed,
                self.trace
            );
        }
        last
    }

    /// The replicas of `group` that run.
    fn replicas(&self, group: GroupId) -> impl Iterator<Item = (NodeId, &Group<Kv>)> {
        (self.groups.iter())
            .filter(move |((_, g), _)| *g == group)
            .map(|((id, _), g)| (*id, &**g))
    }

    fn check(&self) {
        let seed = self.seed;
        for ((group, key), value) in &self.acked {
            for (id, g) in self.replicas(*group) {
                assert_eq!(
                    g.read_local(|m, _| m.get(key)).as_deref(),
                    Some(value.as_str()),
                    "seed {seed}: node {id} lost acknowledged write {key} to group {group}\n{}",
                    self.trace
                );
            }
        }
    }

    /// Every replica's digests once all have applied the same index (an
    /// election after `last` may add a blank entry some have not applied yet).
    async fn digests_at_one_index(&self, group: GroupId, last: u64) -> BTreeMap<NodeId, Digests> {
        let mut digests = BTreeMap::new();
        for _ in 0..200 {
            digests = self
                .replicas(group)
                .map(|(id, g)| (id, g.digests().unwrap()))
                .collect();
            let indexes: BTreeSet<u64> = digests.values().map(|d| d.applied.index).collect();
            if indexes.len() == 1 && indexes.iter().all(|i| *i >= last) {
                return digests;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "seed {}: the replicas of group {group} never stood at one index: {:?}\n{}",
            self.seed,
            digests
                .iter()
                .map(|(id, d)| (id, d.applied.index))
                .collect::<Vec<_>>(),
            self.trace
        );
    }

    async fn check_digests(&self, group: GroupId, last: u64) {
        let seed = self.seed;
        let digests = self.digests_at_one_index(group, last).await;
        let (first, ours) = digests.iter().next().unwrap();
        for (id, theirs) in &digests {
            assert!(
                matches!(ours.compare(theirs), Comparison::Agree { .. }),
                "seed {seed}: nodes {first} and {id} hold different states of group {group}: {:?}\n{}",
                ours.compare(theirs),
                self.trace
            );
        }
    }

    /// Every replica's log comes back within its limit, without being told to.
    async fn check_logs(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        for (id, group) in self.groups.keys() {
            let engine = Arc::clone(&self.net.engines.read().unwrap()[id]);
            loop {
                let log = engine.log_bytes(*group).unwrap().unwrap();
                // A leader's cut waits until the log outgrew the state too.
                let state = engine.state_bytes(*group).unwrap().unwrap();
                if log <= TINY_LOG.min.max(state) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "seed {}: node {id} keeps {log} bytes of log for {state} of group {group}\n{}",
                    self.seed,
                    self.trace
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }

    async fn stop(mut self) {
        for id in self.running() {
            self.crash(id, false).await;
        }
    }
}

/// Write `key` through `g`, then read it strongly there: the node, the entry's index and what the
/// read saw, if it was answered.
async fn write_and_read(
    g: &Group<Kv>,
    key: &str,
    value: &str,
) -> Result<(NodeId, u64, Option<Option<String>>), String> {
    let command = format!("{key}={value}").into_bytes();
    let write = g.propose(
        |_m, _applied| Proposal::Append(command.clone()),
        testing::soon(),
    );
    let on = |why: &str| format!("node {}: {why}", g.node_id());
    let wrote = (tokio::time::timeout(WRITE_WAIT, write).await)
        .map_err(|_| on("timed out"))?
        .map_err(|e| on(&e.to_string()))?;
    if !wrote.appended {
        return Err(on("not appended"));
    }
    let read = tokio::time::timeout(WRITE_WAIT, g.read_strong(|m, _| m.get(key))).await;
    let seen = read.ok().and_then(Result::ok);
    Ok((g.node_id(), wrote.index, seen))
}

async fn run_seed(seed: u64) {
    eprintln!("sim: seed {seed} (replay with SIM_SEED={seed})");
    let mut rng = Rng(seed);
    let mut sim = Sim::start(seed).await;
    sim.run_plan(&mut rng).await;
    let settled = sim.settle().await;
    sim.check();
    for (group, last) in settled {
        sim.check_digests(group, last).await;
    }
    if by_size(seed) {
        sim.check_logs().await;
    }
    if std::env::var_os("SIM_TRACE").is_some() {
        eprintln!("{}", sim.trace);
    }
    sim.stop().await;
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

/// One test per seed CI runs, so each stays within CI's per-test time.
macro_rules! ci_seeds {
    ($($name:ident = $seed:literal),* $(,)?) => {
        $(
            #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                run_seed($seed).await;
            }
        )*
    };
}

ci_seeds!(
    seed_1 = 1,
    seed_2 = 2,
    seed_3 = 3,
    seed_4 = 4,
    seed_1013 = 1013,
    seed_8609365135234708664 = 8609365135234708664,
    seed_12810576645287064778 = 12810576645287064778
);

/// `SIM_SEED=<n>` replays one seed; `SIM_RUNS=<n>` runs `n` more, drawn from the
/// clock. Without either, nothing (the CI seeds have their own tests).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seeds_from_the_environment() {
    if let Some(seed) = env_u64("SIM_SEED") {
        run_seed(seed).await;
        return;
    }
    let more = env_u64("SIM_RUNS").unwrap_or(0);
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let mut seeds = Rng(start);
    for _ in 0..more {
        run_seed(seeds.next()).await;
    }
}
