//! Strong views of one app that arrive together share one read-index round
//! ([Strong views](https://calimero-network.github.io/core/protocol/reads/)).

use std::sync::atomic::Ordering;

use calimero_client::types::ViewsRequestConsistency;
use serde_json::json;

use crate::harness;

use harness::{kv_wasm, signed_up, typed, Cluster};

/// 32 strong views of one app, sent together through its leader and through a follower,
/// cost fewer read-index rounds than views: each joins a round begun after it arrived
/// (`Node::app_read_round`). Before, every strong view made a round of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn strong_views_sent_together_share_read_index_rounds() {
    const VIEWS: u64 = 32;
    let c = Cluster::start(3).await;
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
    let _set = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
        )
        .await
        .unwrap();
    let leader = c.app_leader(&app).expect("the app has a leader");
    let follower = (leader + 1) % 3;
    for (name, at) in [("leader", leader), ("follower", follower)] {
        let client = c.client(at);
        let _s = client.sign_in(&mut pk).await.unwrap();
        let rounds = || -> u64 {
            c.nodes
                .iter()
                .flatten()
                .map(|r| r.node.app_read_rounds.load(Ordering::SeqCst))
                .sum()
        };
        let before = rounds();
        let views = (0..VIEWS).map(|_| {
            client.apps().view(
                &app,
                "get",
                Some(json!({ "key": "k" })),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
        });
        for v in futures_util::future::join_all(views).await {
            let _answer = v.unwrap();
        }
        let made = rounds() - before;
        assert!(
            made < VIEWS,
            "{VIEWS} strong views through the {name} made {made} read-index rounds"
        );
    }
}
