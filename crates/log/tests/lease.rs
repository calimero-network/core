//! A leader's read lease (`Group::set_read_lease`, `Group::read_strong`): for a while after a
//! majority round, a leader serves strong reads without one, and never after another leader
//! could have been elected; a Raft core that just restarted still refuses to vote meanwhile.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use calimero_log::{
    BoxFuture, Config, Engine, Group, GroupId, Machine, NodeId, Proposal, RpcRequest, RpcResponse,
    StateTx, Transport, WriteError,
};

/// `key=value` sets; the state is in memory.
#[derive(Default)]
struct Kv {
    map: BTreeMap<String, String>,
}

impl Machine for Kv {
    const IN_MEMORY: bool = true;

    fn apply(&mut self, _index: u64, command: &[u8], _tx: &mut StateTx<'_>) -> Vec<u8> {
        let s = String::from_utf8_lossy(command);
        let (k, v) = s.split_once('=').unwrap_or((&s, ""));
        let _prev = self.map.insert(k.to_owned(), v.to_owned());
        Vec::new()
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
    /// Nodes cut off from every other.
    cut: Mutex<BTreeSet<NodeId>>,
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
        let (net, me) = (Arc::clone(&self.0), self.1);
        Box::pin(async move {
            let cut = net.cut.lock().unwrap().clone();
            if cut.contains(&target) || cut.contains(&me) {
                return Err("cut off".into());
            }
            let engine = net.engines.read().unwrap().get(&target).cloned();
            match engine {
                Some(e) => Ok(e.handle_rpc(group, request).await),
                None => Err("no such node".into()),
            }
        })
    }
}

const ELECTION_MIN: u64 = 300;
const ELECTION_MAX: u64 = 600;

struct Cluster {
    net: Arc<Net>,
    _dirs: Vec<tempfile::TempDir>,
    engines: HashMap<NodeId, Arc<Engine>>,
    groups: HashMap<NodeId, Arc<Group<Kv>>>,
}

async fn cluster(lease: bool) -> Cluster {
    let net = Arc::new(Net::default());
    let config = Config {
        heartbeat_ms: 50,
        election_min_ms: ELECTION_MIN,
        election_max_ms: ELECTION_MAX,
        snapshot_every: 1_000,
        snapshot_scale_bytes: None,
        log_budget: Default::default(),
        memory: Default::default(),
    };
    let (mut dirs, mut engines, mut groups) = (Vec::new(), HashMap::new(), HashMap::new());
    for id in 1..=3 {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(
            id,
            dir.path(),
            &[7; 32],
            Arc::new(Wire(Arc::clone(&net), id)),
            config.clone(),
        )
        .unwrap();
        let g = engine.start_group(1, Kv::default()).await.unwrap();
        g.set_read_lease(lease);
        let _prev = net.engines.write().unwrap().insert(id, Arc::clone(&engine));
        let _prev = engines.insert(id, engine);
        let _prev = groups.insert(id, g);
        dirs.push(dir);
    }
    let voters: BTreeMap<NodeId, String> = (1..=3).map(|i| (i, format!("node-{i}"))).collect();
    groups[&1].initialize(voters).await.unwrap();
    Cluster {
        net,
        _dirs: dirs,
        engines,
        groups,
    }
}

impl Cluster {
    async fn leader(&self, not: Option<NodeId>) -> NodeId {
        for _ in 0..200 {
            if let Some(g) = self
                .groups
                .values()
                .find(|g| g.status().is_leader && Some(g.node_id()) != not)
            {
                return g.node_id();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no leader");
    }

    async fn put(&self, at: NodeId, cmd: &str) {
        let cmd = cmd.as_bytes().to_vec();
        for _ in 0..100 {
            match self.groups[&at]
                .propose(
                    |_, _| Proposal::Append(cmd.clone()),
                    calimero_log::testing::soon(),
                )
                .await
            {
                Ok(_) => return,
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        panic!("the write never committed");
    }

    async fn strong(&self, at: NodeId, key: &str) -> Result<Option<String>, WriteError> {
        let key = key.to_owned();
        self.groups[&at]
            .read_strong(move |m, _| m.map.get(&key).cloned())
            .await
    }
}

/// With leases on, a leader cut off from every follower right after a strong read still
/// serves strong reads (no majority answers it) until its lease ends, then refuses them. With
/// leases off it refuses at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_off_leader_serves_strong_reads_only_while_its_lease_holds() {
    for lease in [true, false] {
        let c = cluster(lease).await;
        let l = c.leader(None).await;
        c.put(l, "k=1").await;
        assert_eq!(c.strong(l, "k").await.unwrap().as_deref(), Some("1"));
        let _ = c.net.cut.lock().unwrap().insert(l);
        let within = c.strong(l, "k").await;
        if lease {
            assert_eq!(within.unwrap().as_deref(), Some("1"), "within its lease");
            tokio::time::sleep(Duration::from_millis(ELECTION_MIN)).await;
            assert!(
                c.strong(l, "k").await.is_err(),
                "past its lease, a leader cut off answers no strong read"
            );
        } else {
            assert!(
                within.is_err(),
                "without a lease, no majority, no strong read"
            );
        }
    }
}

/// A leader cut off from the others keeps serving from its lease only until another leader can
/// have been elected: once the others elected one and it committed a write, the old leader
/// never answers a strong read with the value before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deposed_leader_never_answers_with_a_value_a_new_leader_overwrote() {
    let c = cluster(true).await;
    let old = c.leader(None).await;
    c.put(old, "k=old").await;
    assert_eq!(c.strong(old, "k").await.unwrap().as_deref(), Some("old"));
    let _ = c.net.cut.lock().unwrap().insert(old);
    let new = c.leader(Some(old)).await;
    c.put(new, "k=new").await;
    // Refused (its lease ended) or caught up: never the overwritten value.
    if let Ok(v) = c.strong(old, "k").await {
        assert_ne!(v.as_deref(), Some("old"), "a stale strong read");
    }
    assert_eq!(c.strong(new, "k").await.unwrap().as_deref(), Some("new"));
}

/// A read lease rests on this: a Raft core that just restarted still refuses to vote for a
/// candidate while its leader's lease may run. openraft 0.10 reloads the stored vote with the
/// time it loaded it (`storage::helper`), so a restarted follower that had acknowledged a
/// leader holds its vote back as a running one does. Kept as a guard on that behaviour: an
/// openraft that forgot it would let a new leader be elected while the old one still serves
/// reads from its lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_core_that_just_restarted_does_not_grant_a_vote_while_its_leader_lease_may_run() {
    let c = cluster(true).await;
    let l = c.leader(None).await;
    c.put(l, "k=1").await;
    let other = (1..=3).find(|i| *i != l).unwrap();
    let restarted = c.groups[&other].restart_for_test().await;
    assert!(restarted, "the core restarted");
    let vote = RpcRequest::Vote(openraft::raft::VoteRequest::new(
        openraft::Vote::new(1_000, l),
        None,
    ));
    match c.engines[&other].handle_rpc(1, vote).await {
        RpcResponse::Vote(v) => assert!(!v.vote_granted, "a restarted core granted a vote"),
        RpcResponse::Error(_) => {}
        other => panic!("{other:?}"),
    }
}
