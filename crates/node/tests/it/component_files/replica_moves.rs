//! Replica moves that meet something else: another move, a file being written, a voter that
//! lags, a node that stops. What the app acknowledged is on the nodes a move leaves it on.

#![allow(
    clippy::result_large_err,
    reason = "the helpers pass on calimero_client::Error as the client returns it"
)]

use std::collections::BTreeSet;
use std::future::Future;

use super::*;

/// The app's record as node `on` has it: its nodes, its replica count.
fn placed(f: &Fixture, on: usize) -> (BTreeSet<u64>, Option<u32>) {
    f.node(on).sys(|s| {
        let a = &s.apps.records[&f.app];
        (a.replicas.iter().copied().collect(), a.replica_count)
    })
}

/// The operator's move of the app onto `target`, sent to node `on`.
fn moved<'a>(
    f: &'a Fixture,
    on: usize,
    target: &[usize],
    count: Option<u64>,
) -> impl Future<Output = Result<Value, calimero_client::Error>> + 'a {
    let target: Vec<u64> = target.iter().map(|i| *i as u64 + 1).collect();
    async move {
        let ops = f.c.client(on);
        ops.use_api_key("ops-secret").await;
        ops.ops()
            .set_replicas(&f.app, target, count, Some(&common::operator_sign))
            .await
            .map(wire)
    }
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
    let (on, _) = placed(f, leader);
    let (mut on, off): (Vec<usize>, Vec<usize>) =
        (0..f.c.nodes.len()).partition(|i| on.contains(&(*i as u64 + 1)));
    on.sort_by_key(|i| *i != leader);
    (on, off)
}

/// A move still at its end when the app was moved again elsewhere changes nothing: its last
/// write would name the node it left the app on, and the one that took writes since would
/// delete the only copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_overtaken_by_another_never_ends() {
    let f = start_with(Cluster::start_with(4, more_fuel).await).await;
    let (on, off) = nodes_of(&f);
    let (first, kept, last) = (on[0], on[1], off[0]);
    f.node(first).stop_move_at(Some("voted"), false);
    let slow = moved(&f, first, &[kept], Some(1));
    let other = async {
        until_held(&f, first, "voted").await;
        f.until("the node it is lowered onto leads", || {
            f.c.app_leader(&f.app) == Some(kept)
        })
        .await;
        let _moved = moved(&f, kept, &[last], Some(1)).await.unwrap();
        f.until("the app is led where it was moved", || {
            f.c.app_leader(&f.app) == Some(last)
        })
        .await;
        let (id, ..) = f.put(150_000, 41).await;
        f.node(first).stop_move_at(None, false);
        id
    };
    let (slow, id) = tokio::join!(slow, other);
    assert!(slow.is_err(), "the move that was overtaken: {slow:?}");
    let only = BTreeSet::from([last as u64 + 1]);
    // Long enough for a node that lost its place to have dropped the group.
    for _ in 0..30 {
        for i in 0..4 {
            assert_eq!(placed(&f, i), (only.clone(), Some(1)), "node {i}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(holds_all(&f, last, &id));
    assert!(f.mark(last, &id).is_some(), "the write it acknowledged");
}
