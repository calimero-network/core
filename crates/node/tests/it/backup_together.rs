//! Two backups on one node at once both succeed.
//!
//! A node backs up every 60 seconds on its own and whenever the operator asks
//! (`POST /ops/backup`), so two backups of the same snapshot can run together.
//! Both copy it into the same temporary file of `--backup-dir` and rename it into
//! place; the second rename found the file gone and the backup failed with
//! `No such file or directory`
//! ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_node::testing;

use crate::harness;
use harness::{signed_up, Cluster};

/// How long a held backup file write holds its thread at most.
const HOLD: Duration = Duration::from_secs(10);
/// How long the second backup is given to reach the held write, if it can.
const SECOND: Duration = Duration::from_millis(500);

/// The snapshot files a backup directory holds, by subject: `(index, snapshot id)` of each.
fn snapshots(dir: &Path) -> BTreeMap<String, BTreeSet<(u64, String)>> {
    let mut out = BTreeMap::new();
    for subject in std::fs::read_dir(dir).unwrap().flatten() {
        let Ok(files) = std::fs::read_dir(subject.path()) else {
            continue;
        };
        for file in files.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            let mut parts = name.strip_suffix(".snap").unwrap_or("").split('.');
            if let (Some(index), Some(_group), Some(id)) =
                (parts.next(), parts.next(), parts.next())
            {
                if let Ok(index) = index.parse() {
                    let _new = out
                        .entry(subject.file_name().to_string_lossy().into_owned())
                        .or_insert_with(BTreeSet::new)
                        .insert((index, id.to_owned()));
                }
            }
        }
    }
    out
}

/// The first backup is held once it has copied an organization group's new snapshot;
/// a second one starts meanwhile. Both answer, and the snapshot is backed up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_backups_on_one_node_at_once_both_succeed() {
    let c = Cluster::start(1).await;
    let node = Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let dir = node.config.backup_dir.clone().unwrap();
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = harness::home_org(&alice).await;
    let organization = calimero_node::backup::tenant_subject(&org);
    // Whole, as an app outside pieces is: that write waits with its copy made.
    testing::back_organizations_up_whole(&node.config.data_dir, true);
    // Backups before keep the cluster key and the code, so the next ones write only snapshots; a
    // change then gives the organization's group a state no backup holds.
    let at = Instant::now();
    let held = |r: calimero_node::backup::BackupReport| r.backed_up.contains(&organization);
    while !held(node.backup_everything().await.unwrap()) {
        assert!(at.elapsed() < HOLD, "the organization is never backed up");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let about = serde_json::json!({ "logo": "acme.svg" });
    let _set = alice.orgs().metadata(&org, about).await.unwrap();

    let before = snapshots(&dir);
    testing::slow_backup_files(&dir, HOLD);
    let run = |node: Arc<calimero_node::Node>| {
        tokio::spawn(async move { node.backup_everything().await })
    };
    let first = run(Arc::clone(&node));
    let at = Instant::now();
    while testing::backup_files_waiting(&dir) == 0 {
        assert!(at.elapsed() < HOLD, "the first backup never wrote a file");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let second = run(Arc::clone(&node));
    tokio::time::sleep(SECOND).await;
    testing::heal_backup_files(&dir);

    let (first, second) = (first.await.unwrap(), second.await.unwrap());
    eprintln!("first: {first:?}\nsecond: {second:?}");
    let first = first.unwrap_or_else(|e| panic!("the first backup failed: {e:#}"));
    let second = second.unwrap_or_else(|e| panic!("the second backup failed: {e:#}"));
    for report in [&first, &second] {
        assert!(
            ["system", &organization]
                .iter()
                .all(|s| report.backed_up.iter().any(|b| b == s)),
            "the system and organization groups are backed up: {report:?}"
        );
    }
    // A group that applied an entry between the two backups is written again, at its new index;
    // one that did not is found there, so a group never gains two snapshots at one index.
    let after = snapshots(&dir);
    for (subject, files) in &after {
        let held = before.get(subject).cloned().unwrap_or_default();
        let added: Vec<_> = files.difference(&held).collect();
        let indexes: BTreeSet<u64> = added.iter().map(|(index, _)| *index).collect();
        assert_eq!(
            indexes.len(),
            added.len(),
            "{subject} gained two snapshots at one index (index, id): {added:?}; before: {:?}",
            held
        );
    }
}

/// Followers keep no snapshot file, so a backup seals one: only when the group moved, or when
/// what it wrote last is damaged. The leader's file is the same each time.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_second_backup_of_idle_groups_seals_and_writes_nothing() {
    let c = Cluster::start(3).await;
    let _alice = signed_up(&c, 0, "alice").await;
    for node in c.nodes.iter().flatten() {
        idle_backups(Arc::clone(&node.node)).await;
    }
}

async fn idle_backups(node: Arc<calimero_node::Node>) {
    let first = node.backup_everything().await.unwrap();
    assert!(first.written > 0, "{first:?}");
    // A group just made still elects, and its leader's first entry moves it: idle once nothing
    // was written for longer than an election takes.
    let (began, mut idle) = (Instant::now(), Instant::now());
    while idle.elapsed() < Duration::from_millis(1500) {
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "idle groups are backed up again and again"
        );
        if node.backup_everything().await.unwrap().written > 0 {
            idle = Instant::now();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let dir = node.config.backup_dir.clone().unwrap();
    let before = snapshots(&dir);
    let (data, group) = (node.config.data_dir.clone(), node.system.id());
    calimero_log::testing::hold_build(&data, group, calimero_log::testing::BuildPoint::Read);
    let second = tokio::time::timeout(Duration::from_secs(20), node.backup_everything());
    let second = second.await;
    calimero_log::testing::release_build(&data, group);
    let second = second.expect("no file is sealed").unwrap();
    assert_eq!(snapshots(&dir), before);
    assert_eq!(second.written, 0, "{second:?}");
    assert_eq!(second.backed_up, first.backed_up);

    let newest =
        || calimero_node::backup::find_newest(&dir, node.cluster_key(), "system", |_, _| true);
    let path = newest().unwrap().path;
    std::fs::write(format!("{}.manifest", path.display()), "torn").unwrap();
    let again = node.backup_everything().await.unwrap();
    assert!(again.written >= 1, "{again:?}");
    let good = std::fs::read_dir(dir.join("system")).unwrap().flatten();
    let good = good.filter_map(|e| e.file_name().into_string().ok());
    let opens = |n: &String| {
        calimero_node::backup::find(&dir, node.cluster_key(), "system", n)
            .is_ok_and(|f| f.manifest.is_some())
    };
    assert!(good.filter(|n| n.ends_with(".snap")).any(|n| opens(&n)));
}
