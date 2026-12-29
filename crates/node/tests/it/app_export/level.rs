//! A whole export holds every write confirmed before it was asked for, whichever replica answers.

use std::sync::Arc;
use std::time::Duration;

use calimero_log::Group;
use calimero_node::app::AppMachine;

use super::*;
use crate::common::egress::World;
use crate::harness::poll::{self, EVENTUALLY};

/// A client of a follower of the app, the follower's group and position, and a client of its leader.
struct Follower {
    client: Client,
    group: Arc<Group<AppMachine>>,
    at: usize,
    leader: Client,
}

/// A follower that applied all its leader has.
async fn follower(w: &mut World) -> Follower {
    let leads = poll::found(EVENTUALLY, "the app's leader", || w.c.app_leader(&w.app)).await;
    let at = (0..3).find(|i| *i != leads).unwrap();
    let group = |i: usize| w.c.nodes[i].as_ref().unwrap().node.hosted(&w.app).unwrap();
    let (newest, group) = (group(leads).applied(), group(at));
    assert!(group.wait_applied(newest, EVENTUALLY).await);
    let (client, leader) = (w.c.client(at), w.c.client(leads));
    for c in [&client, &leader] {
        let _s = c.sign_in(&mut w.alice_pk).await.unwrap();
    }
    Follower {
        client,
        group,
        at,
        leader,
    }
}

/// Refused `503` before the passkey is asked for.
async fn refused_unasked(f: &Follower, app: &str) {
    let dir = tempfile::tempdir().unwrap();
    let refused = export_whole(&f.client, app, dir.path(), None).await;
    let e = refused.expect_err("exported from a replica that is behind");
    assert_eq!(code(&e), (503, "NOT_CAUGHT_UP".to_owned()), "{e}");
}

/// Exports the whole app through `f`: `file` is in it.
async fn exports(w: &mut World, f: &Follower, file: &str) {
    let dir = tempfile::tempdir().unwrap();
    let whole = export_whole(&f.client, &w.app, dir.path(), Some(&mut w.alice_pk)).await;
    let manifest = whole.unwrap();
    assert!(manifest.refs.iter().any(|r| r.id == file), "{manifest:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_export_through_a_replica_that_is_behind_waits_for_the_confirmed_writes() {
    let mut w = open(false).await;
    let f = follower(&mut w).await;
    let url = w.c.urls[f.at].clone();
    calimero_node::testing::hold_raft(&url, f.group.id(), true);
    let file = put(&f.leader, &w.app, 70_000, 9).await;
    refused_unasked(&f, &w.app).await;

    let group = f.group.id();
    let let_go = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        calimero_node::testing::hold_raft(&url, group, false);
    };
    let (_, ()) = tokio::join!(exports(&mut w, &f, &file), let_go);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_export_through_a_replica_whose_raft_core_stopped_is_refused_until_it_caught_up() {
    let mut w = open(false).await;
    let f = follower(&mut w).await;
    let node = Arc::clone(&w.c.nodes[f.at].as_ref().unwrap().node);
    // Stopped for about 7 s: it restarts after 1, 2 and 4 s, and the last start goes on.
    calimero_log::testing::fail_applies(&node.config.data_dir, f.group.id(), 3);
    let file = put(&f.leader, &w.app, 70_000, 9).await;
    poll::until(EVENTUALLY, "its core stops", || f.group.stopped().is_some()).await;
    refused_unasked(&f, &w.app).await;

    let before = f.group.applied();
    assert!(f.group.wait_applied(before + 1, EVENTUALLY).await);
    exports(&mut w, &f, &file).await;
}

/// The approval of an export refused for a replica that is behind opens it once that caught up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_export_refused_for_a_replica_that_is_behind_keeps_its_approval() {
    let mut w = open(false).await;
    let f = follower(&mut w).await;
    let url = w.c.urls[f.at].clone();
    let path = format!("apps/{}/export", w.app);
    let confirm = step_up(&f.client, &mut w.alice_pk, &path).await;
    let send = || {
        let req = Request::new(Method::POST, path.clone()).json(json!({ "confirm": confirm }));
        f.client.transport().send(req)
    };
    calimero_node::testing::hold_raft(&url, f.group.id(), true);
    let _file = put(&f.leader, &w.app, 70_000, 9).await;
    assert_eq!(send().await.unwrap().status().as_u16(), 503);
    let before = f.group.applied();
    calimero_node::testing::hold_raft(&url, f.group.id(), false);
    assert!(f.group.wait_applied(before + 1, EVENTUALLY).await);
    assert_eq!(send().await.unwrap().status().as_u16(), 200);
}

/// Where no replica can name the newest entry, an export waits for `Config::read_wait` in all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_export_whose_leader_is_slow_to_answer_is_refused_in_the_time_it_waits() {
    let mut w = open(false).await;
    let f = follower(&mut w).await;
    let read_wait = w.c.nodes[f.at].as_ref().unwrap().node.config.read_wait;
    let leads = w.c.app_leader(&w.app).unwrap();
    let leader = w.c.nodes[leads].as_ref().unwrap().node.hosted(&w.app);
    let leader = leader.unwrap();
    for url in &w.c.urls {
        calimero_node::testing::silence_raft(url, f.group.id(), true);
    }
    let lease_ends = async { while leader.read_strong(|_, _| ()).await.is_ok() {} };
    tokio::time::timeout(EVENTUALLY, lease_ends).await.unwrap();
    let slow = Some((w.c.urls[leads].as_str(), Duration::from_secs(8)));
    calimero_node::testing::mislead_read_rounds(&w.c.urls[f.at], slow);
    let asked = std::time::Instant::now();
    refused_unasked(&f, &w.app).await;
    let took = asked.elapsed();
    assert!(took < read_wait * 2, "{took:?}");
}

/// Where the replica a node remembers as the leader is slow to answer, the one that leads names its
/// newest entry, and the export goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_export_goes_on_past_a_remembered_leader_that_is_slow() {
    let mut w = open(false).await;
    let f = follower(&mut w).await;
    let file = put(&f.leader, &w.app, 70_000, 9).await;
    let leads = w.c.app_leader(&w.app).unwrap();
    let remembered = (0..3).find(|i| ![f.at, leads].contains(i)).unwrap();
    let slow = Some((w.c.urls[remembered].as_str(), Duration::from_secs(8)));
    calimero_node::testing::mislead_read_rounds(&w.c.urls[f.at], slow);
    exports(&mut w, &f, &file).await;
}
