//! The byte concurrency caps, the connection caps and the backup limits are cluster quotas (`GET`/`POST /ops/quotas`): their defaults, what a
//! change reads back as through any node, and what the operator is refused.
//! [Quotas](https://calimero-network.github.io/core/protocol/limits/#quotas)

use calimero_client::{Client, Request};
use reqwest::Method;
use serde_json::{json, Value};

use crate::harness;

use harness::{signed_up, typed, wire, Cluster};

const DEFAULTS: [(&str, u64); 15] = [
    ("maxBodiesPerAccount", 2),
    ("maxViewStreamsPerNode", 16),
    ("maxViewStreamsPerAccount", 4),
    ("maxViewStreamsPerApp", 8),
    ("maxAnonymousViewStreamsPerApp", 2),
    ("maxAnonymousViewStreamsPerNode", 8),
    ("maxEgressStartsPerMinute", 120),
    ("maxClientConnectionsPerNode", 8_192),
    ("maxReservedConnectionsPerNode", 8_192),
    ("backupKeptDays", 7),
    ("deletedAppBackupKeptDays", 7),
    ("restoreFilesKeptHours", 24),
    ("maxRestoreBuildHours", 6),
    ("backupLogBytesPerApp", 256 << 20),
    ("backupLogBytesPerNode", 4 << 30),
];

async fn read(ops: &Client) -> Value {
    ops.ops().quotas_get().await.map(wire).unwrap()
}

async fn set(ops: &Client, change: Value) -> Result<(), Box<calimero_client::Error>> {
    ops.ops()
        .quotas_set(typed(change), Some(&harness::operator_sign))
        .await
        .map(drop)
        .map_err(Box::new)
}

async fn refused(ops: &Client, change: Value, field: &str) {
    let before = read(ops).await;
    let e = set(ops, change).await.unwrap_err();
    assert_eq!(e.code(), Some("BAD_REQUEST"), "{e}");
    assert!(e.to_string().contains(field), "{field} not named: {e}");
    assert_eq!(read(ops).await, before, "a refused change changes nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fresh_cluster_has_the_caps_the_limiters_had() {
    let c = Cluster::start(3).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let q = read(&ops).await;
    for (name, default) in DEFAULTS {
        assert_eq!(q[name], json!(default), "{name}: {q}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_change_reads_back_through_another_node_and_keeps_the_others() {
    let c = Cluster::start(3).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    set(
        &ops,
        json!({ "maxViewStreamsPerApp": 6, "maxBodiesPerAccount": 5 }),
    )
    .await
    .unwrap();
    set(&ops, json!({ "maxEgressStartsPerMinute": 10 }))
        .await
        .unwrap();
    let other = c.client(2);
    other.use_api_key("ops-secret").await;
    let q = read(&other).await;
    assert_eq!(q["maxViewStreamsPerApp"], json!(6), "{q}");
    assert_eq!(q["maxBodiesPerAccount"], json!(5), "{q}");
    assert_eq!(q["maxEgressStartsPerMinute"], json!(10), "{q}");
    assert_eq!(
        q["maxViewStreamsPerNode"],
        json!(16),
        "an unnamed cap stays: {q}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cap_of_zero_past_its_maximum_or_past_the_node_s_is_refused_naming_it() {
    let c = Cluster::start(3).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    refused(
        &ops,
        json!({ "maxBodiesPerAccount": 0 }),
        "maxBodiesPerAccount",
    )
    .await;
    refused(
        &ops,
        json!({ "maxBodiesPerAccount": 65 }),
        "maxBodiesPerAccount",
    )
    .await;
    refused(
        &ops,
        json!({ "maxViewStreamsPerNode": 4097 }),
        "maxViewStreamsPerNode",
    )
    .await;
    refused(
        &ops,
        json!({ "maxEgressStartsPerMinute": 0 }),
        "maxEgressStartsPerMinute",
    )
    .await;
    refused(
        &ops,
        json!({ "maxViewStreamsPerAccount": 17 }),
        "maxViewStreamsPerAccount",
    )
    .await;
    refused(
        &ops,
        json!({ "maxViewStreamsPerApp": 17 }),
        "maxViewStreamsPerApp",
    )
    .await;
    refused(
        &ops,
        json!({ "maxAnonymousViewStreamsPerApp": 9 }),
        "maxAnonymousViewStreamsPerApp",
    )
    .await;
    refused(
        &ops,
        json!({ "maxViewStreamsPerNode": 4 }),
        "maxViewStreamsPerApp",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_cap_or_backup_limit_out_of_its_range_is_refused_naming_it() {
    let c = Cluster::start(1).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    for (field, value) in [
        ("maxClientConnectionsPerNode", 0),
        ("maxClientConnectionsPerNode", 12_289),
        ("maxReservedConnectionsPerNode", 1_023),
        ("maxReservedConnectionsPerNode", 8_193),
        ("backupKeptDays", 6),
        ("backupKeptDays", 31),
        ("deletedAppBackupKeptDays", 31),
        ("restoreFilesKeptHours", 23),
        ("maxRestoreBuildHours", 25),
        ("backupLogBytesPerApp", 1 << 20),
        ("backupLogBytesPerNode", 65_u64 << 30),
    ] {
        refused(&ops, json!({ field: value }), field).await;
    }
    let app_over_node =
        json!({ "backupLogBytesPerApp": 2_u64 << 30, "backupLogBytesPerNode": 1 << 30 });
    refused(&ops, app_over_node, "backupLogBytesPerNode").await;
}

/// An earlier release would drop it, and refuse the entry it is signed in.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_connection_cap_or_backup_limit_waits_until_every_node_runs_this_release() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.release = if cfg.node_id == 3 { "0.9.0" } else { "1.0.0" }.into();
    })
    .await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let changed = [2_048_u64, 2_048, 8, 8, 25, 7, 128 << 20, 8 << 30];
    for ((field, default), other) in DEFAULTS[7..].iter().zip(changed) {
        let e = set(&ops, json!({ *field: other })).await.unwrap_err();
        assert_eq!(e.code(), Some("UPGRADE_PENDING"), "{field}: {e}");
        set(&ops, json!({ *field: default })).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_that_names_no_cap_is_refused_and_only_the_operator_may_set_one() {
    let c = Cluster::start(3).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let e = ops
        .transport()
        .approved(
            Request::new(Method::POST, "ops/quotas").json(json!({ "maxBodiesPerAcount": 1 })),
            None,
            Some(&harness::operator_sign),
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("maxBodiesPerAcount"), "{e}");
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    assert!(set(&alice, json!({ "maxBodiesPerAccount": 1 }))
        .await
        .is_err());
    assert_eq!(read(&ops).await["maxBodiesPerAccount"], json!(2));
}
