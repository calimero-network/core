//! Requests through a replica that takes a newer copy of an app over go on to another one, and
//! nothing on its node waits for it
//! ([Forwards are bounded](https://calimero-network.github.io/core/protocol/write-path/#forwards-are-bounded)).

use std::sync::mpsc;
use std::time::Instant;

use calimero_node::app::Status;
use calimero_node::error::ApiError;
use calimero_node::node::{CallRequest, Node, ViewRequest};
use calimero_node::types::Caller;
use futures_util::StreamExt;

use crate::harness::poll::{self, EVENTUALLY};

use super::joining::{
    account, at_once, command, create, no_pass_waits, node, operator_upgrades, set_recovery_key,
    shared_node, signed_in,
};
use super::*;

/// Longer than two rounds of a node's timers, compute runs and upload sessions.
const ROUNDS: Duration = Duration::from_secs(2);

/// An app on three nodes: its leader and a follower.
struct World {
    c: Cluster,
    clients: Vec<Client>,
    app: String,
    leader: usize,
    follower: usize,
}

impl World {
    async fn start() -> Self {
        let (c, clients, _pk) = signed_in(3).await;
        let app = create(&clients[0], json!({})).await;
        Self::of(c, clients, app).await
    }

    async fn of(c: Cluster, clients: Vec<Client>, app: String) -> Self {
        for i in 0..3 {
            poll::until(EVENTUALLY, "every replica has its copy", || {
                node(&c, i).hosted(&app).is_some()
            })
            .await;
        }
        let leader = c.app_leader(&app).unwrap();
        Self {
            follower: (leader + 1) % 3,
            c,
            clients,
            app,
            leader,
        }
    }

    fn node(&self, i: usize) -> &Node {
        node(&self.c, i)
    }

    fn group(&self, i: usize) -> Arc<calimero_log::Group<calimero_node::app::AppMachine>> {
        self.node(i).hosted_even_empty(&self.app).unwrap()
    }

    fn view(&self, strong: bool, min_index: u64, caller: &Caller) -> ViewRequest {
        let args = json!({ "key": "k" });
        ViewRequest {
            strong,
            min_index,
            ..ViewRequest::new(self.app.clone(), "get".into(), args, caller.clone())
        }
    }
}

/// A follower that fell behind and gets the leader's snapshot: from the moment the snapshot takes
/// the place of its copy, which a reader holds up here, a write, views and a command through it
/// are answered by another replica, and it refuses at once what a peer passed on to it. No other
/// node leads or votes than before, and once the install ends it answers itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_passes_requests_on_while_it_installs_a_snapshot() {
    let w = World::start().await;
    let (at, g) = (shared_node(&w.c, w.follower), w.group(w.follower));
    let caller = account(&w.clients[0]).await;
    let url = &w.c.urls[w.follower];

    calimero_node::testing::hold_raft(url, g.id(), true);
    for i in 0..3 {
        let value = format!("missed {i}");
        set(&w.clients[w.leader], &w.app, &value).await.unwrap();
    }
    let through = w.group(w.leader).applied();
    for i in (0..3).filter(|i| *i != w.follower) {
        let g = w.group(i);
        g.snapshot_through(through, EVENTUALLY).await.unwrap();
        g.purge_log_through(through, EVENTUALLY).await.unwrap();
    }
    let (end, ended) = mpsc::channel::<()>();
    let (reads, reading) = mpsc::channel();
    let held = Arc::clone(&g);
    let reader = std::thread::spawn(move || {
        held.read_local(|_, _| {
            reads.send(()).unwrap();
            let _dropped = ended.recv();
        });
    });
    reading.recv().unwrap();
    calimero_node::testing::hold_raft(url, g.id(), false);
    poll::until(EVENTUALLY, "the snapshot takes the copy's place", || {
        g.installing()
    })
    .await;
    let roles = || {
        let s = w.group(w.leader).status();
        (s.leader, s.term, s.voters, s.learners)
    };
    let before = roles();

    let args = json!({ "key": "k", "value": "during" });
    let write = CallRequest::new(w.app.clone(), "set".into(), args, caller.clone());
    let (n, req) = (Arc::clone(&at), write.clone());
    let ran = at_once("a write", async move { n.call_component(&req).await });
    let ran = ran.await.unwrap();
    assert_eq!(ran.status, Status::Ok, "{:?}", ran.error);
    for (strong, min_index) in [(true, 0), (false, ran.index), (false, 0)] {
        let (n, view) = (Arc::clone(&at), w.view(strong, min_index, &caller));
        let read = at_once("a view", async move { n.view(&view).await });
        let read = read.await.unwrap();
        // Without either, whatever the replica it reaches holds.
        if strong || min_index > 0 {
            assert_eq!(read.result, json!("during"), "strong {strong}");
        }
    }
    let command = command(&w.app);
    let (n, req) = (Arc::clone(&at), command.clone());
    let ran = at_once("a command", async move { n.call(&req).await });
    let ran = ran.await.unwrap();
    assert_eq!(ran.status, Status::Ok, "{:?}", ran.error);

    let of_app = json!({ "app": w.app });
    let body = |v: &ViewRequest| serde_json::to_value(v).unwrap();
    for (path, body) in [
        ("internal/storage", of_app.clone()),
        ("internal/last-write", of_app.clone()),
        ("internal/xcalls", of_app),
        ("internal/view", body(&w.view(true, 0, &caller))),
        ("internal/view", body(&w.view(false, 0, &caller))),
        ("internal/call", serde_json::to_value(&command).unwrap()),
        ("internal/call", serde_json::to_value(&write).unwrap()),
    ] {
        let sent = Instant::now();
        let asked = w.node(w.leader).peer_forward(url, path, &body);
        let refused = asked.await.unwrap_err().downcast::<ApiError>().unwrap();
        let why = (refused.status, refused.code.as_str());
        assert_eq!(why, (503, "UNAVAILABLE"), "{path}");
        assert!(sent.elapsed() < Duration::from_secs(2), "{path}");
    }
    assert!(g.installing(), "the install ended before the requests");
    assert_eq!(roles(), before);

    drop(end);
    reader.join().unwrap();
    poll::until(EVENTUALLY, "the replica answers from its new copy", || {
        at.hosted(&w.app).is_some() && g.applied() > through
    })
    .await;
    let read = at.view(&w.view(true, 0, &caller)).await.unwrap();
    assert_eq!(read.result, json!("during"));
}

/// A strong view that waits for its read index as the install begins does not wait for the
/// install: another replica answers it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_under_way_does_not_wait_for_an_install_that_begins() {
    let w = World::start().await;
    let (at, g) = (shared_node(&w.c, w.follower), w.group(w.follower));
    set(&w.clients[0], &w.app, "v").await.unwrap();
    let caller = account(&w.clients[0]).await;
    let (url, leads) = (&w.c.urls[w.follower], &w.c.urls[w.leader]);
    let round = Duration::from_millis(1500);
    calimero_node::testing::mislead_read_rounds(url, Some((leads, round)));
    let view = w.view(true, 0, &caller);
    let read = tokio::spawn(async move { at.view(&view).await });
    tokio::time::sleep(round / 3).await;
    let _installing = g.hold_state();
    let read = at_once("the view", read).await.unwrap();
    calimero_node::testing::mislead_read_rounds(url, None);
    assert_eq!(read.unwrap().result, json!("v"));
}

/// What a node does for all its apps goes on while one of its replicas, a follower or the leader,
/// installs a newer copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_pass_waits_for_a_replica_that_takes_a_newer_copy_over() {
    let c = Cluster::start_with(3, operator_upgrades).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = create(&alice, json!({})).await;
    set_recovery_key(&c).await;
    let w = World::of(c, vec![alice], app).await;
    for i in [w.follower, w.leader] {
        no_pass_waits(&w.c, i, &w.app).await;
    }
}

/// What a node keeps of an app's compute runs is not dropped, as that of an app it no longer
/// hosts is, while the app's replica installs a newer copy: only once that copy names no such run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn runs_a_node_accounts_for_outlast_an_install() {
    let w = World::start().await;
    let at = w.node(w.follower);
    let g = w.group(w.follower);
    {
        let _installing = g.hold_state();
        at.track_run(&w.app, "run");
        tokio::time::sleep(ROUNDS).await;
        assert_eq!(at.tracked_runs(), (1, 1));
    }
    poll::until(EVENTUALLY, "the runs are settled", || {
        at.tracked_runs() == (0, 0)
    })
    .await;
}

/// A change noticed as an install begins is not lost to a watched view: it runs once the install
/// ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_watched_view_runs_after_the_install() {
    let w = World::start().await;
    let g = w.group(w.follower);
    let (through, args) = (&w.clients[w.follower], json!({ "key": "k" }));
    let mut s = through.watch_stream(&w.app, None).await.unwrap();
    let holder = format!("{}.", w.follower + 1);
    assert!(s.id.starts_with(&holder), "{} is not here", s.id);
    let interval = u64::try_from(ROUNDS.as_millis()).unwrap();
    let watched = through.add_watch(&w.app, &s.id, "get", args, Some(interval));
    let _watch = watched.await.unwrap();
    let writer = &w.clients[w.leader];
    set(writer, &w.app, "first").await.unwrap();
    let mut next = async || {
        let frame = tokio::time::timeout(EVENTUALLY, s.frames.next()).await;
        let (_id, _kind, data) = frame.expect("no frame came").unwrap();
        data["answer"].clone()
    };
    assert_eq!(next().await, json!("first"));
    // Its interval has begun: the next run waits for its end, when the install is under way.
    set(writer, &w.app, "second").await.unwrap();
    let applied = w.group(w.leader).applied();
    assert!(g.wait_applied(applied, EVENTUALLY).await);
    {
        let _installing = g.hold_state();
        tokio::time::sleep(ROUNDS * 2).await;
    }
    assert_eq!(next().await, json!("second"));
}

/// A leader elected while it still installs leads as any other: a move is judged by it, and an
/// upload it took lives on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_that_installs_keeps_its_moves_and_uploads() {
    let w = World::start().await;
    let (at, g) = (w.node(w.leader), w.group(w.leader));
    let url = &w.c.urls[w.leader];
    let me = w.clients[0].auth().me().await.unwrap().account_id;
    let from = w.node(w.follower);
    let begin = format!("internal/upload-begin-body/{}/{me}/9", w.app);
    let begun = from.peer_forward(url, &begin, &json!({})).await.unwrap();
    let upload = begun["uploadId"].as_str().unwrap();
    let ops = w.c.client(w.leader);
    ops.use_api_key("ops-secret").await;
    let replicas = at.sys(|s| s.apps.records[&w.app].replicas.clone());
    {
        let _installing = g.hold_state();
        let app = w.app.clone();
        let same = at_once("the move", async move {
            let to = typed(json!(replicas));
            (ops.ops()
                .set_replicas(&app, to, Some(&common::operator_sign)))
            .await
        });
        let moved = wire(same.await.unwrap());
        assert_eq!(moved["unchanged"], true, "{moved}");
        tokio::time::sleep(ROUNDS).await;
    }
    let complete = format!("internal/upload/{}/{me}/{upload}/complete", w.app);
    let done = from.peer_forward(url, &complete, &json!({})).await;
    let e = done.unwrap_err().downcast::<ApiError>().unwrap();
    assert_ne!(e.status, 404, "the upload is gone: {}", e.message);
}
