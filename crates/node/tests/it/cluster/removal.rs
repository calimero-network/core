//! A node leaves the system group: the leader itself, with answers lost, a learner, and a removal
//! whose second step is still to come
//! ([Remove a node](https://calimero-network.github.io/core/operate/runbooks/#remove-a-node)).

use std::sync::Arc;

use super::*;
use crate::approval_bypasses::{as_node, asks_again, passed_on, served};
use crate::backup_dropped_groups::{nodes, tenant_leaders_back_up};
use calimero_control_plane::system::cluster_version::Feature;
use calimero_control_plane::system::SystemCmd;
use calimero_node::error::ApiError;
use calimero_node::node::{Node, ViewRequest, SYSTEM_GROUP};
use calimero_node::system::SystemMachine;
use calimero_node::testing::{self, RemovalStep};
use calimero_node::types::Caller;
use reqwest::StatusCode;
use serde_json::to_value;

use crate::harness::poll::{until, EVENTUALLY};

/// Every node of `c` that runs, but `gone`.
pub(super) fn others(c: &Cluster, gone: u64) -> Vec<Arc<Node>> {
    let on = c.nodes.iter().flatten().map(|r| Arc::clone(&r.node));
    on.filter(|n| n.config.node_id != gone).collect()
}

fn is_member(node: &Node, id: u64) -> bool {
    let st = node.system.status();
    st.voters.contains(&id) || st.learners.contains(&id)
}

pub(super) fn at(c: &Cluster, id: u64) -> Arc<Node> {
    Arc::clone(&c.nodes[id as usize - 1].as_ref().unwrap().node)
}

/// The newest cluster version below the one that brings `Feature::RepeatedRemovals`.
const BEFORE_REPEATED_REMOVALS: &str = "1.0.13";

/// 3 voters and a learner, and the leader's id.
pub(super) async fn three_voters_and_a_learner() -> (Cluster, u64) {
    three_voters_and_a_learner_at(None).await
}

/// [`three_voters_and_a_learner`] whose cluster version stays at `version`. Every node but the
/// first joined through the operator.
async fn three_voters_and_a_learner_at(version: Option<&str>) -> (Cluster, u64) {
    three_voters_and_a_learner_with(|cfg| {
        testing::advertise_cluster_version(&cfg.public_url, version);
    })
    .await
}

async fn three_voters_and_a_learner_with(
    also: impl Fn(&mut calimero_node::Config),
) -> (Cluster, u64) {
    let configure = |cfg: &mut calimero_node::Config| {
        also(cfg);
        let me = cfg.node_id;
        cfg.peers.retain(|id, _| *id == 1 || *id == me);
        cfg.backup_dir = Some(cfg.data_dir.join("backups"));
    };
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the three system voters by id.
    let mut c = Cluster::start_dense_with(1, configure).await;
    let _voters = c.join_many_with(2, configure).await;
    let _ = leads_with(&c, 3, 0).await;
    let _learner = c.join_with(configure).await;
    let leader = leads_with(&c, 3, 1).await;
    settled(&c, 1).await;
    (c, leader)
}

/// Wait until every node has the log of the system group and of each session group, and those groups
/// have their members, three voters and `learners`, so what a test holds back later is only what it
/// looks at.
async fn settled(c: &Cluster, learners: usize) {
    let nodes = others(c, 0);
    let states = || -> Vec<_> {
        let system = nodes.iter().map(|n| n.system.status());
        let session = (0..4).flat_map(|k| nodes.iter().map(move |n| n.session_replica(k)));
        system
            .chain(session.flatten().map(|g| g.status()))
            .collect()
    };
    harness::poll::eventually(harness::poll::EVENTUALLY, "the groups have settled", || {
        let states = states();
        let mut leaders = states.iter().filter(|s| s.is_leader);
        let done = leaders.clone().count() == 5
            && leaders.all(|lead| {
                let mut copies = states.iter().filter(|s| s.group == lead.group);
                let through = lead.last_log.unwrap_or(0);
                lead.voters.len() == 3
                    && lead.learners.len() == learners
                    && copies.clone().count() == 3 + learners
                    && copies.all(|s| s.applied >= through)
            });
        std::future::ready(if done { Ok(()) } else { Err(states) })
    })
    .await;
}

/// Wait until the system group has `voters` and `learners`; answers its leader's id.
async fn leads_with(c: &Cluster, voters: usize, learners: usize) -> u64 {
    let mut leader = 0;
    harness::poll::until(harness::poll::EVENTUALLY, "the members are in", || {
        others(c, 0).iter().any(|n| {
            let st = n.system.status();
            leader = n.config.node_id;
            st.is_leader && st.voters.len() == voters && st.learners.len() == learners
        })
    })
    .await;
    leader
}

/// Ask the system leader to remove `id`, again while tenant and session groups move off it.
pub(super) async fn remove(c: &Cluster, leader: u64, id: u64) -> Result<(), String> {
    let ops = ops_at(c, leader as usize - 1).await;
    let asked = std::time::Instant::now();
    loop {
        match ops
            .ops()
            .remove_node(&id.to_string(), Some(&harness::operator_sign))
            .await
        {
            Ok(_) => return Ok(()),
            Err(e)
                if e.to_string().contains("is draining")
                    && asked.elapsed() < Duration::from_secs(60) =>
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Ask the node `leader` once to remove `id`, on the signature `signed`.
async fn ask(c: &Cluster, leader: u64, id: u64, signed: &Value) -> Result<(), String> {
    let signed = json!({ "nonce": signed["nonce"], "signature": signed["signature"] });
    let body = json!({ "operatorProof": signed });
    let ops = ops_at(c, leader as usize - 1).await;
    let req = Request::new(Method::DELETE, format!("ops/nodes/{id}").as_str()).json(body);
    let answer = ops.transport().json(req).await;
    answer.map(drop).map_err(|e| e.to_string())
}

/// The nodes left agree that `gone` is out, elect, commit a write, and refuse its messages.
pub(super) async fn goes_on_without(c: &Cluster, gone: u64) {
    let left = others(c, gone);
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the others go on without it",
        || {
            left.iter().filter(|n| n.system.status().is_leader).count() == 1
                && left
                    .iter()
                    .all(|n| !is_member(n, gone) && !n.is_raft_sender(gone))
        },
    )
    .await;
    // Whoever leads: on a loaded machine the lead may pass on meanwhile.
    harness::poll::eventually(harness::poll::EVENTUALLY, "a leader answers", || async {
        let reads = left.iter().map(|n| n.system.read_strong(|_, _| ()));
        let read = futures_util::future::join_all(reads).await;
        let answered = read.iter().any(Result::is_ok);
        answered.then_some(()).ok_or(read)
    })
    .await;
}

/// What `from` gets for a Raft message of `group` sent to `to` as itself.
async fn sends_raft(from: &Node, to: &Node, group: u64) -> Result<(), ApiError> {
    let leader = from.config.node_id;
    let wake = calimero_log::quiet::WakeNotice { leader };
    sends(from, to, group, calimero_log::RpcRequest::Wake(wake)).await
}

async fn sends(
    from: &Node,
    to: &Node,
    group: u64,
    rpc: calimero_log::RpcRequest,
) -> Result<(), ApiError> {
    let body =
        json!({ "group": group, "target": to.config.node_id, "rpc": to_value(rpc).unwrap() });
    let sent = from
        .peer_post(&to.config.public_url, "internal/raft", &body)
        .await;
    sent.map(drop).map_err(|e| e.downcast().unwrap())
}

/// A follower takes the leader's log until the change that removes the leader is committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_is_removed_though_the_answers_to_it_are_lost_once() {
    let (c, gone) = three_voters_and_a_learner().await;
    for n in others(&c, gone) {
        calimero_node::testing::lose_removal_answers(&n.config.public_url, gone, 1);
    }
    remove(&c, gone, gone).await.unwrap();
    goes_on_without(&c, gone).await;
    // The removed node runs still, and learns from each refusal that it was removed.
    let removed = at(&c, gone);
    for n in others(&c, gone) {
        let refused = sends_raft(&removed, &n, SYSTEM_GROUP).await.unwrap_err();
        let refused = (refused.status, refused.code.as_str());
        assert_eq!(refused, (503, "NODE_REMOVED"));
        let (status, body) = testing::peer_answers(&removed, &n.config.public_url)
            .await
            .unwrap();
        assert_eq!(status, 403);
        assert!(body.contains("CALLER_REMOVED"), "{body}");
    }
}

/// Elections that come long after the test, so one that begins was asked for by the leader before.
fn elects_late(cfg: &mut calimero_node::Config) {
    cfg.raft.election_min_ms = 20_000;
    cfg.raft.election_max_ms = 21_000;
}

/// A leader that is removed has another ask for the lead at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_leader_hands_the_lead_on() {
    let (c, gone) = three_voters_and_a_learner_with(elects_late).await;
    remove(&c, gone, gone).await.unwrap();
    // It may lose this vote to the old leader's lease, and then asks again an election later.
    until(Duration::from_secs(10), "another node asks", || {
        let leader = |n: &Arc<Node>| n.system.status().leader;
        others(&c, gone).iter().any(|n| leader(n) != Some(gone))
    })
    .await;
}

/// The nodes that follow a removed leader until the next one refuse all else that it sends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_leader_is_refused_all_but_the_lead_it_hands_on() {
    let (c, gone) = three_voters_and_a_learner_with(elects_late).await;
    let left = others(&c, gone);
    remove_then_follow(&c, gone).await;
    let removed = at(&c, gone);
    let wake = calimero_log::quiet::WakeNotice { leader: gone };
    let wake = to_value(calimero_log::RpcRequest::Wake(wake)).unwrap();
    let batch = |n: &Node| {
        json!({
            "target": n.config.node_id,
            "items": [{ "group": SYSTEM_GROUP, "rpc": wake }],
        })
    };
    for n in &left {
        let alone = sends_raft(&removed, n, SYSTEM_GROUP).await.unwrap_err();
        assert_eq!(alone.code, "NODE_REMOVED", "{alone}");
        let sent = removed
            .peer_post(&n.config.public_url, "internal/raft-batch", &batch(n))
            .await;
        let batched: ApiError = sent.unwrap_err().downcast().unwrap();
        assert_eq!(batched.code, "NODE_REMOVED", "{batched}");
    }
    let follows = |n: &Arc<Node>| n.system.status().leader == Some(gone);
    assert!(left.iter().any(follows), "none follows it any more");
}

/// Remove leader `gone` while the others hear only it, so they know that it left and of no other
/// leader.
async fn remove_then_follow(c: &Cluster, gone: u64) {
    drain(c, gone, gone).await;
    let left = others(c, gone);
    for n in &left {
        hears_only(c, n, gone, true);
    }
    remove(c, gone, gone).await.unwrap();
    until(EVENTUALLY, "the others know that it left", || {
        left.iter().all(|n| !n.is_raft_sender(gone))
    })
    .await;
}

/// A cluster whose leader's removal is written and not committed, its id, and the nodes that wrote
/// it.
async fn a_leader_on_its_way_out(version: Option<&str>) -> (Cluster, u64, Vec<Arc<Node>>) {
    let (c, gone) = three_voters_and_a_learner_at(version).await;
    let wrote = leaves_its_removal_open(&c, gone).await;
    (c, gone, wrote)
}

/// Have leader `gone` write its removal and not commit it; the nodes that wrote it.
async fn leaves_its_removal_open(c: &Cluster, gone: u64) -> Vec<Arc<Node>> {
    for n in others(c, gone) {
        testing::lose_removal_answers(&n.config.public_url, gone, u32::MAX);
    }
    let late = remove(c, gone, gone).await.unwrap_err();
    assert!(late.contains("did not commit"), "{late}");
    let mut wrote = others(c, gone);
    wrote.retain(|n| !is_member(n, gone));
    assert!(!wrote.is_empty());
    wrote
}

/// The others elect once a leader on its way out stops; until then it sends them its log and
/// nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_others_elect_when_a_removed_leader_stops_before_its_removal_commits() {
    let (mut c, gone, wrote) = a_leader_on_its_way_out(None).await;
    let leaving = at(&c, gone);
    for n in &wrote {
        assert!(!n.is_peer(gone) && n.is_raft_sender(gone));
        sends_raft(&leaving, n, SYSTEM_GROUP).await.unwrap();
        let vote = leaving.system.metrics().vote;
        for rpc in [a_vote(vote), a_snapshot(&leaving, vote)] {
            let refused = sends(&leaving, n, SYSTEM_GROUP, rpc).await.unwrap_err();
            assert!(refused.message.contains("leaving the cluster"), "{refused}");
        }
        let wake = calimero_log::quiet::WakeNotice { leader: gone };
        let wake = calimero_log::RpcRequest::Wake(wake);
        let batch = json!({
            "target": n.config.node_id,
            "items": [{ "group": SYSTEM_GROUP, "rpc": to_value(wake).unwrap() }],
        });
        let answers = leaving
            .peer_post(&n.config.public_url, "internal/raft-batch", &batch)
            .await
            .unwrap();
        assert!(!answers.to_string().contains("Error"), "{answers}");
        let refused = sends_raft(&leaving, n, SYSTEM_GROUP + 1).await.unwrap_err();
        assert!(refused.message.contains("leaving the cluster"), "{refused}");
        let alive = calimero_log::quiet::AliveNotice {
            from: gone,
            started: 1,
        };
        let alive = calimero_log::RpcRequest::Alive(alive);
        let refused = sends(&leaving, n, calimero_log::quiet::ALIVE_GROUP, alive).await;
        assert_eq!(refused.unwrap_err().status, 403);
        let post = leaving
            .peer_post(&n.config.public_url, "internal/system/index", &json!({}))
            .await;
        let refused: ApiError = post.unwrap_err().downcast().unwrap();
        assert_eq!(refused.status, 403, "{refused}");
    }
    drop((leaving, wrote));
    c.stop(gone as usize - 1).await;
    goes_on_without(&c, gone).await;
}

/// A node that is out of the cluster refuses writes and signed-in requests at once, so the caller
/// can try another node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_leader_refuses_requests_at_once() {
    let (c, gone) = three_voters_and_a_learner().await;
    let (alice, _pk) =
        signed_up(&c, others(&c, gone)[0].config.node_id as usize - 1, "alice").await;
    let there = c.client(gone as usize - 1);
    there.use_session(alice.session().await.unwrap()).await;
    let _me = there.auth().me().await.unwrap();
    remove(&c, gone, gone).await.unwrap();
    refuses_a_write_at_once(&c, gone).await;
    let refused = there.auth().me().await.unwrap_err();
    assert_eq!(refused.code(), Some("NODE_REMOVED"), "{refused}");
}

/// So does one that goes on leading, as it hears nothing from the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_on_its_way_out_that_hears_nothing_refuses_writes_at_once() {
    let (c, gone, _) = a_leader_on_its_way_out(None).await;
    // It hears nothing from the others, answers included, so it goes on leading.
    testing::silence_raft(&at(&c, gone).config.public_url, SYSTEM_GROUP, true);
    let hold = |hold| {
        for n in others(&c, gone) {
            testing::hold_raft_from(&n.config.public_url, gone, hold);
        }
    };
    hold(true);
    goes_on_without(&c, gone).await;
    assert!(at(&c, gone).system.status().is_leader, "it leads no more");
    refuses_a_write_at_once(&c, gone).await;
    hold(false);
    testing::silence_raft(&at(&c, gone).config.public_url, SYSTEM_GROUP, false);
}

/// A removed node counts itself as no leader of the system group, though its own Raft core heard of
/// no other: not in its metrics, its list of groups, its status or its health. It backs up nothing,
/// though it still leads an organization's group and an app's by their Raft cores.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_leader_counts_itself_as_no_leader() {
    let (c, gone) = three_voters_and_a_learner().await;
    let old = at(&c, gone);
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    tenant_leaders_back_up(&nodes(&c)).await;
    let org = org_led_by(&c, &alice, gone).await;
    let app = app_led_by(&c, &alice, &org, gone).await;
    let backed_up = old.backup().await.unwrap().backed_up;
    let tenant = calimero_node::backup::tenant_subject(&org);
    assert!(
        backed_up.contains(&tenant) && backed_up.contains(&app),
        "{backed_up:?}"
    );

    let groups = [
        SYSTEM_GROUP,
        old.tenant_status(&org).unwrap().group,
        old.hosted(&app).unwrap().id(),
    ];
    let cut_off = |cut| {
        for group in groups {
            testing::silence_raft(&old.config.public_url, group, cut);
        }
        for n in others(&c, gone) {
            testing::hold_raft_from(&n.config.public_url, gone, cut);
        }
    };
    cut_off(true);
    let next = harness::poll::found(harness::poll::EVENTUALLY, "the others elect", || {
        let mut left = others(&c, gone).into_iter();
        left.find(|n| n.system.status().is_leader)
    })
    .await;
    // An app keeps a node from being removed until it has moved off it.
    let app_leads = harness::poll::found(harness::poll::EVENTUALLY, "the others lead it", || {
        let leads = |n: &Arc<Node>| n.hosted(&app).is_some_and(|g| g.status().is_leader);
        others(&c, gone).into_iter().find(leads)
    })
    .await;
    // A node that still takes the old leader for the leader asks it, which cannot confirm it leads.
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "all know the new leaders",
        || {
            let known = |s: calimero_log::Status| s.leader.is_some_and(|l| l != gone);
            let on = |n: &Arc<Node>| {
                let app = n.hosted(&app).map(|g| g.status());
                [Some(n.system.status()), n.tenant_status(&org), app]
            };
            let states: Vec<_> = others(&c, gone).iter().flat_map(on).flatten().collect();
            let all = states.iter().cloned().all(known);
            std::future::ready(if all { Ok(()) } else { Err(states) })
        },
    )
    .await;
    let left: Vec<u64> = (others(&c, gone).iter().map(|n| n.config.node_id)).collect();
    let _moved = ops_at(&c, app_leads.config.node_id as usize - 1)
        .await
        .ops()
        .set_replicas(&app, left, Some(&harness::operator_sign))
        .await
        .unwrap();
    remove(&c, next.config.node_id, gone).await.unwrap();
    goes_on_without(&c, gone).await;
    let ops = ops_at(&c, gone as usize - 1).await;
    let health = async || -> Value {
        let answer = reqwest::get(format!("{}health", old.config.public_url)).await;
        answer.unwrap().json().await.unwrap()
    };
    let asked = std::time::Instant::now();
    while !health().await["systemLeader"].is_null() {
        assert!(
            asked.elapsed() < harness::poll::EVENTUALLY,
            "it names a leader"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert!(old.system.status().is_leader, "its Raft core leads no more");
    assert!(old.tenant_status(&org).unwrap().is_leader);
    assert!(old.hosted(&app).unwrap().status().is_leader);
    let metrics = ops.ops().metrics().await.unwrap();
    assert!(
        metrics.contains("\ncalimero_system_leader 0\n"),
        "{metrics}"
    );
    let raft = "calimero_group_leader{group=\"system\"} ";
    let leads = metrics.lines().find_map(|l| l.strip_prefix(raft));
    assert_eq!(leads, Some("0"));
    assert_eq!(waiting_removals(&c, gone).await, [0_u64; 0]);
    let groups = ops.ops().groups(None, None).await.unwrap();
    let root = groups.items.iter().find(|g| g.family == "root").unwrap();
    assert_ne!(root.role, "leader");
    let status = ops.ops().status(None, None).await.unwrap();
    assert!(!status.system.is_leader, "{:?}", status.system);
    let report = old.backup().await.unwrap();
    assert_eq!(report.backed_up, [""; 0]);
    assert_eq!(report.skipped, [""; 0], "it took a group for its own");

    let next = others(&c, gone);
    let next = next.iter().find(|n| n.system.status().is_leader).unwrap();
    let backed_up = next.backup().await.unwrap().backed_up;
    assert!(backed_up.contains(&"system".to_owned()), "{backed_up:?}");
    cut_off(false);
}

/// A new organization whose group node `id` leads.
async fn org_led_by(c: &Cluster, alice: &Client, id: u64) -> String {
    let nodes = others(c, 0);
    for i in 0..20 {
        let name = format!("Org {i}");
        let org = alice.orgs().create(&name, None, None).await.unwrap().org_id;
        let leads = |n: &Arc<Node>| n.tenant_status(&org).is_some_and(|s| s.is_leader);
        let leader = harness::poll::found(harness::poll::EVENTUALLY, "it has a leader", || {
            nodes.iter().find(|n| leads(n))
        })
        .await;
        if leader.config.node_id == id {
            return org;
        }
    }
    panic!("no organization led by node {id}");
}

/// A new app in `org` whose group node `id` leads.
async fn app_led_by(c: &Cluster, alice: &Client, org: &str, id: u64) -> String {
    for i in 0..8 {
        let options = json!({ "org": org });
        let (app, _) = deploy(alice, &format!("kv {i}"), harness::kv_wasm(), options).await;
        let leader = harness::poll::found(harness::poll::EVENTUALLY, "it has a leader", || {
            c.app_leader(&app)
        })
        .await;
        if leader as u64 + 1 == id {
            return app;
        }
    }
    panic!("no app led by node {id}");
}

/// A node to remove: its part in the system group, whether the `--peers` of the others name it, and
/// whether it is down meanwhile.
#[derive(Clone, Copy, Debug)]
struct Leaves {
    voter: bool,
    listed: bool,
    down: bool,
}

/// A removed node sends every client to another node, whichever way it can learn of its removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_follower_refuses_every_request() {
    for (listed, down) in [(false, false), (true, false), (false, true)] {
        refuses_every_request(Leaves {
            voter: true,
            listed,
            down,
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_learner_refuses_every_request() {
    for (listed, down) in [(false, false), (true, false), (false, true)] {
        refuses_every_request(Leaves {
            voter: false,
            listed,
            down,
        })
        .await;
    }
}

async fn refuses_every_request(case: Leaves) {
    let (mut c, mut leader) = three_voters_and_a_learner().await;
    let gone = if case.voter { leader % 3 + 1 } else { 4 };
    if case.listed {
        for i in (0..4).filter(|i| *i != gone as usize - 1) {
            c.restart(i).await;
            leader = leads_with(&c, 3, 1).await;
        }
    }
    let (alice, mut passkey) = signed_up(&c, leader as usize - 1, "alice").await;
    let session = alice.session().await.unwrap();
    let key = typed(json!({ "label": "ci" }));
    let key = alice.auth().apikey_create(key, Some(&mut passkey)).await;
    let key = key.unwrap().key;
    drain(&c, leader, gone).await;
    if case.down {
        c.stop(gone as usize - 1).await;
    }
    remove(&c, leader, gone).await.unwrap();
    if case.down {
        c.start_again(gone as usize - 1).await;
    }

    let signed_out = c.client(gone as usize - 1);
    let by_session = c.client(gone as usize - 1);
    by_session
        .use_session(without_refresh(session.clone()))
        .await;
    let by_key = c.client(gone as usize - 1);
    by_key.use_api_key(&key).await;
    let ops = ops_at(&c, gone as usize - 1).await;
    let code = async |client: &Client, method: Method, path: &str, body: Value| {
        let mut req = Request::new(method.clone(), path);
        if method != Method::GET {
            req = req.json(body);
        }
        let refused = client.transport().json(req).await.err();
        refused.map_or("served".to_owned(), |e| e.to_string())
    };
    let public_view = "apps/any/public/get";
    let asked = std::time::Instant::now();
    loop {
        let answer = code(&signed_out, Method::GET, public_view, Value::Null).await;
        if answer.contains("NODE_REMOVED") {
            break;
        }
        assert!(
            asked.elapsed() < Duration::from_secs(30),
            "{case:?}: {answer}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let refresh = json!({ "refreshToken": session.refresh_token });
    let post = Method::POST;
    let get = Method::GET;
    let requests = [
        (&signed_out, post.clone(), "auth/refresh", refresh),
        (
            &signed_out,
            post.clone(),
            "auth/passkey/login/begin",
            json!({}),
        ),
        (
            &signed_out,
            post.clone(),
            "auth/passkey/register/begin",
            json!({ "name": "bob" }),
        ),
        (&signed_out, post.clone(), "apps/any/views", json!({})),
        (&by_session, get.clone(), "auth/me", Value::Null),
        (&by_key, get.clone(), "auth/me", Value::Null),
        (&by_session, post.clone(), "apps/any/methods/set", json!({})),
        (&by_session, post.clone(), "apps/any/views", json!({})),
        (&by_session, get.clone(), "apps/any/events", Value::Null),
        (&by_session, post.clone(), "bundles", json!({})),
        (&by_session, post.clone(), "orgs", json!({ "name": "acme" })),
        (
            &by_session,
            post.clone(),
            "orgs/acme/teams",
            json!({ "name": "a" }),
        ),
        (
            &ops,
            Method::DELETE,
            "ops/nodes/99",
            json!({ "operatorProof": proof_body(&c, 99) }),
        ),
    ];
    for (client, method, path, body) in requests {
        let answer = code(client, method, path, body).await;
        assert!(answer.contains("NODE_REMOVED"), "{case:?} {path}: {answer}");
    }
    refuses_a_write_at_once(&c, gone).await;
    let health = reqwest::get(format!("{}health", c.urls[gone as usize - 1])).await;
    assert!(health.unwrap().status().is_success());

    let rest = others(&c, gone);
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "no session group sends to it",
        || {
            (0..4).all(|k| {
                let mut copies = rest.iter().filter_map(|n| n.session_replica(k));
                copies.any(|g| {
                    let st = g.status();
                    st.is_leader && !st.learners.contains(&gone) && !st.voters.contains(&gone)
                })
            })
        },
    )
    .await;
}

/// A struck node that groups still vote on refuses clients, and serves what its peers send it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_struck_node_serves_its_peers_until_it_has_left() {
    let (c, leader) = three_voters_and_a_learner().await;
    let gone = leader % 3 + 1;
    testing::hold_placed_voters(&c.name, true);
    let _ = strike(&c, leader, gone).await;
    let there = c.client(gone as usize - 1);
    let begin = "auth/passkey/login/begin";
    let asked = std::time::Instant::now();
    loop {
        let begun = there
            .transport()
            .json(Request::new(Method::POST, begin).json(json!({})))
            .await;
        if begun.is_err_and(|e| e.code() == Some("NODE_REMOVED")) {
            break;
        }
        assert!(asked.elapsed() < Duration::from_secs(10), "it served");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let lead = at(&c, leader);
    let url = &c.urls[gone as usize - 1];
    let _begun = lead.peer_post(url, begin, &json!({})).await.unwrap();
    testing::hold_placed_voters(&c.name, false);
    goes_on_without(&c, gone).await;
}

/// A struck node asks for what a peer passed on again while it cannot catch up with root, which
/// registered that peer, and while it cannot attest the peer. A client is sent to another node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_struck_node_asks_again_until_it_knows_who_passed_a_request_on() {
    let mut c = Cluster::start_dense(3).await;
    let leader = leads_with(&c, 3, 0).await;
    settled(&c, 0).await;
    let gone = if leader == 2 { 3 } else { 2 };
    let there = gone as usize - 1;
    let (struck, url) = (at(&c, gone), c.urls[there].clone());
    testing::hold_placed_voters(&c.name, true);
    let _signed = strike(&c, leader, gone).await;
    harness::poll::until(harness::poll::EVENTUALLY, "it knows", || {
        struck.sys(|s| s.fleet.removed_nodes.contains(&gone))
    })
    .await;

    testing::hold_raft(&url, SYSTEM_GROUP, true);
    let new = c.join().await;
    let id = new as u64 + 1;
    let channel = as_node(&c, new, there);
    let begin = || {
        let begin = reqwest::Client::new().post(format!("{url}auth/passkey/login/begin"));
        begin.json(&json!({}))
    };
    let pass_on = || passed_on(&c, &channel, begin(), id);
    let behind = pass_on().await;
    assert!(!struck.is_peer(id), "still behind");
    assert!(asks_again(&behind), "{behind:?}");
    assert_eq!(code(behind).await, "UNAVAILABLE");
    let clients = channel.execute(begin().build().unwrap()).await.unwrap();
    assert_eq!(code(clients).await, "NODE_REMOVED");

    testing::busy_attestation(&c.urls[new], true);
    testing::hold_raft(&url, SYSTEM_GROUP, false);
    harness::poll::until(harness::poll::EVENTUALLY, "it has caught up", || {
        struck.is_peer(id)
    })
    .await;
    let unattested = pass_on().await;
    assert!(asks_again(&unattested), "{unattested:?}");
    assert_eq!(code(unattested).await, "UNAVAILABLE");

    testing::busy_attestation(&c.urls[new], false);
    let _begun = served(pass_on).await;
    testing::hold_placed_voters(&c.name, false);
}

/// A node of the cluster is served an app's data, and refused it once it was removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_node_is_refused_an_apps_data() {
    let mut c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let account = wire(alice.auth().me().await.unwrap())["accountId"].clone();
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let there = c.join().await;
    let (leader, gone) = (leads_with(&c, 3, 1).await, there as u64 + 1);
    let caller = Caller::Account {
        account: account.as_str().unwrap().to_owned(),
    };
    let view = ViewRequest {
        strong: false,
        ..ViewRequest::new(app, "get".into(), json!({ "key": "k" }), caller)
    };
    let channels = [0, 1, 2].map(|to| as_node(&c, there, to));
    let ask = |to: usize| {
        let url = format!("{}internal/view", c.urls[to]);
        let request = reqwest::Client::new().post(url).json(&view);
        passed_on(&c, &channels[to], request, gone)
    };
    for to in 0..3 {
        let _read = served(|| ask(to)).await;
    }
    remove(&c, leader, gone).await.unwrap();
    goes_on_without(&c, gone).await;
    for to in 0..3 {
        let refused = ask(to).await;
        assert_eq!(refused.status(), 403);
        assert_eq!(code(refused).await, "CALLER_REMOVED");
    }
}

/// The code of the refusal `answer`.
async fn code(answer: reqwest::Response) -> String {
    let v: Value = answer.json().await.unwrap();
    v["error"].as_str().unwrap_or_default().to_owned()
}

/// A node believes a peer that it was removed only when the peer is further in the system log, and
/// only until it is sent more of that log: it may have been registered again since.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_told_by_a_peer_behind_it_that_it_was_removed_goes_on() {
    let c = Cluster::start_dense(1).await;
    let node = at(&c, 1);
    let begins = async || {
        let begin = Request::new(Method::POST, "auth/passkey/login/begin").json(json!({}));
        let begun = c.client(0).transport().json(begin).await;
        begun.map(drop).map_err(|e| e.code().map(str::to_owned))
    };
    testing::tell_removed(&node, StatusCode::FORBIDDEN, node.system.applied());
    testing::tell_removed(&node, StatusCode::SERVICE_UNAVAILABLE, u64::MAX);
    begins().await.unwrap();
    // Again while the node's own passes write to the system log.
    let asked = std::time::Instant::now();
    loop {
        testing::tell_removed(&node, StatusCode::FORBIDDEN, u64::MAX);
        if begins().await == Err(Some("NODE_REMOVED".to_owned())) {
            break;
        }
        assert!(asked.elapsed() < Duration::from_secs(10), "it served");
    }
    let entry = SystemCmd::MarkGroupsFormed { groups: vec![] };
    let entry = calimero_control_plane::system::encode_cmd(&entry).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let _sent = node.system.write(entry, deadline).await.unwrap();
    begins().await.unwrap();
}

/// The operator's signature for a removal of `id`, as a request carries it.
fn proof_body(c: &Cluster, id: u64) -> Value {
    let signed = proof(c, id);
    json!({ "nonce": signed["nonce"], "signature": signed["signature"] })
}

async fn refuses_a_write_at_once(c: &Cluster, gone: u64) {
    let node = at(c, gone);
    let id = others(c, gone)[0].config.node_id;
    let proof = proof(c, id);
    let asked = std::time::Instant::now();
    let refused = node
        .sys_write(&SystemCmd::DrainNode {
            id,
            before_moves: false,
            proof,
        })
        .await;
    let took = asked.elapsed();
    let refused = refused.unwrap_err();
    let told = (refused.status, refused.code.as_str());
    assert_eq!(told, (503, "NODE_REMOVED"), "{refused} after {took:?}");
    assert!(took < Duration::from_secs(1), "{refused} after {took:?}");
}

/// A node whose removal the next leader takes back is a member and takes writes again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_whose_removal_is_taken_back_takes_writes_again() {
    let (c, gone) = three_voters_and_a_learner().await;
    let rest = others(&c, gone);
    hold_removals(&c, true);
    for n in &rest {
        testing::hold_settling(&n.config.public_url, SYSTEM_GROUP, true);
    }
    let late = remove(&c, gone, gone).await.unwrap_err();
    assert!(late.contains("did not commit"), "{late}");
    refuses_a_write_at_once(&c, gone).await;
    for n in &rest {
        testing::silence_raft(&n.config.public_url, SYSTEM_GROUP, true);
    }
    harness::poll::until(harness::poll::EVENTUALLY, "no voter follows it", || {
        let mut voters = rest.iter().filter(|n| n.config.node_id != 4);
        voters.all(|n| n.system.status().leader.is_none())
    })
    .await;
    let old = at(&c, gone);
    testing::silence_raft(&old.config.public_url, SYSTEM_GROUP, true);
    for n in &rest {
        testing::silence_raft(&n.config.public_url, SYSTEM_GROUP, false);
    }
    // Asked for at once: the old leader still sends its heartbeats.
    // A voter the hold kept the removal's first entry from gets no vote.
    let voters = rest.iter().filter(|n| n.config.node_id != 4);
    let next = voters.max_by_key(|n| n.system.status().last_log).unwrap();
    next.system.raft().trigger().elect(false).await.unwrap();
    harness::poll::until(harness::poll::EVENTUALLY, "another node leads", || {
        rest.iter().any(|n| n.system.status().is_leader)
    })
    .await;
    testing::silence_raft(&old.config.public_url, SYSTEM_GROUP, false);
    harness::poll::until(harness::poll::EVENTUALLY, "it is a member again", || {
        is_member(&old, gone) && !old.system.status().is_leader
    })
    .await;
    let proof = proof(&c, 4);
    let drain = SystemCmd::DrainNode {
        id: 4,
        before_moves: false,
        proof,
    };
    let _ = old.sys_write(&drain).await.unwrap();
}

/// Only the leader a node follows sends it its log on its way out; of one it follows no more, it
/// answers an append by a lesser vote with its own, and takes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_on_its_way_out_is_refused_once_it_is_not_followed() {
    let (c, gone, wrote) = a_leader_on_its_way_out(None).await;
    let leaving = at(&c, gone);
    let led_by = leaving.system.metrics().vote;
    let n = stands_for_election(&c, gone, &wrote).await;
    hears_only(&c, n, gone, true);
    // It stands for no other election meanwhile.
    n.system.raft().runtime_config().elect(false);
    testing::silence_raft(&n.config.public_url, SYSTEM_GROUP, false);
    assert!(n.is_raft_sender(gone));
    let holds = || {
        let m = n.system.metrics();
        let committed = (m.cluster_committed, m.local_committed);
        (
            m.last_log_index,
            committed,
            m.membership_config,
            m.current_leader,
        )
    };
    let before = holds();

    let last = n.system.metrics().last_log_index.unwrap();
    assert!(noted_committed(n) < Some(last));
    let term = n.system.metrics().current_term;
    let of_term = |term| {
        let mut vote = led_by;
        vote.leader_id.term = term;
        vote
    };
    // Of the same term, the vote of the node with the higher id is the greater one.
    assert!(gone < n.config.node_id);
    for (route, vote, entries) in [
        ("internal/raft", led_by, 1),
        ("internal/raft-batch", led_by, 0),
        ("internal/raft", of_term(term), 0),
        ("internal/raft", led_by, 0),
    ] {
        let append = an_append(vote, last, entries);
        let answer = answers_raft(&leaving, n, route, append).await.unwrap();
        let term = n.system.metrics().current_term;
        assert!(term > led_by.leader_id.term);
        let newer = &answer["Append"]["Err"]["HigherVote"]["leader_id"]["term"];
        assert_eq!(newer, term, "{route}: {answer}");
        assert_eq!(holds(), before, "{route}");
    }

    let wake = calimero_log::quiet::WakeNotice { leader: gone };
    let refused = || {
        [
            an_append(of_term(term + 1), last, 0),
            a_vote(led_by),
            a_vote(of_term(term + 1)),
            a_snapshot(n, led_by),
            a_snapshot(n, of_term(term + 1)),
            calimero_log::RpcRequest::Wake(wake),
        ]
    };
    for rpc in refused() {
        let what = format!("{rpc:?}");
        let answer = answers_raft(&leaving, n, "internal/raft", rpc).await;
        let answer = answer.map_err(|e| e.message).unwrap_err();
        assert!(answer.contains("leaving the cluster"), "{what}: {answer}");
    }
    for rpc in refused() {
        if !matches!(rpc, calimero_log::RpcRequest::Append(_)) {
            continue;
        }
        let answer = answers_raft(&leaving, n, "internal/raft-batch", rpc).await;
        let answer = answer.unwrap().to_string();
        assert!(answer.contains("leaving the cluster"), "{answer}");
    }
    let answer = sends(&leaving, n, SYSTEM_GROUP + 1, an_append(led_by, last, 0)).await;
    let answer = answer.unwrap_err();
    assert!(answer.message.contains("leaving the cluster"), "{answer}");
    assert_eq!(holds(), before);
    hears_only(&c, n, gone, false);
    for n in others(&c, gone) {
        testing::silence_raft(&n.config.public_url, SYSTEM_GROUP, false);
    }
}

/// The highest index `n` was told is committed.
fn noted_committed(n: &Node) -> Option<u64> {
    n.system.metrics().cluster_committed.map(|id| id.index)
}

/// A leader on its way out still tells the nodes that follow it what is committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_followed_leader_on_its_way_out_moves_the_commit_index() {
    let (c, gone, wrote) = a_leader_on_its_way_out(None).await;
    let leaving = at(&c, gone);
    let n = &wrote[0];
    let last = n.system.metrics().last_log_index.unwrap();
    assert!(noted_committed(n) < Some(last) && !n.is_peer(gone));
    assert_eq!(waiting_removals(&c, gone).await, [gone]);
    let append = an_append(leaving.system.metrics().vote, last, 0);
    let answer = answers_raft(&leaving, n, "internal/raft", append)
        .await
        .unwrap();
    assert!(answer["Append"]["Ok"].is_object(), "{answer}");
    harness::poll::until(harness::poll::EVENTUALLY, "it notes the index", || {
        noted_committed(n) == Some(last)
    })
    .await;
}

/// Have `n` refuse the Raft messages of every node but `from` while `only`.
fn hears_only(c: &Cluster, n: &Node, from: u64, only: bool) {
    for other in others(c, from) {
        if other.config.node_id != n.config.node_id {
            testing::hold_raft_from(&n.config.public_url, other.config.node_id, only);
        }
    }
}

/// Silence the nodes but `gone` until one of `wrote` stands for election; answers that one.
async fn stands_for_election<'a>(c: &Cluster, gone: u64, wrote: &'a [Arc<Node>]) -> &'a Arc<Node> {
    let term = at(c, gone).system.metrics().current_term;
    for n in others(c, gone) {
        testing::silence_raft(&n.config.public_url, SYSTEM_GROUP, true);
    }
    let stands = || {
        let mut wrote = wrote.iter();
        wrote.find(|n| {
            let st = n.system.status();
            st.leader.is_none() && st.term > term
        })
    };
    harness::poll::until(harness::poll::EVENTUALLY, "a node stands", || {
        stands().is_some()
    })
    .await;
    stands().unwrap()
}

/// A leader on its way out leads no more once a node answers it with a newer term, and the others
/// elect; a voter that had not taken the removal gets it from the next leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_on_its_way_out_steps_down_for_a_newer_term() {
    let (c, gone) = three_voters_and_a_learner().await;
    let voters = at(&c, gone).system.status().voters;
    let mut behind = others(&c, gone);
    behind.retain(|n| voters.contains(&n.config.node_id));
    let behind = behind.pop().unwrap();
    testing::hold_raft(&behind.config.public_url, SYSTEM_GROUP, true);
    let wrote = leaves_its_removal_open(&c, gone).await;
    assert!(is_member(&behind, gone));
    let n = stands_for_election(&c, gone, &wrote).await;
    // Its vote would elect another node, and the old leader is told nothing once its removal commits.
    hears_only(&c, n, gone, true);
    testing::silence_raft(&n.config.public_url, SYSTEM_GROUP, false);
    let old = at(&c, gone);
    harness::poll::until(harness::poll::EVENTUALLY, "it leads no more", || {
        !old.system.status().is_leader
    })
    .await;
    hears_only(&c, n, gone, false);
    refuses_a_write_at_once(&c, gone).await;
    for n in others(&c, gone) {
        testing::silence_raft(&n.config.public_url, SYSTEM_GROUP, false);
    }
    goes_on_without(&c, gone).await;
    refuses_a_write_at_once(&c, gone).await;
}

/// Two voters are left, and one of them hears nothing for a while right after it wrote the
/// leader's removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_is_removed_though_one_of_two_voters_left_is_cut_off_once() {
    let c = Cluster::start_dense(3).await;
    let gone = leads_with(&c, 3, 0).await;
    let old = at(&c, gone);
    let rest = others(&c, gone);
    let cut = &rest[0];
    testing::lose_removal_answers(&cut.config.public_url, gone, u32::MAX);
    let cut_off = async {
        harness::poll::until(harness::poll::EVENTUALLY, "it wrote the removal", || {
            !is_member(cut, gone)
        })
        .await;
        testing::silence_raft(&cut.config.public_url, SYSTEM_GROUP, true);
        testing::lose_removal_answers(&cut.config.public_url, gone, 0);
        let term = old.system.metrics().current_term;
        harness::poll::until(harness::poll::EVENTUALLY, "it stands for election", || {
            cut.system.metrics().current_term > term
        })
        .await;
        testing::silence_raft(&cut.config.public_url, SYSTEM_GROUP, false);
    };
    let (_asked, ()) = tokio::join!(remove(&c, gone, gone), cut_off);
    goes_on_without(&c, gone).await;
    refuses_a_write_at_once(&c, gone).await;
    let leader = leads_with(&c, 2, 0).await;
    remove(&c, leader, gone).await.unwrap();
}

/// A leader on its way out that starts again stands for no election the others take: they elect.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_others_elect_when_a_removed_leader_starts_again_before_its_removal_commits() {
    let (mut c, gone, wrote) = a_leader_on_its_way_out(None).await;
    drop(wrote);
    c.restart(gone as usize - 1).await;
    goes_on_without(&c, gone).await;
}

/// Stop the node `config` names and start it again with `config`.
async fn restart_as(c: &mut Cluster, config: calimero_node::Config) {
    let i = config.node_id as usize - 1;
    c.stop(i).await;
    let mut started = run(config.clone()).await;
    for _ in 0..100 {
        if started.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        started = run(config.clone()).await;
    }
    c.nodes[i] = Some(started.unwrap());
}

/// Wait until `to` takes a system group message from `from`.
async fn takes_raft_from(to: &Node, from: &Node) {
    let mut sent = sends_raft(from, to, SYSTEM_GROUP).await;
    for _ in 0..50 {
        if sent.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        sent = sends_raft(from, to, SYSTEM_GROUP).await;
    }
    sent.unwrap();
}

/// A restarted follower attests the leader at its address in the committed membership.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_follower_takes_the_log_of_a_leader_on_its_way_out() {
    let (mut c, gone, wrote) = a_leader_on_its_way_out(None).await;
    let mut config = wrote[0].config.clone();
    let follower = config.node_id;
    let _leader = config.peers.remove(&gone);
    config.bootstrap = false;
    drop(wrote);
    restart_as(&mut c, config).await;
    let (leaving, back) = (at(&c, gone), at(&c, follower));
    takes_raft_from(&back, &leaving).await;
    assert!(
        !is_member(&back, gone),
        "its newest membership leaves it out"
    );
}

/// A leader's removal is done once it is committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_that_is_written_and_not_committed_is_not_done() {
    let (c, gone, _wrote) = a_leader_on_its_way_out(Some(BEFORE_REPEATED_REMOVALS)).await;
    assert!(!is_member(&at(&c, gone), gone));
    let refused = remove(&c, gone, gone).await.unwrap_err();
    assert!(refused.contains("NODE_REMOVED"), "{refused}");
}

fn a_vote(vote: calimero_log::types::Vote) -> calimero_log::RpcRequest {
    serde_json::from_value(json!({ "Vote": { "vote": vote, "last_log_id": null } })).unwrap()
}

/// An append by `vote` of `entries` entries after `last`, which says that all of them committed.
fn an_append(vote: calimero_log::types::Vote, last: u64, entries: u64) -> calimero_log::RpcRequest {
    let id = |index| json!({ "leader_id": vote.leader_id, "index": index });
    let blank = |i| json!({ "log_id": id(last + i), "payload": "Blank" });
    let entries: Vec<_> = (1..=entries).map(blank).collect();
    let commit = id(last + entries.len() as u64);
    let append = json!({
        "vote": vote, "prev_log_id": id(last), "entries": entries, "leader_commit": commit,
    });
    serde_json::from_value(json!({ "Append": append })).unwrap()
}

/// A snapshot's first piece by `vote`, with the membership `of` has.
fn a_snapshot(of: &Node, vote: calimero_log::types::Vote) -> calimero_log::RpcRequest {
    calimero_log::RpcRequest::Snapshot(calimero_log::network::SnapshotChunk {
        vote,
        meta: calimero_log::types::SnapshotMeta {
            last_log_id: None,
            last_membership: (*of.system.metrics().membership_config).clone(),
        },
        id: String::new(),
        offset: 0,
        data: Vec::new().into(),
        done: false,
    })
}

/// What `to` answers a system group message of `from`, alone or as a batch of one.
async fn answers_raft(
    from: &Node,
    to: &Node,
    route: &str,
    rpc: calimero_log::RpcRequest,
) -> Result<Value, ApiError> {
    let mut body = json!({ "group": SYSTEM_GROUP, "rpc": to_value(rpc).unwrap() });
    if route.ends_with("batch") {
        body = json!({ "items": [body] });
    }
    body["target"] = json!(to.config.node_id);
    let answer = from.peer_post(&to.config.public_url, route, &body).await;
    let answer = answer.map_err(|e| e.downcast::<ApiError>().unwrap())?;
    Ok(answer.get(0).unwrap_or(&answer).clone())
}

/// A voter change keeps every learner, so a learner's removal takes it out as one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_learner_leaves_the_system_group() {
    let (c, leader) = three_voters_and_a_learner().await;
    let learner = at(&c, leader).system.status().learners[0];
    remove(&c, leader, learner).await.unwrap();
    goes_on_without(&c, learner).await;
    let refused = remove(&c, leader, 99).await.unwrap_err();
    assert!(refused.contains("no such node"), "{refused}");
}

/// The leader was about to add the node when its removal was written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_removed_while_the_leader_admits_it_stays_out() {
    let (c, leader) = three_voters_and_a_learner().await;
    let lead = at(&c, leader);
    hold_removals(&c, true);
    remove(&c, leader, 4).await.unwrap();
    park_removals(&c, RemovalStep::Admitting);
    register(&c, leader, 4).await;
    let _ = a_removal_parks(&c).await;
    remove(&c, leader, 4).await.unwrap();
    release_removals(&c);
    // Long enough for the change it would have made.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!is_member(&lead, 4));
}

/// The operator's signature for a removal of `id`.
pub(super) fn proof(c: &Cluster, id: u64) -> serde_json::Value {
    let args = json!({ "id": id });
    let statement =
        calimero_control_plane::proof::Statement::new("cluster", "__remove_node", &args);
    let signature = harness::operator_sign(&statement.operator_message(&c.name));
    let signature = hex::encode(signature);
    to_value(calimero_control_plane::proof::OperatorProof {
        statement,
        signature,
    })
    .unwrap()
}

async fn start_draining(c: &Cluster, leader: u64, id: u64) {
    let proof = proof(c, id);
    let drain = SystemCmd::DrainNode {
        id,
        before_moves: false,
        proof,
    };
    let _drained = at(c, leader).sys_write(&drain).await.unwrap();
}

pub(super) async fn drain(c: &Cluster, leader: u64, id: u64) {
    start_draining(c, leader, id).await;
    let node = at(c, leader);
    harness::poll::until(harness::poll::EVENTUALLY, "no group votes on it", || {
        node.family_groups_voting_on(id).is_empty()
    })
    .await;
}

/// Keep every node from finishing removals unasked, until `hold` is `false`.
fn hold_removals(c: &Cluster, hold: bool) {
    for url in &c.urls {
        testing::hold_removals(url, hold);
    }
}

/// Wait until every node that runs applied the strike of `id`.
async fn struck_everywhere(c: &Cluster, id: u64) {
    let nodes = others(c, 0);
    let struck = |n: &Arc<Node>| n.sys(|s| s.fleet.removed_nodes.contains(&id));
    until_or_states(c, "the strike is everywhere", || nodes.iter().all(struck)).await;
}

/// Have the leader's next pass park at `step`, whichever node leads: with the removals held until
/// the leader sees that the learners hold its log, the pass has nothing to wait for before `step`.
/// Answers the node whose pass is parked.
async fn a_pass_parks(c: &Cluster, step: RemovalStep) -> u64 {
    let ready = || {
        let nodes = others(c, 0);
        let lead = nodes.iter().find(|n| n.system.status().is_leader);
        lead.is_some_and(|n| {
            let (st, m) = (n.system.status(), n.system.metrics());
            let holds = |l: &u64| {
                let at = m.replication.as_ref().and_then(|r| r.get(l).cloned());
                at.flatten().map(|at| at.index) >= st.last_log
            };
            st.learners.iter().all(holds)
        })
    };
    until_or_states(c, "the learners hold the leader's log", ready).await;
    park_removals(c, step);
    hold_removals(c, false);
    a_removal_parks(c).await
}

fn park_removals(c: &Cluster, step: RemovalStep) {
    for url in &c.urls {
        testing::park_removal(url, step);
    }
}

/// Wait until a pass or a request is parked; answers its node.
async fn a_removal_parks(c: &Cluster) -> u64 {
    let parked = || c.urls.iter().position(|u| testing::removal_is_parked(u));
    until_or_states(c, "the removal is parked", || parked().is_some()).await;
    parked().unwrap() as u64 + 1
}

fn release_removals(c: &Cluster) {
    for url in &c.urls {
        testing::release_removal(url);
    }
}

/// Strike `id`, drained, from the fleet and leave it in the system group. Answers the signature it
/// used.
pub(super) async fn strike(c: &Cluster, leader: u64, id: u64) -> Value {
    let used = proof(c, id);
    let node = at(c, leader);
    // The cluster version can be raised between the check and the write.
    while let Err(e) = write_strike(&node, id, checked_now(&node), &used).await {
        assert_eq!(e.code, "FLEET_CHANGED", "{e}");
    }
    used
}

/// What a leader's check of the other nodes puts in a strike now.
fn checked_now(node: &Node) -> Option<u64> {
    node.sys(|s| {
        s.cluster_brings(Feature::RepeatedRemovals)
            .then(|| s.fleet.version())
    })
}

async fn write_strike(
    node: &Node,
    id: u64,
    fleet_version: Option<u64>,
    signed: &Value,
) -> Result<(), ApiError> {
    let strike = SystemCmd::RemoveNode {
        id,
        fleet_version,
        proof: signed.clone(),
    };
    node.sys_write(&strike).await.map(|_| ())
}

/// The cluster version that brings `Feature::RepeatedRemovals` is logged on every node.
async fn repeats_removals(c: &Cluster) {
    let nodes = others(c, 0);
    let raised = |n: &Arc<Node>| n.sys(|s| s.cluster_brings(Feature::RepeatedRemovals));
    let asked = std::time::Instant::now();
    while !nodes.iter().all(raised) {
        assert!(asked.elapsed() < Duration::from_secs(60), "not raised");
        for n in &nodes {
            let _pass = n.raise_cluster_version_once().await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A removal asked for again is finished, on a signature of its own.
async fn asked_again(version: Option<&str>) -> (Cluster, u64, u64, Value) {
    let (c, leader) = three_voters_and_a_learner_at(version).await;
    if version.is_none() {
        repeats_removals(&c).await;
    }
    let gone = (1..=3).find(|id| *id != leader).unwrap();
    hold_removals(&c, true);
    drain(&c, leader, gone).await;
    let used = strike(&c, leader, gone).await;
    let mut forged = proof(&c, gone);
    forged["signature"] = json!(hex::encode([0_u8; 64]));
    for (bad, why) in [(&used, "used already"), (&forged, "does not verify")] {
        let refused = ask(&c, leader, gone, bad).await.unwrap_err();
        assert!(refused.contains(why), "{refused}");
        assert!(is_member(&at(&c, leader), gone));
    }
    let signed = proof(&c, gone);
    ask(&c, leader, gone, &signed).await.unwrap();
    goes_on_without(&c, gone).await;
    (c, leader, gone, signed)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_half_done_removal_goes_on_when_asked_again() {
    let (c, leader, gone, signed) = asked_again(None).await;
    register(&c, leader, gone).await;
    let lead = at(&c, leader);
    harness::poll::until(harness::poll::EVENTUALLY, "it is a member again", || {
        is_member(&lead, gone)
    })
    .await;
    let refused = ask(&c, leader, gone, &signed).await.unwrap_err();
    assert!(refused.contains("used already"), "{refused}");
    assert!(lead.sys(|s| s.fleet.nodes.contains_key(&gone)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_half_done_removal_goes_on_below_the_cluster_version_that_repeats_one() {
    let _done = asked_again(Some(BEFORE_REPEATED_REMOVALS)).await;
}

/// A node struck from the fleet that a tenant or session group still votes on stays a member,
/// asked again or not, until none does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_half_done_removal_waits_for_the_groups_that_vote_on_the_node() {
    let (c, leader) = three_voters_and_a_learner().await;
    let gone = (1..=3).find(|id| *id != leader).unwrap();
    let lead = at(&c, leader);
    testing::hold_placed_voters(&c.name, true);
    let _ = strike(&c, leader, gone).await;
    let refused = ask(&c, leader, gone, &proof(&c, gone)).await.unwrap_err();
    assert!(refused.contains("still vote on it"), "{refused}");
    // Several of the leader's passes.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(!lead.family_groups_voting_on(gone).is_empty());
    assert!(is_member(&lead, gone));
    assert_eq!(waiting_removals(&c, leader).await, [gone]);
    testing::hold_placed_voters(&c.name, false);
    goes_on_without(&c, gone).await;
    let now = system_leader(&c).await as u64 + 1;
    assert_eq!(waiting_removals(&c, now).await, [0; 0]);
}

/// The clock of a node struck from the fleet counts for the read lease of each group that still
/// votes on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_struck_node_that_still_votes_counts_for_its_groups_lease() {
    let (c, leader) = three_voters_and_a_learner_with(|cfg| {
        cfg.app_read_lease = None;
        testing::report_clock_source(&cfg.public_url, Some("tsc"));
        testing::ask_clock_sources_every(&cfg.public_url, Duration::ZERO);
    })
    .await;
    let gone = (1..=3).find(|id| *id != leader).unwrap();
    testing::hold_placed_voters(&c.name, true);
    let _ = strike(&c, leader, gone).await;
    struck_everywhere(&c, gone).await;
    let clock = |source| testing::report_clock_source(&at(&c, gone).config.public_url, source);
    let led = |leased: bool| {
        let nodes = others(&c, gone);
        let sessions = (0..4).filter_map(|k| {
            let mut held = nodes.iter().filter_map(|n| n.session_replica(k));
            held.find(|g| g.status().is_leader)
        });
        let led: Vec<_> = sessions.collect();
        assert!(led.iter().all(|g| g.counted_voters().contains(&gone)));
        !led.is_empty() && led.iter().all(|g| g.read_lease() == leased)
    };
    for (source, leased) in [("tsc", true), ("kvm-clock", false), ("tsc", true)] {
        clock(Some(source));
        harness::poll::until(harness::poll::EVENTUALLY, source, || led(leased)).await;
    }
    testing::hold_placed_voters(&c.name, false);
}

/// A node registered again is asked for its clock source again, whenever it last answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_registered_again_is_asked_for_its_clock_again() {
    let (c, leader) = three_voters_and_a_learner_with(|cfg| {
        cfg.app_read_lease = None;
        testing::report_clock_source(&cfg.public_url, Some("tsc"));
        testing::ask_clock_sources_every(&cfg.public_url, Duration::ZERO);
    })
    .await;
    let again = (1..=3).find(|id| *id != leader).unwrap();
    let leased = |on: bool| {
        let held = others(&c, again).into_iter().map(|n| n.session_replica(0));
        let replicas: Option<Vec<_>> = held.collect();
        replicas.is_some_and(|r| r.iter().all(|g| g.read_lease() == on))
    };
    let votes = || at(&c, leader).session_replica(0).unwrap().counted_voters();
    harness::poll::until(harness::poll::EVENTUALLY, "leased", || leased(true)).await;
    assert!(votes().contains(&again));
    // The last question of each node is answered with the clock of before the change.
    let url = at(&c, again).config.public_url.clone();
    let asked = |n: &Arc<Node>| testing::clock_asks(&url, n.config.node_id) > 0;
    testing::hold_clock_answers(&url, true);
    harness::poll::until(harness::poll::EVENTUALLY, "asked", || {
        others(&c, again).iter().all(asked)
    })
    .await;
    for n in others(&c, 0) {
        testing::ask_clock_sources_every(&n.config.public_url, Duration::from_secs(3600));
    }
    testing::report_clock_source(&url, Some("kvm-clock"));
    testing::hold_clock_answers(&url, false);
    tokio::time::sleep(Duration::from_secs(1)).await; // two passes, neither of which asks
    assert!(leased(true));
    register(&c, leader, again).await;
    harness::poll::until(harness::poll::EVENTUALLY, "asked again", || leased(false)).await;
}

/// A node registered again ends its groups' lease before it is asked again, whether its last report
/// is held already or still on the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_registered_again_ends_the_lease_before_it_is_asked_again() {
    let (c, leader) = three_voters_and_a_learner_with(|cfg| {
        cfg.app_read_lease = None;
        testing::report_clock_source(&cfg.public_url, Some("tsc"));
        testing::ask_clock_sources_every(&cfg.public_url, Duration::ZERO);
    })
    .await;
    let again = (1..=3).find(|id| *id != leader).unwrap();
    let (asker, url) = (at(&c, leader), at(&c, again).config.public_url.clone());
    let leased = || asker.session_replica(0).is_some_and(|g| g.read_lease());
    let asks = || testing::clock_asks(&url, leader);
    until(EVENTUALLY, "leased", leased).await;

    // On the way.
    testing::hold_clock_answers(&url, true);
    until(EVENTUALLY, "asked", || asks() == 1).await;
    register(&c, leader, again).await;
    assert_eq!(asks(), 1, "the answer is still on the way");
    testing::let_clock_answers_go(&url);
    until(EVENTUALLY, "the lease ends", || !leased()).await;
    let ended = std::time::Instant::now();
    until(EVENTUALLY, "asked again", || asks() == 2).await;
    // The passes are 500 ms apart: the lease ended with the answer, not with the next pass.
    let before = ended.elapsed();
    assert!(before > Duration::from_millis(250), "{before:?}");

    // Held already.
    testing::hold_clock_answers(&url, false);
    until(EVENTUALLY, "leased", leased).await;
    testing::ask_clock_sources_every(&asker.config.public_url, Duration::from_secs(3600));
    tokio::time::sleep(Duration::from_secs(1)).await; // an ask under way ends
    testing::hold_clock_answers(&url, true);
    assert!(leased());
    register(&c, leader, again).await;
    until(EVENTUALLY, "asked again", || asks() == 1).await;
    assert!(!leased(), "on the report of before");
}

/// A removal is not done, and the node is named, until no session group votes on the node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_is_not_done_while_a_group_took_the_node_meanwhile() {
    let (c, leader) = three_voters_and_a_learner().await;
    let gone = (1..=3).find(|id| *id != leader).unwrap();
    let lead = at(&c, leader);
    drain(&c, leader, gone).await;
    testing::hold_placed_voters(&c.name, true);
    park_removals(&c, RemovalStep::GroupsChecked);
    let signed = proof(&c, gone);
    let request = ask(&c, leader, gone, &signed);
    let meanwhile = async {
        let _ = a_removal_parks(&c).await;
        let groups = others(&c, 0);
        let group = groups.iter().find_map(|n| {
            let g = n.session_replica(0)?;
            g.status().is_leader.then_some(g)
        });
        let group = group.unwrap();
        // Drained, it is still a system member, so the group's leader adds it back as a learner,
        // and a change of voters is refused while that one is not committed.
        harness::poll::until(
            harness::poll::EVENTUALLY,
            "it is the group's learner",
            || {
                let m = group.metrics();
                group.status().learners.contains(&gone)
                    && m.membership_config == m.committed_membership_config
            },
        )
        .await;
        let mut voters: std::collections::BTreeSet<u64> =
            group.status().voters.into_iter().collect();
        let _new = voters.insert(gone);
        let soon = tokio::time::Instant::now() + Duration::from_secs(10);
        group.change_voters(voters, soon).await.unwrap();
        harness::poll::until(harness::poll::EVENTUALLY, "the leader knows", || {
            !lead.family_groups_voting_on(gone).is_empty()
        })
        .await;
        release_removals(&c);
    };
    let (refused, ()) = tokio::join!(request, meanwhile);
    let refused = refused.unwrap_err();
    assert!(refused.contains("still vote on it"), "{refused}");
    assert!(is_member(&lead, gone), "a group votes on it still");
    assert_eq!(waiting_removals(&c, leader).await, [gone]);

    testing::hold_placed_voters(&c.name, false);
    harness::poll::until(harness::poll::EVENTUALLY, "the group moves off it", || {
        lead.family_groups_voting_on(gone).is_empty()
    })
    .await;
    remove(&c, leader, gone).await.unwrap();
    assert_eq!(waiting_removals(&c, leader).await, [0; 0]);
}

/// The nodes whose removal waits, as the metrics of node `id` name them.
async fn waiting_removals(c: &Cluster, id: u64) -> Vec<u64> {
    let ops = ops_at(c, id as usize - 1).await;
    let text = ops.ops().metrics().await.unwrap();
    let series = "calimero_removed_node_still_member{node=\"";
    let named = text.lines().filter_map(|l| l.strip_prefix(series));
    named
        .map(|l| l.split('"').next().unwrap().parse().unwrap())
        .collect()
}

/// A voter struck from the fleet is asked to lead no group by a node that stops.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopping_node_hands_no_lead_to_a_struck_voter() {
    // No election within the test: the lead moves only by being handed on.
    let long = |cfg: &mut calimero_node::Config| {
        cfg.raft.election_min_ms = 20_000;
        cfg.raft.election_max_ms = 21_000;
    };
    let (mut c, leader) = three_voters_and_a_learner_with(long).await;
    // The voter asked first of two that are equal.
    let gone = (1..=3).find(|id| *id != leader).unwrap();
    hold_removals(&c, true);
    drain(&c, leader, gone).await;
    let _ = strike(&c, leader, gone).await;
    struck_everywhere(&c, gone).await;
    assert_eq!(system_leader(&c).await as u64 + 1, leader);
    c.stop(leader as usize - 1).await;
    let next = system_leader(&c).await as u64 + 1;
    hold_removals(&c, false);
    assert_ne!(next, gone);
}

/// Where a removal stops between the strike and the change of the group.
#[derive(Clone, Copy, Debug)]
enum Stop {
    Struck,
    At(RemovalStep),
    /// The change is in the leader's log, and no other node has it.
    Written,
}

/// The next leader finishes a removal that the leader before it brought to `at_step`; that one
/// starts again at once or only after the others are done.
async fn finished_after_the_leader_ends(at_step: Stop, back_at_once: bool) {
    let (mut c, leader) = three_voters_and_a_learner().await;
    let gone = (1..=3).find(|id| *id != leader).unwrap();
    hold_removals(&c, true);
    drain(&c, leader, gone).await;
    let _ = strike(&c, leader, gone).await;
    // Every node knows the strike: the next leader starts from it.
    struck_everywhere(&c, gone).await;
    let leader = match at_step {
        Stop::Struck => system_leader(&c).await as u64 + 1,
        Stop::At(step) => a_pass_parks(&c, step).await,
        Stop::Written => a_pass_parks(&c, RemovalStep::Leaving).await,
    };
    let (lead, nodes) = (at(&c, leader), others(&c, leader));
    if matches!(at_step, Stop::Written) {
        for n in &nodes {
            testing::hold_raft(&n.config.public_url, SYSTEM_GROUP, true);
        }
        release_removals(&c);
        let changing = || {
            let m = lead.system.metrics();
            m.membership_config != m.committed_membership_config
        };
        harness::poll::until(harness::poll::EVENTUALLY, "the change is written", changing).await;
    }
    assert!(nodes.iter().all(|n| is_member(n, gone)), "{at_step:?}");
    drop((lead, nodes));
    c.stop(leader as usize - 1).await;
    hold_removals(&c, false);
    release_removals(&c);
    for url in &c.urls {
        testing::hold_raft(url, SYSTEM_GROUP, false);
    }
    if back_at_once {
        c.start_again(leader as usize - 1).await;
        goes_on_without(&c, gone).await;
    } else {
        goes_on_without(&c, gone).await;
        c.start_again(leader as usize - 1).await;
        goes_on_without(&c, gone).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_struck_node_leaves_though_the_leader_ends() {
    finished_after_the_leader_ends(Stop::Struck, true).await;
    finished_after_the_leader_ends(Stop::Struck, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_is_finished_though_the_leader_ends_with_the_voters_chosen() {
    let step = Stop::At(RemovalStep::VotersChosen);
    finished_after_the_leader_ends(step, true).await;
    finished_after_the_leader_ends(step, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_is_finished_though_the_leader_ends_before_the_change() {
    let step = Stop::At(RemovalStep::Leaving);
    finished_after_the_leader_ends(step, true).await;
    finished_after_the_leader_ends(step, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_is_finished_though_the_leader_ends_with_the_change_written() {
    finished_after_the_leader_ends(Stop::Written, true).await;
    finished_after_the_leader_ends(Stop::Written, false).await;
}

/// The struck node itself leads next: it hands the lead on, and the next leader finishes the
/// removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_struck_leader_with_an_old_copy_of_a_session_group_leaves() {
    let (mut c, leader) = three_voters_and_a_learner().await;
    let follows = |id: &u64| {
        let n = at(&c, *id);
        *id != leader && !n.session_replica(0).unwrap().status().is_leader
    };
    let gone = (1..=3).find(follows).unwrap();
    let old = at(&c, gone);
    let gone_url = old.config.public_url.clone();
    hold_removals(&c, true);
    testing::silence_raft(&gone_url, Node::session_group_ids()[0], true);
    drain(&c, leader, gone).await;
    let _ = strike(&c, leader, gone).await;
    struck_everywhere(&c, gone).await;
    let asked = std::time::Instant::now();
    while !old.system.status().is_leader {
        assert!(asked.elapsed() < Duration::from_secs(10), "it never led");
        for n in others(&c, gone) {
            let _asked = n.system.hand_lead_to(gone).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    c.stop(leader as usize - 1).await;
    let copy = old.session_replica(0).unwrap().status();
    assert!(copy.voters.contains(&gone), "{copy:?}");
    let refused = ask(&c, gone, gone, &proof(&c, gone)).await.unwrap_err();
    assert!(refused.contains("hands the lead on"), "{refused}");
    hold_removals(&c, false);
    goes_on_without(&c, gone).await;
}

/// A struck node stays until the voter change that takes each session group off it is committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_struck_node_stays_until_a_groups_voter_change_is_committed() {
    let (mut c, leader) = three_voters_and_a_learner().await;
    let gone = (1..=3).find(|id| *id != leader).unwrap();
    let lead = at(&c, leader);
    let mut shard = None;
    let leads = |k: &u32| {
        lead.session_replica(*k)
            .is_some_and(|g| g.status().is_leader)
    };
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "it leads a session group",
        || {
            shard = (0..4).find(leads);
            shard.is_some()
        },
    )
    .await;
    let shard = shard.unwrap();
    let group = Node::session_group_ids()[shard as usize];
    for url in &c.urls {
        testing::hold_settling(url, group, true);
    }
    let signed = proof(&c, gone);
    let drained = SystemCmd::DrainNode {
        id: gone,
        before_moves: false,
        proof: signed,
    };
    let _ = lead.sys_write(&drained).await.unwrap();
    // The change is written by whichever node leads the group now.
    let writer = || {
        let copy = |n: &Arc<Node>| (n.config.node_id, n.session_replica(shard).unwrap().status());
        let copies = Vec::from_iter(others(&c, 0).iter().map(copy));
        let wrote =
            |(_, st): &&(u64, calimero_log::Status)| st.is_leader && !st.voters.contains(&gone);
        let id = copies.iter().find(wrote).map(|(id, _)| *id);
        id.ok_or(copies)
    };
    harness::poll::eventually(harness::poll::EVENTUALLY, "the change is written", || {
        std::future::ready(writer())
    })
    .await;
    let _ = strike(&c, leader, gone).await;
    // Several passes, and the 10 s after which a pass goes on without the change.
    for _ in 0..120 {
        assert!(lead.family_groups_voting_on(gone).contains(&group));
        let recorded = lead.sys(|s| s.group_voters.get(&group).cloned());
        assert!(
            recorded.is_none_or(|v| v.contains(&gone)),
            "root is told early"
        );
        assert!(is_member(&lead, gone));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let writer = writer().expect("the change is still not committed");
    drop(lead);
    c.stop(writer as usize - 1).await;
    for url in &c.urls {
        testing::hold_settling(url, group, false);
    }
    goes_on_without(&c, gone).await;
    for n in others(&c, gone) {
        let copy = n.session_replica(shard).unwrap();
        harness::poll::until(harness::poll::EVENTUALLY, "the group goes on", || {
            let st = copy.status();
            st.leader.is_some_and(|l| l != gone) && !st.voters.contains(&gone)
        })
        .await;
    }
}

/// A removal waits for the learner that takes the vote.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_waits_for_the_learner_that_takes_the_vote() {
    let (mut c, gone) = three_voters_and_a_learner().await;
    let learner = at(&c, gone).system.status().learners[0];
    let learner_url = c.urls[learner as usize - 1].clone();
    drain(&c, gone, gone).await;
    testing::silence_raft(&learner_url, SYSTEM_GROUP, true);
    c.stop(gone as usize - 1).await;
    let leader = system_leader(&c).await as u64 + 1;
    let lead = at(&c, leader);
    let lead_url = &c.urls[leader as usize - 1];
    testing::leave_wait(lead_url, Duration::from_secs(2));
    let refused = remove(&c, leader, gone).await.unwrap_err();
    assert!(refused.contains("have not caught up: 4"), "{refused}");
    assert!(
        lead.sys(|s| s.fleet.nodes.contains_key(&gone)),
        "not struck"
    );
    // The leader's own pass waits for the learner too, and the request would wait for that pass.
    hold_removals(&c, true);
    let _ = strike(&c, leader, gone).await;
    let refused = remove(&c, leader, gone).await.unwrap_err();
    assert!(refused.contains("have not caught up: 4"), "{refused}");
    assert!(is_member(&lead, gone));
    testing::leave_wait(lead_url, calimero_node::node::SYSTEM_WRITE_TIMEOUT);
    hold_removals(&c, false);
    drop(lead);
    testing::silence_raft(&learner_url, SYSTEM_GROUP, false);
    goes_on_without(&c, gone).await;
    let left = others(&c, gone);
    assert!(left.iter().all(|n| n.system.status().voters.len() == 3));
}

/// While a removal waits for a learner that does not catch up, one that did becomes a voter.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_learner_that_caught_up_votes_while_a_removal_waits_for_another() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the three system voters by id.
    let mut c = Cluster::start_dense(3).await;
    let leader = system_leader(&c).await as u64 + 1;
    let (first, gone) = (leader % 3 + 1, (leader + 1) % 3 + 1);
    remove(&c, leader, first).await.unwrap();
    c.stop(first as usize - 1).await;
    // A group that chose the node behind as a voter would wait for it for good.
    testing::never_place(&c.name, &[4]);
    let behind = c
        .join_with(|cfg| testing::silence_raft(&cfg.public_url, SYSTEM_GROUP, true))
        .await;
    assert_eq!(behind, 3, "node 4");
    testing::leave_wait(&at(&c, leader).config.public_url, Duration::from_secs(2));
    drain(&c, leader, gone).await;
    let _ = strike(&c, leader, gone).await;
    let caught_up = c.join().await as u64 + 1;
    let lead = at(&c, leader);
    harness::poll::until(Duration::from_secs(60), "it votes", || {
        lead.system.status().voters.contains(&caught_up)
    })
    .await;
    assert!(is_member(&lead, gone));
}

/// The session groups as their leaders see them.
fn session_groups(c: &Cluster) -> Vec<calimero_log::Status> {
    let nodes = others(c, 0);
    let copies = (0..4).flat_map(|k| nodes.iter().map(move |n| n.session_status(k)));
    copies.flatten().filter(|st| st.is_leader).collect()
}

/// `node` hears nothing of the session groups while `hold`.
fn silence_sessions(node: &Node, hold: bool) {
    for group in Node::session_group_ids() {
        testing::silence_raft(&node.config.public_url, group, hold);
    }
}

/// A drain moves no vote to a node that has not answered the group, and goes on once it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_drain_moves_votes_only_to_a_node_that_answers() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the voters by id.
    let mut c = Cluster::start_dense(3).await;
    let leader = leads_with(&c, 3, 0).await;
    let gone = leader % 3 + 1;
    let joined = c
        .join_with(|cfg| {
            for group in Node::session_group_ids() {
                testing::silence_raft(&cfg.public_url, group, true);
            }
        })
        .await as u64
        + 1;
    let learns = || {
        session_groups(&c)
            .iter()
            .filter(|st| st.learners.contains(&joined))
            .count()
    };
    harness::poll::until(harness::poll::EVENTUALLY, "it is a learner", || {
        learns() == 4
    })
    .await;
    start_draining(&c, leader, gone).await;
    // Longer than a pass of the leader takes when nothing holds it.
    let held = std::time::Instant::now();
    while held.elapsed() < Duration::from_secs(4) {
        for st in session_groups(&c) {
            assert!(!st.voters.contains(&joined), "{st:?}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    silence_sessions(&at(&c, joined), false);
    harness::poll::until(harness::poll::EVENTUALLY, "the votes moved", || {
        let groups = session_groups(&c);
        groups.len() == 4
            && groups
                .iter()
                .all(|st| st.voters.contains(&joined) && !st.voters.contains(&gone))
    })
    .await;
}

/// The session groups' copies on the nodes that lead them.
fn session_leaders(c: &Cluster) -> Vec<Arc<calimero_log::Group<SystemMachine>>> {
    let nodes = others(c, 0);
    let copies = (0..4).flat_map(|k| nodes.iter().map(move |n| n.session_replica(k)));
    copies.flatten().filter(|g| g.status().is_leader).collect()
}

/// Three voters and two learners, of which the one with the lower id does not answer the session
/// groups, though it did if `heard_before`. Answers the system leader, that learner and the other.
async fn a_silent_learner_and_one_that_answers(heard_before: bool) -> (Cluster, u64, u64, u64) {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the voters by id.
    let mut c = Cluster::start_dense(3).await;
    let _ = leads_with(&c, 3, 0).await;
    let silent = c
        .join_with(|cfg| {
            for group in Node::session_group_ids() {
                testing::silence_raft(&cfg.public_url, group, !heard_before);
            }
        })
        .await as u64
        + 1;
    let answers = c.join().await as u64 + 1;
    let leader = leads_with(&c, 3, 2).await;
    let learners_in = |heard: &[u64]| {
        let groups = session_leaders(&c);
        groups.len() == 4
            && groups.iter().all(|g| {
                let answering = g.answering();
                g.status().learners.len() == 2 && heard.iter().all(|id| answering.contains(id))
            })
    };
    let heard = [answers, silent];
    let heard = &heard[..if heard_before { 2 } else { 1 }];
    harness::poll::until(harness::poll::EVENTUALLY, "the learners are in", || {
        learners_in(heard)
    })
    .await;
    silence_sessions(&at(&c, silent), true);
    harness::poll::until(harness::poll::EVENTUALLY, "it is silent", || {
        let mut groups = session_leaders(&c).into_iter();
        groups.all(|g| !g.answering().contains(&silent))
    })
    .await;
    (c, leader, silent, answers)
}

/// A drain moves the votes to a learner that answers, past one with a lower id that does not.
async fn a_drain_passes_over_a_silent_learner(heard_before: bool) {
    let (c, leader, silent, answers) = a_silent_learner_and_one_that_answers(heard_before).await;
    let gone = leader % 3 + 1;
    start_draining(&c, leader, gone).await;
    harness::poll::until(harness::poll::EVENTUALLY, "the votes moved", || {
        let groups = session_groups(&c);
        for st in &groups {
            assert!(!st.voters.contains(&silent), "{st:?}");
        }
        groups.len() == 4
            && groups
                .iter()
                .all(|st| st.voters.contains(&answers) && !st.voters.contains(&gone))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_drain_passes_over_a_learner_that_never_answered() {
    a_drain_passes_over_a_silent_learner(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_drain_passes_over_a_learner_that_answers_no_more() {
    a_drain_passes_over_a_silent_learner(true).await;
}

/// The status of organization `org`'s group where a node leads it.
fn org_group(c: &Cluster, org: &str) -> Option<calimero_log::Status> {
    let copies = others(c, 0)
        .into_iter()
        .filter_map(|n| n.tenant_status(org));
    copies.into_iter().find(|st| st.is_leader)
}

/// An organization on three of five nodes, one of them draining. The other two are equally loaded,
/// answer its group and catch up with nothing. Answers its group's id, the learner chosen to take
/// the vote and the last node.
async fn a_vote_that_waits_for_a_learner() -> (Cluster, String, u64, u64, u64) {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it needs two nodes with no copy, by id.
    let c = Cluster::start_dense(5).await;
    let leader = leads_with(&c, 5, 0).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = alice.orgs().create("Acme", None, None).await;
    let org = org.unwrap().org_id;
    let mut placed = None;
    harness::poll::until(harness::poll::EVENTUALLY, "it has three voters", || {
        placed = org_group(&c, &org).filter(|st| st.voters.len() == 3 && st.learners.is_empty());
        placed.is_some()
    })
    .await;
    let placed = placed.unwrap();
    let spare: Vec<u64> = (1..=5).filter(|id| !placed.voters.contains(id)).collect();
    for id in &spare {
        testing::hold_raft(&c.urls[*id as usize - 1], placed.group, true);
    }
    let mut gone = placed.voters.iter().filter(|v| Some(**v) != placed.leader);
    let gone = *gone.next().unwrap();
    start_draining(&c, leader, gone).await;
    // Both vote in as many other groups, or the lower id, which wins a tie, in one more: this
    // move's own count makes the other one the better choice each time.
    let others_on = |id: u64| {
        let voting = at(&c, leader).family_groups_voting_on(id);
        voting.iter().filter(|g| **g != placed.group).count()
    };
    for i in 0.. {
        harness::poll::until(
            harness::poll::EVENTUALLY,
            "the other groups are placed",
            || others_on(gone) == 0,
        )
        .await;
        let ahead = others_on(spare[0]).checked_sub(others_on(spare[1]));
        if ahead.is_some_and(|more| more <= 1) {
            break;
        }
        assert!(i < 12, "the load never evens out");
        let more = alice.orgs().create(&format!("More {i}"), None, None).await;
        let _more = more.unwrap();
    }
    let chosen = learner_among(&c, &org, &spare).await;
    let other = spare.into_iter().find(|id| *id != chosen).unwrap();
    (c, org, placed.group, chosen, other)
}

/// Waits until one of `ids` is a learner of `org`'s group, and answers it.
async fn learner_among(c: &Cluster, org: &str, ids: &[u64]) -> u64 {
    let mut found = None;
    harness::poll::until(harness::poll::EVENTUALLY, "a learner is chosen", || {
        let learners = org_group(c, org).map(|st| st.learners).unwrap_or_default();
        found = ids.iter().copied().find(|id| learners.contains(id));
        found.is_some()
    })
    .await;
    found.unwrap()
}

/// `chosen` stays a learner of the group for longer than several passes, with root naming it (and
/// `also`) all the while, and votes once it can catch up.
async fn stays_until_it_votes(c: &Cluster, org: &str, group: u64, chosen: u64, also: Option<u64>) {
    let root = &others(c, 0)[0];
    let named = || {
        let voters = root.sys(|s| s.group_voters.get(&group).cloned());
        voters.unwrap_or_default()
    };
    let held =
        |voters: &[u64]| voters.contains(&chosen) && also.is_none_or(|id| voters.contains(&id));
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "root names it",
        || held(&named()),
    )
    .await;
    let since = std::time::Instant::now();
    while since.elapsed() < Duration::from_secs(5) {
        let voters = named();
        assert!(held(&voters), "{chosen}, {also:?} not in {voters:?}");
        if let Some(st) = org_group(c, org) {
            assert!(st.learners.contains(&chosen), "{chosen} left: {st:?}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    testing::hold_raft(&c.urls[chosen as usize - 1], group, false);
    harness::poll::until(harness::poll::EVENTUALLY, "it votes, alone", || {
        org_group(c, org).is_some_and(|st| st.voters.contains(&chosen) && st.learners.is_empty())
    })
    .await;
}

/// Its own move counts toward a chosen node's load, and an equally good node does not replace it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_learner_that_catches_up_slowly_keeps_its_place() {
    let (c, org, group, chosen, _) = a_vote_that_waits_for_a_learner().await;
    stays_until_it_votes(&c, &org, group, chosen, None).await;
}

/// A learner that stops answering loses its place to the other node, and does not take it back
/// until it answers again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_learner_that_answers_no_more_is_passed_over_until_it_answers_again() {
    let (c, org, group, silent, other) = a_vote_that_waits_for_a_learner().await;
    testing::silence_raft(&c.urls[silent as usize - 1], group, true);
    let _chosen = learner_among(&c, &org, &[other]).await;
    stays_until_it_votes(&c, &org, group, other, Some(silent)).await;
}

/// A node that was passed over can leave while the vote still waits for the other one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_learner_passed_over_is_free_to_go_while_the_other_catches_up() {
    let (c, org, group, silent, other) = a_vote_that_waits_for_a_learner().await;
    testing::silence_raft(&c.urls[silent as usize - 1], group, true);
    let _chosen = learner_among(&c, &org, &[other]).await;
    let leader = system_leader(&c).await as u64 + 1;
    let root = at(&c, leader);
    start_draining(&c, leader, silent).await;
    harness::poll::until(harness::poll::EVENTUALLY, "no group votes on it", || {
        root.family_groups_voting_on(silent).is_empty()
    })
    .await;
    let named = root.sys(|s| s.group_voters.get(&group).cloned()).unwrap();
    let st = org_group(&c, &org).unwrap();
    assert!(st.learners.contains(&other), "{st:?}");
    assert!(named.contains(&other), "{named:?}");
    assert!(
        st.voters.iter().all(|v| named.contains(v)),
        "{named:?} {st:?}"
    );
}

/// While a drain waits for the one node that can take the votes, the nodes go on with the rest: a
/// new app is hosted at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_drain_that_waits_holds_up_nothing_else() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the voters by id.
    let mut c = Cluster::start_dense(3).await;
    let _ = leads_with(&c, 3, 0).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _silent = c
        .join_with(|cfg| {
            for group in Node::session_group_ids() {
                testing::silence_raft(&cfg.public_url, group, true);
            }
        })
        .await;
    let leader = leads_with(&c, 3, 1).await;
    start_draining(&c, leader, leader % 3 + 1).await;
    // The passes that meet the drain have begun.
    tokio::time::sleep(Duration::from_secs(1)).await;
    for i in 0..3 {
        let (app, _) = deploy(&alice, &format!("kv{i}"), kv_wasm(), json!({})).await;
        let replicas: Vec<u64> = at(&c, leader).sys(|s| s.apps.records[&app].replicas.clone());
        harness::poll::until(Duration::from_secs(5), "every replica hosts it", || {
            replicas.iter().all(|id| at(&c, *id).hosted(&app).is_some())
        })
        .await;
    }
}

/// A group with one voter, idle since before the vote moves, takes a node that answers as a voter.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_quiet_group_of_one_voter_takes_a_node_that_is_back() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it starts one node alone.
    let mut c = Cluster::start_dense(1).await;
    testing::hold_placed_voters(&c.name, true);
    let joined = c
        .join_with(|cfg| {
            for group in Node::session_group_ids() {
                testing::silence_raft(&cfg.public_url, group, true);
            }
        })
        .await as u64
        + 1;
    harness::poll::until(harness::poll::EVENTUALLY, "it is a learner", || {
        let groups = session_groups(&c);
        groups.len() == 4 && groups.iter().all(|st| st.learners == [joined])
    })
    .await;
    silence_sessions(&at(&c, joined), false);
    let lead = at(&c, 1);
    harness::poll::until(harness::poll::EVENTUALLY, "it has caught up", || {
        (0..4).all(|k| {
            let last = lead.session_status(k).and_then(|st| st.last_log);
            let copy = at(&c, joined).session_status(k);
            copy.is_some_and(|st| Some(st.applied) >= last)
        })
    })
    .await;
    harness::poll::until(harness::poll::EVENTUALLY, "the groups are idle", || {
        (0..4).all(|k| {
            let copy = lead.session_replica(k).unwrap();
            lead.engine.is_quiet(copy.id()) && !copy.answering().contains(&joined)
        })
    })
    .await;
    testing::hold_placed_voters(&c.name, false);
    harness::poll::until(harness::poll::EVENTUALLY, "it votes", || {
        session_groups(&c).iter().all(|st| st.voters.len() == 2)
    })
    .await;
}

/// What the leader answers a removal of `id` that it refuses.
async fn removal_refused(c: &Cluster, leader: u64, id: u64) -> String {
    let ops = ops_at(c, leader as usize - 1).await;
    let answer = ops
        .ops()
        .remove_node(&id.to_string(), Some(&harness::operator_sign))
        .await;
    answer.unwrap_err().to_string()
}

/// A drain that waits for a node that is down names it, and goes on once that node is removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_drain_names_the_node_it_waits_for_and_goes_on_without_it() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the voters by id.
    let mut c = Cluster::start_dense(3).await;
    let leader = leads_with(&c, 3, 0).await;
    let gone = leader % 3 + 1;
    let joined = c
        .join_with(|cfg| {
            for group in Node::session_group_ids() {
                testing::silence_raft(&cfg.public_url, group, true);
            }
        })
        .await;
    let down = joined as u64 + 1;
    let _ = leads_with(&c, 3, 1).await;
    let all_answer = removal_refused(&c, leader, gone).await;
    assert!(all_answer.contains("is draining"), "{all_answer}");
    assert!(!all_answer.contains("do not answer"), "{all_answer}");
    c.stop(joined).await;
    stops_answering(&at(&c, leader), down).await;
    let waits = removal_refused(&c, leader, gone).await;
    assert!(
        waits.contains(&format!("do not answer: [{down}]")),
        "{waits}"
    );

    remove(&c, leader, down).await.unwrap();
    remove(&c, leader, gone).await.unwrap();
}

/// A drain changes no voters while most of the new ones do not answer, and goes on once they do.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_drain_waits_for_a_majority_of_the_new_voters() {
    let (c, leader) = three_voters_and_a_learner().await;
    // Session group 0, which two of its new voters do not hear.
    let group = Node::session_group_ids()[0];
    let led = || session_groups(&c).into_iter().find(|st| st.group == group);
    let before = led().unwrap();
    let me = before.leader.unwrap();
    let joined = before.learners[0];
    let mut rest = before.voters.clone();
    rest.retain(|v| *v != me);
    // The system leader takes the request, so it is not the one that goes.
    let gone = *rest.iter().find(|v| **v != leader).unwrap();
    let silent = *rest.iter().find(|v| **v != gone).unwrap();
    let hold = |hold| {
        for id in [silent, joined] {
            testing::silence_raft(&at(&c, id).config.public_url, group, hold);
        }
    };
    testing::hold_placed_voters(&c.name, true);
    hold(true);
    let lead = at(&c, me).session_replica(0).unwrap();
    harness::poll::until(harness::poll::EVENTUALLY, "the two are silent", || {
        lead.answering().len() <= 2
    })
    .await;
    start_draining(&c, leader, gone).await;
    testing::hold_placed_voters(&c.name, false);
    let held = std::time::Instant::now();
    while held.elapsed() < Duration::from_secs(4) {
        assert_eq!(lead.voter_sets().len(), 1, "a voter change is under way");
        assert_eq!(lead.status().voters, before.voters);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    hold(false);
    harness::poll::until(harness::poll::EVENTUALLY, "the vote moved", || {
        led().is_some_and(|st| st.voters.contains(&joined) && !st.voters.contains(&gone))
    })
    .await;
}

/// While a removal waits for the groups that vote on the node, a learner that caught up becomes a
/// voter.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_learner_becomes_a_voter_while_a_removal_waits_for_groups() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the three system voters by id.
    let mut c = Cluster::start_dense(3).await;
    let leader = leads_with(&c, 3, 0).await;
    let (first, gone) = (leader % 3 + 1, (leader + 1) % 3 + 1);
    remove(&c, leader, first).await.unwrap();
    c.stop(first as usize - 1).await;
    testing::hold_placed_voters(&c.name, true);
    let _ = strike(&c, leader, gone).await;
    let lead = at(&c, leader);
    assert!(!lead.family_groups_voting_on(gone).is_empty());
    let caught_up = c.join().await as u64 + 1;
    harness::poll::until(harness::poll::EVENTUALLY, "it votes", || {
        lead.system.status().voters.contains(&caught_up)
    })
    .await;
    assert!(is_member(&lead, gone));
    testing::hold_placed_voters(&c.name, false);
}

/// A removal that waits does not hold up another.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_half_done_removal_that_waits_does_not_hold_up_another() {
    let (c, leader) = three_voters_and_a_learner().await;
    let gone = leader % 3 + 1;
    let down = gone % 3 + 1;
    let lead = at(&c, leader);
    let learner = lead.system.status().learners[0];
    for id in [learner, gone] {
        drain(&c, leader, id).await;
    }
    // Only its system group: the placed groups keep their quorum.
    testing::silence_raft(&c.urls[down as usize - 1], SYSTEM_GROUP, true);
    stops_answering(&lead, down).await;
    // Both are struck before the leader's first pass: it would make the learner a voter.
    hold_removals(&c, true);
    for id in [gone, learner] {
        let _ = strike(&c, leader, id).await;
    }
    hold_removals(&c, false);
    harness::poll::until(Duration::from_secs(30), "the learner is out", || {
        !is_member(&lead, learner)
    })
    .await;
    assert!(is_member(&lead, gone), "a majority stays reachable");
}

/// A follower's removal is done once the change that takes it out is committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_followers_removal_that_is_not_committed_is_not_done() {
    removal_waits_for_its_commit(None).await;
}

/// The same below the version that repeats removals: the second ask writes nothing, so only the
/// look at the members can refuse it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_followers_removal_that_is_not_committed_is_not_done_before_repeated_removals() {
    removal_waits_for_its_commit(Some(BEFORE_REPEATED_REMOVALS)).await;
}

async fn removal_waits_for_its_commit(version: Option<&str>) {
    let (c, leader) = three_voters_and_a_learner_at(version).await;
    if version.is_none() {
        repeats_removals(&c).await;
    }
    hold_removals(&c, true);
    let gone = leader % 3 + 1;
    drain(&c, leader, gone).await;
    for url in &c.urls {
        testing::hold_settling(url, SYSTEM_GROUP, true);
    }
    let lead = at(&c, leader);
    let lead_url = &lead.config.public_url;
    testing::leave_wait(lead_url, Duration::from_secs(2));
    for _ in 0..2 {
        let refused = remove(&c, leader, gone).await.unwrap_err();
        assert!(refused.contains("did not commit"), "{refused}");
    }
    assert!(!is_member(&at(&c, leader), gone), "it is written");
    testing::leave_wait(lead_url, calimero_node::node::SYSTEM_WRITE_TIMEOUT);
    for url in &c.urls {
        testing::hold_settling(url, SYSTEM_GROUP, false);
    }
    remove(&c, leader, gone).await.unwrap();
    goes_on_without(&c, gone).await;
}

/// The leader ends between the two steps of the change that takes a node out, and the node is
/// registered again: the next leader takes the second step, and the node joins again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_next_leader_finishes_a_half_done_voter_change() {
    let (mut c, leader) = removes_when_asked().await;
    let gone = leader % 3 + 1;
    drain(&c, leader, gone).await;
    for url in &c.urls {
        testing::hold_settling(url, SYSTEM_GROUP, true);
    }
    let refused = remove(&c, leader, gone).await.unwrap_err();
    assert!(refused.contains("did not commit"), "{refused}");
    c.stop(leader as usize - 1).await;
    for url in &c.urls {
        testing::hold_settling(url, SYSTEM_GROUP, false);
    }
    let next = system_leader(&c).await as u64 + 1;
    let half_done = |c: &Cluster| {
        let leads = others(c, 0)
            .into_iter()
            .find(|n| n.system.status().is_leader);
        leads.is_none_or(|n| {
            let m = n.system.metrics().membership_config;
            m.membership().get_joint_config().len() > 1
        })
    };
    assert!(half_done(&c));
    register(&c, next, gone).await;
    hold_removals(&c, false);
    harness::poll::until(harness::poll::EVENTUALLY, "the change is finished", || {
        !half_done(&c)
    })
    .await;
    harness::poll::until(harness::poll::EVENTUALLY, "it is a member again", || {
        others(&c, 0)
            .iter()
            .any(|n| n.system.status().is_leader && is_member(n, gone))
    })
    .await;
}

/// A struck voter votes until the change that drops it is committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_struck_voter_votes_until_it_has_left() {
    let (mut c, leader) = three_voters_and_a_learner().await;
    let mut voters = at(&c, leader).system.status().voters;
    voters.retain(|id| *id != leader);
    let (gone, down) = (voters[0], voters[1]);
    drain(&c, leader, gone).await;
    c.stop(down as usize - 1).await;
    stops_answering(&at(&c, leader), down).await;
    remove(&c, leader, gone).await.unwrap();
    goes_on_without(&c, gone).await;
}

async fn stops_answering(lead: &Node, id: u64) {
    harness::poll::until(harness::poll::EVENTUALLY, "it is not answering", || {
        !lead.system.answering().contains(&id)
    })
    .await;
}

/// The leader finishes a removal by itself, keeps three voters, and the node joins again once it is
/// registered again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_leader_finishes_a_half_done_removal() {
    let (c, leader) = three_voters_and_a_learner().await;
    let gone = (1..=3).find(|id| *id != leader).unwrap();
    drain(&c, leader, gone).await;
    let _ = strike(&c, leader, gone).await;
    goes_on_without(&c, gone).await;
    let lead = others(&c, gone)
        .into_iter()
        .find(|n| n.system.status().is_leader)
        .unwrap();
    assert_eq!(lead.system.status().voters.len(), 3);

    register(&c, lead.config.node_id, gone).await;
    harness::poll::until(harness::poll::EVENTUALLY, "it is a member again", || {
        is_member(&lead, gone)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(is_member(&lead, gone), "it is not taken out again");
}

/// A voter leaves only while most of the voters left answer, so a majority stays reachable.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_half_done_removal_waits_for_a_live_majority() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the three system voters by id.
    let mut c = Cluster::start_dense(3).await;
    let leader = leads_with(&c, 3, 0).await;
    let gone = leader % 3 + 1;
    let down = gone % 3 + 1;
    drain(&c, leader, gone).await;
    c.stop(down as usize - 1).await;
    let lead = at(&c, leader);
    stops_answering(&lead, down).await;
    let refused = remove(&c, leader, gone).await.unwrap_err();
    assert!(
        refused.contains(&format!("nodes [{down}] do not")),
        "{refused}"
    );
    assert!(
        lead.sys(|s| s.fleet.nodes.contains_key(&gone)),
        "not struck"
    );
    let _ = strike(&c, leader, gone).await;
    let refused = remove(&c, leader, gone).await.unwrap_err();
    assert!(
        refused.contains(&format!("nodes [{down}] do not")),
        "{refused}"
    );
    // Several of the leader's passes.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(is_member(&lead, gone));
    lead.system.read_strong(|_, _| ()).await.unwrap();
    drop(lead);
    c.restart(down as usize - 1).await;
    goes_on_without(&c, gone).await;
}

/// The id is registered again after the leader last looked and before it changes the group: the
/// node is voted out, and joins again as any registered node does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_registered_again_while_its_removal_is_finished_joins_again() {
    let (c, leader) = three_voters_and_a_learner().await;
    let gone = (1..=3).find(|id| *id != leader).unwrap();
    hold_removals(&c, true);
    drain(&c, leader, gone).await;
    let _ = strike(&c, leader, gone).await;
    let leader = a_pass_parks(&c, RemovalStep::Leaving).await;
    let lead = at(&c, leader);
    // Groups vote on the leader, and it is not looked at before the turn.
    let refused = ask(&c, leader, leader, &proof(&c, leader)).await;
    let refused = refused.unwrap_err();
    assert!(refused.contains("is under way"), "{refused}");
    register(&c, leader, gone).await;
    release_removals(&c);
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "it was out and is a learner again",
        || lead.system.status().learners.contains(&gone),
    )
    .await;
    // Any of the voters may lead by now.
    let st = at(&c, system_leader(&c).await as u64 + 1).system.status();
    assert!(st.voters.len() == 3 && st.learners == [gone], "{st:?}");
}

/// Register node `id` again at its address, as the operator does.
async fn register(c: &Cluster, leader: u64, id: u64) {
    let ops = ops_at(c, leader as usize - 1).await;
    let url = &c.urls[id as usize - 1];
    let added = ops
        .ops()
        .register_node(id, url, None, None, None, Some(&harness::operator_sign));
    let _ = added.await.unwrap();
}

/// Wait until `holds`, or fail with what each node has of the system group.
async fn until_or_states(c: &Cluster, what: &str, holds: impl Fn() -> bool) {
    let states = || {
        let nodes = others(c, 0);
        let states = nodes.iter().map(|n| (n.config.node_id, n.system.status()));
        states.collect::<Vec<_>>()
    };
    harness::poll::eventually(harness::poll::EVENTUALLY, what, || {
        std::future::ready(if holds() { Ok(()) } else { Err(states()) })
    })
    .await;
}

/// The id is registered again while the voters left are chosen: it keeps its vote, whether the
/// leader was finishing the removal or the operator asked again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_registered_again_before_the_last_look_keeps_its_vote() {
    let (c, leader) = three_voters_and_a_learner().await;
    let gone = (1..=3).find(|id| *id != leader).unwrap();
    for asked in [false, true] {
        hold_removals(&c, true);
        drain(&c, leader, gone).await;
        let _ = strike(&c, leader, gone).await;
        let signed = proof(&c, gone);
        let leader = if asked {
            park_removals(&c, RemovalStep::VotersChosen);
            let request = async {
                let refused = ask(&c, leader, gone, &signed).await.unwrap_err();
                assert!(refused.contains("registered again"), "{refused}");
            };
            let meanwhile = async {
                let _ = a_removal_parks(&c).await;
                register(&c, leader, gone).await;
                release_removals(&c);
            };
            let _both = tokio::join!(request, meanwhile);
            leader
        } else {
            let leader = a_pass_parks(&c, RemovalStep::VotersChosen).await;
            register(&c, leader, gone).await;
            release_removals(&c);
            leader
        };
        // Long enough for the change it would have made.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let st = at(&c, leader).system.status();
        assert!(st.is_leader && st.voters.contains(&gone), "{asked}: {st:?}");
    }
}

/// 3 voters and a learner that repeat removals, and the leader. No node finishes a removal
/// unasked.
async fn removes_when_asked() -> (Cluster, u64) {
    let (c, leader) = three_voters_and_a_learner().await;
    repeats_removals(&c).await;
    hold_removals(&c, true);
    (c, leader)
}

/// [`removes_when_asked`], and the leader's two followers with a vote, drained.
async fn two_to_remove() -> (Cluster, u64, [u64; 2]) {
    let (c, leader) = removes_when_asked().await;
    let two = [leader % 3 + 1, (leader + 1) % 3 + 1];
    for id in two {
        drain(&c, leader, id).await;
    }
    (c, leader, two)
}

/// A node struck earlier still votes: the next removal waits, by name, until that one is done.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_second_removal_waits_until_the_first_is_finished() {
    let (c, leader, [first, second]) = two_to_remove().await;
    let _ = strike(&c, leader, first).await;
    let refused = remove(&c, leader, second).await.unwrap_err();
    let named = format!("node {first} is removed from the fleet and votes");
    assert!(refused.contains(&named), "{refused}");
    assert!(at(&c, leader).sys(|s| s.fleet.nodes.contains_key(&second)));
    remove(&c, leader, first).await.unwrap();
    remove(&c, leader, second).await.unwrap();
    let lead = at(&c, leader);
    assert!(!is_member(&lead, first) && !is_member(&lead, second));
}

/// A learner is removed while the removal of a voter waits for it, and then the voter leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_learner_is_removed_while_the_removal_of_a_voter_waits_for_it() {
    let (mut c, leader) = removes_when_asked().await;
    let first = leader % 3 + 1;
    drain(&c, leader, first).await;
    c.stop(3).await;
    let _ = strike(&c, leader, first).await;
    remove(&c, leader, 4).await.unwrap();
    assert!(is_member(&at(&c, leader), first));
    remove(&c, leader, first).await.unwrap();
}

/// Two strikes that rest on the same check, written at once: one is logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_of_two_removals_written_at_once_goes_through() {
    let (c, leader, [a, b]) = two_to_remove().await;
    let lead = at(&c, leader);
    let checked = checked_now(&lead);
    assert!(checked.is_some());
    let (sign_a, sign_b) = (proof(&c, a), proof(&c, b));
    let (a, b) = tokio::join!(
        write_strike(&lead, a, checked, &sign_a),
        write_strike(&lead, b, checked, &sign_b),
    );
    let refused = match (a, b) {
        (Ok(()), Err(e)) | (Err(e), Ok(())) => e,
        both => panic!("{both:?}"),
    };
    assert_eq!(refused.code, "FLEET_CHANGED", "{refused}");
}

/// A voter that answers a quiet group's round later than the others counts as answering.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_counts_a_voter_that_answers_within_a_heartbeat() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the three system voters by id.
    let c = Cluster::start_dense_with(3, |cfg| {
        cfg.raft.heartbeat_ms = 200;
        cfg.raft.election_min_ms = 1000;
        cfg.raft.election_max_ms = 2000;
    })
    .await;
    let leader = leads_with(&c, 3, 0).await;
    let (gone, slow) = (leader % 3 + 1, (leader + 1) % 3 + 1);
    drain(&c, leader, gone).await;
    let lead = at(&c, leader);
    harness::poll::until(Duration::from_secs(60), "the group is quiet", || {
        lead.system.answering().len() == 1
    })
    .await;
    testing::slow_raft(&c.urls[slow as usize - 1], Duration::from_millis(100));
    ask(&c, leader, gone, &proof(&c, gone)).await.unwrap();
    goes_on_without(&c, gone).await;
}

/// A struck node is reached and attested at its address in the membership, whatever `--peers` says.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_struck_node_has_the_address_of_the_membership() {
    let (mut c, leader) = three_voters_and_a_learner().await;
    let gone = leader % 3 + 1;
    let other = gone % 3 + 1;
    hold_removals(&c, true);
    testing::hold_placed_voters(&c.name, true);
    let _ = strike(&c, leader, gone).await;
    struck_everywhere(&c, gone).await;
    let mut config = at(&c, other).config.clone();
    let _none = config.peers.insert(gone, "http://127.0.0.1:9/".to_owned());
    config.bootstrap = false;
    restart_as(&mut c, config).await;
    let (struck, back) = (at(&c, gone), at(&c, other));
    assert_eq!(back.replica_addr(gone), back.system.member_addr(gone));
    takes_raft_from(&back, &struck).await;
    assert!(
        back.session_issuer(gone, true).await.is_some(),
        "its sessions are attested there too"
    );
    testing::hold_placed_voters(&c.name, false);
    hold_removals(&c, false);
    goes_on_without(&c, gone).await;
}

/// A removal checked on an older fleet is refused by the next leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_checked_by_the_leader_before_is_refused_by_the_next() {
    let (c, leader, [first, second]) = two_to_remove().await;
    park_removals(&c, RemovalStep::GroupsChecked);
    let signed = proof(&c, first);
    let (refused, next) = tokio::join!(ask(&c, leader, first, &signed), async {
        let _ = a_removal_parks(&c).await;
        let next = first;
        at(&c, leader).system.hand_lead_to(next).await.unwrap();
        let (old, new) = (at(&c, leader), at(&c, next));
        harness::poll::until(harness::poll::EVENTUALLY, "the next one leads", || {
            new.system.status().is_leader && old.system.status().leader == Some(next)
        })
        .await;
        let _ = strike(&c, next, second).await;
        release_removals(&c);
        next
    });
    let refused = refused.unwrap_err();
    assert!(refused.contains("FLEET_CHANGED"), "{refused}");
    let now = at(&c, next);
    assert!(is_member(&now, second), "it votes still");
    assert!(now.sys(|s| s.fleet.nodes.contains_key(&first)));
}

/// An organization one of whose voters is node `gone`, which was down while its vote moved to
/// another node and Bob left the organization, and runs again. Answers the cluster, Alice who owns
/// the organization, Bob, `gone` and the organization.
async fn back_after_its_vote_moved() -> (Cluster, Client, Client, u64, String) {
    let mut c = Cluster::start_dense(4).await;
    let leads = |n: &Arc<Node>| n.system.status().is_leader;
    let leader = others(&c, 0).into_iter().find(leads).unwrap();
    let leader = leader.config.node_id;
    let (alice, mut passkey) = signed_up(&c, leader as usize - 1, "alice").await;
    let (bob, _passkey) = signed_up(&c, leader as usize - 1, "bob").await;
    let bob_id = wire(bob.auth().me().await.unwrap())["accountId"].clone();
    let bob_id = bob_id.as_str().unwrap();
    let made = alice.orgs().create("Acme", None, None).await.unwrap();
    let org = made.org_id;
    let of_group = |id: u64| {
        let named = |s: &calimero_node::system::SystemState| {
            s.group_voters.get(s.tenant_groups.get(&org)?).cloned()
        };
        at(&c, id).sys(named).unwrap_or_default()
    };
    until(EVENTUALLY, "its group has three voters", || {
        of_group(leader).len() == 3
    })
    .await;
    let gone = of_group(leader).into_iter().find(|v| *v != leader).unwrap();
    until(EVENTUALLY, "its copy votes", || {
        let copy = at(&c, gone).tenant_status(&org);
        copy.is_some_and(|s| s.voters.contains(&gone))
    })
    .await;
    let joins = alice.orgs();
    let joined = joins.set_member(&org, bob_id, OrgRole::Member, Some(&mut passkey));
    let _ = joined.await.unwrap();

    c.stop(gone as usize - 1).await;
    drain(&c, leader, gone).await;
    // Alice's client may have been told that `gone` holds the organization.
    let anew = anew_at(&c, &alice, leader).await;
    let left = (anew.orgs()).remove_member(&org, bob_id, Some(&mut passkey));
    let _ = left.await.unwrap();
    c.start_again(gone as usize - 1).await;

    (c, alice, bob, gone, org)
}

/// `who` at node `id`, not yet told of a node that holds what it asks for.
async fn anew_at(c: &Cluster, who: &Client, id: u64) -> Client {
    let there = c.client(id as usize - 1);
    there.use_session(who.session().await.unwrap()).await;
    there
}

/// A voter whose vote moved while it was down answers for the organization through a node that
/// holds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_whose_vote_moved_while_it_was_down_answers_through_a_holder() {
    let (c, alice, _bob, gone, org) = back_after_its_vote_moved().await;
    let node = at(&c, gone);
    harness::poll::eventually(EVENTUALLY, "it answers a read", || async {
        let there = anew_at(&c, &alice, gone).await;
        there.orgs().get(&org, None, None).await.map(drop)
    })
    .await;
    let relayed = node.relayed_requests();
    let there = anew_at(&c, &alice, gone).await;
    let _ = (there.orgs().metadata(&org, json!({ "at": "home" })).await).unwrap();
    let there = anew_at(&c, &alice, gone).await;
    let read = wire(there.orgs().get(&org, None, None).await.unwrap());
    assert_eq!(read["metadata"]["at"], "home", "{read}");
    assert_eq!(node.relayed_requests(), relayed + 2);
}

/// The same node refuses who left the organization meanwhile, as a node that holds it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_whose_vote_moved_while_it_was_down_refuses_who_left_the_organization() {
    let (c, _alice, bob, gone, org) = back_after_its_vote_moved().await;
    let holder = || others(&c, gone).into_iter().find(|n| n.leads_org(&org));
    until(EVENTUALLY, "its group has a leader", || holder().is_some()).await;
    let at_holder = anew_at(&c, &bob, holder().unwrap().config.node_id).await;
    let refused = |r: Result<(), Error>| match r {
        Err(Error::Api { status, .. }) => status,
        other => panic!("who left is refused: {other:?}"),
    };
    let read = refused(at_holder.orgs().get(&org, None, None).await.map(drop));
    let told = json!({ "at": "home" });
    let write = refused(
        at_holder
            .orgs()
            .metadata(&org, told.clone())
            .await
            .map(drop),
    );
    assert!(matches!(read, 403 | 404), "{read}");
    assert!(matches!(write, 403 | 404), "{write}");
    harness::poll::eventually(EVENTUALLY, "it refuses a read as the holder", || async {
        let there = anew_at(&c, &bob, gone).await;
        let here = refused(there.orgs().get(&org, None, None).await.map(drop));
        if here == read {
            Ok(())
        } else {
            Err(here)
        }
    })
    .await;
    let there = anew_at(&c, &bob, gone).await;
    let here = refused(there.orgs().metadata(&org, told).await.map(drop));
    assert_eq!(here, write);
}

/// A struck leader hands the system group to a voter that takes it, though the one it asks first
/// has just stopped answering: else the group has no leader until an election.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_struck_leader_hands_on_to_a_voter_that_answers() {
    // Its election, and the time a voter counts as answering, are longer than the hand-over.
    let (c, gone) = three_voters_and_a_learner_with(|cfg| {
        cfg.raft.election_min_ms = 4_000;
        cfg.raft.election_max_ms = 5_000;
    })
    .await;
    hold_removals(&c, true);
    let _struck = strike(&c, gone, gone).await;
    let old = at(&c, gone);
    until(EVENTUALLY, "every voter has the log", || {
        let m = old.system.metrics();
        let held = m.replication.unwrap_or_default();
        held.values()
            .all(|l| l.as_ref().map(|l| l.index) == m.last_log_index)
    })
    .await;
    let first = old.system.status().voters.into_iter().find(|v| *v != gone);
    let url = &c.urls[first.unwrap() as usize - 1];
    testing::silence_raft(url, SYSTEM_GROUP, true);
    hold_removals(&c, false);
    let asked = std::time::Instant::now();
    until(EVENTUALLY, "another voter leads", || {
        others(&c, gone).iter().any(|n| n.system.status().is_leader)
    })
    .await;
    let took = asked.elapsed();
    testing::silence_raft(url, SYSTEM_GROUP, false);
    assert!(took < Duration::from_secs(3), "{took:?}");
    goes_on_without(&c, gone).await;
}
