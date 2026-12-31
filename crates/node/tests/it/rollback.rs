//! A node refuses a store older than its rollback counter has seen
//! (`calimero_node::rollback`, [Rollback protection](https://calimero-network.github.io/core/protocol/encryption/#rollback-protection)).
//!
//! The host's attack, as a host does it: stop the node, copy its data
//! directory, let it run on, stop it, put the copy back, start it again.
//! `MemoryCounter` stands in for mero-kms: it outlives the node's restarts.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use calimero_node::attest::Mode;
use calimero_node::rollback::{
    Counter, CounterFuture, Entry, Grant, MemoryCounter, CHECKPOINT_EVERY,
};
use calimero_node::{run, Config, Running};

use crate::harness::free_port;

fn config(dir: &Path, node_id: u64, counter: Option<Arc<MemoryCounter>>) -> Config {
    let port = free_port();
    let url = format!("http://127.0.0.1:{port}/");
    Config {
        node_id,
        public_url: url.clone(),
        listen: format!("127.0.0.1:{port}").parse().unwrap(),
        data_dir: dir.to_owned(),
        peers: BTreeMap::from([(node_id, url)]),
        bootstrap: true,
        cluster: "test".into(),
        storage_key: [42; 32],
        attestation: Mode::Mock,
        allow_mock_peers: true,
        tls_extra_roots: Vec::new(),
        sealed_required: true,
        rp_id: "localhost".into(),
        origins: vec!["http://localhost:3000".into()],
        release: "test".into(),
        ops_token: Some("ops-secret".into()),
        ops_token_sha256: None,
        metrics_listen: None,
        replicas: 1,
        backup_dir: None,
        backup_upload_state: None,
        backup_upload_url: None,
        recovery_dir: None,
        recover_from: None,
        restore_from: None,
        raft: calimero_log::Config {
            heartbeat_ms: 100,
            election_min_ms: 500,
            election_max_ms: 1000,
            snapshot_every: 200,
            snapshot_scale_bytes: None,
            ..calimero_log::Config::default()
        },
        read_wait: Duration::from_secs(2),
        // Shorter than production's `TENANT_DROP_GRACE`, so a test of placement waits less.
        tenant_drop_grace: Duration::from_secs(3),
        sys_read_lease: Duration::ZERO,
        app_read_lease: Some(true),
        refresh_rotate_after: calimero_node::api::REFRESH_ROTATE_AFTER,
        sign_ups_per_minute: calimero_node::api::SIGN_UPS_PER_MINUTE,
        sealed_handshakes_per_second: None,
        max_inflight_requests: 0,
        tee_release: None,
        tee_profile: None,
        peer_measurements: calimero_client::Measurements::None,
        clock_offset_ms: 0,
        kms_keys: Default::default(),
        rollback: counter.map(|c| c as Arc<dyn Counter>),
        accept_rollback: false,
        budget: None,
        registry: None,
        allow_unsigned_bundles: true,
        allow_package_uploads: true,
        app_logs: false,
        outbound: None,
        governance: Default::default(),
        apps_domain: None,
        origin_dns: None,
        attestation_verifier_url: None,
        operator_key: None,
    }
}

/// Copy a stopped node's data directory, as a host copies a disk.
fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            let _ = std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Put `copy` back in place of `dir`.
fn restore(copy: &Path, dir: &Path) {
    std::fs::remove_dir_all(dir).unwrap();
    copy_dir(copy, dir);
}

/// Run a node for a few checkpoints, then stop it.
async fn run_a_while(cfg: Config) {
    let running: Running = run(cfg).await.unwrap();
    tokio::time::sleep(CHECKPOINT_EVERY * 3).await;
    running.stop().await;
}

async fn refusal(cfg: Config) -> String {
    match run(cfg).await {
        Ok(running) => {
            running.stop().await;
            panic!("the node started");
        }
        Err(e) => format!("{e:#}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restored_older_data_dir_is_refused_and_a_normal_restart_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("node");
    let old = tmp.path().join("old");
    let kms = Arc::new(MemoryCounter::default());

    run_a_while(config(&dir, 1, Some(Arc::clone(&kms)))).await;
    copy_dir(&dir, &old);
    // A normal restart: the store is where mero-kms last saw it.
    run_a_while(config(&dir, 1, Some(Arc::clone(&kms)))).await;
    let (_, seen) = kms.seen();
    assert!(seen.unwrap().mark >= 4, "{seen:?}");

    restore(&old, &dir);
    let why = refusal(config(&dir, 1, Some(Arc::clone(&kms)))).await;
    assert!(why.contains("rolled back"), "{why}");
    assert!(why.contains("--accept-rollback"), "{why}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_store_or_another_nodes_store_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("node");
    let kms = Arc::new(MemoryCounter::default());
    run_a_while(config(&dir, 1, Some(Arc::clone(&kms)))).await;

    // The same node id on an empty store: it would rejoin with no memory of its votes.
    let empty = tmp.path().join("empty");
    let why = refusal(config(&empty, 1, Some(Arc::clone(&kms)))).await;
    assert!(why.contains("no checkpoint"), "{why}");

    // This store under another node id (a counter of its own, never raised).
    let why = refusal(config(&dir, 2, Some(Arc::new(MemoryCounter::default())))).await;
    assert!(why.contains("belongs to node 1"), "{why}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_rollback_starts_and_raises_the_epoch() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("node");
    let old = tmp.path().join("old");
    let kms = Arc::new(MemoryCounter::default());
    run_a_while(config(&dir, 1, Some(Arc::clone(&kms)))).await;
    copy_dir(&dir, &old);
    run_a_while(config(&dir, 1, Some(Arc::clone(&kms)))).await;
    restore(&old, &dir);

    let mut cfg = config(&dir, 1, Some(Arc::clone(&kms)));
    cfg.accept_rollback = true;
    let running = run(cfg).await.unwrap();
    let status = running.node.checkpoints.as_ref().unwrap().status().unwrap();
    assert_eq!((status.epoch, status.forced), (1, true), "{status:?}");
    running.stop().await;
    assert_eq!(kms.seen().0, 1, "the cluster epoch is raised");

    // From then on it starts as usual, in the new generation.
    let running = run(config(&dir, 1, Some(Arc::clone(&kms)))).await.unwrap();
    let status = running.node.checkpoints.as_ref().unwrap().status().unwrap();
    assert_eq!(
        (status.epoch, status.generation, status.forced),
        (1, 1, false)
    );
    running.stop().await;
}

/// Upgrade: a store a node wrote before rollback protection starts and gains a
/// counter; from then on an answer without counters is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_from_before_the_counter_starts_and_gains_one() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("node");
    run_a_while(config(&dir, 1, None)).await;

    let kms = Arc::new(MemoryCounter::default());
    run_a_while(config(&dir, 1, Some(Arc::clone(&kms)))).await;
    assert!(kms.seen().1.is_some(), "the first start wrote a counter");

    kms.forget_counters();
    let why = refusal(config(&dir, 1, Some(Arc::clone(&kms)))).await;
    assert!(why.contains("answered without one"), "{why}");
}

/// A node mero-kms has seen that starts on an empty data directory is refused before it takes a
/// cluster key, so the same directory founds with `--accept-rollback`. One stopped with its key
/// saved and no group formed is told both: an empty directory, and the flag or a new node id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_founder_mero_kms_has_seen_founds_on_an_empty_directory() {
    use calimero_node::cluster_key::FILE;
    let (seen, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let counter = Arc::new(MemoryCounter::default());
    run_a_while(config(seen.path(), 1, Some(Arc::clone(&counter)))).await;

    let mut cfg = config(dir.path(), 1, Some(counter));
    let e = refusal(cfg.clone()).await;
    assert!(e.contains("--accept-rollback"), "{e}");
    assert!(!dir.path().join(FILE).exists());

    // What a stop after the first checkpoint leaves: a store with no group formed.
    let _bytes = std::fs::copy(seen.path().join(FILE), dir.path().join(FILE)).unwrap();
    (cfg.bootstrap, cfg.accept_rollback) = (false, true);
    run_a_while(cfg.clone()).await;
    (cfg.bootstrap, cfg.accept_rollback) = (true, false);
    let e = refusal(cfg.clone()).await;
    for part in ["empty data directory", "--accept-rollback", "new node id"] {
        assert!(e.contains(part), "{part}: {e}");
    }

    // Another directory: the refused start may still be closing its store in that one.
    let empty = tempfile::tempdir().unwrap();
    (cfg.data_dir, cfg.accept_rollback) = (empty.path().to_owned(), true);
    run_a_while(cfg).await;
}

/// A counter whose answers are lost once it took what it is told.
#[derive(Debug)]
struct Unanswered(Arc<MemoryCounter>);

impl Counter for Unanswered {
    fn grant(&self) -> Option<Grant> {
        self.0.grant()
    }

    fn raise(&self, to: Entry) -> CounterFuture<'_> {
        Box::pin(async move {
            let _taken = self.0.raise(to).await?;
            Err(eyre::eyre!("not acknowledged"))
        })
    }

    fn reset(&self, mark: u64) -> CounterFuture<'_> {
        self.0.reset(mark)
    }
}

/// A founder whose first checkpoint mero-kms does not acknowledge founds its cluster, under the
/// key it made, when it is started again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_founder_without_its_first_checkpoint_founds_at_its_next_start() {
    use calimero_node::cluster_key::FILE;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path(), 1, None);
    let counter = Arc::new(MemoryCounter::default());
    cfg.rollback = Some(Arc::new(Unanswered(Arc::clone(&counter))));
    let e = refusal(cfg.clone()).await;
    assert!(e.contains("not acknowledged"), "{e}");
    let key = std::fs::read(dir.path().join(FILE)).unwrap();

    cfg.rollback = Some(counter);
    run_a_while(cfg).await;
    assert_eq!(std::fs::read(dir.path().join(FILE)).unwrap(), key);
}
