//! A replica that does not lead an app names its leader on the calls and strong views it
//! answers, and a client that follows it sends the app's next ones there
//! ([Clients are sent to the leader](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-the-leader)).

use std::sync::atomic::Ordering;

use calimero_client::types::ViewsRequestConsistency;
use serde_json::json;

use crate::harness;

use harness::{kv_wasm, signed_up, typed, Cluster};

/// A client connected to a follower and following leaders sends the app's strong views and
/// calls to the leader after the first answer names it: the follower makes no more read-index
/// rounds for them. Once the leader stops, the client goes back to the follower and its calls
/// still commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_client_following_leaders_sends_calls_and_strong_views_to_the_leader() {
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
    let client = c.client(follower);
    let _s = client.sign_in(&mut pk).await.unwrap();
    client.follow_leaders(true);
    let rounds = |i: usize| {
        c.nodes[i]
            .as_ref()
            .map_or(0, |r| r.node.app_read_rounds.load(Ordering::SeqCst))
    };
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
        )
    };

    // The follower answers the first and names the leader.
    let _first = set("1").await.unwrap();
    let on_follower = rounds(follower);
    let on_leader = rounds(leader);
    for v in ["2", "3", "4"] {
        let _set = set(v).await.unwrap();
        assert_eq!(view().await.unwrap().result, json!(v), "read-your-write");
    }
    assert_eq!(
        rounds(follower),
        on_follower,
        "the follower made read-index rounds for views the leader should have taken"
    );
    assert!(
        rounds(leader) > on_leader,
        "the leader took the strong views"
    );

    // The leader is gone: the client sends to the follower again, which forwards to the new one.
    c.stop(leader).await;
    let _set = set("5").await.unwrap();
    assert_eq!(view().await.unwrap().result, json!("5"));
}
