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
        dir,
        ops_token,
        Options::new(n, base_port, origins, registry),
    )
    .await
}

/// How `merod local` shapes its cluster ([`start_on`]).
#[derive(Clone, Debug)]
pub struct Options {
    /// The address the nodes listen on: `0.0.0.0` inside a container, so the host reaches
    /// them through published ports. Each node is public at `http://localhost:<port>/` (the
    /// passkey RP id's host, so its own pages can make passkeys), inside the container and out.
    pub bind: std::net::IpAddr,
    /// How many nodes.
    pub nodes: u64,
    /// Node `i` listens on `base_port + i`.
    pub base_port: u16,
    /// Origins allowed to run passkey ceremonies and to call the API from a browser (CORS).
    pub origins: Vec<String>,
    /// The WebAuthn relying-party id passkeys are bound to (`localhost`).
    pub rp_id: String,
    /// The domain app frontends are served under, at `{label}.{domain}` (`localhost`).
    pub apps_domain: String,
    /// The packages also served at `{name}.{domain}`, by name (none).
    pub app_names: BTreeMap<String, String>,
    /// The package registry the cluster installs from.
    pub registry: Option<String>,
    /// Every node's Raft timing and snapshot schedule.
    pub raft: calimero_log::Config,
}

impl Options {
    /// `nodes` nodes on `127.0.0.1:base_port+1..`, with the log's default Raft config.
    #[must_use]
    pub fn new(nodes: u64, base_port: u16, origins: Vec<String>, registry: Option<String>) -> Self {
        Self {
            bind: [127, 0, 0, 1].into(),
            nodes,
            base_port,
            origins,
            rp_id: "localhost".into(),
            apps_domain: "localhost".into(),
            app_names: BTreeMap::new(),
            registry,
            raft: calimero_log::Config::default(),
        }
    }
}

/// Start the cluster `options` describe, keeping state under `dir`.
pub async fn start_on(dir: &Path, ops_token: &str, options: Options) -> eyre::Result<LocalCluster> {
    let configs = node_configs(dir, ops_token, &options)?;
    let urls: Vec<String> = configs.iter().map(|c| c.public_url.clone()).collect();
    let mut nodes = Vec::new();
    for config in configs {
        std::fs::create_dir_all(&config.data_dir)?;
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

/// Each node's configuration: node `i` on `base_port + i`, its data under `dir/node{i}`.
fn node_configs(dir: &Path, ops_token: &str, options: &Options) -> eyre::Result<Vec<Config>> {
    let ports: Vec<u16> = (1..=options.nodes)
        .map(|i| options.base_port + u16::try_from(i).unwrap_or(u16::MAX))
        .collect();
    let urls: Vec<String> = ports
        .iter()
        .map(|p| format!("http://localhost:{p}/"))
        .collect();
    let peers: BTreeMap<u64, String> = (1..=options.nodes).zip(urls.iter().cloned()).collect();
    let mut configs = Vec::new();
    for (i, port) in (1..=options.nodes).zip(&ports) {
        let data_dir = dir.join(format!("node{i}"));
        let config = Config {
            node_id: i,
            public_url: urls[usize::try_from(i - 1)?].clone(),
            listen: std::net::SocketAddr::new(options.bind, *port),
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
            rp_id: options.rp_id.clone(),
            origins: options.origins.clone(),
            release: crate::RELEASE_VERSION.into(),
            ops_token: Some(ops_token.to_owned()),
            ops_token_sha256: None,
            metrics_listen: None,
            replicas: usize::try_from(options.nodes.min(3))?,
            backup_dir: Some(dir.join("backups")),
            recovery_dir: Some(dir.join("recovery")),
            restore_from: None,
            recover_from: None,
            raft: options.raft.clone(),
            read_wait: std::time::Duration::from_secs(2),
            tenant_drop_grace: crate::node::TENANT_DROP_GRACE,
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
            registry: options.registry.clone(),
            allow_unsigned_bundles: true,
            allow_package_uploads: true,
            app_logs: true,
            outbound: None,
            governance: Default::default(),
            apps_domain: Some(options.apps_domain.clone()),
            app_names: options.app_names.clone(),
            origin_dns: None,
            attestation_verifier_url: None,
            operator_key: None,
        };
        configs.push(config);
    }
    Ok(configs)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{node_configs, Options};

    /// `merod local`'s snapshot schedule reaches every node it starts.
    #[test]
    fn every_node_takes_the_clusters_raft_config() {
        let options = Options {
            raft: calimero_log::Config {
                snapshot_every: 50,
                snapshot_scale_bytes: None,
                ..calimero_log::Config::default()
            },
            ..Options::new(3, 2500, vec!["http://localhost:3000".into()], None)
        };
        let configs = node_configs(Path::new(".merod-local"), "token", &options).unwrap();
        assert_eq!(configs.len(), 3);
        for c in &configs {
            assert_eq!(c.raft.snapshot_every, 50, "node {}", c.node_id);
            assert_eq!(c.raft.snapshot_scale_bytes, None, "node {}", c.node_id);
        }
    }

    /// A browser makes passkeys only on its RP id's host, so the node's own pages must be on `localhost`.
    #[test]
    fn every_node_is_public_on_the_passkey_host() {
        let options = Options::new(3, 2500, vec!["http://localhost:3000".into()], None);
        let configs = node_configs(Path::new(".merod-local"), "token", &options).unwrap();
        let urls: Vec<&str> = configs.iter().map(|c| c.public_url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "http://localhost:2501/",
                "http://localhost:2502/",
                "http://localhost:2503/"
            ]
        );
    }
}
