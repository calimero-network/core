//! `merod`: the Calimero node. v1's command line (`--home`, `--node`, `init`,
//! `run`, `config`, `kms`, and `attest`) over the node (`calimero-node`):
//! attested, one Raft log per app.
//!
//! Spec: [merod CLI reference](https://calimero-network.github.io/core/operate/merod/),
//! [Configuration](https://calimero-network.github.io/core/operate/config/).
//! Crate guide: [`crates/merod/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/merod/AGENTS.md).

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use calimero_client::Measurements;
use calimero_node::attest::Mode;
use calimero_node::system::{Authority, Governance};
use calimero_node::{kms, run, run_job, Config};
use clap::{Args, Parser, Subcommand};
use serde::{Deserialize, Serialize};
use tokio::signal::unix::{signal, Signal, SignalKind};
use tokio::sync::oneshot;

mod node_config;

use node_config::{AppReadLease, NodeArgs};

#[derive(Debug, Parser)]
#[command(
    name = "merod",
    // The release with its cut as build metadata (`1.0.0+rc.45`), not `CARGO_PKG_VERSION`:
    // that is the workspace placeholder `0.0.0`.
    version = calimero_node::BUILD_VERSION,
    about = "Calimero node: attested, one Raft log per app"
)]
struct Cli {
    /// Directory for nodes' configuration and data.
    #[arg(long, env = "CALIMERO_HOME", default_value_os_t = default_home())]
    home: PathBuf,
    /// The node: its configuration is `{home}/{node}/config.toml`, its data
    /// `{home}/{node}/data` unless configured otherwise.
    #[arg(long, env = "MEROD_NODE_NAME")]
    node: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Write the node's configuration. Every `run` flag can be set here.
    Init {
        #[command(flatten)]
        node: NodeArgs,
        /// Replace an existing configuration.
        #[arg(long)]
        force: bool,
    },
    /// Start the node from its configuration; flags given here override it
    /// for this run (so a container can run with flags and no `init`).
    Run {
        #[command(flatten)]
        node: NodeArgs,
        /// Start on a store mero-kms's rollback counter says is older than
        /// this node has run (its newest disk lost). mero-kms then raises the
        /// cluster's epoch, which every node reports. For this run only: it is
        /// never stored in the configuration.
        #[arg(long)]
        accept_rollback: bool,
    },
    /// Change the node's configuration (the flags given), then print it.
    Config {
        #[command(flatten)]
        node: NodeArgs,
    },
    /// A development cluster in this process.
    Local(LocalArgs),
    /// What a stopped node's data directory holds (v1's `merodb`).
    Inspect(InspectArgs),
    /// The data-disk key from mero-kms (for a TEE boot script).
    #[command(subcommand)]
    Kms(KmsCmd),
    /// A release attestation: a quote over a nonce and this merod's release,
    /// made without any KMS key, so a manager can check the image before
    /// mero-kms releases a key to it.
    Attest(AttestArgs),
}

/// `merod attest`: one quote, or (`--serve`) one per request. Reads the
/// node's configuration if there is one, and nothing else of its state.
#[derive(Debug, Args)]
struct AttestArgs {
    /// The verifier's nonce, 32 bytes hex [default: a random one].
    #[arg(long, conflicts_with = "serve")]
    nonce: Option<String>,
    /// Write the attestation to this file instead of stdout.
    #[arg(long, conflicts_with = "serve")]
    out: Option<PathBuf>,
    /// The output format.
    #[arg(long, value_enum, default_value_t = AttestFormat::Json)]
    format: AttestFormat,
    /// Bind this libp2p identity's peer id (a protobuf keypair file; read,
    /// never created) [default: the configured `--kms-identity`, if it exists].
    #[arg(long)]
    identity: Option<PathBuf>,
    /// Serve `GET /attestation/release?nonce=` on this address until stopped
    /// (SIGINT or SIGTERM), each answer a fresh quote over the caller's nonce.
    #[arg(long)]
    serve: Option<std::net::SocketAddr>,
    /// A mock quote (development; what `run --dev` attests with).
    #[arg(long, env = "MEROD_DEV", num_args = 0..=1, default_missing_value = "true")]
    dev: Option<bool>,
    /// The mero-tee release this image is.
    #[arg(long, env = "MERO_TEE_VERSION")]
    tee_release: Option<String>,
    /// The mero-tee image profile.
    #[arg(long, env = "MERO_TEE_PROFILE")]
    tee_profile: Option<String>,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum AttestFormat {
    Json,
}

/// What this merod claims in a release attestation.
fn release_claim(
    args: &AttestArgs,
    config: &NodeArgs,
) -> eyre::Result<calimero_node::attest::release::ReleaseClaim> {
    let exe = std::env::current_exe()?;
    let binary = std::fs::read(&exe).map_err(|e| eyre::eyre!("reading {}: {e}", exe.display()))?;
    let identity = match (&args.identity, &config.kms_identity) {
        (Some(path), _) => Some(calimero_kms_client::disk_key::identity_peer_id(path)?),
        (None, Some(path)) if path.exists() => {
            Some(calimero_kms_client::disk_key::identity_peer_id(path)?)
        }
        (None, _) => None,
    };
    Ok(calimero_node::attest::release::ReleaseClaim {
        merod_version: calimero_node::RELEASE_VERSION.to_owned(),
        merod_sha256: Some(hex::encode(calimero_identity::sha256(&binary))),
        tee_release: args
            .tee_release
            .clone()
            .or_else(|| config.tee_release.clone()),
        tee_profile: args
            .tee_profile
            .clone()
            .or_else(|| config.tee_profile.clone()),
        identity,
    })
}

/// The signals that ask this process to stop: SIGINT (a terminal) and SIGTERM (systemd, Docker).
struct StopSignals {
    int: Signal,
    term: Signal,
}

impl StopSignals {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            int: signal(SignalKind::interrupt())?,
            term: signal(SignalKind::terminate())?,
        })
    }

    /// The number of the next signal.
    async fn next(&mut self) -> i32 {
        tokio::select! {
            _ = self.int.recv() => SignalKind::interrupt().as_raw_value(),
            _ = self.term.recv() => SignalKind::terminate().as_raw_value(),
        }
    }

    /// Waits for the first signal; from then on another one ends the process at once.
    async fn first(mut self) {
        let _first = self.next().await;
        drop(tokio::spawn(async move {
            std::process::exit(128 + self.next().await)
        }));
    }
}

/// How long a start asked to stop may still take: a node answers a moment before its start is over.
const START_GRACE: Duration = Duration::from_secs(2);

/// Runs `start` and answers what it started once a signal asks for a stop, listening from before
/// the start. A start still under way [`START_GRACE`] after the first signal ends the process, as
/// a second signal always does.
async fn until_stopped<T>(start: impl Future<Output = eyre::Result<T>>) -> eyre::Result<T> {
    let mut signals = StopSignals::new()?;
    let (up, is_up) = oneshot::channel::<()>();
    let (ask, asked) = oneshot::channel::<()>();
    // A task of its own: a start may hold its thread, opening the store for instance.
    drop(tokio::spawn(async move {
        let first = signals.next().await;
        let _asked = ask.send(());
        let code = tokio::select! {
            second = signals.next() => second,
            up = tokio::time::timeout(START_GRACE, is_up) => match up {
                Ok(_) => signals.next().await,
                Err(_) => first,
            },
        };
        std::process::exit(128 + code)
    }));
    let started = start.await?;
    let _up = up.send(());
    let _asked = asked.await;
    Ok(started)
}

async fn attest(home: Option<&PathBuf>, args: AttestArgs) -> eyre::Result<()> {
    let config = effective(home, NodeArgs::default())?;
    let mode = if args.dev.or(config.dev).unwrap_or(false) {
        Mode::Mock
    } else {
        Mode::Tdx
    };
    let claim = release_claim(&args, &config)?;
    if let Some(listen) = args.serve {
        let stop = StopSignals::new()?.first();
        eprintln!("serving GET /attestation/release on {listen}");
        return calimero_node::attest::serve_release(listen, mode, claim, stop).await;
    }
    let nonce: [u8; 32] = match &args.nonce {
        Some(h) => hex::decode(h)
            .ok()
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| eyre::eyre!("--nonce must be 32 bytes hex"))?,
        None => calimero_identity::random::<32>(),
    };
    let doc = calimero_node::attest::release_attestation(mode, &nonce, claim)?;
    let text = match args.format {
        AttestFormat::Json => serde_json::to_string_pretty(&doc)?,
    };
    match &args.out {
        Some(path) => std::fs::write(path, text + "\n")?,
        None => println!("{text}"),
    }
    Ok(())
}

#[derive(Debug, Subcommand)]
enum KmsCmd {
    DiskKey(calimero_kms_client::disk_key::KmsDiskKeyCommand),
}

fn default_home() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".calimero")
}

/// `merod local`: a development cluster in this process.
#[derive(Debug, Args)]
struct LocalArgs {
    /// How many nodes.
    #[arg(long, default_value_t = 3)]
    nodes: u64,
    /// Node i listens on base-port + i.
    #[arg(long, default_value_t = 2500)]
    base_port: u16,
    /// The address the nodes listen on. `0.0.0.0` in a container, so the host reaches them
    /// through the published ports (`-p 2501-2503:2501-2503`); the nodes still call each
    /// other `http://localhost:<port>/`.
    #[arg(long, default_value = "127.0.0.1")]
    bind: std::net::IpAddr,
    /// Where the cluster keeps its state (kept across restarts).
    #[arg(long, default_value = ".merod-local")]
    dir: PathBuf,
    /// Start from empty state.
    #[arg(long)]
    fresh: bool,
    /// The Ops API token (default: a new random one, printed).
    #[arg(long, env = "MEROD_OPS_TOKEN")]
    ops_token: Option<String>,
    /// The package registry the cluster installs from.
    #[arg(long, env = "MEROD_REGISTRY_URL")]
    registry_url: Option<String>,
    /// Origins allowed to run passkey ceremonies and to call the API from a browser (CORS).
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "http://localhost:3000,http://localhost:5173"
    )]
    origins: Vec<String>,
    /// The WebAuthn relying-party id passkeys are bound to: each `--origins` host and
    /// `--apps-domain` must equal it or be a subdomain of it.
    #[arg(long, default_value = "localhost")]
    rp_id: String,
    /// The domain app frontends are served under, at `{label}.{domain}`.
    #[arg(long, default_value = "localhost")]
    apps_domain: String,
    /// Applied entries between a group's snapshots [default: 1000]; as `merod run --snapshot-every`.
    #[arg(long, env = "MEROD_SNAPSHOT_EVERY", value_parser = clap::value_parser!(u64).range(1..))]
    snapshot_every: Option<u64>,
    /// The state size one snapshot interval covers [default: 16777216, 16 MiB]; 0: off, a
    /// fixed cadence. As `merod run --snapshot-scale-bytes`.
    #[arg(long, env = "MEROD_SNAPSHOT_SCALE_BYTES")]
    snapshot_scale_bytes: Option<u64>,
    /// Job nodes to start and register, so compute runs end. The cluster is then founded with an
    /// operator key, kept in `<dir>/operator.key` for `meroctl ops` (`--operator-key-file`).
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u64).range(0..=8))]
    job_nodes: u64,
}

/// The operator key file of the cluster kept in `dir`: its seed, as `--operator-key-file` reads it.
const OPERATOR_KEY_FILE: &str = "operator.key";

/// `merod local`'s operator seed: the one kept in `dir`, or with job nodes asked for a new one,
/// written owner-only. A cluster kept without one was founded with no operator, and genesis
/// fixed that: it takes no job node.
fn local_operator_seed(args: &LocalArgs, kept: bool) -> eyre::Result<Option<[u8; 32]>> {
    let path = args.dir.join(OPERATOR_KEY_FILE);
    if path.exists() {
        let seed: [u8; 32] = hex::decode(std::fs::read_to_string(&path)?.trim())?
            .try_into()
            .map_err(|_| eyre::eyre!("{} is not a 32-byte hex seed", path.display()))?;
        return Ok(Some(seed));
    }
    if args.job_nodes == 0 {
        return Ok(None);
    }
    if kept {
        eyre::bail!(
            "the cluster in {} was founded without an operator key, so it takes no job node: pass --fresh to start over with job nodes",
            args.dir.display()
        );
    }
    let seed = calimero_identity::random::<32>();
    std::fs::create_dir_all(&args.dir)?;
    calimero_utils_fs::write_owner_only(&path, hex::encode(seed).as_bytes())?;
    Ok(Some(seed))
}

/// `merod inspect`: read offline. Without the storage key it reads the raw
/// layout only (sizes are sealed sizes); with it, each group's metadata
/// (vote, applied index, membership) too. Stop the node first: the store is
/// opened for writing.
#[derive(Debug, Args)]
struct InspectArgs {
    /// The data directory (default: the `--node`'s).
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// The storage key K_r, hex, in a file (it unwraps the cluster key).
    #[arg(long)]
    storage_key_file: Option<PathBuf>,
}

fn inspect(data_dir: &Path, args: &InspectArgs) -> eyre::Result<()> {
    let key: Option<[u8; 32]> = match &args.storage_key_file {
        Some(path) => Some(
            hex::decode(std::fs::read_to_string(path)?.trim())?
                .try_into()
                .map_err(|_| eyre::eyre!("the storage key must be 32 bytes"))?,
        ),
        None => None,
    };
    let out = calimero_node::inspect::inspect(data_dir, key)?;
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

/// The cluster `merod local`'s flags describe, every node on one snapshot schedule.
fn local_options(
    args: &LocalArgs,
    operator_seed: Option<[u8; 32]>,
) -> calimero_node::local::Options {
    calimero_node::local::Options {
        bind: args.bind,
        nodes: args.nodes,
        base_port: args.base_port,
        origins: args.origins.clone(),
        rp_id: args.rp_id.clone(),
        apps_domain: args.apps_domain.clone(),
        registry: args.registry_url.clone(),
        raft: node_config::raft_config(args.snapshot_every, args.snapshot_scale_bytes),
        refresh_rotate_after: calimero_node::api::REFRESH_ROTATE_AFTER,
        operator_seed,
        job_nodes: args.job_nodes,
    }
}

async fn local(args: LocalArgs) -> eyre::Result<()> {
    if args.fresh && args.dir.exists() {
        std::fs::remove_dir_all(&args.dir)?;
    }
    // A cluster's state holds its nodes' votes: restarted with fewer nodes it
    // can never reach a majority (it hangs), and with more the new ones are
    // nobody's replicas. Its node count is the one it was made with.
    let kept = calimero_node::local::existing_nodes(&args.dir);
    if kept > 0 && kept != args.nodes {
        eyre::bail!(
            "the cluster in {} has {kept} node{}: pass --nodes {kept}, or --fresh to start over with {}",
            args.dir.display(),
            if kept == 1 { "" } else { "s" },
            args.nodes
        );
    }
    node_config::check_rp_id(&args.rp_id, &args.origins, Some(&args.apps_domain)).map_err(|e| {
        eyre::eyre!(
            "--rp-id {:?} does not cover a passkey host: {e}",
            args.rp_id
        )
    })?;
    if args
        .ops_token
        .as_deref()
        .is_some_and(|t| t.trim().is_empty())
    {
        eyre::bail!("--ops-token is empty; leave it out for a new random one");
    }
    let token = args
        .ops_token
        .clone()
        .unwrap_or_else(|| hex::encode(calimero_identity::random::<16>()));
    let seed = local_operator_seed(&args, kept > 0)?;
    let start = async {
        let cluster =
            calimero_node::local::start_on(&args.dir, &token, local_options(&args, seed)).await?;
        println!(
            "Local cluster \"{}\" (development: mock attestation, dev storage key)",
            calimero_node::local::CLUSTER
        );
        for (i, url) in cluster.urls.iter().enumerate() {
            println!("  node {}  {url}", i + 1);
        }
        for j in &cluster.job_nodes {
            println!("  job node  http://127.0.0.1:{}/", j.addr.port());
        }
        println!("  state     {}", args.dir.display());
        if seed.is_some() {
            println!("  operator  {}", args.dir.join(OPERATOR_KEY_FILE).display());
        }
        println!("  ops token {token}");
        println!();
        println!("  meroctl node add local {} --allow-mock", cluster.urls[0]);
        println!("  meroctl --node local login --dev-passkey ./dev-passkey.json");
        Ok(cluster)
    };
    until_stopped(start).await?.stop().await;
    Ok(())
}

/// The `[outbound]` table of the configuration (or of `--settings`).
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    outbound: calimero_outbound::OutboundSettings,
}

fn read_settings(path: &Path) -> eyre::Result<calimero_outbound::OutboundSettings> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| eyre::eyre!("reading {}: {e}", path.display()))?;
    let settings: Settings =
        toml::from_str(&text).map_err(|e| eyre::eyre!("{}: {e}", path.display()))?;
    Ok(settings.outbound)
}

/// The verifier's base URL, refused unless `consent_page::verifier_base`
/// takes it.
fn attestation_verifier_url(args: &NodeArgs) -> eyre::Result<Option<String>> {
    args.attestation_verifier_url
        .as_deref()
        .map(|raw| {
            calimero_node::consent_page::verifier_base(raw)
                .map_err(|e| eyre::eyre!("--attestation-verifier-url {raw:?} {e}"))
        })
        .transpose()
}

fn need_node(home: Option<&PathBuf>, what: &str) -> eyre::Result<PathBuf> {
    home.cloned()
        .ok_or_else(|| eyre::eyre!("{what} needs the node: --node NAME"))
}

/// The configuration `run` starts from: the node's file, then the flags.
fn effective(home: Option<&PathBuf>, given: NodeArgs) -> eyre::Result<NodeArgs> {
    let Some(home) = home else {
        return Ok(given);
    };
    let file = node_config::path(home);
    if !file.exists() {
        return Ok(given);
    }
    Ok(given.over(node_config::read(&file)?))
}

fn authority(a: Option<Authority>) -> Authority {
    a.unwrap_or(Authority::Owner)
}

/// What the storage key's source gave besides the key: what the node verified
/// of the KMS behind its keys, and node `node_id`'s rollback counter there.
type KeyExtras = (
    calimero_client::attest::KmsKeys,
    Option<Arc<dyn calimero_node::rollback::Counter>>,
);

/// The storage key from the flags (mero-kms, a key file, a raw key, or the
/// development key), what the node verified of the KMS behind its keys, and
/// its rollback counter there (mero-kms only).
async fn storage_key(
    args: &NodeArgs,
    dev: bool,
    cluster: &str,
    node_id: u64,
) -> eyre::Result<([u8; 32], KeyExtras)> {
    if args.kms_url.is_some() != args.kms_identity.is_some() {
        eyre::bail!("mero-kms needs both --kms-url and --kms-identity");
    }
    let kms_args = args.kms_url.as_deref().zip(args.kms_identity.as_deref());
    let mut kms_keys = calimero_client::attest::KmsKeys::default();
    let mut rollback = None;
    let storage_key: [u8; 32] = match kms::key_source(
        dev,
        args.storage_key.as_deref(),
        args.storage_key_file.as_deref(),
        kms_args,
    )? {
        kms::KeySource::Raw(hex_key) => hex::decode(hex_key)?
            .try_into()
            .map_err(|_| eyre::eyre!("storage key must be 32 bytes"))?,
        kms::KeySource::File(path) => kms::derive_storage_key(&kms::read_key_file(path)?, cluster),
        kms::KeySource::Kms { url, identity } => {
            let (material, evidence, counter) = kms::fetch(url, identity, node_id).await?;
            kms_keys.storage = Some(evidence);
            rollback = Some(Arc::new(counter) as Arc<dyn calimero_node::rollback::Counter>);
            kms::derive_storage_key(&material, cluster)
        }
        kms::KeySource::Dev => {
            calimero_identity::sha256(format!("calimero-dev-storage-key|{cluster}").as_bytes())
        }
    };
    if let Some(path) = &args.kms_disk_evidence {
        match calimero_kms_client::disk_key::read_evidence(path) {
            Ok(evidence) => kms_keys.disk = Some(evidence),
            Err(e) => {
                tracing::warn!(path = %path.display(), "not reporting the data disk's KMS: {e:#}")
            }
        }
    }
    Ok((storage_key, (kms_keys, rollback)))
}

/// A production node (a replica whose storage key comes from mero-kms, or a TDX job node)
/// runs only where the TD keeps its data from the host: a data disk it encrypts itself, whose
/// key's record it was started with (`--kms-disk-evidence`), or memory (a data directory on
/// tmpfs).
fn require_encrypted_disk(production: bool, kept_from_host: bool) -> eyre::Result<()> {
    if production && !kept_from_host {
        eyre::bail!(
            "the node keeps its data as it is, so its data directory must be on a data disk \
             the TD encrypts with a key from mero-kms: pass --kms-disk-evidence with the record \
             `merod kms disk-key --evidence-out` wrote (mero-tee's image does this), or keep \
             the data directory on tmpfs. A plain data disk would hold the cluster's data in \
             the clear"
        );
    }
    Ok(())
}

fn parse_peers(args: &NodeArgs) -> eyre::Result<BTreeMap<u64, String>> {
    let mut peers = BTreeMap::new();
    for p in &args.peers {
        let (id, url) = p
            .split_once('=')
            .ok_or_else(|| eyre::eyre!("peer must be id=url: {p}"))?;
        let _prev = peers.insert(id.parse()?, url.to_owned());
    }
    Ok(peers)
}

/// How this node judges a peer's quote: nothing real in `--dev`, else the
/// profiles and floor it is given (a TDX node needs them; a floor below the
/// built-in one is refused).
/// What marks a TDX guest: its guest device, or the `tdx_guest` CPU flag the kernel sets in
/// `/proc/cpuinfo`. Not the configfs TSM directory (`/sys/kernel/config/tsm/report`), which
/// any kernel with the TSM module has, on SEV-SNP and on no confidential hardware at all.
const TDX_DEVICES: [&str; 2] = ["/dev/tdx_guest", "the tdx_guest CPU flag"];

/// The variable that lets `--dev` run with mock attestation on TDX hardware, for testing the
/// development mode itself on such a machine.
const ALLOW_MOCK_ON_TDX: &str = "MEROD_ALLOW_MOCK_ON_TDX";

/// Whether this machine is a TDX guest.
fn on_tdx_hardware() -> bool {
    std::path::Path::new("/dev/tdx_guest").exists()
        || std::fs::read_to_string("/proc/cpuinfo").is_ok_and(|info| has_tdx_guest_flag(&info))
}

/// Whether a `/proc/cpuinfo` lists the `tdx_guest` flag.
fn has_tdx_guest_flag(cpuinfo: &str) -> bool {
    cpuinfo
        .lines()
        .filter(|line| line.starts_with("flags"))
        .any(|line| line.split_whitespace().any(|flag| flag == "tdx_guest"))
}

/// `--dev` (mock attestation, plain HTTP, mock peers), refused on TDX hardware: a node there
/// would accept peers and answer clients with quotes nothing verifies, so one wrong flag (or
/// a tampered launch configuration) would turn a measured node into an unattested one.
/// `MEROD_ALLOW_MOCK_ON_TDX=1` allows it for testing development mode on such a machine.
fn dev_mode(dev: bool, on_tdx: bool) -> eyre::Result<bool> {
    let allowed = std::env::var(ALLOW_MOCK_ON_TDX).is_ok_and(|v| v == "1");
    dev_mode_with(dev, on_tdx, allowed)
}

fn dev_mode_with(dev: bool, on_tdx: bool, allowed: bool) -> eyre::Result<bool> {
    if dev && on_tdx && !allowed {
        eyre::bail!(
            "--dev runs with mock attestation, and this machine is a TDX guest ({}): a node here \
             attests with TDX. Drop --dev (and MEROD_DEV), or set {ALLOW_MOCK_ON_TDX}=1 to test \
             development mode on TDX hardware",
            TDX_DEVICES.join(" or ")
        );
    }
    Ok(dev)
}

fn peer_measurements(args: &NodeArgs, dev: bool) -> eyre::Result<Measurements> {
    Ok(if dev {
        Measurements::None
    } else {
        let profiles = if args.peer_profiles.is_empty() {
            args.tee_profile.clone().into_iter().collect()
        } else {
            args.peer_profiles.clone()
        };
        if args.tee_release.is_none() || profiles.is_empty() {
            eyre::bail!(
                "a TDX node needs MERO_TEE_VERSION and MERO_TEE_PROFILE (or --peer-profiles) \
                 to judge its peers' quotes"
            );
        }
        Measurements::Release {
            allowed_profiles: profiles,
            min_version: args
                .peer_min_release
                .as_deref()
                .map(calimero_client::attest::configured_min_release)
                .transpose()?,
        }
    })
}

/// `run --job-node`: a node that runs compute and holds nothing of the cluster.
async fn start_job(home: Option<PathBuf>, args: NodeArgs) -> eyre::Result<()> {
    if let Some(flag) = args.job_node_conflicts() {
        eyre::bail!("{flag} makes no sense with --job-node: a job node holds no cluster");
    }
    let node_id = args.node_id.ok_or_else(|| {
        eyre::eyre!("the node's id is not set: merod --node NAME init --node-id N ...")
    })?;
    let data_dir = args
        .data_dir
        .clone()
        .or_else(|| home.map(|h| h.join("data")))
        .ok_or_else(|| eyre::eyre!("no data directory: --data-dir DIR (or --node NAME)"))?;
    let dev = dev_mode(args.dev.unwrap_or(false), on_tdx_hardware())?;
    let identity = args.cluster_identity.as_deref().ok_or_else(|| {
        eyre::eyre!("--cluster-identity is required with --job-node (meroctl ops cluster)")
    })?;
    if !dev && (args.tee_release.is_none() || args.tee_profile.is_none()) {
        eyre::bail!("a TDX job node needs MERO_TEE_VERSION and MERO_TEE_PROFILE to attest itself");
    }
    if let Some(slots) = args.job_slots {
        if !(1..=calimero_node::MAX_JOB_SLOTS).contains(&slots) {
            eyre::bail!(
                "--job-slots must be between 1 and {}",
                calimero_node::MAX_JOB_SLOTS
            );
        }
    }
    // A job node holds its runs' files as they are where the host cannot read them: like a
    // replica's store, on a data disk the TD encrypts with a key from mero-kms, or in memory.
    let disk = match &args.kms_disk_evidence {
        Some(path) => Some(
            calimero_kms_client::disk_key::read_evidence(path)
                .map_err(|e| eyre::eyre!("--kms-disk-evidence: the record does not read: {e:#}"))?,
        ),
        None => None,
    };
    // Without that record and outside memory, the job node seals each of them under a key it
    // holds only in memory (`JobConfig::seal_scratch`), so it starts on any image.
    std::fs::create_dir_all(&data_dir)?;
    let config = calimero_node::JobConfig {
        node_id,
        listen: args.listen.unwrap_or_else(|| ([0, 0, 0, 0], 2528).into()),
        data_dir,
        cluster: args.cluster.clone().unwrap_or_else(|| "dev".to_owned()),
        attestation: if dev { Mode::Mock } else { Mode::Tdx },
        sealed_required: !dev,
        release: calimero_node::RELEASE_VERSION.to_owned(),
        tee_release: args.tee_release.clone(),
        tee_profile: args.tee_profile.clone(),
        cluster_identity: NodeArgs::parse_cluster_identity(identity)?,
        slots: args.job_slots.unwrap_or(calimero_node::RUNS_PER_JOB_NODE),
        disk,
        seal_scratch: true,
    };
    until_stopped(run_job(config)).await?.stop().await;
    Ok(())
}

async fn start(home: Option<PathBuf>, args: NodeArgs, accept_rollback: bool) -> eyre::Result<()> {
    if args.job_node.unwrap_or(false) {
        return start_job(home, args).await;
    }
    if args.cluster_identity.is_some() {
        eyre::bail!("--cluster-identity is for --job-node only");
    }
    if args.job_slots.is_some() {
        eyre::bail!("--job-slots is for --job-node only");
    }
    args.check_ops_token()?;
    let node_id = args.node_id.ok_or_else(|| {
        eyre::eyre!("the node's id is not set: merod --node NAME init --node-id N ...")
    })?;
    let public_url = args
        .public_url
        .clone()
        .ok_or_else(|| eyre::eyre!("the node's public URL is not set: --public-url URL"))?;
    let data_dir = args
        .data_dir
        .clone()
        .or_else(|| home.map(|h| h.join("data")))
        .ok_or_else(|| eyre::eyre!("no data directory: --data-dir DIR (or --node NAME)"))?;
    let dev = dev_mode(args.dev.unwrap_or(false), on_tdx_hardware())?;
    let cluster = args.cluster.clone().unwrap_or_else(|| "dev".to_owned());
    let peers = parse_peers(&args)?;
    let peer_measurements = peer_measurements(&args, dev)?;
    // Read before the KMS is asked, so a bad file stops the node at once.
    let tls_extra_roots = match &args.tls_extra_roots {
        Some(path) => calimero_node::peer_tls::load_extra_roots(path)?,
        None => Vec::new(),
    };
    let attestation_verifier_url = attestation_verifier_url(&args)?;
    let (storage_key, (kms_keys, rollback)) = storage_key(&args, dev, &cluster, node_id).await?;
    // The store keeps its rows as they are (store formats 2 and 3), relying on the TD to keep
    // them from the host: on the data disk it encrypts with a key from mero-kms
    // (mero-tee's LUKS2 volume, whose record is `--kms-disk-evidence`), or in its memory
    // (a memory-only node's data directory on tmpfs).
    std::fs::create_dir_all(&data_dir)?;
    require_encrypted_disk(
        kms_keys.storage.is_some(),
        kms_keys.disk.is_some() || calimero_kms_client::disk_key::is_on_ram_filesystem(&data_dir),
    )?;
    let outbound = match (&args.settings, &args.outbound) {
        (Some(path), _) => Some(read_settings(path)?),
        (None, o) => o.clone(),
    };
    let rp_id = args.rp_id.clone().unwrap_or_else(|| "localhost".to_owned());
    let origins = if args.origins.is_empty() {
        vec!["http://localhost:3000".to_owned()]
    } else {
        args.origins.clone()
    };
    let apps_domain = args
        .apps_domain
        .as_ref()
        .map(|d| d.trim_matches('.').to_ascii_lowercase());
    node_config::check_rp_id(&rp_id, &origins, apps_domain.as_deref())
        .map_err(|e| eyre::eyre!("--rp-id {rp_id:?} does not cover a passkey host: {e}"))?;
    let records_on_disk = args.records_on_disk.unwrap_or(false);
    let config = Config {
        node_id,
        public_url,
        listen: args.listen.unwrap_or_else(|| ([0, 0, 0, 0], 2528).into()),
        data_dir,
        peers,
        bootstrap: args.bootstrap.unwrap_or(false),
        cluster,
        storage_key,
        attestation: if dev { Mode::Mock } else { Mode::Tdx },
        allow_mock_peers: dev,
        tls_extra_roots,
        sealed_required: !dev,
        rp_id,
        origins,
        release: calimero_node::RELEASE_VERSION.to_owned(),
        ops_token: args.ops_token.clone(),
        ops_token_sha256: args.ops_token_sha256.clone(),
        operator_key: args.operator_key.clone(),
        metrics_listen: args.metrics_listen,
        replicas: args.replicas.unwrap_or(3),
        backup_dir: args.backup_dir.clone(),
        backup_upload_state: args.backup_upload_state.clone(),
        backup_upload_url: args.backup_upload_url.clone(),
        recovery_dir: args.recovery_dir.clone(),
        recover_from: args.recover_from.clone(),
        restore_from: args.restore_from.clone(),
        raft: calimero_log::Config {
            memory: node_config::memory_budget(
                (args.block_cache_mib).or_else(|| {
                    records_on_disk
                        .then(node_config::quarter_of_memory)
                        .flatten()
                }),
                args.write_buffer_mib,
                args.max_wal_mib,
            ),
            ordered_tags: if records_on_disk {
                calimero_node::component::records::ON_DISK
            } else {
                &[]
            },
            ..node_config::raft_config(args.snapshot_every, args.snapshot_scale_bytes)
        },
        read_wait: std::time::Duration::from_secs(2),
        tenant_drop_grace: calimero_node::node::TENANT_DROP_GRACE,
        sys_read_lease: args.sys_read_lease_ms.map_or(
            calimero_node::node::DEFAULT_SYS_READ_LEASE,
            std::time::Duration::from_millis,
        ),
        app_read_lease: match args.app_read_lease {
            Some(AppReadLease::On) => Some(true),
            Some(AppReadLease::Off) => Some(false),
            Some(AppReadLease::Auto) | None => None,
        },
        refresh_rotate_after: calimero_node::api::REFRESH_ROTATE_AFTER,
        sign_ups_per_minute: args
            .sign_ups_per_minute
            .unwrap_or(calimero_node::api::SIGN_UPS_PER_MINUTE),
        sealed_handshakes_per_second: args.sealed_handshakes_per_second,
        max_inflight_requests: args
            .max_inflight_requests
            .unwrap_or(calimero_node::api::MAX_INFLIGHT_REQUESTS),
        tee_release: args.tee_release.clone(),
        tee_profile: args.tee_profile.clone(),
        peer_measurements,
        clock_offset_ms: 0,
        budget: None,
        registry: args.registry_url.clone(),
        allow_unsigned_bundles: args.allow_unsigned_bundles.unwrap_or(false) || dev,
        allow_package_uploads: dev,
        app_logs: dev,
        outbound: outbound
            .map(|o| calimero_outbound::OutboundService::from_settings(&o))
            .transpose()?
            .flatten(),
        apps_domain,
        origin_dns: (!dev)
            .then(calimero_node::origin_proof::OriginDns::system)
            .transpose()
            .map_err(|_| eyre::eyre!("the system's DNS configuration could not be read"))?,
        attestation_verifier_url,
        governance: Governance {
            releases: authority(args.release_approvals),
            app_upgrades: authority(args.app_upgrades),
            outbound: authority(args.outbound_approvals),
            deployments: args.deployments.unwrap_or_default(),
            deployers: args.deployers.unwrap_or_default(),
            sign_up: args.sign_up.unwrap_or_default(),
        },
        kms_keys,
        rollback,
        accept_rollback,
    };
    until_stopped(run(config)).await?.stop().await;
    Ok(())
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    let cli = Cli::parse();
    // A local cluster's nodes start one after another, so openraft reports the
    // ones not up yet; that is noise for a developer (RUST_LOG still overrides).
    let default_filter = if matches!(cli.cmd, Cmd::Local(_)) {
        "warn,openraft=off"
    } else {
        "info,openraft=warn"
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| default_filter.into());
    // `attest` prints its answer on stdout, so its logs go to stderr.
    if matches!(cli.cmd, Cmd::Attest(_)) {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
    if matches!(cli.cmd, Cmd::Run { .. } | Cmd::Local(_)) {
        calimero_node::connections::raise_open_files();
    }
    let home = cli.node.as_ref().map(|n| cli.home.join(n));
    let name = cli.node.clone().unwrap_or_default();
    match cli.cmd {
        Cmd::Init { node, force } => {
            let home = need_node(home.as_ref(), "init")?;
            let file = node_config::path(&home);
            if file.exists() && !force {
                eyre::bail!(
                    "{} exists: `merod --node {name} config ...` changes it, `init --force` replaces it",
                    file.display(),
                );
            }
            if node.node_id.is_none() || node.public_url.is_none() {
                eyre::bail!("init needs at least --node-id and --public-url");
            }
            std::fs::create_dir_all(home.join("data"))?;
            node_config::write(&file, &node)?;
            println!("{}", file.display());
            Ok(())
        }
        Cmd::Config { node } => {
            let home = need_node(home.as_ref(), "config")?;
            let file = node_config::path(&home);
            if !file.exists() {
                eyre::bail!("{} does not exist: run `merod init` first", file.display());
            }
            let merged = node.over(node_config::read(&file)?);
            node_config::write(&file, &merged)?;
            print!("{}", std::fs::read_to_string(&file)?);
            Ok(())
        }
        Cmd::Run {
            node,
            accept_rollback,
        } => {
            let args = effective(home.as_ref(), node)?;
            start(home, args, accept_rollback).await
        }
        Cmd::Local(args) => local(args).await,
        Cmd::Inspect(args) => {
            let data_dir = match &args.data_dir {
                Some(d) => d.clone(),
                None => {
                    let h = need_node(home.as_ref(), "inspect")?;
                    effective(home.as_ref(), NodeArgs::default())?
                        .data_dir
                        .unwrap_or_else(|| h.join("data"))
                }
            };
            inspect(&data_dir, &args)
        }
        Cmd::Kms(KmsCmd::DiskKey(cmd)) => cmd.run().await,
        Cmd::Attest(args) => attest(home.as_ref(), args).await,
    }
}

#[cfg(test)]
mod disk_tests {
    use super::require_encrypted_disk;

    /// The store is not sealed by the node: a node with a key from mero-kms runs only on
    /// the TD's encrypted data disk; a development node (no KMS) runs anywhere.
    #[test]
    fn a_kms_node_needs_its_encrypted_disk_and_a_dev_node_does_not() {
        let e = require_encrypted_disk(true, false).unwrap_err().to_string();
        assert!(e.contains("--kms-disk-evidence"), "{e}");
        assert!(require_encrypted_disk(true, true).is_ok());
        assert!(require_encrypted_disk(false, false).is_ok());
    }
}

#[cfg(test)]
mod local_tests {
    use clap::Parser;

    use super::{local_options, Cli, Cmd};

    fn options(flags: &[&str]) -> calimero_node::local::Options {
        let cli = Cli::try_parse_from(["merod", "local"].iter().chain(flags)).unwrap();
        let Cmd::Local(args) = cli.cmd else {
            panic!("not `local`: {:?}", cli.cmd);
        };
        local_options(&args, None)
    }

    fn args(flags: &[&str]) -> super::LocalArgs {
        let cli = Cli::try_parse_from(["merod", "local"].iter().chain(flags)).unwrap();
        let Cmd::Local(args) = cli.cmd else {
            panic!("not `local`: {:?}", cli.cmd);
        };
        args
    }

    /// `--job-nodes` founds a new cluster with a seed kept owner-only in its directory, the same
    /// one on every restart; a cluster kept without one takes no job node.
    #[test]
    fn job_nodes_found_the_cluster_with_an_operator_key_kept_in_its_dir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c");
        let dir_flag = path.to_str().unwrap();
        let none = super::local_operator_seed(&args(&["--dir", dir_flag]), false).unwrap();
        assert_eq!(none, None, "no job nodes, no operator");

        let refused =
            super::local_operator_seed(&args(&["--dir", dir_flag, "--job-nodes", "1"]), true)
                .unwrap_err()
                .to_string();
        assert!(refused.contains("--fresh"), "{refused}");

        let job = args(&["--dir", dir_flag, "--job-nodes", "1"]);
        let seed = super::local_operator_seed(&job, false).unwrap().unwrap();
        assert_eq!(options(&["--job-nodes", "1"]).job_nodes, 1);
        let again = super::local_operator_seed(&args(&["--dir", dir_flag]), true).unwrap();
        assert_eq!(
            again,
            Some(seed),
            "a restart keeps the key genesis recorded"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(path.join("operator.key"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "owner-only");
        }
    }

    /// `merod local` takes `merod run`'s snapshot flags: left out, the log's
    /// size-aware default; `--snapshot-scale-bytes 0`, the fixed cadence.
    #[test]
    fn merod_local_takes_the_snapshot_flags() {
        let default = options(&[]).raft;
        assert_eq!(default.snapshot_every, 1000);
        assert_eq!(
            default.snapshot_scale_bytes,
            Some(calimero_log::DEFAULT_SNAPSHOT_SCALE_BYTES)
        );
        let set = options(&["--snapshot-every", "50", "--snapshot-scale-bytes", "0"]).raft;
        assert_eq!(set.snapshot_every, 50);
        assert_eq!(set.snapshot_scale_bytes, None);
        let scaled = options(&["--snapshot-scale-bytes", "4096"]).raft;
        assert_eq!(scaled.snapshot_scale_bytes, Some(4096));
    }
}

#[cfg(test)]
mod dev_mode_tests {
    use super::{dev_mode_with, has_tdx_guest_flag};

    /// Only the kernel's `tdx_guest` flag marks a TDX guest, not a flag that merely contains it.
    #[test]
    fn a_tdx_guest_is_known_by_its_cpu_flag() {
        assert!(has_tdx_guest_flag(
            "processor\t: 0\nflags\t\t: fpu vme tdx_guest x2apic\n"
        ));
        assert!(!has_tdx_guest_flag("flags\t\t: fpu vme x2apic\n"));
        assert!(!has_tdx_guest_flag("flags\t\t: fpu not_tdx_guest\n"));
        assert!(!has_tdx_guest_flag("model name\t: tdx_guest\n"));
    }

    /// `--dev` (mock attestation) is refused on a TDX guest unless explicitly allowed; off TDX,
    /// and without `--dev`, nothing changes.
    #[test]
    fn dev_mode_is_refused_on_tdx_hardware_unless_allowed() {
        let e = dev_mode_with(true, true, false).unwrap_err().to_string();
        assert!(
            e.contains("TDX guest") && e.contains("MEROD_ALLOW_MOCK_ON_TDX"),
            "{e}"
        );
        assert!(dev_mode_with(true, true, true).unwrap());
        assert!(dev_mode_with(true, false, false).unwrap());
        assert!(!dev_mode_with(false, true, false).unwrap());
    }
}
