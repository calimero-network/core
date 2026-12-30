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

pub(crate) type Nodes = Vec<Arc<calimero_node::Node>>;

pub(crate) fn nodes(c: &Cluster) -> Nodes {
    let running = c.nodes.iter().flatten();
    running.map(|r| Arc::clone(&r.node)).collect()
}

/// Waits until the cluster version says that every node backs up the organizations it leads.
pub(crate) async fn tenant_leaders_back_up(nodes: &Nodes) {
    let supported = calimero_node::system::cluster_version::supported();
    for _ in 0..200 {
        let raised = |n: &Arc<calimero_node::Node>| {
            n.sys(|s| s.cluster_version.as_deref() == Some(supported))
        };
        if nodes.iter().all(raised) {
            return;
        }
        for n in nodes {
            let _pass = n.raise_cluster_version_once().await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the cluster version was not raised");
}

fn system_leader(nodes: &Nodes) -> Arc<calimero_node::Node> {
    let leads = |n: &&Arc<calimero_node::Node>| n.system.status().is_leader;
    Arc::clone(nodes.iter().find(leads).unwrap())
}

/// A new organization whose group `node` holds, and leads or not as `led` says.
pub(crate) async fn org_led(
    alice: &calimero_client::Client,
    node: &calimero_node::Node,
    led: bool,
) -> String {
    for i in 0..20 {
        let name = format!("Org {i}");
        let made = alice.orgs().create(&name, None, None).await.unwrap();
        let leader = harness::poll::found(FOUNDED, "the organization's group has a leader", || {
            node.tenant_status(&made.org_id).and_then(|s| s.leader)
        })
        .await;
        if (leader == node.config.node_id) == led {
            return made.org_id;
        }
    }
    panic!("no organization led as asked");
}

/// Whether `node` has applied some of the session groups and of the organizations `orgs`.
pub(crate) fn holds_some_of(node: &calimero_node::Node, orgs: &[String]) -> bool {
    let some = |s: Option<calimero_log::Status>| s.is_some_and(|s| s.applied > 0);
    let mut shards = 0..calimero_node::system::shard::SESSION_SHARDS;
    shards.all(|k| some(node.session_status(k)))
        && orgs.iter().all(|org| some(node.tenant_status(org)))
}

/// Moves the lead of organization `org`'s group from node `first` (from 0) to another, which it
/// returns. `first` hears nothing more of the group, so it stays behind.
pub(crate) async fn lead_moves(c: &Cluster, nodes: &Nodes, org: &str, first: usize) -> usize {
    let status = |i: usize| nodes[i].tenant_status(org).unwrap();
    testing::hold_raft(&c.urls[first], status(first).group, true);
    // Its voters refuse a vote while they still hear from the leader, so it is asked for again.
    for i in 0..60 {
        if i % 5 == 0 {
            nodes[(first + 1) % nodes.len()].stand_for_tenant(org).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let next = (0..nodes.len()).find(|n| *n != first && status(*n).is_leader);
        if let Some(next) = next.filter(|_| !status(first).is_leader) {
            return next;
        }
    }
    panic!("the organization's group did not change leader");
}

/// The nodes whose own backup takes organization `org`.
async fn backed_up_by(nodes: &Nodes, org: &str) -> Vec<u64> {
    let subject = calimero_node::backup::tenant_subject(org);
    let mut by = Vec::new();
    for n in nodes {
        let report = n.backup().await.unwrap();
        if report.backed_up.contains(&subject) {
            by.push(n.config.node_id);
        }
    }
    by
}

/// On more than three nodes the system group's leader may not hold an organization's tenant group:
/// the group's own leader backs it up, and no other node does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_the_system_leader_does_not_hold_is_backed_up_by_its_own_leader() {
    let c = Cluster::start_dense(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let nodes = nodes(&c);
    tenant_leaders_back_up(&nodes).await;
    let leads = system_leader(&nodes);
    let system = leads.config.node_id;
    testing::never_place(&c.name, &[system, system % 5 + 1]);
    let made = alice.orgs().create("Acme", None, None).await.unwrap();
    let org = made.org_id;
    // Its copy, if it opened one, is kept a while after it knows that the group votes elsewhere.
    harness::poll::until(FOUNDED, "the organization is placed elsewhere", || {
        leads.sys(|s| {
            let group = s.tenant_groups.get(&org);
            let voters = group.and_then(|g| s.group_voters.get(g).or_else(|| s.founding.get(g)));
            voters.is_some_and(|v| !v.contains(&system))
        }) && leads.tenant_status(&org).is_none()
    })
    .await;
    let leader = harness::poll::found(FOUNDED, "the organization's group has a leader", || {
        let leads =
            |n: &&Arc<calimero_node::Node>| n.tenant_status(&org).is_some_and(|s| s.is_leader);
        nodes.iter().find(leads).map(|n| n.config.node_id)
    })
    .await;
    assert!(leads.system.status().is_leader, "the system leader moved");
    assert_eq!(backed_up_by(&nodes, &org).await, [leader]);
}

/// One node backs an organization up while a cluster is being upgraded and after it: the system
/// group's leader while a node of an earlier release is in it, which knows no other rule, and the
/// organization's own leader from then on. Two at once could leave no clear newest backup.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_node_backs_an_organization_up_before_and_after_every_node_is_upgraded() {
    let c = Cluster::start_dense_with(3, |config| {
        if config.node_id == 3 {
            testing::advertise_cluster_version(&config.public_url, Some("1.0.3"));
        }
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let nodes = nodes(&c);
    let system = system_leader(&nodes);
    let org = org_led(&alice, &system, false).await;
    let leader = system.tenant_status(&org).unwrap().leader.unwrap();
    assert_eq!(backed_up_by(&nodes, &org).await, [system.config.node_id]);

    testing::advertise_cluster_version(&c.urls[2], None);
    tenant_leaders_back_up(&nodes).await;
    assert_eq!(backed_up_by(&nodes, &org).await, [leader]);
}

/// The system group's backup is a snapshot file until every node reads a compressed copy; a
/// founding then takes the copy beside the older files.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_system_group_s_backup_is_compressed_once_every_node_is_upgraded() {
    let mut c = Cluster::start_dense_with(3, |config| {
        if config.node_id == 3 {
            testing::advertise_cluster_version(&config.public_url, Some("1.0.18"));
        }
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let made = alice.orgs().create("Acme", None, None).await.unwrap();
    // A state of a few KiB is padded to about what it was.
    for n in 0..40 {
        let _account = signed_up(&c, 0, &format!("member-{n}")).await;
    }
    let all = nodes(&c);
    let system = system_leader(&all);
    let dir = system.config.backup_dir.clone().unwrap();
    let ops = c.client(usize::try_from(system.config.node_id).unwrap() - 1);
    ops.use_api_key("ops-secret").await;
    let newest = || async {
        let report = system.backup_everything().await.unwrap();
        assert!(report.unreadable.is_empty(), "{report:?}");
        let page = ops.ops().groups(None, None).await.map(harness::wire);
        let page = page.unwrap();
        let mut items = page["items"].as_array().unwrap().iter();
        let root = items.find(|g| g["family"] == "root").unwrap();
        assert_eq!(root["backup"]["good"], true, "{root}");
        let key = system.cluster_key();
        calimero_node::backup::find_newest(&dir, key, "system", |_, _| true).unwrap()
    };
    let before = newest().await;
    assert_eq!(before.format(), 1);

    testing::advertise_cluster_version(&c.urls[2], None);
    tenant_leaders_back_up(&all).await;
    let after = newest().await;
    assert_eq!(after.format(), 2);
    let bytes = |f: &calimero_node::backup::Found| f.path.metadata().unwrap().len();
    let sizes = (bytes(&before), bytes(&after));
    assert!(sizes.1 * 2 < sizes.0, "{sizes:?}");
    let report = system.backup_everything().await.unwrap();
    assert!(
        report.backed_up.contains(&"system".to_owned()),
        "{report:?}"
    );

    let kept = tempfile::tempdir().unwrap();
    crate::restore::collect(&dir, kept.path());
    let name = c.name.clone();
    drop((system, all));
    for i in 0..3 {
        c.stop(i).await;
    }
    let new = crate::restore::found_again(&name, kept.path()).await;
    let node = &new.nodes[0].as_ref().unwrap().node;
    assert!(node.sys(|s| s.orgs.records.contains_key(&made.org_id)));
}

/// Five nodes, of which three vote in the system group: its leader, the other two voters, and the
/// two that do not vote, which can stop without it.
struct Five {
    c: Cluster,
    alice: calimero_client::Client,
    pk: calimero_identity::testing::SoftAuthenticator,
    system: Arc<calimero_node::Node>,
    stay: Vec<u64>,
    stop: Vec<u64>,
}

async fn five() -> Five {
    let wait = Duration::from_millis(500);
    let c = Cluster::start_dense_with(5, |config| config.read_wait = wait).await;
    let (alice, pk) = signed_up(&c, 0, "alice").await;
    let nodes = nodes(&c);
    tenant_leaders_back_up(&nodes).await;
    let system = system_leader(&nodes);
    // All five vote in it, so it keeps its majority without any two of them.
    assert_eq!(system.system.status().voters.len(), 5);
    let mut stay: Vec<u64> = (1..=5).collect();
    stay.retain(|id| *id != system.config.node_id);
    let stop = stay.split_off(2);
    Five {
        c,
        alice,
        pk,
        system,
        stay,
        stop,
    }
}

impl Five {
    /// A new organization that no node of `not_on` votes in.
    async fn org(&self, not_on: &[u64]) -> String {
        testing::never_place(&self.c.name, not_on);
        let made = self.alice.orgs().create("Acme", None, None).await.unwrap();
        harness::poll::until(FOUNDED, "the organization has its voters", || {
            let running = self.c.nodes.iter().flatten();
            let mut voters = running.filter_map(|r| r.node.tenant_voters(&made.org_id));
            voters.any(|v| v.len() == 3 && !v.iter().any(|id| not_on.contains(id)))
        })
        .await;
        made.org_id
    }

    /// A new organization the system group's leader learns, for an app it hosts, and has no vote in.
    async fn org_it_learns(&self) -> String {
        let id = self.system.config.node_id;
        let org = self.org(&[id, self.stay[0]]).await;
        let others: Vec<u64> = (1..=5).filter(|n| *n != id).collect();
        testing::never_place(&self.c.name, &others);
        let bundle = self.alice.packages().bundle_put(harness::kv_wasm()).await;
        let made = self.alice.apps().create(harness::typed(
            json!({ "name": "kv", "bundle": bundle.unwrap().hash, "org": &org }),
        ));
        let app = made.await.unwrap().app_id;
        harness::poll::until(FOUNDED, "the system leader learns the organization", || {
            let status = self.system.tenant_status(&org);
            self.system.hosted(&app).is_some()
                && status.is_some_and(|s| !s.voters.contains(&id) && s.leader.is_some())
        })
        .await;
        org
    }

    /// Stops the two nodes of `stop`, two of `org`'s three voters, so no leader of it answers,
    /// and checks that the system group's leader then backs `org` up and says that its copy is
    /// unconfirmed.
    async fn stands_in(mut self, org: &str) {
        let subject = calimero_node::backup::tenant_subject(org);
        // With the others gone it gets nothing more of the group, and backs up only what it holds.
        harness::poll::until(FOUNDED, "the system leader holds some of it", || {
            (self.system.tenant_status(org)).is_some_and(|s| s.applied > 0)
        })
        .await;
        for id in self.stop {
            self.c.crash(usize::try_from(id).unwrap() - 1).await;
        }
        // A leader answers for as long as its lease lasts.
        let deadline = tokio::time::Instant::now() + FOUNDED;
        let report = loop {
            let report = self.system.backup().await.unwrap();
            if report.behind.iter().any(|b| b.subject == subject) {
                break report;
            }
            assert!(tokio::time::Instant::now() < deadline, "{report:?}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        assert!(report.backed_up.contains(&subject), "{report:?}");
    }
}

/// The system group's leader stands in for an organization no leader answers for: here as one of
/// the group's voters.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_system_leader_backs_up_an_organization_it_votes_in_whose_leader_is_gone() {
    let five = five().await;
    let org = five.org(&five.stay).await;
    five.stands_in(&org).await;
}

/// ... and as a learner, which goes on naming the leader it last heard from.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_system_leader_backs_up_an_organization_it_learns_from_a_leader_that_is_gone() {
    let five = five().await;
    let org = five.org_it_learns().await;
    let system = Arc::clone(&five.system);
    five.stands_in(&org).await;
    assert!(system.tenant_status(&org).unwrap().leader.is_some());
}

/// ... and leaves the organization to its leader while that one answers, also where its own copy
/// is behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_system_leader_leaves_an_organization_it_learns_slowly_to_the_groups_leader() {
    let mut five = five().await;
    let org = five.org_it_learns().await;
    let (nodes, system) = (nodes(&five.c), &five.system);
    let id = system.config.node_id;
    harness::poll::until(FOUNDED, "the system leader holds some of it", || {
        (system.tenant_status(&org)).is_some_and(|s| s.applied > 0)
    })
    .await;
    let group = system.tenant_status(&org).unwrap().group;
    testing::hold_raft(&five.c.urls[usize::try_from(id).unwrap() - 1], group, true);
    let _renamed = five
        .alice
        .orgs()
        .rename(&org, "Acme 2", Some(&mut five.pk))
        .await
        .unwrap();
    let leads = |n: &&Arc<calimero_node::Node>| n.tenant_status(&org).is_some_and(|s| s.is_leader);
    let leader = nodes.iter().find(leads).unwrap();
    assert_eq!(backed_up_by(&nodes, &org).await, [leader.config.node_id]);
    let report = system.backup().await.unwrap();
    let subject = calimero_node::backup::tenant_subject(&org);
    assert!(report.skipped.contains(&subject), "{report:?}");
    let applied = |n: &calimero_node::Node| n.tenant_status(&org).unwrap().applied;
    assert!(applied(system) < applied(leader), "its copy was not behind");
    assert!(system.system.status().is_leader, "the system leader moved");
}

/// A node whose organization gets another leader after its backup listed it leaves it to that
/// one, although it leads the system group and cannot catch up: its copy would be an older state
/// written later.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_leaves_an_organization_that_changed_leader_to_the_new_one() {
    let wait = Duration::from_millis(500);
    let c = Cluster::start_dense_with(3, |config| config.read_wait = wait).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let nodes = nodes(&c);
    tenant_leaders_back_up(&nodes).await;
    let system = system_leader(&nodes);
    let org = org_led(&alice, &system, true).await;
    let dir = system.config.backup_dir.clone().unwrap();
    testing::hold_backups(&dir);
    let running = {
        let system = Arc::clone(&system);
        tokio::spawn(async move { system.backup().await })
    };
    let held = || testing::backup_held(&dir);
    harness::poll::until(FOUNDED, "the backup listed its groups", held).await;
    let first = usize::try_from(system.config.node_id).unwrap() - 1;
    let _next = lead_moves(&c, &nodes, &org, first).await;
    testing::release_backups(&dir);
    let report = running.await.unwrap().unwrap();
    let subject = calimero_node::backup::tenant_subject(&org);
    assert!(!report.backed_up.contains(&subject), "{report:?}");
    assert!(report.skipped.contains(&subject), "{report:?}");
    assert!(report.backed_up.iter().any(|s| s == "system"), "{report:?}");
}

/// A node backs up an organization's group only once it holds some of it: until then the group is
/// skipped, and the backup its leader wrote stays the newest. What it holds it backs up with every
/// voter of the group gone too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_backup_skips_an_organization_the_node_holds_nothing_of_yet() {
    let store = tempfile::tempdir().unwrap();
    let mut c = Cluster::start_dense_with(5, |config| {
        config.read_wait = Duration::from_millis(500);
        config.backup_dir = Some(store.path().to_owned());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let running = nodes(&c);
    testing::never_place(&c.name, &[4, 5]);
    let org = alice.orgs().create("Acme", None, None).await.unwrap();
    let org = org.org_id;
    let subject = calimero_node::backup::tenant_subject(&org);
    let leader = harness::poll::found(FOUNDED, "the organization's group has a leader", || {
        let leads =
            |n: &&Arc<calimero_node::Node>| n.tenant_status(&org).is_some_and(|s| s.is_leader);
        running.iter().find(leads).cloned()
    })
    .await;
    let report = leader.backup_everything().await.unwrap();
    assert!(report.backed_up.contains(&subject), "{report:?}");
    let written = app_backups(store.path(), &subject);

    // Node 4 is to hold it for its app, and hears nothing of the group yet.
    let group = leader.tenant_status(&org).unwrap().group;
    testing::hold_raft(&c.urls[3], group, true);
    testing::never_place(&c.name, &[1, 2]);
    let bundle = alice.packages().bundle_put(harness::kv_wasm()).await;
    let app = json!({ "name": "kv", "bundle": bundle.unwrap().hash, "org": &org });
    let made = tokio::spawn(async move { alice.apps().create(harness::typed(app)).await });
    let n4 = Arc::clone(&running[3]);
    // Before it runs the app it may host the group for a moment, and drop it again.
    harness::poll::until(FOUNDED, "node 4 hosts the group for its app", || {
        n4.sys_machine(|m| m.apps_on(4).any(|a| a.org == org)) && n4.hosts_tenant(&org)
    })
    .await;
    let report = n4.backup_everything().await.unwrap();
    assert!(report.skipped.contains(&subject), "{report:?}");
    assert!(!report.backed_up.contains(&subject), "{report:?}");
    assert_eq!(app_backups(store.path(), &subject), written);

    testing::hold_raft(&c.urls[3], group, false);
    let _app = made.await.unwrap().unwrap();
    harness::poll::until(FOUNDED, "node 4 holds some of every group", || {
        holds_some_of(&n4, std::slice::from_ref(&org))
    })
    .await;
    drop((running, leader));
    for i in 0..3 {
        c.stop(i).await;
    }
    // A leader answers for as long as its lease lasts.
    let deadline = tokio::time::Instant::now() + FOUNDED;
    let report = loop {
        let report = n4.backup_everything().await.unwrap();
        if report.behind.iter().any(|b| b.subject == subject) {
            break report;
        }
        assert!(tokio::time::Instant::now() < deadline, "{report:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let mut held = vec![subject, "system".to_owned()];
    held.extend(
        (0..calimero_node::system::shard::SESSION_SHARDS)
            .map(calimero_node::backup::session_subject),
    );
    for subject in held {
        assert!(report.backed_up.contains(&subject), "{subject}: {report:?}");
    }
}
