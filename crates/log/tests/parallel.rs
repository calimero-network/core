//! Parallel builds (`Group::propose_parallel`): runs of one group run at once, each on the
//! state ahead of the log when it began, and are appended one at a time in that order, each
//! checked against the state it follows. Three engines in one process.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use calimero_log::{
    BoxFuture, Config, Engine, Group, GroupId, GroupState, Machine, NodeId, Proposal, RpcRequest,
    RpcResponse, StateTx, Step, Stepped, Transport, WriteError,
};

/// Counters on disk. `<digest>:<key>:<value>` sets `key` to `value` only on a state of that
/// digest (hex) and answers `ok`, else changes nothing and answers `conflict`.
struct Counters {
    state: Option<GroupState>,
}

impl Counters {
    fn get(&self, key: &str) -> u64 {
        self.state
            .as_ref()
            .and_then(|s| s.get_hidden(b'c', key.as_bytes()))
            .map_or(0, |v| String::from_utf8(v).unwrap().parse().unwrap())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

impl Machine for Counters {
    fn attach(&mut self, state: GroupState) {
        self.state = Some(state);
    }

    fn apply(&mut self, _index: u64, command: &[u8], tx: &mut StateTx<'_>) -> Vec<u8> {
        let s = String::from_utf8_lossy(command);
        let mut parts = s.splitn(3, ':');
        let (digest, key, value) = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        if digest != hex(&tx.digest()) {
            return b"conflict".to_vec();
        }
        tx.put_hidden(b'c', key.as_bytes(), value.as_bytes());
        b"ok".to_vec()
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }

    fn fork(&self, state: GroupState) -> Option<Self> {
        Some(Self { state: Some(state) })
    }
}

#[derive(Default)]
struct Net {
    engines: RwLock<HashMap<NodeId, Arc<Engine>>>,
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
            let engine = net.engines.read().unwrap().get(&target).cloned();
            match engine {
                Some(e) => Ok(e.handle_rpc(group, request).await),
                None => Err("no such node".into()),
            }
        })
    }
}

struct Cluster {
    _dirs: Vec<tempfile::TempDir>,
    groups: HashMap<NodeId, Arc<Group<Counters>>>,
}

async fn cluster(n: u64) -> Cluster {
    let net = Arc::new(Net::default());
    let config = Config {
        heartbeat_ms: 50,
        election_min_ms: 300,
        election_max_ms: 600,
        snapshot_every: 200,
        snapshot_scale_bytes: None,
    };
    let mut dirs = Vec::new();
    let mut groups = HashMap::new();
    for id in 1..=n {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(
            id,
            dir.path(),
            &[7; 32],
            Arc::new(Wire(Arc::clone(&net))),
            config.clone(),
        )
        .unwrap();
        let g = engine
            .start_group(1, Counters { state: None })
            .await
            .unwrap();
        let _prev = net.engines.write().unwrap().insert(id, engine);
        let _prev = groups.insert(id, g);
        dirs.push(dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=n).map(|i| (i, format!("node-{i}"))).collect();
    groups[&1].initialize(voters).await.unwrap();
    Cluster {
        _dirs: dirs,
        groups,
    }
}

async fn leader(c: &Cluster) -> Arc<Group<Counters>> {
    for _ in 0..100 {
        if let Some(g) = c.groups.values().find(|g| g.status().is_leader) {
            return Arc::clone(g);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no leader");
}

/// What the tests count across every writer's runs.
#[derive(Default)]
struct Seen {
    /// Runs running now, and the most that ever ran at once.
    running: AtomicU64,
    peak: AtomicU64,
    /// Settles that found the run's read overwritten.
    again: AtomicU64,
    /// Runs that would reach outside the group, made from a state ahead of the log and so
    /// stopped there; those made, and those made from a state the log did not hold or that
    /// their entry does not follow.
    stopped: AtomicU64,
    effects: AtomicU64,
    unsafe_effects: AtomicU64,
}

impl Seen {
    /// One run, as the node's guest runs: it takes a while, and others may run meanwhile.
    fn run(&self) {
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        let _peak = self.peak.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(3));
        let _left = self.running.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a run read (its key and the value there) and the value it writes.
type Read = (String, u64);

/// Add one to `key` through `propose_parallel`, building again on `conflict`. With `effect`,
/// the run also makes an effect outside the group, which only a run on the applied state,
/// with no other run beside it, may make.
async fn increment(g: &Group<Counters>, key: &str, seen: &Seen, effect: bool) {
    for _ in 0..1000 {
        // The index the run read at, and whether the log held it then; the index an effect was
        // made from, which the entry must then follow.
        let mut read_at = (0, true);
        let mut effect_at = None;
        let p = g
            .propose_parallel(
                |step: Step<'_, Counters, Read, (Read, u64)>, basis| match step {
                    Step::Read(m, at) => {
                        read_at = (at, at <= g.applied());
                        effect_at = None;
                        Stepped::Run((key.to_owned(), m.get(key)))
                    }
                    Step::Run((key, held)) => {
                        if effect {
                            if basis.ahead {
                                let _n = seen.stopped.fetch_add(1, Ordering::Relaxed);
                                return Stepped::Again;
                            }
                            if !read_at.1 {
                                let _n = seen.unsafe_effects.fetch_add(1, Ordering::Relaxed);
                            }
                            effect_at = Some(read_at.0);
                            let _n = seen.effects.fetch_add(1, Ordering::Relaxed);
                        }
                        seen.run();
                        Stepped::Ran(((key, held), held + 1))
                    }
                    Step::Settle(m, at, ((key, held), next)) => {
                        if effect_at.is_some_and(|made| made != at) {
                            // The effect rests on a state this entry does not follow.
                            let _n = seen.unsafe_effects.fetch_add(1, Ordering::Relaxed);
                        }
                        if m.get(&key) != held {
                            let _n = seen.again.fetch_add(1, Ordering::Relaxed);
                            return Stepped::Again;
                        }
                        Stepped::Done(Proposal::Append(
                            format!("{}:{key}:{next}", hex(&basis.digest)).into_bytes(),
                        ))
                    }
                },
            )
            .await;
        match p {
            Ok(p) if p.output == b"ok" => return,
            Ok(_) | Err(WriteError::Unavailable(_)) => {}
            Err(e) => panic!("{e}"),
        }
    }
    panic!("an increment never applied");
}

/// Runs `writers` tasks, writer `w` adding one `each` times to `key(w)`.
async fn write_all(
    g: &Arc<Group<Counters>>,
    seen: &Arc<Seen>,
    writers: usize,
    each: usize,
    key: impl Fn(usize) -> (String, bool),
) {
    let tasks: Vec<_> = (0..writers)
        .map(|w| {
            let (g, seen) = (Arc::clone(g), Arc::clone(seen));
            let (key, effect) = key(w);
            tokio::spawn(async move {
                for _ in 0..each {
                    increment(&g, &key, &seen, effect).await;
                }
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }
}

/// Writers each add one to the same counter many times over, their runs at once: none is
/// lost (a run whose read an earlier entry overwrote runs again on the state it follows), and
/// every replica holds the same value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_increments_of_one_key_lose_none() {
    let c = cluster(3).await;
    let g = leader(&c).await;
    let seen = Arc::new(Seen::default());
    let (writers, each) = (16, 20);
    write_all(&g, &seen, writers, each, |_| ("n".to_owned(), false)).await;
    let want = (writers * each) as u64;
    assert_eq!(g.read_local(|m, _| m.get("n")), want);
    assert!(
        seen.peak.load(Ordering::SeqCst) > 1,
        "the runs never ran at once: the test proves nothing"
    );
    assert!(
        seen.again.load(Ordering::Relaxed) > 0,
        "no run's read was overwritten: the test proves nothing"
    );
    let last = g.applied();
    for r in c.groups.values() {
        assert!(r.wait_applied(last, Duration::from_secs(10)).await);
        assert_eq!(r.read_local(|m, _| m.get("n")), want);
    }
}

/// Writers on keys of their own run at once and never conflict: no settle finds a run's read
/// overwritten, and every write lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_writers_on_disjoint_keys_never_conflict() {
    let c = cluster(3).await;
    let g = leader(&c).await;
    let seen = Arc::new(Seen::default());
    let (writers, each) = (16, 20);
    write_all(&g, &seen, writers, each, |w| (format!("k{w}"), false)).await;
    for w in 0..writers {
        assert_eq!(g.read_local(|m, _| m.get(&format!("k{w}"))), each as u64);
    }
    assert_eq!(
        seen.again.load(Ordering::Relaxed),
        0,
        "a disjoint run conflicted"
    );
    assert!(
        seen.peak.load(Ordering::SeqCst) > 1,
        "the runs never ran at once"
    );
}

/// Runs that would reach outside the group (the node's: another app's call, an outbound
/// request) among parallel ones: each is stopped where it reads a state ahead of the log, and
/// is run again alone in its turn (the proposal lock held, the entries in flight answered), on
/// the applied state. No effect is made from a state the log does not hold, and no increment
/// is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_reaching_outside_the_group_is_made_alone_on_the_applied_state() {
    let c = cluster(3).await;
    let g = leader(&c).await;
    let seen = Arc::new(Seen::default());
    let (writers, each) = (16, 10);
    // Every fourth writer's runs reach outside the group.
    write_all(&g, &seen, writers, each, |w| (format!("k{w}"), w % 4 == 0)).await;
    for w in 0..writers {
        assert_eq!(g.read_local(|m, _| m.get(&format!("k{w}"))), each as u64);
    }
    assert_eq!(
        seen.unsafe_effects.load(Ordering::Relaxed),
        0,
        "an effect was made from a state the log did not hold, or its entry followed another"
    );
    assert!(seen.effects.load(Ordering::Relaxed) >= (writers / 4 * each) as u64);
    assert!(
        seen.stopped.load(Ordering::Relaxed) > 0,
        "no run reaching outside was stopped ahead of the log: the test proves nothing"
    );
    assert!(
        seen.peak.load(Ordering::SeqCst) > 1,
        "the runs never ran at once"
    );
}
