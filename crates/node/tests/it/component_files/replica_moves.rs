//! Replica moves that meet something else: another move, a file being written, a voter that
//! lags, a node that stops. What the app acknowledged is on the nodes a move leaves it on.

#![allow(
    clippy::result_large_err,
    reason = "the helpers pass on calimero_client::Error as the client returns it"
)]

use std::collections::BTreeSet;
use std::future::Future;

use calimero_client::Request;
use calimero_node::node::SYSTEM_GROUP;
use calimero_node::proof::OperatorProof;
use calimero_node::system::cluster_version::Feature;
use calimero_node::system::{MoveStep, SystemCmd};

use reqwest::Method;

use super::*;

/// The nodes of the app's record as node `on` has it.
fn placed(f: &Fixture, on: usize) -> BTreeSet<u64> {
    (f.node(on)).sys(|s| s.apps.records[&f.app].replicas.iter().copied().collect())
}

/// The operator's move of the app onto `target`, sent to node `on`.
fn moved<'a>(
    f: &'a Fixture,
    on: usize,
    target: &[usize],
) -> impl Future<Output = Result<Value, calimero_client::Error>> + 'a {
    let target: Vec<u64> = target.iter().map(|i| *i as u64 + 1).collect();
    async move {
        let ops = f.c.client(on);
        ops.use_api_key("ops-secret").await;
        ops.ops()
            .set_replicas(&f.app, target, Some(&common::operator_sign))
            .await
            .map(wire)
    }
}

/// The operator's signature over the app's move onto `target`, one per move.
fn move_proof(f: &Fixture, target: &[usize]) -> OperatorProof {
    let body = json!({ "replicas": ids(target) });
    let body = f.node(0).sys(|s| s.app_statement(&f.app, body));
    let statement = common::operator_statement(&f.app, "__set_replicas", &body);
    let cluster = (f.node(0)).sys(|s| s.fleet.operator_key.as_ref().unwrap().cluster.clone());
    let signature = hex::encode(common::operator_sign(&statement.operator_message(&cluster)));
    OperatorProof {
        statement,
        signature,
        at: 0,
    }
}

/// The beginning of a move of the app that read its record on node `on`.
fn begins(f: &Fixture, on: usize) -> MoveStep {
    f.node(on).sys(|s| {
        let app = &s.apps.records[&f.app];
        MoveStep::Begin {
            org: app.org.clone(),
            epoch: app.replicas_epoch,
        }
    })
}

/// Writes `step` of the move `proof` signs straight to the log through node `on`, naming
/// `replicas`, those of the record first, as the node that runs the move does.
async fn write_step(
    f: &Fixture,
    on: usize,
    replicas: &[usize],
    step: MoveStep,
    proof: &OperatorProof,
) {
    let now = placed(f, on);
    let mut replicas: Vec<u64> = ids(replicas).into_iter().collect();
    replicas.sort_by_key(|id| !now.contains(id));
    let cmd = SystemCmd::SetReplicas {
        app_id: f.app.clone(),
        replicas,
        step: Some(step),
        proof: json!(proof),
    };
    let _written = f.node(on).sys_write(&cmd).await.unwrap();
}

async fn until_held(f: &Fixture, on: usize, step: &str) {
    f.until(&format!("the move is held at {step}"), || {
        f.node(on).move_held_at() == Some(step)
    })
    .await;
}

fn holds_all(f: &Fixture, on: usize, id: &str) -> bool {
    f.holders(id).contains(&on)
}

/// The replicas of the app, its leader first, then the nodes it is not on.
fn nodes_of(f: &Fixture) -> (Vec<usize>, Vec<usize>) {
    let leader = f.leader();
    let on = placed(f, leader);
    let (mut on, off): (Vec<usize>, Vec<usize>) =
        (0..f.c.nodes.len()).partition(|i| on.contains(&(*i as u64 + 1)));
    on.sort_by_key(|i| *i != leader);
    (on, off)
}

/// The app's leader on a cluster of four, and the three other nodes, the one it is not on last:
/// a move onto them that the leader leaves.
fn away(f: &Fixture) -> (usize, Vec<usize>) {
    let (on, off) = nodes_of(f);
    (on[0], vec![on[1], on[2], off[0]])
}

/// A move still at its end when the app was moved again elsewhere changes nothing: its last
/// write would name the nodes it left the app on, and one that took writes since would drop its
/// copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_overtaken_by_another_never_ends() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (first, target) = away(&f);
    f.node(first).stop_move_at(Some("voted"), false);
    let slow = moved(&f, first, &target);
    let other = async {
        until_held(&f, first, "voted").await;
        let leads = || f.c.app_leader(&f.app).filter(|i| target.contains(i));
        f.until("a node it was moved onto leads", || leads().is_some())
            .await;
        // Back onto the node that left, in place of one that follows.
        let next = leads().unwrap();
        let stays = target.iter().copied().find(|i| *i != next).unwrap();
        let last = [first, next, stays];
        let _moved = moved_in_the_end(&f, &last).await;
        let (id, ..) = f.put(150_000, 41).await;
        f.node(first).stop_move_at(None, false);
        (id, last)
    };
    let (slow, (id, last)) = tokio::join!(slow, other);
    assert!(slow.is_err(), "the move that was overtaken: {slow:?}");
    // Long enough for a node that lost its place to have dropped the group.
    for _ in 0..30 {
        for i in 0..4 {
            assert_eq!(placed(&f, i), ids(&last), "node {i}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    f.until("every node it is on has the write it acknowledged", || {
        last.iter().all(|i| f.mark(*i, &id).is_some())
    })
    .await;
}

/// A file whose bytes were on their way while the app was moved onto a node that did not get
/// them is on that node, or its call failed: the leader that leaves commits nothing after the
/// last hand-over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_committed_while_the_app_moves_reaches_the_node_that_joins() {
    file_committed_while_moved(None).await;
}

/// The same where the removed leader still leads when the move stops waiting for it: the move
/// ends, and that leader commits nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_ends_though_the_leader_it_removes_is_slow_to_hand_leadership_on() {
    file_committed_while_moved(Some(Duration::ZERO)).await;
}

async fn file_committed_while_moved(lead_on: Option<Duration>) {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (leader, target) = away(&f);
    let joins = target[2];
    if let Some(wait) = lead_on {
        f.node(leader).set_move_lead_on_wait(wait);
    }
    f.node(leader).stop_move_at(Some("voted"), false);
    let (reached, release) = f.node(leader).hold_next_file_push();
    let written = f.put(150_000, 42);
    let moves = async {
        reached.notified().await;
        // Else the node that joined fetches what it lacks, as long as the others are there.
        for i in (0..4).filter(|i| *i != joins) {
            f.node(i).set_peer_blobs(PeerBlobs::ServeWrong);
        }
        let ends = async {
            // A move that changes the voters without waiting for the write gets there meanwhile,
            // and its leader goes on leading for a moment.
            let mut looks = 0;
            while voters(&f, leader) != ids(&target) && looks < 1000 {
                tokio::time::sleep(Duration::from_millis(2)).await;
                looks += 1;
            }
            release.notify_one();
            // Long enough for the entry to commit through the node that leaves.
            tokio::time::sleep(Duration::from_millis(500)).await;
            f.node(leader).stop_move_at(None, false);
        };
        tokio::join!(moved(&f, leader, &target), ends).0
    };
    let ((id, ..), moved) = tokio::join!(written, moves);
    let _moved = moved.unwrap();
    assert!(
        holds_all(&f, joins, &id),
        "the node that joined lacks a file the app acknowledged"
    );
}

/// Nobody waits out an election when a move takes the app off its leader: elections here take
/// longer than the write after the move may.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_moved_away_hands_the_app_on_without_an_election() {
    let slow_elections = |cfg: &mut calimero_node::Config| {
        more_fuel(cfg);
        cfg.raft.election_min_ms = 8_000;
        cfg.raft.election_max_ms = 9_000;
    };
    let f = start_with(Cluster::start_with(4, slow_elections).await).await;
    let (leader, target) = away(&f);
    let _moved = moved(&f, leader, &target).await.unwrap();
    let written = tokio::time::timeout(Duration::from_secs(4), f.put(1_000, 43)).await;
    assert!(written.is_ok(), "the app waited for an election");
    assert!(f.leader() != leader);
}

/// A leader a move removes leads until the test hands leadership on ([`hand_on`]). Heartbeats
/// are slow so that the group, which goes quiet after ten of them, does not meanwhile.
fn leads_on(cfg: &mut calimero_node::Config) {
    more_fuel(cfg);
    cfg.raft.heartbeat_ms = 1_000;
    cfg.raft.election_min_ms = 3_000;
    cfg.raft.election_max_ms = 4_000;
    calimero_log::testing::lead_after_removal(&cfg.data_dir);
}

/// Makes the leader the move removed, node index `from`, hand the app on to `to` and step down.
async fn hand_on(f: &Fixture, from: usize, to: usize) {
    let raft = f.node(from).hosted(&f.app).unwrap().raft();
    let trigger = raft.trigger();
    trigger.transfer_leader(to as u64 + 1).await.unwrap();
    trigger.refresh_server_state(None, None).await.unwrap();
}

/// A leader the move removed, and that still leads when the move goes on, commits nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_leader_that_still_leads_commits_nothing() {
    let f = start_with(Cluster::start_with(4, leads_on).await).await;
    let (leader, target) = away(&f);
    f.node(leader)
        .set_move_lead_on_wait(Duration::from_millis(100));
    f.node(leader).stop_move_at(Some("voted"), false);
    let g = f.node(leader).hosted(&f.app).unwrap();
    let write = async {
        until_held(&f, leader, "voted").await;
        let before = g.status();
        let written = tokio::time::timeout(Duration::from_secs(1), f.put(1_000, 44)).await;
        let after = g.status();
        f.node(leader).stop_move_at(None, false);
        assert!(before.is_leader && after.is_leader, "it stepped down");
        assert!(written.is_err(), "it answered a write");
        assert_eq!(after.last_log, before.last_log);
        hand_on(&f, leader, target[0]).await;
    };
    let (moved, ()) = tokio::join!(moved(&f, leader, &target), write);
    let _moved = moved.unwrap();
}

/// A leader the move removed gives up its read lease with its vote: while it leads on, each strong
/// read asks a majority, and none is answered once the new voters do not hear it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_leader_that_still_leads_reads_from_no_lease() {
    // The shortest election timeout of `leads_on`, less the lease's margin of a tenth.
    const LEASE: Duration = Duration::from_millis(2_700);
    let f = start_with(Cluster::start_with(4, leads_on).await).await;
    let (leader, target) = away(&f);
    f.node(leader)
        .set_move_lead_on_wait(Duration::from_millis(100));
    f.node(leader).stop_move_at(Some("voting"), false);
    let g = f.node(leader).hosted(&f.app).unwrap();
    let silence = |hold| {
        for i in &target {
            calimero_node::testing::silence_raft(&f.c.urls[*i], g.id(), hold);
        }
    };
    let rounds = || async {
        let before = g.confirmations();
        g.read_strong(|_, _| ()).await.unwrap();
        g.confirmations() - before
    };
    let reads = async {
        until_held(&f, leader, "voting").await;
        // Any lease taken so far ends, so the next one is new.
        g.set_read_lease(false);
        g.set_read_lease(true);
        let from = tokio::time::Instant::now();
        assert!(rounds().await > 0, "a lease without a round");
        assert_eq!(rounds().await, 0, "from the lease");
        f.node(leader).stop_move_at(Some("voted"), false);
        until_held(&f, leader, "voted").await;
        for _ in 0..3 {
            assert!(rounds().await > 0, "from a lease without a vote");
        }
        silence(true);
        assert!(g.status().is_leader, "it stepped down");
        let asked = from.elapsed();
        let read = g.read_strong(|_, applied| applied).await;
        silence(false);
        f.node(leader).stop_move_at(None, false);
        assert!(read.is_err(), "the new voters do not hear it: {read:?}");
        assert!(asked < LEASE, "the lease would have ended: {asked:?}");
        hand_on(&f, leader, target[0]).await;
    };
    let (moved, ()) = tokio::join!(moved(&f, leader, &target), reads);
    let _moved = moved.unwrap();
}

/// The writes a move holds go on once the leader it removed stepped down, also while the move's
/// last write waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_go_on_once_the_removed_leader_stepped_down() {
    let f = start_with(Cluster::start_with(4, leads_on).await).await;
    let (leader, target) = away(&f);
    f.node(leader)
        .set_move_lead_on_wait(Duration::from_millis(100));
    f.node(leader).stop_move_at(Some("voted"), false);
    let g = f.node(leader).hosted(&f.app).unwrap();
    let hold_system = |hold| {
        for url in &f.c.urls {
            calimero_node::testing::hold_raft(url, SYSTEM_GROUP, hold);
        }
    };
    let ended = std::sync::atomic::AtomicBool::new(false);
    let moves = async {
        let moved = moved(&f, leader, &target).await;
        ended.store(true, std::sync::atomic::Ordering::SeqCst);
        moved
    };
    let looks = async {
        until_held(&f, leader, "voted").await;
        assert!(g.status().is_leader, "it leads no more");
        hold_system(true);
        f.node(leader).stop_move_at(None, false);
        let free = g.hold_proposals(tokio::time::Instant::now() + Duration::from_millis(300));
        assert!(free.await.is_err(), "the hold ends before the step-down");
        hand_on(&f, leader, target[0]).await;
        f.until("the removed leader steps down", || !g.status().is_leader)
            .await;
        let free = g.hold_proposals(tokio::time::Instant::now() + Duration::from_secs(2));
        let free = free.await.map(drop);
        let waits = !ended.load(std::sync::atomic::Ordering::SeqCst);
        hold_system(false);
        assert!(waits, "the last write did not wait");
        assert!(free.is_ok(), "the hold outlasts the step-down: {free:?}");
    };
    let (moved, ()) = tokio::join!(moves, looks);
    let _moved = moved.unwrap();
}

/// A write goes through each node, `left` that the app moved off among them, and an ordinary read
/// there comes to see it.
async fn writes_and_reads_through_every_node(f: &Fixture, left: usize) {
    for i in 0..f.c.nodes.len() {
        let put = f.put_through(i, 1_000, 70 + i as u64);
        let put = tokio::time::timeout(Duration::from_secs(5), put).await;
        let (id, ..) = put.unwrap_or_else(|_| panic!("no write through node {i}; {left} left"));
        crate::harness::poll::eventually(
            Duration::from_secs(5),
            &format!("node {i} reads what was written; {left} left"),
            || async {
                let views = f.clients[i].apps();
                let args = Some(json!({ "id": id }));
                let stale = Some(ViewsRequestConsistency::Stale);
                let read = views.view(&f.app, "fileInfo", args, stale, None).await;
                match read {
                    Ok(info) if !info.result.is_null() => Ok(()),
                    other => Err(format!("{other:?}")),
                }
            },
        )
        .await;
    }
}

/// Sends the move to whichever node leads, again while it is refused as one under way or cut
/// short, as an operator would.
async fn moved_in_the_end(f: &Fixture, target: &[usize]) -> Value {
    crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the move sent again ends",
        || async {
            let on = f.c.app_leader(&f.app).ok_or("no leader")?;
            (moved(f, on, target).await).map_err(|e| {
                assert_ne!(e.code(), Some("REJECTED"), "{e}");
                e.to_string()
            })
        },
    )
    .await
}

/// What `work` answers, how often the app's group lost its leader meanwhile, and the longest it
/// had none.
async fn watching_the_lead<T>(f: &Fixture, work: impl Future<Output = T>) -> (T, u32, Duration) {
    let (mut lost, mut longest) = (0, Duration::ZERO);
    let mut without: Option<std::time::Instant> = None;
    let mut work = std::pin::pin!(work);
    loop {
        tokio::select! {
            done = &mut work => return (done, lost, longest),
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
        if f.c.app_leader(&f.app).is_some() {
            without = None;
            continue;
        }
        if without.is_none() {
            lost += 1;
        }
        let since = *without.get_or_insert_with(std::time::Instant::now);
        longest = longest.max(since.elapsed());
    }
}

/// Whether `GET /ops/placement` says a move of the app is under way.
async fn moving(f: &Fixture, on: usize) -> bool {
    let ops = f.c.client(on);
    ops.use_api_key("ops-secret").await;
    let placement = ops.ops().placement().await.map(wire).unwrap();
    let apps = placement["apps"].as_array().unwrap();
    let app = apps.iter().find(|a| a["app"] == json!(f.app)).unwrap();
    app["moving"] == json!(true)
}

fn voters(f: &Fixture, on: usize) -> BTreeSet<u64> {
    (f.node(on)
        .hosted_even_empty(&f.app)
        .unwrap()
        .status()
        .voters
        .into_iter())
    .collect()
}

fn ids(nodes: &[usize]) -> BTreeSet<u64> {
    nodes.iter().map(|i| *i as u64 + 1).collect()
}

/// The node of an app on one replica ([`alone`]), and the others.
fn on_one(f: &Fixture) -> (usize, Vec<usize>) {
    let (on, off) = nodes_of(f);
    assert_eq!(on.len(), 1);
    (on[0], off)
}

/// A raise a new replica does not follow gives up without a voter change, keeps the app
/// writing, and says it did not end; sent again, it ends with every file on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_raise_cut_short_shows_until_the_same_move_ends_it() {
    let f = start_with(Cluster::start_with(3, alone).await).await;
    let (first, others) = on_one(&f);
    let all = [first, others[0], others[1]];
    let group = f.node(first).hosted(&f.app).unwrap().id();
    let lagging = &f.node(others[0]).config.data_dir;
    calimero_log::testing::cut_off(lagging, group);
    f.node(first)
        .set_move_join_stall(Duration::from_millis(1500));
    let e = moved(&f, first, &all).await.unwrap_err();
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    assert_eq!(voters(&f, first), ids(&[first]));
    assert!(
        moving(&f, first).await,
        "nothing says the raise did not end"
    );
    assert_eq!(placed(&f, first), ids(&all));
    let (id, ..) = f.put(150_000, 43).await;

    calimero_log::testing::reconnect(lagging, group);
    let _moved = moved_in_the_end(&f, &all).await;
    assert!(!moving(&f, first).await);
    assert_eq!(voters(&f, first), ids(&all));
    assert_eq!(placed(&f, first), ids(&all));
    assert_eq!(f.holders(&id).len(), 3);
}

/// A raise whose last hand-over fails is not done, and is not `unchanged` when sent again: the
/// files made meanwhile were on one node only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_raise_whose_files_were_not_handed_over_is_not_done() {
    let f = start_with(Cluster::start_with(3, alone).await).await;
    let (first, others) = on_one(&f);
    let all = [first, others[0], others[1]];
    let (id, ..) = f.put(150_000, 44).await;
    f.node(first).stop_move_at(Some("handing over"), true);
    let e = moved(&f, first, &all).await.unwrap_err();
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    assert!(moving(&f, first).await);
    for h in f.segments_of(&id) {
        f.node(others[0]).engine.delete_segment(&h).unwrap();
    }
    f.node(first).stop_move_at(None, false);
    let again = moved(&f, first, &all).await.unwrap();
    assert_eq!(again["unchanged"], json!(false), "{again}");
    assert_eq!(f.holders(&id).len(), 3);
    let done = moved(&f, f.leader(), &all).await.unwrap();
    assert_eq!(done["unchanged"], json!(true), "{done}");
}

/// A move onto a replica that lags leaves the voters as they are and the app writing: a voter
/// change would leave the app one more slow node away from holding every write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_is_not_moved_onto_a_replica_that_lags() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (leader, target) = away(&f);
    let before = voters(&f, leader);
    // One that votes already and stays: only a new entry tells that it does not follow.
    let lagging = target[0];
    let group = f.node(leader).hosted(&f.app).unwrap().id();
    calimero_log::testing::cut_off(&f.node(lagging).config.data_dir, group);
    f.node(leader)
        .set_move_join_stall(Duration::from_millis(1500));
    let e = moved(&f, leader, &target).await.unwrap_err();
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    assert_eq!(voters(&f, leader), before);
    let (id, ..) = f.put(150_000, 45).await;

    calimero_log::testing::reconnect(&f.node(lagging).config.data_dir, group);
    let _moved = moved_in_the_end(&f, &target).await;
    f.until("it reads where the app is", || {
        placed(&f, lagging) == ids(&target)
    })
    .await;
    assert!(holds_all(&f, lagging, &id));
}

/// An app on one replica moves onto three others, none of which was on it: what it holds goes
/// along, and the node it leaves drops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_on_one_replica_moves_to_three_others_with_its_files() {
    let f = start_with(Cluster::start_with(4, alone).await).await;
    let (first, others) = on_one(&f);
    let (id, ..) = f.put(150_000, 46).await;
    // Only the move brings the file along: no new node can fetch it.
    f.node(first).set_peer_blobs(PeerBlobs::ServeWrong);
    let _moved = moved(&f, first, &others).await.unwrap();
    f.until("a node it moved to leads", || {
        f.c.app_leader(&f.app).is_some_and(|i| others.contains(&i))
    })
    .await;
    f.until("the node it left drops it", || {
        f.node(first).hosted_even_empty(&f.app).is_none()
    })
    .await;
    assert!(others.iter().all(|i| holds_all(&f, *i, &id)));
    let (later, ..) = f.put(150_000, 47).await;
    f.until("the new replicas take what it writes", || {
        others.iter().all(|i| f.mark(*i, &later).is_some())
    })
    .await;
    assert_eq!(placed(&f, others[0]), ids(&others));
}

/// The node that runs a move stops at `step` and starts again; the move, sent again, ends on
/// `target` with every file the app acknowledged.
async fn a_move_goes_on_after_a_restart(step: &'static str, raise: bool) {
    let nodes = if raise {
        Cluster::start_with(3, alone).await
    } else {
        Cluster::start_with(4, more_fuel).await
    };
    let mut f = start_with(nodes).await;
    let (runs, target) = if raise {
        let (first, others) = on_one(&f);
        (first, vec![first, others[0], others[1]])
    } else {
        away(&f)
    };
    let (id, ..) = f.put(150_000, 48).await;
    f.node(runs).stop_move_at(Some(step), false);
    {
        let cut = moved(&f, runs, &target);
        tokio::select! {
            ended = cut => panic!("the move ended: {ended:?}"),
            () = until_held(&f, runs, step) => {}
        }
    }
    assert!(moving(&f, runs).await, "at {step}");
    // The task that runs the move ends with its node: nothing after the step is done.
    f.node(runs).stop_move_at(Some(step), true);
    f.c.restart(runs, more_fuel).await;
    let _moved = moved_in_the_end(&f, &target).await;
    let on = f.leader();
    f.until("it reads where the app is", || {
        placed(&f, on) == ids(&target)
    })
    .await;
    assert_eq!(voters(&f, on), ids(&target));
    assert!(!moving(&f, on).await);
    for i in &target {
        assert!(holds_all(&f, *i, &id), "node {i}");
    }
    let (later, ..) = f.put(150_000, 49).await;
    assert!(!f.holders(&later).is_empty());
}

macro_rules! restarted_at {
    ($($name:ident: $step:literal, $raise:literal;)*) => {$(
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() {
            a_move_goes_on_after_a_restart($step, $raise).await;
        }
    )*};
}

restarted_at! {
    a_move_away_goes_on_after_a_restart_as_it_joins: "joining", false;
    a_move_away_goes_on_after_a_restart_before_its_voters_change: "voting", false;
    a_move_away_goes_on_after_a_restart_once_its_voters_changed: "voted", false;
    a_raise_goes_on_after_a_restart_as_it_joins: "joining", true;
    a_raise_goes_on_after_a_restart_before_its_voters_change: "voting", true;
    a_raise_goes_on_after_a_restart_once_its_voters_changed: "voted", true;
}

/// A record that leaves out the voter that leads the group, as a move could write it below the
/// cluster version that names moves, deletes nothing there while it leads the group.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_keeps_the_group_it_leads_whatever_the_record_says() {
    let f = start_with(Cluster::start_with(4, alone).await).await;
    let (first, others) = on_one(&f);
    let (id, ..) = f.put(150_000, 50).await;
    let proof = move_proof(&f, &others);
    let union = [first, others[0], others[1], others[2]];
    write_step(&f, first, &union, begins(&f, first), &proof).await;
    write_step(&f, first, &others, MoveStep::Finish, &proof).await;
    assert_eq!(placed(&f, first), ids(&others));
    for _ in 0..30 {
        assert!(f.mark(first, &id).is_some(), "the group it leads is gone");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The app's group and its voters as `GET /ops/status` lists them on node `on`, `None` without a
/// copy there: what the runbook tells a copy left behind from the app's data by.
async fn listed(f: &Fixture, on: usize) -> Option<(u64, BTreeSet<u64>)> {
    let ops = f.c.client(on);
    ops.use_api_key("ops-secret").await;
    let status = ops.ops().status(None, None).await.map(wire).unwrap();
    let items = status["items"].as_array().unwrap();
    let status = &items.iter().find(|i| i["app"] == json!(f.app))?["status"];
    let voters = status["voters"].as_array().unwrap();
    Some((
        status["group"].as_u64().unwrap(),
        voters.iter().map(|id| id.as_u64().unwrap()).collect(),
    ))
}

/// Whether each of `nodes` keeps what it holds without judging it.
fn judge_nothing(f: &Fixture, nodes: &[usize], on: bool) {
    for i in nodes {
        calimero_node::testing::keep_app_groups(&f.node(*i).config.data_dir, on);
    }
}

/// Forms a second group of the app's id on `other`, which never held the app, as an older release
/// could: the record names it alone, and it forms one. The nodes of `on` judge nothing from here.
async fn second_group(f: &Fixture, on: &[usize], other: usize) {
    judge_nothing(f, on, true);
    let proof = move_proof(f, &[other]);
    let union: Vec<usize> = on.iter().copied().chain([other]).collect();
    write_step(f, on[0], &union, begins(f, on[0]), &proof).await;
    write_step(f, on[0], &[other], MoveStep::Finish, &proof).await;
    let copy = || f.node(other).hosted_even_empty(&f.app);
    f.until("the other node starts a copy", || copy().is_some())
        .await;
    // A copy it started while the move was under way waits for a leader to add it.
    let alone = [(other as u64 + 1, f.c.urls[other].clone())].into();
    copy().unwrap().initialize(alone).await.unwrap();
    // It takes a member only once the first entry of its own term is committed.
    f.until("the other node leads a group of its own", || {
        let led = f.node(other).hosted(&f.app).map(|g| g.status());
        led.is_some_and(|s| s.is_leader && s.applied > 0)
    })
    .await;
    f.until("the nodes the app is on read the record", || {
        on.iter().all(|i| placed(f, *i) == ids(&[other]))
    })
    .await;
}

/// Where two groups run under one id, a leader keeps its copy though it hears from the other that
/// it is out, and a move is refused whichever node takes it, the leaders too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_groups_of_one_id_both_stay_and_no_move_runs() {
    let f = start_with(Cluster::start_with(4, alone).await).await;
    let (first, others) = on_one(&f);
    let (id, ..) = f.put(150_000, 54).await;
    // Both groups have the same learner, so only the leader's own answer says that it is not out.
    let (other, shared) = (others[0], others[1]);
    let join = async |f: &Fixture, leader: usize| {
        let soon = tokio::time::Instant::now() + Duration::from_secs(10);
        let g = f.node(leader).hosted(&f.app).unwrap();
        g.add_learner_unwaited(shared as u64 + 1, f.c.urls[shared].clone(), soon)
            .await
            .unwrap();
    };
    join(&f, first).await;
    second_group(&f, &[first], other).await;
    join(&f, other).await;
    judge_nothing(&f, &[first], false);
    stays_on(&f, first, &id).await;
    for i in 0..4 {
        for target in [[first, shared, others[2]], [other, shared, others[2]]] {
            let e = moved(&f, i, &target).await.unwrap_err();
            assert_eq!(e.code(), Some("APP_GROUP_SPLIT"), "node {i}: {e}");
            for leads in [first, other] {
                let named = format!("node {} leads", leads + 1);
                assert!(e.to_string().contains(&named), "{e}");
            }
        }
    }
    assert_eq!(placed(&f, first), ids(&[other]));
    assert_eq!(voters(&f, first), ids(&[first]));
}

/// A copy whose Raft core has not started yet stays, though another group of its id answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_is_still_starting_stays_though_another_group_of_its_id_answers() {
    let mut f = start_with(Cluster::start_with(4, alone).await).await;
    let (first, others) = on_one(&f);
    let other = others[0];
    let (id, ..) = f.put(150_000, 56).await;
    let group = f.node(first).hosted(&f.app).unwrap().id();
    second_group(&f, &[first], other).await;
    let dir = f.node(first).config.data_dir.clone();
    calimero_log::testing::hold_votes(&dir, group, true);
    judge_nothing(&f, &[first], false);
    f.c.restart(first, more_fuel).await;
    f.until("the node starts its copy", || f.mark(first, &id).is_some())
        .await;
    assert!(voters(&f, first).is_empty(), "its core has started");
    stays_on(&f, first, &id).await;
    calimero_log::testing::hold_votes(&dir, group, false);
    f.until("the copy leads again", || {
        f.node(first)
            .hosted_even_empty(&f.app)
            .unwrap()
            .status()
            .is_leader
    })
    .await;
    stays_on(&f, first, &id).await;
}

/// A leader begins no move while no majority confirms it: another group of the id may answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_nobody_confirmed_begins_no_move() {
    let f = start_with(Cluster::start_with(4, alone).await).await;
    let (first, others) = on_one(&f);
    second_group(&f, &[first], others[0]).await;
    let dir = f.node(first).config.data_dir.clone();
    calimero_node::testing::confirm_no_group(&dir, true);
    let epoch = |f: &Fixture| (f.node(first)).sys(|s| s.apps.records[&f.app].replicas_epoch);
    let before = epoch(&f);
    f.node(first)
        .set_move_join_stall(Duration::from_millis(1500));
    let e = moved(&f, first, &others).await.unwrap_err();
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    assert_eq!(epoch(&f), before, "a move began");
    assert!(learners(&f, first).is_empty());
    assert_eq!(voters(&f, first), ids(&[first]));
    calimero_node::testing::confirm_no_group(&dir, false);
    let e = moved(&f, first, &others).await.unwrap_err();
    assert_eq!(e.code(), Some("APP_GROUP_SPLIT"), "{e}");
}

/// A node cut off while its app went to nodes it never knew keeps its copy, until a move brings
/// the app onto it and another one takes it off again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_that_knows_no_member_left_goes_after_a_move_there_and_back() {
    use calimero_node::testing::hold_raft;
    let f = start_with(Cluster::start_with(6, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let cut = on[2];
    let (id, ..) = f.put(150_000, 57).await;
    f.until("every replica holds the file", || {
        on.iter().all(|i| f.mark(*i, &id).is_some())
    })
    .await;
    let group = f.node(cut).hosted(&f.app).unwrap().id();
    hold_raft(&f.c.urls[cut], group, true);
    let _moved = moved(&f, on[0], &off).await.unwrap();
    f.until("the record names the new nodes", || {
        placed(&f, cut) == ids(&off)
    })
    .await;
    hold_raft(&f.c.urls[cut], group, false);
    stays_on(&f, cut, &id).await;
    let same = moved_in_the_end(&f, &off).await;
    assert_eq!(same["unchanged"], json!(true), "{same}");
    f.until("the nodes that followed the move drop their copies", || {
        on[..2]
            .iter()
            .all(|i| f.node(*i).hosted_even_empty(&f.app).is_none())
    })
    .await;
    for i in &on[..2] {
        assert_eq!(listed(&f, *i).await, None, "node {i}");
    }
    assert_eq!(listed(&f, cut).await, Some((group, ids(&on))));
    for i in &off {
        assert_eq!(listed(&f, *i).await, Some((group, ids(&off))), "node {i}");
    }
    let (later, ..) = f.put(150_000, 58).await;
    // The leader stays: taking it off costs a hand-over of its own.
    let leads = f.c.app_leader(&f.app).unwrap();
    let other = *off.iter().find(|i| **i != leads).unwrap();
    let there = [cut, leads, other];
    let (_there, lost, longest) = watching_the_lead(&f, moved_in_the_end(&f, &there)).await;
    assert!(lost <= 1, "the group lost its leader {lost} times");
    assert!(
        longest < Duration::from_secs(3),
        "no leader for {longest:?}"
    );
    f.until("the copy follows the group", || {
        f.mark(cut, &later).is_some()
    })
    .await;
    let _back = moved_in_the_end(&f, &off).await;
    f.until("the copy left behind is gone", || {
        f.node(cut).hosted_even_empty(&f.app).is_none()
    })
    .await;
    for file in [&id, &later] {
        assert!(off.iter().all(|i| holds_all(&f, *i, file)));
    }
}

/// A node waits for an app's leader only while a move under way names it: the record alone, or
/// a node the app is not on, is no reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_waits_for_a_leader_only_while_a_move_brings_the_app_there() {
    let f = start_with(Cluster::start_with(5, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let group = f.node(on[0]).hosted(&f.app).unwrap().id();
    let ask = async |from: usize, to: usize| {
        let body = json!({ "app": f.app, "group": group }).to_string().into();
        as_node(&f, from, to, Method::POST, "internal/await-leader", body).await
    };
    assert_eq!(ask(on[0], on[1]).await, 409, "no move is under way");
    assert_eq!(ask(on[0], off[0]).await, 409, "the app is not there");
    f.node(on[0]).stop_move_at(Some("joining"), true);
    let target = [&on[..], &off[..1]].concat();
    let e = moved(&f, on[0], &target).await.unwrap_err();
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    assert_eq!(ask(on[0], off[0]).await, 200);
    assert_eq!(ask(on[0], off[1]).await, 409, "the move names another node");
    assert_eq!(
        ask(off[1], off[0]).await,
        409,
        "the move names not the caller"
    );
    assert_eq!(
        ask(on[1], on[0]).await,
        200,
        "a leader answers that it does not wait"
    );
    assert!(f.node(on[0]).hosted(&f.app).unwrap().status().is_leader);
}

/// A copy stays where its own group has no leader and only a group it never knew answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_without_a_leader_stays_though_another_of_its_id_answers() {
    let mut f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (id, ..) = f.put(150_000, 55).await;
    f.until("every replica holds the file", || {
        on.iter().all(|i| f.mark(*i, &id).is_some())
    })
    .await;
    let group = f.node(on[0]).hosted(&f.app).unwrap().id();
    second_group(&f, &on, off[0]).await;
    let hold = |f: &Fixture, held: bool| {
        for i in &on {
            calimero_node::testing::hold_raft(&f.c.urls[*i], group, held);
        }
    };
    hold(&f, true);
    let leads = |f: &Fixture| {
        on.iter()
            .any(|i| (f.node(*i).hosted(&f.app)).is_some_and(|g| g.status().is_leader))
    };
    for i in on
        .iter()
        .filter(|i| f.node(**i).hosted(&f.app).unwrap().status().is_leader)
        .copied()
        .collect::<Vec<_>>()
    {
        f.c.restart(i, more_fuel).await;
    }
    f.until("the restarted node starts its copy", || {
        on.iter().all(|i| f.mark(*i, &id).is_some()) && !leads(&f)
    })
    .await;
    judge_nothing(&f, &on, false);
    for i in &on {
        stays_on(&f, *i, &id).await;
    }
    for i in &on {
        assert_eq!(listed(&f, *i).await, Some((group, ids(&on))), "node {i}");
    }
    assert_eq!(listed(&f, off[0]).await, Some((group, ids(&off))));
    hold(&f, false);
    f.until("the group leads again", || leads(&f)).await;
}

/// Any node records where an app is once exactly the move's target votes, whatever learner is left
/// over, and the group's leader takes that out; two that record it at once both do.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn where_an_app_is_is_recorded_though_its_group_has_a_learner_left_over() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (first, joined, named) = (on[0], off[0], &on[1..]);
    let proof = move_proof(&f, named);
    write_step(&f, first, &on, begins(&f, first), &proof).await;
    write_step(&f, first, named, MoveStep::Finish, &proof).await;
    let g = f.node(first).hosted(&f.app).unwrap();
    let soon = tokio::time::Instant::now() + Duration::from_secs(10);
    let _index = g
        .add_learner_unwaited(joined as u64 + 1, f.c.urls[joined].clone(), soon)
        .await
        .unwrap();
    f.until("every node reads the record", || {
        (0..4).all(|i| placed(&f, i) == ids(named))
    })
    .await;
    let to_leader = async |at: usize| {
        let e = moved(&f, at, &on).await.unwrap_err();
        assert_eq!(e.code(), Some("NOT_LEADER"), "node {at}: {e}");
    };
    tokio::join!(to_leader(named[0]), to_leader(joined));
    assert_eq!(placed(&f, first), ids(&on));
    assert!(!moving(&f, first).await);
    let _moved = moved_in_the_end(&f, &on).await;
    assert!(learners(&f, first).is_empty());
}

/// An app made while the cluster had one node may be moved onto that node alone while it alone
/// votes and its majority confirms it: a raise cut short ends that way. Nowhere else, and not
/// unconfirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_may_stay_on_fewer_nodes_only_where_they_vote_already() {
    let f = start_with(Cluster::start_with(4, alone).await).await;
    let (first, others) = on_one(&f);
    let same = moved(&f, first, &[first]).await.unwrap();
    assert_eq!(same["unchanged"], json!(true), "{same}");
    let refused = async |target: &[usize]| {
        for on in [first, others[0]] {
            let e = moved(&f, on, target).await.unwrap_err();
            assert_eq!(e.code(), Some("TOO_FEW"), "{target:?} on node {on}: {e}");
        }
    };
    refused(&others[..1]).await;
    refused(&[first, others[0]]).await;

    f.node(first).stop_move_at(Some("joining"), true);
    let cut = moved(&f, first, &[first, others[0], others[1]]).await;
    assert!(cut.is_err(), "{cut:?}");
    f.node(first).stop_move_at(None, false);
    assert!(moving(&f, first).await);
    let dir = &f.node(first).config.data_dir;
    calimero_node::testing::confirm_no_group(dir, true);
    refused(&[first]).await;
    calimero_node::testing::confirm_no_group(dir, false);
    let _ended = moved(&f, first, &[first]).await.unwrap();
    assert!(!moving(&f, first).await);
    assert_eq!(placed(&f, first), ids(&[first]));
    assert_eq!(voters(&f, first), ids(&[first]));
}

/// A cluster goes from three nodes to one: the two that leave are drained, the app moves onto the
/// one that stays, and only then are they removed. It keeps what it acknowledged and takes writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cluster_shrinks_to_one_node_once_the_others_are_drained() {
    let mut f = start_with(Cluster::start_with(3, more_fuel).await).await;
    let (id, ..) = f.put(150_000, 51).await;
    let (on, _) = nodes_of(&f);
    // The app's leader is among those that go.
    let (stays, go) = (on[2], [on[0], on[1]]);
    let few = moved(&f, on[0], &[stays]).await.unwrap_err();
    assert_eq!(few.code(), Some("TOO_FEW"), "{few}");
    let ops = f.c.client(stays);
    ops.use_api_key("ops-secret").await;
    for i in &go {
        let node = (*i as u64 + 1).to_string();
        let signer = Some(&common::operator_sign as _);
        let _drained = ops.ops().drain_node(&node, signer).await.unwrap();
        // Drained is not removable: once no group votes on it, the app still keeps it.
        let asked = std::time::Instant::now();
        loop {
            let kept = remove_through_any(&f, *i).await.unwrap_err();
            if kept.contains("keeps a replica") {
                break;
            }
            assert!(
                asked.elapsed() < Duration::from_secs(60),
                "node {i}: {kept}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    let _moved = moved_in_the_end(&f, &[stays]).await;
    f.until("the node that stays leads the app alone", || {
        f.c.app_leader(&f.app) == Some(stays) && voters(&f, stays) == ids(&[stays])
    })
    .await;
    for i in &go {
        let asked = std::time::Instant::now();
        while let Err(e) = remove_through_any(&f, *i).await {
            assert!(asked.elapsed() < Duration::from_secs(60), "node {i}: {e}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    let node = f.node(stays);
    let status = node.system.status();
    assert_eq!(
        (status.voters, status.learners),
        (vec![stays as u64 + 1], vec![])
    );
    assert!(holds_all(&f, stays, &id));
    for i in go {
        f.c.stop(i).await;
    }
    let (later, ..) = f.put_through(stays, 150_000, 52).await;
    f.until("it takes writes", || f.mark(stays, &later).is_some())
        .await;
}

/// Removes node `i` through whichever node leads the system group; else the last refusal, one that
/// is not `NOT_LEADER` first.
async fn remove_through_any(f: &Fixture, i: usize) -> Result<(), String> {
    let mut refused = String::from("no node answered");
    for on in 0..f.c.nodes.len() {
        let ops = f.c.client(on);
        ops.use_api_key("ops-secret").await;
        let id = (i as u64 + 1).to_string();
        match ops
            .ops()
            .remove_node(&id, Some(&common::operator_sign))
            .await
        {
            Ok(_) => return Ok(()),
            Err(e) if e.code() == Some("NOT_LEADER") => {}
            Err(e) => refused = e.to_string(),
        }
    }
    Err(refused)
}

/// A node whose own record names other nodes keeps the app until it has read the record fresh, in
/// root's group and in the organization's: the app may be back on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_drops_an_app_only_once_its_record_is_read_fresh() {
    let mut f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (org, tenant) = f.node(0).sys(|s| {
        let org = s.apps.records[&f.app].org.clone();
        let tenant = s.tenant_groups[&org];
        (org, tenant)
    });
    // One that votes on the organization's group, so it holds that group without the app, but
    // does not lead it, which would leave nothing for it to miss.
    let leaves = (on[1..].iter().copied())
        .find(|i| {
            f.node(0)
                .sys(|s| s.group_voters[&tenant].contains(&(*i as u64 + 1)))
        })
        .unwrap();
    if f.node(leaves).leads_org(&org) {
        f.c.stop(leaves).await;
        f.until("another node leads the organization's group", || {
            (0..4).any(|i| i != leaves && f.node(i).leads_org(&org))
        })
        .await;
        f.c.restart(leaves, more_fuel).await;
    }
    let stays = on[1] + on[2] - leaves;
    let target = [on[0], stays, off[0]];
    let node = f.node(leaves);
    let kept = async |why: &str| {
        for _ in 0..25 {
            assert!(node.hosted_even_empty(&f.app).is_some(), "dropped {why}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    node.set_system_outage(true);
    let _moved = moved(&f, on[0], &target).await.unwrap();
    f.until("its own record names the other nodes", || {
        placed(&f, leaves) == ids(&target)
    })
    .await;
    kept("before root's group was read fresh").await;
    // Another entry of the organization's group this node has not applied.
    calimero_log::testing::hold_apply(&node.config.data_dir, tenant);
    let proof = move_proof(&f, &target);
    write_step(&f, on[0], &target, begins(&f, on[0]), &proof).await;
    write_step(&f, on[0], &target, MoveStep::Finish, &proof).await;
    node.set_system_outage(false);
    kept("before the organization's group was read fresh").await;
    calimero_log::testing::release_apply(&node.config.data_dir, tenant);
    f.until("the node the app left drops it", || {
        node.hosted_even_empty(&f.app).is_none()
    })
    .await;
}

/// A voter the app's record does not name keeps its copy, also over a restart, and the group goes
/// on with its vote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_voter_the_record_does_not_name_keeps_its_copy() {
    let mut f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (cut, voter) = (on[1], on[2]);
    let target = [on[0], cut, off[0]];
    let proof = move_proof(&f, &target);
    write_step(&f, on[0], &[0, 1, 2, 3], begins(&f, on[0]), &proof).await;
    write_step(&f, on[0], &target, MoveStep::Finish, &proof).await;
    f.until("the record names the other nodes", || {
        placed(&f, voter) == ids(&target)
    })
    .await;
    for _ in 0..30 {
        assert!(f.node(voter).hosted(&f.app).is_some(), "a voter's copy");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    f.c.restart(voter, more_fuel).await;
    f.until("the voter starts its copy again", || {
        f.node(voter).hosted(&f.app).is_some()
    })
    .await;
    let group = f.node(voter).hosted(&f.app).unwrap().id();
    // The leader and this voter are the majority.
    calimero_node::testing::hold_raft(&f.c.urls[cut], group, true);
    let (id, ..) = f.put(150_000, 61).await;
    f.until("the voter applied the write", || {
        f.mark(voter, &id).is_some()
    })
    .await;
    calimero_node::testing::hold_raft(&f.c.urls[cut], group, false);
}

/// A node voted out while it was cut off from its group keeps its copy while nobody tells it so,
/// asks again only after a pause, and drops the copy once the group's leader confirmed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_voted_out_while_cut_off_drops_its_copy_once_the_group_confirmed_it() {
    use calimero_node::testing::{hold_raft, member_asks, refuse_member_asks};
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let out = on[2];
    let others: Vec<usize> = (0..4).filter(|i| *i != out).collect();
    let dir = |i: usize| &f.node(i).config.data_dir;
    let group = f.node(out).hosted_even_empty(&f.app).unwrap().id();
    hold_raft(&f.c.urls[out], group, true);
    for i in &others {
        refuse_member_asks(dir(*i), true);
    }
    let target = [on[0], on[1], off[0]];
    let _moved = moved(&f, on[0], &target).await.unwrap();
    f.until("it asks whether it is out", || {
        placed(&f, out) == ids(&target) && others.iter().any(|i| member_asks(dir(*i)) > 0)
    })
    .await;
    // Less than it waits before it asks again.
    for _ in 0..30 {
        let g = f
            .node(out)
            .hosted_even_empty(&f.app)
            .expect("kept without an answer");
        assert!(g.status().voters.contains(&(out as u64 + 1)));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let asked: Vec<u32> = others.iter().map(|i| member_asks(dir(*i))).collect();
    // Once by the move, which asks who leads, and once by the node that is out.
    assert!(asked.iter().all(|n| *n <= 2), "asked {asked:?}");

    for i in &others {
        refuse_member_asks(dir(*i), false);
    }
    f.until("the node that is out drops its copy", || {
        f.node(out).hosted_even_empty(&f.app).is_none()
    })
    .await;
    hold_raft(&f.c.urls[out], group, false);
    let (id, ..) = f.put(150_000, 62).await;
    assert!(holds_all(&f, f.leader(), &id));
}

/// A copy whose Raft core stopped before its node was voted out stays while the group names the
/// node again, whatever the core last knew, and goes once the group does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_copy_stays_while_its_group_names_the_node() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (leader, stopped) = (on[0], on[2]);
    let dir = f.node(stopped).config.data_dir.clone();
    let g = f.node(stopped).hosted(&f.app).unwrap();
    judge_nothing(&f, &[stopped], true);
    calimero_log::testing::fail_state_reads(&dir, g.id());
    calimero_log::testing::fail_applies(&dir, g.id(), 1);
    let _file = f.put(150_000, 63).await;
    f.until("the core stopped", || g.stopped().is_some()).await;

    let target = [leader, on[1], off[0]];
    let _moved = moved_in_the_end(&f, &target).await;
    f.until("its own record names the other nodes", || {
        placed(&f, stopped) == ids(&target)
    })
    .await;
    // A leader takes a learner out that the app's record does not name.
    let take_out = |on: bool| {
        for i in target {
            let step = (!on).then_some("taking out");
            f.node(i).stop_move_at(step, false);
        }
    };
    take_out(false);
    let id = stopped as u64 + 1;
    let soon = || tokio::time::Instant::now() + Duration::from_secs(10);
    let led = f.node(f.leader()).hosted(&f.app).unwrap();
    let addr = f.c.urls[stopped].clone();
    let _index = led.add_learner_unwaited(id, addr, soon()).await.unwrap();
    judge_nothing(&f, &[stopped], false);
    for _ in 0..30 {
        assert!(f.node(stopped).hosted_even_empty(&f.app).is_some());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(g.stopped().is_some(), "it learnt of no change");

    led.remove_learners([id].into(), soon()).await.unwrap();
    f.until("the node that is out drops its copy", || {
        f.node(stopped).hosted_even_empty(&f.app).is_none()
    })
    .await;
    take_out(true);
    calimero_log::testing::heal_state_reads(&dir, g.id());
}

/// A move another one took the place of before its voter change leaves the voters as they are, and
/// the app writes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_overtaken_before_its_voter_change_changes_no_voter() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (leader, target) = away(&f);
    let before = voters(&f, leader);
    f.node(leader).stop_move_at(Some("voting"), false);
    let other = async {
        until_held(&f, leader, "voting").await;
        let proof = move_proof(&f, &[leader, target[0], target[2]]);
        write_step(&f, target[0], &[0, 1, 2, 3], begins(&f, target[0]), &proof).await;
        f.node(leader).stop_move_at(None, false);
    };
    let (moved, ()) = tokio::join!(moved(&f, leader, &target), other);
    let e = moved.unwrap_err();
    assert_eq!(e.code(), Some("REJECTED"), "{e}");
    assert_eq!(voters(&f, leader), before);
    let (id, ..) = f.put(150_000, 51).await;
    assert!(holds_all(&f, leader, &id));
}

fn learners(f: &Fixture, on: usize) -> Vec<u64> {
    f.node(on).hosted(&f.app).unwrap().status().learners
}

/// A move another one took the place of takes the nodes it added out of the group again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_overtaken_before_its_voter_change_leaves_no_learner() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let leader = on[0];
    let target = [on[0], on[1], off[0]];
    f.node(leader).stop_move_at(Some("voting"), false);
    let other = async {
        until_held(&f, leader, "voting").await;
        assert_eq!(learners(&f, leader), [off[0] as u64 + 1]);
        let proof = move_proof(&f, &on);
        write_step(&f, on[1], &[0, 1, 2, 3], begins(&f, on[1]), &proof).await;
        f.node(leader).stop_move_at(None, false);
    };
    let (moved, ()) = tokio::join!(moved(&f, leader, &target), other);
    assert_eq!(moved.unwrap_err().code(), Some("REJECTED"));
    assert_eq!(voters(&f, leader), ids(&on));
    assert!(learners(&f, leader).is_empty());
}

/// A move takes the learners one cut short left out of the group, so the node that never became a
/// voter drops its copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_takes_out_the_learners_of_one_cut_short() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (leader, joined) = (on[0], off[0]);
    f.node(leader).stop_move_at(Some("handing over"), true);
    let cut = moved(&f, leader, &[on[0], on[1], joined]).await;
    assert!(cut.is_err(), "{cut:?}");
    f.node(leader).stop_move_at(None, false);
    assert_eq!(learners(&f, leader), [joined as u64 + 1]);
    let _moved = moved(&f, leader, &on).await.unwrap();
    assert!(learners(&f, leader).is_empty());
    f.until("the node that never voted drops its copy", || {
        f.node(joined).hosted_even_empty(&f.app).is_none()
    })
    .await;
}

/// A move onto the nodes the app is on already changes nothing but a learner that is none of them,
/// which it takes out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_to_the_same_nodes_takes_out_a_learner_left_over() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (leader, joined) = (on[0], off[0]);
    let soon = tokio::time::Instant::now() + Duration::from_secs(10);
    let g = f.node(leader).hosted(&f.app).unwrap();
    let _index = g
        .add_learner_unwaited(joined as u64 + 1, f.c.urls[joined].clone(), soon)
        .await
        .unwrap();
    let done = moved_in_the_end(&f, &on).await;
    assert_eq!(done["unchanged"], json!(true), "{done}");
    assert!(learners(&f, leader).is_empty());
}

/// The voters node `on` counts for the app's group: by its newest membership and the committed one.
fn counted(f: &Fixture, on: usize) -> Option<BTreeSet<u64>> {
    (f.node(on).hosted_even_empty(&f.app)).map(|g| g.counted_voters())
}

/// A follower the voter change took out stands for no election: while the move is not done it is a
/// learner and knows that it votes no more. The move sent again takes it out, and its copy goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_that_left_votes_no_more_while_its_move_is_not_done() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (leader, left) = (on[0], on[2]);
    let target = [leader, on[1], off[0]];
    f.node(leader).stop_move_at(Some("voted"), true);
    let e = moved(&f, leader, &target).await.unwrap_err();
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    f.until("the follower knows that it votes no more", || {
        counted(&f, left) == Some(ids(&target))
    })
    .await;
    let its_group = f.node(left).hosted_even_empty(&f.app).unwrap();
    let timeout = Duration::from_millis(f.node(leader).config.raft.election_max_ms);
    let until = tokio::time::Instant::now() + timeout * 4;
    while tokio::time::Instant::now() < until {
        let voted_for = its_group.metrics().vote.leader_id.node_id;
        assert_ne!(voted_for, left as u64 + 1, "it stood for election");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(learners(&f, leader), [left as u64 + 1]);
    f.node(leader).stop_move_at(None, false);
    let _moved = moved_in_the_end(&f, &target).await;
    assert!(learners(&f, f.leader()).is_empty());
    f.until("its copy goes", || {
        f.node(left).hosted_even_empty(&f.app).is_none()
    })
    .await;
}

/// A node that is down holds up neither the move that drops it nor the group, and drops its copy
/// once it is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_off_a_node_that_is_down_leaves_no_learner() {
    let mut f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (leader, down) = (on[0], on[2]);
    f.c.stop(down).await;
    let target = [leader, on[1], off[0]];
    let _moved = moved_in_the_end(&f, &target).await;
    assert!(learners(&f, leader).is_empty());
    let (id, ..) = f.put(150_000, 65).await;
    assert!(holds_all(&f, leader, &id));
    f.c.restart(down, more_fuel).await;
    f.until("the node that was down drops its copy", || {
        placed(&f, down) == ids(&target) && f.node(down).hosted_even_empty(&f.app).is_none()
    })
    .await;
}

/// A move sent right after another one ends too: at most it is told that the app is busy while the
/// new leader takes the dropped follower out. The follower it brings back stays a voter.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_sent_right_after_another_one_ends() {
    let f = start_with(Cluster::start_with(5, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let _moved = moved(&f, on[0], &[on[1], off[0], off[1]]).await.unwrap();
    let back = [on[1], off[0], on[2]];
    let asked = std::time::Instant::now();
    loop {
        let leads = f.c.app_leader(&f.app).unwrap_or(off[0]);
        match moved(&f, leads, &back).await {
            Ok(_) => break,
            Err(e) => assert!(
                matches!(e.code(), Some("MOVE_IN_PROGRESS" | "NOT_LEADER")),
                "{e}"
            ),
        }
        assert!(asked.elapsed() < Duration::from_secs(10), "still busy");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    f.until("nobody is left over", || {
        let leads = f.c.app_leader(&f.app);
        leads.is_some_and(|l| learners(&f, l).is_empty()) && counted(&f, on[2]) == Some(ids(&back))
    })
    .await;
    let (id, ..) = f.put(150_000, 67).await;
    assert!(holds_all(&f, on[2], &id));
}

/// The group's new leader takes out the follower that a move dropped together with the old leader.
/// A move that wants that node back waits for it, and the node it joins then stays a voter.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_the_app_comes_back_to_while_the_dropped_are_taken_out_stays() {
    let f = start_with(Cluster::start_with(5, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (old, stays, back) = (on[0], on[1], on[2]);
    let target = [stays, off[0], off[1]];
    for i in target {
        f.node(i).stop_move_at(Some("taking out"), false);
    }
    let _moved = moved(&f, old, &target).await.unwrap();
    let held = || (target.into_iter()).find(|i| f.node(*i).move_held_at() == Some("taking out"));
    f.until("the new leader takes it out", || held().is_some())
        .await;
    let first = held().unwrap();
    assert_eq!(learners(&f, first), [back as u64 + 1]);
    assert_eq!(counted(&f, back), Some(ids(&target)));

    let again = [stays, off[0], back];
    let e = moved(&f, first, &again).await.unwrap_err();
    assert_eq!(e.code(), Some("MOVE_IN_PROGRESS"), "{e}");
    for i in target {
        f.node(i).stop_move_at(None, false);
    }
    f.until("it is taken out", || learners(&f, first).is_empty())
        .await;
    let _moved = moved_in_the_end(&f, &again).await;
    let (id, ..) = f.put(150_000, 66).await;
    for _ in 0..30 {
        assert_eq!(counted(&f, back), Some(ids(&again)));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(holds_all(&f, back, &id));
}

/// A move whose caller gives up half way, the app on four nodes, runs to its end: another one is
/// refused until then, and the app is on the three nodes asked for with nothing sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_ends_though_its_caller_left() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (leader, target) = (on[0], [on[0], on[1], off[0]]);
    f.node(leader).stop_move_at(Some("joining"), false);
    tokio::select! {
        done = moved(&f, leader, &target) => panic!("it answered while held: {done:?}"),
        () = until_held(&f, leader, "joining") => {}
    }
    assert_eq!(placed(&f, leader).len(), 4);
    let e = moved(&f, leader, &on).await.unwrap_err();
    assert_eq!(e.code(), Some("MOVE_IN_PROGRESS"), "{e}");
    f.node(leader).stop_move_at(None, false);
    f.until("the move ends", || {
        placed(&f, leader) == ids(&target) && voters(&f, leader) == ids(&target)
    })
    .await;
    assert!(!moving(&f, leader).await, "it is shown as under way");
    let (id, ..) = f.put(150_000, 68).await;
    assert!(holds_all(&f, off[0], &id));
}

/// A move that fails while it holds the app's writes lets them go on, those that waited too, with
/// the voters as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_go_on_after_a_move_that_failed_while_it_held_them() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (leader, target) = away(&f);
    let before = voters(&f, leader);
    f.node(leader).stop_move_at(Some("voting"), false);
    let waited = async {
        until_held(&f, leader, "voting").await;
        let put = f.put(150_000, 52);
        let fails = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            f.node(leader).stop_move_at(Some("voting"), true);
        };
        tokio::join!(put, fails).0
    };
    let (moved, (waited, ..)) = tokio::join!(moved(&f, leader, &target), waited);
    assert_eq!(moved.unwrap_err().code(), Some("UNAVAILABLE"));
    assert_eq!(voters(&f, leader), before);
    let (later, ..) = f.put(150_000, 53).await;
    for id in [waited, later] {
        assert!(holds_all(&f, leader, &id));
    }
}

/// A move holds the app's writes for so long and no longer: it ends with the voters as they were,
/// and a write made meanwhile succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_holds_writes_no_longer_than_its_limit() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (leader, target) = away(&f);
    let before = voters(&f, leader);
    let limit = Duration::from_secs(6);
    f.node(leader).set_move_hold_limit(limit);
    f.node(leader).stop_move_at(Some("holding"), false);
    let waited = async {
        until_held(&f, leader, "holding").await;
        let from = tokio::time::Instant::now();
        let (id, ..) = f.put(150_000, 54).await;
        (id, from.elapsed())
    };
    let both = async { tokio::join!(moved(&f, leader, &target), waited) };
    let (moved, (id, took)) = tokio::time::timeout(Duration::from_secs(15), both)
        .await
        .expect("the move holds the app's writes for good");
    assert_eq!(moved.unwrap_err().code(), Some("UNAVAILABLE"));
    assert!(took >= limit / 2, "the write was not held: {took:?}");
    assert_eq!(voters(&f, leader), before);
    assert!(holds_all(&f, leader, &id));
}

/// A move whose last write was applied but not answered is done, not refused as replaced.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_whose_end_was_logged_already_is_done() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (leader, target) = away(&f);
    f.node(leader).stop_move_at(Some("voted"), false);
    let proof = move_proof(&f, &target);
    let req = Request::new(Method::POST, format!("ops/apps/{}/replicas", f.app)).json(json!({
        "replicas": ids(&target),
        "operatorProof": { "nonce": proof.statement.nonce, "signature": proof.signature },
    }));
    let ops = f.c.client(leader);
    ops.use_api_key("ops-secret").await;
    let first = async {
        until_held(&f, leader, "voted").await;
        write_step(&f, leader, &target, MoveStep::Finish, &proof).await;
        f.node(leader).stop_move_at(None, false);
    };
    let (moved, ()) = tokio::join!(ops.transport().json(req), first);
    let _done = moved.unwrap();
    f.until("it reads where the app is", || {
        placed(&f, target[0]) == ids(&target)
    })
    .await;
}

/// A move that began below the cluster version that names moves, which was logged before it ended,
/// is refused at its end, keeps every node, and ends when it is sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_the_cluster_version_rose_during_ends_when_sent_again() {
    let f = start_with(
        Cluster::start_with(4, |cfg| {
            more_fuel(cfg);
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0"));
        })
        .await,
    )
    .await;
    let (on, off) = nodes_of(&f);
    let target = [on[0], on[1], off[0]];
    let (id, ..) = f.put(150_000, 55).await;
    f.node(on[0]).stop_move_at(Some("voted"), false);
    let raise = async {
        until_held(&f, on[0], "voted").await;
        for url in &f.c.urls {
            calimero_node::testing::advertise_cluster_version(url, None);
        }
        f.until("the cluster version names moves", || {
            f.node(on[0])
                .sys(|s| s.cluster_brings(Feature::ReplicaMoveSteps))
        })
        .await;
        f.node(on[0]).stop_move_at(None, false);
    };
    let (cut, ()) = tokio::join!(moved(&f, on[0], &target), raise);
    let e = cut.unwrap_err();
    assert_eq!(e.code(), Some("REJECTED"), "{e}");
    let every: Vec<usize> = on.iter().chain(&off).copied().collect();
    assert_eq!(placed(&f, on[0]), ids(&every));
    let _moved = moved_in_the_end(&f, &target).await;
    f.until("it reads where the app is", || {
        placed(&f, on[0]) == ids(&target)
    })
    .await;
    assert_eq!(voters(&f, on[0]), ids(&target));
    assert!(target.iter().all(|i| holds_all(&f, *i, &id)));
}

/// Another app of the same bundle.
async fn second_app(f: &Fixture) -> String {
    let bundle = (f.node(0)).sys(|s| s.apps.records[&f.app].bundle.clone());
    let body = json!({ "name": "second", "bundle": bundle });
    let created = f.clients[0].apps().create(typed(body)).await;
    created.unwrap().app_id
}

/// The first node of `on` that leads neither the system group nor the app's organization.
fn leads_neither(f: &Fixture, on: &[usize]) -> usize {
    let org = f.node(0).sys(|s| s.apps.records[&f.app].org.clone());
    (on.iter().copied())
        .find(|i| !f.node(*i).leads_org(&org) && !f.node(*i).system.status().is_leader)
        .unwrap()
}

/// Hands the lead of the app's group to node `to`, a voter of it.
async fn led_by(f: &Fixture, to: usize) {
    let asked = std::time::Instant::now();
    loop {
        assert!(asked.elapsed() < Duration::from_secs(10), "it never led");
        if let Some(leader) = f.c.app_leader(&f.app) {
            let g = f.node(leader).hosted(&f.app).unwrap();
            if leader != to {
                let _asked = g.hand_lead_to(to as u64 + 1).await;
            // Confirmed: it changes no members before the first entry of its term commits.
            } else if g.read_strong(|_, _| ()).await.is_ok() {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Adds node `joins` to the app's group as a learner, on its leader.
async fn add_learner(f: &Fixture, joins: usize) {
    let g = f.node(f.leader()).hosted(&f.app).unwrap();
    let soon = tokio::time::Instant::now() + Duration::from_secs(10);
    let _index = g
        .add_learner_unwaited(joins as u64 + 1, f.c.urls[joins].clone(), soon)
        .await
        .unwrap();
}

/// A node that takes the dropped out of one app's group, and gets no further, goes on with the
/// next app meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_whose_dropped_nodes_stay_holds_up_no_other() {
    let mut f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let leader = leads_neither(&f, &on);
    let apps = [f.app.clone(), second_app(&f).await];
    f.app.clone_from(&apps[1]);
    let _moved = moved_in_the_end(&f, &on).await;
    f.node(leader).stop_move_at(Some("taking out"), false);
    for app in &apps {
        f.app.clone_from(app);
        led_by(&f, leader).await;
        add_learner(&f, off[0]).await;
    }
    let node = Arc::clone(&f.c.nodes[leader].as_ref().unwrap().node);
    f.until("both apps' groups are under way", || {
        apps.iter().all(|app| node.begin_move(app).is_none())
    })
    .await;
    node.stop_move_at(None, false);
    for app in &apps {
        f.app.clone_from(app);
        f.until("the dropped are out", || learners(&f, leader).is_empty())
            .await;
    }
}

/// A leader without a majority that has a dropped node left to take out keeps no restore of the
/// app out: it claims the app only once it is confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_without_a_majority_is_restored_though_a_dropped_node_is_left() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (_, off) = nodes_of(&f);
    let leader = f.leader();
    let node = Arc::clone(&f.c.nodes[leader].as_ref().unwrap().node);
    let _written = node.backup().await.unwrap();
    let group = node.hosted(&f.app).unwrap().id();
    node.stop_move_at(Some("taking out"), false);
    add_learner(&f, off[0]).await;
    until_held(&f, leader, "taking out").await;
    for url in &f.c.urls {
        calimero_node::testing::silence_raft(url, group, true);
    }
    // Past the leader's lease, which lets it write without a majority.
    tokio::time::sleep(Duration::from_millis(
        node.config.raft.election_max_ms * 3 / 2,
    ))
    .await;
    node.stop_move_at(None, false);
    f.until("the clean-up under way gives up", || {
        node.begin_move(&f.app).is_some()
    })
    .await;
    for _ in 0..300 {
        assert!(node.begin_move(&f.app).is_some(), "the app is claimed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(learners(&f, leader), [off[0] as u64 + 1]);
    let ops = f.c.client(leader);
    ops.use_api_key("ops-secret").await;
    let _restored: Value = ops
        .transport()
        .approved(
            Request::new(Method::POST, format!("ops/apps/{}/restore", f.app))
                .json(json!({ "useBackupSecrets": true })),
            None,
            Some(&common::operator_sign),
        )
        .await
        .unwrap();
    assert_ne!(node.hosted(&f.app).unwrap().id(), group);
}

/// A leader that has yet to apply that a move names a new node leaves that node in the group: it
/// reads the record again before it takes a learner out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leader_behind_on_the_record_takes_no_joining_node_out() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let tenant = f
        .node(0)
        .sys(|s| s.tenant_groups[&s.apps.records[&f.app].org]);
    let behind = leads_neither(&f, &on);
    let other = on.iter().copied().find(|i| *i != behind).unwrap();
    led_by(&f, behind).await;
    let dir = f.node(behind).config.data_dir.clone();
    let groups = [calimero_node::node::SYSTEM_GROUP, tenant];
    for group in groups {
        calimero_log::testing::hold_apply(&dir, group);
    }
    let joins = off[0];
    let union: Vec<usize> = on.iter().copied().chain([joins]).collect();
    let proof = move_proof(&f, &[behind, other, joins]);
    write_step(&f, other, &union, begins(&f, other), &proof).await;
    add_learner(&f, joins).await;
    let stays = async |passes: u32| {
        for _ in 0..passes * 10 {
            assert_eq!(learners(&f, behind), [joins as u64 + 1]);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    stays(5).await;
    assert_eq!(placed(&f, behind), ids(&on));
    for group in groups {
        calimero_log::testing::release_apply(&dir, group);
    }
    f.until("it applied the move's begin", || {
        placed(&f, behind) == ids(&union)
    })
    .await;
    stays(3).await;
}

/// Two apps leave a node, which is held in the pass that drops them with one of them gone and
/// the other, `f.app` from here on, still to go. Answers that node and the others.
async fn held_between_two_removals(f: &mut Fixture) -> (usize, Vec<usize>) {
    let (on, off) = nodes_of(f);
    let first = f.app.clone();
    let second = second_app(f).await;
    f.app.clone_from(&second);
    let _moved = moved_in_the_end(f, &on).await;
    // The tests make it lag in both of those groups.
    let leaves = leads_neither(f, &on);
    let dir = f.node(leaves).config.data_dir.clone();
    calimero_node::testing::keep_app_groups(&dir, true);
    let others: Vec<usize> = (0..4).filter(|i| *i != leaves).collect();
    assert_eq!(off.len(), 1);
    for app in [&first, &second] {
        f.app.clone_from(app);
        let _moved = moved_in_the_end(f, &others).await;
        f.until("its own record names the other nodes", || {
            placed(f, leaves) == ids(&others)
        })
        .await;
    }
    f.node(leaves).stop_move_at(Some("removing"), false);
    calimero_node::testing::keep_app_groups(&dir, false);
    until_held(f, leaves, "removing").await;
    if f.node(leaves).hosted_even_empty(&second).is_none() {
        f.app = first;
    }
    assert!(f.node(leaves).hosted_even_empty(&f.app).is_some());
    (leaves, others)
}

async fn stays_on(f: &Fixture, node: usize, id: &str) {
    for _ in 0..30 {
        assert!(f.mark(node, id).is_some(), "node {node} dropped the app");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// An app that comes back to a node while that node drops another one stays there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_that_comes_back_while_others_are_dropped_is_kept() {
    let mut f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (back, others) = held_between_two_removals(&mut f).await;
    let leader = f.c.app_leader(&f.app).unwrap();
    let other = others.iter().copied().find(|i| *i != leader).unwrap();
    let target = [leader, other, back];
    let _moved = moved_in_the_end(&f, &target).await;
    let (id, ..) = f.put(150_000, 60).await;
    f.until("the node that came back follows", || {
        placed(&f, back) == ids(&target) && f.mark(back, &id).is_some()
    })
    .await;
    f.node(back).stop_move_at(None, false);
    stays_on(&f, back, &id).await;
}

/// A node that joins an app's group again while it drops another app keeps its copy, though the
/// record does not name it: it asks the group once more right before it deletes one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_added_again_while_others_are_dropped_keeps_its_copy() {
    let mut f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (back, others) = held_between_two_removals(&mut f).await;
    let (id, ..) = f.put(150_000, 65).await;
    let soon = tokio::time::Instant::now() + Duration::from_secs(10);
    // The copy it kept may be at a later term, which ends the leader's: the next one adds it again.
    crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the node joins the group again",
        || async {
            let leads = f.c.app_leader(&f.app).ok_or("no leader".to_owned())?;
            let g = f.node(leads).hosted(&f.app).unwrap();
            (g.add_learner(back as u64 + 1, f.c.urls[back].clone(), soon)
                .await)
                .map_err(|e| format!("node {leads}: {e:?}"))
        },
    )
    .await;
    f.until("the node that joined again follows", || {
        f.mark(back, &id).is_some()
    })
    .await;
    assert_eq!(placed(&f, back), ids(&others));
    f.node(back).stop_move_at(None, false);
    stays_on(&f, back, &id).await;
}

/// The same where the node has yet to apply that the app came back: it reads the
/// record again once it caught up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_that_names_the_node_again_once_it_caught_up_keeps_the_app() {
    let mut f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (back, others) = held_between_two_removals(&mut f).await;
    let tenant = f
        .node(0)
        .sys(|s| s.tenant_groups[&s.apps.records[&f.app].org]);
    let dir = f.node(back).config.data_dir.clone();
    let behind = [SYSTEM_GROUP, tenant];
    let (id, ..) = f.put(150_000, 61).await;
    for group in behind {
        calimero_log::testing::hold_apply(&dir, group);
    }
    // Its leader stays: a node leadership was handed to keeps the group whatever the record says.
    let leader = f.c.app_leader(&f.app).unwrap();
    let other = others.iter().copied().find(|i| *i != leader).unwrap();
    let _moved = moved_in_the_end(&f, &[leader, other, back]).await;
    f.until("the node that came back follows", || {
        f.mark(back, &id).is_some()
    })
    .await;
    assert_eq!(placed(&f, back), ids(&others));
    f.node(back).stop_move_at(None, false);
    // It judges the app meanwhile, on the record it has, and waits up to 2 s for a fresh one.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    for group in behind {
        calimero_log::testing::release_apply(&dir, group);
    }
    stays_on(&f, back, &id).await;
}

/// A voter change that commits after its move answered `503`: a file sent meanwhile is written
/// after it, and where a node of the target lacks it, the move sent again brings it there.
async fn a_file_sent_during_a_late_change_is_handed_over(raise: bool) {
    let nodes = if raise {
        Cluster::start_with(3, alone).await
    } else {
        Cluster::start_with(4, more_fuel).await
    };
    let f = start_with(nodes).await;
    // `cut` are most of the target's nodes, so the change does not commit without them.
    let (runs, cut, target) = if raise {
        let (first, others) = on_one(&f);
        (first, others.clone(), vec![first, others[0], others[1]])
    } else {
        let (leader, target) = away(&f);
        (leader, vec![target[0], target[2]], target)
    };
    let group = f.node(runs).hosted(&f.app).unwrap().id();
    let dir = |i: &usize| f.node(*i).config.data_dir.clone();
    f.node(runs).set_request_wait(Duration::from_secs(1));
    f.node(runs).stop_move_at(Some("voting"), false);
    let cuts = async {
        until_held(&f, runs, "voting").await;
        for i in &cut {
            calimero_log::testing::cut_off(&dir(i), group);
        }
        f.node(runs).stop_move_at(None, false);
    };
    let (moved, ()) = tokio::join!(moved(&f, runs, &target), cuts);
    assert_eq!(moved.unwrap_err().code(), Some("UNAVAILABLE"));
    f.node(runs)
        .set_request_wait(calimero_node::node::APP_WRITE_TIMEOUT);
    let late = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        for i in &cut {
            calimero_log::testing::reconnect(&dir(i), group);
        }
    };
    let ((id, _, written), ()) = tokio::join!(f.put(150_000, 62), late);
    f.until("the change commits after all", || {
        f.c.app_leader(&f.app)
            .is_some_and(|l| voters(&f, l) == ids(&target))
    })
    .await;
    let leader = f.c.app_leader(&f.app).unwrap();
    let voted = f.node(leader).hosted(&f.app).unwrap().metrics();
    let voted = voted.membership_config.log_id().unwrap().index;
    assert!(written > voted, "written at {written}, voters of {voted}");
    assert!(moving(&f, runs).await);
    if !raise {
        // The app's record still names the node that left.
        writes_and_reads_through_every_node(&f, runs).await;
    }
    for h in f.segments_of(&id) {
        f.node(cut[0]).engine.delete_segment(&h).unwrap();
    }
    let _moved = moved_in_the_end(&f, &target).await;
    for i in &target {
        assert!(holds_all(&f, *i, &id), "node {i}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_sent_during_a_late_raise_is_handed_over() {
    a_file_sent_during_a_late_change_is_handed_over(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_sent_during_a_late_move_away_is_handed_over() {
    a_file_sent_during_a_late_change_is_handed_over(false).await;
}

/// The check that the move is still the app's ends with the hold too, with the voters unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_check_that_hangs_ends_with_the_hold() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (leader, target) = away(&f);
    let before = voters(&f, leader);
    let (org, tenant) = f.node(leader).sys(|s| {
        let org = s.apps.records[&f.app].org.clone();
        let tenant = s.tenant_groups[&org];
        (org, tenant)
    });
    let dir = f.node(leader).config.data_dir.clone();
    f.node(leader)
        .set_move_hold_limit(Duration::from_millis(1500));
    f.node(leader).stop_move_at(Some("voting"), false);
    let lags = async {
        until_held(&f, leader, "voting").await;
        calimero_log::testing::hold_apply(&dir, tenant);
        // An entry of the organization's group this node does not get to apply.
        let leads = (0..4).find(|i| f.node(*i).leads_org(&org)).unwrap();
        let proof = move_proof(&f, &[leader, target[0], target[2]]);
        let write = write_step(&f, leads, &[0, 1, 2, 3], begins(&f, leads), &proof);
        let _waits = tokio::time::timeout(Duration::from_millis(500), write).await;
        f.node(leader).stop_move_at(None, false);
    };
    let (moved, ()) = tokio::join!(moved(&f, leader, &target), lags);
    calimero_log::testing::release_apply(&dir, tenant);
    let e = moved.unwrap_err();
    assert!(e.to_string().contains("held as long as they may be"), "{e}");
    assert_eq!(voters(&f, leader), before);
    let (id, ..) = f.put(150_000, 63).await;
    assert!(holds_all(&f, leader, &id));
}

/// A leader that leaves takes longer to step down than writes may still be held here: its voters
/// are changed, so the move ends all the same. A write answered while it still leads is on the
/// new replicas.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_ends_though_the_step_down_outlasts_the_hold() {
    let f = start_with(Cluster::start_with(4, leads_on).await).await;
    let (leader, target) = away(&f);
    f.node(leader).set_move_hold_limit(Duration::from_secs(5));
    let g = f.node(leader).hosted(&f.app).unwrap();
    // The node drops the group once the move ends.
    let dir = f.node(leader).config.data_dir.clone();
    calimero_node::testing::keep_app_groups(&dir, true);
    let _moved = moved(&f, leader, &target).await.unwrap();
    assert!(g.status().is_leader, "it stepped down within the hold");
    let (id, ..) = f.put(150_000, 64).await;
    hand_on(&f, leader, target[0]).await;
    calimero_node::testing::keep_app_groups(&dir, false);
    f.until("a new replica leads", || {
        f.c.app_leader(&f.app).is_some_and(|l| target.contains(&l))
    })
    .await;
    let leads = f.c.app_leader(&f.app).unwrap();
    f.until("its record names the new replicas", || {
        placed(&f, leads) == ids(&target)
    })
    .await;
    assert!(f.mark(leads, &id).is_some(), "the write it answered");
    let on = target.iter().filter(|i| holds_all(&f, **i, &id)).count();
    assert!(on >= 2, "{on} of the new replicas hold it");
    writes_and_reads_through_every_node(&f, leader).await;
}

/// A removed leader that leads on keeps its copy until a new replica leads and names it no more,
/// and that one holds every write the app answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_leader_that_leads_on_drops_its_copy_once_a_new_replica_leads() {
    let configure = |cfg: &mut calimero_node::Config| {
        more_fuel(cfg);
        // An idle group goes quiet after ten heartbeats, which holds off elections.
        cfg.raft.heartbeat_ms = 300;
        cfg.raft.election_min_ms = 1_500;
        cfg.raft.election_max_ms = 3_000;
        calimero_log::testing::lead_after_removal(&cfg.data_dir);
    };
    let f = start_with(Cluster::start_with(4, configure).await).await;
    let (leader, target) = away(&f);
    // The record names the new replicas before that: they hear the old leader no more.
    f.node(leader)
        .set_move_lead_on_wait(Duration::from_millis(100));
    let (before, ..) = f.put(150_000, 65).await;
    f.node(leader).stop_move_at(Some("voted"), false);
    let led = async {
        until_held(&f, leader, "voted").await;
        let status = f.node(leader).hosted(&f.app).unwrap().status();
        f.node(leader).stop_move_at(None, false);
        assert!(status.is_leader, "it handed leadership on");
        let dropped = || f.node(leader).hosted_even_empty(&f.app).is_none();
        crate::harness::poll::until(Duration::from_secs(15), "it drops its copy", dropped).await;
        f.c.app_leader(&f.app).expect("a new replica leads")
    };
    let (moved, leads) = tokio::join!(moved(&f, leader, &target), led);
    let _moved = moved.unwrap();
    let (after, ..) = f.put(150_000, 66).await;
    for id in [&before, &after] {
        assert!(f.mark(leads, id).is_some(), "a write it answered");
        let on = target.iter().filter(|i| holds_all(&f, **i, id)).count();
        assert!(on >= 2, "{on} of the new replicas hold it");
    }
    writes_and_reads_through_every_node(&f, leader).await;
}

/// A move a restore onto the same nodes took the place of is refused, not answered as done with
/// the group the restore left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_a_restore_replaced_is_refused_on_the_same_nodes_too() {
    a_move_a_restore_replaced_is_refused("voted", None).await;
}

/// Below the cluster version that names moves, by the app's group alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_without_steps_a_restore_replaced_is_refused_before_its_voter_change() {
    a_move_a_restore_replaced_is_refused("voting", Some("1.0.0")).await;
}

async fn a_move_a_restore_replaced_is_refused(step: &'static str, version: Option<&str>) {
    let f = start_with(
        Cluster::start_with(4, |cfg| {
            more_fuel(cfg);
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, version);
        })
        .await,
    )
    .await;
    let (on, off) = nodes_of(&f);
    let target = [on[0], on[1], off[0]];
    f.node(on[0]).stop_move_at(Some(step), false);
    let restore = async {
        until_held(&f, on[0], step).await;
        let source = calimero_node::types::RestoreSource {
            name: "none.snap".into(),
            sha256: "00".repeat(32),
            index: 1,
        };
        let (bundle, compute_bundle, args, cluster) = f.node(on[0]).sys(|s| {
            let a = &s.apps.records[&f.app];
            let (bundle, compute) = (a.bundle.clone(), a.compute_bundle.clone());
            let onto: Vec<u64> = ids(&target).into_iter().collect();
            let code = (bundle.as_str(), compute.as_deref());
            let args = s.restore_args(&f.app, &source, code, (a.group, &onto), false);
            let cluster = s.fleet.operator_key.as_ref().unwrap().cluster.clone();
            (bundle, compute, args, cluster)
        });
        let statement = common::operator_statement(&f.app, "__restore_app", &args);
        let signature = hex::encode(common::operator_sign(&statement.operator_message(&cluster)));
        let cmd = SystemCmd::RestoreApp {
            left: None,
            app_id: f.app.clone(),
            replicas: ids(&target).into_iter().collect(),
            bundle,
            compute_bundle,
            source,
            use_backup_secrets: false,
            proof: json!(OperatorProof {
                statement,
                signature,
                at: 0,
            }),
        };
        let _written = f.node(on[0]).sys_write(&cmd).await.unwrap();
        f.node(on[0]).stop_move_at(None, false);
    };
    let (moved, ()) = tokio::join!(moved(&f, on[0], &target), restore);
    assert_eq!(moved.unwrap_err().code(), Some("REJECTED"));
}

/// Sends the move to node `on`, and on to the leader it names, until it ends.
async fn moved_from(f: &Fixture, on: usize, target: &[usize]) -> Value {
    crate::harness::poll::eventually(
        Duration::from_secs(20),
        "the move sent to any node ends",
        || async {
            let (mut at, mut asked) = (on, Vec::new());
            while asked.len() < 3 {
                let e = match moved(f, at, target).await {
                    Ok(done) => return Ok(done),
                    Err(e) => e,
                };
                let url = (e.details()).and_then(|d| d["leaderUrl"].as_str().map(str::to_owned));
                asked.push(format!("node {at}: {e}"));
                match url.and_then(|url| f.c.urls.iter().position(|u| *u == url)) {
                    Some(leader) => at = leader,
                    None => break,
                }
            }
            Err(asked.join(", "))
        },
    )
    .await
}

/// How far a replica move gets while the app's move to another organization is on its way with the
/// record from before it.
#[derive(Clone, Copy, PartialEq)]
enum Gets {
    ToItsEnd,
    ToItsVoterChange,
}

/// Moves the app onto three other nodes, and its record to another organization as it was before:
/// the nodes it is on keep it, also over a restart, no other node leads it, and the move sent again
/// to a node without the app ends with every write. The cluster is raised from 1.0.13 between the two
/// writes of the app's move: from 1.0.14 on the source refuses such a record.
async fn a_move_the_record_does_not_show_ends_when_sent_again(gets: Gets) {
    use crate::common::egress::{self, lands_before_root_knows, raise_between_the_writes};
    use calimero_node::testing::{hold_org_moves, parked_org_moves};
    let config = |cfg: &mut calimero_node::Config| {
        more_fuel(cfg);
        lands_before_root_knows(cfg);
    };
    let mut f = start_with(Cluster::start_with(6, config).await).await;
    let nodes: Vec<usize> = (0..6).collect();
    let (from, target) = nodes_of(&f);
    let (before, ..) = f.put(150_000, 70).await;
    let acme = f.clients[0].orgs().create("Acme", None, None).await;
    let acme = wire(acme.unwrap())["orgId"].as_str().unwrap().to_owned();
    f.until("Acme's group leads and holds Acme", || {
        nodes.iter().any(|i| {
            f.node(*i).leads_org(&acme)
                && f.node(*i)
                    .tenant_seed(&acme, "")
                    .is_some_and(|(held, _)| held)
        })
    })
    .await;
    let dirs: Vec<_> = (nodes.iter())
        .map(|i| f.node(*i).config.data_dir.clone())
        .collect();
    let hold = |on: bool| dirs.iter().for_each(|dir| hold_org_moves(dir, 0, on));
    hold(true);
    let leaves = async {
        let mut pk = f.passkey.lock().await;
        let apps = f.clients[0].apps();
        apps.app_move(&f.app, &acme, None, Some(&mut *pk)).await
    };
    let meanwhile = async {
        f.until("the organization move read the record", || {
            dirs.iter().any(|dir| parked_org_moves(dir, 0) == 1)
        })
        .await;
        if gets == Gets::ToItsVoterChange {
            f.node(from[0]).stop_move_at(Some("voted"), true);
        }
        let ended = moved(&f, from[0], &target).await;
        assert_eq!(ended.is_ok(), gets == Gets::ToItsEnd, "{ended:?}");
        f.until("a node it moved to leads", || {
            f.c.app_leader(&f.app).is_some_and(|l| target.contains(&l))
        })
        .await;
        if gets == Gets::ToItsEnd {
            f.until("the nodes it left drop it", || {
                from.iter()
                    .all(|i| f.node(*i).hosted_even_empty(&f.app).is_none())
            })
            .await;
        }
        // The nodes voted out know no leader, so a write through one waits for the move's end.
        let id = match gets {
            Gets::ToItsEnd => f.put(150_000, 71).await.0,
            Gets::ToItsVoterChange => before,
        };
        f.node(from[0]).stop_move_at(None, false);
        for dir in &dirs {
            hold_org_moves(dir, 1, true);
        }
        hold(false);
        raise_between_the_writes(&egress::nodes_of(&f.c), None).await;
        id
    };
    let (left, id) = tokio::join!(leaves, meanwhile);
    let _left = left.unwrap();
    f.until("the record from before is Acme's", || {
        nodes.iter().all(|i| {
            placed(&f, *i) == ids(&from) && f.node(*i).sys(|s| s.apps.records[&f.app].org == acme)
        })
    })
    .await;
    let kept = async |f: &Fixture| {
        for _ in 0..25 {
            for i in &target {
                assert!(f.mark(*i, &id).is_some(), "node {i} dropped the app");
            }
            let leads = f.c.app_leader(&f.app);
            assert!(leads.is_none_or(|l| target.contains(&l)), "{leads:?} leads");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    kept(&f).await;
    for i in &target {
        f.c.restart(*i, more_fuel).await;
    }
    f.until("the nodes it is on start it again", || {
        target.iter().all(|i| f.mark(*i, &id).is_some())
            && f.c.app_leader(&f.app).is_some_and(|l| target.contains(&l))
    })
    .await;
    kept(&f).await;

    // Sent again, as an operator would, while no majority confirms in time who leads.
    let elsewhere = crate::harness::poll::eventually(
        Duration::from_secs(10),
        "the move is refused by where the app is",
        || async {
            let e = moved(&f, from[0], &from).await.unwrap_err();
            (e.code() != Some("UNAVAILABLE"))
                .then_some(e)
                .ok_or("nobody leads")
        },
    )
    .await;
    assert_eq!(elsewhere.code(), Some("APP_ELSEWHERE"), "{elsewhere}");
    let _moved = moved_from(&f, from[0], &target).await;
    assert_eq!(placed(&f, target[0]), ids(&target));
    assert_eq!(voters(&f, target[0]), ids(&target));
    for i in &target {
        assert!(f.mark(*i, &id).is_some(), "node {i}");
        assert!(holds_all(&f, *i, &id), "node {i}");
    }
    f.until("the nodes it left drop it", || {
        from.iter()
            .all(|i| f.node(*i).hosted_even_empty(&f.app).is_none())
    })
    .await;
    let (later, ..) = f.put(150_000, 72).await;
    assert!(holds_all(&f, f.leader(), &later));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_move_stays_though_an_older_record_took_its_place() {
    a_move_the_record_does_not_show_ends_when_sent_again(Gets::ToItsEnd).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_move_stays_though_an_older_record_took_its_place() {
    a_move_the_record_does_not_show_ends_when_sent_again(Gets::ToItsVoterChange).await;
}

/// Writes a file on `leader` while the app is restored, as a timer does; answers its id.
async fn put_while_restored(f: &Fixture, leader: usize, seed: u64) -> String {
    let args = json!({ "len": "150000", "seed": seed.to_string() });
    let owner = f.node(leader).sys(|s| s.apps.records[&f.app].owner.clone());
    let caller = Caller::Account { account: owner };
    let call = json!(CallRequest::new(
        f.app.clone(),
        "putFile".to_owned(),
        args,
        caller
    ));
    let from = (leader + 1) % 3;
    let (path, body) = ("internal/call", call.to_string().into_bytes());
    let (status, put) = answer_as_node(f, from, leader, Method::POST, path, body).await;
    assert_eq!(status, 200, "{put}");
    let put: Value = serde_json::from_str(&put).unwrap();
    put["result"]["id"].as_str().expect("a file").to_owned()
}

/// What the app writes while a restore adds its replicas is on each of them once the restore
/// answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_written_while_a_restore_adds_the_replicas_is_on_each() {
    written_while_a_restore_adds_the_replicas(true).await;
}

/// While the replicas do not take what the app wrote the restore is refused and holds no writes,
/// and it is taken up again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restore_whose_replicas_refuse_a_file_is_taken_up_again() {
    written_while_a_restore_adds_the_replicas(false).await;
}

async fn written_while_a_restore_adds_the_replicas(taken: bool) {
    let configure = |cfg: &mut calimero_node::Config| {
        more_fuel(cfg);
        calimero_node::testing::restore_resume_after(&cfg.data_dir, Duration::from_secs(1));
    };
    let f = start_with(Cluster::start_with(3, configure).await).await;
    let leader = f.leader();
    let others = [(leader + 1) % 3, (leader + 2) % 3];
    let peers = |blobs: PeerBlobs| others.map(|i| f.node(i).set_peer_blobs(blobs));
    let _backup = f.node(leader).backup().await.unwrap();
    let ops = f.c.client(leader);
    ops.use_api_key("ops-secret").await;
    f.node(leader).stop_move_at(Some("handing over"), false);
    let written = async {
        until_held(&f, leader, "handing over").await;
        let _set = peers(PeerBlobs::Refuse);
        let id = put_while_restored(&f, leader, 43).await;
        if taken {
            let _set = peers(PeerBlobs::Accept);
        }
        // The replicas cannot get it by themselves in time.
        (f.node(leader)).set_peer_blobs(PeerBlobs::DelayServe(60_000));
        f.node(leader).stop_move_at(None, false);
        id
    };
    let restored = (ops.ops()).restore(&f.app, Default::default(), Some(&common::operator_sign));
    let (restored, id) = tokio::join!(restored, written);
    if taken {
        let _restored = restored.unwrap();
    } else {
        assert!(restored.unwrap_err().is_unavailable());
        let _second = put_while_restored(&f, leader, 44).await;
        let _set = peers(PeerBlobs::Accept);
        f.until("the restore ended", || {
            (f.node(leader)).sys(|s| s.apps.records[&f.app].restore.is_none())
        })
        .await;
    }
    assert_eq!(f.holders(&id), [0, 1, 2]);
}
