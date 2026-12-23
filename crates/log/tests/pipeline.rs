//! Pipelined proposals (`Group::propose_pipelined`): an entry built ahead of the log, on a copy
//! of the machine with the entries in flight applied, carries the digest of that state, and the
//! machine applies it only on a state of that digest. Three engines in one process.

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
    BoxFuture, Built, Config, Engine, Group, GroupId, GroupState, Machine, NodeId, Proposal,
    RpcRequest, RpcResponse, Stage, Staged, StateTx, Transport, WriteError,
};

static BUILT_APPLIED: AtomicU64 = AtomicU64::new(0); // commands applied as built

/// Counters on disk. `<digest>:<key>:<value>` sets `key` to `value` only on a state of that
/// digest (hex) and answers `ok`, else changes nothing and answers `conflict`; `-:<key>:+1`
/// adds one to whatever `key` holds (an entry from elsewhere, built on no state).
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
        let held = tx
            .get_hidden(b'c', key.as_bytes())
            .map_or(0, |v| String::from_utf8(v).unwrap().parse::<u64>().unwrap());
        let value = if digest == "-" {
            held + 1
        } else if digest == hex(&tx.digest()) {
            value.parse().unwrap()
        } else {
            return b"conflict".to_vec();
        };
        tx.put_hidden(b'c', key.as_bytes(), value.to_string().as_bytes());
        b"ok".to_vec()
    }

    /// Sets the key to the number handed over, whatever the command says, and counts it.
    fn apply_built(
        &mut self,
        _index: u64,
        command: &[u8],
        built: Built,
        tx: &mut StateTx<'_>,
    ) -> Vec<u8> {
        let _n = BUILT_APPLIED.fetch_add(1, Ordering::Relaxed);
        let key = command.split(|b| *b == b':').nth(1).unwrap();
        let value: Box<u64> = built.downcast().unwrap();
        tx.put_hidden(b'c', key, value.to_string().as_bytes());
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
    /// Nodes cut off: nothing reaches them.
    down: std::sync::Mutex<std::collections::BTreeSet<NodeId>>,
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
            if net.down.lock().unwrap().contains(&target) {
                return Err("down".into());
            }
            let engine = net.engines.read().unwrap().get(&target).cloned();
            match engine {
                Some(e) => Ok(e.handle_rpc(group, request).await),
                None => Err("no such node".into()),
            }
        })
    }
}

struct Cluster {
    net: Arc<Net>,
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
        log_budget: Default::default(),
        memory: Default::default(),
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
        net,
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

/// Add one to `key` through `propose_pipelined`, building again on `conflict`. Counts in
/// `ahead` the builds that read a state ahead of the group's applied one.
async fn increment(g: &Group<Counters>, key: &str, ahead: &AtomicU64) {
    for _ in 0..1000 {
        let p = g
            .propose_pipelined(
                |stage: Stage<'_, Counters, ()>, basis| match stage {
                    Stage::Read(m, at) => {
                        if at > g.applied() {
                            let _n = ahead.fetch_add(1, Ordering::Relaxed);
                        }
                        let next = m.get(key) + 1;
                        Staged::Done(Proposal::Append(
                            format!("{}:{key}:{next}", hex(&basis.digest)).into_bytes(),
                        ))
                    }
                    Stage::Run(()) => unreachable!("built in one step"),
                },
                calimero_log::testing::soon(),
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

/// Writers each add one to the same counter many times over, with their entries in flight
/// together: none is lost, every replica holds the same rows, and builds did run ahead of the
/// applied state (the pipeline ran).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pipelined_increments_lose_none() {
    let c = cluster(3).await;
    let g = leader(&c).await;
    let ahead = Arc::new(AtomicU64::new(0));
    let (writers, each) = (16, 25);
    let tasks: Vec<_> = (0..writers)
        .map(|_| {
            let (g, ahead) = (Arc::clone(&g), Arc::clone(&ahead));
            tokio::spawn(async move {
                for _ in 0..each {
                    increment(&g, "n", &ahead).await;
                }
            })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }
    let want = writers * each;
    assert_eq!(g.read_local(|m, _| m.get("n")), want);
    assert!(
        ahead.load(Ordering::Relaxed) > 0,
        "no build ran ahead of the applied state"
    );
    let last = g.applied();
    for r in c.groups.values() {
        assert!(r.wait_applied(last, Duration::from_secs(10)).await);
        assert_eq!(r.read_local(|m, _| m.get("n")), want);
    }
}

/// Entries from elsewhere (built on no state, as a barrier or another writer's) land between
/// pipelined ones: the pipelined entries built before them, ahead of the log, no longer apply
/// on the state they were built on, so each is refused and built again, never applied on the
/// wrong state. Without the digest check, increments are lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_entry_from_elsewhere_between_pipelined_ones_loses_no_increment() {
    let c = cluster(3).await;
    let g = leader(&c).await;
    let ahead = Arc::new(AtomicU64::new(0));
    let (writers, each, foreign) = (8, 25, 100);
    let mut tasks: Vec<_> = (0..writers)
        .map(|_| {
            let (g, ahead) = (Arc::clone(&g), Arc::clone(&ahead));
            tokio::spawn(async move {
                for _ in 0..each {
                    increment(&g, "n", &ahead).await;
                }
            })
        })
        .collect();
    let elsewhere = Arc::clone(&g);
    tasks.push(tokio::spawn(async move {
        for _ in 0..foreign {
            let _ = elsewhere
                .write(b"-:n:+1".to_vec(), calimero_log::testing::soon())
                .await
                .unwrap();
        }
    }));
    for t in tasks {
        t.await.unwrap();
    }
    assert_eq!(g.read_local(|m, _| m.get("n")), writers * each + foreign);
}

/// A build ahead of the log that would have an effect outside the group (the node's runs:
/// another app's call, an outbound request) answers a reply instead, and is built again on
/// the applied state once the entries in flight have their answers (`Basis::ahead`): every
/// effect rests on a state the log holds, even while entries from elsewhere break the chain
/// the builds ran ahead on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_effect_outside_the_group_is_never_made_from_a_build_ahead_of_the_log() {
    let c = cluster(3).await;
    let g = leader(&c).await;
    let (ahead_builds, effects) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let (writers, each) = (8, 20);
    let mut tasks: Vec<_> = (0..writers)
        .map(|_| {
            let g = Arc::clone(&g);
            let (ahead_builds, effects) = (Arc::clone(&ahead_builds), Arc::clone(&effects));
            tokio::spawn(async move {
                for _ in 0..each {
                    loop {
                        let p = g
                            .propose_pipelined(
                                |stage: Stage<'_, Counters, ()>, basis| match stage {
                                    Stage::Read(m, _) => {
                                        if basis.ahead {
                                            let _n = ahead_builds.fetch_add(1, Ordering::Relaxed);
                                            // What the node does: no effect from here.
                                            return Staged::Done(Proposal::Reply(Vec::new()));
                                        }
                                        // The effect, made from the applied state only.
                                        let _n = effects.fetch_add(1, Ordering::Relaxed);
                                        let next = m.get("n") + 1;
                                        Staged::Done(Proposal::Append(
                                            format!("{}:n:{next}", hex(&basis.digest)).into_bytes(),
                                        ))
                                    }
                                    Stage::Run(()) => unreachable!("built in one step"),
                                },
                                calimero_log::testing::soon(),
                            )
                            .await;
                        match p {
                            Ok(p) if p.output == b"ok" => break,
                            Ok(_) | Err(WriteError::Unavailable(_)) => {}
                            Err(e) => panic!("{e}"),
                        }
                    }
                }
            })
        })
        .collect();
    let elsewhere = Arc::clone(&g);
    tasks.push(tokio::spawn(async move {
        for _ in 0..40 {
            let _ = elsewhere
                .write(b"-:m:+1".to_vec(), calimero_log::testing::soon())
                .await
                .unwrap();
        }
    }));
    for t in tasks {
        t.await.unwrap();
    }
    assert_eq!(g.read_local(|m, _| m.get("n")), writers * each);
    assert!(
        effects.load(Ordering::Relaxed) >= writers * each,
        "every increment's effect was made, from the applied state"
    );
    assert!(
        ahead_builds.load(Ordering::Relaxed) > 0,
        "no build ran ahead of the log: the test proves nothing"
    );
}

/// A command handed over built is what the copy ahead of the log applies, and nothing else:
/// here it says another value than the bytes, and every node's group, the leader's included,
/// holds what the bytes say. So too when the builder first answered a reply, and for a
/// proposal that is not pipelined, which applies nothing ahead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_copy_ahead_applies_a_command_as_built() {
    let c = cluster(3).await;
    let g = leader(&c).await;
    let wrong = |command: String| Proposal::Built(command.into_bytes(), Box::new(99_u64));
    let replied = &AtomicU64::new(0);
    let pipelined = |key: &'static str, reply_ahead: bool| {
        let g = Arc::clone(&g);
        async move {
            g.propose_pipelined(
                |stage: Stage<'_, Counters, ()>, basis| match stage {
                    Stage::Read(..) if reply_ahead && basis.ahead => {
                        let _n = replied.fetch_add(1, Ordering::Relaxed);
                        Staged::Done(Proposal::Reply(Vec::new()))
                    }
                    Stage::Read(..) => {
                        Staged::Done(wrong(format!("{}:{key}:1", hex(&basis.digest))))
                    }
                    Stage::Run(()) => unreachable!("built in one step"),
                },
                calimero_log::testing::soon(),
            )
            .await
            .unwrap()
        }
    };
    assert_eq!(pipelined("a", false).await.output, b"ok");
    assert_eq!(BUILT_APPLIED.load(Ordering::Relaxed), 1);
    // In flight together: the second to build replies when it finds the first ahead of it.
    let mut made = 1;
    while replied.load(Ordering::Relaxed) == 0 {
        assert!(made < 200, "no build found another ahead of it");
        let (_first, second) = tokio::join!(pipelined("b", false), pipelined("c", true));
        assert_eq!(second.output, b"ok");
        made += 2;
        assert_eq!(BUILT_APPLIED.load(Ordering::Relaxed), made);
    }
    let last = g
        .propose(|_, _| wrong("-:d:+1".into()), calimero_log::testing::soon())
        .await
        .unwrap();
    assert_eq!(BUILT_APPLIED.load(Ordering::Relaxed), made);
    for r in c.groups.values() {
        assert!(r.wait_applied(last.index, Duration::from_secs(10)).await);
        let held = r.read_local(|m, _| ["a", "b", "c", "d"].map(|key| m.get(key)));
        assert_eq!(held, [1; 4]);
    }
}

/// Pipelined proposals on a leader whose followers are cut off: the entries in flight never
/// commit, so the proposal lock and the pipeline's room and drain waited with no bound.
/// Each proposal answers by its deadline instead, and once the followers are back the
/// group's proposals commit again (the in-flight count settles as the old entries answer).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pipelined_proposals_with_no_quorum_end_at_their_deadline() {
    let c = cluster(3).await;
    let g = leader(&c).await;
    increment(&g, "n", &AtomicU64::new(0)).await;
    let me = g.node_id();
    for id in c.groups.keys().filter(|id| **id != me) {
        let _down = c.net.down.lock().unwrap().insert(*id);
    }
    let started = tokio::time::Instant::now();
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let g = Arc::clone(&g);
            tokio::spawn(async move {
                g.propose_pipelined(
                    |stage: Stage<'_, Counters, ()>, basis| match stage {
                        Stage::Read(m, _) => Staged::Done(Proposal::Append(
                            format!("{}:n:{}", hex(&basis.digest), m.get("n") + 1).into_bytes(),
                        )),
                        Stage::Run(()) => unreachable!("built in one step"),
                    },
                    tokio::time::Instant::now() + Duration::from_secs(2),
                )
                .await
            })
        })
        .collect();
    for t in tasks {
        let answer = tokio::time::timeout(Duration::from_secs(10), t)
            .await
            .expect("a pipelined proposal waited past its deadline")
            .unwrap();
        assert!(
            matches!(answer, Err(WriteError::TimedOut { .. })),
            "a pipelined proposal with no quorum answered {answer:?}"
        );
    }
    assert!(started.elapsed() < Duration::from_secs(5));
    c.net.down.lock().unwrap().clear();
    // The cut-off followers may have elected one of their own meanwhile.
    let mut committed = None;
    for _ in 0..100 {
        let g = leader(&c).await;
        let p = g
            .propose_pipelined(
                |stage: Stage<'_, Counters, ()>, basis| match stage {
                    Stage::Read(_, _) => Staged::Done(Proposal::Append(
                        format!("{}:m:1", hex(&basis.digest)).into_bytes(),
                    )),
                    Stage::Run(()) => unreachable!("built in one step"),
                },
                calimero_log::testing::soon(),
            )
            .await;
        if let Some(p) = p.ok().filter(|p| p.output == b"ok") {
            committed = Some((g, p.index));
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (g, last) = committed.expect("the group never committed again");
    assert_eq!(g.read_local(|m, _| m.get("m")), 1);
    for r in c.groups.values() {
        assert!(r.wait_applied(last, Duration::from_secs(10)).await);
        assert_eq!(
            r.read_local(|m, _| m.get("n")),
            g.read_local(|m, _| m.get("n"))
        );
    }
}
