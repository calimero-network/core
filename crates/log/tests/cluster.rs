//! Three engines in one process, wired by an in-memory transport.

#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use calimero_log::store::Db;
use calimero_log::testing::{entry, members, Asked};
use calimero_log::types::{Entry, LogId, Vote};
use calimero_log::{
    BoxFuture, Comparison, Config, Digests, Engine, Group, GroupId, GroupState, LogBudget, LogEnd,
    Machine, NodeId, PortableRow, Proposal, RpcRequest, RpcResponse, Stage, Staged, StateDigest,
    StateTx, Transport, WatchReceiver as _, WriteError,
};
use openraft::raft::AppendEntriesRequest;

/// A key-value machine: command `key=value` sets, output is the previous value.
#[derive(Default)]
struct Kv {
    map: BTreeMap<String, String>,
    /// Commands starting with this are ones this node cannot apply (as the
    /// node's machines meet an entry a later release wrote): it fails the batch.
    refuses: Option<&'static str>,
    /// Panic in the next apply, after it changed the map (as a machine with a
    /// bug would, halfway through an entry).
    panic_next: Arc<std::sync::atomic::AtomicBool>,
}

impl Machine for Kv {
    const IN_MEMORY: bool = true;

    fn apply(&mut self, index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
        if self
            .refuses
            .is_some_and(|p| command.starts_with(p.as_bytes()))
        {
            state.fail(format_args!("entry {index} does not decode here"));
            return Vec::new();
        }
        let s = String::from_utf8_lossy(command);
        let (k, v) = s.split_once('=').unwrap_or((&s, ""));
        let prev = self.map.insert(k.to_owned(), v.to_owned());
        assert!(
            !self
                .panic_next
                .swap(false, std::sync::atomic::Ordering::SeqCst),
            "a machine with a bug"
        );
        prev.unwrap_or_default().into_bytes()
    }

    fn snapshot(&self) -> eyre::Result<Vec<u8>> {
        Ok(serde_json::to_vec(&self.map)?)
    }

    fn restore(&mut self, data: &[u8]) -> eyre::Result<()> {
        self.map = if data.is_empty() {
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
    down: Mutex<BTreeSet<NodeId>>,
    /// Nodes whose requests arrive but whose answers are lost.
    deaf: Mutex<BTreeSet<NodeId>>,
    /// Nodes whose answers arrive `LATE`, past a heartbeat's timeout.
    late: Mutex<BTreeSet<NodeId>>,
    /// Every piece of a snapshot arrives this much later.
    slow_pieces: Mutex<Duration>,
    /// How many leader transfers were sent.
    transfers: std::sync::atomic::AtomicUsize,
    /// The snapshots sent, as the first piece of each: the target and the file's id.
    snapshots: Mutex<Vec<(NodeId, String)>>,
    /// Nodes whose snapshots stop after the first piece until they are taken out.
    paused: Mutex<BTreeSet<NodeId>>,
    /// Nodes that answer heartbeats and get no entries.
    behind: Mutex<BTreeSet<NodeId>>,
    /// Nodes that take snapshots and answer no append.
    mute: Mutex<BTreeSet<NodeId>>,
    /// Nodes that take every request and never answer.
    hung: Mutex<BTreeSet<NodeId>>,
    /// How long each piece of a snapshot takes, in milliseconds.
    piece_ms: std::sync::atomic::AtomicU64,
    /// From whom to whom nothing arrives, and nothing says so.
    silent: Mutex<BTreeSet<(NodeId, NodeId)>>,
    /// Who sent an empty append that follows an entry, and to whom.
    named: Mutex<Vec<(NodeId, NodeId)>>,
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
        if matches!(request, RpcRequest::TransferLeader(_)) {
            let _ = net
                .transfers
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let piece = match &request {
            RpcRequest::Snapshot(piece) => Some((piece.id.clone(), piece.offset)),
            _ => None,
        };
        let append = matches!(&request, RpcRequest::Append(_));
        let entries = matches!(&request, RpcRequest::Append(rpc) if !rpc.entries.is_empty());
        Box::pin(async move {
            if append && net.mute.lock().unwrap().contains(&target) {
                return Err("no answer to an append".into());
            }
            if entries && net.behind.lock().unwrap().contains(&target) {
                return Err("too slow for entries".into());
            }
            if piece.is_some() {
                let ms = net.piece_ms.load(std::sync::atomic::Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
            match piece {
                Some((id, 0)) => net.snapshots.lock().unwrap().push((target, id)),
                Some(_) => {
                    while net.paused.lock().unwrap().contains(&target) {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }
                None => {}
            }
            if net.hung.lock().unwrap().contains(&target) {
                return std::future::pending().await;
            }
            let down = net.down.lock().unwrap().clone();
            if down.contains(&target) || down.contains(&me) {
                return Err("down".into());
            }
            if matches!(&request, RpcRequest::Append(a) if a.entries.is_empty() && a.prev_log_id.is_some())
            {
                net.named.lock().unwrap().push((me, target));
            }
            if net.silent.lock().unwrap().contains(&(me, target)) {
                std::future::pending::<()>().await;
            }
            if matches!(request, RpcRequest::Snapshot(_)) {
                let late = *net.slow_pieces.lock().unwrap();
                tokio::time::sleep(late).await;
            }
            let engine = net.engines.read().unwrap().get(&target).cloned();
            let answer = match engine {
                Some(e) => e.handle_rpc(group, request).await,
                None => return Err("no such node".into()),
            };
            if net.deaf.lock().unwrap().contains(&me) {
                return Err("answer lost".into());
            }
            if net.late.lock().unwrap().contains(&me) {
                tokio::time::sleep(LATE).await;
            }
            Ok(answer)
        })
    }
}

struct Cluster {
    net: Arc<Net>,
    dirs: Vec<tempfile::TempDir>,
    groups: HashMap<NodeId, Arc<Group<Kv>>>,
}

const KEY: [u8; 32] = [7; 32];
const LATE: Duration = Duration::from_millis(100); // twice `config()`'s heartbeat

/// About twenty small entries.
const SMALL_LOG: LogBudget = LogBudget {
    min: 4096,
    max: 1 << 20,
};

fn config() -> Config {
    Config {
        heartbeat_ms: 50,
        election_min_ms: 300,
        election_max_ms: 600,
        snapshot_every: 20,
        snapshot_scale_bytes: None,
        log_budget: SMALL_LOG,
        memory: Default::default(),
        ordered_tags: &[],
    }
}

async fn start_node(
    net: &Arc<Net>,
    id: NodeId,
    dir: &tempfile::TempDir,
) -> (Arc<Engine>, Arc<Group<Kv>>) {
    start_node_with(net, id, dir, Kv::default()).await
}

async fn start_node_with(
    net: &Arc<Net>,
    id: NodeId,
    dir: &tempfile::TempDir,
    machine: Kv,
) -> (Arc<Engine>, Arc<Group<Kv>>) {
    let engine = Engine::open(
        id,
        dir.path(),
        &KEY,
        Arc::new(Wire(Arc::clone(net), id)),
        config(),
    )
    .unwrap();
    let group = engine.start_group(1, machine).await.unwrap();
    let _prev = net.engines.write().unwrap().insert(id, Arc::clone(&engine));
    (engine, group)
}

/// Wait until the store in `dir` can be opened: tasks of a stopped engine may hold it a moment longer.
async fn store_free(dir: &tempfile::TempDir) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while let Err(e) = Db::open(dir.path(), &KEY) {
        assert!(
            std::time::Instant::now() < deadline,
            "the store is still held: {e}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn cluster(n: u64) -> Cluster {
    let net = Arc::new(Net::default());
    let mut dirs = Vec::new();
    let mut groups = HashMap::new();
    for id in 1..=n {
        let dir = tempfile::tempdir().unwrap();
        let (_e, g) = start_node(&net, id, &dir).await;
        let _prev = groups.insert(id, g);
        dirs.push(dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=n).map(|i| (i, format!("node-{i}"))).collect();
    groups[&1].initialize(voters).await.unwrap();
    Cluster { net, dirs, groups }
}

async fn leader(c: &Cluster) -> NodeId {
    for _ in 0..100 {
        for g in c.groups.values() {
            let s = g.status();
            if s.is_leader && !c.net.down.lock().unwrap().contains(&g.node_id()) {
                return g.node_id();
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no leader");
}

async fn put(c: &Cluster, key: &str, value: &str) -> u64 {
    for _ in 0..50 {
        let id = leader(c).await;
        let cmd = format!("{key}={value}").into_bytes();
        match c.groups[&id]
            .propose(
                |_m, _applied| Proposal::Append(cmd.clone()),
                calimero_log::testing::soon(),
            )
            .await
        {
            Ok(p) => return p.index,
            Err(WriteError::NotLeader { .. } | WriteError::Unavailable(_)) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e @ (WriteError::TooLarge { .. } | WriteError::TimedOut { .. })) => panic!("{e}"),
        }
    }
    panic!("write never succeeded");
}

fn get(g: &Group<Kv>, key: &str) -> Option<String> {
    g.read_local(|m, _| m.map.get(key).cloned())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replicates_to_every_node() {
    let c = cluster(3).await;
    let index = put(&c, "a", "1").await;
    for g in c.groups.values() {
        assert!(g.wait_applied(index, Duration::from_secs(5)).await);
        assert_eq!(get(g, "a").as_deref(), Some("1"));
    }
}

/// A node whose machine cannot apply an entry (`StateTx::fail`) stops its
/// group on it: nothing of it or after it applies there, not even later
/// entries of the same batch, while the other nodes go on. This is what the
/// node's machines do with an entry a later release wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_batch_stops_that_nodes_group_on_the_entry() {
    let net = Arc::new(Net::default());
    let mut dirs = Vec::new();
    let mut groups = HashMap::new();
    for id in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let kv = Kv {
            refuses: (id == 3).then_some("new:"),
            ..Kv::default()
        };
        let (_e, g) = start_node_with(&net, id, &dir, kv).await;
        let _prev = groups.insert(id, g);
        dirs.push(dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
    groups[&1].initialize(voters).await.unwrap();
    let c = Cluster { net, dirs, groups };
    // Node 3 must not lead: its own proposal would stop the leader.
    let first = put(&c, "a", "1").await;
    for g in c.groups.values() {
        assert!(g.wait_applied(first, Duration::from_secs(5)).await);
    }
    let _down = c.net.down.lock().unwrap().insert(3);
    let refused = put(&c, "new:x", "1").await;
    let after = put(&c, "b", "2").await;
    let _up = c.net.down.lock().unwrap().remove(&3);
    // Both reach node 3 in one append, so one batch holds them.
    for id in [1, 2] {
        assert!(
            c.groups[&id]
                .wait_applied(after, Duration::from_secs(5))
                .await
        );
        assert_eq!(get(&c.groups[&id], "b").as_deref(), Some("2"));
    }
    let stopped = &c.groups[&3];
    assert!(
        !stopped.wait_applied(refused, Duration::from_secs(2)).await,
        "node 3 applied past the entry it cannot apply"
    );
    assert_eq!(get(stopped, "new:x"), None);
    assert_eq!(get(stopped, "b"), None, "an entry after it applied");
    // The group stops there and, restarted, stops there again: it never
    // moves past the entry, and says so in its status.
    let reason = stopped.stopped();
    assert!(
        reason.is_some() || stopped.status().restarts > 0,
        "node 3's group neither stopped nor restarted"
    );
    assert!(!stopped.wait_applied(refused, Duration::from_secs(2)).await);
    assert_eq!(get(stopped, "b"), None, "an entry after it applied");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn survives_leader_loss() {
    let c = cluster(3).await;
    let _ = put(&c, "a", "1").await;
    let old = leader(&c).await;
    let _inserted = c.net.down.lock().unwrap().insert(old);
    let index = put(&c, "b", "2").await;
    let new = leader(&c).await;
    assert_ne!(old, new);
    for (id, g) in &c.groups {
        if *id == old {
            continue;
        }
        assert!(g.wait_applied(index, Duration::from_secs(5)).await);
        assert_eq!(get(g, "b").as_deref(), Some("2"));
    }
    // The old leader comes back and catches up.
    let _removed = c.net.down.lock().unwrap().remove(&old);
    assert!(
        c.groups[&old]
            .wait_applied(index, Duration::from_secs(10))
            .await
    );
    assert_eq!(get(&c.groups[&old], "b").as_deref(), Some("2"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strong_read_needs_the_leader() {
    let c = cluster(3).await;
    let _ = put(&c, "k", "v").await;
    let id = leader(&c).await;
    let v = c.groups[&id]
        .read_strong(|m, _| m.map.get("k").cloned())
        .await
        .unwrap();
    assert_eq!(v.as_deref(), Some("v"));
    let follower = c.groups.keys().find(|k| **k != id).unwrap();
    assert!(matches!(
        c.groups[follower].read_strong(|m, _| m.map.len()).await,
        Err(WriteError::NotLeader { .. })
    ));
}

/// A strong read under way as its leader grants another node's vote waits for who wins.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_strong_read_whose_leader_stands_down_waits_for_the_winner() {
    let c = cluster(3).await;
    for _ in 0..5 {
        let lead = leader(&c).await;
        let last = put(&c, "k", "v").await;
        let g = &c.groups[&lead];
        let others = || c.groups.values().filter(|g| g.node_id() != lead);
        let elect = |on| others().for_each(|g| g.raft().runtime_config().elect(on));
        wait_for("the others have the write", || {
            others().all(|g| g.applied() >= last)
        })
        .await;
        // Its lease runs out, and nobody else stands yet.
        elect(false);
        c.net
            .mute
            .lock()
            .unwrap()
            .extend(others().map(|g| g.node_id()));
        tokio::time::sleep(Duration::from_millis(config().election_max_ms + 100)).await;

        let m = g.metrics();
        let candidate = openraft::Vote::new(m.current_term + 1, others().next().unwrap().node_id());
        let vote = openraft::raft::VoteRequest::new(candidate, m.last_applied);
        let engine = Arc::clone(&c.net.engines.read().unwrap()[&lead]);
        let stands_down = async {
            let _granted = engine.handle_rpc(1, RpcRequest::Vote(vote)).await;
            c.net.mute.lock().unwrap().clear();
            elect(true);
        };
        let (read, ()) = tokio::join!(biased; g.read_strong(|_, _| ()), stands_down);
        assert!(
            !matches!(read, Err(WriteError::NotLeader { leader: None })),
            "it did not wait"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_strong_read_outlasts_a_heartbeat_round_its_followers_answer_late() {
    let c = cluster(3).await;
    let _ = put(&c, "k", "v").await;
    let id = leader(&c).await;
    let _ = c.net.late.lock().unwrap().insert(id);
    let net = Arc::clone(&c.net);
    let _on_time = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = net.late.lock().unwrap().remove(&id);
    });
    let v = c.groups[&id]
        .read_strong(|m, _| m.map.get("k").cloned())
        .await
        .unwrap();
    assert_eq!(v.as_deref(), Some("v"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proposals_see_previous_writes() {
    let c = cluster(3).await;
    let id = leader(&c).await;
    let g = &c.groups[&id];
    // A counter built from current state: each proposal reads then writes.
    for _ in 0..10 {
        let _p = g
            .propose(
                |m, _| {
                    let n: u64 = m.map.get("n").map_or(0, |v| v.parse().unwrap());
                    Proposal::Append(format!("n={}", n + 1).into_bytes())
                },
                calimero_log::testing::soon(),
            )
            .await
            .unwrap();
    }
    assert_eq!(get(g, "n").as_deref(), Some("10"));
    let reply = g
        .propose(
            |_, _| Proposal::Reply(b"cached".to_vec()),
            calimero_log::testing::soon(),
        )
        .await
        .unwrap();
    assert!(!reply.appended);
    assert_eq!(reply.output, b"cached");
}

/// A reply that leaves entries (`Proposal::ReplyAfter`) appends them in its own turn at the
/// proposal lock: a proposal that queued while it was built reads them applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replys_entries_are_applied_before_the_next_proposal_builds() {
    let c = cluster(3).await;
    let g = Arc::clone(&c.groups[&leader(&c).await]);
    let (built, building) = tokio::sync::oneshot::channel();
    let first = {
        let g = Arc::clone(&g);
        let mut built = Some(built);
        tokio::spawn(async move {
            g.propose_led_staged(
                |stage, _| match stage {
                    Stage::Read(..) => Staged::Run(()),
                    Stage::Run(()) => {
                        let _sent = built.take().map(|b| b.send(()));
                        // Long enough for the second proposal to queue.
                        std::thread::sleep(Duration::from_millis(300));
                        Staged::Done(Proposal::ReplyAfter {
                            output: b"late".to_vec(),
                            entries: vec![b"used=1".to_vec()],
                        })
                    }
                },
                calimero_log::testing::soon(),
            )
            .await
            .unwrap()
        })
    };
    building.await.unwrap();
    let second = g
        .propose(
            |m, _| Proposal::Reply(m.map.get("used").cloned().unwrap_or_default().into_bytes()),
            calimero_log::testing::soon(),
        )
        .await
        .unwrap();
    assert_eq!(second.output, b"1", "the reply's entry was not applied yet");
    let first = first.await.unwrap();
    assert_eq!((first.output, first.appended), (b"late".to_vec(), false));
}

/// An entry a reply leaves that cannot be appended (here, one over `MAX_ENTRY_BYTES`) takes
/// neither the answer nor the entries after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reply_stands_when_an_entry_it_leaves_is_not_appended() {
    let c = cluster(3).await;
    let g = &c.groups[&leader(&c).await];
    let p = g
        .propose(
            |_, _| Proposal::ReplyAfter {
                output: b"late".to_vec(),
                entries: vec![
                    vec![b'x'; calimero_log::MAX_ENTRY_BYTES + 1],
                    b"used=1".to_vec(),
                ],
            },
            calimero_log::testing::soon(),
        )
        .await
        .unwrap();
    assert_eq!((p.output, p.appended), (b"late".to_vec(), false));
    assert_eq!(p.left, [false, true]);
    assert_eq!(get(g, "used").as_deref(), Some("1"));
}

/// The staged build's contract (`Group::propose_led_staged`): its run step holds the
/// proposal lock but not the applied state's read lock. While a slow run step runs, an
/// entry from elsewhere (`Group::write`, as the node's barriers) commits and applies, and
/// the group's state is read, at once; the next proposal still waits for the slow one, and
/// its read step sees that one's entry applied (proposals on a group run one at a time, from
/// read step through commit). The run step's `P` is owned: it cannot borrow the machine.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_staged_build_runs_off_the_read_lock_and_the_next_proposal_sees_it_applied() {
    const SLOW: Duration = Duration::from_millis(600);
    const QUICK: Duration = Duration::from_millis(300);
    let c = cluster(3).await;
    let id = leader(&c).await;
    let g = Arc::clone(&c.groups[&id]);
    let started = std::time::Instant::now();
    let first = {
        let g = Arc::clone(&g);
        tokio::spawn(async move {
            g.propose_led_staged(
                |stage, _| match stage {
                    Stage::Read(m, _) => Staged::Run(m.map.get("a").cloned()),
                    Stage::Run(before) => {
                        assert_eq!(before, None);
                        // A slow guest: blocks its thread, as a run off the workers does.
                        std::thread::sleep(SLOW);
                        Staged::Done(Proposal::Append(b"a=1".to_vec()))
                    }
                },
                calimero_log::testing::soon(),
            )
            .await
            .unwrap()
        })
    };
    tokio::time::sleep(SLOW / 4).await;
    // The second proposal queues on the proposal lock behind the first.
    let second = {
        let g = Arc::clone(&g);
        tokio::spawn(async move {
            let mut seen = None;
            let p = g
                .propose_led_staged(
                    |stage, _| match stage {
                        Stage::Read(m, _) => {
                            seen = Some((m.map.get("a").cloned(), std::time::Instant::now()));
                            Staged::Done(Proposal::Append(b"b=2".to_vec()))
                        }
                        Stage::Run(()) => unreachable!("done in the read step"),
                    },
                    calimero_log::testing::soon(),
                )
                .await
                .unwrap();
            (p, seen.unwrap())
        })
    };
    tokio::time::sleep(SLOW / 8).await;
    let at = std::time::Instant::now();
    let (_index, _out) = g
        .write(b"c=3".to_vec(), calimero_log::testing::soon())
        .await
        .unwrap();
    let wrote = at.elapsed();
    let at = std::time::Instant::now();
    let c3 = get(&g, "c");
    let read = at.elapsed();
    let first = first.await.unwrap();
    let (second, (a_seen, read_at)) = second.await.unwrap();
    eprintln!("a {SLOW:?} run step: an entry applied after {wrote:?}, a read after {read:?}");
    assert!(wrote < QUICK, "the entry waited {wrote:?} for the run step");
    assert_eq!(c3.as_deref(), Some("3"));
    assert!(read < QUICK, "the read waited {read:?} for the run step");
    assert_eq!(
        a_seen.as_deref(),
        Some("1"),
        "the next read step sees the first applied"
    );
    assert!(
        read_at.duration_since(started) >= SLOW,
        "the next waited for the first"
    );
    assert!(first.appended && second.appended && first.index < second.index);
    assert_eq!(get(&g, "b").as_deref(), Some("2"));
}

/// A counter that refuses, at apply, a value built on other state than the
/// one it applies to, as the node's `AppMachine` does with its
/// `base_index`: `set:{base}:{value}` sets only when the last entry it applied
/// is `base`; `add:{n}` adds unconditionally (a write built on no state). Like
/// `AppMachine`, a build names the machine's own last entry, not the log's
/// applied index, which counts blank and membership entries the machine
/// never sees.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Ledger {
    value: u64,
    /// The index of the last entry applied.
    last: u64,
    /// How many `set`s were refused.
    conflicts: u64,
}

impl Machine for Ledger {
    const IN_MEMORY: bool = true;

    fn apply(&mut self, index: u64, command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        let s = String::from_utf8_lossy(command).into_owned();
        let parts: Vec<u64> = s.split(':').skip(1).map(|p| p.parse().unwrap()).collect();
        let out: &[u8] = match (s.split(':').next(), parts.as_slice()) {
            (Some("set"), [base, value]) if *base == self.last => {
                self.value = *value;
                b"ok"
            }
            (Some("set"), _) => {
                self.conflicts += 1;
                b"conflict"
            }
            (Some("add"), [n]) => {
                self.value += n;
                b"ok"
            }
            _ => panic!("unknown command {s}"),
        };
        self.last = index;
        out.to_vec()
    }

    fn snapshot(&self) -> eyre::Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    fn restore(&mut self, data: &[u8]) -> eyre::Result<()> {
        *self = if data.is_empty() {
            Self::default()
        } else {
            serde_json::from_slice(data)?
        };
        Ok(())
    }
}

/// Increment the counter on whichever node leads, as `Node::call` runs a
/// call: built on the applied state, built again after a conflict.
async fn increment(groups: &HashMap<NodeId, Arc<Group<Ledger>>>, down: &BTreeSet<NodeId>) {
    for _ in 0..100 {
        let Some(g) = groups
            .values()
            .find(|g| g.status().is_leader && !down.contains(&g.node_id()))
        else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let built = g
            .propose(
                |m, _| Proposal::Append(format!("set:{}:{}", m.last, m.value + 1).into_bytes()),
                calimero_log::testing::soon(),
            )
            .await;
        match built {
            Ok(p) if p.output == b"ok" => return,
            _ => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    panic!("the increment never applied");
}

async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

/// `propose` does not confirm leadership before an append. A leader that has
/// lost its majority still builds, on state that a write it could not commit
/// has already made stale, and its entry then commits under the next leader.
/// The machine's base check turns that entry into a no-op: no diff built on
/// stale state is ever applied, on any node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_build_by_a_deposed_leader_never_applies() {
    let c = cluster(3).await;
    let mut groups: HashMap<NodeId, Arc<Group<Ledger>>> = HashMap::new();
    let engines: Vec<(NodeId, Arc<Engine>)> = c
        .net
        .engines
        .read()
        .unwrap()
        .iter()
        .map(|(id, e)| (*id, Arc::clone(e)))
        .collect();
    for (id, engine) in engines {
        let g = engine.start_group(2, Ledger::default()).await.unwrap();
        let _prev = groups.insert(id, g);
    }
    let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
    groups[&1].initialize(voters).await.unwrap();

    increment(&groups, &BTreeSet::new()).await;
    let base = groups
        .values()
        .map(|g| g.status().last_log)
        .max()
        .unwrap()
        .unwrap();
    for g in groups.values() {
        assert!(g.wait_applied(base, Duration::from_secs(5)).await);
    }
    let old = groups
        .values()
        .find(|g| g.status().is_leader)
        .unwrap()
        .node_id();
    let (keeps, cut) = {
        let others: Vec<NodeId> = (1..=3).filter(|i| *i != old).collect();
        (others[0], others[1])
    };
    let conflicts_before = groups[&keeps].read_local(|m, _| m.conflicts);

    // The leader loses its majority: `cut` is gone, and `keeps` receives the
    // leader's entries but the leader never hears back.
    let _ = c.net.down.lock().unwrap().insert(cut);
    let _ = c.net.deaf.lock().unwrap().insert(old);
    let leader = Arc::clone(&groups[&old]);
    let unbuilt = tokio::spawn(async move {
        leader
            .write(b"add:5".to_vec(), calimero_log::testing::soon())
            .await
    });
    wait_for("the write to reach the follower", || {
        groups[&keeps].status().last_log >= Some(base + 1)
    })
    .await;

    // Built on the counter before `add:5`, which the leader has not applied.
    let leader = Arc::clone(&groups[&old]);
    let built = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw = Arc::clone(&built);
    let stale = tokio::spawn(async move {
        leader
            .propose(
                |m, _| {
                    saw.store(true, std::sync::atomic::Ordering::SeqCst);
                    Proposal::Append(format!("set:{}:{}", m.last, m.value + 1).into_bytes())
                },
                calimero_log::testing::soon(),
            )
            .await
    });
    wait_for("the stale entry to reach the follower", || {
        groups[&keeps].status().last_log >= Some(base + 2)
    })
    .await;
    assert!(
        built.load(std::sync::atomic::Ordering::SeqCst),
        "the leader built without a leadership round"
    );
    assert_eq!(groups[&old].applied(), base, "it built on stale state");

    // The old leader goes; `keeps`, holding both entries, is elected and
    // commits them.
    let _ = c.net.down.lock().unwrap().insert(old);
    let _ = c.net.deaf.lock().unwrap().remove(&old);
    let _ = c.net.down.lock().unwrap().remove(&cut);
    for id in [keeps, cut] {
        assert!(
            groups[&id]
                .wait_applied(base + 2, Duration::from_secs(10))
                .await
        );
        let (value, conflicts) = groups[&id].read_local(|m, _| (m.value, m.conflicts));
        assert_eq!(value, 1 + 5, "the stale set did not overwrite add:5");
        assert_eq!(conflicts, conflicts_before + 1, "it applied as a no-op");
    }

    // The old leader comes back and agrees; whatever its proposal answered,
    // it was not a set that applied.
    let _ = c.net.down.lock().unwrap().remove(&old);
    increment(&groups, &BTreeSet::new()).await;
    let last = groups[&keeps].status().last_log.unwrap();
    for g in groups.values() {
        assert!(g.wait_applied(last, Duration::from_secs(10)).await);
        assert_eq!(g.read_local(|m, _| m.value), 7);
    }
    if let Ok(Ok(Ok(p))) = tokio::time::timeout(Duration::from_secs(5), stale).await {
        assert_eq!(p.output, b"conflict");
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), unbuilt).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restarts_from_disk() {
    let mut c = cluster(3).await;
    let mut last = 0;
    for i in 0..30 {
        last = put(&c, &format!("k{i}"), &i.to_string()).await;
    }
    for g in c.groups.values() {
        assert!(g.wait_applied(last, Duration::from_secs(5)).await);
    }
    // Restart node 3 from its files.
    let engine = c.net.engines.write().unwrap().remove(&3).unwrap();
    engine.shutdown().await;
    drop(engine);
    let _ = c.groups.remove(&3);
    let dir = c.dirs.remove(2);
    store_free(&dir).await;
    let (_e, g) = start_node(&c.net, 3, &dir).await;
    assert!(g.wait_applied(last, Duration::from_secs(10)).await);
    assert_eq!(get(&g, "k29").as_deref(), Some("29"));
    assert_eq!(get(&g, "k0").as_deref(), Some("0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_node_catches_up_and_becomes_voter() {
    let mut c = cluster(3).await;
    let mut last = 0;
    for i in 0..50 {
        last = put(&c, &format!("k{i}"), &i.to_string()).await;
    }
    let dir = tempfile::tempdir().unwrap();
    let (_e, g4) = start_node(&c.net, 4, &dir).await;
    let lid = leader(&c).await;
    c.groups[&lid]
        .add_learner(4, "node-4".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    assert!(g4.wait_applied(last, Duration::from_secs(10)).await);
    assert_eq!(get(&g4, "k49").as_deref(), Some("49"));
    // Swap node 1 out for node 4.
    let voters: BTreeSet<NodeId> = [2, 3, 4].into_iter().collect();
    let lid = leader(&c).await;
    c.groups[&lid]
        .change_voters(voters.clone(), calimero_log::testing::soon())
        .await
        .unwrap();
    let _ = c.groups.insert(4, Arc::clone(&g4));
    // The new node learns the membership a moment after the leader commits it.
    let mut seen = BTreeSet::new();
    for _ in 0..50 {
        seen = g4.status().voters.iter().copied().collect();
        if seen == voters {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(seen, voters);
    c.dirs.push(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voter_change_under_way_names_the_old_and_the_new_voters() {
    let mut c = cluster(3).await;
    let _index = put(&c, "a", "1").await;
    let old: BTreeSet<NodeId> = [1, 2, 3].into();
    let lid = leader(&c).await;
    assert_eq!(c.groups[&lid].voter_sets(), std::slice::from_ref(&old));
    for id in 4..=6 {
        let dir = tempfile::tempdir().unwrap();
        let (_e, _g) = start_node(&c.net, id, &dir).await;
        c.dirs.push(dir);
        c.groups[&lid]
            .add_learner(id, format!("node-{id}"), calimero_log::testing::soon())
            .await
            .unwrap();
    }
    // Two of the new voters are gone: the change cannot commit and stays under way.
    c.net.down.lock().unwrap().extend([5, 6]);
    let new: BTreeSet<NodeId> = [4, 5, 6].into();
    let within = tokio::time::Instant::now() + Duration::from_secs(1);
    let change = c.groups[&lid].change_voters(new.clone(), within).await;
    assert!(change.is_err());
    assert_eq!(c.groups[&lid].voter_sets(), [old, new]);
}

/// A copy asked to wait for a leader stands for no election until the newest wait is over, or it
/// heard one; then it stands as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_waits_for_a_leader_stands_again_once_it_heard_one_or_the_time_is_over() {
    let c = cluster(3).await;
    let _index = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let id = (1..=3).find(|id| *id != lid).unwrap();
    let g = Arc::clone(&c.groups[&id]);
    let cut = |on: bool| {
        let mut down = c.net.down.lock().unwrap();
        let _changed = if on {
            down.insert(id)
        } else {
            down.remove(&id)
        };
    };
    let stands = async || {
        let term = g.status().term;
        wait_for("it stands for election", || g.status().term > term).await;
    };
    cut(true);
    stands().await;
    assert!(g.wait_for_leader(Duration::from_millis(300)).await.unwrap());
    assert!(g.wait_for_leader(Duration::from_secs(4)).await.unwrap());
    let asked = tokio::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let term = g.status().term;
    while asked.elapsed() < Duration::from_millis(config().election_max_ms * 3) {
        let now = g.status().term;
        assert!(now == term || asked.elapsed() > Duration::from_secs(4));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stands().await;

    assert!(g.wait_for_leader(Duration::from_secs(60)).await.unwrap());
    cut(false);
    wait_for("it hears the leader", || g.status().leader.is_some()).await;
    cut(true);
    stands().await;
}

/// A group's one voter never waits for a leader: it holds the only copy, also before it leads
/// again after a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_one_voter_of_a_group_waits_for_no_leader() {
    let mut c = cluster(1).await;
    let _index = put(&c, "a", "1").await;
    let g = c.groups.remove(&1).unwrap();
    assert!(!g.wait_for_leader(Duration::from_secs(60)).await.unwrap());
    drop(g);
    let engine = c.net.engines.write().unwrap().remove(&1).unwrap();
    engine.shutdown().await;
    drop(engine);
    store_free(&c.dirs[0]).await;
    let (_e, g) = start_node(&c.net, 1, &c.dirs[0]).await;
    assert!(!g.wait_for_leader(Duration::from_secs(60)).await.unwrap());
    wait_for("it leads again", || g.status().is_leader).await;
}

/// A change that keeps the voters it drops as learners tells each that it votes no more, one that
/// is down too once it is back. The leader it drops leads no more and is no member.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voter_a_change_drops_learns_that_it_votes_no_more() {
    let mut c = cluster(4).await;
    let _index = put(&c, "a", "1").await;
    let dir = tempfile::tempdir().unwrap();
    let (_e, g5) = start_node(&c.net, 5, &dir).await;
    let lid = leader(&c).await;
    let g = Arc::clone(&c.groups[&lid]);
    g.add_learner(5, "node-5".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    let _none = c.groups.insert(5, g5);
    c.dirs.push(dir);
    let others: Vec<NodeId> = (1..=4).filter(|id| *id != lid).collect();
    let (dropped, down) = (others[0], others[1]);
    let voters = BTreeSet::from([others[2], 5]);
    let _new = c.net.down.lock().unwrap().insert(down);
    let held = (g.hold_proposals(calimero_log::testing::soon()).await).unwrap();
    let _held = (g.change_voters_held(held, voters.clone(), calimero_log::testing::soon()))
        .await
        .unwrap();
    wait_for("the dropped leader leads no more", || !g.status().is_leader).await;
    let knows = |id: &NodeId| c.groups[id].counted_voters() == voters;
    wait_for("the dropped voter knows", || knows(&dropped)).await;
    let index = put(&c, "b", "2").await;
    assert!(voters.contains(&leader(&c).await));
    let _was = c.net.down.lock().unwrap().remove(&down);
    wait_for("the one that was down knows", || knows(&down)).await;
    assert!(
        c.groups[&down]
            .wait_applied(index, Duration::from_secs(5))
            .await
    );

    let leads = Arc::clone(&c.groups[&leader(&c).await]);
    let left: BTreeSet<NodeId> = leads.status().learners.into_iter().collect();
    assert_eq!(left, [dropped, down].into());
    leads
        .remove_learners(left, calimero_log::testing::soon())
        .await
        .unwrap();
    assert!(leads.status().learners.is_empty());
}

/// While the removal of a learner is not committed, another one is refused and writes nothing,
/// inside the leader's lease and past it. With its majority back the group has one membership.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_without_a_majority_logs_one_learner_removal() {
    let c = cluster(3).await;
    let _index = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let g = Arc::clone(&c.groups[&lid]);
    let mut kept = Vec::new();
    for id in [4, 5] {
        let dir = tempfile::tempdir().unwrap();
        kept.push((start_node(&c.net, id, &dir).await, dir));
        g.add_learner(id, format!("node-{id}"), calimero_log::testing::soon())
            .await
            .unwrap();
    }
    let followers = (1..=3).filter(|id| *id != lid);
    c.net.down.lock().unwrap().extend(followers);
    let within = |ms| tokio::time::Instant::now() + Duration::from_millis(ms);
    let first = g.remove_learners([4].into(), within(200)).await;
    assert!(matches!(first, Err(WriteError::TimedOut { .. })));
    assert_eq!(g.status().learners, [5]);
    let last = g.status().last_log;
    for _ in 0..2 {
        assert!(g.remove_learners([5].into(), within(200)).await.is_err());
        assert_eq!(g.status().last_log, last);
        assert_eq!(g.status().learners, [5]);
        // Past the lease.
        tokio::time::sleep(Duration::from_millis(config().election_max_ms)).await;
    }

    c.net.down.lock().unwrap().clear();
    let index = put(&c, "b", "2").await;
    for g in c.groups.values() {
        assert!(g.wait_applied(index, Duration::from_secs(5)).await);
    }
    let agreed = || {
        let all: BTreeSet<_> = (c.groups.values()).map(|g| g.status().learners).collect();
        all.len() == 1
    };
    wait_for("one membership", agreed).await;
    let asked = tokio::time::Instant::now();
    while let Err(e) = c.groups[&leader(&c).await]
        .remove_learners([5].into(), calimero_log::testing::soon())
        .await
    {
        assert!(asked.elapsed() < Duration::from_secs(10), "{e}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    wait_for("learner 5 is out everywhere", || {
        agreed() && !g.status().learners.contains(&5)
    })
    .await;
}

/// A learner removed from a group is sent no more entries, and a voter cannot be removed as one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_learner_gets_no_more_entries() {
    let c = cluster(3).await;
    let first = put(&c, "a", "1").await;
    let dir = tempfile::tempdir().unwrap();
    let (_e, g4) = start_node(&c.net, 4, &dir).await;
    let lid = leader(&c).await;
    c.groups[&lid]
        .add_learner(4, "node-4".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    assert!(g4.wait_applied(first, Duration::from_secs(10)).await);

    let lid = leader(&c).await;
    assert!(
        c.groups[&lid]
            .remove_learners([lid].into_iter().collect(), calimero_log::testing::soon())
            .await
            .is_err(),
        "a voter is not removed as a learner"
    );
    c.groups[&lid]
        .remove_learners([4].into_iter().collect(), calimero_log::testing::soon())
        .await
        .unwrap();
    assert!(!c.groups[&lid].status().learners.contains(&4));
    let at_removal = g4.applied();
    let later = put(&c, "b", "2").await;
    for g in c.groups.values() {
        assert!(g.wait_applied(later, Duration::from_secs(5)).await);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        g4.applied() < later,
        "the removed learner applied {} of {later}",
        g4.applied()
    );
    assert!(g4.applied() >= at_removal);
}

/// Have the leader of term 1, node 1, append `entries`, a group's first, to group 1 on `engine`,
/// committed through index `committed`.
async fn append_first(engine: &Engine, entries: Vec<Entry>, committed: u64) {
    let answer = engine.handle_rpc(
        1,
        RpcRequest::Append(AppendEntriesRequest {
            vote: Vote::new_committed(1, 1),
            prev_log_id: None,
            leader_commit: Some(entry(1, committed, None).log_id),
            entries,
        }),
    );
    let answer = answer.await;
    assert!(matches!(answer, RpcResponse::Append(Ok(_))), "{answer:?}");
}

/// The last entry of `group`'s log, as its core holds it.
async fn last_log(group: &Group<Kv>) -> Option<u64> {
    let raft = group.raft();
    let last = raft.with_raft_state(|st| st.log_ids.last().map(|id| id.index));
    last.await.unwrap()
}

/// A removal that spares a voter keeps the group's data while the newest membership or the
/// committed one counts this node, and the group starts again from its log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_that_counts_this_nodes_vote_keeps_its_data() {
    let without: BTreeSet<NodeId> = [1, 2].into();
    let with: BTreeSet<NodeId> = [1, 2, 3].into();
    let voted_in = vec![without.clone(), with.clone()];
    for (what, first, second, committed, kept) in [
        ("voted in, not committed", &without, voted_in, 0, true),
        (
            "voted out, not committed",
            &with,
            vec![without.clone()],
            0,
            true,
        ),
        ("voted out", &with, vec![without.clone()], 1, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _group) = start_node(&Arc::new(Net::default()), 3, &dir).await;
        let log = vec![members(1, 0, vec![first.clone()]), members(1, 1, second)];
        append_first(&engine, log, committed).await;

        let removed = engine.remove_group_unless_voter(1).await.unwrap();
        assert_eq!(removed, !kept, "{what}");
        assert!(!engine.hosts(1), "{what}: it stopped");
        let again = engine.start_group(1, Kv::default()).await.unwrap();
        assert_eq!(last_log(&again).await, kept.then_some(1), "{what}");
    }
}

/// The time without a leader runs from when the group lost it, not from the first look.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_time_without_a_leader_runs_unwatched_until_counted_anew() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, group) = start_node(&Arc::new(Net::default()), 3, &dir).await;
    append_first(&engine, vec![members(1, 0, vec![[1, 2, 3].into()])], 0).await;
    // Before it has a leader the group has none either.
    wait_for("a leader", || group.metrics().current_leader.is_some()).await;
    wait_for("no leader", || group.metrics().current_leader.is_none()).await;
    let without = Duration::from_millis(300);
    tokio::time::sleep(without).await;
    // The group may see the loss a little after this test does.
    assert!(group.leaderless_for() >= without / 2);
    group.count_leaderless_anew();
    assert!(group.leaderless_for() < without / 2);
}

/// A removal that fails part way leaves a group that syncs before it starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_whose_removal_failed_is_synced_before_it_starts_again() {
    for spares_a_voter in [true, false] {
        synced_after_a_failed_removal(spares_a_voter).await;
    }
}

async fn synced_after_a_failed_removal(spares_a_voter: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _group) = start_node(&Arc::new(Net::default()), 3, &dir).await;
    let voted_out = members(1, 1, vec![[1, 2].into()]);
    let log = vec![members(1, 0, vec![[1, 2, 3].into()]), voted_out];
    append_first(&engine, log, 1).await;
    let snapshots = dir.path().join("snapshots");
    std::fs::remove_dir_all(&snapshots).unwrap();
    let removed = if spares_a_voter {
        engine.remove_group_unless_voter(1).await.map(drop)
    } else {
        engine.remove_group(1).await
    };
    assert!(removed.is_err());
    std::fs::create_dir(&snapshots).unwrap();

    calimero_log::testing::fail_syncs(dir.path());
    let started = engine.start_group(1, Kv::default()).await;
    assert!(started.is_err(), "it started without a sync");
    calimero_log::testing::heal_syncs(dir.path());
    let _again = engine.start_group(1, Kv::default()).await.unwrap();
}

/// A group that does not run here cannot be asked whether it counts this node's vote: a removal
/// that spares a voter leaves its data, as one that comes second does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_removal_that_spares_a_voter_keeps_its_data() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _group) = start_node(&Arc::new(Net::default()), 3, &dir).await;
    append_first(&engine, vec![members(1, 0, vec![[1, 2, 3].into()])], 0).await;
    for _ in 0..2 {
        assert!(!engine.remove_group_unless_voter(1).await.unwrap());
    }
    let again = engine.start_group(1, Kv::default()).await.unwrap();
    assert_eq!(last_log(&again).await, Some(0));
}

/// An apply still waiting as its group is stopped and kept writes nothing: the entry is applied
/// once, by the group started again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apply_under_way_as_a_group_is_kept_is_left_to_its_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = DiskCluster {
        net: Arc::default(),
        dirs: HashMap::new(),
        groups: HashMap::new(),
        applies: HashMap::new(),
        skewed: BTreeSet::new(),
        config: config(),
    };
    let path = dir.path().to_owned();
    let _group = c.start_node(3, dir).await;
    let engine = Arc::clone(&c.net.engines.read().unwrap()[&3]);
    calimero_log::testing::hold_apply(&path, 1);
    let first = members(1, 0, vec![[1, 2, 3].into()]);
    let write = entry(1, 1, Some(b"a=1".to_vec()));
    append_first(&engine, vec![first, write], 1).await;
    wait_for("an apply to wait", || {
        calimero_log::testing::apply_waiting(&path, 1)
    })
    .await;
    assert!(!engine.remove_group_unless_voter(1).await.unwrap());
    calimero_log::testing::release_apply(&path, 1);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(c.applies[&3].lock().unwrap().is_empty());

    let applies = Arc::default();
    let machine = DiskKv {
        state: None,
        applies: Arc::clone(&applies),
        skew: false,
    };
    let again = engine.start_group(1, machine).await.unwrap();
    assert!(again.wait_applied(1, Duration::from_secs(10)).await);
    assert_eq!(*applies.lock().unwrap(), [1]);
}

/// The store keeps rows as they are, on the TD's encrypted data disk (store formats 2 and 3); what
/// leaves that disk, a snapshot file, is sealed: no row's key or value is in it in the clear.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snapshot_files_hold_no_plaintext() {
    let c = cluster(3).await;
    let index = put(&c, "needle", "plaintext-secret-value").await;
    for g in c.groups.values() {
        assert!(g.wait_applied(index, Duration::from_secs(5)).await);
    }
    // Held: a replica that follows keeps no file longer than someone reads it.
    let mut held = Vec::new();
    for g in c.groups.values() {
        held.push(g.sealed_snapshot(Duration::from_secs(10)).await.unwrap());
    }
    for dir in &c.dirs {
        let snapshots = dir.path().join("snapshots");
        assert!(
            std::fs::read_dir(&snapshots).unwrap().next().is_some(),
            "a snapshot file was written"
        );
        let hay = all_bytes(&snapshots);
        assert!(!hay.contains("plaintext-secret-value"));
        assert!(!hay.contains("needle"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_entries_are_refused_and_blobs_round_trip() {
    let c = cluster(3).await;
    let id = leader(&c).await;
    let big = vec![b'x'; calimero_log::MAX_ENTRY_BYTES + 1];
    assert!(matches!(
        c.groups[&id]
            .write(big, calimero_log::testing::soon())
            .await,
        Err(WriteError::TooLarge { .. })
    ));
    // Replication is unaffected.
    let index = put(&c, "after", "1").await;
    for g in c.groups.values() {
        assert!(g.wait_applied(index, Duration::from_secs(5)).await);
    }

    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(
        9,
        dir.path(),
        &KEY,
        Arc::new(Wire(Arc::clone(&c.net), 9)),
        config(),
    )
    .unwrap();
    engine.put_blob("b1", b"blob-plaintext-marker").unwrap();
    assert_eq!(
        engine.get_blob("b1").unwrap().as_deref(),
        Some(&b"blob-plaintext-marker"[..])
    );
    assert!(engine.get_blob("b2").unwrap().is_none());
}

/// Every file under `dir`, as one lossy string.
fn all_bytes(dir: &std::path::Path) -> String {
    let mut out = String::new();
    for entry in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            out.push_str(&all_bytes(&path));
        } else if let Ok(bytes) = std::fs::read(&path) {
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    out
}

/// A key-value machine whose state is the group's durable state: it holds
/// nothing in memory, and records the index of every entry it applies.
struct DiskKv {
    state: Option<GroupState>,
    applies: Arc<Mutex<Vec<u64>>>,
    /// Applies differently from every other replica (writes `value!`): what a
    /// replica that misread a row, or skipped an entry, would hold.
    skew: bool,
}

impl DiskKv {
    fn get(&self, key: &str) -> Option<String> {
        let v = self.state.as_ref()?.get_hidden(b'k', key.as_bytes())?;
        Some(String::from_utf8(v).unwrap())
    }
}

impl Machine for DiskKv {
    fn attach(&mut self, state: GroupState) {
        self.state = Some(state);
    }

    fn apply(&mut self, index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
        self.applies.lock().unwrap().push(index);
        let s = String::from_utf8_lossy(command);
        let (k, v) = s.split_once('=').unwrap_or((&s, ""));
        let prev = state.get_hidden(b'k', k.as_bytes()).unwrap_or_default();
        let v = if self.skew {
            format!("{v}!")
        } else {
            v.to_owned()
        };
        state.put_hidden(b'k', k.as_bytes(), v.as_bytes());
        prev
    }

    fn restore(&mut self, data: &[u8]) -> eyre::Result<()> {
        assert!(
            data.is_empty(),
            "a disk machine restores from its own state"
        );
        Ok(())
    }
}

struct DiskCluster {
    net: Arc<Net>,
    dirs: HashMap<NodeId, tempfile::TempDir>,
    groups: HashMap<NodeId, Arc<Group<DiskKv>>>,
    applies: HashMap<NodeId, Arc<Mutex<Vec<u64>>>>,
    /// Nodes whose machine applies with `skew`.
    skewed: BTreeSet<NodeId>,
    config: Config,
}

impl DiskCluster {
    async fn start_node(&mut self, id: NodeId, dir: tempfile::TempDir) -> Arc<Group<DiskKv>> {
        let engine = Engine::open(
            id,
            dir.path(),
            &KEY,
            Arc::new(Wire(Arc::clone(&self.net), id)),
            self.config.clone(),
        )
        .unwrap();
        let applies = Arc::new(Mutex::new(Vec::new()));
        let group = engine
            .start_group(
                1,
                DiskKv {
                    state: None,
                    applies: Arc::clone(&applies),
                    skew: self.skewed.contains(&id),
                },
            )
            .await
            .unwrap();
        let _prev = self
            .net
            .engines
            .write()
            .unwrap()
            .insert(id, Arc::clone(&engine));
        let _prev = self.dirs.insert(id, dir);
        let _prev = self.groups.insert(id, Arc::clone(&group));
        let _prev = self.applies.insert(id, applies);
        group
    }

    /// Group 2 started on node `id`.
    async fn join_group_2(&self, id: NodeId) -> Arc<Group<DiskKv>> {
        let engine = Arc::clone(&self.net.engines.read().unwrap()[&id]);
        let machine = DiskKv {
            state: None,
            applies: Arc::default(),
            skew: false,
        };
        engine.start_group(2, machine).await.unwrap()
    }

    async fn new(n: u64) -> Self {
        Self::with(n, &[], config()).await
    }

    /// A cluster whose nodes `skewed` apply differently from the others.
    async fn skewed(n: u64, skewed: &[NodeId]) -> Self {
        Self::with(n, skewed, config()).await
    }

    async fn with(n: u64, skewed: &[NodeId], config: Config) -> Self {
        let mut c = Self {
            net: Arc::new(Net::default()),
            dirs: HashMap::new(),
            groups: HashMap::new(),
            applies: HashMap::new(),
            skewed: skewed.iter().copied().collect(),
            config,
        };
        for id in 1..=n {
            let _g = c.start_node(id, tempfile::tempdir().unwrap()).await;
        }
        let voters: BTreeMap<NodeId, String> = (1..=n).map(|i| (i, format!("node-{i}"))).collect();
        c.groups[&1].initialize(voters).await.unwrap();
        c
    }

    async fn leader(&self) -> NodeId {
        for _ in 0..100 {
            for g in self.groups.values() {
                if g.status().is_leader {
                    return g.node_id();
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no leader");
    }

    async fn put(&self, key: &str, value: &str) -> u64 {
        for _ in 0..50 {
            let id = self.leader().await;
            let cmd = format!("{key}={value}").into_bytes();
            match self.groups[&id]
                .propose(
                    |_m, _applied| Proposal::Append(cmd.clone()),
                    calimero_log::testing::soon(),
                )
                .await
            {
                Ok(p) => return p.index,
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
        panic!("write never succeeded");
    }

    /// Stop a node; its files are handed back.
    async fn stop(&mut self, id: NodeId) -> tempfile::TempDir {
        let engine = self.net.engines.write().unwrap().remove(&id).unwrap();
        engine.shutdown().await;
        drop(engine);
        let _ = self.groups.remove(&id);
        let dir = self.dirs.remove(&id).unwrap();
        store_free(&dir).await;
        dir
    }

    async fn restart(&mut self, id: NodeId) -> Arc<Group<DiskKv>> {
        let dir = self.stop(id).await;
        self.start_node(id, dir).await
    }
}

/// A state row a replica could not read during an apply read
/// as absent, and the replica applied the entry anyway, answering (and writing)
/// differently from the others. The read fault now fails the batch, so that
/// replica stops on the entry instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_row_a_replica_cannot_read_stops_it_rather_than_applying_differently() {
    let c = DiskCluster::new(3).await;
    let first = c.put("a", "1").await;
    for g in c.groups.values() {
        assert!(g.wait_applied(first, Duration::from_secs(5)).await);
    }
    let leader = c.leader().await;
    let faulty = (1..=3).find(|id| *id != leader).unwrap();
    calimero_log::testing::fail_state_reads(c.dirs[&faulty].path(), 1);
    let second = c.put("a", "2").await;
    for (id, g) in &c.groups {
        if *id != faulty {
            assert!(g.wait_applied(second, Duration::from_secs(5)).await);
        }
    }
    let applied_anyway = c.groups[&faulty]
        .wait_applied(second, Duration::from_secs(2))
        .await;
    calimero_log::testing::heal_state_reads(c.dirs[&faulty].path(), 1);
    assert!(
        !applied_anyway,
        "the replica applied an entry over a row it could not read"
    );
}

/// A machine whose `restore`, a step of the group's open, waits for `go`.
struct SlowToOpen {
    open: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
    go: Arc<AtomicBool>,
}

impl Machine for SlowToOpen {
    fn apply(&mut self, _index: u64, _command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        Vec::new()
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        let open = self.open.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        self.most
            .fetch_max(open, std::sync::atomic::Ordering::SeqCst);
        while !self.go.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.open.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

struct Released(Arc<AtomicBool>);

impl Drop for Released {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// An open whose caller went away still runs, and may write rows: neither another open of the
/// group nor its removal runs beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_abandoned_open_ends_before_the_group_is_opened_or_removed() {
    let dir = tempfile::tempdir().unwrap();
    let wire = Arc::new(Wire(Arc::new(Net::default()), 1));
    let engine = Engine::open(1, dir.path(), &KEY, wire, config()).unwrap();
    let (open, most, go) = (Arc::default(), Arc::default(), Arc::default());
    let machine = || SlowToOpen {
        open: Arc::clone(&open),
        most: Arc::clone(&most),
        go: Arc::clone(&go),
    };
    // A failure lets the opens end too: the runtime waits for them.
    let _ends = Released(Arc::clone(&go));
    let soon = Duration::from_millis(200);
    for _ in 0..2 {
        let abandoned = tokio::time::timeout(soon, engine.start_group(1, machine())).await;
        assert!(abandoned.is_err());
    }
    assert_eq!(
        most.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "two opens at once"
    );
    let removal = tokio::time::timeout(soon, engine.remove_group(1)).await;
    assert!(removal.is_err(), "removed under an open");

    go.store(true, std::sync::atomic::Ordering::SeqCst);
    let both = tokio::join!(
        engine.start_group(1, machine()),
        engine.start_group(1, machine())
    );
    assert!(both.0.is_ok() != both.1.is_ok(), "one of two starts runs");
    assert_eq!(most.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// A stopped node's stored commit index (group 1).
fn commit_record(dir: &tempfile::TempDir) -> Option<LogId> {
    let db = Db::open(dir.path(), &KEY).unwrap();
    db.get_meta::<Option<LogId>>(1, "committed")
        .unwrap()
        .flatten()
}

/// Replace a stopped node's stored commit index (group 1), as a crash that
/// lost the unsynced write (`None`) or kept an older one would leave it.
fn set_commit_record(dir: &tempfile::TempDir, record: Option<LogId>) {
    let db = Db::open(dir.path(), &KEY).unwrap();
    db.put_meta(1, "committed", &record).unwrap();
}

/// `save_committed` writes the commit index unsynced, on the argument that a
/// node which loses it learns it again. A crash can lose that record or leave
/// an older one: a node restarted so must catch up to the same state and the
/// same commit index, applying every entry once, none twice and none skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_or_older_commit_index_is_learned_again() {
    let mut c = DiskCluster::new(3).await;
    let mut keys = Vec::new();
    let mut last = 0;
    for i in 0..10 {
        let key = format!("k{i}");
        last = c.put(&key, &key).await;
        keys.push(key);
    }
    assert!(
        c.groups[&3]
            .wait_applied(last, Duration::from_secs(5))
            .await
    );
    let older = c.groups[&3].metrics().last_applied.unwrap();
    for i in 10..30 {
        let key = format!("k{i}");
        last = c.put(&key, &key).await;
        keys.push(key);
    }
    // The record rolled back to an older index, then lost.
    for (round, record) in [Some(older), None].into_iter().enumerate() {
        for g in c.groups.values() {
            assert!(g.wait_applied(last, Duration::from_secs(5)).await);
        }
        let dir = c.stop(3).await;
        let stored = commit_record(&dir);
        assert!(
            stored.map(|l| l.index) >= Some(last),
            "round {round}: the store held commit index {stored:?}, behind {last}"
        );
        set_commit_record(&dir, record);
        // The others commit more while it is down.
        let mut expected = Vec::new();
        for i in 0..10 {
            let key = format!("r{round}-{i}");
            last = c.put(&key, &key).await;
            expected.push(last);
            keys.push(key);
        }
        let g = c.start_node(3, dir).await;
        assert!(g.wait_applied(last, Duration::from_secs(10)).await);
        // Each entry it lacked applied once, in order; nothing it had
        // applied before the restart applied again.
        assert_eq!(
            *c.applies[&3].lock().unwrap(),
            expected,
            "round {round}: entries applied after the restart"
        );
        let leader = c.leader().await;
        wait_for("the restarted node to agree with the leader", || {
            let ours = g.metrics().last_applied;
            ours == c.groups[&leader].metrics().last_applied
        })
        .await;
        for key in &keys {
            assert_eq!(
                g.read_local(|m, _| m.get(key)).as_deref(),
                Some(key.as_str()),
                "round {round}: {key}"
            );
        }
    }
    // The commit index it learned again reached its store.
    let dir = c.stop(3).await;
    let stored = commit_record(&dir);
    assert!(
        stored.map(|l| l.index) >= Some(last),
        "{stored:?} behind {last}"
    );
}

async fn start_ledger(net: &Arc<Net>, id: NodeId, dir: &tempfile::TempDir) -> Arc<Group<Ledger>> {
    let engine = Engine::open(
        id,
        dir.path(),
        &KEY,
        Arc::new(Wire(Arc::clone(net), id)),
        config(),
    )
    .unwrap();
    let group = engine.start_group(1, Ledger::default()).await.unwrap();
    let _prev = net.engines.write().unwrap().insert(id, engine);
    group
}

/// Append `add:1` on whichever running node leads.
async fn add_one(groups: &HashMap<NodeId, Arc<Group<Ledger>>>) -> u64 {
    for _ in 0..100 {
        if let Some(g) = groups.values().find(|g| g.status().is_leader) {
            if let Ok(p) = g
                .propose(
                    |_, _| Proposal::Append(b"add:1".to_vec()),
                    calimero_log::testing::soon(),
                )
                .await
            {
                return p.index;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the add never applied");
}

/// The same for an in-memory machine (the system group's kind): it restarts
/// from its last checkpoint and replays its own log up to the commit index
/// it stored, then learns the rest. With that record older than what it had
/// applied, or lost, no entry may apply twice or be skipped; `add` is not
/// idempotent, so either would show in the value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_in_memory_machine_applies_each_entry_once_after_losing_its_commit_index() {
    let net = Arc::new(Net::default());
    let mut dirs = HashMap::new();
    let mut groups = HashMap::new();
    for id in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let _prev = groups.insert(id, start_ledger(&net, id, &dir).await);
        let _prev = dirs.insert(id, dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
    groups[&1].initialize(voters).await.unwrap();
    let mut adds = 0;
    let mut last = 0;
    for _ in 0..45 {
        last = add_one(&groups).await;
        adds += 1;
    }
    for round in 0..2 {
        // A follower, so no write is lost with it.
        let leader = loop {
            if let Some(g) = groups.values().find(|g| g.status().is_leader) {
                break g.node_id();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let id = (1..=3).find(|i| *i != leader).unwrap();
        assert!(groups[&id].wait_applied(last, Duration::from_secs(5)).await);
        // Past its last checkpoint (one per 20 entries), behind what it applies next.
        let older = groups[&id].metrics().last_applied;
        for _ in 0..5 {
            last = add_one(&groups).await;
            adds += 1;
        }
        assert!(groups[&id].wait_applied(last, Duration::from_secs(5)).await);
        let engine = net.engines.write().unwrap().remove(&id).unwrap();
        engine.shutdown().await;
        drop(engine);
        let _ = groups.remove(&id);
        store_free(&dirs[&id]).await;
        set_commit_record(&dirs[&id], if round == 0 { older } else { None });
        for _ in 0..10 {
            last = add_one(&groups).await;
            adds += 1;
        }
        let _prev = groups.insert(id, start_ledger(&net, id, &dirs[&id]).await);
        for (n, g) in &groups {
            assert!(g.wait_applied(last, Duration::from_secs(10)).await);
            assert_eq!(
                g.read_local(|m, _| m.value),
                adds,
                "round {round}: node {n} applied an entry twice or skipped one"
            );
        }
    }
}

/// Regression for "state machines live in memory": a disk machine resumes
/// where it stopped. Nothing it had applied is applied again on restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_disk_machine_restarts_without_replaying_the_log() {
    let mut c = DiskCluster::new(3).await;
    let mut last = 0;
    for i in 0..30 {
        last = c.put(&format!("k{i}"), &i.to_string()).await;
    }
    for g in c.groups.values() {
        assert!(g.wait_applied(last, Duration::from_secs(5)).await);
    }
    let g = c.restart(3).await;
    assert!(g.wait_applied(last, Duration::from_secs(10)).await);
    // Nothing up to `last` ran again: the state and its applied index were
    // committed together.
    assert_eq!(c.applies[&3].lock().unwrap().len(), 0);
    assert_eq!(g.read_local(|m, _| m.get("k29")).as_deref(), Some("29"));
    assert_eq!(g.read_local(|m, _| m.get("k0")).as_deref(), Some("0"));
    // And it keeps applying.
    let index = c.put("after", "restart").await;
    assert!(g.wait_applied(index, Duration::from_secs(5)).await);
    assert_eq!(
        g.read_local(|m, _| m.get("after")).as_deref(),
        Some("restart")
    );
}

/// A state many snapshot chunks and frames large reaches a new node through a
/// streamed snapshot, and survives that node's restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_big_state_streams_to_a_new_node() {
    let mut c = DiskCluster::new(3).await;
    // ~6 MiB of state: six snapshot chunks, several frames. Written as 600
    // values of 10 KiB rather than 3000 of 2 KiB: the same bytes in a fifth of
    // the Raft rounds, which is where this test spends its time.
    let value = "v".repeat(10 * 1024);
    let mut last = 0;
    for i in 0..600 {
        last = c.put(&format!("key-{i:05}"), &value).await;
    }
    let lid = c.leader().await;
    assert!(
        c.groups[&lid]
            .wait_applied(last, Duration::from_secs(10))
            .await
    );
    // Snapshot and purge, so the new node can only catch up from the snapshot.
    for g in c.groups.values() {
        g.snapshot_now().await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let g4 = c.start_node(4, tempfile::tempdir().unwrap()).await;
    let lid = c.leader().await;
    c.groups[&lid]
        .add_learner(4, "node-4".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    assert!(g4.wait_applied(last, Duration::from_secs(30)).await);
    // It installed a snapshot rather than replaying 600 entries.
    assert!(c.applies[&4].lock().unwrap().len() < 600);
    for i in [0, 234, 599] {
        assert_eq!(
            g4.read_local(|m, _| m.get(&format!("key-{i:05}")))
                .as_deref(),
            Some(value.as_str())
        );
    }
    drop(g4);
    let g4 = c.restart(4).await;
    assert_eq!(
        g4.read_local(|m, _| m.get("key-00599")).as_deref(),
        Some(value.as_str())
    );
    // The snapshot on disk is sealed too.
    assert!(!all_bytes(c.dirs[&4].path()).contains(&value[..64]));
}

/// A backup (the snapshot file of one group) seeds another group on its sole
/// voter. Once a snapshot covers the entry after it and the log is purged
/// through that entry, replicas added afterwards can only catch up from the
/// snapshot, so they hold the backup's state, and writes go on.
/// A snapshot read as portable rows (hidden rows by the key they hide)
/// seeds a group on a node of another cluster, under another key: every
/// hidden row is hidden again there and reads back as it was written.
#[tokio::test(flavor = "multi_thread")]
async fn portable_rows_seed_a_group_under_another_clusters_key() {
    let c = DiskCluster::new(3).await;
    let mut last = 0;
    for i in 0..30 {
        last = c.put(&format!("k{i}"), &i.to_string()).await;
    }
    let lid = c.leader().await;
    assert!(
        c.groups[&lid]
            .wait_applied(last, Duration::from_secs(5))
            .await
    );
    c.groups[&lid]
        .snapshot_through(last, Duration::from_secs(10))
        .await
        .unwrap();
    let engine = Arc::clone(&c.net.engines.read().unwrap()[&lid]);
    let (_index, snapshot_id, file) = engine.snapshot_file(1).unwrap().unwrap();
    let mut rows = Vec::new();
    let file = std::fs::File::open(&file).unwrap();
    calimero_log::read_snapshot_rows(&KEY, 1, &snapshot_id, file, |row| {
        rows.push(row);
        Ok(())
    })
    .unwrap();
    assert!(rows.iter().any(|r| matches!(
        r,
        PortableRow::Hidden { tag: b'k', key, value } if key == b"k7" && value == b"7"
    )));
    // A key the old cluster never had: no row of it opens there.
    let other = Engine::open(
        9,
        tempfile::tempdir().unwrap().keep().as_path(),
        &[8; 32],
        Arc::new(Wire(Arc::new(Net::default()), 9)),
        config(),
    )
    .unwrap();
    let seed = other
        .start_group(
            4,
            DiskKv {
                state: None,
                applies: Arc::default(),
                skew: false,
            },
        )
        .await
        .unwrap();
    seed.initialize([(9, "node-9".to_owned())].into_iter().collect())
        .await
        .unwrap();
    wait_for("the seed to lead", || seed.status().is_leader).await;
    let written = seed
        .replace_state_rows(|stage| rows.into_iter().try_for_each(stage))
        .unwrap();
    assert!(written >= 30, "{written} rows");
    for i in [0, 7, 29] {
        assert_eq!(
            seed.read_local(|m, _| m.get(&format!("k{i}"))),
            Some(i.to_string())
        );
    }
    // It writes on from there.
    let index = seed
        .propose(
            |_m, _applied| Proposal::Append(b"k7=after".to_vec()),
            calimero_log::testing::soon(),
        )
        .await
        .unwrap()
        .index;
    assert!(seed.wait_applied(index, Duration::from_secs(5)).await);
    assert_eq!(
        seed.read_local(|m, _| m.get("k7")).as_deref(),
        Some("after")
    );
}

/// Node 1 leads group 2 alone with its state replaced by `a=1`; `before` runs on its data
/// directory ahead of the group's start.
async fn replaced_alone(c: &DiskCluster, before: fn(&std::path::Path)) -> Arc<Group<DiskKv>> {
    before(c.dirs[&1].path());
    let seed = c.join_group_2(1).await;
    seed.initialize([(1, "node-1".to_owned())].into_iter().collect())
        .await
        .unwrap();
    wait_for("the seed to lead", || seed.status().is_leader).await;
    let row = PortableRow::Hidden {
        tag: b'k',
        key: b"a".to_vec(),
        value: b"1".to_vec(),
    };
    let _rows = seed.replace_state_rows(|stage| stage(row)).unwrap();
    seed
}

/// A node that joins after a replace gets the replaced state by snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_joins_after_a_replace_holds_the_replaced_state() {
    use calimero_log::testing::{hold_apply, release_apply, soon};
    let c = DiskCluster::new(2).await;
    let seed = replaced_alone(&c, |dir| hold_apply(dir, 2)).await;
    let joined = c.join_group_2(2).await;
    let applies = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        release_apply(c.dirs[&1].path(), 2);
    };
    let (added, ()) = tokio::join!(seed.add_learner(2, "node-2".to_owned(), soon()), applies);
    added.unwrap();
    wait_for("the replaced state on the node that joined", || {
        joined.read_local(|m, _| m.get("a")).as_deref() == Some("1")
    })
    .await;
}

/// Handing a replaced state on ends by one deadline, whichever steps take the time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handing_a_replaced_state_on_ends_by_its_deadline() {
    use calimero_log::testing::{hold_apply, hold_build, release_apply, release_build, BuildPoint};
    let c = DiskCluster::new(1).await;
    let seed = replaced_alone(&c, |dir| {
        hold_apply(dir, 2);
        hold_build(dir, 2, BuildPoint::Read);
    })
    .await;
    let dir = c.dirs[&1].path();
    let began = tokio::time::Instant::now();
    let applies = async {
        tokio::time::sleep(Duration::from_millis(1800)).await;
        release_apply(dir, 2);
    };
    let handing_on = seed.hand_on_replaced(began + Duration::from_secs(2));
    let (done, ()) = tokio::join!(handing_on, applies);
    let took = began.elapsed();
    release_build(dir, 2);
    assert!(done.is_err());
    assert!(took < Duration::from_secs(3), "{took:?}");
}

/// A node that joins a while after a replace starts from the snapshot the group serves by then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_joins_after_a_replace_and_writes_takes_the_served_snapshot() {
    use calimero_log::testing::soon;
    let c = DiskCluster::new(2).await;
    let seed = replaced_alone(&c, |_| ()).await;
    assert!(seed.wait_applied(1, Duration::from_secs(5)).await);
    seed.snapshot_through(1, Duration::from_secs(5))
        .await
        .unwrap();
    let served = || {
        let engine = Arc::clone(&c.net.engines.read().unwrap()[&1]);
        engine.snapshot_file(2).unwrap().map(|(at, id, _)| (at, id))
    };
    let before = served();
    let write = |_: &DiskKv, _| Proposal::Append(b"b=2".to_vec());
    let _written = seed.propose(write, soon()).await.unwrap();
    let joined = c.join_group_2(2).await;
    seed.add_learner(2, "node-2".to_owned(), soon())
        .await
        .unwrap();
    wait_for("both states on the node that joined", || {
        joined.read_local(|m, _| (m.get("a"), m.get("b"))) == (Some("1".into()), Some("2".into()))
    })
    .await;
    assert_eq!(served(), before);
}

/// A restore's seed replaces a new group's state with a backup and snapshots through it; the other
/// replicas must join from that snapshot and hold the backup's keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_backup_seeds_another_group_that_replicas_then_join() {
    let c = DiskCluster::new(3).await;
    let mut last = 0;
    for i in 0..30 {
        last = c.put(&format!("k{i}"), &i.to_string()).await;
    }
    let lid = c.leader().await;
    assert!(
        c.groups[&lid]
            .wait_applied(last, Duration::from_secs(5))
            .await
    );
    c.groups[&lid]
        .snapshot_through(last, Duration::from_secs(10))
        .await
        .unwrap();
    let engine = |id: NodeId| Arc::clone(&c.net.engines.read().unwrap()[&id]);
    let (_index, snapshot_id, file) = engine(lid).snapshot_file(1).unwrap().unwrap();
    let kept = tempfile::tempdir().unwrap();
    let backup = kept.path().join("backup.snap");
    let _bytes = std::fs::copy(&file, &backup).unwrap();
    // Not in the backup.
    let _changed = c.put("k0", "changed").await;

    let disk = || DiskKv {
        state: None,
        applies: Arc::default(),
        skew: false,
    };
    let seed = engine(1).start_group(2, disk()).await.unwrap();
    seed.initialize([(1, "node-1".to_owned())].into_iter().collect())
        .await
        .unwrap();
    wait_for("the seed to lead", || seed.status().is_leader).await;
    // A backup of no rows would only empty the group.
    let none = seed.replace_state_rows(|_stage| Ok(())).unwrap_err();
    assert_eq!(none.to_string(), "the backup holds no state");
    let whole = |_key: &[u8], value| Ok(Some(value));
    let rows = (seed.replace_state(1, &snapshot_id, &backup, whole)).unwrap();
    assert!(rows >= 30, "{rows} rows");
    assert_eq!(seed.read_local(|m, _| m.get("k0")).as_deref(), Some("0"));
    let marker = seed
        .propose(
            |_m, _applied| Proposal::Append(b"restored=yes".to_vec()),
            calimero_log::testing::soon(),
        )
        .await
        .unwrap()
        .index;
    seed.snapshot_through(marker, Duration::from_secs(10))
        .await
        .unwrap();
    seed.purge_log_through(marker, Duration::from_secs(10))
        .await
        .unwrap();

    let mut joined = Vec::new();
    for id in [2, 3] {
        let g = engine(id).start_group(2, disk()).await.unwrap();
        seed.add_learner(id, format!("node-{id}"), calimero_log::testing::soon())
            .await
            .unwrap();
        joined.push(g);
    }
    seed.change_voters(
        [1, 2, 3].into_iter().collect(),
        calimero_log::testing::soon(),
    )
    .await
    .unwrap();
    // A replace now would leave the others on the state before.
    assert!(seed.replace_state(1, &snapshot_id, &backup, whole).is_err());
    let after = seed
        .propose(
            |_m, _applied| Proposal::Append(b"after=1".to_vec()),
            calimero_log::testing::soon(),
        )
        .await
        .unwrap()
        .index;
    for g in &joined {
        assert!(g.wait_applied(after, Duration::from_secs(10)).await);
        assert_eq!(g.read_local(|m, _| m.get("k0")).as_deref(), Some("0"));
        assert_eq!(g.read_local(|m, _| m.get("k29")).as_deref(), Some("29"));
        assert_eq!(
            g.read_local(|m, _| m.get("restored")).as_deref(),
            Some("yes")
        );
        assert_eq!(g.read_local(|m, _| m.get("after")).as_deref(), Some("1"));
    }
    // The group the backup came from is untouched.
    assert_eq!(
        c.groups[&lid].read_local(|m, _| m.get("k0")).as_deref(),
        Some("changed")
    );
}

/// Every replica's digests, once each has applied `index`.
async fn digests_at(c: &DiskCluster, index: u64) -> BTreeMap<NodeId, Digests> {
    let mut out = BTreeMap::new();
    for (id, g) in &c.groups {
        assert!(g.wait_applied(index, Duration::from_secs(10)).await);
        let _prev = out.insert(*id, g.digests().expect("a disk machine has digests"));
    }
    out
}

/// Wait until node `id` says the log is committed up to `end`.
async fn says_committed(c: &DiskCluster, id: NodeId, end: Option<u64>) {
    let g = &c.groups[&id];
    let mut said = None;
    for _ in 0..200 {
        said = g.log_end().await.committed.map(|l| l.index);
        if said == end {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("node {id} says {said:?} is committed, not {end:?}");
}

/// Until it commits an entry of its own term, a leader does not know how far the one before it got.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_leader_a_majority_answers_says_what_is_committed() {
    let mut c = DiskCluster::new(3).await;
    let last = c.put("k", "v").await;
    let _all = digests_at(&c, last).await;
    let old = c.leader().await;
    for (id, g) in &c.groups {
        let end = g.log_end().await;
        assert_eq!(end.last.unwrap().index, last, "node {id}");
        let committed = (*id == old).then_some(last);
        assert_eq!(end.committed.map(|l| l.index), committed, "node {id}");
    }

    let others: Vec<NodeId> = (1..=3).filter(|id| *id != old).collect();
    c.net.down.lock().unwrap().extend(&others);
    says_committed(&c, old, None).await;
    assert!(c.groups[&old].status().is_leader, "it does not know better");
    c.net.down.lock().unwrap().clear();
    says_committed(&c, c.leader().await, Some(last)).await;

    // The next leader's votes and heartbeats are answered, its first entry reaches no one.
    c.net.behind.lock().unwrap().extend(1..=3);
    let old = c.leader().await;
    let _dir = c.stop(old).await;
    let new = c.leader().await;
    let g = Arc::clone(&c.groups[&new]);
    let acked = || {
        g.quorum_ack_age()
            .is_some_and(|age| age < Duration::from_millis(config().election_min_ms) / 2)
    };
    wait_for("a majority answers the new leader", acked).await;
    assert_eq!(g.log_end().await.committed, None);
    c.net.behind.lock().unwrap().clear();
    let first = g.log_end().await.last.unwrap().index;
    says_committed(&c, new, Some(first)).await;
}

/// The voters it asked to vote for another do so at once: they may have, before it hears of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_that_handed_the_lead_on_does_not_say_what_is_committed() {
    let c = DiskCluster::new(3).await;
    let last = c.put("k", "v").await;
    let old = c.leader().await;
    says_committed(&c, old, Some(last)).await;
    // The engine sends no such request here, so the lead stays.
    c.groups[&old].hand_lead_to(old % 3 + 1).await.unwrap();
    assert_eq!(c.groups[&old].log_end().await.committed, None);
    assert!(c.groups[&old].status().is_leader);
}

/// A voter alone is its own majority, whenever it last said so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voter_alone_says_what_is_committed_however_long_it_is_idle() {
    let c = DiskCluster::new(1).await;
    let last = c.put("k", "v").await;
    tokio::time::sleep(Duration::from_millis(config().election_max_ms)).await;
    let committed = c.groups[&1].log_end().await.committed;
    assert_eq!(committed.map(|l| l.index), Some(last));

    c.groups[&1].raft().shutdown().await.unwrap();
    assert_eq!(c.groups[&1].log_end().await, LogEnd::default());
}

/// Replicas that applied the same entries hold the same digest at the same
/// index, however they got there: applying entries in different batches,
/// restarting from disk, taking the digest again from the rows, or installing
/// a snapshot as a new node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replicas_that_applied_the_same_entries_hold_the_same_digest() {
    let mut c = DiskCluster::new(3).await;
    let mut last = 0;
    for i in 0..40 {
        last = c.put(&format!("k{}", i % 7), &i.to_string()).await;
    }
    let all = digests_at(&c, last).await;
    let leader = &all[&c.leader().await];
    assert!(
        !leader.recorded.is_empty(),
        "digests were recorded on the way"
    );
    for (id, d) in &all {
        assert!(
            matches!(leader.compare(d), Comparison::Agree { .. }),
            "node {id}: {:?}",
            leader.compare(d)
        );
    }
    // An empty and a written state differ.
    assert_ne!(leader.applied.digest, StateDigest::default());

    // A restart reads the digest it stored with the applied index.
    let before = c.groups[&3].digests().unwrap().applied;
    let g3 = c.restart(3).await;
    assert!(g3.wait_applied(last, Duration::from_secs(10)).await);
    assert_eq!(g3.digests().unwrap().applied, before);

    // Rows rewritten outside the log, to what they were: the stored digest is
    // dropped, and taken again from the rows at the next start, the same.
    let dir = c.stop(2).await;
    {
        let engine = Engine::open(
            2,
            dir.path(),
            &KEY,
            Arc::new(Wire(Arc::clone(&c.net), 2)),
            config(),
        )
        .unwrap();
        let state = engine.group_state(1);
        let mut tx = StateTx::new(&state);
        let v = tx.get_hidden(b'k', b"k0").unwrap();
        tx.put_hidden(b'k', b"k0", &v);
        tx.commit().unwrap();
        engine.shutdown().await;
    }
    store_free(&dir).await;
    let g2 = c.start_node(2, dir).await;
    assert!(g2.wait_applied(last, Duration::from_secs(10)).await);
    assert_eq!(g2.digests().unwrap().applied, before);

    // A new node that installs a snapshot holds the same state, and digest:
    // the log it could replay instead is purged.
    for g in c.groups.values() {
        g.snapshot_through(last, Duration::from_secs(10))
            .await
            .unwrap();
        g.purge_log_through(last, Duration::from_secs(10))
            .await
            .unwrap();
    }
    let g4 = c.start_node(4, tempfile::tempdir().unwrap()).await;
    let lid = c.leader().await;
    c.groups[&lid]
        .add_learner(4, "node-4".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    last = c.put("after", "join").await;
    let all = digests_at(&c, last).await;
    assert!(
        c.applies[&4].lock().unwrap().len() <= 1,
        "node 4 came by snapshot: {:?}",
        c.applies[&4].lock().unwrap()
    );
    let leader = &all[&c.leader().await];
    for (id, d) in &all {
        assert!(
            matches!(leader.compare(d), Comparison::Agree { index } if index >= last - 1),
            "node {id}: {:?}",
            leader.compare(d)
        );
    }
    drop(g4);
}

/// Replicas that lay their rows out differently hold the same state and digest: a new node
/// filled by a snapshot of the other layout, and one that starts again with the other layout.
async fn a_new_layout_joins(old: &'static [u8], new: &'static [u8]) {
    let mut c = DiskCluster::with(
        3,
        &[],
        Config {
            ordered_tags: old,
            ..config()
        },
    )
    .await;
    let mut last = 0;
    for i in 0..40 {
        last = c.put(&format!("k{}", i % 7), &i.to_string()).await;
    }
    let _all = digests_at(&c, last).await;
    // The log node 4 could replay instead is purged.
    for g in c.groups.values() {
        g.snapshot_through(last, Duration::from_secs(10))
            .await
            .unwrap();
        g.purge_log_through(last, Duration::from_secs(10))
            .await
            .unwrap();
    }
    c.config.ordered_tags = new;
    let _g = c.start_node(4, tempfile::tempdir().unwrap()).await;
    c.groups[&c.leader().await]
        .add_learner(4, "node-4".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    last = c.put("after", "join").await;
    let _all = digests_at(&c, last).await;
    let applied = c.applies[&4].lock().unwrap().clone();
    assert!(applied.len() <= 1, "node 4 came by snapshot: {applied:?}");

    let _g = c.restart(1).await;
    last = c.put("k1", "last").await;
    let all = digests_at(&c, last).await;
    for (id, d) in &all {
        assert!(
            matches!(all[&2].compare(d), Comparison::Agree { index } if index >= last - 1),
            "node {id}: {:?}",
            all[&2].compare(d)
        );
        for (key, value) in [("k1", "last"), ("k6", "34"), ("after", "join")] {
            let held = c.groups[id].read_local(|m, _| m.get(key));
            assert_eq!(held.as_deref(), Some(value), "node {id}: {key}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_with_ordered_rows_joins_replicas_with_hidden_ones() {
    a_new_layout_joins(&[], b"k").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_with_hidden_rows_joins_replicas_with_ordered_ones() {
    a_new_layout_joins(b"k", &[]).await;
}

/// A replica that applies an entry differently from the others (as one that
/// misread a row, or skipped an entry, would) holds another digest from that
/// entry on, and comparing tells it apart; the replicas that agree still agree.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_that_applied_differently_is_told_apart() {
    let c = DiskCluster::skewed(3, &[3]).await;
    let mut last = 0;
    for i in 0..20 {
        last = c.put(&format!("k{i}"), "v").await;
    }
    let all = digests_at(&c, last).await;
    // Every replica answers the same reads but node 3, which nothing else noticed.
    assert_eq!(
        c.groups[&3].read_local(|m, _| m.get("k1")).as_deref(),
        Some("v!")
    );
    let (one, two, three) = (&all[&1], &all[&2], &all[&3]);
    assert!(matches!(one.compare(two), Comparison::Agree { .. }));
    let Comparison::Differ {
        index,
        ours,
        theirs,
        ..
    } = one.compare(three)
    else {
        panic!("node 3's state went unnoticed: {:?}", one.compare(three));
    };
    assert!(index >= last - 1, "compared at {index}, applied {last}");
    assert_ne!(ours, theirs);
    assert!(matches!(three.compare(two), Comparison::Differ { .. }));
}

/// A row changed under a running replica, outside its log (a disk fault, a
/// bad tool), shows once an entry rewrites it: the write moves that replica's
/// digest from the row it holds, not the row the others hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_row_changed_under_a_replica_shows_once_an_entry_rewrites_it() {
    let c = DiskCluster::new(3).await;
    let mut last = c.put("k", "1").await;
    for i in 0..5 {
        last = c.put(&format!("other{i}"), "x").await;
    }
    let all = digests_at(&c, last).await;
    assert!(matches!(
        all[&1].compare(&all[&3]),
        Comparison::Agree { .. }
    ));
    // Node 3's row `k` changes behind its log.
    let state = c.groups[&3].state().clone();
    let mut tx = StateTx::new(&state);
    tx.put_hidden(b'k', b"k", b"bad");
    tx.commit().unwrap();
    last = c.put("k", "2").await;
    let all = digests_at(&c, last).await;
    assert!(matches!(
        all[&1].compare(&all[&2]),
        Comparison::Agree { .. }
    ));
    assert!(
        matches!(all[&1].compare(&all[&3]), Comparison::Differ { .. }),
        "{:?}",
        all[&1].compare(&all[&3])
    );
}

/// Whether `g`'s Raft core has stopped, within `timeout`.
async fn core_stops<M: Machine>(g: &Group<M>, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if g.stopped().is_some() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// Whether a stopped core of `g` was started again and took its place, within `timeout`. The new
/// core applies entries before it does, so the applied index does not tell.
async fn core_restarts<M: Machine>(g: &Group<M>, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if g.status().restarts > 0 && g.stopped().is_none() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// A strong read whose answer is lost waits for as long as the group's Raft core runs (three
/// election timeouts here, so no guessed limit ends it), and ends once the core does: on a
/// node that stops (`stop`), or on one that runs on and starts the core again after a disk
/// error, which then serves the next read.
async fn a_lost_read_ends_with_the_core(stop: bool) {
    let c = cluster(3).await;
    let _first = put(&c, "a", "1").await;
    let lead = leader(&c).await;
    let g = Arc::clone(&c.groups[&lead]);
    let dir = c.dirs[usize::try_from(lead - 1).unwrap()].path();
    calimero_log::testing::lose_answers(dir, 1, Asked::Read);
    let mut read = tokio::spawn({
        let g = Arc::clone(&g);
        async move { g.read_strong(|_, applied| applied).await }
    });
    let living = Duration::from_millis(3 * g.raft().config().election_timeout_max);
    assert!(
        tokio::time::timeout(living, &mut read).await.is_err(),
        "a read was given up while the core ran"
    );
    calimero_log::testing::stop_losing_answers(dir, 1);
    if stop {
        let engine = Arc::clone(&c.net.engines.read().unwrap()[&lead]);
        engine.shutdown().await;
    } else {
        calimero_log::testing::fail_applies(dir, 1, 1);
        // Its outcome is not the point: the entry's batch stops the leader's core.
        let _b = tokio::time::timeout(Duration::from_secs(2), put(&c, "b", "2")).await;
    }
    let ended = tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .expect("the read outlives the core it asked")
        .unwrap();
    assert!(
        matches!(ended, Err(WriteError::Unavailable(_))),
        "{ended:?}"
    );
    if !stop {
        assert!(core_restarts(&g, Duration::from_secs(10)).await);
        let next = tokio::time::timeout(Duration::from_secs(5), g.read_strong(|_, _| ()))
            .await
            .expect("the restarted core answers no read");
        assert!(
            matches!(next, Ok(()) | Err(WriteError::NotLeader { .. })),
            "{next:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_read_ends_when_the_node_stops() {
    a_lost_read_ends_with_the_core(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_read_ends_when_the_core_restarts_on_a_running_node() {
    a_lost_read_ends_with_the_core(false).await;
}

/// A peer's vote request whose answer is lost gets an error once the group's Raft core ends, so
/// the batch it came in is answered; the core started again answers the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_peer_request_is_answered_when_the_core_restarts() {
    let c = cluster(3).await;
    let first = put(&c, "a", "1").await;
    let lead = leader(&c).await;
    let id = *c.groups.keys().find(|k| **k != lead).unwrap();
    let g = &c.groups[&id];
    assert!(g.wait_applied(first, Duration::from_secs(5)).await);
    let dir = c.dirs[usize::try_from(id - 1).unwrap()].path();
    let engine = Arc::clone(&c.net.engines.read().unwrap()[&id]);
    // Of a term long past, so it changes nothing.
    let ask = || {
        let engine = Arc::clone(&engine);
        let old = openraft::raft::VoteRequest::new(openraft::Vote::new(0, lead), None);
        tokio::spawn(async move {
            let batch = vec![(1, RpcRequest::Vote(old))];
            engine.handle_rpc_batch(batch).await.remove(0)
        })
    };
    calimero_log::testing::lose_answers(dir, 1, Asked::Vote);
    let mut lost = ask();
    let living = Duration::from_millis(3 * g.raft().config().election_timeout_max);
    assert!(
        tokio::time::timeout(living, &mut lost).await.is_err(),
        "the request was given up while the core ran"
    );
    calimero_log::testing::stop_losing_answers(dir, 1);
    calimero_log::testing::fail_applies(dir, 1, 1);
    let _second = put(&c, "b", "2").await;
    let ended = tokio::time::timeout(Duration::from_secs(5), lost)
        .await
        .expect("the request outlives the core it asked")
        .unwrap();
    assert!(matches!(ended, RpcResponse::Error(_)), "{ended:?}");
    assert!(core_restarts(g, Duration::from_secs(10)).await);
    let next = ask().await.unwrap();
    assert!(matches!(next, RpcResponse::Vote(_)), "{next:?}");
}

/// A follower whose node failed to write an applied batch (`fail`), or whose
/// machine panicked in one (`!fail`), on entry `b`.
async fn a_replica_stops_on_a_batch(fail: bool) {
    let c = cluster(3).await;
    let first = put(&c, "a", "1").await;
    for g in c.groups.values() {
        assert!(g.wait_applied(first, Duration::from_secs(5)).await);
    }
    let lead = leader(&c).await;
    let id = *c.groups.keys().find(|k| **k != lead).unwrap();
    let g = &c.groups[&id];
    if fail {
        calimero_log::testing::fail_applies(c.dirs[usize::try_from(id - 1).unwrap()].path(), 1, 1);
    } else {
        g.read_local(|m, _| {
            m.panic_next
                .store(true, std::sync::atomic::Ordering::SeqCst);
        });
    }
    let second = put(&c, "b", "2").await;
    assert!(
        core_stops(g, Duration::from_secs(5)).await,
        "the replica's Raft core goes on"
    );
    assert_eq!(
        get(g, "b"),
        None,
        "the stopped replica serves an entry it never committed"
    );
    assert!(
        g.applied() < second,
        "the stopped replica says it applied {} (the entry is {second}), so a read waiting for it goes ahead",
        g.applied()
    );
    // It comes back on its own, from its disk, and catches up.
    let third = put(&c, "c", "3").await;
    assert!(
        g.wait_applied(third, Duration::from_secs(20)).await,
        "the stopped group stays stopped until the node restarts"
    );
    assert_eq!(get(g, "a").as_deref(), Some("1"));
    assert_eq!(get(g, "b").as_deref(), Some("2"));
    assert_eq!(get(g, "c").as_deref(), Some("3"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_that_fails_to_commit_stops_the_group_which_reloads_and_restarts() {
    a_replica_stops_on_a_batch(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_machine_that_panics_stops_the_group_which_reloads_and_restarts() {
    a_replica_stops_on_a_batch(false).await;
}

/// A fault that outlasts a restart (a disk that keeps refusing, an entry this
/// release cannot apply) keeps the group stopped, with a longer wait before
/// each next restart, and says so in its status; once it clears, the group
/// comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fault_that_outlasts_a_restart_backs_off_and_shows_in_the_status() {
    let c = cluster(3).await;
    let first = put(&c, "a", "1").await;
    for g in c.groups.values() {
        assert!(g.wait_applied(first, Duration::from_secs(5)).await);
    }
    let lead = leader(&c).await;
    let id = *c.groups.keys().find(|k| **k != lead).unwrap();
    let g = &c.groups[&id];
    // The batch fails, and fails again when the restarted core re-applies it.
    calimero_log::testing::fail_applies(c.dirs[usize::try_from(id - 1).unwrap()].path(), 1, 2);
    let started = tokio::time::Instant::now();
    let second = put(&c, "b", "2").await;
    assert!(core_stops(g, Duration::from_secs(5)).await);
    let status = g.status();
    assert!(status.stopped.is_some(), "{status:?}");
    assert!(
        g.wait_applied(second, Duration::from_secs(20)).await,
        "the group never came back once the fault cleared"
    );
    // The first restart waits RESTART_FIRST, the second twice that, each give
    // or take a quarter.
    let waited = started.elapsed();
    assert!(
        waited >= calimero_log::RESTART_FIRST.mul_f64(0.75 * 3.0),
        "restarted after {waited:?}: the waits do not grow"
    );
    // The new core applies what it holds while it starts, before it takes
    // the old one's place.
    let mut status = g.status();
    for _ in 0..100 {
        if status.stopped.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        status = g.status();
    }
    assert_eq!(status.stopped, None, "{status:?}");
    assert_eq!(status.restarts, 2, "{status:?}");
    assert_eq!(get(g, "b").as_deref(), Some("2"));
}

/// With a size-aware cadence (`Config::snapshot_scale_bytes`), openraft's own
/// snapshot policy is `Never`: a snapshot can appear only because the engine's
/// supervisor drove it. Past the base cadence a single-node group's next snapshot
/// lands, though its log is far shorter than its state, so that no cut asks for one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_engine_drives_snapshots_when_the_cadence_is_size_aware() {
    let net = Arc::new(Net::default());
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        snapshot_scale_bytes: Some(1 << 20),
        log_budget: LogBudget { min: 256, max: 256 },
        ..config()
    };
    let engine = Engine::open(
        1,
        dir.path(),
        &KEY,
        Arc::new(Wire(Arc::clone(&net), 1)),
        cfg,
    )
    .unwrap();
    let group = engine
        .start_group(
            1,
            DiskKv {
                state: None,
                applies: Arc::new(Mutex::new(Vec::new())),
                skew: false,
            },
        )
        .await
        .unwrap();
    net.engines.write().unwrap().insert(1, Arc::clone(&engine));
    let voters: BTreeMap<NodeId, String> = [(1u64, "node-1".to_owned())].into_iter().collect();
    group.initialize(voters).await.unwrap();
    for _ in 0..100 {
        if group.status().is_leader {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(group.status().is_leader, "the sole voter leads");

    let put = async |key: String, value: &str| {
        let row = format!("{key}={value}").into_bytes();
        let write = group.propose(
            |_, _| Proposal::Append(row.clone()),
            calimero_log::testing::soon(),
        );
        let _written = write.await.unwrap();
    };
    let value = "v".repeat(1024);
    for i in 0..30 {
        put(format!("k{i}"), &value).await;
    }
    let first = group.sealed_snapshot(Duration::from_secs(10));
    let first = first.await.unwrap().0.unwrap().index;
    for i in 0..30 {
        put("n".to_owned(), &i.to_string()).await;
    }
    // The state counts as small, so the next is due 20 entries (`snapshot_every`) after the first.
    let at = || engine.snapshot_file(1).unwrap().map_or(0, |(at, ..)| at);
    wait_for("the snapshot the engine drives", || at() > first).await;
    let at = at();
    assert!(at >= first + 20, "one at {at} after the one at {first}");

    engine.shutdown().await;
}

/// Under a size-aware cadence only the leader snapshots by its entries, yet every replica cuts
/// its own log once that outgrows its budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_replica_cuts_its_log_when_the_cadence_is_size_aware() {
    let net = Arc::new(Net::default());
    let cfg = Config {
        snapshot_scale_bytes: Some(4096),
        ..config()
    };
    let mut dirs = Vec::new();
    let mut engines = Vec::new();
    let mut groups = HashMap::new();
    for id in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(
            id,
            dir.path(),
            &KEY,
            Arc::new(Wire(Arc::clone(&net), id)),
            cfg.clone(),
        )
        .unwrap();
        let group = engine.start_group(1, Kv::default()).await.unwrap();
        let _prev = net.engines.write().unwrap().insert(id, Arc::clone(&engine));
        let _prev = groups.insert(id, group);
        engines.push((id, engine));
        dirs.push(dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
    groups[&1].initialize(voters).await.unwrap();
    let c = Cluster { net, dirs, groups };

    let value = "v".repeat(200);
    for i in 0..40 {
        let _index = put(&c, "k", &format!("{i}{value}")).await;
    }
    for (id, engine) in &engines {
        // The first cut may come before the last entries.
        let cut = || {
            let left = engine.log_bytes(1).unwrap().unwrap();
            c.groups[id].metrics().purged.is_some() && left <= SMALL_LOG.min
        };
        for _ in 0..80 {
            if cut() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(cut(), "node {id} never cut its log");
        let left = engine.log_bytes(1).unwrap().unwrap();
        assert!((1024..=SMALL_LOG.min).contains(&left), "node {id}: {left}");
    }
    for (_, engine) in &engines {
        engine.shutdown().await;
    }
}

/// A whole snapshot re-seals the entire state, so building one every
/// `snapshot_every` entries whatever the size is write amplification for a
/// large app. This measures it: the same workload at a ~1 MB state under the
/// fixed cadence and under a size-aware one. Every snapshot build calls
/// `Machine::snapshot`, so the counter is the exact number of whole-state
/// re-seals. The size-aware run re-seals far fewer times (the benchmark number
/// in the PR / docs); the first build still lands at the base cadence.
mod snapshot_amplification {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Counted {
        map: BTreeMap<u64, Vec<u8>>,
        builds: Arc<AtomicUsize>,
    }

    impl Machine for Counted {
        const IN_MEMORY: bool = true;
        fn apply(&mut self, _index: u64, command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
            // `key:<u64> ‖ 0x00 ‖ <value bytes>`
            let cut = command
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(command.len());
            let key: u64 = std::str::from_utf8(&command[..cut])
                .unwrap()
                .parse()
                .unwrap();
            let _prev = self
                .map
                .insert(key, command[cut.min(command.len())..].to_vec());
            Vec::new()
        }
        fn snapshot(&self) -> eyre::Result<Vec<u8>> {
            self.builds.fetch_add(1, Ordering::SeqCst);
            let rows: Vec<(u64, &Vec<u8>)> = self.map.iter().map(|(k, v)| (*k, v)).collect();
            Ok(serde_json::to_vec(&rows)?)
        }
        fn restore(&mut self, data: &[u8]) -> eyre::Result<()> {
            let rows: Vec<(u64, Vec<u8>)> = if data.is_empty() {
                Vec::new()
            } else {
                serde_json::from_slice(data)?
            };
            self.map = rows.into_iter().collect();
            Ok(())
        }
    }

    async fn re_seals(scale: Option<u64>, entries: u64, value: &[u8]) -> (usize, u64) {
        let net = Arc::new(Net::default());
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            snapshot_scale_bytes: scale,
            ..config()
        };
        let engine = Engine::open(
            1,
            dir.path(),
            &KEY,
            Arc::new(Wire(Arc::clone(&net), 1)),
            cfg,
        )
        .unwrap();
        let builds = Arc::new(AtomicUsize::new(0));
        let group = engine
            .start_group(
                1,
                Counted {
                    map: BTreeMap::new(),
                    builds: Arc::clone(&builds),
                },
            )
            .await
            .unwrap();
        net.engines.write().unwrap().insert(1, Arc::clone(&engine));
        let voters: BTreeMap<NodeId, String> = [(1u64, "node-1".to_owned())].into_iter().collect();
        group.initialize(voters).await.unwrap();
        for _ in 0..100 {
            if group.status().is_leader {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for i in 0..entries {
            let mut cmd = format!("{i}").into_bytes();
            cmd.push(0);
            cmd.extend_from_slice(value);
            group
                .propose(
                    move |_, _| Proposal::Append(cmd.clone()),
                    calimero_log::testing::soon(),
                )
                .await
                .unwrap();
        }
        // The size-aware cadence builds on the supervisor's 1 s tick; give it
        // time to settle so the counts compare over the same workload.
        tokio::time::sleep(Duration::from_secs(4)).await;
        let n = builds.load(Ordering::SeqCst);
        let at = engine.snapshot_file(1).unwrap().map_or(0, |(at, _, _)| at);
        engine.shutdown().await;
        (n, at)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_size_aware_cadence_re_seals_a_large_state_far_less_often() {
        // 256 keys of 4 KiB each ≈ a 1 MiB state, written over 400 entries.
        let value = vec![b'x'; 4 * 1024];
        let entries = 400;
        // snapshot_every = 20; scale = 128 KiB, so a ~1 MiB state is ~8 units
        // and snapshots about every 160 entries instead of every 20.
        let (fixed, fixed_at) = re_seals(None, entries, &value).await;
        let (aware, aware_at) = re_seals(Some(128 * 1024), entries, &value).await;
        println!(
            "whole-state re-seals over {entries} entries at ~1 MiB: fixed={fixed} (snapshot@{fixed_at}), size-aware={aware} (snapshot@{aware_at})"
        );
        assert!(
            fixed >= 5,
            "the fixed cadence re-seals every 20 entries: {fixed}"
        );
        assert!(
            aware < fixed,
            "the size-aware cadence re-seals less often: size-aware={aware} fixed={fixed}"
        );
    }
}

/// A snapshot larger than one RPC body goes to a new node in pieces of
/// `SNAPSHOT_CHUNK_BYTES`, written in order and installed whole once the last arrives: the
/// node holds every row of it, without the log it was built from (purged).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_of_several_pieces_reaches_a_new_node_whole() {
    let mut c = DiskCluster::new(3).await;
    let value = "v".repeat(256 * 1024);
    let mut last = 0;
    for i in 0..12 {
        last = c.put(&format!("k{i}"), &format!("{i}{value}")).await;
    }
    for g in c.groups.values() {
        assert!(g.wait_applied(last, Duration::from_secs(10)).await);
        g.snapshot_through(last, Duration::from_secs(10))
            .await
            .unwrap();
        g.purge_log_through(last, Duration::from_secs(10))
            .await
            .unwrap();
    }
    let lid = c.leader().await;
    let engine = Arc::clone(&c.net.engines.read().unwrap()[&lid]);
    let (_index, _id, file) = engine.snapshot_file(1).unwrap().unwrap();
    let size = std::fs::metadata(&file).unwrap().len();
    assert!(
        size > 2 * calimero_log::SNAPSHOT_CHUNK_BYTES,
        "the snapshot is {size} bytes: it would go in one piece"
    );

    let g4 = c.start_node(4, tempfile::tempdir().unwrap()).await;
    // A blocking add waits until the learner has caught up: by the snapshot.
    tokio::time::timeout(
        Duration::from_secs(20),
        c.groups[&lid].add_learner(4, "node-4".into(), calimero_log::testing::soon()),
    )
    .await
    .expect("node 4 never caught up")
    .unwrap();
    assert!(
        c.applies[&4].lock().unwrap().len() <= 1,
        "node 4 came by snapshot: {:?}",
        c.applies[&4].lock().unwrap()
    );
    for i in 0..12 {
        assert_eq!(
            g4.read_local(|m, _| m.get(&format!("k{i}"))),
            Some(format!("{i}{value}")),
            "row k{i}"
        );
    }
}

/// A learner is waited for as long as it gets further: a snapshot that takes several times
/// the stall to send, piece by piece, is waited out, and one that is down is given up after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_learner_is_waited_for_while_it_gets_further() {
    const STALL: Duration = Duration::from_millis(1_500);
    let mut c = DiskCluster::new(3).await;
    let value = "v".repeat(256 * 1024);
    let mut last = 0;
    for i in 0..48 {
        last = c.put(&format!("k{i}"), &format!("{i}{value}")).await;
    }
    for g in c.groups.values() {
        assert!(g.wait_applied(last, Duration::from_secs(10)).await);
        let whole = Duration::from_secs(10);
        g.snapshot_through(last, whole).await.unwrap();
        g.purge_log_through(last, whole).await.unwrap();
    }
    let lid = c.leader().await;
    let index = c.groups[&lid]
        .add_learner_unwaited(4, "node-4".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    let brief = Duration::from_millis(300);
    let gone = c.groups[&lid].wait_following(4, Some(index), brief).await;
    assert!(matches!(gone, Err(WriteError::TimedOut { .. })), "{gone:?}");

    // A fifth of the stall each: the rest is for a loaded machine.
    *c.net.slow_pieces.lock().unwrap() = STALL / 5;
    let started = tokio::time::Instant::now();
    let _g4 = c.start_node(4, tempfile::tempdir().unwrap()).await;
    (c.groups[&lid].wait_following(4, Some(index), STALL).await).unwrap();
    assert!(
        started.elapsed() > 2 * STALL,
        "the snapshot took {:?}: a fixed wait would have done",
        started.elapsed()
    );
}

/// While proposals are held, everything proposed before is applied and nothing more is
/// proposed; a held one goes on once the hold drops.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_proposals_wait_and_the_ones_before_are_applied() {
    let c = cluster(3).await;
    let lid = leader(&c).await;
    let g = Arc::clone(&c.groups[&lid]);
    let set = |cmd: &'static str| {
        let g = Arc::clone(&g);
        tokio::spawn(async move {
            let entry = |_: &Kv, _: u64| Proposal::Append(cmd.as_bytes().to_vec());
            g.propose(entry, calimero_log::testing::soon()).await
        })
    };
    // Its caller gives up once the entry is in the log. The others take no entry meanwhile, and
    // hear the leader, so the lead stays here.
    let before = put(&c, "z", "1").await;
    let others = c.groups.keys().copied().filter(|id| *id != lid);
    c.net.behind.lock().unwrap().extend(others);
    let entry = |_: &Kv, _: u64| Proposal::Append(b"a=1".to_vec());
    tokio::select! {
        done = g.propose(entry, calimero_log::testing::soon()) => panic!("{done:?}"),
        () = wait_for("the entry is in the log", || g.status().last_log > Some(before)) => {}
    }
    assert_eq!(get(&g, "a"), None, "not committed yet");
    c.net.behind.lock().unwrap().clear();

    let held = g
        .hold_proposals(calimero_log::testing::soon())
        .await
        .unwrap();
    assert_eq!(get(&g, "a"), Some("1".into()), "an entry in the log before");
    let later = set("b=1");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(get(&g, "b"), None, "proposed while held");
    drop(held);
    let _applied = later.await.unwrap().unwrap();
    assert_eq!(get(&g, "b"), Some("1".into()));
}

/// Three nodes whose elections take seconds (`election_min_ms` 4 s), with leader transfer on
/// or off.
async fn slow_cluster(heartbeat_ms: u64, transfer: bool) -> Cluster {
    let slow = Config {
        heartbeat_ms,
        election_min_ms: 4_000,
        election_max_ms: 5_000,
        ..config()
    };
    let net = Arc::new(Net::default());
    let mut dirs = Vec::new();
    let mut groups = HashMap::new();
    for id in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(
            id,
            dir.path(),
            &KEY,
            Arc::new(Wire(Arc::clone(&net), id)),
            slow.clone(),
        )
        .unwrap();
        engine.set_transfer_leader(transfer);
        let g = engine.start_group(1, Kv::default()).await.unwrap();
        let _prev = net.engines.write().unwrap().insert(id, engine);
        let _prev = groups.insert(id, g);
        dirs.push(dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
    groups[&1].initialize(voters).await.unwrap();
    Cluster { net, dirs, groups }
}

/// The leader of a [`slow_cluster`] votes itself out. How long the two left take to have a leader,
/// if one comes within 1 s of the removal, and how many transfers were sent.
async fn removed_leader_hands_off(transfer: bool) -> (Option<Duration>, usize) {
    let c = slow_cluster(100, transfer).await;
    let _ = put(&c, "a", "1").await;
    let old = leader(&c).await;
    let left: BTreeSet<NodeId> = (1..=3).filter(|id| *id != old).collect();
    c.groups[&old]
        .change_voters(left.clone(), calimero_log::testing::soon())
        .await
        .unwrap();
    let removed = std::time::Instant::now();
    let mut elected = None;
    while removed.elapsed() < Duration::from_secs(1) {
        if left.iter().any(|id| c.groups[id].status().is_leader) {
            elected = Some(removed.elapsed());
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let sent = c.net.transfers.load(std::sync::atomic::Ordering::Relaxed);
    (elected, sent)
}

/// A leader voted out of its group hands leadership to the most caught-up voter, which is
/// elected at once instead of after an election timeout (openraft's
/// `removed_leader_step_down`, carried by `RpcRequest::TransferLeader`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_leader_hands_leadership_on() {
    let (elected, sent) = removed_leader_hands_off(true).await;
    assert!(sent > 0, "no transfer was sent");
    let elected = elected.expect("no leader within 1 s; an election takes 4 s");
    assert!(elected < Duration::from_secs(1), "{elected:?}");
}

/// Until every node decodes the transfer (the node turns it on with its cluster version), a
/// removed leader sends none, and the group waits out an election.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_leader_sends_no_transfer_while_it_is_off() {
    let (elected, sent) = removed_leader_hands_off(false).await;
    assert_eq!(sent, 0);
    assert_eq!(elected, None);
}

/// A voter change whose caller gives up mid-way (its future dropped) still reaches a uniform
/// membership: the joint entry's commit does not wait on the caller to propose the next step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_voter_change_still_leaves_a_uniform_membership() {
    let mut c = cluster(3).await;
    let dir = tempfile::tempdir().unwrap();
    let (_e, g4) = start_node(&c.net, 4, &dir).await;
    let lid = leader(&c).await;
    let g = Arc::clone(&c.groups[&lid]);
    g.add_learner(4, "node-4".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    let _ = c.groups.insert(4, g4);
    c.dirs.push(dir);

    {
        let change = g.change_voters(
            [2, 3, 4].into_iter().collect(),
            calimero_log::testing::soon(),
        );
        tokio::pin!(change);
        tokio::select! {
            biased;
            _ = &mut change => panic!("the change finished before it was dropped"),
            () = tokio::task::yield_now() => {}
        }
    }

    let uniform = || {
        let m = g.raft().metrics().borrow_watched().clone();
        let membership = m.membership_config.membership();
        membership.get_joint_config().len() == 1
            && membership.voter_ids().collect::<BTreeSet<_>>() == [2, 3, 4].into_iter().collect()
    };
    for _ in 0..50 {
        if uniform() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the group's membership stayed joint");
}

/// A leader names its group's members, a learner among them, only once a majority confirmed that it
/// leads; a follower names none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_confirmed_leader_names_the_groups_members() {
    let c = cluster(3).await;
    let _first = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let g = Arc::clone(&c.groups[&lid]);
    let _index = g
        .add_learner_unwaited(4, "node-4".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    let all: BTreeMap<NodeId, bool> = (1..=4).map(|id| (id, id != 4)).collect();
    assert_eq!(g.confirmed_members().await.unwrap(), all);
    let others: Vec<NodeId> = c.groups.keys().copied().filter(|id| *id != lid).collect();
    assert!(c.groups[&others[0]].confirmed_members().await.is_err());
    c.net.down.lock().unwrap().extend(others);
    let cut = tokio::time::timeout(Duration::from_secs(10), g.confirmed_members()).await;
    assert!(!matches!(cut, Ok(Ok(_))), "a leader that was cut off");
}

/// A node that left a group and starts it again neither forms it nor votes until the group gave it
/// the log; then it votes as any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_left_a_group_joins_it_again_only_through_the_group() {
    let mut c = cluster(3).await;
    let first = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let others: Vec<NodeId> = c.groups.keys().copied().filter(|id| *id != lid).collect();
    let (left, stays) = (others[0], others[1]);
    assert!(
        c.groups[&stays]
            .wait_applied(first, Duration::from_secs(5))
            .await
    );
    let engine = c.net.engines.read().unwrap()[&left].clone();
    engine.put_segment("00", b"bytes").unwrap();
    assert_eq!(engine.stored_groups().unwrap(), BTreeSet::from([1]));
    let _kept = c.net.down.lock().unwrap().insert(lid);
    let _old = c.groups.remove(&left);
    engine.mark_left(1).await.unwrap();
    engine.remove_group(1).await.unwrap();
    assert!(engine.stored_groups().unwrap().is_empty());

    let again = engine.start_group(1, Kv::default()).await.unwrap();
    let alone = BTreeMap::from([(left, format!("node-{left}"))]);
    again.initialize(alone).await.unwrap();
    // Several elections of the one voter left, which this node's vote would let win.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !c.groups[&stays].status().is_leader,
        "led by an empty node's vote"
    );
    assert!(again.status().voters.is_empty(), "it formed the group");

    let _back = c.net.down.lock().unwrap().remove(&lid);
    let _old = c.groups.insert(left, Arc::clone(&again));
    let second = put(&c, "b", "2").await;
    assert!(again.wait_applied(second, Duration::from_secs(5)).await);
    assert_eq!(get(&again, "a"), Some("1".into()));
    let _cut = c.net.down.lock().unwrap().insert(lid);
    let _third = put(&c, "c", "3").await;
}

/// A write a leader appended just before it lost its quorum never commits while the quorum is
/// gone, and openraft 0.10 keeps that leader leading, so with no deadline the write (and every
/// proposal behind it in the proposal lock) waited for as long as the fault lasted.
/// With one, the write answers `TimedOut` by its deadline, a proposal waiting behind it in the
/// lock answers by its own, the lock is free again afterwards, and once the followers are back
/// the group commits again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_on_a_leader_that_lost_its_quorum_ends_at_its_deadline_and_frees_the_lock() {
    let c = cluster(3).await;
    let _first = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let g = Arc::clone(&c.groups[&lid]);
    // Its quorum was acknowledged a heartbeat ago, so the leader appends what it is handed.
    for id in c.groups.keys().filter(|id| **id != lid) {
        let _down = c.net.down.lock().unwrap().insert(*id);
    }
    let started = tokio::time::Instant::now();
    let stuck = {
        let g = Arc::clone(&g);
        tokio::spawn(async move {
            g.propose(
                |_m, _applied| Proposal::Append(b"b=2".to_vec()),
                tokio::time::Instant::now() + Duration::from_secs(3),
            )
            .await
        })
    };
    // Behind it in the proposal lock: answers by its own deadline, not the first one's.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let behind = g
        .propose(
            |_m, _applied| Proposal::Append(b"c=3".to_vec()),
            tokio::time::Instant::now() + Duration::from_secs(1),
        )
        .await;
    assert!(
        matches!(behind, Err(WriteError::TimedOut { .. })),
        "the proposal behind the stuck one answered {behind:?}"
    );
    let stuck = tokio::time::timeout(Duration::from_secs(10), stuck)
        .await
        .expect("the stuck write waited past its deadline")
        .unwrap();
    assert!(
        matches!(stuck, Err(WriteError::TimedOut { .. })),
        "the stuck write answered {stuck:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    // A plain write is bounded the same way.
    let started = tokio::time::Instant::now();
    let written = g
        .write(
            b"d=4".to_vec(),
            tokio::time::Instant::now() + Duration::from_secs(1),
        )
        .await;
    assert!(written.is_err(), "a write committed with no quorum");
    assert!(started.elapsed() < Duration::from_secs(3));
    // The lock is free and nothing is poisoned: with the followers back the group commits.
    c.net.down.lock().unwrap().clear();
    let later = put(&c, "e", "5").await;
    for g in c.groups.values() {
        assert!(g.wait_applied(later, Duration::from_secs(10)).await);
        assert_eq!(get(g, "e").as_deref(), Some("5"));
    }
}

/// A write past its deadline learns late what became of its entry ([`calimero_log::Late`]), for
/// a caller that charged something ahead of it: one cut while it waited behind another in the
/// proposal lock was never handed to Raft, so it never commits (the node refunds its file
/// bytes); one cut while its entry waited to commit answers once the entry does, after the
/// followers are back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_timed_out_write_learns_late_whether_its_entry_commits() {
    let c = cluster(3).await;
    let _first = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let g = Arc::clone(&c.groups[&lid]);
    for id in c.groups.keys().filter(|id| **id != lid) {
        let _down = c.net.down.lock().unwrap().insert(*id);
    }
    let stuck = {
        let g = Arc::clone(&g);
        tokio::spawn(async move {
            g.propose(
                |_m, _applied| Proposal::Append(b"b=2".to_vec()),
                tokio::time::Instant::now() + Duration::from_secs(2),
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let behind = g
        .propose(
            |_m, _applied| Proposal::Append(b"c=3".to_vec()),
            tokio::time::Instant::now() + Duration::from_millis(500),
        )
        .await;
    let Err(WriteError::TimedOut { late, .. }) = behind else {
        panic!("the proposal behind the stuck one answered {behind:?}");
    };
    assert_eq!(
        late.settled().await,
        Some(false),
        "it was never handed to Raft"
    );
    let Err(WriteError::TimedOut { late, .. }) = stuck.await.unwrap() else {
        panic!("the stuck write did not time out");
    };
    let settled = tokio::spawn(late.settled());
    c.net.down.lock().unwrap().clear();
    let settled = tokio::time::timeout(Duration::from_secs(20), settled)
        .await
        .expect("the stuck entry never answered")
        .unwrap();
    // The leader kept its log, so the entry commits once a majority is back, or, should a
    // follower win an election meanwhile, is discarded: not known to have never committed.
    match settled {
        Some(true) => {
            for g in c.groups.values() {
                let applied = g.status().applied;
                assert!(g.wait_applied(applied, Duration::from_secs(10)).await);
            }
            assert_eq!(get(&g, "b").as_deref(), Some("2"));
        }
        None => {}
        Some(false) => panic!("an entry handed to Raft was said never to commit"),
    }
    assert_eq!(get(&g, "c"), None);
}

/// Adding a learner that is down: the waited add answers `TimedOut` by its deadline instead of
/// waiting until the learner is back (openraft's blocking add), and the unwaited one
/// answers once the change committed. The learner catches up once it is up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adding_a_learner_that_is_down_ends_at_its_deadline() {
    let mut c = cluster(3).await;
    let first = put(&c, "a", "1").await;
    let _down = c.net.down.lock().unwrap().insert(4);
    let lid = leader(&c).await;
    let started = tokio::time::Instant::now();
    let added = c.groups[&lid]
        .add_learner(
            4,
            "node-4".into(),
            tokio::time::Instant::now() + Duration::from_secs(1),
        )
        .await;
    assert!(
        matches!(added, Err(WriteError::TimedOut { .. })),
        "the add answered {added:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(c.groups[&lid].status().learners.contains(&4));
    let _index = c.groups[&lid]
        .add_learner_unwaited(4, "node-4".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (_e, g4) = start_node(&c.net, 4, &dir).await;
    let _up = c.net.down.lock().unwrap().remove(&4);
    assert!(g4.wait_applied(first, Duration::from_secs(10)).await);
    let _ = c.groups.insert(4, g4);
    c.dirs.push(dir);
}

/// A learner is caught up only once it has answered the leader that asks: not before its first
/// answer, however short the log, nor by its answers to an earlier leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_learner_is_caught_up_once_it_answered_this_leader() {
    let mut c = cluster(3).await;
    let _first = put(&c, "a", "1").await;
    let within = |secs| tokio::time::Instant::now() + Duration::from_secs(secs);
    let _down = c.net.down.lock().unwrap().insert(4);
    let old = leader(&c).await;
    let lead = &c.groups[&old];
    let _index = lead
        .add_learner_unwaited(4, "node-4".into(), within(10))
        .await
        .unwrap();
    let waited = lead.wait_caught_up(4, None, within(1)).await;
    assert!(
        matches!(waited, Err(WriteError::TimedOut { .. })),
        "{waited:?}"
    );
    let dir = tempfile::tempdir().unwrap();
    let (_e, g4) = start_node(&c.net, 4, &dir).await;
    let _up = c.net.down.lock().unwrap().remove(&4);
    lead.wait_caught_up(4, None, within(10)).await.unwrap();

    // It holds the whole log, and the next leader has not heard from it.
    c.net.down.lock().unwrap().extend([old, 4]);
    let leads = |g: &&Arc<Group<Kv>>| g.status().is_leader && g.status().voters.contains(&old);
    let next = || {
        c.groups
            .iter()
            .filter(|(id, _)| **id != old)
            .map(|(_, g)| g)
    };
    wait_for("another voter leads", || next().any(|g| leads(&g))).await;
    let lead = next().find(leads).unwrap();
    let waited = lead.wait_caught_up(4, None, within(1)).await;
    assert!(
        matches!(waited, Err(WriteError::TimedOut { .. })),
        "{waited:?}"
    );
    let _up = c.net.down.lock().unwrap().remove(&4);
    lead.wait_caught_up(4, None, within(10)).await.unwrap();
    let _ = c.groups.insert(4, g4);
    c.dirs.push(dir);
}

/// A voter change that cannot commit (the new voter is down, and with it the new majority)
/// answers by its deadline; the change goes on in its own task and a retry meanwhile answers by
/// its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voter_change_that_cannot_commit_ends_at_its_deadline() {
    let c = cluster(3).await;
    let _first = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let _index = c.groups[&lid]
        .add_learner_unwaited(4, "node-4".into(), calimero_log::testing::soon())
        .await
        .unwrap();
    // Of the new voters {lid, other, 4}, `other` and 4 are down: no majority.
    let other = *c.groups.keys().find(|id| **id != lid).unwrap();
    {
        let mut down = c.net.down.lock().unwrap();
        let _ = down.insert(4);
        let _ = down.insert(other);
    }
    let started = tokio::time::Instant::now();
    let changed = c.groups[&lid]
        .change_voters(
            [lid, other, 4].into_iter().collect(),
            tokio::time::Instant::now() + Duration::from_secs(1),
        )
        .await;
    assert!(
        changed.is_err(),
        "the change committed with its new voters down"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    // Answered while the first change is pending, not queued behind it for good.
    let again = c.groups[&lid]
        .change_voters(
            [lid, other, 4].into_iter().collect(),
            tokio::time::Instant::now() + Duration::from_secs(5),
        )
        .await;
    assert!(
        again.is_err(),
        "a second change committed with its new voters down"
    );
}

/// A member that stops answering counts as answering for one election timeout, no longer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_counts_as_answering_for_one_election_timeout() {
    use openraft::Instant as _;
    let c = cluster(3).await;
    let lead = &c.groups[&leader(&c).await];
    wait_for("both followers answer", || lead.answering().len() == 3).await;
    let gone = lead.node_id() % 3 + 1;
    let _cut = c.net.down.lock().unwrap().insert(gone);
    let timeout = Duration::from_millis(config().election_max_ms);
    wait_for("its last answer to be a timeout old", || {
        let heard = lead.metrics().heartbeat.unwrap();
        heard[&gone].as_ref().unwrap().elapsed() > timeout
    })
    .await;
    assert_eq!(lead.answering().len(), 2);
}

/// Snapshot files are leased: one is sealed when a follower needs it, shared, and never deleted
/// under a reader.
mod snapshot_leases {
    use std::path::{Path, PathBuf};

    use calimero_log::testing::{build_waiting, hold_build, release_build, soon, BuildPoint};

    use super::*;

    type Adding = tokio::task::JoinHandle<Result<(), WriteError>>;

    impl DiskCluster {
        fn engine(&self, id: NodeId) -> Arc<Engine> {
            Arc::clone(&self.net.engines.read().unwrap()[&id])
        }

        fn dir(&self, id: NodeId) -> PathBuf {
            self.dirs[&id].path().to_owned()
        }

        /// The leader, which stays: a loaded machine calls no election, whose winner would cut its
        /// log and send files as a leader of its own.
        async fn kept_leader(&self) -> NodeId {
            let leader = self.leader().await;
            self.let_elect(|id| id == leader);
            leader
        }

        fn let_elect(&self, who: impl Fn(NodeId) -> bool) {
            for (id, g) in &self.groups {
                g.raft().runtime_config().elect(who(*id));
            }
        }

        /// Cut every node's log at its last entry, a snapshot kept.
        async fn cut(&self, last: u64) {
            for g in self.groups.values() {
                assert!(g.wait_applied(last, Duration::from_secs(10)).await);
                g.snapshot_through(last, Duration::from_secs(10))
                    .await
                    .unwrap();
                g.purge_log_through(last, Duration::from_secs(10))
                    .await
                    .unwrap();
            }
        }

        fn delete_snapshot_files(&self) {
            for id in self.groups.keys() {
                if let Some((_, _, file)) = self.engine(*id).snapshot_file(1).unwrap() {
                    std::fs::remove_file(&file).unwrap();
                }
            }
        }

        /// Start node `id` and have the leader add it, which ends once it caught up.
        async fn join(&mut self, leader: NodeId, id: NodeId) -> Adding {
            let _g = self.start_node(id, tempfile::tempdir().unwrap()).await;
            self.add(leader, id)
        }

        fn add(&self, leader: NodeId, id: NodeId) -> Adding {
            let group = Arc::clone(&self.groups[&leader]);
            tokio::spawn(async move { group.add_learner(id, format!("node-{id}"), soon()).await })
        }

        /// Node `id` leads as before, on the core it started with.
        fn assert_never_stopped(&self, id: NodeId, term: u64) {
            let status = self.groups[&id].status();
            assert_eq!(
                (status.is_leader, status.term, status.restarts),
                (true, term, 0)
            );
            assert!(status.stopped.is_none());
        }

        /// Three nodes that hold `k0`..`k4`, the log cut and no snapshot file anywhere, then two
        /// more entries openraft knows no snapshot of.
        async fn without_files() -> (Self, NodeId, u64) {
            let c = Self::new(3).await;
            let mut last = 0;
            for i in 0..5 {
                last = c.put(&format!("k{i}"), &format!("v{i}")).await;
            }
            c.cut(last).await;
            c.delete_snapshot_files();
            for i in 5..7 {
                last = c.put(&format!("k{i}"), &format!("v{i}")).await;
            }
            for g in c.groups.values() {
                assert!(g.wait_applied(last, Duration::from_secs(10)).await);
            }
            let leader = c.kept_leader().await;
            (c, leader, last)
        }

        fn assert_holds_all(&self, id: NodeId) {
            for i in 0..7 {
                let held = self.groups[&id].read_local(|m, _| m.get(&format!("k{i}")));
                assert_eq!(held, Some(format!("v{i}")), "node {id}, k{i}");
            }
        }
    }

    async fn caught_up(adding: Adding) {
        tokio::time::timeout(Duration::from_secs(20), adding)
            .await
            .expect("the node never caught up")
            .unwrap()
            .unwrap();
    }

    fn files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir.join("snapshots"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// The node at `dir` as a crash now would leave it, opened again: what it holds, and its
    /// snapshot files.
    async fn after_a_crash(dir: &Path, key: &str) -> (Option<String>, Vec<String>, Vec<String>) {
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
                let to = to.join(e.file_name());
                if e.file_type().unwrap().is_dir() {
                    copy(&e.path(), &to);
                } else {
                    let _bytes = std::fs::copy(e.path(), to).unwrap();
                }
            }
        }
        let image = tempfile::tempdir().unwrap();
        copy(dir, image.path());
        let left = files(image.path());
        let nowhere = Arc::new(Wire(Arc::new(Net::default()), 9));
        let engine = Engine::open(9, image.path(), &KEY, nowhere, config()).unwrap();
        // Before its group starts: a node that does not lead soon lets the file go.
        let opened = files(image.path());
        let machine = DiskKv {
            state: None,
            applies: Arc::default(),
            skew: false,
        };
        let group = engine.start_group(1, machine).await.unwrap();
        let held = group.read_local(|m, _| m.get(key));
        engine.shutdown().await;
        (held, left, opened)
    }

    /// The leader has no file and its log no longer reaches the new node: it seals one and goes
    /// on leading. The log can still be cut up to what that seal covered.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_follower_behind_the_cut_catches_up_from_a_leader_without_a_file() {
        let (mut c, leader, last) = DiskCluster::without_files().await;
        let term = c.groups[&leader].status().term;
        caught_up(c.join(leader, 4).await).await;
        c.assert_holds_all(4);
        assert!(c.applies[&4].lock().unwrap().len() <= 3, "by snapshot");
        c.assert_never_stopped(leader, term);

        let g = &c.groups[&leader];
        g.snapshot_through(last, Duration::from_secs(5))
            .await
            .unwrap();
        g.purge_log_through(last, Duration::from_secs(5))
            .await
            .unwrap();
        wait_for("one file", || files(&c.dir(leader)).len() == 1).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_followers_share_one_seal() {
        let (mut c, leader, _) = DiskCluster::without_files().await;
        let dir = c.dir(leader);
        hold_build(&dir, 1, BuildPoint::Record);
        let adding = [c.join(leader, 4).await, c.join(leader, 5).await];
        wait_for("a seal", || build_waiting(&dir, 1)).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let sealed = files(&dir);
        release_build(&dir, 1);
        for a in adding {
            caught_up(a).await;
        }
        assert_eq!(sealed.len(), 1, "{sealed:?}");
        let sent = c.net.snapshots.lock().unwrap().clone();
        let ids: BTreeSet<&String> = sent.iter().map(|(_, id)| id).collect();
        let to: BTreeSet<NodeId> = sent.iter().map(|(to, _)| *to).collect();
        assert_eq!((ids.len(), to), (1, BTreeSet::from([4, 5])));
        c.assert_holds_all(4);
        c.assert_holds_all(5);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_leader_lost_during_a_seal_leaves_the_follower_to_the_next() {
        let (mut c, old, _) = DiskCluster::without_files().await;
        let dir = c.dir(old);
        hold_build(&dir, 1, BuildPoint::Record);
        let adding = c.join(old, 4).await;
        wait_for("a seal", || build_waiting(&dir, 1)).await;
        c.let_elect(|_| true);
        let _cut = c.net.down.lock().unwrap().insert(old);
        let new = || {
            let leads = |id: &NodeId| *id != old && c.groups[id].status().is_leader;
            c.groups.keys().copied().find(leads)
        };
        wait_for("another leader", || new().is_some()).await;
        let holds = || c.groups[&4].read_local(|m, _| m.get("k6")).is_some();
        wait_for("the new node to catch up", holds).await;
        release_build(&dir, 1);
        c.assert_holds_all(4);
        let _back = c.net.down.lock().unwrap().remove(&old);
        let _ended = tokio::time::timeout(Duration::from_secs(20), adding).await;
        let last = c.put("after", "all").await;
        for (id, g) in &c.groups {
            assert!(g.wait_applied(last, Duration::from_secs(10)).await, "{id}");
            assert_eq!(g.status().restarts, 0, "node {id}");
        }
        wait_for("the old leader's file to go", || files(&dir).is_empty()).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_follower_that_is_down_costs_no_seal() {
        let (mut c, leader, _) = DiskCluster::without_files().await;
        let term = c.groups[&leader].status().term;
        let _down = c.net.down.lock().unwrap().insert(4);
        let adding = c.join(leader, 4).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(files(&c.dir(leader)), Vec::<String>::new());
        c.assert_never_stopped(leader, term);
        let _up = c.net.down.lock().unwrap().remove(&4);
        caught_up(adding).await;
        c.assert_holds_all(4);
        c.assert_never_stopped(leader, term);
    }

    /// While a follower is sent a file, a backup and a restore point read it and a newer
    /// snapshot replaces it: all three read it to its end, and it goes with the last of them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_file_replaced_during_a_transfer_stays_until_its_last_reader_is_done() {
        let mut c = DiskCluster::new(3).await;
        let value = "v".repeat(256 * 1024);
        let mut last = 0;
        for i in 0..12 {
            last = c.put(&format!("k{i}"), &format!("{i}{value}")).await;
        }
        c.cut(last).await;
        let leader = c.kept_leader().await;
        let engine = c.engine(leader);
        let _held = c.net.paused.lock().unwrap().insert(4);
        let adding = c.join(leader, 4).await;
        let sent = || c.net.snapshots.lock().unwrap().clone();
        wait_for("the transfer", || !sent().is_empty()).await;
        let (_, id, backup) = engine.snapshot_file(1).unwrap().unwrap();
        let restore_point = backup.clone();
        let old = backup.to_path_buf();
        assert_eq!(sent(), [(4, id.clone())]);

        let newer = c.put("k0", "newer").await;
        c.groups[&leader]
            .snapshot_through(newer, Duration::from_secs(10))
            .await
            .unwrap();
        let (_, now, _) = engine.snapshot_file(1).unwrap().unwrap();
        assert_ne!(now, id);
        let mut rows = 0;
        calimero_log::read_snapshot_file(&KEY, 1, &id, &backup, |_, _| {
            rows += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(rows, 12);

        // A crash here keeps the file the group serves, and not the one that was being sent.
        let (held, left, opened) = after_a_crash(&c.dir(leader), "k0").await;
        assert_eq!(held.as_deref(), Some("newer"));
        // A third may be there, of a build that is thrown away.
        for id in [&id, &now] {
            assert!(left.iter().any(|f| f.contains(id.as_str())), "{left:?}");
        }
        assert_eq!(opened.len(), 1);
        assert!(opened[0].contains(&now), "{opened:?}");

        drop(backup);
        let _go = c.net.paused.lock().unwrap().remove(&4);
        caught_up(adding).await;
        assert_eq!(sent(), [(4, id)], "sent once, to its end");
        assert!(old.exists(), "the restore point still reads it");
        drop(restore_point);
        wait_for("the file to go", || !old.exists()).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_crash_while_sealing_leaves_no_file_and_the_old_state() {
        let (mut c, leader, _) = DiskCluster::without_files().await;
        let dir = c.dir(leader);
        hold_build(&dir, 1, BuildPoint::Record);
        let adding = c.join(leader, 4).await;
        wait_for("a seal", || build_waiting(&dir, 1)).await;
        let (held, left, opened) = after_a_crash(&dir, "k6").await;
        release_build(&dir, 1);
        assert_eq!((held.as_deref(), left.len()), (Some("v6"), 1));
        assert_eq!(opened, Vec::<String>::new());
        caught_up(adding).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_crash_while_receiving_leaves_no_file_and_the_old_state() {
        let mut c = DiskCluster::new(3).await;
        let first = c.put("k0", "old").await;
        let leader = c.kept_leader().await;
        let lagging = if leader == 3 { 2 } else { 3 };
        let g = &c.groups[&lagging];
        assert!(g.wait_applied(first, Duration::from_secs(10)).await);
        let dir = c.stop(lagging).await;
        let value = "v".repeat(256 * 1024);
        let mut last = 0;
        for i in 0..12 {
            last = c.put(&format!("k{i}"), &format!("{i}{value}")).await;
        }
        c.cut(last).await;
        let _held = c.net.paused.lock().unwrap().insert(lagging);
        let g = c.start_node(lagging, dir).await;
        let received = c.dir(lagging);
        wait_for("the first piece", || !files(&received).is_empty()).await;
        let (held, left, opened) = after_a_crash(&received, "k0").await;
        assert_eq!((held.as_deref(), left.len()), (Some("old"), 1));
        assert_eq!(opened, Vec::<String>::new());
        let _go = c.net.paused.lock().unwrap().remove(&lagging);
        assert!(g.wait_applied(last, Duration::from_secs(20)).await);
    }

    /// The leader keeps a file; a follower's snapshots are points, which cut its log all the same.
    /// The lead moves: the old leader's file goes, and the new one serves a new node on demand.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn only_the_leader_keeps_a_file_at_rest() {
        let mut c = DiskCluster::new(3).await;
        let old = c.kept_leader().await;
        let mut last = 0;
        for i in 0..130 {
            last = c.put("n", &format!("{i}")).await;
        }
        let kept = |c: &DiskCluster, id: NodeId| files(&c.dir(id)).len();
        let others: Vec<NodeId> = (1..=3).filter(|id| *id != old).collect();
        wait_for("the leader's file alone", || {
            kept(&c, old) == 1 && others.iter().all(|id| kept(&c, *id) == 0)
        })
        .await;
        wait_for("a snapshot and a log cut on each follower", || {
            others.iter().all(|id| {
                let m = c.groups[id].metrics();
                m.snapshot.is_some_and(|l| l.index >= 100) && m.purged.is_some()
            })
        })
        .await;

        // A follower without a file starts again from its point, and writes none.
        let dir = c.stop(others[0]).await;
        let g = c.start_node(others[0], dir).await;
        assert_eq!(kept(&c, others[0]), 0);
        assert!(g.wait_applied(last, Duration::from_secs(10)).await);

        c.let_elect(|_| true);
        let _cut = c.net.down.lock().unwrap().insert(old);
        let leads = |id: &&NodeId| c.groups[*id].status().is_leader;
        wait_for("another leader", || others.iter().any(|id| leads(&id))).await;
        let _back = c.net.down.lock().unwrap().remove(&old);
        wait_for("the old leader's file to go", || kept(&c, old) == 0).await;
        let new = c.leader().await;
        assert_ne!(new, old);
        let term = c.groups[&new].status().term;
        caught_up(c.join(new, 4).await).await;
        c.assert_never_stopped(new, term);
        wait_for("the new leader's file alone", || {
            kept(&c, new) == 1 && kept(&c, 4) == 0
        })
        .await;
    }

    /// The new leader is asked for a snapshot as soon as it leads: it keeps the file it seals.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_new_leader_keeps_the_file_a_follower_waited_for() {
        let mut c = DiskCluster::new(3).await;
        let old = c.kept_leader().await;
        let (behind, next) = (old % 3 + 1, (old + 1) % 3 + 1);
        let mut last = c.put("n", "first").await;
        assert!(
            c.groups[&behind]
                .wait_applied(last, Duration::from_secs(5))
                .await
        );
        let dir = c.stop(behind).await;
        for i in 0..10 {
            last = c.put("n", &format!("{i}")).await;
        }
        for id in [old, next] {
            assert!(
                c.groups[&id]
                    .wait_applied(last, Duration::from_secs(5))
                    .await
            );
            c.groups[&id]
                .snapshot_through(last, Duration::from_secs(5))
                .await
                .unwrap();
            c.groups[&id]
                .purge_log_through(last, Duration::from_secs(5))
                .await
                .unwrap();
        }
        wait_for("the follower to let its file go", || {
            files(&c.dir(next)).is_empty()
        })
        .await;
        c.let_elect(|_| true);
        let _cut = c.net.down.lock().unwrap().insert(old);
        let g = c.start_node(behind, dir).await;
        assert!(g.wait_applied(last, Duration::from_secs(20)).await);
        assert!(c.groups[&next].status().is_leader);
        // Past the check that notes who leads.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let kept = files(&c.dir(next));
        assert_eq!(kept.len(), 1, "{kept:?}");
        let sent = c.net.snapshots.lock().unwrap().clone();
        assert!(sent.iter().any(|(_, id)| kept[0].contains(id.as_str())));
    }

    /// The point is recorded durably before the log it stands for goes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_crash_right_after_a_point_and_a_cut_keeps_the_state() {
        let c = DiskCluster::new(3).await;
        let leader = c.kept_leader().await;
        let follower = leader % 3 + 1;
        let g = &c.groups[&follower];
        // The first may still be a file: the replica had not noted who leads.
        for i in 0..2 {
            let last = c.put("k", &format!("{i}")).await;
            assert!(g.wait_applied(last, Duration::from_secs(5)).await);
            g.snapshot_through(last, Duration::from_secs(5))
                .await
                .unwrap();
            g.purge_log_through(last, Duration::from_secs(5))
                .await
                .unwrap();
            wait_for("no file", || files(&c.dir(follower)).is_empty()).await;
        }
        let (held, _, opened) = after_a_crash(&c.dir(follower), "k").await;
        assert_eq!(held.as_deref(), Some("1"));
        assert!(opened.is_empty(), "no file: {opened:?}");
    }

    /// Whoever asks for a file gets one of all that is applied, or an error: never the older
    /// file that is there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_sealed_snapshot_is_never_older_than_asked_for() {
        let c = DiskCluster::new(3).await;
        let first = c.put("k", "old").await;
        c.cut(first).await;
        let leader = c.kept_leader().await;
        let last = c.put("k", "new").await;
        for (id, g) in &c.groups {
            assert!(g.wait_applied(last, Duration::from_secs(10)).await);
            hold_build(&c.dir(*id), 1, BuildPoint::Read);
            let late = g.sealed_snapshot(Duration::from_millis(300)).await;
            let late = late.unwrap_err().to_string();
            assert!(late.contains("not sealed within"), "{late}");
            release_build(&c.dir(*id), 1);
            let (last_in, _, file) = g.sealed_snapshot(Duration::from_secs(10)).await.unwrap();
            let at = last_in.unwrap().index;
            assert!(at >= last && file.exists(), "node {id}: {at}");
            wait_for("openraft to know of it", || {
                g.metrics().snapshot.is_some_and(|l| l.index >= at)
            })
            .await;
            // Another reader of the same state shares the file.
            let again = g.sealed_snapshot(Duration::from_secs(10)).await.unwrap().2;
            assert_eq!(*again, *file);
            drop((file, again));
            let left = usize::from(*id == leader);
            wait_for("the last reader's file", || {
                files(&c.dir(*id)).len() == left
            })
            .await;
        }
    }

    /// An install replaces the state before `applied` follows.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_sealed_snapshot_is_of_the_state_though_applied_lags() {
        let c = DiskCluster::new(3).await;
        let first = c.put("k", "old").await;
        let g = &c.groups[&c.leader().await];
        let old = g.sealed_snapshot(Duration::from_secs(10)).await.unwrap();
        assert_eq!(old.0.unwrap().index, first);
        let last = c.put("k", "new").await;
        g.lag_applied(first);
        let sealed = g.sealed_snapshot(Duration::from_secs(10)).await.unwrap();
        assert_eq!(sealed.0.unwrap().index, last);
    }

    /// openraft cannot be told of the file: it is handed out all the same.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_sealed_snapshot_comes_though_the_core_has_stopped() {
        let c = DiskCluster::new(3).await;
        let last = c.put("k", "kept").await;
        let follower = c.leader().await % 3 + 1;
        let g = &c.groups[&follower];
        assert!(g.wait_applied(last, Duration::from_secs(5)).await);
        g.raft().shutdown().await.unwrap();
        let (last_in, _, file) = g.sealed_snapshot(Duration::from_secs(10)).await.unwrap();
        let at = last_in.unwrap().index;
        assert!(at >= last && file.exists());
    }

    /// Write `writes` entries of 10 KiB (as the log stores them) to a state of 3 MiB while a new node is sent it, slower
    /// than they come; the files it was sent until it had all, the holds broken for it, and the most
    /// the log held before the first of them, in the state's budgets.
    async fn joins_during(writes: usize) -> (usize, u64, f64) {
        let mut c = DiskCluster::new(3).await;
        let value = "v".repeat(256 * 1024);
        for i in 0..12 {
            let _index = c.put(&format!("k{i}"), &format!("{i}{value}")).await;
        }
        let leader = c.kept_leader().await;
        let purged = |c: &DiskCluster| c.groups[&leader].metrics().purged.map_or(0, |l| l.index);
        wait_for("a log cut", || purged(&c) > 0).await;
        // The held piece is no failed one, however long the writes take.
        (c.engine(leader)).limit_snapshot_answers(Duration::from_secs(60));
        let _held = c.net.paused.lock().unwrap().insert(4);
        let adding = c.join(leader, 4).await;
        let first_piece = || !c.net.snapshots.lock().unwrap().is_empty();
        wait_for("the transfer", first_piece).await;

        let engine = c.engine(leader);
        let small = &value[..5 * 1024];
        let broken = || c.groups[&leader].status().holds_broken;
        let mut served = BTreeSet::new();
        let mut held = 0;
        for i in 0..writes {
            let _index = c.put("n", &format!("{i}{small}")).await;
            let log = engine.log_bytes(1).unwrap().unwrap();
            if broken() == 0 {
                held = held.max(log);
            }
            let _new = served.insert(engine.snapshot_file(1).unwrap().unwrap().1);
        }
        assert!(served.len() > 3, "replaced several times over");
        // The log is checked once a second.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let before = broken();
        let _go = c.net.paused.lock().unwrap().remove(&4);
        caught_up(adding).await;
        assert_eq!(broken(), before, "it is there");
        let last = c.put("n", "last").await;
        let joined = &c.groups[&4];
        assert!(joined.wait_applied(last, Duration::from_secs(10)).await);
        let kept = joined.read_local(|m, _| m.get("k11"));
        assert!(kept.is_some_and(|v| v == format!("11{value}")));
        let sent = c.net.snapshots.lock().unwrap().clone();
        let files: BTreeSet<_> = sent.into_iter().map(|(_, id)| id).collect();
        let budget = engine.state_bytes(1).unwrap().unwrap() / 5;
        (files.len(), before, held as f64 / budget as f64)
    }

    /// The state's budget is about 610 KiB: the log grows to 900 KiB for the transfer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_transfer_holds_the_log_past_its_budget() {
        let (files, broken, _held) = joins_during(90).await;
        assert_eq!((files, broken), (1, 0));
    }

    /// Past twice the budget the hold is broken, and the node gets a newer file: once or more, by
    /// when the once-a-second checks fall between the writes, and never for less than a budget.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_node_joins_though_writes_outrun_its_first_transfer() {
        let (files, broken, held) = joins_during(300).await;
        assert!((1..=3).contains(&broken), "{broken}");
        assert_eq!(files as u64, broken + 1);
        assert!(held > 1.9, "broken at {held} budgets");
    }

    impl DiskCluster {
        /// Writes of about 200 bytes each.
        async fn put_small(&self, writes: usize) {
            for i in 0..writes {
                let _index = self.put("n", &format!("{i:0100}")).await;
            }
        }

        async fn follower(&self) -> (NodeId, NodeId) {
            let leader = self.kept_leader().await;
            (leader, leader % 3 + 1)
        }

        /// How many snapshots `id` was sent until it had everything.
        async fn sent_to(&self, id: NodeId) -> usize {
            let last = self.put("n", "last").await;
            let all = self.groups[&id].wait_applied(last, Duration::from_secs(10));
            assert!(all.await, "node {id}");
            let sent = self.net.snapshots.lock().unwrap();
            sent.iter().filter(|(to, _)| *to == id).count()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_slow_follower_holds_the_log_until_the_cap() {
        let c = DiskCluster::new(3).await;
        c.put_small(5).await;
        let (leader, slow) = c.follower().await;
        let log = || c.engine(leader).log_bytes(1).unwrap().unwrap();
        let broken = || c.groups[&leader].status().holds_broken;

        let _held = c.net.behind.lock().unwrap().insert(slow);
        while log() < SMALL_LOG.min * 3 / 2 {
            c.put_small(1).await;
        }
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(log() > SMALL_LOG.min, "held");
        let _go = c.net.behind.lock().unwrap().remove(&slow);
        assert_eq!((c.sent_to(slow).await, broken()), (0, 0));

        let _held = c.net.behind.lock().unwrap().insert(slow);
        // No further: each cap's worth of log more breaks the hold again.
        while broken() == 0 {
            c.put_small(1).await;
        }
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(log() <= SMALL_LOG.min * 2, "{}", log());
        let _go = c.net.behind.lock().unwrap().remove(&slow);
        assert_eq!((c.sent_to(slow).await, broken()), (1, 1));
    }

    /// One back soon gets the entries it missed; one down for long holds nothing, and gets one
    /// snapshot instead.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_follower_that_is_down_does_not_hold_the_log() {
        let c = DiskCluster::new(3).await;
        c.put_small(5).await;
        let (leader, down) = c.follower().await;
        let _cut = c.net.down.lock().unwrap().insert(down);
        c.put_small(5).await;
        let _back = c.net.down.lock().unwrap().remove(&down);
        assert_eq!(c.sent_to(down).await, 0);

        let had = c.groups[&down].applied();
        let _cut = c.net.down.lock().unwrap().insert(down);
        let log = || c.engine(leader).log_bytes(1).unwrap().unwrap();
        while log() < SMALL_LOG.min * 3 / 2 {
            c.put_small(1).await;
        }
        let purged = || c.groups[&leader].metrics().purged.map_or(0, |l| l.index);
        wait_for("the log to be cut past it", || purged() > had).await;
        assert_eq!(c.groups[&leader].status().holds_broken, 0);
        // Those tried while it was down.
        c.net.snapshots.lock().unwrap().clear();
        let _back = c.net.down.lock().unwrap().remove(&down);
        let sent = c.sent_to(down).await;
        assert_eq!(sent, 1, "{:?}", c.net.snapshots.lock().unwrap());
    }

    /// The leader writes the whole state for a snapshot, a follower only a record.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_leader_writes_no_file_for_less_log_than_its_state() {
        const STATE: u64 = 2 * 1024 * 1024;
        let mut config = config();
        config.snapshot_every = 1_000_000;
        config.snapshot_scale_bytes = Some(u64::MAX);
        let c = DiskCluster::with(3, &[], config).await;
        let value = "v".repeat(32 * 1024);
        for i in 0..STATE / value.len() as u64 {
            let _index = c.put(&format!("k{i}"), &value).await;
        }
        let (leader, follower) = c.follower().await;
        let covered = |id: NodeId| c.groups[&id].metrics().snapshot.map_or(0, |l| l.index);
        // One taken while the state was still written would be followed sooner.
        let last = c.put("k0", &value).await;
        (c.groups[&leader]
            .snapshot_through(last, Duration::from_secs(10))
            .await)
            .unwrap();
        let (file, record) = (covered(leader), covered(follower));
        let writes = |part: u64| part * STATE / 4 / value.len() as u64;
        for _ in 0..writes(3) {
            let _index = c.put("k0", &value).await;
        }
        wait_for("the follower's cut", || covered(follower) > record).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(covered(leader), file, "a file for less than the state");
        for _ in 0..writes(2) {
            let _index = c.put("k0", &value).await;
        }
        wait_for("the leader's file", || covered(leader) > file).await;
    }

    /// Holds each count of a size on one node, until dropped: a test that fails would wait for it.
    struct HeldCount(PathBuf);

    impl HeldCount {
        fn at(dir: PathBuf) -> Self {
            hold_build(&dir, 1, BuildPoint::Count);
            Self(dir)
        }
    }

    impl Drop for HeldCount {
        fn drop(&mut self) {
            release_build(&self.0, 1);
        }
    }

    /// A cut of a large log reads more than it may while appends wait: the size stays known all
    /// the same, or the next cut goes by the snapshot alone, past what a follower needs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_large_cut_keeps_the_log_a_slow_follower_needs() {
        const MIB: u64 = 1024 * 1024;
        let mut config = config();
        config.log_budget.min = 40 * MIB;
        config.log_budget.max = 40 * MIB;
        let c = DiskCluster::with(3, &[], config).await;
        let (leader, slow) = c.follower().await;
        let log = || c.engine(leader).log_bytes(1).unwrap();
        let purged = || c.groups[&leader].metrics().purged.map_or(0, |l| l.index);
        let value = "v".repeat(256 * 1024);
        let mut last = 0;
        while log().unwrap() < 8 * MIB {
            last = c.put("n", &value).await;
        }
        assert!(
            c.groups[&slow]
                .wait_applied(last, Duration::from_secs(10))
                .await
        );
        let _count = HeldCount::at(c.dir(leader));
        let _held = c.net.behind.lock().unwrap().insert(slow);
        // Short of the cap: past it the log is cut whatever the follower needs.
        while log().unwrap() < 48 * MIB {
            let _index = c.put("n", &value).await;
        }
        wait_for("the log to be cut", || purged() > 0).await;
        let until = tokio::time::Instant::now() + Duration::from_millis(2500);
        while tokio::time::Instant::now() < until {
            assert!(log().is_some(), "the size was lost");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let _go = c.net.behind.lock().unwrap().remove(&slow);
        assert_eq!(c.sent_to(slow).await, 0);
        assert_eq!(c.groups[&leader].status().holds_broken, 0);
    }

    /// The leader keeps trying to send it a snapshot: that holds nothing while it never answers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_follower_that_hangs_does_not_hold_the_log() {
        let c = DiskCluster::new(3).await;
        c.put_small(5).await;
        let (leader, hangs) = c.follower().await;
        let had = c.groups[&hangs].applied();
        let _hung = c.net.hung.lock().unwrap().insert(hangs);
        let purged = || c.groups[&leader].metrics().purged.map_or(0, |l| l.index);
        let log = || c.engine(leader).log_bytes(1).unwrap().unwrap();
        while log() < SMALL_LOG.min * 3 / 2 {
            c.put_small(1).await;
        }
        wait_for("the log to be cut past it", || purged() > had).await;
        let tried = || {
            let sent = c.net.snapshots.lock().unwrap();
            sent.iter().any(|(to, _)| *to == hangs)
        };
        wait_for("a transfer to it", tried).await;
        while log() < SMALL_LOG.min * 7 / 4 {
            c.put_small(1).await;
        }
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(log() <= SMALL_LOG.min, "held at {}", log());
        assert_eq!(c.groups[&leader].status().holds_broken, 0);
    }

    /// A node that answers the pieces it is sent, though no heartbeat, holds the log.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_slow_transfer_holds_the_log_by_the_pieces_answered() {
        let mut c = DiskCluster::new(3).await;
        let value = "v".repeat(256 * 1024);
        for i in 0..48 {
            let _index = c.put(&format!("k{i}"), &format!("{i}{value}")).await;
        }
        let leader = c.kept_leader().await;
        let purged = |c: &DiskCluster| c.groups[&leader].metrics().purged.map_or(0, |l| l.index);
        wait_for("a log cut", || purged(&c) > 0).await;
        // The leader may send a file its last check called fresh, whatever was written since.
        let sealed = c.groups[&leader].sealed_snapshot(Duration::from_secs(10));
        let _file = sealed.await.unwrap();
        (c.net.piece_ms).store(750, std::sync::atomic::Ordering::Relaxed);
        let adding = c.join(leader, 4).await;
        wait_for("the transfer", || {
            !c.net.snapshots.lock().unwrap().is_empty()
        })
        .await;
        // Only now: the leader learns from an append's answer that it needs a snapshot.
        let _mute = c.net.mute.lock().unwrap().insert(4);
        let (at, _, _file) = c.engine(leader).snapshot_file(1).unwrap().unwrap();
        let small = &value[..16 * 1024];
        // Past the time a heartbeat's answer counts, so only the pieces hold the log.
        tokio::time::sleep(Duration::from_secs(3)).await;
        // More than the log's budget of 1 MiB after the snapshot, less than twice that.
        for _ in 0..84 {
            let _index = c.put("n", small).await;
        }
        let sending = |c: &DiskCluster| c.groups[&4].applied() < at;
        while sending(&c) {
            assert!(purged(&c) <= at, "cut to {} while {at} is sent", purged(&c));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _heard = c.net.mute.lock().unwrap().remove(&4);
        c.net
            .piece_ms
            .store(0, std::sync::atomic::Ordering::Relaxed);
        caught_up(adding).await;
    }
}

/// Once a node ends its proposals, one that waits behind another is refused at once as never taken,
/// and one handed to Raft before stays in flight.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_entry_that_waits_as_the_proposals_end_is_refused_as_not_taken() {
    let c = cluster(3).await;
    let _first = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let g = Arc::clone(&c.groups[&lid]);
    let others: Vec<NodeId> = c.groups.keys().copied().filter(|id| *id != lid).collect();
    c.net.down.lock().unwrap().extend(&others);
    let last = g.status().last_log;
    let set = |entry: &'static str| {
        let g = Arc::clone(&g);
        let build = |_: &Kv, _: u64| Proposal::Append(entry.as_bytes().to_vec());
        let until = tokio::time::Instant::now() + Duration::from_secs(8);
        tokio::spawn(async move { g.propose(build, until).await })
    };
    let on_its_way = set("b=1");
    while g.status().last_log == last {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let waits = set("c=1");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let ended = tokio::time::Instant::now();
    g.end_proposals();
    let refused = waits.await.unwrap();
    assert!(
        matches!(refused, Err(WriteError::NotLeader { leader: None })),
        "{refused:?}"
    );
    assert!(ended.elapsed() < Duration::from_secs(2));
    c.net.down.lock().unwrap().clear();
    let _made = on_its_way.await.unwrap().unwrap();
    assert_eq!(get(&g, "b"), Some("1".into()));
    assert_eq!(get(&g, "c"), None);
}

/// A voter change that outlasts its caller holds back this node's proposals until it came.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proposals_stay_held_until_a_voter_change_given_up_on_ends() {
    let c = cluster(3).await;
    let _first = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let g = &c.groups[&lid];
    let within = |ms| tokio::time::Instant::now() + Duration::from_millis(ms);
    let held = g.hold_proposals(within(5_000)).await.unwrap();
    let others = c.groups.keys().copied().filter(|id| *id != lid);
    c.net.down.lock().unwrap().extend(others);
    let changed = g.change_voters_held(held, [lid].into(), within(300)).await;
    assert!(matches!(changed, Err(WriteError::TimedOut { .. })));
    let e = g.hold_proposals(within(300)).await.unwrap_err();
    assert!(e.to_string().contains("earlier proposal"), "{e}");
    c.net.down.lock().unwrap().clear();
    let _held = g.hold_proposals(within(10_000)).await.unwrap();
    assert_eq!(g.status().voters, [lid]);
}

/// A hold of the proposals vouches for no later term: another leader may have written in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hold_from_before_the_lead_was_lost_and_won_again_changes_no_voters() {
    let c = cluster(1).await;
    let _first = put(&c, "a", "1").await;
    let g = &c.groups[&leader(&c).await];
    let within = |ms| tokio::time::Instant::now() + Duration::from_millis(ms);
    let held = g.hold_proposals(within(5_000)).await.unwrap();
    let term = g.metrics().current_term;
    let engine = c.net.engines.read().unwrap()[&g.node_id()].clone();
    let other = openraft::raft::AppendEntriesRequest {
        vote: openraft::Vote::new_committed(term + 1, 99),
        prev_log_id: None,
        entries: Vec::new(),
        leader_commit: None,
    };
    let _answer = engine.handle_rpc(1, RpcRequest::Append(other)).await;
    for _ in 0..200 {
        if g.metrics().current_term > term + 1 && g.status().is_leader {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(g.status().is_leader, "it leads no more");
    let voters: std::collections::BTreeSet<_> = [g.node_id()].into();
    let changed = g
        .change_voters_held(held, voters.clone(), within(5_000))
        .await;
    assert!(
        matches!(changed, Err(WriteError::Unavailable(_))),
        "{changed:?}"
    );
    let held = g.hold_proposals(within(5_000)).await.unwrap();
    let _held = (g.change_voters_held(held, voters, within(5_000)).await).unwrap();
}

/// A leader voted down leaves a voter change undecided in its log, which Raft does not answer:
/// its proposals are held no longer. Meanwhile each one ends at its own deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_voted_down_holds_no_proposals_for_an_undecided_voter_change() {
    let c = cluster(3).await;
    let _first = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let g = &c.groups[&lid];
    let within = |ms| tokio::time::Instant::now() + Duration::from_millis(ms);
    let written = |deadline| g.propose(|_, _| Proposal::Append(b"a=2".to_vec()), deadline);
    let held = g.hold_proposals(within(5_000)).await.unwrap();
    let others = c.groups.keys().copied().filter(|id| *id != lid);
    c.net.down.lock().unwrap().extend(others.clone());
    let changed = g.change_voters_held(held, [lid].into(), within(500)).await;
    assert!(matches!(changed, Err(WriteError::TimedOut { .. })));
    let locked = "earlier proposal";
    let e = written(within(300)).await.unwrap_err();
    assert!(e.to_string().contains(locked), "{e}");

    vote_down(&c, lid, others.clone().next().unwrap()).await;
    let e = written(within(1_000)).await.unwrap_err();
    assert!(!e.to_string().contains(locked), "{e}");
}

/// Leader `lid` hears another voter's later vote.
async fn vote_down(c: &Cluster, lid: NodeId, by: NodeId) {
    let g = &c.groups[&lid];
    let raft = g.raft();
    let last = raft.with_raft_state(|st| st.log_ids.last().cloned());
    let last = last.await.unwrap();
    let candidate = openraft::Vote::new(1_000, by);
    let engine = c.net.engines.read().unwrap()[&lid].clone();
    for _ in 0..50 {
        let vote = openraft::raft::VoteRequest::new(candidate, last);
        let _answer = engine.handle_rpc(1, RpcRequest::Vote(vote)).await;
        if !g.status().is_leader {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("it still leads");
}

/// A voter change whose leader is voted down is answered then, as one that may still commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voter_change_is_answered_once_its_leader_is_voted_down() {
    let c = cluster(3).await;
    let _first = put(&c, "a", "1").await;
    let lid = leader(&c).await;
    let g = Arc::clone(&c.groups[&lid]);
    let others: Vec<NodeId> = c.groups.keys().copied().filter(|id| *id != lid).collect();
    c.net.down.lock().unwrap().extend(&others);
    let last = g.status().last_log;
    let until = tokio::time::Instant::now() + Duration::from_secs(10);
    let changing = Arc::clone(&g);
    let change = tokio::spawn(async move { changing.change_voters([lid].into(), until).await });
    while g.status().last_log == last {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    vote_down(&c, lid, others[0]).await;
    let deposed = tokio::time::Instant::now();
    let changed = change.await.unwrap();
    let took = deposed.elapsed();
    assert!(
        matches!(changed, Err(WriteError::Unavailable(_))),
        "{changed:?} after {took:?}"
    );
    assert!(took < Duration::from_secs(2), "{took:?}");
}

/// A follower whose install of a snapshot takes longer than its leader waits for one answer.
mod slow_installs {
    use super::*;
    use calimero_log::types::{TypeConfig, Vote};
    use openraft::raft::{AppendEntriesRequest, StreamAppendError};

    const ANSWER: Duration = Duration::from_millis(500);
    const SOON: Duration = Duration::from_secs(3); // the next question, and time to spare
    const WHOLE: Duration = Duration::from_secs(10);

    /// Three nodes that wait `ANSWER` for the answer to each piece of a snapshot, and a fourth
    /// being added, whose installs take `install`.
    struct Joining {
        c: DiskCluster,
        lid: NodeId,
        /// The log index the fourth must reach.
        index: u64,
    }

    impl Joining {
        async fn new(install: Duration) -> Self {
            let mut c = DiskCluster::new(3).await;
            let mut last = 0;
            for i in 0..5 {
                last = c.put(&format!("k{i}"), "v").await;
            }
            for (id, g) in &c.groups {
                assert!(g.wait_applied(last, WHOLE).await);
                g.snapshot_through(last, WHOLE).await.unwrap();
                g.purge_log_through(last, WHOLE).await.unwrap();
                c.net.engines.read().unwrap()[id].limit_snapshot_answers(ANSWER);
            }
            let dir = tempfile::tempdir().unwrap();
            calimero_log::testing::slow_installs(dir.path(), install);
            let _g4 = c.start_node(4, dir).await;
            let lid = c.leader().await;
            let index = c.groups[&lid]
                .add_learner_unwaited(4, "node-4".into(), calimero_log::testing::soon())
                .await
                .unwrap();
            Self { c, lid, index }
        }

        /// One whose leader has sent the whole snapshot and asks for the install, again and
        /// again, with nothing it sends node 4 arriving any more.
        async fn silent(install: Duration) -> Self {
            let j = Self::new(install).await;
            wait_for("the leader to ask", || j.asked() > 0).await;
            let _new = j.c.net.silent.lock().unwrap().insert((j.lid, 4));
            let heard = j.asked();
            wait_for("two questions nobody hears", || j.asked() > heard + 1).await;
            j
        }

        fn heard_again(&self) {
            self.c.net.silent.lock().unwrap().clear();
        }

        fn sent(&self) -> usize {
            self.c.net.snapshots.lock().unwrap().len()
        }

        fn asked(&self) -> usize {
            let named = self.c.net.named.lock().unwrap();
            named.iter().filter(|n| **n == (self.lid, 4)).count()
        }

        fn installed(&self) -> bool {
            self.c.groups[&4].read_local(|m, _| m.get("k0")).is_some()
        }

        async fn there(&self, within: Duration) -> bool {
            let by = tokio::time::Instant::now() + within;
            let leader = &self.c.groups[&self.lid];
            leader.wait_caught_up(4, Some(self.index), by).await.is_ok()
        }

        /// The leader asks no more: at most the one sent as the transfer ended.
        async fn asks_no_more(&self) {
            tokio::time::sleep(ANSWER).await;
            let asked = self.asked();
            tokio::time::sleep(4 * ANSWER).await;
            assert_eq!(self.asked(), asked, "asked on after the transfer ended");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_snapshot_that_installs_slowly_is_sent_once() {
        let j = Joining::new(Duration::from_secs(3)).await;
        assert!(j.there(WHOLE).await);
        assert_eq!(j.sent(), 1, "sent again while it was installed");
    }

    /// One transfer is enough, whatever newer snapshots are taken meanwhile.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_node_gets_there_while_newer_snapshots_are_taken() {
        let j = Joining::new(Duration::from_millis(1_500)).await;
        let started = std::time::Instant::now();
        let mut newer = 0;
        while !j.there(Duration::ZERO).await {
            assert!(
                started.elapsed() < WHOLE,
                "not there after {newer} newer snapshots, {} sent",
                j.sent()
            );
            let last = j.c.put("n", &format!("{newer}")).await;
            let leader = &j.c.groups[&j.lid];
            leader.snapshot_through(last, WHOLE).await.unwrap();
            newer += 1;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert!(
            newer > 1 && j.sent() == 1,
            "{newer} newer, {} sent",
            j.sent()
        );
    }

    /// The question confirms no more than the follower has on its disk, and nothing to a leader
    /// of an earlier term.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_follower_says_it_has_a_snapshot_only_once_it_is_installed() {
        async fn ask(j: &Joining, vote: Vote, prev: Option<LogId>) -> RpcResponse {
            let engine = Arc::clone(&j.c.net.engines.read().unwrap()[&4]);
            let append = RpcRequest::Append(AppendEntriesRequest::<TypeConfig> {
                vote,
                prev_log_id: prev,
                entries: Vec::new(),
                leader_commit: None,
            });
            engine.handle_rpc(1, append).await
        }
        let j = Joining::new(Duration::from_secs(2)).await;
        let m = j.c.groups[&j.lid].metrics();
        wait_for("the leader to ask", || j.asked() > 0).await;
        assert!(!j.installed());
        let answer = ask(&j, m.vote, m.snapshot).await;
        assert!(j.installed(), "{answer:?} before the install");
        assert!(
            matches!(&answer, RpcResponse::Append(Ok(at)) if *at == m.snapshot),
            "{answer:?}"
        );

        let _down = j.c.net.down.lock().unwrap().insert(j.lid);
        wait_for("a new leader to reach node 4", || {
            j.c.groups[&4].metrics().vote > m.vote
        })
        .await;
        let answer = ask(&j, m.vote, m.snapshot).await;
        assert!(
            matches!(&answer, RpcResponse::Append(Err(StreamAppendError::HigherVote(v))) if *v > m.vote),
            "{answer:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_new_leader_counts_a_snapshot_only_once_it_is_installed() {
        let j = Joining::new(Duration::from_secs(4)).await;
        let snapshot = j.c.groups[&j.lid].metrics().snapshot;
        wait_for("the leader to ask", || j.asked() > 0).await;
        let _down = j.c.net.down.lock().unwrap().insert(j.lid);
        let mut led = false;
        while !j.installed() {
            for g in j.c.groups.values().filter(|g| g.node_id() != j.lid) {
                let m = g.metrics();
                let Some(followers) = m.replication.filter(|_| m.state.is_leader()) else {
                    continue;
                };
                led = true;
                let at = followers.get(&4).copied().flatten();
                assert!(at < snapshot || j.installed(), "{at:?} before the install");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(led, "nobody led before the install ended");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_silent_node_is_there_soon_after_it_is_heard_again() {
        let j = Joining::silent(Duration::from_secs(2)).await;
        wait_for("the install", || j.installed()).await;
        assert!(!j.there(4 * ANSWER).await, "nothing it answers arrives");
        j.heard_again();
        assert!(j.there(SOON).await, "installed while it was silent");
        assert_eq!(j.sent(), 1);

        let j = Joining::silent(Duration::from_secs(4)).await;
        assert!(!j.installed());
        j.heard_again();
        wait_for("the install", || j.installed()).await;
        assert!(j.there(SOON).await, "still installing when heard again");
        assert_eq!(j.sent(), 1);
    }

    /// A leader that waits for an install keeps no file for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_file_that_was_sent_goes_while_it_is_installed() {
        let j = Joining::new(Duration::from_secs(4)).await;
        let engine = Arc::clone(&j.c.net.engines.read().unwrap()[&j.lid]);
        let file = (engine.snapshot_file(1).unwrap().unwrap().2).to_path_buf();
        wait_for("the leader to ask", || j.asked() > 0).await;
        let last = j.c.put("n", "newer").await;
        let leader = &j.c.groups[&j.lid];
        leader.snapshot_through(last, WHOLE).await.unwrap();
        wait_for("the replaced file to go", || !file.exists()).await;
        assert!(!j.installed(), "it went only with the transfer");
        assert!(j.there(WHOLE).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_node_whose_copy_is_new_gets_the_snapshot_again() {
        let j = Joining::silent(Duration::from_secs(2)).await;
        let engine = Arc::clone(&j.c.net.engines.read().unwrap()[&4]);
        engine.remove_group(1).await.unwrap();
        let empty = DiskKv {
            state: None,
            applies: Arc::default(),
            skew: false,
        };
        let g4 = engine.start_group(1, empty).await.unwrap();
        assert_eq!(g4.read_local(|m, _| m.get("k0")), None);
        j.heard_again();
        assert!(j.there(WHOLE).await);
        assert_eq!(g4.read_local(|m, _| m.get("k0")), Some("v".into()));
        assert_eq!(j.sent(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_node_whose_install_fails_gets_the_snapshot_again() {
        let j = Joining::new(Duration::from_secs(1)).await;
        wait_for("the leader to ask", || j.asked() > 0).await;
        let mut received = std::fs::read_dir(j.c.dirs[&4].path().join("snapshots")).unwrap();
        let file = received.next().unwrap().unwrap().path();
        assert!(!j.installed());
        std::fs::remove_file(file).unwrap();
        assert!(j.there(WHOLE).await);
        assert!(j.installed());
        assert!(j.c.groups[&4].status().restarts > 0, "the install failed");
        assert!(j.sent() > 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_node_restarted_while_it_installs_gets_there() {
        let mut j = Joining::new(Duration::from_secs(1)).await;
        wait_for("the leader to ask", || j.asked() > 0).await;
        let _g4 = j.c.restart(4).await;
        assert!(j.there(WHOLE).await);
        assert!(j.installed());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_leader_that_steps_down_asks_no_more() {
        let j = Joining::silent(Duration::from_secs(2)).await;
        let voters = (1..=3).filter(|id| *id != j.lid);
        (j.c.net.silent.lock().unwrap()).extend(voters.map(|id| (j.lid, id)));
        let old = &j.c.groups[&j.lid];
        wait_for("another leader", || !old.status().is_leader).await;
        j.asks_no_more().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_node_taken_out_is_asked_no_more() {
        let j = Joining::silent(Duration::from_secs(2)).await;
        j.c.groups[&j.lid]
            .remove_learners(BTreeSet::from([4]), calimero_log::testing::soon())
            .await
            .unwrap();
        j.asks_no_more().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_node_that_stops_asks_no_more() {
        let j = Joining::silent(Duration::from_secs(2)).await;
        let engine = Arc::clone(&j.c.net.engines.read().unwrap()[&j.lid]);
        engine.shutdown().await;
        j.asks_no_more().await;
    }
}

/// Three nodes that may hand their lead on, one entry written, the leader and a follower.
async fn may_hand_on() -> (Cluster, NodeId, NodeId) {
    let c = cluster(3).await;
    for engine in c.net.engines.read().unwrap().values() {
        engine.set_transfer_leader(true);
    }
    let _ = put(&c, "a", "1").await;
    let old = leader(&c).await;
    (c, old, old % 3 + 1)
}

/// The leader refuses to hand its lead to `to` within `wait`, having asked no node, and leads on.
async fn leads_on(c: &Cluster, old: NodeId, to: NodeId, wait: Duration) -> String {
    let (g, term) = (&c.groups[&old], c.groups[&old].status().term);
    let deadline = tokio::time::Instant::now() + wait;
    let refused = g.transfer_leader(to, deadline).await.unwrap_err();
    let sent = c.net.transfers.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(sent, 0, "{refused}");
    let _ = put(c, "b", "2").await;
    let now = g.status();
    assert!(now.is_leader && now.term == term, "{now:?}");
    refused.to_string()
}

/// A lead handed on is taken by the voter named, which holds every write answered before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_hands_its_lead_to_the_voter_named() {
    let (c, old, to) = may_hand_on().await;
    for (from, to) in [(old, to), (to, old)] {
        let _ = put(&c, "k", &from.to_string()).await;
        let g = &c.groups[&from];
        let soon = calimero_log::testing::soon();
        let term = g.transfer_leader(to, soon).await.unwrap();
        assert_eq!(g.led_by_another(term, soon).await.unwrap(), to);
        // The others may hear of the new leader before its own status names it.
        let mut now = c.groups[&to].status();
        wait_for("the voter named leads", || {
            now = c.groups[&to].status();
            now.is_leader
        })
        .await;
        assert_eq!(now.term, c.groups[&from].status().term, "{now:?}");
        let read = c.groups[&to].read_strong(|m, _| m.map.get("k").cloned());
        assert_eq!(read.await.unwrap(), Some(from.to_string()));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lead_is_not_handed_to_a_voter_that_is_down() {
    let (c, old, to) = may_hand_on().await;
    let _down = c.net.down.lock().unwrap().insert(to);
    let refused = leads_on(&c, old, to, Duration::from_secs(5)).await;
    assert!(refused.contains("does not answer"), "{refused}");
}

/// The wait for a voter that does not answer ends at the deadline, not a heartbeat later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hand_over_waits_no_longer_than_its_deadline() {
    let c = slow_cluster(2_000, true).await;
    let old = leader(&c).await;
    let to = old % 3 + 1;
    let _down = c.net.down.lock().unwrap().insert(to);
    let asked = tokio::time::Instant::now();
    let refused = c.groups[&old].transfer_leader(to, asked + Duration::from_millis(200));
    let refused = refused.await.unwrap_err();
    assert!(asked.elapsed() < Duration::from_secs(1), "{refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lead_is_not_handed_to_a_voter_that_is_behind() {
    let (c, old, to) = may_hand_on().await;
    let _behind = c.net.behind.lock().unwrap().insert(to);
    let _ = put(&c, "k", "v").await;
    let refused = leads_on(&c, old, to, Duration::from_secs(1)).await;
    assert!(refused.contains("catch up"), "{refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lead_is_not_handed_on_while_the_members_change_or_to_a_learner() {
    let (mut c, old, to) = may_hand_on().await;
    let dir = tempfile::tempdir().unwrap();
    let (_e, g4) = start_node(&c.net, 4, &dir).await;
    let _ = c.groups.insert(4, g4);
    let g = Arc::clone(&c.groups[&old]);
    let soon = calimero_log::testing::soon();
    g.add_learner(4, "node-4".into(), soon).await.unwrap();
    let wait = Duration::from_secs(5);
    let refused = leads_on(&c, old, 4, wait).await;
    assert!(refused.contains("not another voter"), "{refused}");
    // No majority answers the change, so it is written and does not commit.
    let others: Vec<NodeId> = (1..=4).filter(|id| *id != old).collect();
    c.net.behind.lock().unwrap().extend(&others);
    let changing = tokio::time::Instant::now() + Duration::from_millis(300);
    let voters = BTreeSet::from([old, to, 4]);
    let _late = g.change_voters(voters, changing).await.unwrap_err();
    let refused = g.transfer_leader(to, tokio::time::Instant::now() + wait);
    let refused = refused.await.unwrap_err().to_string();
    assert!(refused.contains("members are changing"), "{refused}");
}

/// The members change while the leader waits for the voter's log: it asks nobody and leads on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_voter_of_the_present_membership_is_asked_to_lead() {
    let (c, old, to) = may_hand_on().await;
    let _behind = c.net.behind.lock().unwrap().insert(to);
    let _ = put(&c, "k", "v").await;
    let g = Arc::clone(&c.groups[&old]);
    let soon = calimero_log::testing::soon();
    let asking = tokio::spawn({
        let g = Arc::clone(&g);
        async move { g.transfer_leader(to, soon).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!asking.is_finished(), "it waits for the voter's log");
    let voters: BTreeSet<NodeId> = (1..=3).filter(|id| *id != to).collect();
    let held = g.hold_proposals(soon).await.unwrap();
    let _held = g.change_voters_held(held, voters, soon).await.unwrap();
    assert!(c.net.behind.lock().unwrap().remove(&to));

    let refused = asking.await.unwrap().unwrap_err().to_string();
    assert!(refused.contains("members are changing"), "{refused}");
    let sent = c.net.transfers.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(sent, 0);
    assert!(g.status().is_leader);
}

/// Writes sent while the lead is handed on: every one answered as done is in the new leader's state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_answered_during_a_hand_over_is_held_by_the_new_leader() {
    let (c, old, to) = may_hand_on().await;
    let g = Arc::clone(&c.groups[&old]);
    let writer = tokio::spawn({
        let g = Arc::clone(&g);
        async move {
            let (mut done, mut refused) = (Vec::new(), 0);
            for n in 0.. {
                let cmd = format!("w{n}=x").into_bytes();
                let soon = calimero_log::testing::soon();
                let written = g.propose(|_, _| Proposal::Append(cmd.clone()), soon);
                match written.await {
                    Ok(_) => done.push(format!("w{n}")),
                    Err(_) if refused > 20 => break,
                    Err(_) => refused += 1,
                }
            }
            done
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let soon = calimero_log::testing::soon();
    let term = g.transfer_leader(to, soon).await.unwrap();
    assert_eq!(g.led_by_another(term, soon).await.unwrap(), to);
    let done = writer.await.unwrap();
    assert!(!done.is_empty());
    let held = c.groups[&to].read_strong(|m, _| m.map.clone());
    let held = held.await.unwrap();
    for key in done {
        assert!(held.contains_key(&key), "{key}");
    }
}

/// A Raft core that starts on a node about to stop, again or for a group it opens, stands for no
/// election either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_core_started_on_a_node_about_to_stop_stands_for_no_election() {
    let (mut c, old, again) = may_hand_on().await;
    let opened = (1..=3).find(|id| ![old, again].contains(id)).unwrap();
    let engine = c.net.engines.write().unwrap().remove(&opened).unwrap();
    engine.shutdown().await;
    drop((engine, c.groups.remove(&opened)));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let wire = Arc::new(Wire(Arc::clone(&c.net), opened));
    let dir = c.dirs[opened as usize - 1].path();
    let engine = Engine::open(opened, dir, &KEY, wire, config()).unwrap();
    engine.take_no_lead();
    let group = engine.start_group(1, Kv::default()).await.unwrap();
    let _prev = c.groups.insert(opened, group);
    let _prev = c.net.engines.write().unwrap().insert(opened, engine);

    c.net.engines.read().unwrap()[&again].take_no_lead();
    assert!(c.groups[&again].restart_for_test().await);
    let _down = c.net.down.lock().unwrap().insert(old);
    let term = c.groups[&old].status().term;
    // Longer than two elections.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let now = [again, opened].map(|n| c.groups[&n].status().term);
    assert_eq!(now, [term; 2], "one of them stood");
}

/// A node about to stop takes no lead, offered or by election; the others elect a leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_about_to_stop_takes_no_lead() {
    let (c, old, to) = may_hand_on().await;
    let engine = Arc::clone(&c.net.engines.read().unwrap()[&to]);
    engine.take_no_lead();
    let wait = Duration::from_millis(100);
    assert!(!c.groups[&to].wait_for_leader(wait).await.unwrap());
    let soon = calimero_log::testing::soon();
    let term = c.groups[&old].transfer_leader(to, soon).await.unwrap();
    let next = c.groups[&to].led_by_another(term, soon).await.unwrap();
    assert_ne!(next, to);
    let other = (1..=3).find(|id| ![to, next].contains(id)).unwrap();
    let _heard = c.groups[&other].led_by_another(term, soon).await.unwrap();
    // The end of a wait for a leader turns its elections on no more.
    assert!(c.groups[&other].wait_for_leader(wait).await.unwrap());
    c.net.engines.read().unwrap()[&other].take_no_lead();
    let _down = c.net.down.lock().unwrap().insert(next);
    // Longer than two elections: the two that are left would elect one of them if they stood.
    let watched = std::time::Instant::now();
    while watched.elapsed() < Duration::from_millis(1_500) {
        assert!([other, to].iter().all(|n| !c.groups[n].status().is_leader));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(c.net.down.lock().unwrap().remove(&next));
    let _ = put(&c, "after", "1").await;
}

mod held_logs {
    use calimero_log::LogRead;

    use super::*;

    impl DiskCluster {
        fn on(&self, id: NodeId) -> Arc<Engine> {
            Arc::clone(&self.net.engines.read().unwrap()[&id])
        }

        /// Write until the log of node 1 would take `budgets` more, one check of it at least.
        async fn fill(&self, budgets: u64) -> u64 {
            let (mut last, mut written) = (0, 0);
            while written < SMALL_LOG.min * budgets {
                last = self.put("n", &"v".repeat(200)).await;
                written += 200;
            }
            tokio::time::sleep(Duration::from_millis(2500)).await;
            last
        }
    }

    fn read(engine: &Engine, after: u64) -> Option<Vec<u64>> {
        match engine.applied_entries(1, Some(after), usize::MAX).unwrap() {
            LogRead::Entries { entries, .. } => {
                Some(entries.iter().map(|e| e.log_id.index).collect())
            }
            LogRead::Cut => None,
            LogRead::Behind => panic!("not applied here"),
        }
    }

    /// Set before the group starts, moved, let go, and gone with the group.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_held_log_stays_readable_until_it_is_let_go() {
        let mut c = DiskCluster::new(1).await;
        let first = c.put("n", "first").await;
        let dir = c.stop(1).await;
        let engine = Engine::open(
            1,
            dir.path(),
            &KEY,
            Arc::new(Wire(Arc::clone(&c.net), 1)),
            config(),
        )
        .unwrap();
        engine.hold_log(1, first);
        let machine = || DiskKv {
            state: None,
            applies: Arc::default(),
            skew: false,
        };
        let group = engine.start_group(1, machine()).await.unwrap();
        let _prev = c.dirs.insert(1, dir);
        let _prev = c.groups.insert(1, Arc::clone(&group));
        let _prev = c
            .net
            .engines
            .write()
            .unwrap()
            .insert(1, Arc::clone(&engine));

        let last = c.fill(6).await;
        let held: Vec<u64> = (first + 1..=last).collect();
        assert_eq!(read(&engine, first), Some(held));
        let log = || engine.log_bytes(1).unwrap().unwrap();
        assert!(log() > SMALL_LOG.min * 4, "{}", log());

        engine.hold_log(1, last - 30);
        let last = c.fill(2).await;
        assert_eq!(read(&engine, first), None, "the hold moved on");
        engine.release_log(1);
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(log() <= SMALL_LOG.min, "{}", log());
        assert_eq!(read(&engine, last), Some(vec![]));
        assert_eq!(group.status().holds_broken, 0);

        engine.hold_log(1, 1);
        engine.remove_group(1).await.unwrap();
        let group = engine.start_group(1, machine()).await.unwrap();
        (group.initialize([(1, "node-1".to_owned())].into()))
            .await
            .unwrap();
        let _prev = c.groups.insert(1, group);
        let _last = c.fill(4).await;
        assert!(
            log() <= SMALL_LOG.min,
            "forgotten with the group: {}",
            log()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_entry_committed_and_not_applied_is_not_read() {
        let c = DiskCluster::new(1).await;
        let first = c.put("n", "first").await;
        let dir = c.dirs[&1].path().to_owned();
        calimero_log::testing::hold_apply(&dir, 1);
        let soon = tokio::time::Instant::now() + Duration::from_millis(500);
        let late = c.groups[&1].propose(|_, _| Proposal::Append(b"n=late".to_vec()), soon);
        assert!(late.await.is_err());
        assert!(c.groups[&1].status().last_log > Some(first));
        assert_eq!(read(&c.on(1), first), Some(vec![]));
        calimero_log::testing::release_apply(&dir, 1);
        assert!(
            c.groups[&1]
                .wait_applied(first + 1, Duration::from_secs(5))
                .await
        );
        assert_eq!(read(&c.on(1), first), Some(vec![first + 1]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn entries_under_a_state_put_in_place_are_not_read() {
        let c = DiskCluster::new(1).await;
        let first = c.put("n", "first").await;
        let last = c.put("n", "last").await;
        assert_eq!(read(&c.on(1), first), Some(vec![last]));
        let row = PortableRow::Plain {
            key: b"n".to_vec(),
            value: b"restored".to_vec(),
        };
        let _rows = c.groups[&1].replace_state_rows(|put| put(row)).unwrap();
        assert_eq!(read(&c.on(1), first), None);
        assert_eq!(read(&c.on(1), last), None, "nor is there nothing newer");
        let next = c.put("n", "next").await;
        assert_eq!(read(&c.on(1), first), None);
        assert_eq!(read(&c.on(1), last), None);
        assert_eq!(read(&c.on(1), next), Some(vec![]));
        let after = c.put("n", "after").await;
        assert_eq!(read(&c.on(1), next), Some(vec![after]));
    }

    /// What was proven is said of the state it was proven of alone, also after a restart.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_last_index_proven_goes_with_the_state() {
        let mut c = DiskCluster::new(1).await;
        let _first = c.put("n", "first").await;
        let last = c.put("n", "last").await;
        let proven = |c: &DiskCluster| c.groups[&1].digests_after(0).unwrap().proven;
        let applied = |c: &DiskCluster| c.groups[&1].digests().unwrap().applied;
        let at = applied(&c);
        assert_eq!((at.index, proven(&c)), (last, None));
        let other = calimero_log::DigestAt {
            digest: calimero_log::StateDigest::default(),
            ..at
        };
        c.groups[&1].note_proven(other).unwrap();
        assert_eq!(proven(&c), None, "not of this state");
        c.groups[&1].note_proven(at).unwrap();
        assert_eq!(proven(&c), Some(last));
        drop(c.restart(1).await);
        assert_eq!(proven(&c), Some(last));
        // The leader's own first entry applied: later, it writes the digest dropped below again.
        let own = c.groups[&1].wait_applied(last + 1, Duration::from_secs(5));
        assert!(own.await);

        let state = c.groups[&1].state().clone();
        let mut tx = StateTx::new(&state);
        tx.put(b"n".to_vec(), b"changed".to_vec());
        tx.commit().unwrap();
        drop(state);
        for _ in 0..2 {
            drop(c.restart(1).await);
            assert_eq!(proven(&c), None, "rows changed outside the log");
        }
        let _leads = c.leader().await;

        let row = PortableRow::Plain {
            key: b"n".to_vec(),
            value: b"restored".to_vec(),
        };
        let _rows = c.groups[&1].replace_state_rows(|put| put(row)).unwrap();
        assert_eq!(proven(&c), None, "another state");
        c.groups[&1].note_proven(at).unwrap();
        assert_eq!(proven(&c), None, "of the state before, noted late");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_proof_noted_after_the_group_was_removed_leaves_nothing() {
        let c = DiskCluster::new(1).await;
        let _last = c.put("n", "last").await;
        let (engine, group) = (c.on(1), Arc::clone(&c.groups[&1]));
        let at = group.digests().unwrap().applied;
        engine.remove_group(1).await.unwrap();
        group.note_proven(at).unwrap();
        assert!(engine.stored_groups().unwrap().is_empty());
    }

    /// After a start no new entry comes to an idle group: the quiet time counts from the start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_sealed_snapshot_of_a_group_idle_since_its_start_waits_no_more() {
        let mut c = DiskCluster::new(3).await;
        let last = c.put("n", "last").await;
        assert_ne!(last % calimero_log::digest::DIGEST_EVERY, 0);
        let follower = c.leader().await % 3 + 1;
        let g = &c.groups[&follower];
        assert!(g.wait_applied(last, Duration::from_secs(5)).await);
        let g = c.restart(follower).await;
        let quiet = Duration::from_secs(3);
        tokio::time::sleep(quiet).await;
        assert_eq!((g.applied(), g.since_applied()), (last, None));
        let began = std::time::Instant::now();
        let sealed = g.sealed_snapshot_at_digest(Duration::from_secs(10), quiet);
        assert_eq!(sealed.await.unwrap().0.unwrap().index, last);
        assert!(began.elapsed() < quiet, "{:?}", began.elapsed());
    }

    /// A follower that was down for long gets the state, and none of the entries before it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn entries_that_came_by_snapshot_are_not_read() {
        let c = DiskCluster::new(3).await;
        let first = c.put("n", "first").await;
        let down = c.leader().await % 3 + 1;
        assert!(
            c.groups[&down]
                .wait_applied(first, Duration::from_secs(5))
                .await
        );
        c.on(down).hold_log(1, first);
        let _cut = c.net.down.lock().unwrap().insert(down);
        let last = c.fill(4).await;
        let _back = c.net.down.lock().unwrap().remove(&down);
        assert!(
            c.groups[&down]
                .wait_applied(last, Duration::from_secs(10))
                .await
        );
        assert!(!c.net.snapshots.lock().unwrap().is_empty());
        assert_eq!(read(&c.on(down), first), None);
        let next = c.put("n", "next").await;
        assert!(
            c.groups[&down]
                .wait_applied(next, Duration::from_secs(5))
                .await
        );
        assert_eq!(read(&c.on(down), next - 1), Some(vec![next]));
    }
}
