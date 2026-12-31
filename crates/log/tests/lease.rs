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
    lease_clock, testing, BoxFuture, Config, Engine, Group, GroupId, Machine, NodeId, Proposal,
    ReadLease, RpcRequest, RpcResponse, StateTx, Transport, WriteError,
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
    /// How long the answer to an append takes to come back.
    answers_take: Mutex<Duration>,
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
            let slow = matches!(request, RpcRequest::Append(_));
            let answer = engine.handle_rpc(group, request).await;
            if slow {
                let takes = *net.answers_take.lock().unwrap();
                tokio::time::sleep(takes).await;
            }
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
    cluster_with(lease, 50, ELECTION_MIN, ELECTION_MAX).await
}

async fn cluster_with(
    lease: bool,
    heartbeat_ms: u64,
    election_min_ms: u64,
    election_max_ms: u64,
) -> Cluster {
    let net = Arc::new(Net::default());
    let config = Config {
        heartbeat_ms,
        election_min_ms,
        election_max_ms,
        snapshot_every: 1_000,
        snapshot_scale_bytes: None,
        log_budget: Default::default(),
        memory: Default::default(),
        ordered_tags: &[],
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

/// A read lease rests on this: a Raft core that just restarted still refuses to vote for another
/// candidate while its leader's lease may run. openraft renews the leader's hold on the stored
/// vote when it starts; an openraft that did not would let a new leader be elected while the old
/// one still serves reads from its lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_core_that_just_restarted_does_not_grant_a_vote_while_its_leader_lease_may_run() {
    let c = cluster(true).await;
    let l = c.leader(None).await;
    c.put(l, "k=1").await;
    let (other, third) = (l % 3 + 1, (l + 1) % 3 + 1);
    // Nothing but the restart renews its leader's hold.
    assert!(c.net.cut.lock().unwrap().insert(other));
    let engine = &c.engines[&other];
    let asked = |log| async move {
        let vote = openraft::Vote::new(1_000, third);
        let vote = RpcRequest::Vote(openraft::raft::VoteRequest::new(vote, log));
        match engine.handle_rpc(1, vote).await {
            RpcResponse::Vote(v) => v.vote_granted,
            other => panic!("{other:?}"),
        }
    };
    // Later than any here: a log that ends too soon would be refused whatever the lease does.
    let log = Some(testing::entry(999, 1, None).log_id);
    let restarted = c.groups[&other].restart_for_test().await;
    assert!(restarted, "the core restarted");
    assert!(!asked(log).await, "a restarted core granted a vote");
    let soon = tokio::time::Instant::now() + Duration::from_secs(10);
    while !asked(log).await {
        assert!(
            tokio::time::Instant::now() < soon,
            "the same vote, after the hold"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Writes at `at` without a pause, four at a time, until dropped.
fn constant_writes(c: &Cluster, at: NodeId) -> tokio::task::JoinSet<()> {
    let mut writers = tokio::task::JoinSet::new();
    for _ in 0..4 {
        let group = Arc::clone(&c.groups[&at]);
        let _task = writers.spawn(async move {
            loop {
                let write = |_: &Kv, _: u64| Proposal::Append(b"other=1".to_vec());
                let _written = group.propose(write, testing::soon()).await;
            }
        });
    }
    writers
}

/// `reads` strong reads, one after the other, of a leader whose followers' answers take `ms`, while
/// it writes without a pause or not at all: how long each took, or why it was refused.
async fn slow_reads(writes: bool, ms: u64, reads: usize) -> Vec<Result<Duration, WriteError>> {
    let c = cluster_with(false, 200, 1_200, 2_400).await;
    let l = c.leader(None).await;
    c.put(l, "k=1").await;
    *c.net.answers_take.lock().unwrap() = Duration::from_millis(ms);
    let _writers = writes.then(|| constant_writes(&c, l));
    let mut took = Vec::new();
    for _ in 0..reads {
        let asked = std::time::Instant::now();
        let read = c.strong(l, "k").await;
        took.push(read.map(|_| asked.elapsed()));
    }
    took
}

/// A leader whose followers answer slowly still confirms that it leads: an answer that comes after
/// its round ended counts for the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_answers_confirm_a_leader() {
    let (in_use, writing) = tokio::join!(slow_reads(false, 180, 12), slow_reads(true, 300, 6));
    for (case, reads) in [("in use", in_use), ("constant writes", writing)] {
        assert!(reads.iter().all(Result::is_ok), "{case}: {reads:?}");
    }
}

/// A lease counts from before its check began, also when a later round confirmed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_counts_from_before_the_first_round() {
    let c = cluster_with(true, 200, 2_000, 4_000).await;
    let l = c.leader(None).await;
    c.put(l, "k=1").await;
    *c.net.answers_take.lock().unwrap() = Duration::from_millis(300);
    let _writers = constant_writes(&c, l);
    let asked = tokio::time::Instant::now();
    let _read = c.strong(l, "k").await.unwrap();
    assert!(asked.elapsed() > Duration::from_millis(200), "one round");
    let _new = c.net.cut.lock().unwrap().insert(l);
    let _leased = c.strong(l, "k").await.unwrap();
    // The lease lasts 1.8 s, a round 0.2 s.
    tokio::time::sleep_until(asked + Duration::from_millis(1_900)).await;
    let read = tokio::time::timeout(Duration::from_millis(50), c.strong(l, "k")).await;
    assert!(!matches!(read, Ok(Ok(_))), "past the lease: {read:?}");
}

/// Three nodes whose leases outlast the test, `k=old` written, and the leader.
async fn long_leases() -> (Cluster, NodeId) {
    let c = cluster_with(true, 50, 5_000, 6_000).await;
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
    let c = cluster_with(true, 50, 2_000, 3_000).await;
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

/// A leader voted out that finds no one to hand its lead to leads on, and answers no strong read once
/// it is cut off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_voted_out_takes_no_lease() {
    let (c, old) = long_leases().await;
    let left: BTreeSet<NodeId> = (1..=3).filter(|id| *id != old).collect();
    c.net.lose_transfers.store(true, Ordering::Relaxed);
    let soon = testing::soon();
    c.groups[&old].change_voters(left, soon).await.unwrap();
    let read = c.strong(old, "k").await;
    assert_eq!(read.unwrap().as_deref(), Some("old"), "it leads still");
    let _new = c.net.cut.lock().unwrap().insert(old);
    let read = c.strong(old, "k").await;
    assert!(read.is_err(), "from a lease it may not take: {read:?}");
}

/// A lease among `ids`, each named for `lasts` from now.
fn among(ids: impl IntoIterator<Item = NodeId>, lasts: Duration) -> ReadLease {
    let until = lease_clock().unwrap() + lasts;
    ReadLease::Among(Arc::new(ids.into_iter().map(|id| (id, until)).collect()))
}

const LONG: Duration = Duration::from_secs(60);

/// How many majority rounds `n` strong reads of `at` cost, one after another.
async fn rounds_of(c: &Cluster, at: NodeId, n: u64) -> u64 {
    let before = c.groups[&at].confirmations();
    for _ in 0..n {
        assert_eq!(c.strong(at, "k").await.unwrap().as_deref(), Some("old"));
    }
    c.groups[&at].confirmations() - before
}

/// A lease among named nodes holds while every voter is one of them. With one that is not, each
/// strong read costs its round, as without leases, and a lease already taken ends at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voter_that_is_not_named_keeps_its_group_from_a_lease() {
    let (c, old) = long_leases().await;
    let other = old % 3 + 1;
    c.groups[&old].set_read_lease(among([1, 2, 3], LONG));
    assert!(c.groups[&old].read_lease());
    let _first = rounds_of(&c, old, 1).await;
    assert_eq!(rounds_of(&c, old, 10).await, 0, "from the lease");

    c.groups[&old].set_read_lease(among([old, other], LONG));
    assert!(!c.groups[&old].read_lease());
    assert_eq!(rounds_of(&c, old, 10).await, 10, "a voter is not named");
}

/// A voter counts as named until its time and no longer, though nothing sets the lease again: a
/// lease already taken ends then, and each strong read costs its round.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voter_named_until_a_time_keeps_its_group_from_a_lease_after_it() {
    let (c, old) = long_leases().await;
    let lasts = Duration::from_secs(1);
    let from = tokio::time::Instant::now();
    c.groups[&old].set_read_lease(among([1, 2, 3], lasts));
    let _first = rounds_of(&c, old, 1).await;
    let rounds = rounds_of(&c, old, 10).await;
    assert!(from.elapsed() < lasts, "the reads took too long");
    assert_eq!(rounds, 0, "from the lease");
    tokio::time::sleep_until(from + lasts + Duration::from_millis(50)).await;
    assert!(!c.groups[&old].read_lease());
    assert_eq!(
        rounds_of(&c, old, 10).await,
        10,
        "a voter's time has passed"
    );
}

/// A node that becomes a voter and is not named ends its group's lease with that change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_voter_that_is_not_named_ends_the_lease() {
    let (c, old) = long_leases().await;
    let new = old % 3 + 1;
    let two: BTreeSet<NodeId> = (1..=3).filter(|id| *id != new).collect();
    let change = |voters| c.groups[&old].change_voters(voters, testing::soon());
    change(two.clone()).await.unwrap();
    c.groups[&old].set_read_lease(among(two, LONG));
    let _first = rounds_of(&c, old, 1).await;
    assert_eq!(rounds_of(&c, old, 10).await, 0, "from the lease");
    c.groups[&old]
        .add_learner(new, format!("node-{new}"), testing::soon())
        .await
        .unwrap();
    change((1..=3).collect()).await.unwrap();
    assert_eq!(rounds_of(&c, old, 10).await, 10, "a voter is not named");
}

/// A lease counts from the start of its round, not from the answers that end it: a leader whose
/// round was answered late, and that is then cut off, refuses once a lease has passed since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_counts_from_the_start_of_its_round() {
    // An append is given up after a heartbeat, so the heartbeat is longer than the answers take.
    let c = cluster_with(true, 1_500, 2_000, 3_000).await;
    let old = c.leader(None).await;
    c.put(old, "k=old").await;
    // Any lease taken so far ends.
    c.groups[&old].set_read_lease(false);
    c.groups[&old].set_read_lease(true);
    let (takes, lease) = (Duration::from_millis(1_200), Duration::from_millis(2_000));
    *c.net.answers_take.lock().unwrap() = takes;
    let began = tokio::time::Instant::now();
    assert_eq!(rounds_of(&c, old, 1).await, 1);
    assert!(began.elapsed() >= takes);
    let _new = c.net.cut.lock().unwrap().insert(old);
    assert_eq!(rounds_of(&c, old, 1).await, 0, "from the lease");
    tokio::time::sleep_until(began + lease).await;
    let read = c.strong(old, "k").await;
    assert!(read.is_err(), "a lease after its round began: {read:?}");
}

/// A change of the voters ends the lease taken before it, though every voter is named before and
/// after: the first read after it costs a round.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_of_voters_ends_the_lease() {
    let (c, old) = long_leases().await;
    c.groups[&old].set_read_lease(among([1, 2, 3], LONG));
    let _first = rounds_of(&c, old, 1).await;
    assert_eq!(rounds_of(&c, old, 10).await, 0, "from the lease");
    let two = [old, old % 3 + 1].into();
    let soon = testing::soon();
    c.groups[&old].change_voters(two, soon).await.unwrap();
    assert_eq!(rounds_of(&c, old, 1).await, 1, "the first after the change");
    assert_eq!(rounds_of(&c, old, 10).await, 0, "from the next lease");
}

/// A follower that only loses its leader is not led anew; it is once a leader of a later term
/// is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_is_led_anew_by_another_leader_only() {
    let c = cluster(false).await;
    let soon = tokio::time::Instant::now() + Duration::from_secs(20);
    let following = async {
        loop {
            let led = c.groups.iter().find_map(|(id, g)| {
                let s = g.status();
                let leader = s.leader.filter(|leader| leader != id)?;
                // One that does not know yet that it votes would keep a leader it lost.
                s.voters.contains(id).then_some((*id, leader, s.term))
            });
            if let Some(led) = led {
                return led;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let following = tokio::time::timeout_at(soon, following).await;
    let (alone, old, term) = following.expect("a node follows another");
    let _ = c.net.cut.lock().unwrap().insert(alone);
    let g = &c.groups[&alone];
    let mut anew = std::pin::pin!(g.led_anew(old, term));
    let lost = async {
        while g.status().leader.is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(ELECTION_MAX)).await;
    };
    tokio::select! {
        () = &mut anew => panic!("led anew by none: {:?}", g.status()),
        lost = tokio::time::timeout_at(soon, lost) => {
            assert!(lost.is_ok(), "its leader is not lost: {:?}", g.status());
        }
    }
    *c.net.cut.lock().unwrap() = BTreeSet::from([old]);
    tokio::time::timeout_at(soon, anew).await.expect("led anew");
    assert_ne!(g.status().leader, Some(old));
}
