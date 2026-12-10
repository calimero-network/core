//! A replica that does not lead an app names its leader on the calls it forwards, and a client
//! that follows it sends the method's next calls there while that answers faster; views stay
//! on the node the client connected to
//! ([Clients are sent to the leader](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-the-leader)).

use std::sync::atomic::Ordering;

use calimero_client::types::ViewsRequestConsistency;
use serde_json::json;

use crate::harness;

use harness::{kv_wasm, signed_up, typed, Cluster};

/// A client connected to a follower and following leaders sends its next calls to the leader
/// once the follower named it: the leader signs their receipts. Its strong views stay on the
/// follower, which runs them after a read index. Once the leader stops, the client's calls go
/// to the follower again and still commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_client_following_leaders_sends_calls_to_the_leader_and_keeps_views() {
    let mut c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let leader = c.app_leader(&app).expect("the app has a leader");
    let follower = (leader + 1) % 3;
    // Node ids are positions from 1.
    let (leader_id, follower_id) = (leader as u64 + 1, follower as u64 + 1);
    let client = c.client(follower);
    let _s = client.sign_in(&mut pk).await.unwrap();
    client.follow_leaders(true);
    let view = || {
        client.apps().view(
            &app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
    };
    let set = |v: &'static str| {
        client.apps().call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": v })),
            None,
            None,
            None,
        )
    };

    // The follower answers the first call and names the leader.
    assert_eq!(set("1").await.unwrap().receipt.node, follower_id);
    // The next goes to the leader (its channel's first call, then its first measurement).
    assert_eq!(set("2").await.unwrap().receipt.node, leader_id);
    assert_eq!(set("3").await.unwrap().receipt.node, leader_id);

    let rounds = || {
        c.nodes[follower]
            .as_ref()
            .map_or(0, |r| r.node.app_read_rounds.load(Ordering::SeqCst))
    };
    let before = rounds();
    let answer = view().await.unwrap();
    assert_eq!(answer.result, json!("3"), "read-your-write");
    assert_eq!(
        answer.receipt.node, follower_id,
        "a view stays on the follower"
    );
    assert!(
        rounds() > before,
        "the follower ran the strong view after a read index"
    );

    // The leader is gone: the client's calls go to the follower again, which forwards them.
    c.stop(leader).await;
    let _set = set("4").await.unwrap();
    assert_eq!(view().await.unwrap().result, json!("4"));
}
