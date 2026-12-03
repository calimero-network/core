//! The app's signing key ([What the host offers a cloud run](https://calimero-network.github.io/core/protocol/execution/#what-the-host-offers-a-cloud-run)):
//! `env::sign` and `env::verify` under a key derived from the cluster key and the app, so
//! every node of the cluster checks a tag and no other cluster or app does.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout.

use base64::Engine as _;
use calimero_client::Client;
use serde_json::{json, Value};

use crate::common;
use common::{signed_up, typed, Cluster};

const DATA: &str = "ZGF0YQ";

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

async fn open_kv(alice: &Client, name: &str) -> String {
    let bundle = alice
        .packages()
        .bundle_put(common::component("fixture-kv"))
        .await
        .map(|b| b.hash)
        .unwrap();
    alice
        .apps()
        .create(typed(json!({ "name": name, "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap()
}

async fn view(who: &Client, app: &str, method: &str, args: Value) -> Value {
    who.apps()
        .view(app, method, Some(args), None, None)
        .await
        .unwrap()
        .result
}

async fn verifies(who: &Client, app: &str, data: &str, tag: &Value) -> bool {
    let args = json!({ "data": data, "tag": tag });
    view(who, app, "macVerify", args).await.as_bool().unwrap()
}

/// A tag made by a call on node 1 verifies in a view on node 3, and not for other data, a
/// flipped tag, or another app of the same cluster.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tag_verifies_on_every_node_of_the_cluster_and_only_for_its_app_and_data() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let a = open_kv(&alice, "a").await;
    let b = open_kv(&alice, "b").await;

    let by_call = alice
        .apps()
        .call(
            &a,
            "macSign",
            Some(json!({ "data": DATA })),
            None,
            None,
            None,
        )
        .await
        .unwrap()
        .result;
    let by_view = view(&alice, &a, "macSign", json!({ "data": DATA })).await;
    assert_eq!(by_call, by_view, "a call and a view sign alike");

    let third = c.client(2);
    third.sign_in(&mut pk).await.unwrap();
    assert!(verifies(&third, &a, DATA, &by_view).await);
    assert!(
        !verifies(&third, &a, "ZGF0Yg", &by_view).await,
        "other data"
    );
    let mut raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(by_view.as_str().unwrap())
        .unwrap();
    raw[0] ^= 1;
    assert!(
        !verifies(&third, &a, DATA, &json!(b64(&raw))).await,
        "flipped tag"
    );
    assert!(!verifies(&third, &b, DATA, &by_view).await, "another app");
}

/// A second cluster's key derives another app key: its tag for the same data fails here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_clusters_tag_does_not_verify() {
    let one = Cluster::start(1).await;
    let two = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&one, 0, "alice").await;
    let (zed, _pk2) = signed_up(&two, 0, "zed").await;
    let here = open_kv(&alice, "kv").await;
    let there = open_kv(&zed, "kv").await;

    let foreign = view(&zed, &there, "macSign", json!({ "data": DATA })).await;
    let own = view(&alice, &here, "macSign", json!({ "data": DATA })).await;
    assert_ne!(foreign, own);
    assert!(!verifies(&alice, &here, DATA, &foreign).await);
    assert!(verifies(&alice, &here, DATA, &own).await);
}

/// An action signs too: the tag it stores verifies in a view.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_action_signs_and_its_tag_verifies_in_a_view() {
    let c = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = open_kv(&alice, "kv").await;
    alice
        .apps()
        .call(
            &app,
            "macSignAction",
            Some(json!({ "key": "t", "data": DATA })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let stored = crate::component_cluster::eventually(
        &alice,
        &app,
        "enrichment",
        json!({ "key": "t" }),
        |v| v.is_string(),
    )
    .await;
    let tag: Vec<u8> = serde_json::from_str(stored.as_str().unwrap()).unwrap();
    assert!(verifies(&alice, &app, DATA, &json!(b64(&tag))).await);
}
