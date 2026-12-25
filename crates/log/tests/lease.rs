//! A leader's read lease (`Group::set_read_lease`, `Group::read_strong`): for a while after a
//! majority round, a leader serves strong reads without one, and never after another leader
//! could have been elected; a Raft core that just restarted still refuses to vote meanwhile.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use calimero_log::{
    testing, BoxFuture, Config, Engine, Group, GroupId, Machine, NodeId, Proposal, RpcRequest,
    RpcResponse, StateTx, Transport, WriteError,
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
    /// Cut a leader off once every other voter heard that it hands its lead on; from its first
    /// word of that, nothing else passes between them.
    cut_after_transfer: AtomicBool,
    handing_on: Mutex<Option<NodeId>>,
    heard_transfer: Mutex<BTreeSet<NodeId>>,
    /// No voter hears that a leader hands its lead on.
    lose_transfers: AtomicBool,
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
            let engine = engine.ok_or("no such node")?;
            let hands_on = matches!(request, RpcRequest::TransferLeader(_));
            let handing_on = *net.handing_on.lock().unwrap();
            if handing_on == Some(target) || (handing_on == Some(me) && !hands_on) {
                return Err("cut off but for the transfer".into());
            }
            if hands_on && net.lose_transfers.load(Ordering::Relaxed) {
                return Err("the transfer is lost".into());
            }
            let cuts = hands_on && net.cut_after_transfer.load(Ordering::Relaxed);
            if cuts {
                *net.handing_on.lock().unwrap() = Some(me);
            }
            let answer = engine.handle_rpc(group, request).await;
            if cuts {
                let mut heard = net.heard_transfer.lock().unwrap();
                let _new = heard.insert(target);
                if heard.len() == 2 {
                    let _new = net.cut.lock().unwrap().insert(me);
                }
            }
            Ok(answer)
        })
    }
}

const ELECTION_MIN: u64 = 300;
const ELECTION_MAX: u64 = 600;

struct Cluster {
    net: Arc<Net>,
    dirs: Vec<tempfile::TempDir>,
    engines: HashMap<NodeId, Arc<Engine>>,
    groups: HashMap<NodeId, Arc<Group<Kv>>>,
}

async fn cluster(lease: bool) -> Cluster {
    cluster_with(lease, ELECTION_MIN, ELECTION_MAX).await
}

async fn cluster_with(lease: bool, election_min_ms: u64, election_max_ms: u64) -> Cluster {
    let net = Arc::new(Net::default());
    let config = Config {
        heartbeat_ms: 50,
        election_min_ms,
        election_max_ms,
        snapshot_every: 1_000,
        snapshot_scale_bytes: None,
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
        engine.set_transfer_leader(true);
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
        dirs,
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
                .propose(|_, _| Proposal::Append(cmd.clone()), testing::soon())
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

/// Three nodes whose leases outlast the test, `k=old` written, and the leader.
async fn long_leases() -> (Cluster, NodeId) {
    let c = cluster_with(true, 5_000, 6_000).await;
    let old = c.leader(None).await;
    c.put(old, "k=old").await;
    (c, old)
}

/// `old` answers no strong read once the next leader wrote.
async fn answers_no_more(c: &Cluster, old: NodeId) {
    let new = c.leader(Some(old)).await;
    c.put(new, "k=new").await;
    let read = c.strong(old, "k").await;
    assert!(read.is_err(), "a strong read of the last leader: {read:?}");
}

/// A leader hands its lead on and is cut off from the others at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_that_handed_its_lead_on_answers_no_strong_read() {
    let (c, old) = long_leases().await;
    assert_eq!(c.strong(old, "k").await.unwrap().as_deref(), Some("old"));
    c.net.cut_after_transfer.store(true, Ordering::Relaxed);
    c.groups[&old].hand_lead_to(old % 3 + 1).await.unwrap();
    answers_no_more(&c, old).await;
}

/// A round answered before the lead was handed on, whose read waits for an apply until after, gives
/// no lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_round_begun_before_a_hand_over_gives_no_lease() {
    let (c, old) = long_leases().await;
    let dir = c.dirs[old as usize - 1].path();
    c.net.cut_after_transfer.store(true, Ordering::Relaxed);
    testing::hold_apply(dir, 1);
    let write = c.groups[&old].propose(
        |_, _| Proposal::Append(b"other=1".to_vec()),
        testing::soon(),
    );
    let read = async {
        while !testing::apply_waiting(dir, 1) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        c.strong(old, "k").await
    };
    let hand_on = async {
        while !testing::apply_waiting(dir, 1) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        c.groups[&old].hand_lead_to(old % 3 + 1).await.unwrap();
        testing::release_apply(dir, 1);
    };
    let (_write, read, ()) = tokio::join!(write, read, hand_on);
    assert_eq!(read.unwrap().as_deref(), Some("old"), "begun before");
    answers_no_more(&c, old).await;
}

/// A hand-over that no voter hears of ends the lease all the same, and the group goes on after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hand_over_that_fails_leaves_no_lease_and_a_group_that_elects() {
    let c = cluster_with(true, 2_000, 3_000).await;
    let old = c.leader(None).await;
    c.put(old, "k=old").await;
    assert_eq!(c.strong(old, "k").await.unwrap().as_deref(), Some("old"));
    c.net.lose_transfers.store(true, Ordering::Relaxed);
    c.groups[&old].hand_lead_to(old % 3 + 1).await.unwrap();
    let _new = c.net.cut.lock().unwrap().insert(old);
    let read = c.strong(old, "k").await;
    assert!(read.is_err(), "from the lease it gave up: {read:?}");
    assert!(c.net.cut.lock().unwrap().remove(&old));
    let soon = testing::soon();
    let next = loop {
        let next = c.leader(None).await;
        if c.strong(next, "k").await.is_ok() {
            break next;
        }
        assert!(tokio::time::Instant::now() < soon, "no leader");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    c.put(next, "k=new").await;
    assert_eq!(c.strong(next, "k").await.unwrap().as_deref(), Some("new"));
}

/// A leader voted out leads on for a moment before it hands the lead on, and is then cut off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_voted_out_takes_no_lease() {
    let (c, old) = long_leases().await;
    let left: BTreeSet<NodeId> = (1..=3).filter(|id| *id != old).collect();
    let soon = testing::soon();
    c.groups[&old].change_voters(left, soon).await.unwrap();
    let read = c.strong(old, "k").await;
    assert_eq!(read.unwrap().as_deref(), Some("old"), "it leads still");
    c.net.cut_after_transfer.store(true, Ordering::Relaxed);
    answers_no_more(&c, old).await;
}
