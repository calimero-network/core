//! Run groups through a cluster: the budget a call states over HTTP reaches the call's entry and
//! the group app code creates, and every bad budget is refused before anything runs.

#![allow(
    clippy::result_large_err,
    reason = "the helper passes on calimero_client::Error as the client returns it"
)]

use calimero_client::{Client, Request};
use calimero_node::Node;
use serde_json::{json, Value};

use crate::common;
use common::{home_org, mpk_with, signed_up, typed, wire, Cluster, PUBLISHER};

async fn cluster_with_app() -> (Cluster, Client, String) {
    let both = common::components("fixture-compute");
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (owner, _pk) = signed_up(&c, 0, "owner").await;
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let compute = both.compute.expect("a compute component");
    let _installed = owner
        .packages()
        .upload(
            mpk_with("com.test.compute", "1.0.0", &both.app, Some(&compute), &key),
            Some(&home_org(&owner).await),
        )
        .await
        .unwrap();
    let created = owner
        .apps()
        .create(typed(
            json!({ "name": "compute", "package": "com.test.compute", "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    (c, owner, app)
}

async fn open_group(owner: &Client, app: &str, body: Value) -> calimero_client::Result<Value> {
    owner
        .transport()
        .json(
            Request::new(
                reqwest::Method::POST,
                format!("apps/{app}/intents").as_str(),
            )
            .json(body),
        )
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_budget_a_call_states_over_http_is_the_budget_of_the_group_it_creates() {
    let (c, owner, app) = cluster_with_app().await;
    let stated = json!({ "fuel": "1000", "wallMs": "60000" });
    let body = json!({ "method": "openGroup", "args": { "fuel": "10" }, "maxUsage": stated });
    let answer = open_group(&owner, &app, body).await.unwrap();
    let group = answer["result"].as_str().unwrap().to_owned();
    assert!(group.starts_with('g'), "{answer}");

    let leader = c.app_leader(&app).unwrap();
    let node: &Node = &c.nodes[leader].as_ref().unwrap().node;
    let max = node
        .hosted(&app)
        .unwrap()
        .read_local(|m, _| m.run_group(&group).unwrap().budget.max);
    assert_eq!((max.fuel, max.wall_ms), (10, 60_000));

    let unstated = json!({ "method": "openGroup", "args": {} });
    let answer = open_group(&owner, &app, unstated).await.unwrap();
    assert_eq!(answer["result"], "refused:MAX_USAGE_REQUIRED", "{answer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_bad_budget_is_refused_at_the_route_before_anything_runs() {
    let (_c, owner, app) = cluster_with_app().await;
    for bad in [
        json!({ "fuel": "0", "wallMs": "1" }),
        json!({ "fuel": "-1", "wallMs": "1" }),
        json!({ "fuel": "1.5", "wallMs": "1" }),
        json!({ "fuel": 5, "wallMs": "1" }),
        json!({ "fuel": "99999999999999999999999", "wallMs": "1" }),
        json!({ "fuel": "1" }),
    ] {
        let body = json!({ "method": "openGroup", "args": {}, "maxUsage": bad });
        let e = open_group(&owner, &app, body).await.unwrap_err();
        assert_eq!(e.code(), Some("BAD_MAX_USAGE"), "{bad}: {e}");
    }
    // A view reached through `/methods` judges the budget too, though it starts nothing.
    let view = owner
        .transport()
        .json(
            Request::new(
                reqwest::Method::POST,
                format!("apps/{app}/methods/outcome").as_str(),
            )
            .json(json!({ "args": { "run": "r" }, "maxUsage": { "fuel": "0", "wallMs": "1" } })),
        )
        .await
        .unwrap_err();
    assert_eq!(view.code(), Some("BAD_MAX_USAGE"), "{view}");
}
