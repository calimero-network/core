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

use calimero_client::Request;
use calimero_node::testing;
use reqwest::Method;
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

/// The backup files of `app` in backup directory `dir`, by name.
fn app_backups(dir: &std::path::Path, app: &str) -> BTreeSet<String> {
    std::fs::read_dir(dir.join(app))
        .map(|d| {
            d.filter_map(Result::ok)
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n.ends_with(".snap"))
                .collect()
        })
        .unwrap_or_default()
}

/// A restore moves an app to a new group, and the node holds the old one beside it until its
/// next reconcile drops it. A backup of every group taken then lists the app once, under the
/// group it is in now: the old group's snapshot is not backed up under the app, and the answer
/// never names the app both backed up and skipped (as it did when the old group was dropped
/// while the backup ran).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_takes_only_the_group_an_app_was_restored_into() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .unwrap()
        .hash;
    let app = alice
        .apps()
        .create(harness::typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .unwrap()
        .app_id;
    for v in ["1", "2", "3"] {
        let _i = alice
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "a", "value": v })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
    }
    let at = harness::poll::found(harness::poll::EVENTUALLY, "the app has a leader", || {
        c.app_leader(&app)
    })
    .await;
    let node = Arc::clone(&c.nodes[at].as_ref().unwrap().node);
    let dir = node.config.backup_dir.clone().unwrap();
    let _first = node.backup_everything().await.unwrap();
    let name = app_backups(&dir, &app)
        .pop_last()
        .expect("a backup of the app on its leader");
    let old = node.hosted(&app).unwrap().id();
    // Written after the backup: the old group applied more than the restored one starts from.
    for v in ["4", "5", "6"] {
        let _i = alice
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "a", "value": v })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
    }

    // The node keeps the old group past the restore.
    testing::keep_app_groups(&node.config.data_dir, true);
    let ops = c.client(at);
    ops.use_api_key("ops-secret").await;
    let out = ops
        .transport()
        .approved(
            Request::new(Method::POST, format!("ops/apps/{app}/restore"))
                .json(json!({ "backup": name })),
            None,
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();
    let new = out["group"].as_u64().unwrap();
    assert!(new > old, "a new group: {out}");
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the node holds the restored group beside the old one",
        || {
            node.sys(|s| s.apps.records[&app].restore.is_none())
                && node.holds_app_group(new)
                && node.holds_app_group(old)
        },
    )
    .await;

    // The backup lists the node's groups with both app groups held, then the old one is dropped.
    let before = app_backups(&dir, &app);
    testing::hold_backups(&dir);
    let backup = {
        let node = Arc::clone(&node);
        tokio::spawn(async move { node.backup_everything().await })
    };
    harness::poll::until(FOUNDED, "the backup listed its groups", || {
        testing::backup_held(&dir)
    })
    .await;
    testing::keep_app_groups(&node.config.data_dir, false);
    harness::poll::until(FOUNDED, "the node dropped the old group", || {
        !node.holds_app_group(old)
    })
    .await;
    testing::release_backups(&dir);
    let answer = backup.await.unwrap().unwrap();
    eprintln!("the backup answered {answer:?}");

    assert!(
        answer.backed_up.contains(&app) && !answer.skipped.contains(&app),
        "the app is backed up, not skipped: {answer:?}"
    );
    // Every backup of the app this one wrote is of the group the app is in now.
    for written in app_backups(&dir, &app).difference(&before) {
        let group = written
            .split('.')
            .nth(1)
            .and_then(|g| g.parse::<u64>().ok());
        assert_eq!(
            group,
            Some(new),
            "{written}: a backup of the app from a group it is not in"
        );
    }
}

/// On more than three nodes the system group's leader may not hold an organization's tenant group:
/// the group's own leader backs it up, and no other node does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_the_system_leader_does_not_hold_is_backed_up_by_its_own_leader() {
    let c = Cluster::start_dense(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let nodes: Vec<_> = c
        .nodes
        .iter()
        .flatten()
        .map(|r| Arc::clone(&r.node))
        .collect();
    let system = nodes
        .iter()
        .find(|n| n.system.status().is_leader)
        .map(|n| n.config.node_id)
        .unwrap();
    let org = {
        testing::never_place(&c.name, &[system, system % 5 + 1]);
        let made = alice.orgs().create("Acme", None, None).await.unwrap();
        made.org_id
    };
    let at = |id: u64| &nodes[usize::try_from(id).unwrap() - 1];
    // Its copy, if it opened one, is kept a while after it knows that the group votes elsewhere.
    harness::poll::until(FOUNDED, "the organization is placed elsewhere", || {
        at(system).sys(|s| {
            let group = s.tenant_groups.get(&org);
            let voters = group.and_then(|g| s.group_voters.get(g).or_else(|| s.founding.get(g)));
            voters.is_some_and(|v| !v.contains(&system))
        }) && at(system).tenant_status(&org).is_none()
    })
    .await;
    let leader = harness::poll::found(FOUNDED, "the organization's group has a leader", || {
        nodes
            .iter()
            .find(|n| n.tenant_status(&org).is_some_and(|s| s.is_leader))
            .map(|n| n.config.node_id)
    })
    .await;
    assert!(
        at(system).system.status().is_leader,
        "the system leader moved"
    );

    let subject = calimero_node::backup::tenant_subject(&org);
    let mut by = Vec::new();
    for n in &nodes {
        let report = n.backup().await.unwrap();
        if report.backed_up.contains(&subject) {
            by.push(n.config.node_id);
        }
    }
    assert_eq!(by, [leader]);
}

/// Where the system group's leader holds an organization's group another node leads, only that
/// node backs it up: two at once could leave no clear newest backup.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_led_elsewhere_is_not_backed_up_by_the_system_leader_too() {
    let c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let nodes: Vec<_> = c
        .nodes
        .iter()
        .flatten()
        .map(|r| Arc::clone(&r.node))
        .collect();
    let system = nodes.iter().find(|n| n.system.status().is_leader).unwrap();
    let mut led_elsewhere = None;
    for i in 0..12 {
        let org = alice
            .orgs()
            .create(&format!("Org {i}"), None, None)
            .await
            .unwrap()
            .org_id;
        let leader = harness::poll::found(FOUNDED, "the organization's group has a leader", || {
            system.tenant_status(&org).and_then(|s| s.leader)
        })
        .await;
        if leader != system.config.node_id {
            led_elsewhere = Some(org);
            break;
        }
    }
    let org = led_elsewhere.expect("an organization another node leads");
    let subject = calimero_node::backup::tenant_subject(&org);
    let report = system.backup().await.unwrap();
    assert!(!report.backed_up.contains(&subject), "{report:?}");
}
