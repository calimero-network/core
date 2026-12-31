//! The node's configuration, `{home}/{node}/config.toml` (v1's place for it).
//!
//! One set of fields serves as `init`'s, `config`'s and `run`'s flags and as
//! the file: every field is optional, so a flag given overrides the file
//! ([`NodeArgs::over`]) and a flag left out keeps it. Environment variables
//! (`MEROD_*`) count as given flags, so a container can run without a file.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use calimero_node::system::{Authority, Deployers, Deployments, SignUp};
use clap::{Args, ValueEnum};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

/// SHA-256 of the empty string.
const EMPTY_SHA256: [u8; 32] = [
    0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f, 0xb9, 0x24,
    0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b, 0x78, 0x52, 0xb8, 0x55,
];

pub fn path(home: &Path) -> PathBuf {
    home.join("config.toml")
}

pub fn read(file: &Path) -> eyre::Result<NodeArgs> {
    let text = std::fs::read_to_string(file)
        .map_err(|e| eyre::eyre!("reading {}: {e}", file.display()))?;
    toml::from_str(&text).map_err(|e| eyre::eyre!("{}: {e}", file.display()))
}

/// Write `args` to `file`, readable by its owner only, whatever mode an
/// existing one had: it may hold the ops token or a development storage key.
pub fn write(file: &Path, args: &NodeArgs) -> eyre::Result<()> {
    let text = toml::to_string_pretty(args)?;
    calimero_utils_fs::replace_owner_only(file, text.as_bytes())
        .map_err(|e| eyre::eyre!("writing {}: {e}", file.display()))
}

fn authority(s: &str) -> Result<Authority, String> {
    match s {
        "owner" => Ok(Authority::Owner),
        "operator" => Ok(Authority::Operator),
        other => Err(format!("{other:?}: expected owner or operator")),
    }
}

fn deployments(s: &str) -> Result<Deployments, String> {
    match s {
        "open" => Ok(Deployments::Open),
        "granted" => Ok(Deployments::Granted),
        other => Err(format!("{other:?}: expected open or granted")),
    }
}

fn deployers(s: &str) -> Result<Deployers, String> {
    match s {
        "operator" => Ok(Deployers::Operator),
        "owner" => Ok(Deployers::Owner),
        other => Err(format!("{other:?}: expected operator or owner")),
    }
}

fn sign_up(s: &str) -> Result<SignUp, String> {
    match s {
        "open" => Ok(SignUp::Open),
        "invite" => Ok(SignUp::Invite),
        "closed" => Ok(SignUp::Closed),
        other => Err(format!("{other:?}: expected open, invite or closed")),
    }
}

/// The file's half of a flag's `range(1..)`, which clap checks on flags and variables alone.
fn at_least_one<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    match Option::<u64>::deserialize(d)? {
        Some(0) => Err(D::Error::custom("must be at least 1")),
        n => Ok(n),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppReadLease {
    Auto,
    On,
    Off,
}

#[derive(Clone, Debug, Default, Args, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct NodeArgs {
    /// This node's id in the cluster.
    #[arg(long, env = "MEROD_NODE_ID")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<u64>,
    /// Address to listen on [default: 0.0.0.0:2528].
    #[arg(long, env = "MEROD_LISTEN")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listen: Option<SocketAddr>,
    /// Base URL peers and clients use for this node.
    #[arg(long, env = "MEROD_PUBLIC_URL")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    /// Where the node keeps its state [default: {home}/{node}/data].
    #[arg(long, env = "MEROD_DATA_DIR")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<PathBuf>,
    /// Cluster members as `id=url`, comma separated (this node included).
    #[arg(long, env = "MEROD_PEERS", value_delimiter = ',')]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<String>,
    /// Form the system group with `--peers` as voters (first start).
    #[arg(long, env = "MEROD_BOOTSTRAP", num_args = 0..=1, default_missing_value = "true")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bootstrap: Option<bool>,
    /// The cluster's name [default: dev].
    #[arg(long, env = "MEROD_CLUSTER")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster: Option<String>,
    /// Development mode: mock quotes, a dev storage key, plain requests allowed.
    #[arg(long, env = "MEROD_DEV", num_args = 0..=1, default_missing_value = "true")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dev: Option<bool>,
    /// Storage key (hex; development only). In production it comes from mero-kms after attestation.
    #[arg(long, env = "MEROD_STORAGE_KEY")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_key: Option<String>,
    /// Run as a job node: it runs compute for the cluster's apps and holds no
    /// app, no vote and no key of the cluster; flags that would give it one are refused.
    #[arg(long, env = "MEROD_JOB_NODE", num_args = 0..=1, default_missing_value = "true")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_node: Option<bool>,
    /// With `--job-node`: the cluster's identity key, hex (`meroctl ops cluster`); the job node
    /// takes work and components only from the cluster that signs with it.
    #[arg(long, env = "MEROD_CLUSTER_IDENTITY")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster_identity: Option<String>,
    /// With `--job-node`: how many compute runs it takes at once [default: 8].
    #[arg(long, env = "MEROD_JOB_SLOTS")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_slots: Option<usize>,
    /// How many milliseconds an access check may reuse a recent system
    /// read-index round instead of running its own [default: 50]. A non-zero
    /// value is the maximum a revocation may lag on a replica that has not yet
    /// applied it; a refusal is judged again on a round of its own, so a grant
    /// or a new key is honoured at once. Zero keeps a round per newly-arrived
    /// request, so a revocation takes effect the moment it commits.
    #[arg(long, env = "MEROD_SYS_READ_LEASE_MS")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sys_read_lease_ms: Option<u64>,
    /// Whether an app's leader serves strong reads from a read lease instead of a majority
    /// round per read: `on`, `off`, or `auto` (on only where the clock source is `tsc`; then the
    /// organizations' and session groups take it too)
    /// [default: auto].
    #[arg(long, env = "MEROD_APP_READ_LEASE")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_read_lease: Option<AppReadLease>,
    /// How many applied entries a group's log grows between snapshots
    /// [default: 1000]: the fixed cadence, or with a size-aware one
    /// (`--snapshot-scale-bytes`) the cadence of a state within one scale unit.
    #[arg(long, env = "MEROD_SNAPSHOT_EVERY", value_parser = clap::value_parser!(u64).range(1..))]
    #[serde(
        deserialize_with = "at_least_one",
        skip_serializing_if = "Option::is_none"
    )]
    pub snapshot_every: Option<u64>,
    /// Make each group's snapshot cadence size-aware: the state size in bytes
    /// one snapshot interval covers [default: 16777216, 16 MiB]. A group
    /// snapshots every `snapshot_every * clamp(state_bytes / this, 1, 64)`
    /// applied entries, so a large app re-seals its whole state less often
    /// (less write amplification) at the cost of a longer log between
    /// snapshots. 0: off, every group snapshots every `snapshot_every` entries
    /// whatever its size.
    #[arg(long, env = "MEROD_SNAPSHOT_SCALE_BYTES")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_scale_bytes: Option<u64>,
    /// Read apps' records from the node's database, through its block cache, rather than keep
    /// a copy of them all in memory. Nodes of one cluster may differ, and a node started with
    /// the other value brings its rows to it. A store once started so is read by no release
    /// before 1.0.0-rc.50.
    #[arg(long, env = "MEROD_RECORDS_ON_DISK", num_args = 0..=1, default_missing_value = "true")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub records_on_disk: Option<bool>,
    /// The node database's block cache, in MiB [default: 128, or with `--records-on-disk` a
    /// quarter of the machine's memory]: one cache every group the
    /// node holds reads through (they share one database). `calimero_db_block_cache_bytes`
    /// shows its use.
    #[arg(long, env = "MEROD_BLOCK_CACHE_MIB", value_parser = clap::value_parser!(u64).range(1..))]
    #[serde(
        deserialize_with = "at_least_one",
        skip_serializing_if = "Option::is_none"
    )]
    pub block_cache_mib: Option<u64>,
    /// The most the node database's memtables hold, every group's together, before they
    /// flush, in MiB [default: 256]. `calimero_db_memtable_bytes` shows their use.
    #[arg(long, env = "MEROD_WRITE_BUFFER_MIB", value_parser = clap::value_parser!(u64).range(1..))]
    #[serde(
        deserialize_with = "at_least_one",
        skip_serializing_if = "Option::is_none"
    )]
    pub write_buffer_mib: Option<u64>,
    /// The most the node database's write-ahead log takes on disk before the memtables it
    /// covers flush, in MiB [default: 256]. `calimero_db_wal_bytes` shows its use.
    #[arg(long, env = "MEROD_MAX_WAL_MIB", value_parser = clap::value_parser!(u64).range(1..))]
    #[serde(
        deserialize_with = "at_least_one",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_wal_mib: Option<u64>,
    /// Accounts this node creates per minute [default: 30], a minute's worth at once; past
    /// it a sign-up is refused `429 RATE_LIMITED` with `Retry-After`. Account creation is a
    /// replicated system write, so each node bounds its rate; invited sign-ups count.
    #[arg(long, env = "MEROD_SIGN_UPS_PER_MINUTE", value_parser = clap::value_parser!(u32).range(1..))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_ups_per_minute: Option<u32>,
    /// Anonymous sealed handshakes (new client sessions) this node answers per
    /// second [default: 100], twice that at once; past it a handshake is refused
    /// `503 busy` with `Retry-After`, which clients wait out. Raise it for a
    /// cluster many people reach at once.
    #[arg(long, env = "MEROD_SEALED_HANDSHAKES_PER_SECOND", value_parser = clap::value_parser!(u32).range(1..))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sealed_handshakes_per_second: Option<u32>,
    /// Client requests this node serves at once [default: 512]; past it a request
    /// is answered `503 UNAVAILABLE` at once, which clients retry, rather than
    /// queued. 0: no bound. The cluster's own traffic is never refused.
    #[arg(long, env = "MEROD_MAX_INFLIGHT_REQUESTS")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_inflight_requests: Option<usize>,
    /// The passkey (WebAuthn) relying party id [default: localhost]. It must
    /// be a registrable suffix of every host that runs a passkey ceremony:
    /// each `--origins` host and `--apps-domain` must equal it or be a
    /// subdomain of it (`calimero.network` covers `console.calimero.network`
    /// and `{label}.apps.calimero.network`), or the browser refuses every
    /// sign-in there. merod refuses to start otherwise. Origins on an IP
    /// address are exempt (they can only be CORS origins).
    #[arg(long, env = "MEROD_RP_ID")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rp_id: Option<String>,
    /// Origins allowed to run passkey ceremonies and call the API from a
    /// browser [default: http://localhost:3000].
    #[arg(long, env = "MEROD_ORIGINS", value_delimiter = ',')]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<String>,
    /// The Ops API token.
    #[arg(long, env = "MEROD_OPS_TOKEN", hide_env_values = true)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ops_token: Option<String>,
    /// The ops token's hex SHA-256 instead of the token: the machine's
    /// configuration then holds nothing an operator can sign in with.
    #[arg(long, env = "MEROD_OPS_TOKEN_SHA256", conflicts_with = "ops_token")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ops_token_sha256: Option<String>,
    /// The operator's Ed25519 verify key, hex: every operator decision (a
    /// release approval, an upgrade, an outbound approval where the operator
    /// holds it) must carry its signature. Recorded at genesis.
    #[arg(long, env = "MEROD_OPERATOR_KEY")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operator_key: Option<String>,
    /// A plain-HTTP address serving only `GET /metrics` (Prometheus text, the
    /// counts `/ops/metrics` answers), for a scraper that cannot open the sealed
    /// channel; bind it to a private address. Off by default.
    #[arg(long, env = "MEROD_METRICS_LISTEN")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metrics_listen: Option<std::net::SocketAddr>,
    /// How many nodes hold each app [default: 3].
    #[arg(long, env = "MEROD_REPLICAS")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replicas: Option<usize>,
    /// Where this node writes encrypted backups of the groups it leads, every
    /// 60 seconds. Set it on every node: a group led by a node without it is
    /// not backed up.
    #[arg(long, env = "MEROD_BACKUP_DIR")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_dir: Option<PathBuf>,
    /// The state file of the program that uploads `--backup-dir`, outside that
    /// directory. With it the node deletes the bytes of files no backup needs
    /// only once they are uploaded, and deletes uploaded backups older than the
    /// newest complete one.
    #[arg(long, env = "MEROD_BACKUP_UPLOAD_STATE")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_upload_state: Option<PathBuf>,
    /// The address that program gets its upload links from (on Calimero Cloud mdma's), exactly
    /// as `url` in its state file; not the bucket's. While the file names it and says that the
    /// bucket answered in the last 7 days, the node writes each app's log entries every minute
    /// instead of its whole state.
    #[arg(
        long,
        env = "MEROD_BACKUP_UPLOAD_URL",
        requires = "backup_upload_state"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_upload_url: Option<String>,
    /// The recovery disk: backups sealed to the public key of whoever
    /// upgrades each app (the operator, or the app's owner), which open with
    /// that key alone, so they outlive every mero-kms. A mounted plain
    /// filesystem; nothing written there opens without the holder's key.
    #[arg(long, env = "MEROD_RECOVERY_DIR")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_dir: Option<PathBuf>,
    /// A PEM file of extra CA roots this node trusts for HTTPS to its peers
    /// (attestation, the cluster key, the sealed channel, job nodes), on top
    /// of the built-in web roots. For a test environment whose node
    /// certificates come from a CA browsers do not trust, such as the Let's
    /// Encrypt staging CA. A file that holds no certificate stops the node.
    #[arg(long, env = "MEROD_TLS_EXTRA_ROOTS")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_extra_roots: Option<PathBuf>,
    /// Found a cluster again from a recovery disk (with `--bootstrap`, on an
    /// empty data directory), after every mero-kms it used is gone: the
    /// founder waits for the operator's key to the newest `system` file in
    /// `DIR/operator/` (`meroctl ops recover`), then each app is restored
    /// from its own file. Every node of the old cluster must be stopped.
    #[arg(long, env = "MEROD_RECOVER_FROM", conflicts_with = "restore_from")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recover_from: Option<PathBuf>,
    /// Found the cluster again from the backups in this directory (with
    /// `--bootstrap`, on an empty data directory): its cluster key from the
    /// copy this release's mero-kms opens, its system state from the newest
    /// system backup. It must hold every node's backups: one node's own has old
    /// files, or none, of the groups others led. Every node of the cluster
    /// backed up must be stopped.
    #[arg(long, env = "MEROD_RESTORE_FROM")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore_from: Option<PathBuf>,
    /// A file holding the storage key material (development only).
    #[arg(long, env = "MEROD_STORAGE_KEY_FILE", conflicts_with_all = ["storage_key", "kms_url"])]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_key_file: Option<PathBuf>,
    /// Fetch the storage key from mero-kms (needs `--kms-identity`); the only source in TDX mode.
    #[arg(long, env = "MEROD_KMS_URL", conflicts_with = "storage_key")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kms_url: Option<String>,
    /// The cluster's disk identity (shared by its nodes, so they derive one key).
    #[arg(long, env = "MEROD_KMS_IDENTITY")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kms_identity: Option<PathBuf>,
    /// What `merod kms disk-key --evidence-out` recorded of the KMS that
    /// released the data disk's key (on tmpfs/ramfs), to report in the node's
    /// attestation beside the storage key's.
    #[arg(long, env = "MEROD_KMS_DISK_EVIDENCE")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kms_disk_evidence: Option<PathBuf>,
    /// The mero-tee release this image is (names the signed measurements).
    #[arg(long, env = "MERO_TEE_VERSION")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tee_release: Option<String>,
    /// The mero-tee image profile this node runs.
    #[arg(long, env = "MERO_TEE_PROFILE")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tee_profile: Option<String>,
    /// Profiles a peer's quote may match (default: this node's own profile).
    #[arg(long, env = "MEROD_PEER_PROFILES", value_delimiter = ',')]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peer_profiles: Vec<String>,
    /// The oldest mero-tee release a peer may run.
    #[arg(long, env = "MEROD_PEER_MIN_RELEASE")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_min_release: Option<String>,
    /// The package registry nodes fetch signed releases from.
    #[arg(long, env = "MEROD_REGISTRY_URL")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry_url: Option<String>,
    /// Accept raw WASM uploads, which carry no publisher signature (default: only with --dev).
    #[arg(long, env = "MEROD_ALLOW_UNSIGNED_BUNDLES", num_args = 0..=1, default_missing_value = "true")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_unsigned_bundles: Option<bool>,
    /// Who approves the mero-tee releases that may hold the apps' data
    /// (cluster upgrades): `owner` (each app's owner, with a passkey) or
    /// `operator` (for every app) [default: owner]. Fixed when the cluster
    /// first starts and attested with every receipt key, as are the two below.
    #[arg(long, env = "MEROD_RELEASE_APPROVALS", value_parser = authority)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_approvals: Option<Authority>,
    /// Who upgrades apps to another bundle: `owner` or `operator` [default: owner].
    #[arg(long, env = "MEROD_APP_UPGRADES", value_parser = authority)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_upgrades: Option<Authority>,
    /// Who approves the URL prefixes apps may call out to: `owner` or
    /// `operator` [default: owner].
    #[arg(long, env = "MEROD_OUTBOUND_APPROVALS", value_parser = authority)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbound_approvals: Option<Authority>,
    /// Who may install apps: `open` (any account) or `granted` (only
    /// accounts holding a deployer grant; anyone may still create instances
    /// of the releases they see) [default: open]. Fixed at first start and
    /// attested, as above; the operator may later move `open` to `granted`
    /// (`POST /ops/deployments/granted`), never back.
    #[arg(long, env = "MEROD_DEPLOYMENTS", value_parser = deployments)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployments: Option<Deployments>,
    /// Who grants deployers where deployments are `granted`: `operator` (its
    /// key) or `owner` (the cluster's owner, once the operator names it)
    /// [default: operator]. Fixed at first start and attested.
    #[arg(long, env = "MEROD_DEPLOYERS", value_parser = deployers)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployers: Option<Deployers>,
    /// Who may create an account: `open` (anyone who reaches the cluster),
    /// `invite` (an organization invite or a cluster sign-up invite) or
    /// `closed` (only a cluster sign-up invite the operator or owner issued)
    /// [default: open]. Written at first start and attested; later changed
    /// only by the operator's signature (`POST /ops/sign-up`) or, once named,
    /// the cluster owner's passkey (`POST /sign-up`).
    #[arg(long, env = "MEROD_SIGN_UP", value_parser = sign_up)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_up: Option<SignUp>,
    /// Serve app frontends from their releases at `{label}.{DOMAIN}`, one
    /// origin per package (a wildcard DNS name pointing at the cluster).
    #[arg(long, env = "MEROD_APPS_DOMAIN")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apps_domain: Option<String>,
    /// The independent attestation verifier the consent page links to, so a
    /// person can check this node's TDX attestation and release on the
    /// verifier's own origin (`https://verify.calimero.network`): `https`
    /// (`http` only for localhost), no query or fragment. Unset: no link.
    #[arg(long, env = "MEROD_ATTESTATION_VERIFIER_URL")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attestation_verifier_url: Option<String>,
    /// A TOML file whose `[outbound]` table replaces the configuration's.
    #[arg(long, env = "MEROD_SETTINGS")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<PathBuf>,
    /// The outbound HTTPS policy (hosts, secrets): the file's `[outbound]`
    /// table. Without one, apps cannot call out.
    #[arg(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbound: Option<calimero_outbound::OutboundSettings>,
}

impl NodeArgs {
    /// The first flag given that a job node has no use for: it has no store,
    /// key, KMS, API, apps or system group.
    #[must_use]
    pub fn job_node_conflicts(&self) -> Option<&'static str> {
        [
            ("--public-url", self.public_url.is_some()),
            ("--peers", !self.peers.is_empty()),
            ("--peer-profiles", !self.peer_profiles.is_empty()),
            ("--peer-min-release", self.peer_min_release.is_some()),
            ("--bootstrap", self.bootstrap == Some(true)),
            ("--storage-key", self.storage_key.is_some()),
            ("--storage-key-file", self.storage_key_file.is_some()),
            ("--kms-url", self.kms_url.is_some()),
            ("--kms-identity", self.kms_identity.is_some()),
            ("--ops-token", self.ops_token.is_some()),
            ("--ops-token-sha256", self.ops_token_sha256.is_some()),
            ("--metrics-listen", self.metrics_listen.is_some()),
            ("--replicas", self.replicas.is_some()),
            ("--backup-dir", self.backup_dir.is_some()),
            ("--backup-upload-state", self.backup_upload_state.is_some()),
            ("--recovery-dir", self.recovery_dir.is_some()),
            ("--recover-from", self.recover_from.is_some()),
            ("--restore-from", self.restore_from.is_some()),
            ("--registry-url", self.registry_url.is_some()),
            (
                "--allow-unsigned-bundles",
                self.allow_unsigned_bundles == Some(true),
            ),
            ("--release-approvals", self.release_approvals.is_some()),
            ("--app-upgrades", self.app_upgrades.is_some()),
            ("--outbound-approvals", self.outbound_approvals.is_some()),
            ("--apps-domain", self.apps_domain.is_some()),
            (
                "--attestation-verifier-url",
                self.attestation_verifier_url.is_some(),
            ),
            (
                "--settings",
                self.settings.is_some() || self.outbound.is_some(),
            ),
            ("--rp-id", self.rp_id.is_some()),
            ("--origins", !self.origins.is_empty()),
            ("--operator-key", self.operator_key.is_some()),
        ]
        .into_iter()
        .find_map(|(flag, given)| given.then_some(flag))
    }

    /// The cluster identity as 32 bytes: exactly 64 hex digits, nothing else.
    pub fn parse_cluster_identity(text: &str) -> eyre::Result<[u8; 32]> {
        let mut identity = [0u8; 32];
        hex::decode_to_slice(text, &mut identity).map_err(|_| {
            eyre::eyre!("--cluster-identity is 64 hex digits (meroctl ops cluster)")
        })?;
        Ok(identity)
    }

    /// Refuse an ops credential that any request carries: an empty token, or
    /// the hash of one, would match a request with no `Authorization` header.
    /// A hash is 64 hex digits, as `/ops` compares it.
    pub fn check_ops_token(&self) -> eyre::Result<()> {
        if self
            .ops_token
            .as_deref()
            .is_some_and(|t| t.trim().is_empty())
        {
            eyre::bail!("--ops-token is empty; leave it out to disable the Ops API");
        }
        let Some(hash) = &self.ops_token_sha256 else {
            return Ok(());
        };
        let mut digest = [0u8; 32];
        if hex::decode_to_slice(hash, &mut digest).is_err() {
            eyre::bail!("--ops-token-sha256 is 64 hex digits (the token's SHA-256)");
        }
        if digest == EMPTY_SHA256 {
            eyre::bail!("--ops-token-sha256 is the hash of an empty token");
        }
        Ok(())
    }

    /// These values, and `base`'s where these leave one out.
    #[must_use]
    pub fn over(self, base: Self) -> Self {
        fn list(a: Vec<String>, b: Vec<String>) -> Vec<String> {
            if a.is_empty() {
                b
            } else {
                a
            }
        }
        Self {
            node_id: self.node_id.or(base.node_id),
            listen: self.listen.or(base.listen),
            public_url: self.public_url.or(base.public_url),
            data_dir: self.data_dir.or(base.data_dir),
            peers: list(self.peers, base.peers),
            bootstrap: self.bootstrap.or(base.bootstrap),
            cluster: self.cluster.or(base.cluster),
            dev: self.dev.or(base.dev),
            job_node: self.job_node.or(base.job_node),
            cluster_identity: self.cluster_identity.or(base.cluster_identity),
            job_slots: self.job_slots.or(base.job_slots),
            sys_read_lease_ms: self.sys_read_lease_ms.or(base.sys_read_lease_ms),
            app_read_lease: self.app_read_lease.or(base.app_read_lease),
            snapshot_every: self.snapshot_every.or(base.snapshot_every),
            snapshot_scale_bytes: self.snapshot_scale_bytes.or(base.snapshot_scale_bytes),
            records_on_disk: self.records_on_disk.or(base.records_on_disk),
            block_cache_mib: self.block_cache_mib.or(base.block_cache_mib),
            write_buffer_mib: self.write_buffer_mib.or(base.write_buffer_mib),
            max_wal_mib: self.max_wal_mib.or(base.max_wal_mib),
            sign_ups_per_minute: self.sign_ups_per_minute.or(base.sign_ups_per_minute),
            sealed_handshakes_per_second: self
                .sealed_handshakes_per_second
                .or(base.sealed_handshakes_per_second),
            max_inflight_requests: self.max_inflight_requests.or(base.max_inflight_requests),
            storage_key: self.storage_key.or(base.storage_key),
            rp_id: self.rp_id.or(base.rp_id),
            origins: list(self.origins, base.origins),
            ops_token: self.ops_token.or(base.ops_token),
            ops_token_sha256: self.ops_token_sha256.or(base.ops_token_sha256),
            operator_key: self.operator_key.or(base.operator_key),
            metrics_listen: self.metrics_listen.or(base.metrics_listen),
            replicas: self.replicas.or(base.replicas),
            backup_dir: self.backup_dir.or(base.backup_dir),
            backup_upload_state: self.backup_upload_state.or(base.backup_upload_state),
            backup_upload_url: self.backup_upload_url.or(base.backup_upload_url),
            recovery_dir: self.recovery_dir.or(base.recovery_dir),
            tls_extra_roots: self.tls_extra_roots.or(base.tls_extra_roots),
            recover_from: self.recover_from.or(base.recover_from),
            restore_from: self.restore_from.or(base.restore_from),
            storage_key_file: self.storage_key_file.or(base.storage_key_file),
            kms_url: self.kms_url.or(base.kms_url),
            kms_identity: self.kms_identity.or(base.kms_identity),
            kms_disk_evidence: self.kms_disk_evidence.or(base.kms_disk_evidence),
            tee_release: self.tee_release.or(base.tee_release),
            tee_profile: self.tee_profile.or(base.tee_profile),
            peer_profiles: list(self.peer_profiles, base.peer_profiles),
            peer_min_release: self.peer_min_release.or(base.peer_min_release),
            registry_url: self.registry_url.or(base.registry_url),
            allow_unsigned_bundles: self.allow_unsigned_bundles.or(base.allow_unsigned_bundles),
            release_approvals: self.release_approvals.or(base.release_approvals),
            app_upgrades: self.app_upgrades.or(base.app_upgrades),
            outbound_approvals: self.outbound_approvals.or(base.outbound_approvals),
            deployments: self.deployments.or(base.deployments),
            deployers: self.deployers.or(base.deployers),
            sign_up: self.sign_up.or(base.sign_up),
            apps_domain: self.apps_domain.or(base.apps_domain),
            attestation_verifier_url: self
                .attestation_verifier_url
                .or(base.attestation_verifier_url),
            settings: self.settings.or(base.settings),
            outbound: self.outbound.or(base.outbound),
        }
    }
}

/// The Raft settings `--snapshot-every` and `--snapshot-scale-bytes` give
/// (`merod run` and `merod local` alike): each left out keeps
/// [`calimero_log::Config::default`]'s, and a scale of 0 turns the size-aware
/// cadence off.
pub fn raft_config(
    snapshot_every: Option<u64>,
    snapshot_scale_bytes: Option<u64>,
) -> calimero_log::Config {
    let base = calimero_log::Config::default();
    calimero_log::Config {
        snapshot_every: snapshot_every.unwrap_or(base.snapshot_every),
        snapshot_scale_bytes: match snapshot_scale_bytes {
            Some(0) => None,
            Some(scale) => Some(scale),
            None => base.snapshot_scale_bytes,
        },
        ..base
    }
}

/// The block cache of a node that reads apps' records from disk, unless it is told one: a
/// quarter of the memory it may use, in MiB. `None` where that is not known (not Linux).
pub fn quarter_of_memory() -> Option<u64> {
    let machine = std::fs::read_to_string("/proc/meminfo").ok()?;
    let cgroup = std::fs::read_to_string("/sys/fs/cgroup/memory.max").unwrap_or_default();
    quarter_mib(&machine, &cgroup)
}

/// A quarter of `/proc/meminfo`'s total, or of the cgroup's `memory.max` where it is less.
fn quarter_mib(meminfo: &str, cgroup_max: &str) -> Option<u64> {
    let total = meminfo.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
    let total_kib: u64 = total.trim().strip_suffix(" kB")?.trim().parse().ok()?;
    // "max" where the cgroup sets no limit.
    let limit_kib = (cgroup_max.trim().parse::<u64>()).map_or(u64::MAX, |bytes| bytes / 1024);
    Some((total_kib.min(limit_kib) / 1024 / 4).max(1))
}

/// What the node's database may use (`--block-cache-mib`, `--write-buffer-mib`,
/// `--max-wal-mib`): each left out keeps [`calimero_log::store::MemoryBudget::default`]'s.
pub fn memory_budget(
    block_cache_mib: Option<u64>,
    write_buffer_mib: Option<u64>,
    max_wal_mib: Option<u64>,
) -> calimero_log::store::MemoryBudget {
    let base = calimero_log::store::MemoryBudget::default();
    let bytes = |mib: u64| usize::try_from(mib.saturating_mul(1024 * 1024)).unwrap_or(usize::MAX);
    calimero_log::store::MemoryBudget {
        block_cache_bytes: block_cache_mib.map_or(base.block_cache_bytes, bytes),
        write_buffer_bytes: write_buffer_mib.map_or(base.write_buffer_bytes, bytes),
        max_wal_bytes: max_wal_mib
            .map_or(base.max_wal_bytes, |mib| mib.saturating_mul(1024 * 1024)),
    }
}

/// Refuse a relying party id the browser would reject on one of the hosts
/// that runs a passkey ceremony: WebAuthn needs the rp id to equal the page's
/// host or be a dot-bounded suffix of it, or every ceremony there fails with
/// an opaque `SecurityError`. Checks `--apps-domain` (its frontends are at
/// `{label}.{domain}`) and each `--origins` host; an origin on an IP address
/// is skipped, since no domain rp id can cover it and it can only be a CORS
/// origin.
pub fn check_rp_id(
    rp_id: &str,
    origins: &[String],
    apps_domain: Option<&str>,
) -> Result<(), String> {
    let rp = normalize(rp_id);
    if rp.is_empty() {
        return Err("--rp-id is empty".to_owned());
    }
    if let Some(domain) = apps_domain {
        if !covers(&rp, &normalize(domain)) {
            return Err(format!(
                "--apps-domain {domain:?} is not {rp:?} or a subdomain of it, so --rp-id {rp:?} \
                 cannot be used by app frontends at {{label}}.{domain}: every passkey sign-in \
                 there would fail. Set --rp-id to a suffix of both (e.g. the apps domain's parent)"
            ));
        }
    }
    for origin in origins {
        let host = origin_host(origin).ok_or_else(|| format!("--origins {origin:?}: no host"))?;
        if is_ip(&host) {
            continue;
        }
        if !covers(&rp, &host) {
            return Err(format!(
                "--origins {origin:?}: host {host:?} is not {rp:?} or a subdomain of it, so \
                 every passkey sign-in from it would fail. Set --rp-id to a suffix of every \
                 origin's host, or drop the origin"
            ));
        }
    }
    Ok(())
}

fn normalize(host: &str) -> String {
    host.trim().trim_matches('.').to_ascii_lowercase()
}

/// `host` equals `rp` or ends in `.{rp}`.
fn covers(rp: &str, host: &str) -> bool {
    host == rp
        || host
            .strip_suffix(rp)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// The host of `scheme://[user@]host[:port][/path]`, lowercased, port dropped.
fn origin_host(origin: &str) -> Option<String> {
    let rest = origin.trim();
    let rest = rest.split_once("://").map_or(rest, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    let host = if let Some(v6) = authority.strip_prefix('[') {
        format!("[{}]", v6.split(']').next()?)
    } else {
        authority.split(':').next()?.to_owned()
    };
    let host = normalize(&host);
    (!host.is_empty()).then_some(host)
}

fn is_ip(host: &str) -> bool {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    /// Left out, the snapshot schedule is the log's default (size-aware); a
    /// scale of 0 is the fixed cadence, and each flag sets its own half.
    #[test]
    fn the_snapshot_flags_shape_the_raft_config() {
        let default = raft_config(None, None);
        assert_eq!(default.snapshot_every, 1000);
        assert_eq!(
            default.snapshot_scale_bytes,
            Some(calimero_log::DEFAULT_SNAPSHOT_SCALE_BYTES)
        );
        let off = raft_config(Some(5000), Some(0));
        assert_eq!(off.snapshot_every, 5000);
        assert_eq!(off.snapshot_scale_bytes, None);
        assert_eq!(
            raft_config(None, Some(4096)).snapshot_scale_bytes,
            Some(4096)
        );
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_memory_flags_size_the_database_caches() {
        let default = memory_budget(None, None, None);
        assert_eq!(default, calimero_log::store::MemoryBudget::default());
        let set = memory_budget(Some(64), Some(32), Some(16));
        assert_eq!(set.block_cache_bytes, 64 * 1024 * 1024);
        assert_eq!(set.write_buffer_bytes, 32 * 1024 * 1024);
        assert_eq!(set.max_wal_bytes, 16 * 1024 * 1024);
    }

    #[test]
    fn a_quarter_of_memory_is_of_the_machine_or_its_cgroup() {
        const MEMINFO: &str = "MemTotal:       16384000 kB\nMemFree:          123 kB\n";
        assert_eq!(quarter_mib(MEMINFO, "max\n"), Some(4000));
        assert_eq!(quarter_mib(MEMINFO, ""), Some(4000));
        assert_eq!(quarter_mib(MEMINFO, "2147483648\n"), Some(512));
        assert_eq!(quarter_mib("MemFree: 1 kB\n", "max"), None);
    }

    #[test]
    fn records_on_disk_is_off_unless_the_flag_or_the_file_says_so() {
        let given = |flags: &[&str]| {
            let args = [&["merod"], flags].concat();
            Flags::try_parse_from(args).unwrap().node
        };
        let file: NodeArgs = toml::from_str("records-on-disk = true").unwrap();
        assert_eq!(given(&[]).records_on_disk, None);
        assert_eq!(given(&["--records-on-disk"]).records_on_disk, Some(true));
        assert_eq!(given(&[]).over(file.clone()).records_on_disk, Some(true));
        let off = given(&["--records-on-disk=false"]).over(file);
        assert_eq!(off.records_on_disk, Some(false));
    }

    #[derive(clap::Parser)]
    struct Flags {
        #[command(flatten)]
        node: NodeArgs,
    }

    const AT_LEAST_ONE: [&str; 4] = [
        "snapshot-every",
        "block-cache-mib",
        "write-buffer-mib",
        "max-wal-mib",
    ];

    /// RocksDB and Raft read a 0 as something else than "none": the log's cap as "choose one".
    #[test]
    fn a_zero_is_refused_from_the_flag_and_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        for name in AT_LEAST_ONE {
            let given = |n: u32| Flags::try_parse_from(["merod", &format!("--{name}={n}")]);
            assert!(given(1).is_ok(), "{name}");
            assert!(given(0).is_err(), "--{name}=0 is refused");

            let stored = |n: u32| {
                std::fs::write(&file, format!("{name} = {n}\n")).unwrap();
                read(&file)
            };
            assert!(stored(1).is_ok(), "{name}");
            let e = stored(0).expect_err(name).to_string();
            assert!(e.contains(name) && e.contains("at least 1"), "{e}");
        }
    }

    #[test]
    fn a_read_lease_is_auto_on_or_off_from_the_flag_and_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        let given = |v: &str| Flags::try_parse_from(["merod", &format!("--app-read-lease={v}")]);
        let stored = |v: &str| {
            std::fs::write(&file, format!("app-read-lease = \"{v}\"\n")).unwrap();
            read(&file)
        };
        for (v, want) in [
            ("auto", AppReadLease::Auto),
            ("on", AppReadLease::On),
            ("off", AppReadLease::Off),
        ] {
            assert!(given(v).is_ok(), "{v}");
            assert_eq!(stored(v).unwrap().app_read_lease, Some(want));
        }
        for v in ["of", "Off", "false", ""] {
            assert!(given(v).is_err(), "--app-read-lease={v} is refused");
            let e = stored(v).expect_err(v).to_string();
            assert!(e.contains("app-read-lease"), "{e}");
        }
    }

    #[test]
    fn the_files_sizes_survive_the_merge_with_the_flags() {
        let text: String = AT_LEAST_ONE.map(|name| format!("{name} = 7\n")).concat();
        let file: NodeArgs = toml::from_str(&text).unwrap();
        let of = |a: &NodeArgs| {
            [
                a.snapshot_every,
                a.block_cache_mib,
                a.write_buffer_mib,
                a.max_wal_mib,
            ]
        };
        assert_eq!(of(&NodeArgs::default().over(file.clone())), [Some(7); 4]);
        let given = Flags::try_parse_from(["merod", "--max-wal-mib=9"]).unwrap();
        assert_eq!(
            of(&given.node.over(file)),
            [Some(7), Some(7), Some(7), Some(9)]
        );
    }

    #[test]
    fn the_uploaders_state_file_comes_from_its_variable_and_from_the_file() {
        let flags = <Flags as clap::CommandFactory>::command();
        let of = (flags.get_arguments()).find(|a| a.get_id() == "backup_upload_state");
        let env = of.and_then(clap::Arg::get_env).unwrap();
        assert_eq!(env, "MEROD_BACKUP_UPLOAD_STATE");
        let file: NodeArgs = toml::from_str("backup-upload-state = \"/up.json\"").unwrap();
        let merged = NodeArgs::default().over(file).backup_upload_state;
        assert_eq!(merged, Some(PathBuf::from("/up.json")));
    }

    #[test]
    fn rp_id_matches_on_a_dot_boundary_ignoring_case_and_port() {
        assert!(covers("calimero.network", "calimero.network"));
        assert!(covers("calimero.network", "console.calimero.network"));
        assert!(covers("calimero.network", "chat.apps.calimero.network"));
        assert!(!covers("calimero.network", "evil-calimero.network"));
        assert!(!covers("calimero.network", "calimero.network.evil.com"));
        assert!(!covers("apps.calimero.network", "calimero.network"));
        assert_eq!(
            origin_host("HTTPS://Console.Calimero.Network:8443/x").as_deref(),
            Some("console.calimero.network")
        );
        assert_eq!(origin_host("http://[::1]:3000").as_deref(), Some("[::1]"));
        assert_eq!(origin_host("http://"), None);
    }

    #[test]
    fn a_cluster_whose_rp_id_covers_its_hosts_starts() {
        check_rp_id(
            "calimero.network",
            &strings(&[
                "https://console.calimero.network",
                "https://Calimero.Network:443",
            ]),
            Some("apps.calimero.network"),
        )
        .unwrap();
        check_rp_id("Calimero.Network.", &[], Some("calimero.network")).unwrap();
    }

    #[test]
    fn the_dev_defaults_start() {
        // `merod run` with no flags, and `merod local`.
        check_rp_id("localhost", &strings(&["http://localhost:3000"]), None).unwrap();
        check_rp_id(
            "localhost",
            &strings(&[
                "http://localhost:3000",
                "http://localhost:5173",
                "http://127.0.0.1:5173",
                "http://[::1]:3000",
            ]),
            Some("localhost"),
        )
        .unwrap();
    }

    #[test]
    fn an_apps_domain_outside_the_rp_id_is_refused() {
        let e = check_rp_id("calimero.network", &[], Some("apps.example.com")).unwrap_err();
        assert!(
            e.contains("--apps-domain") && e.contains("apps.example.com"),
            "{e}"
        );
        let e = check_rp_id("localhost", &[], Some("apps.calimero.network")).unwrap_err();
        assert!(e.contains("--apps-domain"), "{e}");
    }

    #[test]
    fn an_origin_outside_the_rp_id_is_refused() {
        let e = check_rp_id(
            "calimero.network",
            &strings(&[
                "https://console.calimero.network",
                "https://evil-calimero.network",
            ]),
            None,
        )
        .unwrap_err();
        assert!(
            e.contains("--origins") && e.contains("evil-calimero.network"),
            "{e}"
        );
        let e = check_rp_id(
            "localhost",
            &strings(&["https://console.calimero.network"]),
            None,
        )
        .unwrap_err();
        assert!(e.contains("console.calimero.network"), "{e}");
    }

    #[test]
    fn a_given_flag_overrides_the_file_and_the_rest_is_kept() {
        let file = NodeArgs {
            node_id: Some(1),
            public_url: Some("http://a:2528".into()),
            peers: vec!["1=http://a:2528".into()],
            dev: Some(true),
            ..NodeArgs::default()
        };
        let given = NodeArgs {
            public_url: Some("http://b:2528".into()),
            dev: Some(false),
            ..NodeArgs::default()
        };
        let merged = given.over(file);
        assert_eq!(merged.node_id, Some(1));
        assert_eq!(merged.public_url.as_deref(), Some("http://b:2528"));
        assert_eq!(merged.peers, vec!["1=http://a:2528".to_owned()]);
        assert_eq!(
            merged.dev,
            Some(false),
            "`--dev false` turns the file's off"
        );
    }

    #[test]
    fn a_job_node_refuses_the_flags_of_a_node_that_holds_a_cluster() {
        let job = NodeArgs {
            job_node: Some(true),
            node_id: Some(9),
            cluster_identity: Some("ab".repeat(32)),
            ..NodeArgs::default()
        };
        assert_eq!(job.job_node_conflicts(), None);
        // A flag given its default or false value asks for nothing.
        let off = NodeArgs {
            bootstrap: Some(false),
            replicas: None,
            allow_unsigned_bundles: Some(false),
            ..job.clone()
        };
        assert_eq!(off.job_node_conflicts(), None);
        let url = NodeArgs {
            public_url: Some("http://a".into()),
            ..job.clone()
        };
        assert_eq!(url.job_node_conflicts(), Some("--public-url"));
        for (flag, args) in [
            (
                "--bootstrap",
                NodeArgs {
                    bootstrap: Some(true),
                    ..job.clone()
                },
            ),
            (
                "--peers",
                NodeArgs {
                    peers: vec!["1=http://a:2528".into()],
                    ..job.clone()
                },
            ),
            (
                "--peer-profiles",
                NodeArgs {
                    peer_profiles: vec!["p".into()],
                    ..job.clone()
                },
            ),
            (
                "--peer-min-release",
                NodeArgs {
                    peer_min_release: Some("2.4.0".into()),
                    ..job.clone()
                },
            ),
            (
                "--storage-key",
                NodeArgs {
                    storage_key: Some("aa".into()),
                    ..job.clone()
                },
            ),
            (
                "--kms-url",
                NodeArgs {
                    kms_url: Some("http://kms".into()),
                    ..job.clone()
                },
            ),
            (
                "--replicas",
                NodeArgs {
                    replicas: Some(3),
                    ..job.clone()
                },
            ),
            (
                "--origins",
                NodeArgs {
                    origins: vec!["http://o".into()],
                    ..job.clone()
                },
            ),
            (
                "--attestation-verifier-url",
                NodeArgs {
                    attestation_verifier_url: Some("https://verify.example".into()),
                    ..job.clone()
                },
            ),
        ] {
            assert_eq!(args.job_node_conflicts(), Some(flag));
        }
    }

    #[test]
    fn the_cluster_identity_is_exactly_32_bytes_of_hex() {
        assert_eq!(
            NodeArgs::parse_cluster_identity(&"ab".repeat(32)).unwrap(),
            [0xab; 32]
        );
        for bad in [
            "",
            "ab",
            &"ab".repeat(31),
            &"ab".repeat(33),
            &"zz".repeat(32),
            " ab",
        ] {
            assert!(NodeArgs::parse_cluster_identity(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn an_empty_ops_token_or_its_hash_is_refused() {
        let token = |t: &str| NodeArgs {
            ops_token: Some(t.to_owned()),
            ..NodeArgs::default()
        };
        let hash = |h: &str| NodeArgs {
            ops_token_sha256: Some(h.to_owned()),
            ..NodeArgs::default()
        };
        assert!(NodeArgs::default().check_ops_token().is_ok());
        assert!(token("s3cret").check_ops_token().is_ok());
        assert!(hash(&"ab".repeat(32)).check_ops_token().is_ok());
        let empty_hash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        for bad in [
            token(""),
            token("  "),
            hash(""),
            hash("ab"),
            hash(empty_hash),
            hash(&empty_hash.to_ascii_uppercase()),
        ] {
            assert!(bad.check_ops_token().is_err(), "{bad:?}");
        }
    }

    /// A config written over one with a wider mode is narrowed: it may hold
    /// the ops token.
    #[cfg(unix)]
    #[test]
    fn an_existing_config_is_rewritten_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        std::fs::write(&file, "").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();

        let args = NodeArgs {
            ops_token: Some("s3cret".into()),
            ..NodeArgs::default()
        };
        write(&file, &args).unwrap();

        assert_eq!(read(&file).unwrap().ops_token.as_deref(), Some("s3cret"));
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_file_round_trips_with_its_outbound_table() {
        let text = r#"
node-id = 2
public-url = "http://n2:2528"
app-upgrades = "operator"
attestation-verifier-url = "https://verify.calimero.network"

[outbound]
"#;
        let parsed: NodeArgs = toml::from_str(text).unwrap();
        assert_eq!(parsed.node_id, Some(2));
        assert_eq!(parsed.app_upgrades, Some(Authority::Operator));
        assert_eq!(
            parsed.attestation_verifier_url.as_deref(),
            Some("https://verify.calimero.network")
        );
        assert!(parsed.outbound.is_some());
        let again: NodeArgs = toml::from_str(&toml::to_string_pretty(&parsed).unwrap()).unwrap();
        assert_eq!(again.app_upgrades, Some(Authority::Operator));
        assert_eq!(
            again.attestation_verifier_url,
            parsed.attestation_verifier_url
        );
        let flag = NodeArgs {
            attestation_verifier_url: Some("https://other.example".into()),
            ..NodeArgs::default()
        };
        assert_eq!(
            flag.over(again).attestation_verifier_url.as_deref(),
            Some("https://other.example"),
            "a given flag overrides the file"
        );
        assert!(
            toml::from_str::<NodeArgs>("nodeid = 1").is_err(),
            "a typo is refused"
        );
    }

    /// The file holds no KMS trust settings: v1's `[tee.kms.attestation]`
    /// allowlists are refused like any unknown key, never read, so the only
    /// thing that pins a KMS is the signed release policy.
    #[test]
    fn a_config_with_kms_allowlists_is_refused_not_read() {
        let text = r#"
node-id = 1
kms-url = "http://kms.internal:8080/"

[tee.kms.attestation]
enabled = true
allowed_mrtd = ["aa"]
"#;
        let err = toml::from_str::<NodeArgs>(text)
            .expect_err("a [tee] table is not part of the file")
            .to_string();
        assert!(err.contains("tee"), "{err}");
    }
}
