//! Two backups on one node at once both succeed.
//!
//! A node backs up every 60 seconds on its own and whenever the operator asks
//! (`POST /ops/backup`), so two backups of the same snapshot can run together.
//! Both copy it into the same temporary file of `--backup-dir` and rename it into
//! place; the second rename found the file gone and the backup failed with
//! `No such file or directory`
//! ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).

use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_node::testing;

use crate::harness;
use harness::{signed_up, Cluster};

/// How long a held backup file write holds its thread at most.
const HOLD: Duration = Duration::from_secs(10);
/// How long the second backup is given to reach the held write, if it can.
const SECOND: Duration = Duration::from_millis(500);

/// The first backup is held once it has copied the system group's new snapshot;
/// a second one starts meanwhile. Both answer, and the snapshot is backed up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_backups_on_one_node_at_once_both_succeed() {
    let c = Cluster::start(1).await;
    let node = Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let dir = node.config.backup_dir.clone().unwrap();
    // A first backup keeps the cluster key and the code, so the next ones write
    // only snapshots; a sign-up then gives the system group a state no backup holds.
    let _first = node.backup_everything().await.unwrap();
    let _alice = signed_up(&c, 0, "alice").await;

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
            report.backed_up.iter().any(|s| s == "system"),
            "the system group's snapshot is backed up: {report:?}"
        );
    }
    assert_eq!(
        first.written + second.written,
        first.written.max(second.written),
        "one of the two wrote the snapshot, the other found it there"
    );
}
