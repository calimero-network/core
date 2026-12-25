//! A follower asks a leader for the read indexes of several system-family groups in one
//! request (`internal/read-index`, `Node::leader_index`), and still asks a peer without that
//! route group by group
//! ([Access is judged fresh](https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh)).

use std::sync::Arc;
use std::time::Duration;

use calimero_client::Client;
use calimero_node::{testing, Node};
use serde_json::json;

use crate::harness;

use crate::org_standing::call_once;
use harness::poll::{self, EVENTUALLY};
use harness::{signed_up, typed, Cluster};

/// Sessions a test signs in, all on one node that does not lead root.
const SESSIONS: usize = 24;

/// Concurrent `/auth/me` per session, a few rounds of it.
const ROUNDS: usize = 4;

/// The node of `c` that leads the root system group.
fn root_leader(c: &Cluster) -> usize {
    (0..c.nodes.len())
        .find(|i| {
            c.nodes[*i]
                .as_ref()
                .is_some_and(|r| r.node.system.status().is_leader)
        })
        .expect("root has a leader")
}

/// `SESSIONS` sessions of one account signed in on node `at`, and the passkey.
async fn sessions_on(c: &Cluster, at: usize) -> Vec<Arc<Client>> {
    let (_owner, mut pk) = signed_up(c, at, "reader").await;
    let mut clients = Vec::new();
    for _ in 0..SESSIONS {
        let client = c.client(at);
        let _s = client.sign_in(&mut pk).await.expect("signs in");
        clients.push(Arc::new(client));
    }
    clients
}

/// Every session reads its own account `ROUNDS` times, all of them at once each round; every
/// read answers.
async fn read_together(clients: &[Arc<Client>]) {
    for _ in 0..ROUNDS {
        let reads = clients.iter().map(|c| c.auth().me());
        for (i, r) in futures_util::future::join_all(reads)
            .await
            .into_iter()
            .enumerate()
        {
            let _me = r.unwrap_or_else(|e| panic!("session {i}'s read: {e}"));
        }
    }
}

/// How long [`read_together_queued`] waits for two requests to one leader to queue.
const QUEUE_WAIT: Duration = Duration::from_secs(30);

/// [`read_together`] with `node`'s read-index requests to other groups' leaders held
/// (`Node::hold_leader_indexes`) until two wait for one leader, then let go: the requests a
/// round queues behind each other then go together, rather than only when the runner happens to
/// start them while another is in flight. A slow or busy runner spaces the access checks out, and
/// each could find its leader idle and go alone.
async fn read_together_queued(node: &Arc<Node>, clients: &[Arc<Client>]) {
    node.hold_leader_indexes(true);
    let reads = tokio::spawn({
        let clients = clients.to_vec();
        async move { read_together(&clients).await }
    });
    let queued = tokio::time::timeout(QUEUE_WAIT, async {
        while node.longest_leader_index_queue() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    node.hold_leader_indexes(false);
    assert!(
        queued.is_ok(),
        "no two read-index requests to one leader queued in {QUEUE_WAIT:?}"
    );
    reads.await.expect("the reads answer");
}

/// Access checks made together on a follower ask root's leader, and the session groups' leaders,
/// in fewer requests than groups: rounds of several groups led by one peer go in one
/// `internal/read-index`. Every group gets an index, and a session ended through another node is
/// refused on the follower at once. Before, each round of each group was its own request. The
/// follower's requests are held until two wait for one leader (`read_together_queued`), so the
/// count does not depend on the runner starting the checks close enough together.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_asks_one_leader_about_several_groups_in_one_request() {
    let c = Cluster::start(3).await;
    let follower = (root_leader(&c) + 1) % 3;
    let clients = sessions_on(&c, follower).await;
    let node = &c.nodes[follower].as_ref().unwrap().node;
    let before = node.leader_index_counts();
    read_together_queued(node, &clients).await;
    let after = node.leader_index_counts();
    let (requests, groups) = (
        after.requests - before.requests,
        after.groups - before.groups,
    );
    assert!(
        requests < groups,
        "{groups} groups' read indexes took {requests} requests"
    );
    assert_eq!(
        after.unanswered, before.unanswered,
        "a leader named no index for some group"
    );

    // Freshness holds through the shared requests: a session ended through root's leader is
    // refused on the follower straight after.
    let ended = &clients[0];
    let session = ended.session().await.expect("signed in");
    let elsewhere = c.client(root_leader(&c));
    elsewhere.use_session(session).await;
    let _out = elsewhere.auth().logout().await.expect("logs out");
    let refused = ended.auth().me().await;
    assert!(
        refused.is_err(),
        "a session ended on another node still read: {refused:?}"
    );
}

/// A peer with no `internal/read-index` (a release before it, through a rollout) answers `404`:
/// its groups are asked one by one instead, and every access check still gets its index. Without
/// the fallback every grouped request would come back with none, and each check would go ahead
/// on a state it could not show fresh. Held as the test above holds them, the requests queued
/// together are sure to try the route.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_peer_without_the_route_is_asked_group_by_group() {
    let c = Cluster::start(3).await;
    for r in c.nodes.iter().flatten() {
        r.node.set_read_index_route_gone(true);
    }
    let follower = (root_leader(&c) + 1) % 3;
    let clients = sessions_on(&c, follower).await;
    let node = &c.nodes[follower].as_ref().unwrap().node;
    let before = node.leader_index_counts();
    read_together_queued(node, &clients).await;
    let after = node.leader_index_counts();
    assert_eq!(
        after.unanswered, before.unanswered,
        "groups asked of a peer without the route got no index"
    );
    let (requests, groups) = (
        after.requests - before.requests,
        after.groups - before.groups,
    );
    // A grouped request refused `404` costs one request more than the groups it named, which
    // then go one each: more requests than groups shows the route was tried and refused.
    assert!(
        requests > groups,
        "{groups} groups took {requests} requests: no grouped request was refused"
    );
}

/// A call sent through a follower as the leader of the app, its organization and root stops
/// answering is served by the leaders that follow, without a refusal: a question to the old
/// leader ends once this node's Raft state names a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_sent_as_its_groups_leader_freezes_is_served_by_the_next() {
    let c = Cluster::start(3).await;
    let frozen = root_leader(&c);
    let node = |i: usize| Arc::clone(&c.nodes[i].as_ref().unwrap().node);
    let old = node(frozen);
    let id = old.config.node_id;
    let follower = (frozen + 1) % 3;
    let (alice, _pk) = signed_up(&c, follower, "alice").await;
    let bundle = alice.packages().bundle_put(harness::kv_wasm()).await;
    let body = json!({ "name": "kv", "bundle": bundle.unwrap().hash });
    let app = alice.apps().create(typed(body)).await.unwrap().app_id;
    let org = old.sys(|s| s.apps.records[&app].org.clone());
    let leads = |i: usize| {
        let tenant = node(i).tenant_replica(&org);
        tenant.is_some_and(|g| g.status().is_leader)
    };
    for i in 0..3 {
        if i != frozen && leads(i) {
            let group = node(i).tenant_replica(&org).unwrap();
            group.hand_lead_to(id).await.unwrap();
        }
        if i != frozen && c.app_leader(&app) == Some(i) {
            node(i)
                .hosted(&app)
                .unwrap()
                .hand_lead_to(id)
                .await
                .unwrap();
        }
    }
    poll::until(EVENTUALLY, "one node leads them all", || {
        leads(frozen) && c.app_leader(&app) == Some(frozen) && old.system.status().is_leader
    })
    .await;
    let set = |value| call_once(&alice, &app, "set", json!({ "key": "k", "value": value }));
    let _ok = set("before").await.unwrap();

    let url = old.config.public_url.clone();
    for i in (0..3).filter(|i| *i != frozen) {
        testing::hold_raft_from(&node(i).config.public_url, id, true);
    }
    testing::freeze(&url, true);
    let sent = std::time::Instant::now();
    let served = set("after").await;
    let took = sent.elapsed();
    testing::freeze(&url, false);
    for i in (0..3).filter(|i| *i != frozen) {
        testing::hold_raft_from(&node(i).config.public_url, id, false);
    }
    assert!(served.is_ok(), "{served:?} after {took:?}");
}
