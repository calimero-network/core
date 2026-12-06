//! A backup goes on past a group the node stops holding while it runs.
//!
//! On more than three nodes an organization's tenant group lives on its voters and its
//! apps' replicas only, and any other node drops its copy after `TENANT_DROP_GRACE`
//! ([replication](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/replication.mdx)).
//! A backup lists the groups the node holds, then snapshots each in turn: a group dropped
//! in between answers `raft stopped`. Before, that failed the whole `POST /ops/backup` and
//! skipped every group after it.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use calimero_node::testing;
use serde_json::json;

use crate::harness;
use harness::{signed_up, Cluster};

/// How long an organization's tenant group takes to found and to reach its learners.
const FOUNDED: Duration = Duration::from_secs(30);

/// Node 4 holds an organization's tenant group only as a replica of its app. A backup of
/// every group on node 4 lists its groups, the app is deleted, node 4 drops the tenant
/// group, and the backup goes on: it answers which groups it backed up and that it
/// skipped the ones node 4 no longer holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_skips_a_group_dropped_from_the_node_while_it_runs() {
    // Dense: the test names the nodes that vote in the organization and replicate its app.
    let c = Cluster::start_dense(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;

    // The organization's tenant group votes on nodes 1-3 ...
    testing::never_place(&c.name, &[4, 5]);
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let voted = |want: &BTreeSet<u64>| {
        c.nodes.iter().flatten().any(|r| {
            r.node
                .tenant_voters(&org)
                .is_some_and(|v| v.into_iter().collect::<BTreeSet<u64>>() == *want)
        })
    };
    harness::poll::until(FOUNDED, "the organization votes on nodes 1-3", || {
        voted(&BTreeSet::from([1, 2, 3]))
    })
    .await;

    // ... and its app is replicated on nodes 3-5, so nodes 4 and 5 hold the tenant group
    // as learners, for the app alone.
    testing::never_place(&c.name, &[1, 2]);
    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .unwrap()
        .hash;
    let app = alice
        .apps()
        .create(harness::typed(
            json!({ "name": "kv", "bundle": &bundle, "org": &org }),
        ))
        .await
        .unwrap()
        .app_id;
    let n4 = Arc::clone(&c.nodes[3].as_ref().unwrap().node);
    harness::poll::until(FOUNDED, "node 4 holds the app and its organization", || {
        n4.hosted(&app).is_some() && n4.hosts_tenant(&org)
    })
    .await;

    // Node 4's backup of every group it holds lists them, then waits.
    let dir = n4.config.backup_dir.clone().unwrap();
    testing::hold_backups(&dir);
    let ops = c.client(3);
    ops.use_api_key("ops-secret").await;
    let backup = tokio::spawn(async move { ops.ops().backup(Some(true)).await });
    harness::poll::until(FOUNDED, "node 4's backup listed its groups", || {
        testing::backup_held(&dir)
    })
    .await;

    // The app goes, so node 4 is no longer meant to hold the organization, and drops it.
    let _gone = alice.apps().delete(&app).await.unwrap();
    let grace = n4.config.tenant_drop_grace + FOUNDED;
    harness::poll::until(
        grace,
        "node 4 dropped the organization's tenant group",
        || !n4.hosts_tenant(&org),
    )
    .await;

    testing::release_backups(&dir);
    let answer = backup.await.unwrap();
    let answer = answer
        .unwrap_or_else(|e| panic!("node 4's backup failed for a group it no longer holds: {e}"));
    eprintln!("node 4's backup answered {answer:?}");

    let (backed_up, skipped, behind) = (
        answer.backed_up.clone().unwrap_or_default(),
        answer.skipped.clone().unwrap_or_default(),
        answer.behind.clone().unwrap_or_default(),
    );
    let tenant = calimero_node::backup::tenant_subject(&org);
    assert!(
        skipped.contains(&tenant),
        "the answer names the tenant group node 4 dropped as skipped: {answer:?}"
    );
    assert!(
        !backed_up.contains(&tenant),
        "node 4 backed up no copy of the dropped tenant group: {answer:?}"
    );
    // Every group node 4 still holds is backed up, or named behind: the dropped one ended
    // nothing after it.
    let named: BTreeSet<&str> = backed_up
        .iter()
        .chain(behind.iter().map(|b| &b.subject))
        .map(String::as_str)
        .collect();
    assert!(
        named.contains("system"),
        "the system group's backup is named: {answer:?}"
    );
    // A system member hosts every session group.
    for k in 0..calimero_node::system::shard::SESSION_SHARDS {
        let subject = calimero_node::backup::session_subject(k);
        assert!(
            named.contains(subject.as_str()),
            "session group {k}, still on node 4, is backed up: {answer:?}"
        );
    }
}
