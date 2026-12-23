//! Requests through a replica that is still getting its copy of an app go on to one that has it
//! ([Replica moves](https://calimero-network.github.io/core/protocol/replication/#replica-moves)).

use std::time::Instant;

use calimero_node::app::Status;
use calimero_node::error::ApiError;
use calimero_node::node::{CallRequest, Node, ViewRequest, APP_WRITE_TIMEOUT, FORWARD_TIMEOUT};
use calimero_node::types::Caller;

use crate::common::egress;
use crate::common::UploadBytes;
use crate::harness::poll::{self, EVENTUALLY};

use super::*;

/// The most time a request no replica can answer may take: the tries stop at `APP_WRITE_TIMEOUT`,
/// the last of them begun just before it, and a loaded runner adds some.
const BOUNDED: Duration =
    Duration::from_secs(APP_WRITE_TIMEOUT.as_secs() + FORWARD_TIMEOUT.as_secs() + 3);

/// What a new replica of a move is kept from, so that its copy stays empty.
#[derive(Clone, Copy, PartialEq)]
enum Held {
    /// The group's Raft messages: it knows no leader.
    Messages,
    /// Applying the log it receives: it knows the leader.
    Applies,
}

/// An app on three nodes of a cluster, moving to others whose copy stays empty.
struct Moving {
    c: Cluster,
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
async fn signed_in(n: u64) -> (Cluster, Vec<Client>, SoftAuthenticator) {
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
async fn create(alice: &Client, with: Value) -> String {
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

    async fn of(
        c: Cluster,
        clients: Vec<Client>,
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
            match held {
                Held::Messages => {
                    calimero_node::testing::hold_raft(&c.urls[*i], record.group, true);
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
                node(&c, *i).hosted(&app).is_some()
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
            let g = self.node(*i).hosted(&self.app).unwrap();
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
                Held::Applies => {
                    calimero_log::testing::release_apply(&self.c.configs[*i].data_dir, self.group);
                }
            }
        }
    }
}

fn node(c: &Cluster, i: usize) -> &Node {
    &c.nodes[i].as_ref().unwrap().node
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

async fn account(client: &Client) -> Caller {
    let account = client.auth().me().await.unwrap().account_id;
    Caller::Account { account }
}

/// One of the node's own commands that asks nothing of the app: its open jobs, of which there
/// are none, change owner.
fn command(app: &str) -> CallRequest {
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

/// Every new node of a move is still empty: a request through one of them, which knows no
/// leader, is answered by a replica that stays until the move ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_request_through_one_of_several_empty_replicas_reaches_an_old_one() {
    let m = Moving::start(6, |old, _| {
        (1..=6).filter(|n| !old.contains(n)).collect::<Vec<u64>>()
    })
    .await;
    assert_eq!(m.new.len(), 3);
    for i in &m.new {
        let status = m.node(*i).hosted(&m.app).unwrap().status();
        assert_eq!(status.leader, None);
        let value = format!("through {i}");
        set(&m.clients[*i], &m.app, &value).await.unwrap();
        let read = get(
            &m.clients[*i],
            &m.app,
            ViewsRequestConsistency::Strong,
            None,
        )
        .await;
        assert_eq!(read.unwrap(), json!(value));
    }
    m.still_empty();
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
    }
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
        let g = m.node(joining).hosted(&m.app).unwrap();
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
        let sent = Instant::now();
        let body = serde_json::to_value(&view).unwrap();
        let refused = (m.node(0))
            .peer_forward(&m.c.urls[joining], "internal/view", &body)
            .await
            .unwrap_err();
        let e = refused.downcast::<ApiError>().unwrap();
        assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"));
        assert!(sent.elapsed() < Duration::from_secs(2), "strong {strong}");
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
    assert!(sent.elapsed() < BOUNDED / 3, "{:?}", sent.elapsed());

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
    assert!(sent.elapsed() < BOUNDED / 3, "{:?}", sent.elapsed());
    m.still_empty();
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
        tokio::time::sleep(calimero_node::node::FORWARD_TIMEOUT + Duration::from_secs(1)).await;
        calimero_log::testing::release_apply(&dir, m.group);
    };
    let asked = m.node(m.new[0]);
    let (ran, ()) = tokio::join!(asked.call_component(&call), release);
    let ran = ran.unwrap();
    assert!(sent.elapsed() > calimero_node::node::FORWARD_TIMEOUT);
    assert_eq!((ran.status, ran.result), (Status::Ok, json!(1)));
    let read = get(&m.clients[0], &m.app, ViewsRequestConsistency::Strong, None).await;
    assert_eq!(read.unwrap(), json!("1"));
}

/// A view or a command a peer passed on is not passed on again by a replica with an empty copy:
/// it is refused at once, as one to retry elsewhere.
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
    for (path, body) in [
        ("internal/view", view(true)),
        ("internal/view", view(false)),
        (
            "internal/call",
            serde_json::to_value(command(&m.app)).unwrap(),
        ),
    ] {
        let sent = Instant::now();
        let refused = from.peer_forward(to, path, &body).await.unwrap_err();
        let e = refused.downcast::<ApiError>().unwrap();
        assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"), "{path}");
        assert!(sent.elapsed() < Duration::from_secs(2), "{path}");
    }
}

/// Every replica accepts a view and answers nothing: the node that passes it on gives up at the
/// deadline of a call.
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
        let listen = node(&c, i).config.listen;
        c.stop(i).await;
        silent.push(std::net::TcpListener::bind(listen).unwrap());
    }
    let sent = Instant::now();
    let e = node(&c, outside).view(&view).await.unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"));
    assert!(sent.elapsed() < BOUNDED, "{:?}", sent.elapsed());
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
    }
    let body = json!({ "name": "kv", "bundle": bundle.hash });
    let _not_started = clients[0].apps().create(typed(body)).await;
    let (app, leader) = poll::found(
        EVENTUALLY,
        "a leader that has not initialized the app",
        || {
            let app = node(&c, 0).sys(|s| s.apps.records.keys().next().cloned())?;
            let leader = (0..3).find(|i| {
                let copy = node(&c, *i).hosted(&app);
                copy.is_some_and(|g| g.status().is_leader && g.status().voters.len() == 3)
            })?;
            Some((app, leader))
        },
    )
    .await;
    let group = node(&c, leader).hosted(&app).unwrap().id();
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
