//! Requests through a replica that is still getting its copy of an app go on to one that has it
//! ([Replica moves](https://calimero-network.github.io/core/protocol/replication/#replica-moves)).

use std::sync::mpsc;
use std::time::Instant;

use calimero_node::app::{AppMachine, Status};
use calimero_node::backup;
use calimero_node::error::ApiError;
use calimero_node::node::{CallRequest, Node, ViewRequest, FORWARD_TIMEOUT, SEGMENT_GRACE};
use calimero_node::recovery_disk;
use calimero_node::system::{Authority, BackupHolder};
use calimero_node::types::Caller;

use crate::common::egress;
use crate::common::UploadBytes;
use crate::harness::poll::{self, EVENTUALLY};

use super::*;

/// How long the nodes of a test try replicas for a request no replica can answer.
const SHORT_WAIT: Duration = Duration::from_secs(4);
/// The most time such a request may take: the last try begins just before `SHORT_WAIT` ends, and
/// a loaded runner adds some.
const BOUNDED: Duration = Duration::from_secs(SHORT_WAIT.as_secs() + FORWARD_TIMEOUT.as_secs() + 3);

/// What a new replica of a move is kept from, so that its copy stays empty.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Held {
    /// The group's Raft messages, not the heartbeats of a batch: it may learn the leader.
    Messages,
    /// Every message of the group: it knows no leader.
    Everything,
    /// Applying the log it receives: it knows the leader.
    Applies,
}

/// An app on three nodes of a cluster, moving to others whose copy stays empty.
pub(super) struct Moving {
    pub(super) c: Cluster,
    app: String,
    group: u64,
    /// Alice's client of each node.
    clients: Vec<Client>,
    /// The positions of the new nodes.
    new: Vec<usize>,
    held: Held,
    moving: tokio::task::JoinHandle<()>,
}

/// A cluster of `n` nodes, with alice signed in through each.
pub(super) async fn signed_in(n: u64) -> (Cluster, Vec<Client>, SoftAuthenticator) {
    let c = Cluster::start(n).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let mut clients = vec![alice];
    for i in 1..c.nodes.len() {
        let client = c.client(i);
        let _s = client.sign_in(&mut pk).await.unwrap();
        clients.push(client);
    }
    (c, clients, pk)
}

/// Creates a kv app with the further fields `with`.
pub(super) async fn create(alice: &Client, with: Value) -> String {
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let mut body = json!({ "name": "kv", "bundle": bundle });
    body.as_object_mut()
        .unwrap()
        .extend(with.as_object().unwrap().clone());
    let made = alice.apps().create(typed(body)).await;
    made.unwrap().app_id
}

impl Moving {
    /// An app moving to the nodes `to` names, given its replicas and its leader's id.
    async fn start(nodes: u64, to: impl Fn(&[u64], u64) -> Vec<u64>) -> Self {
        let (c, clients, _pk) = signed_in(nodes).await;
        let app = create(&clients[0], json!({})).await;
        Self::of(c, clients, app, Held::Messages, to).await
    }

    pub(super) async fn of(
        c: Cluster,
        mut clients: Vec<Client>,
        app: String,
        held: Held,
        to: impl Fn(&[u64], u64) -> Vec<u64>,
    ) -> Self {
        let record = node(&c, 0).sys(|s| s.apps.records[&app].clone());
        let leader = c.app_leader(&app).unwrap();
        let target = to(&record.replicas, leader as u64 + 1);
        let new: Vec<usize> = (target.iter())
            .filter(|n| !record.replicas.contains(n))
            .map(|n| *n as usize - 1)
            .collect();
        for i in &new {
            // A client that learnt which node holds the app asks that one, not its own.
            if let Some(client) = clients.get_mut(*i) {
                let session = client.session().await.unwrap();
                *client = c.client(*i);
                client.use_session(session).await;
            }
            match held {
                Held::Messages => {
                    calimero_node::testing::hold_raft(&c.urls[*i], record.group, true);
                }
                Held::Everything => {
                    calimero_node::testing::silence_raft(&c.urls[*i], record.group, true);
                }
                Held::Applies => {
                    calimero_log::testing::hold_apply(&c.configs[*i].data_dir, record.group);
                }
            }
        }
        let ops = c.client(leader);
        ops.use_api_key("ops-secret").await;
        let moved = app.clone();
        let moving = tokio::spawn(async move {
            let _ended = ops
                .ops()
                .set_replicas(&moved, typed(json!(target)), Some(&common::operator_sign))
                .await;
        });
        for i in &new {
            poll::until(EVENTUALLY, "a new node hosts the app", || {
                node(&c, *i).hosted_even_empty(&app).is_some()
            })
            .await;
        }
        let m = Self {
            c,
            app,
            group: record.group,
            clients,
            new,
            held,
            moving,
        };
        m.still_empty();
        m
    }

    fn node(&self, i: usize) -> &Node {
        node(&self.c, i)
    }

    /// The new nodes are replicas whose copy holds nothing.
    fn still_empty(&self) {
        for i in &self.new {
            let record = self.node(*i).sys(|s| s.apps.records[&self.app].clone());
            assert!(record.replicas.contains(&(*i as u64 + 1)));
            let g = self.node(*i).hosted_even_empty(&self.app).unwrap();
            assert!(g.read_local(|m, _| m.component_bundle().is_none()));
        }
    }
}

impl Drop for Moving {
    fn drop(&mut self) {
        self.moving.abort();
        for i in &self.new {
            match self.held {
                Held::Messages => {
                    calimero_node::testing::hold_raft(&self.c.urls[*i], self.group, false);
                }
                Held::Everything => {
                    calimero_node::testing::silence_raft(&self.c.urls[*i], self.group, false);
                }
                Held::Applies => {
                    calimero_log::testing::release_apply(&self.c.configs[*i].data_dir, self.group);
                }
            }
        }
    }
}

pub(super) fn node(c: &Cluster, i: usize) -> &Node {
    &c.nodes[i].as_ref().unwrap().node
}

pub(super) fn shared_node(c: &Cluster, i: usize) -> Arc<Node> {
    Arc::clone(&c.nodes[i].as_ref().unwrap().node)
}

/// Stops node `i` and leaves in its place a listener that takes connections and answers nothing.
async fn silenced(c: &mut Cluster, i: usize) -> std::net::TcpListener {
    let listen = node(c, i).config.listen;
    c.stop(i).await;
    std::net::TcpListener::bind(listen).unwrap()
}

/// The replicas with one that does not lead exchanged for the first node that is none.
fn one_exchanged(replicas: &[u64], leader: u64) -> Vec<u64> {
    let leaving = replicas.iter().rfind(|r| **r != leader).unwrap();
    let spare = (1..).find(|n| !replicas.contains(n)).unwrap();
    let stay = replicas.iter().filter(|r| *r != leaving);
    stay.copied().chain([spare]).collect()
}

async fn get(
    cl: &Client,
    app: &str,
    consistency: ViewsRequestConsistency,
    min_index: Option<u64>,
) -> Result<Value, Box<calimero_client::Error>> {
    let args = Some(json!({ "key": "k" }));
    let view = cl
        .apps()
        .view(app, "get", args, Some(consistency), min_index);
    Ok(view.await?.result)
}

pub(super) async fn account(client: &Client) -> Caller {
    let account = client.auth().me().await.unwrap().account_id;
    Caller::Account { account }
}

/// One of the node's own commands that asks nothing of the app: its open jobs, of which there
/// are none, change owner.
pub(super) fn command(app: &str) -> CallRequest {
    CallRequest::host(app.into(), "__jobs_transferred", json!({}), Caller::System)
}

/// A write, a view of each consistency and one of the node's own commands answer through a
/// replica with an empty copy as they do through one that holds the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_without_a_copy_passes_requests_on() {
    let m = Moving::start(4, one_exchanged).await;
    let joining = m.new[0];
    let through = &m.clients[joining];

    let args = json!({ "key": "k", "value": "during" });
    let call = through
        .apps()
        .call(&m.app, "set", Some(args), None, None, None);
    let index = wire(call.await.unwrap())["index"].as_u64().unwrap();
    for (consistency, min_index) in [
        (ViewsRequestConsistency::Strong, None),
        (ViewsRequestConsistency::Stale, Some(index)),
    ] {
        let read = get(through, &m.app, consistency, min_index).await.unwrap();
        assert_eq!(read, json!("during"), "min index {min_index:?}");
    }
    // Stale: whatever the replica it reaches holds.
    let _read = get(through, &m.app, ViewsRequestConsistency::Stale, None)
        .await
        .unwrap();
    let ran = m.node(joining).call(&command(&m.app)).await.unwrap();
    assert_eq!(ran.status, Status::Ok, "{:?}", ran.error);
    m.still_empty();
}

/// An app moving to three new nodes, none of them one of its old ones.
async fn all_exchanged(held: Held) -> Moving {
    let (c, clients, _pk) = signed_in(6).await;
    let app = create(&clients[0], json!({})).await;
    let m = Moving::of(c, clients, app, held, |old, _| {
        (1..=6).filter(|n| !old.contains(n)).collect()
    })
    .await;
    assert_eq!(m.new.len(), 3);
    m
}

/// A write and a strong read through each new node of `m` are answered.
async fn answers_through_each(m: &Moving) {
    for i in &m.new {
        let through = &m.clients[*i];
        let value = format!("through {i}");
        set(through, &m.app, &value).await.unwrap();
        let read = get(through, &m.app, ViewsRequestConsistency::Strong, None).await;
        assert_eq!(read.unwrap(), json!(value));
    }
    m.still_empty();
}

/// Every new node of a move is still empty: a request through one of them, which knows no
/// leader, is answered by a replica that stays until the move ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_request_through_one_of_several_empty_replicas_reaches_an_old_one() {
    let m = all_exchanged(Held::Everything).await;
    answers_through_each(&m).await;
    for i in &m.new {
        let status = m.node(*i).hosted_even_empty(&m.app).unwrap().status();
        assert_eq!(status.leader, None, "node {i}");
    }
}

/// The same once each of them has learnt from a heartbeat which old replica leads.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_request_through_one_of_several_empty_replicas_that_know_the_leader_is_answered() {
    let m = all_exchanged(Held::Messages).await;
    poll::until(EVENTUALLY, "every empty replica knows the leader", || {
        m.new.iter().all(|i| {
            let g = m.node(*i).hosted_even_empty(&m.app).unwrap();
            g.status().leader.is_some()
        })
    })
    .await;
    answers_through_each(&m).await;
}

/// The first replica listed is stopped: requests through a replica with an empty copy, and
/// through a node that is no replica, reach another one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_request_goes_past_a_replica_that_is_down() {
    // The app leaves the first node of the system group's three, so that one can stop.
    let mut m = Moving::start(5, one_exchanged).await;
    let record = m.node(0).sys(|s| s.apps.records[&m.app].clone());
    let first = record.replicas[0] as usize - 1;
    let outside = (0..5).find(|i| !record.replicas.contains(&(*i as u64 + 1)));
    let through = [m.new[0], outside.unwrap()];
    let caller = account(&m.clients[outside.unwrap()]).await;
    m.c.stop(first).await;
    poll::until(EVENTUALLY, "the replicas left have a leader", || {
        m.c.app_leader(&m.app).is_some()
    })
    .await;
    // Asked of the nodes themselves: a client goes to another node on its own.
    for i in through {
        let value = format!("through {i}");
        let args = json!({ "key": "k", "value": value });
        let call = CallRequest::new(m.app.clone(), "set".into(), args, caller.clone());
        let ran = m.node(i).call_component(&call).await.unwrap();
        assert_eq!(ran.status, Status::Ok, "{:?}", ran.error);
        let args = json!({ "key": "k" });
        let view = ViewRequest::new(m.app.clone(), "get".into(), args, caller.clone());
        let read = m.node(i).view(&view).await.unwrap();
        assert_eq!(read.result, json!(value));
        let ran = m.node(i).call(&command(&m.app)).await.unwrap();
        assert_eq!(ran.status, Status::Ok, "{:?}", ran.error);
        let stream = m.clients[i].action_stream(&m.app, "a.1.1.0").await;
        let e = stream.err().expect("no such action");
        assert_eq!(e.code(), Some("NOT_FOUND"), "node {i}: {e}");
    }
}

/// A new node that has the app's state, but is no voter while the move waits for another, passes
/// requests on; made a voter, it answers them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_replica_answers_only_once_it_is_a_voter() {
    let mut m = Moving::start(5, |old, leader| {
        let spare = (1..=5).filter(|n| !old.contains(n));
        spare.chain([leader]).collect()
    })
    .await;
    // The move adds its learners in id order: the first catches up, the second stays held.
    m.new.sort_unstable();
    let joining = m.new[0];
    calimero_node::testing::hold_raft(&m.c.urls[joining], m.group, false);
    set(&m.clients[0], &m.app, "before").await.unwrap();
    poll::until(EVENTUALLY, "the new node has the app's state", || {
        let g = m.node(joining).hosted_even_empty(&m.app).unwrap();
        let leader = m.c.app_leader(&m.app).unwrap();
        let held = m.node(leader).hosted_even_empty(&m.app).unwrap();
        g.applied() >= held.applied() && g.read_local(|m, _| m.component_bundle().is_some())
    })
    .await;
    assert!(m.node(joining).hosted(&m.app).is_none());
    let caller = account(&m.clients[0]).await;
    let args = json!({ "key": "k" });
    let view = ViewRequest::new(m.app.clone(), "get".into(), args, caller);
    let read = m.node(joining).view(&view).await.unwrap();
    assert_eq!(read.result, json!("before"));
    let body = serde_json::to_value(&view).unwrap();
    let leader = m.c.app_leader(&m.app).unwrap();
    let refused = (m.node(leader))
        .peer_forward(&m.c.urls[joining], "internal/view", &body)
        .await
        .unwrap_err();
    assert_eq!(refused.downcast::<ApiError>().unwrap().status, 503);
    calimero_node::testing::hold_raft(&m.c.urls[m.new[1]], m.group, false);
    poll::until(EVENTUALLY, "the new node answers as a voter", || {
        m.node(joining).hosted(&m.app).is_some()
    })
    .await;
}

/// A replica with an empty copy that knows the leader passes requests on as one that knows none,
/// and refuses at once what a peer passed on to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_empty_replica_that_knows_the_leader_passes_requests_on() {
    let (c, clients, _pk) = signed_in(4).await;
    let app = create(&clients[0], json!({})).await;
    let m = Moving::of(c, clients, app, Held::Applies, one_exchanged).await;
    let joining = m.new[0];
    poll::until(EVENTUALLY, "the empty replica knows the leader", || {
        let g = m.node(joining).hosted_even_empty(&m.app).unwrap();
        g.status().leader.is_some()
    })
    .await;
    let caller = account(&m.clients[0]).await;
    let args = json!({ "key": "k", "value": "during" });
    let call = CallRequest::new(m.app.clone(), "set".into(), args, caller.clone());
    let ran = m.node(joining).call_component(&call).await.unwrap();
    assert_eq!(ran.status, Status::Ok, "{:?}", ran.error);
    for strong in [true, false] {
        let args = json!({ "key": "k" });
        let view = ViewRequest {
            strong,
            ..ViewRequest::new(m.app.clone(), "get".into(), args, caller.clone())
        };
        let read = m.node(joining).view(&view).await.unwrap();
        assert_eq!(read.result, json!("during"), "strong {strong}");
        let body = serde_json::to_value(&view).unwrap();
        let leader = m.c.app_leader(&m.app).unwrap();
        // A wait for the copy, held back until the test ends, outlasts the request.
        let refused = (m.node(leader))
            .peer_forward(&m.c.urls[joining], "internal/view", &body)
            .await
            .unwrap_err();
        let e = refused.downcast::<ApiError>().unwrap();
        assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"));
    }
    let ran = m.node(joining).call(&command(&m.app)).await.unwrap();
    assert_eq!(ran.status, Status::Ok, "{:?}", ran.error);
    m.still_empty();
}

/// The app's stored bytes, its last write, its xcalls and an action's stream, asked of a replica with an
/// empty copy, are those of a replica that holds the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_empty_replica_reports_the_app_as_another_holds_it() {
    let (c, clients, _pk) = signed_in(4).await;
    let app = create(&clients[0], json!({})).await;
    set(&clients[0], &app, "before").await.unwrap();
    // An xcall that stays queued.
    for cfg in &c.configs {
        calimero_node::testing::pause_xcalls(&cfg.data_dir, true);
    }
    let args = json!({ "app": app, "key": "k", "value": "v" });
    let call = (clients[0].apps()).call(&app, "relayToSet", Some(args), None, None, None);
    let index = wire(call.await.unwrap())["index"].as_u64().unwrap();
    for i in 0..4 {
        if let Some(g) = node(&c, i).hosted(&app) {
            assert!(g.wait_applied(index, EVENTUALLY).await);
        }
    }
    let m = Moving::of(c, clients, app, Held::Messages, one_exchanged).await;
    let empty = m.node(m.new[0]);
    let record = empty.sys(|s| s.apps.records[&m.app].clone());
    assert!(empty.storage_stats(&record).await.unwrap().keys > 0);
    assert!(empty.last_write_ms(&record).await.is_some());
    let xcalls = empty.app_xcalls(&record).await.unwrap();
    assert_eq!(xcalls["pending"], 1, "{xcalls}");
    let stream = m.clients[m.new[0]].action_stream(&m.app, "a.1.1.0").await;
    let e = stream.err().expect("no such action");
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    m.still_empty();
}

/// A public view through a replica with an empty copy is served: the app's switch is asked of a
/// replica that has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_public_view_through_an_empty_replica_is_served() {
    let mut w = egress::open_in(Cluster::start(4).await, true).await;
    egress::set_everywhere(&mut w, true).await;
    let m = Moving::of(w.c, vec![w.alice], w.app, Held::Messages, one_exchanged).await;
    poll::until(EVENTUALLY, "the new node holds the app's record", || {
        let here = m.node(m.new[0]).tenant_app_org(&w.org, &m.app);
        here.is_some()
    })
    .await;
    let url = format!("{}apps/{}/public/publicEcho", m.c.urls[m.new[0]], m.app);
    let query = [("args", json!({ "text": "hello" }).to_string())];
    let url = reqwest::Url::parse_with_params(&url, query).unwrap();
    let got = reqwest::get(url).await.unwrap();
    assert_eq!(got.status(), 200);
    assert_eq!(got.json::<Value>().await.unwrap(), json!("hello"));
    m.still_empty();
}

/// A call with a byte body through a replica with an empty copy reaches the leader, past a
/// replica that is down.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_body_sent_through_an_empty_replica_is_stored() {
    let (c, clients, _pk) = signed_in(5).await;
    let files = common::component("fixture-files");
    let bundle = clients[0].packages().bundle_put(files).await.unwrap().hash;
    let app = create(&clients[0], json!({ "bundle": bundle })).await;
    let mut m = Moving::of(c, clients, app, Held::Messages, one_exchanged).await;
    let through = &m.clients[m.new[0]];
    let sent = Instant::now();
    let _up = through
        .upload_bytes(&m.app, vec![7; 100_000])
        .await
        .unwrap();
    // A client goes on to another node on its own once this one gave up.
    assert!(sent.elapsed() < FORWARD_TIMEOUT, "{:?}", sent.elapsed());

    let record = m.node(0).sys(|s| s.apps.records[&m.app].clone());
    m.c.stop(record.replicas[0] as usize - 1).await;
    poll::until(EVENTUALLY, "the replicas left have a leader", || {
        m.c.app_leader(&m.app).is_some()
    })
    .await;
    let through = &m.clients[m.new[0]];
    let sent = Instant::now();
    let _up = through
        .upload_bytes(&m.app, vec![8; 100_000])
        .await
        .unwrap();
    assert!(sent.elapsed() < FORWARD_TIMEOUT * 2, "{:?}", sent.elapsed());
    m.still_empty();
}

/// A body sent to an app's only replica just after its node started again, before the app's group
/// is open there, is stored once it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_body_waits_for_the_only_replica_to_open_the_app() {
    let mut c = Cluster::start_with(3, |cfg| cfg.replicas = 1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = create(&alice, json!({})).await;
    let account = alice.auth().me().await.unwrap().account_id;
    let record = node(&c, 0).sys(|s| s.apps.records[&app].clone());
    let only = record.replicas[0] as usize - 1;
    c.restart(only, |_| {}).await;
    let asked = node(&c, only);
    let stored = asked.store_body(&record, vec![7; 100_000].into(), &account, None);
    let (mark, _hold) = stored.await.unwrap();
    assert_eq!(mark.size, 100_000);
}

/// What a peer on an earlier release answers from its empty copy, that the app's engine is gone,
/// is not taken as the app's answer: with no other replica up, the request is one to retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_earlier_releases_answer_from_an_empty_copy_is_not_final() {
    let mut m = Moving::start(5, one_exchanged).await;
    let record = m.node(0).sys(|s| s.apps.records[&m.app].clone());
    let outside = (0..5).find(|i| !record.replicas.contains(&(*i as u64 + 1)));
    let outside = outside.unwrap();
    let caller = account(&m.clients[outside]).await;
    let args = json!({ "key": "k" });
    let view = ViewRequest::new(m.app.clone(), "get".into(), args, caller);
    let _read = m.node(outside).view(&view).await.unwrap();
    calimero_node::testing::earlier_empty_copies(&m.c.configs[m.new[0]].data_dir, true);
    for id in record.replicas.iter().map(|r| *r as usize - 1) {
        if id != m.new[0] {
            m.c.stop(id).await;
        }
    }
    let empty = &m.c.urls[m.new[0]];
    let asked = m.node(outside);
    let body = serde_json::to_value(&view).unwrap();
    let e = asked.peer_forward(empty, "internal/view", &body).await;
    let e = e.unwrap_err().downcast::<ApiError>().unwrap();
    assert_eq!(e.code, "UNSUPPORTED_ENGINE", "the peer answers as it did");

    let command = command(&m.app);
    let (read, ran) = tokio::join!(asked.view(&view), asked.call(&command));
    for e in [read.unwrap_err(), ran.unwrap_err()] {
        assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"));
    }
}

/// A replica commits a write and does not answer in time, and the next one is asked: the write
/// runs once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_that_committed_before_the_next_replica_is_asked_runs_once() {
    let m = Moving::start(4, one_exchanged).await;
    let leader = m.c.app_leader(&m.app).unwrap();
    let dir = m.c.configs[leader].data_dir.clone();
    let caller = account(&m.clients[0]).await;
    calimero_log::testing::hold_apply(&dir, m.group);
    let args = json!({ "key": "k", "spins": 0 });
    let call = CallRequest::new(m.app.clone(), "slowBump".into(), args, caller);
    let sent = Instant::now();
    let release = async {
        poll::until(EVENTUALLY, "the write waits to be applied", || {
            calimero_log::testing::apply_waiting(&dir, m.group)
        })
        .await;
        // Past the time a replica has to answer.
        tokio::time::sleep(FORWARD_TIMEOUT + Duration::from_secs(1)).await;
        calimero_log::testing::release_apply(&dir, m.group);
    };
    let asked = m.node(m.new[0]);
    let (ran, ()) = tokio::join!(asked.call_component(&call), release);
    let ran = ran.unwrap();
    assert!(sent.elapsed() > FORWARD_TIMEOUT);
    assert_eq!((ran.status, ran.result), (Status::Ok, json!(1)));
    let read = get(&m.clients[0], &m.app, ViewsRequestConsistency::Strong, None).await;
    assert_eq!(read.unwrap(), json!("1"));
}

/// A view or a command a peer passed on, or a peer's read of what the app holds, is not passed on
/// again by a replica with an empty copy: it is refused at once, as one to retry elsewhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_empty_replica_refuses_what_a_peer_passed_on() {
    let m = Moving::start(6, |old, _| {
        (1..=6).filter(|n| !old.contains(n)).collect::<Vec<u64>>()
    })
    .await;
    let caller = account(&m.clients[0]).await;
    let view = |strong| {
        let args = json!({ "key": "k" });
        let view = ViewRequest {
            strong,
            ..ViewRequest::new(m.app.clone(), "get".into(), args, caller.clone())
        };
        serde_json::to_value(view).unwrap()
    };
    let (from, to) = (m.node(m.new[0]), &m.c.urls[m.new[1]]);
    let of_app = json!({ "app": m.app });
    // It waits neither for its copy's install nor for the app's component: each outlasts a request.
    let g = m.node(m.new[1]).hosted_even_empty(&m.app).unwrap();
    let _installing = g.hold_state();
    calimero_node::testing::slow_prepares(to, FORWARD_TIMEOUT * 6);
    let args = json!({ "key": "k", "value": "v" });
    let call = CallRequest::new(m.app.clone(), "set".into(), args, caller.clone());
    for (path, body) in [
        ("internal/storage", of_app.clone()),
        ("internal/last-write", of_app.clone()),
        ("internal/xcalls", of_app),
        ("internal/view", view(true)),
        ("internal/view", view(false)),
        (
            "internal/call",
            serde_json::to_value(command(&m.app)).unwrap(),
        ),
        ("internal/call", serde_json::to_value(call).unwrap()),
    ] {
        let refused = from.peer_forward(to, path, &body).await.unwrap_err();
        let e = refused.downcast::<ApiError>().unwrap();
        assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"), "{path}");
    }
}

/// Every replica accepts a view, or a read of the app's stored bytes, and answers nothing: the
/// node that asks them gives up at one deadline for all of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_no_replica_answers_ends_at_the_deadline() {
    let (mut c, clients, _pk) = signed_in(4).await;
    let app = create(&clients[0], json!({})).await;
    let record = node(&c, 0).sys(|s| s.apps.records[&app].clone());
    let outside = (0..4).find(|i| !record.replicas.contains(&(*i as u64 + 1)));
    let outside = outside.unwrap();
    let caller = account(&clients[0]).await;
    let view = ViewRequest::new(app, "get".into(), json!({ "key": "k" }), caller);
    let _read = node(&c, outside).view(&view).await.unwrap();
    let mut silent = Vec::new();
    for i in (0..4).filter(|i| *i != outside) {
        silent.push(silenced(&mut c, i).await);
    }
    let asked = node(&c, outside);
    asked.set_request_wait(SHORT_WAIT);
    let sent = Instant::now();
    let (read, stats) = tokio::join!(
        async { (asked.view(&view).await.unwrap_err(), sent.elapsed()) },
        async {
            (
                asked.storage_stats(&record).await.unwrap_err(),
                sent.elapsed(),
            )
        },
    );
    for (e, took) in [read, stats] {
        assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"));
        assert!(took < BOUNDED, "{took:?}");
    }
}

/// A call sent twice with one idempotency key through a replica with an empty copy applies once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_sent_twice_through_an_empty_replica_applies_once() {
    let m = Moving::start(4, one_exchanged).await;
    let through = &m.clients[m.new[0]];
    let mut answers = Vec::new();
    for _ in 0..2 {
        let args = json!({ "key": "k", "spins": 0 });
        let call = (through.apps()).call(&m.app, "slowBump", Some(args), Some("once"), None, None);
        let answer = wire(call.await.unwrap());
        answers.push((answer["index"].clone(), answer["result"].clone()));
    }
    assert_eq!(answers[0], answers[1]);
    let read = get(through, &m.app, ViewsRequestConsistency::Strong, None).await;
    assert_eq!(read.unwrap(), json!("1"));
}

/// A call passed on by a replica with an empty copy is judged where it runs, as one passed on by
/// any other node: the write of a member who may only read is refused though the sending node
/// asked nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_an_empty_replica_passes_on_is_judged_where_it_runs() {
    let (c, clients, mut pk) = signed_in(5).await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let alice = &clients[0];
    let bob_id = bob.auth().me().await.unwrap().account_id;
    let org = home_org(alice).await;
    let orgs = alice.orgs();
    let invite = json!({ "role": "member" });
    let invite = (orgs.invite_create(&org, typed(invite), Some(&mut pk)).await).unwrap();
    let token = wire(invite)["token"].as_str().unwrap().to_owned();
    let _joined = bob.orgs().invite_redeem(&token).await.unwrap();
    let team = (alice
        .orgs()
        .team_create(&org, "eng", TeamJoin::Invite, None)
        .await)
        .unwrap();
    let team = wire(team)["teamId"].as_str().unwrap().to_owned();
    let member = typed(json!({ "account": bob_id, "role": "readOnly" }));
    let _added = (alice.orgs())
        .team_set_member(&org, &team, member, Some(&mut pk))
        .await
        .unwrap();
    let grants = json!({ "org": org, "grants": [{ "kind": "team", "team": team }] });
    let app = create(alice, grants).await;
    let m = Moving::of(c, clients, app, Held::Messages, one_exchanged).await;

    let record = m.node(0).sys(|s| s.apps.records[&m.app].clone());
    let outside = (0..5).find(|i| !record.replicas.contains(&(*i as u64 + 1)));
    let write = CallRequest::new(
        m.app.clone(),
        "set".into(),
        json!({ "key": "k", "value": "bob" }),
        Caller::Account { account: bob_id },
    );
    for i in [outside.unwrap(), m.new[0]] {
        let ran = m.node(i).call_component(&write).await.unwrap();
        let why = json!("read-only in this team: the call would write");
        assert_eq!((ran.status, ran.error), (Status::AppError, why), "node {i}");
    }
}

/// An app no replica has initialized: a call and a view through any of them end in a `503` to
/// retry, within the deadline, and no replica keeps passing the view back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_no_replica_has_initialized_is_unavailable_within_the_deadline() {
    let (c, clients, _pk) = signed_in(3).await;
    let bundle = (clients[0].packages().bundle_put(kv_wasm()).await).unwrap();
    // A slow first prepare leaves time between the leader's election and its `init`, in which
    // its followers stop answering it.
    for (i, url) in c.urls.iter().enumerate() {
        calimero_node::testing::slow_prepares(url, Duration::from_secs(1));
        node(&c, i).set_app_start_wait(Duration::from_millis(500));
        node(&c, i).set_request_wait(SHORT_WAIT);
    }
    let body = json!({ "name": "kv", "bundle": bundle.hash });
    let _not_started = clients[0].apps().create(typed(body)).await;
    let (app, leader) = poll::found(
        EVENTUALLY,
        "a leader that has not initialized the app",
        || {
            let app = node(&c, 0).sys(|s| s.apps.records.keys().next().cloned())?;
            let leader = (0..3).find(|i| {
                let copy = node(&c, *i).hosted_even_empty(&app);
                copy.is_some_and(|g| g.status().is_leader && g.status().voters.len() == 3)
            })?;
            Some((app, leader))
        },
    )
    .await;
    let group = node(&c, leader).hosted_even_empty(&app).unwrap().id();
    for i in (0..3).filter(|i| *i != leader) {
        calimero_node::testing::hold_raft(&c.urls[i], group, true);
    }
    for url in &c.urls {
        calimero_node::testing::slow_prepares(url, Duration::ZERO);
    }
    let caller = account(&clients[0]).await;
    let args = json!({ "key": "k", "value": "v" });
    let call = CallRequest::new(app.clone(), "set".into(), args, caller.clone());
    let view = ViewRequest::new(app.clone(), "get".into(), json!({ "key": "k" }), caller);
    let (strong, any) = (
        ViewRequest {
            strong: true,
            ..view.clone()
        },
        ViewRequest {
            strong: false,
            ..view
        },
    );
    let command = command(&app);
    // All at once: one after another they outlast the test's time limit.
    let sent = Instant::now();
    let refused = |i: usize, what: &str, e: ApiError| {
        let answer = (e.status, e.code.as_str());
        assert_eq!(answer, (503, "UNAVAILABLE"), "node {i}, {what}");
        let took = sent.elapsed();
        assert!(took < BOUNDED, "node {i}, {what}: {took:?}");
    };
    let refused = &refused;
    let (cluster, call, command, strong, any) = (&c, &call, &command, &strong, &any);
    futures_util::future::join_all((0..3).map(|i| async move {
        let n = node(cluster, i);
        tokio::join!(
            async { refused(i, "call", n.call_component(call).await.unwrap_err()) },
            async { refused(i, "command", n.call(command).await.unwrap_err()) },
            async { refused(i, "strong view", n.view(strong).await.unwrap_err()) },
            async { refused(i, "view", n.view(any).await.unwrap_err()) },
        )
    }))
    .await;
    for url in &c.urls {
        calimero_node::testing::hold_raft(url, group, false);
    }
}

/// A replica that takes a body's first request and answers nothing is passed by like one that is
/// down, and the rest of the body goes to the replica that answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_body_goes_past_a_replica_that_does_not_answer() {
    let mut m = Moving::start(5, one_exchanged).await;
    let record = m.node(0).sys(|s| s.apps.records[&m.app].clone());
    let account = m.clients[0].auth().me().await.unwrap().account_id;
    let first = record.replicas[0];
    let addr = m.node(0).sys(|s| s.fleet.nodes[&first].addr.clone());
    let _silent = silenced(&mut m.c, first as usize - 1).await;
    poll::until(EVENTUALLY, "the replicas left have a leader", || {
        m.c.app_leader(&m.app).is_some()
    })
    .await;
    // One that never learnt the silent replica's release asks for it first.
    for node in m.c.nodes.iter().flatten() {
        node.node.forget_peer_release(&addr);
    }
    let asked = m.node(m.new[0]);
    let sent = Instant::now();
    let stored = asked.store_body(&record, vec![7; 100_000].into(), &account, None);
    let (mark, _hold) = stored.await.unwrap();
    assert_eq!(mark.size, 100_000);
    // One wait for the silent replica, not one for each request of the body.
    assert!(sent.elapsed() < FORWARD_TIMEOUT * 2, "{:?}", sent.elapsed());
}

/// A new node whose install reads the app's state back passes requests on without waiting for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_request_does_not_wait_for_an_install_to_end() {
    let m = Moving::start(4, one_exchanged).await;
    let g = m.node(m.new[0]).hosted_even_empty(&m.app).unwrap();
    let _installing = g.hold_state();
    let written = set(&m.clients[m.new[0]], &m.app, "v");
    let written = tokio::time::timeout(FORWARD_TIMEOUT, written).await;
    written.expect("waited for the install").unwrap();
}

/// A whole export is taken only from a replica that has its copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_empty_replica_exports_nothing() {
    let mut w = egress::open_in(Cluster::start(4).await, false).await;
    let mut clients = vec![w.alice];
    for i in 1..4 {
        let client = w.c.client(i);
        let _s = client.sign_in(&mut w.alice_pk).await.unwrap();
        clients.push(client);
    }
    let m = Moving::of(w.c, clients, w.app, Held::Messages, one_exchanged).await;
    let dir = tempfile::tempdir().unwrap();
    let exported = m.clients[m.new[0]]
        .export_app(&m.app, dir.path(), Some(&mut w.alice_pk))
        .await;
    let e = exported.expect_err("an export of an empty copy");
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    let dir = tempfile::tempdir().unwrap();
    let holder = &m.clients[m.c.app_leader(&m.app).unwrap()];
    let whole = (holder.export_app(&m.app, dir.path(), Some(&mut w.alice_pk))).await;
    assert_eq!(whole.unwrap().refs.len(), 1);
    m.still_empty();
}

/// The kv module under another custom section, uploaded: a bundle to upgrade to.
async fn next_bundle(alice: &Client) -> String {
    let mut next = kv_wasm();
    next.extend_from_slice(&[0, 4, 3, b'v', b'1', b'1']);
    alice.packages().bundle_put(next).await.unwrap().hash
}

/// A cluster of `n` with an app upgraded and written to after it, and the node its restore point is
/// on, which leads the app only where no other holds it.
async fn upgraded(n: u64) -> (Cluster, Vec<Client>, SoftAuthenticator, String, usize) {
    let (c, clients, mut pk) = signed_in(n).await;
    let app = create(&clients[0], json!({})).await;
    set(&clients[0], &app, "before").await.unwrap();
    let next = next_bundle(&clients[0]).await;
    let leader = c.app_leader(&app).unwrap();
    let mut others = (0..clients.len()).filter(|i| *i != leader);
    let through = others.find(|i| node(&c, *i).hosted(&app).is_some());
    let through = through.unwrap_or(leader);
    let to = typed(json!({ "bundle": next }));
    let _up = (clients[through]
        .apps()
        .upgrade(&app, to, Some(&mut pk))
        .await)
        .unwrap();
    let point = node(&c, through).app(&app).await.unwrap().restore_point;
    assert_eq!(point.unwrap().file.unwrap().node, through as u64 + 1);
    set(&clients[0], &app, "after").await.unwrap();
    (c, clients, pk, app, through)
}

/// An undo that waited while another try filled the app's new group and ended leaves what the app
/// wrote since, though the end is not in root's records yet. On one node, the group's one voter.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_that_waited_leaves_the_writes_since_another_try_ended() {
    let (c, clients, mut pk, app, seed) = upgraded(1).await;
    let on = shared_node(&c, seed);
    let old = on.hosted(&app).unwrap().id();
    let held = on.begin_move(&app).unwrap();
    let undo = async { clients[0].apps().undo(&app, None, Some(&mut pk)).await };
    let meanwhile = async {
        poll::until(EVENTUALLY, "the undo's group is formed", || {
            (on.hosted_even_empty(&app)).is_some_and(|g| g.id() != old && g.status().is_leader)
        })
        .await;
        egress::hold_mirrors(&c, true);
        drop(held);
        on.resume_restore_now(&app).await.unwrap();
        let held = on.begin_move(&app).unwrap();
        poll::eventually(EVENTUALLY, "the app takes a write", || async {
            set(&clients[0], &app, "kept")
                .await
                .map_err(|e| e.to_string())
        })
        .await;
        assert!(on.sys(|s| s.apps.records[&app].restore.is_some()));
        drop(held);
        // The undo that waited goes on by now.
        tokio::time::sleep(Duration::from_secs(1)).await;
        egress::hold_mirrors(&c, false);
    };
    let (undone, ()) = tokio::join!(undo, meanwhile);
    assert_eq!(wire(undone.unwrap())["restored"], true);
    let read = get(&clients[0], &app, ViewsRequestConsistency::Strong, None).await;
    assert_eq!(read.unwrap(), json!("kept"));
}

/// A move about to change the voters as another node's undo puts the app into a new group is
/// refused, and leaves that group as the undo made it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_on_another_node_than_a_moves_is_not_changed_by_it() {
    let (c, clients, mut pk, app, _seed) = upgraded(4).await;
    let before = node(&c, 0).sys(|s| s.apps.records[&app].clone());
    let leader = c.app_leader(&app).unwrap();
    let target = one_exchanged(&before.replicas, leader as u64 + 1);
    let moves = shared_node(&c, leader);
    let keep_old_group = |on: bool| {
        for config in &c.configs {
            calimero_node::testing::keep_app_groups(&config.data_dir, on);
        }
    };
    keep_old_group(true);
    moves.set_move_hold_limit(Duration::from_secs(60));
    moves.stop_move_at(Some("voting"), false);
    let ops = c.client(leader);
    ops.use_api_key("ops-secret").await;
    let sign = Some(&common::operator_sign as &calimero_client::OperatorSigner<'_>);
    let api = ops.ops();
    let moving = api.set_replicas(&app, typed(json!(target)), sign);
    let undo = async {
        poll::until(EVENTUALLY, "the move is held", || {
            moves.move_held_at() == Some("voting")
        })
        .await;
        let undone = clients[0].apps().undo(&app, None, Some(&mut pk)).await;
        assert_eq!(wire(undone.unwrap())["restored"], true);
        assert_eq!(moves.move_held_at(), Some("voting"));
        let placed = node(&c, 0).sys(|s| s.apps.records[&app].clone());
        moves.stop_move_at(None, false);
        placed
    };
    let (moved, placed) = tokio::join!(moving, undo);
    assert_eq!(moved.unwrap_err().code(), Some("REJECTED"));
    assert!(moves.engine.hosts(before.group));
    assert_ne!(placed.group, before.group);
    keep_old_group(false);
    undone_to_before(&c, &clients, &app, before.group).await;
    let now = node(&c, 0).sys(|s| s.apps.records[&app].clone());
    assert_eq!((now.group, now.replicas), (placed.group, placed.replicas));
}

/// The app is out of `old` everywhere, on exactly the voters its record names, with the state it
/// had before its upgrade.
async fn undone_to_before(c: &Cluster, clients: &[Client], app: &str, old: u64) {
    poll::until(EVENTUALLY, "the old group is gone", || {
        (0..4).all(|i| !node(c, i).engine.hosts(old))
    })
    .await;
    let record = node(c, 0).sys(|s| s.apps.records[app].clone());
    assert_ne!(record.group, old);
    assert!(record.restore.is_none());
    let leader = c.app_leader(app).unwrap();
    let mut group = node(c, leader).hosted(app).unwrap().status();
    let mut replicas = record.replicas;
    group.voters.sort_unstable();
    replicas.sort_unstable();
    assert_eq!((group.voters, group.learners), (replicas, vec![]));
    let read = get(&clients[0], app, ViewsRequestConsistency::Strong, None).await;
    assert_eq!(read.unwrap(), json!("before"));
}

/// An upgrade through a replica with an empty copy leaves a restore point of a replica that has
/// one, and its undo gives the app's state back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_through_an_empty_replica_is_undone_to_the_apps_state() {
    let (c, clients, mut pk) = signed_in(4).await;
    let app = create(&clients[0], json!({})).await;
    set(&clients[0], &app, "before").await.unwrap();
    let next = next_bundle(&clients[0]).await;
    let m = Moving::of(c, clients, app, Held::Messages, one_exchanged).await;
    let through = &m.clients[m.new[0]];
    let to = typed(json!({ "bundle": next }));
    let _up = (through.apps().upgrade(&m.app, to, Some(&mut pk)).await).unwrap();
    let record = m.node(m.new[0]).app(&m.app).await.unwrap();
    let point = record.restore_point.unwrap().file.unwrap();
    assert_ne!(point.node, m.new[0] as u64 + 1, "taken from an empty copy");
    assert!(point.source.index > 0);
    m.still_empty();
    set(&m.clients[0], &m.app, "after").await.unwrap();

    let undone = m.clients[0].apps().undo(&m.app, None, Some(&mut pk)).await;
    assert_eq!(wire(undone.unwrap())["restored"], true);
    let read = get(&m.clients[0], &m.app, ViewsRequestConsistency::Strong, None).await;
    assert_eq!(read.unwrap(), json!("before"));

    undone_to_before(&m.c, &m.clients, &m.app, m.group).await;
    poll::until(EVENTUALLY, "the move ended", || m.moving.is_finished()).await;
}

/// What a node does for all its apps in the background goes on while one of them is installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn no_pass_over_a_nodes_apps_waits_for_an_install_to_end() {
    let m = moving_with_recovery_key().await;
    no_pass_waits(&m.c, m.new[0], &m.app).await;
}

/// An app moving to a new node, which can get its first copy only as a snapshot.
async fn moving_by_snapshot() -> Moving {
    let m = Moving::start(4, one_exchanged).await;
    let record = m.node(0).sys(|s| s.apps.records[&m.app].clone());
    let holders = (record.replicas.iter().map(|id| *id as usize - 1)).filter(|i| *i != m.new[0]);
    let _through = cut_log(&m.c, &m.app, holders).await;
    m
}

/// A backup of everything names an app whose first copy is still being written, and the status
/// says whether it is on its way or the group has stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_names_an_app_whose_first_copy_is_still_written() {
    let m = moving_by_snapshot().await;
    let node = shared_node(&m.c, m.new[0]);
    let g = node.hosted_even_empty(&m.app).unwrap();
    let copying = g.hold_switch();
    calimero_node::testing::hold_raft(&m.c.urls[m.new[0]], m.group, false);
    poll::until(EVENTUALLY, "the first copy's rows are written", || {
        node.engine.state_rows(m.group).unwrap() > 0
    })
    .await;
    assert!(!g.installing());

    let report = node.backup_everything().await.unwrap();
    let named = backup::BehindGroup {
        subject: m.app.clone(),
        index: None,
        applied: 0,
    };
    assert!(report.behind.contains(&named), "{report:?}");
    assert!(!report.backed_up.contains(&m.app), "{report:?}");
    let ops = m.c.client(m.new[0]);
    ops.use_api_key("ops-secret").await;
    let why = || async {
        let status = ops.ops().status(None, None).await.map(wire).unwrap();
        let mut items = status["items"].as_array().unwrap().iter();
        items.find(|i| i["app"] == *m.app).unwrap()["backup"]["reason"].clone()
    };
    assert_eq!(why().await, "behind");

    let raft = g.raft();
    let _stopping = tokio::spawn(async move { raft.shutdown().await });
    poll::until(EVENTUALLY, "the app's group stops", || {
        g.stopped().is_some()
    })
    .await;
    let report = node.backup_everything().await.unwrap();
    assert!(report.behind.contains(&named), "{report:?}");
    assert_eq!(why().await, "stopped");
    drop(copying);
}

/// A backup of everything waits for the first copy a replica installs, and takes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_waits_for_a_first_copy_that_is_installed() {
    let m = moving_by_snapshot().await;
    let node = shared_node(&m.c, m.new[0]);
    let g = node.hosted_even_empty(&m.app).unwrap();
    let stop_reading = read_until_told(Arc::clone(&g));
    calimero_node::testing::hold_raft(&m.c.urls[m.new[0]], m.group, false);
    poll::until(EVENTUALLY, "the first copy is installed", || g.installing()).await;
    assert_eq!(g.applied(), 0);

    let dir = node.config.backup_dir.clone().unwrap();
    let n = Arc::clone(&node);
    let backup = tokio::spawn(async move { n.backup_everything().await });
    poll::until(EVENTUALLY, "the system is backed up", || {
        dir.join(backup::SYSTEM).exists() || backup.is_finished()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!backup.is_finished(), "it left the app out");
    stop_reading();
    let report = backup.await.unwrap().unwrap();
    assert!(report.backed_up.contains(&m.app), "{report:?}");
}

/// Cuts `app`'s log on each of `nodes` at the leader's newest entry, so that a replica that lacks
/// it is sent a snapshot. Answers that entry's index.
pub(super) async fn cut_log(c: &Cluster, app: &str, nodes: impl Iterator<Item = usize>) -> u64 {
    let on = |i: usize| node(c, i).hosted_even_empty(app).unwrap();
    let through = on(c.app_leader(app).unwrap()).applied();
    for g in nodes.map(on) {
        g.snapshot_through(through, EVENTUALLY).await.unwrap();
        g.purge_log_through(through, EVENTUALLY).await.unwrap();
    }
    through
}

/// Reads the state of `g`, which holds up an install as it begins to take that state's place, until
/// the answer is called.
pub(super) fn read_until_told(g: Arc<calimero_log::Group<AppMachine>>) -> impl FnOnce() {
    let (end, ended) = mpsc::channel::<()>();
    let (reads, reading) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        g.read_local(|_, _| {
            reads.send(()).unwrap();
            let _dropped = ended.recv();
        });
    });
    reading.recv().unwrap();
    move || {
        drop(end);
        reader.join().unwrap();
    }
}

/// What `work` gives, which must not wait for an install that goes on.
pub(super) async fn at_once<T: Send + 'static>(
    what: &str,
    work: impl std::future::Future<Output = T> + Send + 'static,
) -> T {
    // On a task of its own: work that waits for the install blocks its thread.
    let done = tokio::time::timeout(FORWARD_TIMEOUT * 2, tokio::spawn(work)).await;
    done.unwrap_or_else(|_| panic!("{what} waited for the install"))
        .unwrap()
}

/// Every pass over the apps of node `i` ends while an install holds `app`'s state there.
pub(super) async fn no_pass_waits(c: &Cluster, i: usize, app: &str) {
    let node = shared_node(c, i);
    let stored = b"a segment of no app";
    let hash = common::sha256_hex(stored);
    #[expect(clippy::disallowed_methods, reason = "off any runtime path")]
    node.engine.put_segment(&hash, stored).unwrap();
    let g = node.hosted_even_empty(app).unwrap();
    let _installing = g.hold_state();

    let n = Arc::clone(&node);
    at_once("tending the apps", async move { n.reconcile().await }).await;
    node.track_run(app, "run", 1);
    let n = Arc::clone(&node);
    at_once("the timers and compute runs", async move {
        n.tick_timers();
        n.drive_runs();
    })
    .await;
    let n = Arc::clone(&node);
    at_once("a peer's question for the usage", async move {
        let _used = n.replicas_usage_on(0);
    })
    .await;
    let (n, group) = (Arc::clone(&node), g.id());
    at_once("comparing digests", async move {
        let _compared = n.compare_digests().await;
        let _answer = n.digests_for(1, &[group]);
    })
    .await;
    let n = Arc::clone(&node);
    let swept = Instant::now() + SEGMENT_GRACE * 2;
    at_once("sweeping segments", async move {
        n.sweep_segments();
        n.sweep_segments_at(swept);
    })
    .await;
    assert!(
        node.engine.list_segments().unwrap().contains(&hash),
        "deleted though the app that arrives may list it"
    );
    let n = Arc::clone(&node);
    at_once("the recovery disk", async move {
        let _pass = n.write_recovery().await.unwrap();
    })
    .await;
    let n = Arc::clone(&node);
    at_once("sampling the usage", async move { n.sample_usage() }).await;
    let n = Arc::clone(&node);
    at_once(
        "repairing segments",
        async move { n.repair_segments().await },
    )
    .await;
    let n = Arc::clone(&node);
    at_once("sweeping compiled components", async move {
        let _swept = n.sweep_component_cache();
    })
    .await;
}

/// An app moving to a node that gets no copy, on a cluster whose operator holds the recovery key.
async fn moving_with_recovery_key() -> Moving {
    let c = Cluster::start_with(4, operator_upgrades).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = create(&alice, json!({})).await;
    set_recovery_key(&c).await;
    Moving::of(c, vec![alice], app, Held::Messages, one_exchanged).await
}

pub(super) fn operator_upgrades(cfg: &mut calimero_node::Config) {
    cfg.governance.app_upgrades = Authority::Operator;
}

/// The operator's recovery key, known to every node of a cluster with one app.
pub(super) async fn set_recovery_key(c: &Cluster) {
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let (_secret, public) = recovery_disk::new_keypair();
    let key = hex::encode(public);
    let set = (ops.ops()).set_backup_key(&key, Some(&common::operator_sign));
    assert_eq!(wire(set.await.unwrap())["apps"], 1);
    poll::until(EVENTUALLY, "every node knows the key", || {
        let known = |i: usize| node(c, i).sys(|s| !s.recovery.backup_keys.is_empty());
        (0..c.nodes.len()).all(known)
    })
    .await;
}

/// Whether a recovery pass on `node` leaves a file of `app` for the operator.
async fn recovers(node: &Node, app: &str) -> bool {
    let _pass = node.write_recovery().await.unwrap();
    let recovery = node.config.recovery_dir.clone().unwrap();
    let at = recovery_disk::holder_dir(&recovery, &BackupHolder::Operator);
    let files = recovery_disk::files_of(&at, &format!("app-{app}.")).unwrap_or_default();
    !files.is_empty()
}

/// A cluster of `nodes` with one app on three of them, whose `init` never applied.
async fn never_started(
    nodes: u64,
    configure: impl Fn(&mut calimero_node::Config),
) -> (Cluster, String) {
    let c = Cluster::start_with(nodes, configure).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    for (i, url) in c.urls.iter().enumerate() {
        calimero_node::testing::slow_prepares(url, Duration::from_secs(60));
        node(&c, i).set_app_start_wait(Duration::from_millis(500));
    }
    let body = json!({ "name": "kv", "bundle": bundle });
    let _not_started = alice.apps().create(typed(body)).await;
    let app = node(&c, 0).sys(|s| s.apps.records.keys().next().cloned());
    (c, app.unwrap())
}

/// The leader of an app whose `init` never applied writes no recovery file of it: one without an
/// app's state does not open.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_never_started_gets_no_recovery_file() {
    let (c, app) = never_started(3, operator_upgrades).await;
    set_recovery_key(&c).await;
    let leader = poll::found(EVENTUALLY, "the app's leader", || c.app_leader(&app)).await;
    let g = node(&c, leader).hosted(&app).unwrap();
    assert!(g.read_local(|m, _| m.state.bundle.is_none()), "it started");
    assert!(!recovers(node(&c, leader), &app).await);
}

/// A replica with an empty copy writes no backup and no recovery file of the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_empty_replica_backs_up_nothing_of_the_app() {
    let m = moving_with_recovery_key().await;
    let full = m.node(0).sys(|s| s.apps.records[&m.app].replicas[0]) as usize - 1;
    for (i, holds) in [(full, true), (m.new[0], false)] {
        let node = m.node(i);
        assert_eq!(recovers(node, &m.app).await, holds, "node {i}");
        let report = node.backup_everything().await.unwrap();
        assert_eq!(report.backed_up.contains(&m.app), holds, "node {i}");
    }
    m.still_empty();
}

/// A restore point that holds no app's state is refused before an undo is logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_point_of_an_empty_copy_is_refused() {
    let (c, clients, _pk) = signed_in(3).await;
    let app = create(&clients[0], json!({})).await;
    let (from, holder) = (node(&c, 0), node(&c, 1));
    let group = from.sys(|s| s.apps.records[&app].group);
    let (dir, key) = (tempfile::tempdir().unwrap(), holder.cluster_key());
    let snap = dir.path().join("empty.snap");
    calimero_log::write_snapshot_file(key, group, "0-0-empty", &snap, &[]).unwrap();
    let manifest = backup::Manifest {
        format: backup::FORMAT,
        merod: calimero_node::RELEASE_VERSION.to_owned(),
        release: "test".to_owned(),
        app: app.clone(),
        group,
        index: 0,
        snapshot_id: "0-0-empty".to_owned(),
        sha256: String::new(),
        written_at: 1,
        node: 2,
    };
    let points = holder.config.data_dir.join("restore-points");
    assert!(backup::write(&points, key, &snap, &manifest).unwrap());
    let found = backup::find_newest(&points, key, &app, |_, _| true).unwrap();
    let source = json!({ "name": found.name, "sha256": found.sha256, "index": 0 });
    let file = json!({ "node": 2, "group": group, "source": source });
    let body = json!({ "app": app, "op": "check", "file": file });
    let e = (from
        .peer_forward(&c.urls[1], "internal/restore-point", &body)
        .await)
        .unwrap_err();
    let e = e.downcast::<ApiError>().unwrap();
    let refused = (409, "RESTORE_POINT_UNAVAILABLE");
    assert_eq!((e.status, e.code.as_str()), refused);
    assert!(e.message.ends_with("holds no app state"), "{}", e.message);
}

/// An app's replica that has no copy of it yet takes no restore point and does not say that the app
/// never started; the leader of one whose `init` never applied says so while a majority confirms it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_a_leader_says_that_an_app_never_started() {
    let ask = async |c: &Cluster, from: usize, at: usize, app: &str| {
        let body = json!({ "app": app, "op": "take", "atLeast": 0 });
        let from = node(c, from);
        (from.peer_forward(&c.urls[at], "internal/restore-point", &body)).await
    };
    let m = Moving::start(4, one_exchanged).await;
    let full = m.node(0).sys(|s| s.apps.records[&m.app].replicas[0]) as usize - 1;
    let e = ask(&m.c, full, m.new[0], &m.app).await.unwrap_err();
    assert!(e.to_string().contains("not hosted here"), "{e:#}");
    m.still_empty();

    let (mut c, app) = never_started(5, |_| {}).await;
    let leader = poll::found(EVENTUALLY, "the app's leader", || c.app_leader(&app)).await;
    let replicas = node(&c, 0).sys(|s| s.apps.records[&app].replicas.clone());
    let (hosts, spare): (Vec<_>, Vec<_>) =
        (0..5).partition(|i| replicas.contains(&(*i as u64 + 1)));
    let others = hosts
        .into_iter()
        .filter(|i| *i != leader)
        .collect::<Vec<_>>();
    let other = others[0];
    let taken = ask(&c, other, leader, &app).await.unwrap();
    assert_eq!(taken["neverStarted"], true, "{taken}");
    assert_eq!(taken["source"]["index"], 0, "{taken}");
    let e = ask(&c, leader, other, &app).await.unwrap_err();
    assert!(e.to_string().contains("not hosted here"), "{e:#}");

    // Alone, it cannot tell whether the group went on without it.
    for i in others {
        c.stop(i).await;
    }
    poll::eventually(EVENTUALLY, "the leader alone does not say so", || async {
        match ask(&c, spare[0], leader, &app).await {
            Err(e) if e.to_string().contains("has no snapshot yet") => Ok(()),
            other => Err(format!("{other:?}")),
        }
    })
    .await;
}

/// How far an app got is said only by a majority of its replicas that have their copy: with two of
/// three old ones silent, two new ones without a copy do not make up a majority of five.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn empty_replicas_do_not_count_toward_how_far_an_app_got() {
    let mut m = Moving::start(5, |_, _| (1..=5).collect::<Vec<u64>>()).await;
    let record = m.node(0).sys(|s| s.apps.records[&m.app].clone());
    assert_eq!((record.replicas.len(), m.new.len()), (5, 2));
    assert!(m.node(m.new[0]).group_progress(&record).await.is_some());
    let old = (0..5).filter(|i| !m.new.contains(i)).collect::<Vec<_>>();
    let _silent = [
        silenced(&mut m.c, old[0]).await,
        silenced(&mut m.c, old[1]).await,
    ];
    for i in [old[2], m.new[0]] {
        let far = m.node(i).group_progress(&record).await;
        assert!(far.is_none(), "node {i}");
    }
}
