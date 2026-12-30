//! What a node deletes of apps it does not back up any more: that another node leads now, or that
//! were deleted.

#![allow(clippy::disallowed_methods, reason = "a test may block its thread")]

use super::*;

/// Whether `node` has a full copy of the app that lets another delete its files.
async fn names_a_base(w: &World, node: &Node) -> bool {
    let told = node.told_bases(std::slice::from_ref(&w.app), false).await;
    told.contains_key(&w.app)
}

/// `leader` writes full copies, and all of both is uploaded.
async fn leads_with_a_copy(w: &World, former: &Node, leader: &Arc<Node>) {
    let _last = with_older_files(w, leader).await;
    days_go_by(former).await;
    uploaded(former, now_secs());
    uploaded(leader, now_secs());
}

/// The app's leader has two copies and packs and hands the lead to another node, which writes later
/// ones. Answers both.
async fn led_by_another(w: &World) -> (Arc<Node>, Arc<Node>) {
    let former = w.leader().await;
    let _last = with_older_files(w, &former).await;
    let mut nodes = w.c.nodes.iter().flatten();
    let other = nodes.find(|r| !Arc::ptr_eq(&r.node, &former)).unwrap();
    let other = Arc::clone(&other.node);
    hand_lead_among(w, &other).await;
    leads_with_a_copy(w, &former, &other).await;
    (former, other)
}

/// The uploader of `node` has none of its files.
fn none_uploaded(node: &Node) {
    says(node, |said| said["done"] = json!({}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_former_leaders_files_go_once_the_leader_has_a_copy_that_covers_them() {
    let w = World::new().await;
    let (former, leader) = led_by_another(&w).await;
    let had = (copies(&former, &w.app), pieces(&former, &w.app));
    none_uploaded(&leader);
    assert!(!names_a_base(&w, &leader).await);
    assert_eq!(
        cleaned(&former).await,
        0,
        "no copy of the leader is uploaded"
    );
    uploaded(&leader, now_secs());
    says(&leader, |said| {
        said["answeredAt"] = json!(now_secs() - 3_601)
    });
    assert!(!names_a_base(&w, &leader).await);
    assert_eq!(cleaned(&former).await, 0, "the leader's uploader is silent");
    uploaded(&leader, now_secs());

    assert!(names_a_base(&w, &leader).await);
    let nodes = || w.c.nodes.iter().flatten().map(|r| &r.node);
    let is_third = |n: &&Arc<Node>| !Arc::ptr_eq(n, &former) && !Arc::ptr_eq(n, &leader);
    let third = nodes().find(is_third).unwrap();
    testing::hide_digests(&third.config.public_url, true);
    assert!(!names_a_base(&w, &leader).await);
    assert_eq!(cleaned(&former).await, 0, "one voter tells nothing");
    testing::hide_digests(&third.config.public_url, false);

    differ(&w, &leader, 1, 0).await;
    assert!(!names_a_base(&w, &leader).await);
    assert_eq!(cleaned(&former).await, 0, "the replicas differ");
    decide(&w, &leader).await;
    assert!(!names_a_base(&w, &leader).await);
    assert_eq!(
        cleaned(&former).await,
        0,
        "it was proven before the decision"
    );
    assert_eq!((copies(&former, &w.app), pieces(&former, &w.app)), had);

    // A row in a later pack proves its newest copy again.
    uploading_pass(&leader, now_secs() / 60).await;
    uploaded(&leader, now_secs());
    let newest = copies(&leader, &w.app)[1].last.index;
    let told = leader.told_bases(std::slice::from_ref(&w.app), false).await;
    assert_eq!(told[&w.app].index, newest);
    assert!(cleaned(&former).await > 0);
    assert_eq!(copies(&former, &w.app), []);
    assert_eq!(pieces(&former, &w.app), []);
    assert_eq!(copies(&leader, &w.app).len(), 2);
}

/// After a change of leader each node builds the minutes it backed up, and those between its last pack
/// and the other's first full copy need the files of both.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_leaders_of_a_week_keep_their_own_minutes_until_the_formers_disk_is_short() {
    let w = World::new().await;
    let former = w.leader().await;
    let had = with_two_copies(&w, &former, now_secs() / 60 - 9 * DAY - 11).await;
    let last = had.last().unwrap().0;
    uploading_pass(&former, last + 1).await;
    let before = live_rows(&former, &w.app);
    let mut nodes = w.c.nodes.iter().flatten();
    let leader = nodes.find(|r| !Arc::ptr_eq(&r.node, &former)).unwrap();
    let leader = Arc::clone(&leader.node);
    hand_lead_among(&w, &leader).await;
    w.write(5).await;
    applied_everywhere(&w).await;
    // Minutes apart: an entry counts from as long before its pass as the test took between them.
    let (both, own) = (last + 4, last + 8);
    uploading_pass(&leader, both).await;
    let between = live_rows(&leader, &w.app);
    write_in(&w, &leader, 6, own).await;
    uploading_pass(&leader, own + 1).await;
    assert_eq!(copies(&leader, &w.app).len(), 1);
    let after = live_rows(&leader, &w.app);
    for node in [&former, &leader] {
        uploaded(node, now_secs());
    }

    let had = (copies(&former, &w.app), pieces(&former, &w.app));
    assert!(!names_a_base(&w, &leader).await, "its copy is new");
    assert_eq!(cleaned(&former).await, 0);
    assert_eq!((copies(&former, &w.app), pieces(&former, &w.app)), had);
    let gives = |node: &Node, minute: u64, rows: &Rows| {
        build(node, &w.app, minute).is_ok_and(|(_, got)| got == *rows)
    };
    assert!(gives(&former, last, &before) && gives(&leader, own, &after));
    for (node, minute) in [
        (&leader, last),
        (&leader, both),
        (&former, both),
        (&former, own),
    ] {
        assert!(build(node, &w.app, minute).is_err(), "{}", minute - last);
    }
    let dir = |node: &Node| node.config.backup_dir.clone().unwrap();
    copy_missing(&dir(&former), &dir(&leader));
    assert!(gives(&leader, both, &between));

    testing::disk_free(&dir(&former), 19);
    assert!(cleaned(&former).await > 0, "it asks for the newest copy");
    assert_eq!(copies(&former, &w.app), []);
    assert_eq!(pieces(&former, &w.app), []);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_names_no_copy_that_does_not_read_back() {
    let w = World::new().await;
    let (former, leader) = led_by_another(&w).await;
    let dir = leader.config.backup_dir.as_ref().unwrap().join(&w.app);
    for name in copies_of(&leader, &w.app) {
        let mut bytes = std::fs::read(dir.join(&name)).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 1;
        std::fs::write(dir.join(&name), bytes).unwrap();
    }
    uploaded(&leader, now_secs());
    assert!(!names_a_base(&w, &leader).await);
    assert_eq!(cleaned(&former).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_former_leader_asks_for_the_leaders_copy_again_just_before_it_deletes() {
    let w = World::new().await;
    let (former, leader) = led_by_another(&w).await;
    let had = (copies(&former, &w.app), pieces(&former, &w.app));
    let gone = cleaned_around(&former, 0, async || none_uploaded(&leader)).await;
    assert_eq!(gone, 0, "the leader's copy is good no more");
    uploaded(&leader, now_secs());

    for step in [0, 1] {
        let leads = async || {
            hand_lead_among(&w, &former).await;
            // Of two nodes that delete, only one may go by the other's copy.
            assert_eq!(names_a_base(&w, &former).await, step == 0);
        };
        let gone = cleaned_around(&former, step, leads).await;
        assert_eq!(gone, 0, "it leads again");
        assert_eq!((copies(&former, &w.app), pieces(&former, &w.app)), had);
        assert!(names_a_base(&w, &former).await);
        hand_lead_among(&w, &leader).await;
    }
    let moving = former.begin_move(&w.app).unwrap();
    assert_eq!(cleaned(&former).await, 0, "it is moved or restored");
    drop(moving);
    assert!(cleaned(&former).await > 0);
}

/// Over the peers' route, by a node of the cluster that does not lead the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_an_apps_leader_names_a_copy_and_of_256_apps_at_most_at_once() {
    let w = World::new().await;
    let (former, leader) = led_by_another(&w).await;
    let ask = async |by: &Node, of: &Node, apps: usize| {
        let addr = by.sys(|s| s.fleet.nodes[&of.config.node_id].addr.clone());
        let mut asked = vec!["none".to_owned(); apps - 1];
        asked.push(w.app.clone());
        let asked = json!({ "apps": asked, "diskIsShort": false });
        let path = "internal/backup-base";
        by.peer_post(&addr, path, &asked).await
    };
    let told = ask(&former, &leader, 256).await.unwrap();
    assert_eq!(told["bases"].as_object().unwrap().len(), 1);
    assert_eq!(told["bases"][&w.app]["group"], json!(group(&w, &former)));
    let told = ask(&leader, &former, 1).await.unwrap();
    assert_eq!(told["bases"], json!({}), "it has a copy, and leads no more");
    let e = ask(&former, &leader, 257).await.unwrap_err();
    assert!(e.to_string().contains("too many apps"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_former_leader_that_knows_of_a_difference_itself_keeps_its_files() {
    let w = World::new().await;
    let (former, leader) = led_by_another(&w).await;
    former.set_system_outage(true);
    assert_eq!(cleaned(&former).await, 0, "it cannot read root");
    former.set_system_outage(false);
    let g = former.hosted(&w.app).unwrap();
    let digests = [&former, &leader].map(|n| {
        let id = n.config.node_id;
        let row = id.to_be_bytes();
        (id, calimero_log::StateDigest::of_row(&row, &row))
    });
    former.note_difference(g.id(), g.applied(), &digests.into());
    assert!(names_a_base(&w, &leader).await);
    put_row(&former, &json!({}));
    assert_eq!(former.clean_up_backups().await.unwrap(), 0);
    assert!(noted(&w, &former)["org"].is_string(), "it has files of it");
}

/// Only the former leader knows of it: root's log says that none was found, and the new leader compared
/// the new replicas alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_only_the_former_leader_knows_of_keeps_its_files_when_all_replicas_are_new() {
    let w = World::on_nodes(6).await;
    let former = w.leader().await;
    let long_ago = now_secs() / 60 - 9 * DAY;
    let with_a_copy = async |node: &Node| {
        testing::orphaned_after(&node.config.data_dir, Duration::ZERO);
        write_in(&w, node, 1, long_ago).await;
        assert_eq!(copies(node, &w.app).len(), 1);
    };
    with_a_copy(&former).await;
    let g = former.hosted(&w.app).unwrap();
    let (group, index) = (g.id(), g.applied());
    let before = former.sys(|s| s.apps.records[&w.app].replicas.clone());
    let nodes = || w.c.nodes.iter().flatten().map(|r| &r.node);
    let new: Vec<u64> = nodes()
        .map(|n| n.config.node_id)
        .filter(|id| !before.contains(id))
        .collect();
    assert_eq!(new.len(), 3);
    // Root's leader takes reports over the network, and holds the app no more later.
    let own = former.config.node_id;
    let root = *before.iter().find(|id| **id != own).unwrap();
    until(EVENTUALLY, "another old replica leads root", || {
        let leads = nodes().find(|n| n.system.status().is_leader).cloned();
        if let Some(from) = leads.as_ref().filter(|n| n.config.node_id != root) {
            let from = Arc::clone(from);
            drop(tokio::spawn(
                async move { from.system.hand_lead_to(root).await },
            ));
        }
        leads.is_some_and(|n| n.config.node_id == root)
    })
    .await;

    let refuse = |on: bool| {
        let refused: testing::WriteFilter = |cmd| {
            let report = matches!(cmd, SystemCmd::ReportDifference { .. });
            // Not one the node would send again for seconds.
            report.then(|| calimero_node::error::ApiError::conflict("the test refuses it"))
        };
        for url in &w.c.urls {
            testing::refuse_writes(url, on.then_some(refused));
        }
    };
    refuse(true);
    let digests = before.iter().map(|id| {
        let row = u64::from(*id == own).to_be_bytes();
        (*id, calimero_log::StateDigest::of_row(&row, &row))
    });
    former.note_difference(group, index, &digests.collect());

    let path = format!("ops/apps/{}/replicas", w.app);
    let ops = ops_of(&w, &former).await;
    let to = json!({ "replicas": new });
    let _moved = ops_signed(&ops, &path, to).await.unwrap();
    // The old ones may hold it for seconds more, but have no vote.
    let led_by_new = || {
        let leads = |n: &&Arc<Node>| {
            let status = n.hosted(&w.app).map(|g| g.status());
            let voters = |s: calimero_log::Status| BTreeSet::from_iter(s.voters);
            status.is_some_and(|s| s.is_leader && voters(s) == BTreeSet::from_iter(new.clone()))
        };
        nodes().find(leads).cloned()
    };
    let leader = found(EVENTUALLY, "only the new nodes vote", led_by_new).await;
    with_a_copy(&leader).await;
    let ((), ()) = tokio::join!(days_go_by(&former), days_go_by(&leader));
    for node in [&former, &leader] {
        uploaded(node, now_secs());
    }
    assert!(names_a_base(&w, &leader).await);
    let root_has = || former.sys(|s| s.apps.differences.contains_key(&group));
    let had = (copies(&former, &w.app), pieces(&former, &w.app));
    assert_eq!(cleaned(&former).await, 0, "only its own row says it");
    assert!(!root_has());

    refuse(false);
    eventually(EVENTUALLY, "root has the report", || async {
        let _reported = former.compare_digests().await;
        root_has().then_some(()).ok_or("not yet")
    })
    .await;
    assert_eq!(cleaned(&former).await, 0, "it is open");
    assert_eq!((copies(&former, &w.app), pieces(&former, &w.app)), had);
}

/// What the node notes of the apps it has backups of.
fn row_of(node: &Node) -> serde_json::Value {
    let row = node.engine.get_node_meta("backed-up-apps");
    row.unwrap().unwrap()
}

fn put_row(node: &Node, row: &serde_json::Value) {
    node.engine.put_node_meta("backed-up-apps", row).unwrap();
}

/// What the node noted of the app.
fn noted(w: &World, node: &Node) -> serde_json::Value {
    row_of(node)[&w.app].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_uploaded_files_of_a_deleted_app_go_after_seven_days() {
    let w = World::new().await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    assert_eq!(cleaned(&node).await, 0, "not uploaded");
    let held = group(&w, &node);
    let _deleted = w.alice.apps().delete(&w.app).await.unwrap();
    until(EVENTUALLY, "its group is gone", || {
        !node.holds_app_group(held)
    })
    .await;
    let dir = &node.config.data_dir;
    let pass = |days: u64| testing::clean_up_ahead(dir, Duration::from_secs(days * 86_400));
    uploaded(&node, now_secs());
    assert_eq!(cleaned(&node).await, 0, "seen just now");
    assert!(noted(&w, &node)["gone"].is_u64(), "kept over a start");
    pass(6);
    assert_eq!(cleaned(&node).await, 0);

    testing::set_clean_up_clock(dir, 30 * 86_400);
    assert_eq!(cleaned(&node).await, 0, "the clock was set");
    assert!(noted(&w, &node)["gone"].is_null(), "the days count anew");
    assert_eq!(cleaned(&node).await, 0);
    pass(6);
    assert_eq!(cleaned(&node).await, 0, "6 days since");
    pass(2);
    let row = row_of(&node);
    let mut of_another = row.clone();
    of_another[&w.app]["founding"] = json!("another");
    put_row(&node, &of_another);
    assert_eq!(cleaned(&node).await, 0, "of another founding");
    put_row(&node, &row);
    node.set_system_outage(true);
    assert_eq!(cleaned(&node).await, 0, "root does not confirm it");
    node.set_system_outage(false);

    let newest = copies_of(&node, &w.app).pop().unwrap();
    not_uploaded(&node, &format!("{}/{newest}", w.app));
    assert!(cleaned(&node).await > 0);
    assert_eq!(copies_of(&node, &w.app), [newest], "not uploaded");
    assert_eq!(pieces(&node, &w.app), []);
    uploaded(&node, now_secs());
    assert_eq!(cleaned(&node).await, 1);
    assert_eq!(copies_of(&node, &w.app), [""; 0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_changes_how_long_a_running_node_keeps_a_deleted_apps_files() {
    let w = World::new().await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    uploaded(&node, now_secs());
    set_quota(&w, &node, "deletedAppBackupKeptDays", 10).await;
    let held = group(&w, &node);
    let _deleted = w.alice.apps().delete(&w.app).await.unwrap();
    until(EVENTUALLY, "its group is gone", || {
        !node.holds_app_group(held)
    })
    .await;
    assert_eq!(cleaned(&node).await, 0, "seen just now");
    let nine = Duration::from_secs(9 * 86_400);
    testing::clean_up_ahead(&node.config.data_dir, nine);
    assert_eq!(cleaned(&node).await, 0, "9 days of 10");
    set_quota(&w, &node, "deletedAppBackupKeptDays", 8).await;
    assert!(cleaned(&node).await > 0, "of 8");
    assert_eq!(copies_of(&node, &w.app), [""; 0]);
}

/// As after a restore of its organization brought it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_is_there_again_is_not_deleted() {
    let w = World::new().await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    // From the passes alone, before any clean-up.
    let mut note = noted(&w, &node);
    note["gone"] = json!(1);
    let mut new = note.clone();
    new["gone"] = json!(null);
    let row = json!({ w.app.clone(): note, "none": note, "new": new });
    put_row(&node, &row);
    uploaded(&node, now_secs());
    let last = pieces(&node, &w.app).pop();
    assert!(cleaned(&node).await > 0);
    assert_eq!(
        pieces(&node, &w.app).pop(),
        last,
        "it is backed up as before"
    );
    assert!(noted(&w, &node)["gone"].is_null());
    assert!(row_of(&node)["none"].is_null(), "it has no files");
    assert!(row_of(&node)["new"]["gone"].is_u64(), "they may just come");
    let _gone = cleaned(&node).await;
    assert!(row_of(&node)["new"].is_null());
}

/// Root's mirror alone, or an organization's group alone, does not say that an app was deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_is_deleted_once_root_and_its_organization_have_it_no_more() {
    let c = Cluster::start_dense_with(3, uploads).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let made = wire(alice.orgs().create("acme", None, None).await.unwrap());
    let org = made["orgId"].as_str().unwrap().to_owned();
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let create = async |name: &str| {
        let body = typed(json!({ "name": name, "bundle": bundle, "org": org }));
        let created = wire(alice.apps().create(body).await.unwrap());
        created["appId"].as_str().unwrap().to_owned()
    };
    let nodes = (c.nodes.iter().flatten()).map(|r| Arc::clone(&r.node));
    let nodes: Vec<Arc<Node>> = nodes.collect();
    let node = &nodes[0];
    let old = create("old").await;
    let named = |app: &str| node.sys(|s| s.apps.records.contains_key(app));
    until(EVENTUALLY, "root names the app", || named(&old)).await;
    assert!(!node.app_is_deleted(&org, &old).await);

    testing::hold_mirror(&org, true);
    let in_org = || {
        let group = node.tenant_replica(&org).unwrap();
        group.read_local(|m, _| m.state.apps.records.keys().find(|a| **a != old).cloned())
    };
    // It is answered only once root names the app.
    let (new, ()) = tokio::join!(create("new"), async {
        let new = found(EVENTUALLY, "its organization has the app", in_org).await;
        assert!(!named(&new));
        // One of them leads the organization's group itself.
        let asked = nodes.iter().map(|n| n.app_is_deleted(&org, &new));
        let deleted = futures_util::future::join_all(asked).await;
        testing::hold_mirror(&org, false);
        assert_eq!(deleted, [false; 3], "root lacks it only");
    });

    testing::hold_mirror(&org, true);
    let _deleted = alice.apps().delete(&old).await.unwrap();
    assert!(named(&old));
    assert!(!node.app_is_deleted(&org, &old).await, "root names it yet");
    testing::hold_mirror(&org, false);
    until(EVENTUALLY, "root lacks the app", || !named(&old)).await;
    assert!(node.app_is_deleted(&org, &old).await);

    let _deleted = alice.apps().delete(&new).await.unwrap();
    let _deleted = alice.orgs().delete(&org, Some(&mut pk)).await.unwrap();
    until(EVENTUALLY, "root lacks the organization", || {
        node.sys(|s| !s.tenant_groups.contains_key(&org) && !s.orgs.records.contains_key(&org))
    })
    .await;
    assert!(node.app_is_deleted(&org, &new).await);
    node.set_system_outage(true);
    assert!(
        !node.app_is_deleted(&org, &new).await,
        "root is not read fresh"
    );
}
