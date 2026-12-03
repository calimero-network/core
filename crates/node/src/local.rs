//! A development cluster in one process (`merod local`): N nodes on
//! consecutive ports, mock attestation, a dev storage key. No
//! containers: state persists in `dir` across restarts.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use crate::attest::Mode;
use crate::{run, Config, Running};

/// The cluster's name, which also seeds its dev storage key.
pub const CLUSTER: &str = "local";

/// A running local cluster.
pub struct LocalCluster {
    pub nodes: Vec<Running>,
    pub urls: Vec<String>,
    pub ops_token: String,
}

impl LocalCluster {
    /// Stop every node.
    pub async fn stop(self) {
        for n in self.nodes {
            n.stop().await;
        }
    }
}

/// How many nodes the cluster kept in `dir` has (its `node1`..`nodeN` data
/// directories); 0 when `dir` holds none.
pub fn existing_nodes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let count = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("node"))
                .is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit()))
        })
        .count();
    u64::try_from(count).unwrap_or(u64::MAX)
}

/// Start `n` nodes on `127.0.0.1:base_port+1..=base_port+n`, keeping state under `dir`.
pub async fn start(
    n: u64,
    base_port: u16,
    dir: &Path,
    ops_token: &str,
    origins: Vec<String>,
    registry: Option<String>,
) -> eyre::Result<LocalCluster> {
    start_on(
        [127, 0, 0, 1].into(),
        n,
        base_port,
        dir,
        ops_token,
        origins,
        registry,
    )
    .await
}

/// [`start`], listening on `bind` instead of `127.0.0.1`: `0.0.0.0` inside a container, so
/// the host reaches the nodes through published ports. Each node still calls itself and its
/// peers `http://127.0.0.1:<port>/`, which works inside the container and, with each port
/// published as itself, from the host.
pub async fn start_on(
    bind: std::net::IpAddr,
    n: u64,
    base_port: u16,
    dir: &Path,
    ops_token: &str,
    origins: Vec<String>,
    registry: Option<String>,
) -> eyre::Result<LocalCluster> {
    let ports: Vec<u16> = (1..=n)
        .map(|i| base_port + u16::try_from(i).unwrap_or(u16::MAX))
        .collect();
    let urls: Vec<String> = ports
        .iter()
        .map(|p| format!("http://127.0.0.1:{p}/"))
        .collect();
    let peers: BTreeMap<u64, String> = (1..=n).zip(urls.iter().cloned()).collect();
    let mut nodes = Vec::new();
    for (i, port) in (1..=n).zip(&ports) {
        let data_dir = dir.join(format!("node{i}"));
        std::fs::create_dir_all(&data_dir)?;
        let config = Config {
            node_id: i,
            public_url: urls[usize::try_from(i - 1)?].clone(),
            listen: std::net::SocketAddr::new(bind, *port),
            data_dir,
            peers: peers.clone(),
            bootstrap: i == 1,
            cluster: CLUSTER.into(),
            storage_key: calimero_identity::sha256(
                format!("calimero-dev-storage-key|{CLUSTER}").as_bytes(),
            ),
            attestation: Mode::Mock,
            allow_mock_peers: true,
            tls_extra_roots: Vec::new(),
            sealed_required: false,
            post_quantum_only: false,
            rp_id: "localhost".into(),
            origins: origins.clone(),
            release: crate::RELEASE_VERSION.into(),
            ops_token: Some(ops_token.to_owned()),
            ops_token_sha256: None,
            metrics_listen: None,
            replicas: usize::try_from(n.min(3))?,
            backup_dir: Some(dir.join("backups")),
            recovery_dir: Some(dir.join("recovery")),
            restore_from: None,
            recover_from: None,
            raft: calimero_log::Config::default(),
            read_wait: std::time::Duration::from_secs(2),
            sys_read_lease: std::time::Duration::ZERO,
            app_read_lease: None,
            refresh_rotate_after: crate::api::REFRESH_ROTATE_AFTER,
            sign_ups_per_minute: crate::api::SIGN_UPS_PER_MINUTE,
            sealed_handshakes_per_second: None,
            max_inflight_requests: crate::api::MAX_INFLIGHT_REQUESTS,
            tee_release: None,
            tee_profile: None,
            peer_measurements: calimero_client::Measurements::None,
            clock_offset_ms: 0,
            kms_keys: Default::default(),
            rollback: None,
            accept_rollback: false,
            budget: None,
            registry: registry.clone(),
            allow_unsigned_bundles: true,
            allow_package_uploads: true,
            app_logs: true,
            outbound: None,
            governance: Default::default(),
            apps_domain: Some("localhost".into()),
            attestation_verifier_url: None,
            operator_key: None,
        };
        nodes.push(run(config).await?);
    }
    // Ready once the system group has every replica node.
    for _ in 0..200 {
        let ready = nodes[0]
            .node
            .sys(|s| s.replica_nodes().count() == nodes.len());
        if ready {
            return Ok(LocalCluster {
                nodes,
                urls,
                ops_token: ops_token.to_owned(),
            });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eyre::bail!("the local cluster did not form within 20 s")
}
