//! The node: hosts the system group and its app groups, routes calls to each
//! group's leader, and talks to peers over attested sealed channels.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use calimero_log::{
    lease_clock, BoxFuture, Engine, Group, GroupId, LeaseTime, Machine, NodeId, Proposal,
    ReadLease, RpcRequest, RpcResponse, SnapshotLease, Transport, WriteError,
};
use calimero_outbound::NoEgress;
use futures_util::stream::{FuturesUnordered, StreamExt as _};
use futures_util::FutureExt as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{debug, error, info, warn};
use url::Url;

use crate::app::{AppMachine, Applied, Status};
use crate::attest::{HttpAttestor, Mode, Policy};
use crate::backup::{reason, CheckedGroup, Covered, SegmentHash};
use crate::cluster_key::{is_being_founded, ClusterKey, Founding, FOUNDING_ROW};
use crate::error::ApiError;
use crate::membership::{caught_up, grow_voters, SYSTEM_VOTERS};
use crate::system::cluster_version::Feature;
use crate::system::{output, Rejection, SystemCmd, SystemMachine, SystemState};
use crate::types::{
    now_secs, AppRecord, Caller, Executor as Kind, LinkGrant, NodeRecord, NodeRole,
};
use crate::usage::{Meter, Usage};

mod auto_updates;
mod backup_files;
pub(crate) mod blob_guards;
pub(crate) mod builds;
mod cluster_version;
mod component;
pub mod difference;
pub mod digests;
pub(crate) mod disk;
mod engines;
mod job;
mod leads;
mod left_groups;
pub(crate) mod org_moves;
pub(crate) mod org_read;
pub(crate) mod peers;
pub(crate) mod present_secrets;
pub(crate) use present_secrets::KEPT_SECRETS_FOR;
pub mod pieces;
pub mod proof;
pub(crate) mod read_index;
pub(crate) mod recovery_disk;
pub(crate) mod restore;
mod restore_points;
pub use auto_updates::{AUTO_UPDATE_EVERY, AUTO_UPDATE_RETRY_MAX_SECS, MAX_AUTO_UPDATES_PER_PASS};
pub use backup_files::SEGMENT_COPY_PER_PASS;
pub use builds::BUILT_DIR;
pub(crate) use restore_points::{FilesState, NAMED_POINT_FOR, NEVER_STARTED};
pub use restore_points::{
    AUTO_RESTORE_POINT_WAIT, KEPT_STATES_DIR, KEPT_STATE_FOR, MAX_RESTORE_POINTS_PER_APP,
    RESTORE_POINTS_DIR, RESTORE_POINT_SWEEP_EVERY, RESTORE_POINT_WAIT,
};
mod runtime;
mod segments;

pub use read_index::{LeaderIndexCounts, MAX_READ_INDEXES, NO_BATCH_FOR};
pub(crate) use segments::NewlyListed;
pub use segments::{SegmentPin, SEGMENT_GRACE, SWEEP_EVERY};

/// How often a node deletes the compiled components no app uses any more
/// ([`Node::sweep_component_cache`]). The first sweep waits this long after start, so the
/// system group has caught up and names every app's bundle.
pub const COMPONENT_CACHE_SWEEP_EVERY: std::time::Duration =
    std::time::Duration::from_secs(60 * 60);

/// Where earlier releases kept full-text search indexes, derived data a node now deletes.
const OLD_SEARCH_DIR: &str = "search";

#[cfg(feature = "testing")]
pub use component::{AttemptLimits, ComputeLimits};
pub(crate) use job::JobAttestError;
pub use job::{JobPeer, JOB_CONTROL_TIMEOUT, MAX_INFLIGHT_JOB_OPS};
pub use peers::{
    takes_unbound_receipt_key, Issuer, PeerIdentity, Unidentified, APPLIED_GROUP_HEADER,
    APPLIED_INDEX_HEADER, CALLER_ATTEST_WAIT, ISSUER_ATTEST_WAIT, ISSUER_RETRY_SECS,
    ISSUER_WARM_EVERY, MAX_CONCURRENT_ISSUER_ATTESTS, PEER_NODE_HEADER, WRITE_WITHIN_HEADER,
};

pub use component::BodyHold;
use component::NoOutbound;
pub use component::{
    app_refusal, args_bytes, args_too_large, due_slot, timeout_error, Clock, BAD_BUNDLE, JOB_POLL,
    MAX_ARGS_BYTES, NOT_REACHED, TIMER_POLL, USAGE_REFRESH,
};
pub(crate) use component::{may_replay, valid_uploader, Opened, UploadOp};
/// The run view's types, which the API's OpenAPI registry names (`api::openapi`).
#[cfg(test)]
pub(crate) use component::{RunFileView, RunList, RunView};
pub(crate) use component::{JOB_RECEIPT_VIEW, RUN_VIEW};

/// `GET /apps/{app}/jobs/{job}/receipt`: a job's receipt (`calimero_client::receipt::JobReceipt`)
/// with the signature of the answering node's receipt key over it.
#[derive(Debug, Serialize, Deserialize)]
pub struct SignedJobReceipt {
    receipt: serde_json::Value,
    node: u64,
    signature: String,
}

/// What signs an app's job receipts as this node.
pub struct JobReceiptSigner {
    cluster: String,
    node: u64,
    key: ed25519_dalek::SigningKey,
    app: String,
}

impl JobReceiptSigner {
    /// Builds the receipt of `source` at `version` and signs it.
    ///
    /// # Errors
    /// The receipt does not serialize.
    pub fn sign(
        &self,
        version: u32,
        source: &crate::component::job_receipts::JobReceiptSource,
    ) -> Result<SignedJobReceipt, ApiError> {
        use ed25519_dalek::Signer;
        let receipt =
            crate::api::job_receipt::build_job_receipt(version, &self.cluster, &self.app, source);
        let receipt =
            serde_json::to_value(&receipt).map_err(|e| ApiError::internal(&e.to_string()))?;
        let message = calimero_client::receipt::job_receipt_message(&receipt);
        let signature = hex::encode(self.key.sign(&message).to_bytes());
        Ok(SignedJobReceipt {
            receipt,
            node: self.node,
            signature,
        })
    }
}

// The refusals the OpenAPI registry's tests build, to hold `details` to its schema.
#[cfg(test)]
pub(crate) use component::{bytes_unavailable, files_unavailable, upload_refusal};

pub use crate::system::codes::{
    CANNOT_GRANT_UNHELD, DEPLOY_NOT_GRANTED, QUOTA_EXCEEDED, REJECTED, RELEASE_DEADLINE,
    UNKNOWN_CAPABILITIES,
};
pub use crate::system::shard::SYSTEM_GROUP;

/// [`crate::app::StorageStats`] as a peer sends it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatsWire {
    keys: u64,
    bytes: u64,
    blob_bytes: u64,
    #[serde(default)]
    files: Vec<(String, u64, String)>,
    #[serde(default)]
    content_types: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    hidden_files: u64,
}

impl From<StatsWire> for crate::app::StorageStats {
    fn from(w: StatsWire) -> Self {
        Self {
            keys: w.keys,
            bytes: w.bytes,
            blob_bytes: w.blob_bytes,
            hidden_files: w.hidden_files,
            files: w
                .files
                .into_iter()
                .filter_map(|(id, size, sha256)| {
                    let id = hex::decode(id).ok()?.try_into().ok()?;
                    Some((id, size, hex::decode(sha256).ok()?.try_into().ok()?))
                })
                .collect(),
            content_types: w.content_types,
        }
    }
}

/// The timeout of the HTTP client a node shares for its peers, job nodes and attestation
/// fetches. Transfers that may take longer (job transfers) bound themselves.
pub const SHARED_HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a replica move sends the app's bytes again to a node that does not take them, and
/// how long it pauses between tries.
pub(crate) const HAND_OVER_AGAIN_WITHIN: Duration = Duration::from_secs(10);

pub(crate) const HAND_OVER_AGAIN_PAUSE: Duration = Duration::from_millis(500);

/// What a node holds of the system family ([`Node::family_held`], a test hook): the tenant
/// and session groups it hosts and the entries it has applied on each kind of group.
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug, Default)]
pub struct FamilyHeld {
    /// Tenant groups (one per organization) this node hosts.
    pub tenant_groups: usize,
    /// Session groups (`shard::SESSION_SHARDS` at most) this node hosts.
    pub session_groups: usize,
    /// Entries applied on root (the system group).
    pub root_applied: u64,
    /// Entries applied across the tenant groups it hosts.
    pub tenant_applied: u64,
    /// Entries applied across the session groups it hosts.
    pub session_applied: u64,
}

/// Node configuration.
#[derive(Clone, Debug)]
pub struct Config {
    pub node_id: NodeId,
    /// This node's base URL as peers and clients reach it, e.g. `http://127.0.0.1:2501/`.
    pub public_url: String,
    pub listen: std::net::SocketAddr,
    pub data_dir: PathBuf,
    /// Every node of the cluster, this one included: id -> base URL.
    pub peers: BTreeMap<NodeId, String>,
    /// Form the system group with `peers` as voters (first start only).
    pub bootstrap: bool,
    pub cluster: String,
    /// Storage key K_r from this release's KMS (or a dev key). It only wraps
    /// the cluster key K_c on disk (`cluster_key`), which seals the data.
    pub storage_key: [u8; 32],
    pub attestation: Mode,
    /// Accept mock quotes from peers (development only).
    pub allow_mock_peers: bool,
    /// Extra CA roots for HTTPS to peers, job nodes and attestation fetches,
    /// on top of the web roots (`--tls-extra-roots`, [`crate::peer_tls`]).
    /// Empty: the web roots alone.
    pub tls_extra_roots: Vec<reqwest::Certificate>,
    /// Refuse requests that are not sealed (except attestation and health).
    pub sealed_required: bool,
    pub rp_id: String,
    pub origins: Vec<String>,
    pub release: String,
    /// Bearer token for the Ops API (mdma's operator credential).
    pub ops_token: Option<String>,
    /// Hex SHA-256 of the ops token, when only that is given
    /// (`--ops-token-sha256`); ignored when `ops_token` is set.
    pub ops_token_sha256: Option<String>,
    /// A plain-HTTP listener serving only `GET /metrics` (what `/ops/metrics`
    /// answers), for a scraper that cannot open the sealed channel. Off by default.
    pub metrics_listen: Option<std::net::SocketAddr>,
    /// Replicas per app.
    pub replicas: usize,
    /// Where encrypted snapshots go (object storage stand-in), if anywhere.
    pub backup_dir: Option<PathBuf>,
    /// The state file of the program that uploads `backup_dir`, if one is set up
    /// (`backup::uploads`).
    pub backup_upload_state: Option<PathBuf>,
    /// The address that program gets its upload links from, as the state file names it.
    pub backup_upload_url: Option<String>,
    /// The recovery disk (`--recovery-dir`), if any: backups sealed to the
    /// key of whoever upgrades each app, which outlive every mero-kms
    /// ([`crate::recovery_disk`]).
    pub recovery_dir: Option<PathBuf>,
    /// Found the cluster again from the backups in this directory
    /// (`--restore-from`, with `--bootstrap` on an empty data directory): K_c
    /// from its kept copies, the system state from its newest system backup
    /// (`node::restore`).
    pub restore_from: Option<PathBuf>,
    /// Found a cluster again from a recovery disk (`--recover-from`, with
    /// `--bootstrap`): the founder forms the system group alone and waits,
    /// writing no genesis, until the operator sends the key of the newest
    /// `system` recovery file (`POST /ops/recover`); each app then comes back
    /// with `POST /ops/apps/{app}/restore { recovery }`. For a cluster whose
    /// operator upgrades apps, after every mero-kms it used is gone.
    pub recover_from: Option<PathBuf>,
    pub raft: calimero_log::Config,
    /// How long a lookup of a system object (`Node::sys_until`) waits for a
    /// write committed elsewhere to reach this replica before answering.
    pub read_wait: Duration,
    /// How long a node keeps a tenant group it is no longer meant to hold before dropping it
    /// (`Node::drop_unmeant_tenants`); [`TENANT_DROP_GRACE`] in production, shorter in tests.
    pub tenant_drop_grace: Duration,
    /// How long an access check may reuse a recent system read-index round
    /// instead of running its own (`Node::sys_round`). Zero (the default)
    /// keeps a round per newly-arrived request, so a removal, revocation or
    /// demotion is enforced the moment its write commits. A non-zero lease
    /// trades that for latency: within it a check serves access from the last
    /// confirmed index, so a system write committed during the lease is only
    /// enforced once the lease lapses (a fresh round is run) or the write has
    /// replicated and applied to this node — whichever is sooner. The lease is
    /// therefore the **maximum a revocation may lag on a node that has not yet
    /// applied it**; set it only to a bound the governance model accepts. It
    /// never weakens the leader or an up-to-date replica, which apply the write
    /// at once, and never skips judging the credential. The same bound applies
    /// fail-closed to a just-written credential: within the lease a session or
    /// grant committed on another node may be judged against the pre-write view
    /// and refused until it replicates here or the lease lapses, so a lease
    /// longer than a client's own retry spacing can transiently reject a
    /// credential it just rotated.
    /// <https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh>
    /// At most the shortest election timeout ([`max_sys_read_lease`]): a node does not start
    /// with a longer one.
    pub sys_read_lease: Duration,
    /// Whether an app's leader serves strong reads from a read lease, without a majority round
    /// per read (`calimero_log::Group::set_read_lease`): `Some(on)` as set, `None` (auto)
    /// only while the clock source of every node that can vote in an app group is `tsc`. On auto
    /// alone, a tenant or session group whose voters all run on `tsc` takes it too.
    /// <https://calimero-network.github.io/core/protocol/reads/#strong-views-use-a-lease>
    pub app_read_lease: Option<bool>,
    /// How long a refresh token serves the refreshes that present it before
    /// one of them exchanges it in the system log
    /// (`api::REFRESH_ROTATE_AFTER` in production). Zero: every refresh
    /// exchanges it, a system write each.
    pub refresh_rotate_after: Duration,
    /// Accounts this node creates per minute, a minute's worth at once
    /// (`api::SIGN_UPS_PER_MINUTE` by default; merod's `--sign-ups-per-minute`).
    pub sign_ups_per_minute: u32,
    /// Anonymous sealed handshakes this node answers per second (`None`:
    /// `calimero_sealed::server::HANDSHAKES_PER_SECOND`; merod's
    /// `--sealed-handshakes-per-second`).
    pub sealed_handshakes_per_second: Option<u32>,
    /// Client requests this node serves at once; past it a request is answered
    /// `503` at once rather than queued (0: no bound; merod's
    /// `--max-inflight-requests`, default `api::MAX_INFLIGHT_REQUESTS`).
    pub max_inflight_requests: usize,
    /// The mero-tee release and image profile this node runs (TDX only); its
    /// attestation names them so clients can fetch the signed measurements.
    /// On TDX, `run` refuses to start unless the TD's own registers match
    /// this profile in that release (`attest::check_own_profile`), so the
    /// peer policy reads a measured profile.
    pub tee_release: Option<String>,
    pub tee_profile: Option<String>,
    /// Which TD images a peer's real quote may come from.
    pub peer_measurements: calimero_client::Measurements,
    /// The package registry every node fetches releases from (`--registry-url`).
    pub registry: Option<String>,
    /// Take raw WASM uploads (`POST /bundles`), which carry no publisher
    /// signature. Development only; production installs signed packages.
    pub allow_unsigned_bundles: bool,
    /// Take uploaded `.mpk` releases (`POST /packages`, `/ops/packages`).
    /// Development only: in production every release comes from the registry
    /// (`/packages/install`), so any node that lacks one fetches it there again
    /// and no release lives only on the nodes it was uploaded to.
    pub allow_package_uploads: bool,
    /// Print each app run's log lines (`log`, stdout, stderr) to this node's own log
    /// (`--dev`). An app's lines may hold user data, which neither Calimero nor the
    /// operator may see, so a production node never collects them at all: off, the host
    /// drops every line as the app writes it.
    pub app_logs: bool,
    /// The domain app frontends are served under (`--apps-domain`): a
    /// package's at `{label}.{apps_domain}` (`app_host`). `None`: not served.
    pub apps_domain: Option<String>,
    /// Where a registered origin's TXT proof is looked up (`None`: none is asked for, as on a
    /// development node).
    pub origin_dns: Option<crate::origin_proof::OriginDns>,
    /// The independent attestation verifier's base URL
    /// (`--attestation-verifier-url`, checked by `consent_page::verifier_base`):
    /// the consent page links there to check this node's TDX attestation and
    /// release on the verifier's own origin. `None`: no link.
    pub attestation_verifier_url: Option<String>,
    /// Who decides releases, app upgrades and outbound hosts
    /// (`--release-approvals`, `--app-upgrades`, `--outbound-approvals`).
    /// Written to the system state at genesis, as the founder has it; after that
    /// the state's value holds, whatever a restarted node is given.
    pub governance: crate::system::Governance,
    /// The operator's outbound HTTPS policy (`[outbound]` in `--settings`);
    /// `None`: `http_request` traps in every run.
    pub outbound: Option<Arc<calimero_outbound::OutboundService>>,
    /// Where app time starts relative to this host's clock, in ms, for
    /// component apps. `0` in production; tests move a node's app clock with it.
    pub clock_offset_ms: i64,
    /// The limits of every component call and view; `None` is `Budget::call()`.
    /// Tests only.
    pub budget: Option<calimero_app_host::Budget>,
    /// The operator's Ed25519 verify key, hex (`--operator-key`): recorded at
    /// genesis, and what every operator decision must be signed with.
    pub operator_key: Option<String>,
    /// What this node verified of the KMS replicas its keys came from (the
    /// storage key, and the data disk's when the boot script recorded it).
    /// Reported, bound into the quote, by `GET /attestation?purpose=kms`.
    pub kms_keys: calimero_client::attest::KmsKeys,
    /// The rollback counter this node checks its store against and raises
    /// (`rollback`): mero-kms's, from the key release. `None`: no counter
    /// (`--dev`, a key given by flag or file), and the store is not judged.
    pub rollback: Option<Arc<dyn crate::rollback::Counter>>,
    /// Start on a store the counter says was rolled back (`--accept-rollback`):
    /// mero-kms lowers this node's entry and raises the cluster epoch.
    pub accept_rollback: bool,
}

impl Config {
    /// How long an app's gate waits for its rounds, 5 s with a [`Config::read_wait`] of 2 s: past
    /// an election and what follows it, so a call sent as a leader is lost is served by the next.
    #[must_use]
    pub fn gate_wait(&self) -> Duration {
        self.read_wait * 5 / 2
    }

    /// How this node judges a peer's quote: its transport key on every peer
    /// channel, and a new node's request for the cluster key.
    #[must_use]
    pub fn peer_policy(&self) -> Policy {
        peer_policy(
            self.allow_mock_peers,
            &self.peer_measurements,
            self.tee_profile.as_deref(),
        )
    }

    /// The release this node's attestations name.
    #[must_use]
    pub fn attested_release(&self) -> crate::attest::Release {
        attested_release(
            &self.release,
            self.tee_release.as_deref(),
            self.tee_profile.as_deref(),
            self.attestation,
        )
    }
}

/// How a node judges a peer's quote. It trusts debug peers only when it runs a
/// debug image itself: `tee_profile` is the profile its own registers match
/// (checked at start on TDX, `attest::check_own_profile`). It takes only a
/// quote over its own nonce, never an interval proof
/// ([Interval quotes](https://calimero-network.github.io/core/protocol/tee-attestation/#interval-quotes)).
pub(crate) fn peer_policy(
    allow_mock: bool,
    measurements: &calimero_client::Measurements,
    tee_profile: Option<&str>,
) -> Policy {
    Policy {
        allow_mock,
        app_hash: None,
        measurements: measurements.clone(),
        allowed_tcb_statuses: Vec::new(),
        allow_debug_profiles: tee_profile.is_some_and(calimero_client::attest::is_debug_profile),
        // A peer's channel always rests on a quote made for its own nonce.
        require_fresh_quote: true,
    }
}

/// The release a node's attestation names: its mero-tee release (else the
/// build's) and the image profile (`mock` for mock quotes).
pub(crate) fn attested_release(
    release: &str,
    tee_release: Option<&str>,
    tee_profile: Option<&str>,
    mode: Mode,
) -> crate::attest::Release {
    crate::attest::Release {
        version: tee_release.unwrap_or(release).to_owned(),
        profile: match (tee_profile, mode) {
            (_, Mode::Mock) => "mock".into(),
            (Some(p), _) => p.to_owned(),
            (None, _) => "tdx".into(),
        },
    }
}

/// Request to run a method.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallRequest {
    pub app_id: String,
    pub method: String,
    #[serde(default)]
    pub args: Value,
    pub caller: Caller,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub consent: Option<Value>,
    /// One of the node's own commands ([`HOST_METHODS`]), which the node
    /// issues itself once the API has judged who may. Never set from a
    /// client's request; peers pass it along on `internal/call`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host: bool,
    /// A component app's delivered xcall: which message of which source. Set only
    /// by the source's leader; peers pass it along on `internal/call`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xcall: Option<crate::component::xcall::XcallFrom>,
    /// A component app's call made by one of its actions: the action's key. Set only
    /// by the node's action runner; reaches `allow(action)` methods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// A component app's synchronous xcall: the calling app, which waits for the answer.
    /// Set only by the node running the caller (`NodeXcall`); peers pass it along on
    /// `internal/call`. The target runs it as a delivery, so it makes none of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_from: Option<String>,
    /// A delivery or a synchronous xcall made as the person the source app's run served
    /// (`caller` is that person): the source app it came through, which the target reads
    /// as `env::via()`. Set only by the node that ran the source (`NodeXcall`, the outbox's
    /// delivery), and only when the person granted the source that method on the target
    /// (`Node::as_person`); peers pass it along on `internal/call`. Never from a client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// The system index the request's read-index round named on the node that
    /// judged it (`Principal::sys_index`): every system write committed before
    /// the request arrived is at or below it. The replica that runs the call
    /// waits to apply it ([`Node::sys_fresh_from`]) instead of running a round
    /// of its own. Set only by the API and the node's own runners; peers pass
    /// it along on `internal/call`. `None`: the leader runs a round itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sys_index: Option<u64>,
    /// How far the node that admitted the call had applied the app's organization: the leader
    /// waits to be as far before it judges. `None`: the leader runs a round itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_index: Option<OrgIndex>,
    /// An `onXcallFailed` run: the dead-lettered message's budget
    /// ([`Outgoing::budget`](crate::component::xcall::Outgoing::budget)), which the run
    /// spends as its delivery would have, so the xcalls it sends carry on that chain
    /// ([Chain budget](https://calimero-network.github.io/core/protocol/xcall/#chain-budget)).
    /// Set only by the source's leader (`Node::on_xcall_failed`); peers pass it along on
    /// `internal/call`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_budget: Option<u32>,
    /// The origin registration the caller's session was opened under (`Principal::site`):
    /// the leader judges the instance's site grant on it again. Set only by the API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<crate::origins::SiteSession>,
    /// The call's byte body, on a majority of the app's voters but unlogged: the run reads it as
    /// `bytes.body`. Set only by the API after it stored the body; replicas pass it along.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<crate::component::CallBody>,
    /// The byte refs a delivered xcall carries, already on a majority of the target's voters.
    /// Set only by the source's leader; peers pass it along on `internal/call`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<crate::component::CallBody>,
    /// The voter sets of the target whose majorities took `refs`: its leader sends them again when
    /// its own differ. Set only by the source's leader; peers pass it along on `internal/call`.
    #[serde(
        default,
        deserialize_with = "component::readable_voters",
        skip_serializing_if = "Option::is_none"
    )]
    pub refs_on: Option<component::VoterSets>,
    /// The compute budget the caller stated for what this call starts: a run group takes at most
    /// this. Set only by the API from the client's request, never for an xcall; peers pass it
    /// along on `internal/call`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_usage: Option<crate::component::budget::Units>,
    /// A job's delivered file: which job and delivery. Set only by the app's own leader
    /// (`Node::deliver_job_files`), its one ref in `refs`; peers pass it along on `internal/call`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<crate::component::job_deliveries::DeliveryFrom>,
}

/// How far a copy of an organization's tenant group is applied. It names the group, so an
/// index of one organization is never waited for on another's log (an app moved meanwhile).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgIndex {
    pub group: GroupId,
    pub index: u64,
}

/// The node's own commands, run by [`Node::call`] only for a [`CallRequest::host`]
/// request: they change what the app is (its bundle, its egress switch), so
/// authority over them is the API's (`run_upgrade`, the egress routes), never
/// the app's or a caller's.
pub const HOST_METHODS: &[&str] = &[
    "__upgrade",
    "__bytes_egress",
    "__egressed",
    "__exported",
    "__job_cancel",
    "__jobs_transferred",
    "__secret_set",
    "__secret_clear",
];

/// The reserved view of an instance's own secrets, answered by its leader: what each holds
/// (fingerprint, who set it and when), never a value.
pub const SECRETS_VIEW: &str = "__secrets";

/// Whether a method name is reserved: the node's commands and the runtime's
/// own exports (`__calimero_*`) are not methods a client, an xcall or a
/// follow-up may name.
#[must_use]
pub fn reserved_method(method: &str) -> bool {
    method.starts_with("__")
}

/// Whether `req` names a view the node answers from its own data, with no ABI gate; a public
/// view never does, whatever its release declares.
fn answered_by_node(req: &ViewRequest) -> bool {
    !req.public_view
        && matches!(
            req.method.as_str(),
            component::RUN_VIEW | component::JOB_RECEIPT_VIEW | SECRETS_VIEW
        )
}

impl CallRequest {
    /// A request a client made.
    #[must_use]
    pub fn new(app_id: String, method: String, args: Value, caller: Caller) -> Self {
        Self {
            app_id,
            method,
            args,
            caller,
            idempotency_key: None,
            consent: None,
            host: false,
            xcall: None,
            action: None,
            sync_from: None,
            via: None,
            sys_index: None,
            org_index: None,
            chain_budget: None,
            max_usage: None,
            site: None,
            body: None,
            refs: Vec::new(),
            refs_on: None,
            delivery: None,
        }
    }

    /// One of the node's own commands, after the API judged `caller` may.
    #[must_use]
    pub fn host(app_id: String, method: &str, args: Value, caller: Caller) -> Self {
        debug_assert!(HOST_METHODS.contains(&method));
        Self {
            host: true,
            ..Self::new(app_id, method.to_owned(), args, caller)
        }
    }
}

/// Deletes the full-text search indexes an earlier release left under `data_dir`.
fn remove_old_search_indexes(data_dir: &std::path::Path) {
    match std::fs::remove_dir_all(data_dir.join(OLD_SEARCH_DIR)) {
        Ok(()) => info!("removed the full-text search indexes of an earlier release"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!(error_kind = ?e.kind(), "old full-text search indexes not removed"),
    }
}

/// Request to run a read-only method.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewRequest {
    pub app_id: String,
    pub method: String,
    #[serde(default)]
    pub args: Value,
    pub caller: Caller,
    #[serde(default)]
    pub strong: bool,
    #[serde(default)]
    pub min_index: u64,
    /// A synchronous `xcall_view` made as the person, as [`CallRequest::via`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// A component app's view made by one of its actions, as [`CallRequest::action`]: set only
    /// by the node's action runner; peers pass it along on `internal/view`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Served at `GET /apps/{app}/public/{method}`: the anonymous caller reaches a `publicView`
    /// only through here, and the API judged the egress first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public_view: bool,
    /// As [`CallRequest::sys_index`]: set when a node sends the view to another replica.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sys_index: Option<u64>,
    /// As [`CallRequest::org_index`]: set when a node sends the view to another replica.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_index: Option<OrgIndex>,
    /// Made by an action, which may outlive this node's keeping up: the replica that runs it
    /// catches up on a round of its own, and is sent no index of this node's.
    #[serde(skip)]
    pub own_round: bool,
}

impl ViewRequest {
    /// A strong view by `caller`, none of the optional parts set.
    #[must_use]
    pub fn new(app_id: String, method: String, args: Value, caller: Caller) -> Self {
        Self {
            app_id,
            method,
            args,
            caller,
            strong: true,
            min_index: 0,
            via: None,
            action: None,
            public_view: false,
            sys_index: None,
            org_index: None,
            own_round: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewAnswer {
    pub index: u64,
    pub status: Status,
    pub result: Value,
    pub error: Value,
    /// A component's view hit its deadline: answered `503 TIMEOUT`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timeout: bool,
    /// The parts (a file's hex id and its byte range, if any) the view answered as a stream in
    /// place of `result`: only `Node::view_streamed` passes them on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stream: Vec<(String, Option<(u64, u64)>)>,
    /// The files (hex id and size) the view opened with `bytes.open`, each once: what the API
    /// logs as an egress when the caller is outside the organization.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened: Vec<(String, u64)>,
}

/// A replica move or a restore of one app in progress on this node ([`Node::begin_move`]).
pub struct MoveGuard {
    node: Arc<Node>,
    app: String,
}

impl MoveGuard {
    pub(crate) fn app(&self) -> &str {
        &self.app
    }
}

/// An upgrade of one app in progress on this node ([`Node::begin_upgrade`]).
pub(crate) struct UpgradeGuard {
    node: Arc<Node>,
    app: String,
}

impl Drop for UpgradeGuard {
    fn drop(&mut self) {
        let _was = (self.node.upgrading.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.app);
    }
}

/// An account's turn to make an API key here ([`Node::api_key_turn`]).
pub struct KeyTurn {
    node: Arc<Node>,
    account: String,
    turn: Arc<tokio::sync::Mutex<()>>,
    _held: tokio::sync::OwnedMutexGuard<()>,
}

impl Drop for KeyTurn {
    fn drop(&mut self) {
        let mut turns = self
            .node
            .api_key_turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The map's, this turn's and the held guard's: nobody else waits.
        if Arc::strong_count(&self.turn) == 3 {
            let _gone = turns.remove(&self.account);
        }
    }
}

impl Drop for MoveGuard {
    fn drop(&mut self) {
        let _was = self
            .node
            .moving
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.app);
    }
}

tokio::task_local! {
    /// The read-index lease the access check running on this task may reuse rounds within
    /// ([`Node::leased`]); unset everywhere else, which means a round of its own.
    static ACCESS_LEASE: Duration;

    /// How long the freshness helpers wait on this task ([`Node::gated`]); unset everywhere
    /// else, which means `Config::read_wait`.
    static CATCH_UP_WAIT: Duration;
}

/// The lease a freshness helper may reuse a round within here: the access check's
/// ([`Node::leased`]), or none.
pub(crate) fn access_lease() -> Duration {
    ACCESS_LEASE
        .try_with(|lease| *lease)
        .unwrap_or(Duration::ZERO)
}

/// The `from` of a stream of live events only (`Number.MAX_SAFE_INTEGER`), or anything past it.
const LIVE_EVENTS: u64 = (1 << 53) - 1;

/// Where an event stream starts ([`Node::event_place`]).
pub(crate) struct EventPlace {
    /// Its first entry.
    pub from: u64,
    /// The ring position it reads next.
    pub next: u64,
    /// Where the ring ends.
    pub ring: tokio::sync::watch::Receiver<u64>,
    /// `from` names an entry this log does not have: the client saw another log of the app.
    pub other_log: bool,
}

/// Shared node state.
pub struct Node {
    pub config: Config,
    pub engine: Arc<Engine>,
    pub system: Arc<Group<SystemMachine>>,
    /// Per-organization system shards: an organization's control-plane state
    /// lives in its own Raft group once tenant sharding creates one. Empty today
    /// — every shard resolves to [`Node::system`] (the root group) through
    /// [`Node::system_shard`] — so this is the backbone later slices fill, not
    /// yet a behaviour change.
    tenants: RwLock<HashMap<crate::types::OrgId, Arc<Group<SystemMachine>>>>,
    /// The session groups this node hosts (`shard::SESSION_SHARDS`), by shard:
    /// the session family, sharded by session id.
    sessions: RwLock<BTreeMap<u32, Arc<Group<SystemMachine>>>>,
    /// Each session group's read-index rounds, shared by the callers that
    /// arrive together and leased as root's are (`ReadRounds`), by shard.
    session_reads: Vec<ReadRounds>,
    /// Each organization's tenant read-index rounds, shared by the callers that arrive
    /// together and leased as root's are (`ReadRounds`), by organization.
    tenant_reads: Mutex<HashMap<crate::types::OrgId, Arc<ReadRounds>>>,
    /// This node's read-index requests to other groups' leaders, sent together per leader
    /// (`read_index`).
    leader_indexes: read_index::LeaderIndexes,
    /// The node that last answered an organization read for each tenant group
    /// (`internal/org-read`, `node/org_read.rs`).
    org_leaders: org_read::OrgLeaders,
    /// When this node first found each system-family group it hosts unformed
    /// (`Node::initialize_on_system_voters`, `founding_grace`).
    founding_seen: Mutex<HashMap<GroupId, tokio::time::Instant>>,
    /// The session groups a refresh is having opened ([`Opening`]).
    openings: Mutex<BTreeSet<u32>>,
    /// When this node first found each tenant group it hosts no longer meant for it
    /// (`Node::meant_to_hold`); dropped after [`TENANT_DROP_GRACE`].
    unmeant_since: Mutex<HashMap<crate::types::OrgId, tokio::time::Instant>>,
    /// The tenant groups this node kept as it stopped them, not running yet
    /// (`Node::start_kept_tenant`).
    kept_tenants: Mutex<BTreeMap<crate::types::OrgId, GroupId>>,
    /// Held while this node backs up (`Node::back_up`): the backup every 60 seconds and
    /// one the operator asks for would otherwise copy the same snapshot into the same
    /// temporary file of `--backup-dir`, and the second to rename it fails.
    backing_up: tokio::sync::Mutex<()>,
    /// Held while a backup the operator asked for waits or runs: a second one is refused.
    pub(crate) backup_asked: tokio::sync::Mutex<()>,
    /// The state of an app that is being built here ([`Node::build_state`]).
    builds: crate::backup::build::Builds,
    /// How the last build of an app went, where that could not be written down.
    unkept_builds: Mutex<BTreeMap<String, builds::BuildStatus>>,
    /// What this node's last backup pass found in `--backup-dir` (`GET /ops/status`).
    backups_checked: Mutex<Option<Arc<crate::backup::Checked>>>,
    pub(crate) backup_files: backup_files::BackupFiles,
    pub(crate) pieces: pieces::Pieces,
    /// Held while this node places a new tenant or session group and records it
    /// (`FoundGroup`), so the groups it founds in one reconcile each count the ones before
    /// in their load rather than all picking the same voters.
    placing: tokio::sync::Mutex<()>,
    /// Held while a restored state is put in place (`Node::restore_system`,
    /// `Node::recover_system`): one at a time.
    pub(crate) restoring_system: tokio::sync::Mutex<()>,
    /// When [`Node::found`] warns that the cluster is not founded yet.
    founding_warning: Mutex<Repeated>,
    /// Per organization, root's registries epoch (`SystemMachine::registries_epoch`)
    /// at which this node found its tenant's replica of root's registries
    /// matching root's (`Node::sync_tenant`): until an entry that may change a
    /// registry applies, they are not scanned again.
    registries_checked: Mutex<HashMap<crate::types::OrgId, u64>>,
    /// Per organization, where root's log of changed accounts stood
    /// (`SystemMachine::accounts_mark`) when this node found its tenant's copies of its
    /// members' accounts matching root's (`Node::sync_tenant`): only the accounts changed
    /// since are read again.
    accounts_checked: Mutex<HashMap<crate::types::OrgId, crate::system::account_log::AccountMark>>,
    /// The client requests this node serves at once (`Config::max_inflight_requests`;
    /// `None`: no bound), taken by `api::admit`.
    pub(crate) inflight: Option<Arc<tokio::sync::Semaphore>>,
    apps: RwLock<HashMap<GroupId, Arc<Group<AppMachine>>>>,
    /// The app and compute engines and the components prepared on them (`node/engines.rs`).
    engines: engines::Engines,
    /// The ciphertext bytes open file readers may still take, across all runs.
    open_file_bytes: Arc<tokio::sync::Semaphore>,
    /// The bytes of new files that may be on their way to replicas at once.
    push_bytes: Arc<tokio::sync::Semaphore>,
    /// The ciphertext of new files that runs hold until their entries are proposed.
    pending_file_bytes: Arc<tokio::sync::Semaphore>,
    /// Segments body sessions and pending entries hold, which no sweep or delete may take.
    pinned_segments: segments::Pinned,
    /// The segments the hosted apps' new entries listed ([`Node::fetch_listed`]).
    pub(crate) newly_listed: Arc<segments::NewlyListed>,
    /// The voters this node pushed the segments no entry lists yet to ([`Node::place_segments`]).
    placed: component::Placed,
    late_replicas: component::LateReplicas,
    /// What the segment sweep saw at its earlier runs.
    segment_sweep: Mutex<segments::Sweep>,
    /// The restore points an undo's check read here lately.
    files_checks: restore_points::FilesChecks,
    /// Held by an undo's check while it reads which files a restore point lists.
    check_turns: tokio::sync::Semaphore,
    /// What the last segment sweep held for an undo.
    state_segments: restore_points::StateSegments,
    /// Held while the secret values kept for restores (`present_secrets`) are changed.
    kept_secrets: Mutex<()>,
    /// The requests whose kept secret values the last sweep found unneeded.
    unneeded_secrets: Mutex<HashSet<String>>,
    /// The body sessions this node holds as an app leader.
    uploads: component::Uploads,
    /// Pins on blobs an entry stored but did not commit, and deletions in flight.
    pub(crate) blob_guards: Arc<blob_guards::BlobGuards>,
    /// The API layer's limiters: exports, sign-ups, public-link visitors and
    /// unknown API keys (`api/limits.rs`).
    pub(crate) api_limits: crate::api::ApiLimits,
    /// Knobs and counters for tests (feature `testing`).
    #[cfg(feature = "testing")]
    probes: component::Probes,
    /// App time of component apps ([`Clock`]).
    clock: Clock,
    /// Per component app group: the term this node last led it in, and its
    /// execution counter in that term (`id_seq`), the `seq` of its unique ids `term.seq.n`.
    id_seqs: Mutex<HashMap<GroupId, (u64, u64)>>,
    /// Component app groups whose timer ticks are being run now (one round per
    /// app at a time).
    ticking: Mutex<HashSet<GroupId>>,
    /// When this node last asked each app it leads whether a sweep is due (app clock).
    swept: Mutex<HashMap<GroupId, u64>>,
    backups_written: crate::last_written::LastWritten,
    /// What each peer's replicas last said its apps used today, for the fuel cap
    /// (`component::USAGE_REFRESH`).
    peer_usage: Mutex<component::PeerUsage>,
    /// Outbox messages this node failed to deliver as a source's leader: per
    /// (source app, seq), the attempts and the app time of the next one.
    xcall_retry: Mutex<HashMap<(String, u64), (u32, u64)>>,
    /// Per app this node delivers job files for, the backoff of the delivery heading its queue.
    delivery_retry: Mutex<HashMap<String, crate::component::job_deliveries::Backoff>>,
    /// Actions this node is running as their app's leader, and each owner's long-action time.
    actions_running: Mutex<crate::component::action::Runner>,
    /// When an action that timed out may run again, app time.
    action_retry: Mutex<HashMap<(String, String), u64>>,
    /// The apps whose organization is waited for before their actions start.
    actions_starting: Mutex<HashSet<String>>,
    /// The action worker pool: at most `MAX_ACTION_WORKERS` runs at once.
    action_slots: Arc<tokio::sync::Semaphore>,
    pub transport: Arc<calimero_sealed::SealedTransport>,
    /// Signs receipts for the results this node returns and the sessions it
    /// issues. Made on the node's first start and kept in its data directory
    /// wrapped under K_r (`signing_key`), so a restart keeps it; its public
    /// half is attested (`purpose=receipts`).
    receipt_key: ed25519_dalek::SigningKey,
    /// The recovery disk's state: the receipt key's attestation its files
    /// carry, made once, and what was last written of each subject
    /// (`node::recovery_disk`).
    pub(crate) recovery: recovery_disk::RecoveryWriter,
    /// Makes this node's quotes (`/attestation`, the recovery disk's), off the
    /// async workers and one at a time.
    pub(crate) quoter: crate::attest::Quoter,
    /// The interval key and its quote, which `/attestation?form=interval`
    /// answers with (`attest::refresh_interval_quotes` keeps it current).
    pub(crate) intervals: crate::attest::IntervalQuotes,
    /// Compiles the components installs and uploads hand this node, off the
    /// async workers and one at a time (`compile`).
    pub(crate) compiler: crate::compile::Compiler,
    pub(crate) http: reqwest::Client,
    /// What this node holds about its peers: channels, callers, issuers ([`peers`]).
    peers: peers::Peers,
    cluster_secret: String,
    /// K_c (`cluster_key`): what the cluster's data is sealed under.
    cluster_key: [u8; 32],
    /// The public half of the cluster's identity key, which K_c fixes ([`Self::cluster_identity`]).
    cluster_identity: [u8; 32],
    /// Bounds the nodes this node attests at once before it gives them the cluster key.
    pub(crate) key_releases: tokio::sync::Semaphore,
    /// Bounds the requests for the cluster key this node holds, those that wait for a leader too.
    pub(crate) key_requests: tokio::sync::Semaphore,
    pub challenges: Mutex<crate::api::Ceremonies>,
    /// The runtime each peer named, by node, and when (`Self::runtime_of_node`).
    peer_runtimes: Mutex<HashMap<NodeId, (tokio::time::Instant, crate::runtime::NodeRuntime)>>,
    /// Job nodes: the attestations this node remembers, whether every replica was lately at
    /// this release, and the places for transfers and control requests (`node/job.rs`).
    jobs: job::JobNodes,
    /// What this node, as a leader, remembers of the compute runs it drives.
    compute: component::ComputeState,
    /// Wakes the compute driver: a call started or cancelled a run.
    pub runs_kick: Arc<tokio::sync::Notify>,
    /// Event and presence streams this node is serving, in total, by account and by app.
    pub event_streams: std::sync::Arc<crate::event_streams::EventStreams>,
    /// Views answered as byte streams this node serves, in total, by account and by app (`api::view_stream`).
    pub(crate) view_streams: Arc<crate::event_streams::EventStreams>,
    pub(crate) export_streams: Arc<crate::event_streams::EventStreams>,
    /// The view watches of the streams this node serves.
    pub watches: crate::watch::Watches,
    /// The live text of the actions this node runs, for their starters to watch.
    pub action_streams: Arc<crate::action_streams::ActionStreams>,
    /// Every app's ephemeral presence, in memory only.
    pub presence: crate::presence::Presence,
    /// Release frontends opened for `app_host`.
    pub frontends: crate::app_host::FrontendCache,
    /// Consent requests this node issued, and the facts their pages show.
    pub consent: crate::consent_page::ConsentRequests,
    /// Account requests this node issued ([`crate::account_page`]).
    pub account_requests: crate::account_page::AccountRequests,
    /// The account screens signed in on this node (`GET /account`).
    pub account_grants: crate::account_page::ManageGrants,
    /// Nodes being added to the system group now.
    joining: Mutex<std::collections::HashSet<NodeId>>,
    /// Root's leader's driver of the sign-up flow (`Node::settle_sign_ups`): each recorded
    /// invite (`Orgs::unbinding`) with when this node may try it next.
    sign_ups_settling: Mutex<HashMap<String, tokio::time::Instant>>,
    /// The app groups kept here though the app's record names other nodes, each with when this
    /// node may ask its leader again ([`Node::out_of`]).
    copies_kept: Mutex<HashMap<GroupId, tokio::time::Instant>>,
    /// The group each app under restore left, for its seed to read ([`left_groups`]).
    left_groups: left_groups::LeftGroups,
    /// The groups found on disk at the start and not running yet ([`Node::start_stored_groups`]).
    stored_groups: Mutex<BTreeSet<GroupId>>,
    /// Apps whose replicas this node is moving or restoring now ([`Node::begin_move`]).
    moving: Mutex<HashSet<String>>,
    /// The moves waiting in the organizations led here ([`Node::end_left_moves`]).
    moves_seen: Mutex<BTreeMap<(crate::types::OrgId, String), org_moves::Seen>>,
    /// Apps this node runs an upgrade of now ([`Node::begin_upgrade`]).
    upgrading: Mutex<HashSet<String>>,
    /// The restores under way here, so one that stopped is taken up again
    /// ([`Node::resume_restore`]).
    seeding: restore::Seeding,
    /// Per account, the turn to make an API key on this node ([`Node::api_key_turn`]).
    api_key_turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The turn to change the system group's members, held by one promotion or removal at a
    /// time; in it, what [`Node::finish_removals`] keeps between its passes.
    members_turn: Arc<tokio::sync::Mutex<RemovalPasses>>,
    /// The system index this node had applied when a peer last said that it was removed, plus
    /// one; `0`: none said so ([`Node::told_removed`]).
    removed_at: std::sync::atomic::AtomicU64,
    /// When this node last asked the others whether it is one of them, and how often it did
    /// ([`Node::ask_whether_removed`]).
    asked_removed: Arc<tokio::sync::Mutex<(Option<tokio::time::Instant>, usize)>>,
    /// The system leader's bookkeeping for the cluster version
    /// ([`Node::raise_cluster_version`]).
    cluster_version: Mutex<cluster_version::Raising>,
    /// The system leader's passes of updates that apply on their own: when the next is
    /// due, whether one runs, their turn and what they remember (`node/auto_updates.rs`).
    auto_updates: auto_updates::AutoUpdates,
    /// Serializes starting app groups (reconcile and the RPC factory race otherwise).
    starting: tokio::sync::Mutex<()>,
    /// Cancelled when the node stops ([`crate::Running::stop`]): the background loops and the
    /// tasks the node spawns for one item ([`Node::spawn_until_stopped`]) end on it, so none
    /// holds the node, and with it the store and its lock, past the stop.
    pub(crate) stopping: tokio_util::sync::CancellationToken,
    /// Cancelled once a stop ended the groups. Not `stopping`: open requests still write then.
    pub(crate) groups_stopped: tokio_util::sync::CancellationToken,
    /// This node, for what a run is handed (its blob host).
    this: Mutex<Weak<Node>>,
    /// The rollback counter's checkpoints (`rollback`), when this node has one.
    pub checkpoints: Option<Arc<crate::rollback::Checkpoints>>,
    /// The system group's read-index rounds, shared by concurrent `sys_fresh`.
    sys_reads: ReadRounds,
    /// The rounds on root that refusals of peers wait for (`Node::caught_up_to_refuse`).
    refusal_rounds: PacedRounds,
    /// The operator's choice of the app groups' read lease; `None` is `auto`.
    app_read_lease: Option<bool>,
    /// Each asked node's last answer to `internal/clock`.
    clock_sources: Mutex<HashMap<NodeId, ClockAnswer>>,
    /// The last pass's [`Node::untrusted_clocks`]; `None` before it, or if the operator decides.
    lease_blockers: Mutex<Option<BTreeMap<NodeId, &'static str>>>,
    /// Each app group's read-index rounds: strong views that arrive together share one
    /// leadership confirmation (`Node::app_round`).
    app_reads: Mutex<HashMap<GroupId, Arc<ReadRounds>>>,
    /// The same for the event streams that ask for an app's newest entry (`Node::newest_entry`).
    newest_reads: Mutex<HashMap<GroupId, Arc<ReadRounds>>>,
    /// Read-index rounds this node began on the system group
    /// (`calimero_system_read_rounds_total`).
    pub sys_rounds: std::sync::atomic::AtomicU64,
    /// Checks that asked for fresh system state (`Node::sys_round`), whether they ran a
    /// round, shared one or were served from the lease
    /// (`calimero_system_read_checks_total`).
    pub sys_checks: std::sync::atomic::AtomicU64,
    /// Read-index rounds this node began for the strong views of its apps (`Node::app_round`):
    /// strong views of one app that arrive together share one.
    pub app_read_rounds: std::sync::atomic::AtomicU64,
    /// Strong views this replica answered itself, after a read index from
    /// the app's leader (`calimero_replica_strong_views_total`).
    pub replica_strong_views: std::sync::atomic::AtomicU64,
    /// Entries this node appended that applied as conflicts (built on state
    /// that changed before they applied) and were run again.
    pub conflicts: std::sync::atomic::AtomicU64,
    /// Segments the apps hosted here list that this node did not hold at its last completed repair
    /// pass (`calimero_segments_missing`).
    pub segments_missing: std::sync::atomic::AtomicU64,
    /// The differences between apps' replicas stored here ([`Node::note_difference`]).
    differences: difference::Differences,
    /// Per-app usage of the runs this node made, for `/metrics` ([`crate::usage`]).
    pub usage: Usage,
    /// The outbound requests this node's runs made, per instance, for the
    /// instance's owner and managers (`GET /apps/{app}/outbound-log`): in memory
    /// only, never logged or a metric ([`calimero_outbound::OutboundAudit`]).
    pub outbound_audit: Arc<calimero_outbound::OutboundAudit>,
    /// What this node's runs spent with the cluster operator's limited secrets, until the
    /// system log holds it ([`crate::secret_use`]).
    pub secret_ceilings: Arc<crate::secret_use::Ceilings>,
}

/// How many groups of one system family a node votes in, holds as a learner and leads, and
/// their applied indexes summed (`Node::family_metrics`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FamilyCounts {
    pub voter: u64,
    pub learner: u64,
    pub leader: u64,
    pub applied: u64,
}

/// One read-index round on the system group at a time. A caller may take the
/// answer of a round that began after it arrived, never of one already under
/// way (that round could predate a write the caller must see), so callers
/// that arrive together share the next round instead of each running one.
#[derive(Default)]
struct ReadRounds {
    /// Rounds begun so far.
    begun: std::sync::atomic::AtomicU64,
    /// The last round that finished, the index it named, and when it began: the lease
    /// (`Config::sys_read_lease`) counts from there, as its index can be that old. `None`: the
    /// clock could not be read, and the round gives no lease.
    finished: Mutex<(u64, Option<u64>, Option<LeaseTime>)>,
    /// Held for the length of a round.
    turn: tokio::sync::Mutex<()>,
}

impl ReadRounds {
    /// The index of a round begun after this caller arrived: the last one's,
    /// when it finished after the caller arrived (callers waiting at the same
    /// moment share one round) or is still within `lease`, else one run now
    /// with `read`. A failed round (`None`) is never leased; it is tried again.
    async fn round<F>(&self, lease: Duration, read: F) -> Option<u64>
    where
        F: Future<Output = Option<u64>>,
    {
        use std::sync::atomic::Ordering;
        let arrived = self.begun.load(Ordering::SeqCst);
        let _turn = self.turn.lock().await;
        let (round, index, at) = *self
            .finished
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let runs = |at| lease_clock().is_some_and(|now| now < at + lease);
        let leased = index.is_some() && !lease.is_zero() && at.is_some_and(runs);
        if round > arrived || leased {
            return index;
        }
        let round = self.begun.fetch_add(1, Ordering::SeqCst) + 1;
        let began = lease_clock();
        let index = read.await;
        *self
            .finished
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (round, index, began);
        index
    }
}

/// The index a peer answers `internal/app/index` for `group`; none if it names another group. A
/// peer of an earlier release names none.
fn index_of(answer: &Value, group: GroupId) -> Option<u64> {
    let same = answer["group"].as_u64().is_none_or(|g| g == group);
    answer["index"].as_u64().filter(|_| same)
}

/// `group`'s rounds of `all`.
fn rounds_of(all: &Mutex<HashMap<GroupId, Arc<ReadRounds>>>, group: GroupId) -> Arc<ReadRounds> {
    let mut rounds = all
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(rounds.entry(group).or_default())
}

/// [`ReadRounds`] that begin at least [`REFUSAL_ROUND_EVERY`] apart.
#[derive(Default)]
struct PacedRounds {
    rounds: ReadRounds,
    /// When the next round may begin. Read and set only by the caller whose turn it is.
    next: Mutex<Option<tokio::time::Instant>>,
}

impl PacedRounds {
    /// The index of a round begun after this caller arrived ([`ReadRounds::round`]).
    async fn round<F>(&self, read: F) -> Option<u64>
    where
        F: Future<Output = Option<u64>>,
    {
        let next = || {
            self.next
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let paced = async {
            let due = *next();
            if let Some(due) = due {
                tokio::time::sleep_until(due).await;
            }
            *next() = Some(tokio::time::Instant::now() + REFUSAL_ROUND_EVERY);
            read.await
        };
        self.rounds.round(Duration::ZERO, Box::pin(paced)).await
    }
}

/// A system-family group's read index as its leader answers a peer
/// (`internal/system/index`, `internal/session/index`, `internal/tenant/index`): its applied
/// index once it confirmed it leads, from a round of `rounds` begun after the request arrived,
/// so the peers asking at the same moment and this node's own access checks share one
/// confirmation instead of each running one. As fresh as a round of its own: any round begun
/// after the request arrived names an index at or past every write committed before it
/// ([Access is judged fresh](https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh)).
///
/// A node whose metrics say it does not lead answers from a round of its own (`NotLeader` at
/// once, naming the leader) before it joins the rounds: its own callers' round may be forwarding
/// to the peer asking here, which would wait on this one in turn, as `internal/app/index` does.
/// A shared round no leader answered is tried once on its own, for the reason it gives.
async fn led_read_index(g: &Group<SystemMachine>, rounds: &ReadRounds) -> Result<u64, WriteError> {
    if !g.status().is_leader {
        return g.read_strong(|_, applied| applied).await;
    }
    let shared = rounds
        .round(
            Duration::ZERO,
            Box::pin(async { g.read_strong(|_, applied| applied).await.ok() }),
        )
        .await;
    match shared {
        Some(index) => Ok(index),
        None => g.read_strong(|_, applied| applied).await,
    }
}

/// When a warning every pass would repeat is due: after a wait, then at intervals that double
/// from [`Repeated::FIRST`] to [`Repeated::MOST`].
#[derive(Default)]
struct Repeated {
    next: Option<tokio::time::Instant>,
    gap: Duration,
}

impl Repeated {
    const FIRST: Duration = Duration::from_secs(30);
    const MOST: Duration = Duration::from_secs(3600);

    fn due(&mut self, now: tokio::time::Instant, wait: Duration) -> bool {
        if now < *self.next.get_or_insert(now + wait) {
            return false;
        }
        self.gap = (self.gap * 2).clamp(Self::FIRST, Self::MOST);
        self.next = Some(now + self.gap);
        true
    }
}

/// Raft RPCs to peers, over their sealed channels.
struct PeerTransport {
    node: Mutex<Weak<Node>>,
}

impl PeerTransport {
    /// Runs `send` until the node stopped its groups: a peer that takes a message and does not answer
    /// would hold the node, and with it the store.
    fn while_groups_run<T: Send + 'static, F>(
        &self,
        send: impl FnOnce(Arc<Node>) -> F,
    ) -> BoxFuture<Result<T, String>>
    where
        F: Future<Output = Result<T, String>> + Send + 'static,
    {
        const STOPPED: &str = "node is shutting down";
        let Some(node) = self.node.lock().ok().and_then(|n| n.upgrade()) else {
            return Box::pin(std::future::ready(Err(STOPPED.to_owned())));
        };
        let stopped = node.groups_stopped.clone();
        let send = send(node);
        Box::pin(async move {
            tokio::select! {
                biased;
                () = stopped.cancelled() => Err(STOPPED.to_owned()),
                answer = send => answer,
            }
        })
    }
}

impl Transport for PeerTransport {
    fn send(
        &self,
        target: NodeId,
        _addr: String,
        group: GroupId,
        request: RpcRequest,
    ) -> BoxFuture<Result<RpcResponse, String>> {
        self.while_groups_run(move |node| async move {
            // The id decides where it goes: the membership's address is only a hint.
            let addr = node
                .replica_addr(target)
                .ok_or_else(|| format!("node {target} is not a node of this cluster"))?;
            if !node.may_send(&addr, group).await {
                return Err(format!(
                    "{addr} runs a release not approved for the app; it gets none of the app's data"
                ));
            }
            // The addressee, so a node that answers at `addr` but is not
            // `target` refuses the message (`api::internal_raft`).
            let body = json!({ "group": group, "target": target, "rpc": request });
            let resp = node
                .peer_post(&addr, "internal/raft", &body)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::from_value(resp).map_err(|e| e.to_string())
        })
    }

    /// Heartbeats of several groups in one message (`internal/raft-batch`).
    /// A peer on a release before it has no such route: the batcher then
    /// sends each heartbeat on its own (`calimero_log::network::Batcher`). A peer that
    /// refused the batch or could not be reached is not asked again ([`batch_answers`]).
    /// A group whose data the peer may not hold is answered here, as `send`
    /// refuses it, and never sent.
    fn send_batch(
        &self,
        target: NodeId,
        _addr: String,
        items: Vec<(GroupId, RpcRequest)>,
    ) -> BoxFuture<Result<Vec<Result<RpcResponse, String>>, String>> {
        self.while_groups_run(move |node| async move {
            let addr = node
                .replica_addr(target)
                .ok_or_else(|| format!("node {target} is not a node of this cluster"))?;
            let mut answers = Vec::with_capacity(items.len());
            let mut sent = Vec::new();
            for (group, rpc) in items {
                if node.may_send(&addr, group).await {
                    sent.push(json!({ "group": group, "rpc": rpc }));
                    answers.push(None);
                } else {
                    answers.push(Some(Err(format!(
                        "{addr} runs a release not approved for the app; it gets none of the app's data"
                    ))));
                }
            }
            let body = json!({ "target": target, "items": sent });
            let reply = node
                .peer_post_answer(&addr, "internal/raft-batch", &body)
                .await;
            batch_answers(reply, answers)
        })
    }
}

/// What a peer's `reply` to a batch says to each of its items, those this node refused itself
/// (`answers`) aside. An error only when the items are worth sending one by one: the peer does
/// not know batches, or answered another number of them. A peer too busy for one request, or gone, is
/// not sent hundreds.
fn batch_answers(
    reply: eyre::Result<(reqwest::StatusCode, Value)>,
    answers: Vec<Option<Result<RpcResponse, String>>>,
) -> Result<Vec<Result<RpcResponse, String>>, String> {
    let failed = match reply {
        Ok((reqwest::StatusCode::NOT_FOUND, _)) => {
            return Err("the peer knows no heartbeat batches".to_owned())
        }
        Ok((status, body)) if status.is_success() => {
            match serde_json::from_value::<Vec<RpcResponse>>(body) {
                Ok(replies) => {
                    let sent = answers.iter().filter(|a| a.is_none()).count();
                    if replies.len() != sent {
                        return Err(format!("{} answers to {sent} heartbeats", replies.len()));
                    }
                    let mut replies = replies.into_iter();
                    return Ok(answers
                        .into_iter()
                        .map(|a| a.unwrap_or_else(|| replies.next().ok_or_else(String::new)))
                        .collect());
                }
                Err(e) => format!("the peer's answer to the batch: {e}"),
            }
        }
        Ok((status, body)) => format!("the peer refused the batch: {status} {}", body["code"]),
        Err(e) => e.to_string(),
    };
    Ok(answers
        .into_iter()
        .map(|a| a.unwrap_or_else(|| Err(failed.clone())))
        .collect())
}

/// What the node answers a component app's call that reaches its own commands
/// path: a component's calls are `call_component`'s, its blobs its own host
/// records.
pub const COMPONENT_REFUSES: &str =
    "this app is a component: its calls are not the node's own commands";

/// What a replica whose app has not started yet answers a view or a command.
pub const NOT_STARTED: &str = "the app has not started yet";

/// The error of a call a read-only member made that would have written.
pub const READ_ONLY: &str = "read-only in this team: the call would write";

/// How a node answers a peer's blob requests (feature `testing`).
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerBlobs {
    Accept,
    /// Answers `503` without storing.
    Refuse,
    /// Answers `503` to a segment, and stores any other blob.
    RefuseSegments,
    /// Stores, then answers `503`: a peer that holds the bytes but is not counted.
    StoreThenFail,
    /// Waits this many milliseconds before it stores a segment: a slow replica.
    Delay(u64),
    /// Waits this many milliseconds before it serves a segment to a peer: a slow source.
    DelayServe(u64),
    /// Serves a segment's bytes zeroed: a peer that answers the wrong bytes.
    ServeWrong,
}

/// What a view forwarded to a peer answers when the peer did not serve it. A peer's refusal
/// (a 4xx: the caller may not read the app, the app is gone) is final and passes through, as
/// [`Node::call`] passes a peer's refusal through, so `Node::view` does not retry it until its
/// attempts run out. So does the answer of a peer that already waited to catch up. Anything else
/// (no answer, a 5xx, a peer that does not lead now, `421`, or is busy, `429`) is `UNAVAILABLE`,
/// which `Node::view` retries to ride out an election. So is `UNSUPPORTED_ENGINE`: only
/// components' views are passed on, so the peer's copy is empty.
fn forwarded_view_error(e: eyre::Report) -> ApiError {
    match e.downcast::<ApiError>() {
        Ok(api) if api.code == "UNSUPPORTED_ENGINE" => ApiError::unavailable(&api.message),
        Ok(api) if (400..500).contains(&api.status) && !matches!(api.status, 421 | 429) => api,
        Ok(api) if api.code == NOT_CAUGHT_UP => api,
        Ok(api) => ApiError::unavailable(&api.message),
        Err(e) => ApiError::unavailable(&e.to_string()),
    }
}

/// Whether `a` is what a peer on an earlier release answers a component's command from an empty
/// copy, as an app of the removed engine.
fn from_empty_copy(a: &Applied) -> bool {
    matches!(a.status, Status::AppError) && a.error.as_str() == Some(crate::app::WASMER_GONE)
}

/// Whether `g`'s copy can answer now: it is the leader's, or a voter's that holds the app's state,
/// and no install of a snapshot holds it. A node joining the group has part of it until it is made
/// a voter.
fn has_copy(g: &Group<AppMachine>) -> bool {
    let holds = || g.applied() > 0 && g.read_local(|m, _| m.component_bundle().is_some());
    !g.installing() && (g.status().is_leader || (g.leads_or_applied_as_voter() && holds()))
}

/// The index of `g`'s state itself: [`Group::applied`] follows an install only once its file is
/// kept, after the state can be read.
fn applied_here<M: calimero_log::Machine>(g: &Group<M>) -> u64 {
    g.read_local(|_, applied| applied)
}

/// `replicas` but `me`: the leader first, then the voters, each in the order listed.
fn pass_on_order(
    replicas: &[NodeId],
    me: NodeId,
    leader: Option<NodeId>,
    voters: &[NodeId],
) -> Vec<NodeId> {
    let mut order: Vec<NodeId> = replicas.iter().copied().filter(|r| *r != me).collect();
    order.sort_by_key(|r| (Some(*r) != leader, !voters.contains(r)));
    order
}

/// How long a forwarded call or read waits for the leader before retrying.
pub const FORWARD_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a backup, an export or a restore point waits for a sealed file of a group's state:
/// this, and the time the state takes at [`SEAL_BYTES_PER_SEC`], well under what a disk does.
const SEAL_WAIT: Duration = Duration::from_secs(60);
const SEAL_BYTES_PER_SEC: u64 = 20 * 1024 * 1024;
const SEAL_WAIT_UNKNOWN: Duration = Duration::from_secs(600); // a state still being counted

fn seal_wait(state_bytes: Option<u64>) -> Duration {
    state_bytes.map_or(SEAL_WAIT_UNKNOWN, |bytes| {
        SEAL_WAIT + Duration::from_secs(bytes / SEAL_BYTES_PER_SEC)
    })
}

/// How long a node keeps a tenant group it is no longer meant to hold (`Node::meant_to_hold`)
/// before it drops its copy: long enough that a move of the group's voters, or of an app's
/// replicas, settles in between, so a copy is not dropped and caught up again in a turn.
pub const TENANT_DROP_GRACE: Duration = Duration::from_secs(10);

/// How long a founding node leads with no founder before it warns: the founder's genesis takes a
/// moment.
const UNFOUNDED_WAIT: Duration = Duration::from_secs(30);

/// How many app groups a node asks another one about at a time, how long it waits for the answer,
/// and how long it keeps a copy before it asks again ([`Node::out_of`]).
pub(crate) const MEMBERS_PER_ASK: usize = 256;
const MEMBERS_WAIT: Duration = Duration::from_secs(1);
const ASK_AGAIN: Duration = Duration::from_secs(5);

/// How long a node a move brings back waits for the group's leader before it may stand again.
const LEADER_HEARD_WITHIN: Duration = Duration::from_secs(10);

/// How often a node says that it leads an app's group whose record names other nodes.
const WARN_UNNAMED_EVERY: Duration = Duration::from_secs(60);

/// How long one pass goes on deleting copies, each asked about once more; the next goes on.
const REMOVE_COPIES_FOR: Duration = Duration::from_secs(10);

/// An app group's voters and learners, with whether each votes (`Group::confirmed_members`).
pub(crate) type Members = BTreeMap<NodeId, bool>;

/// Whether leaders' answers about a group say that `me` is out of it: at least one, all the same,
/// and with a node this copy `knows` as a member, or another group of the same id answered. `None`
/// is a copy without a log.
fn says_out<'a>(
    me: NodeId,
    knows: Option<&BTreeSet<NodeId>>,
    said: impl Iterator<Item = &'a Members>,
) -> bool {
    let said: BTreeSet<_> = said.collect();
    let of_it = |m: &Members| knows.is_none_or(|knows| m.keys().any(|id| knows.contains(id)));
    said.len() == 1 && (said.iter()).all(|m| !m.contains_key(&me) && of_it(m))
}

/// How long a new organization's tenant group's picked founder has to record its voters
/// (`FoundGroup`) before another of them does.
pub const FOUNDER_HEAD_START: Duration = Duration::from_millis(500);

/// How long a read of what an app holds waits for its leader to answer, an election included.
pub const LEADER_ANSWER_WAIT: Duration = Duration::from_secs(5);

/// How long [`Node::sys_caught_up`] waits before another read-index round when no system
/// leader answered one.
pub const SYS_FRESH_RETRY: Duration = Duration::from_millis(100);

/// The least time between two rounds on root this node begins before it refuses its peers
/// (`Node::caught_up_to_refuse`).
pub const REFUSAL_ROUND_EVERY: Duration = Duration::from_millis(200);

/// How often a node asks each other node that can vote for its clock source.
pub const CLOCK_ASK_EVERY: Duration = Duration::from_secs(60);

/// How long an answer about a clock source counts, from when it was asked for.
pub const CLOCK_ANSWER_LASTS: Duration = Duration::from_secs(90);

/// How often a node asks two others whether it is still in the cluster.
pub const REMOVED_ASK_EVERY: Duration = Duration::from_secs(10);

/// What a node answers a caller that was removed from the cluster.
pub const CALLER_REMOVED: &str = "CALLER_REMOVED";

/// How long a system write may take, election and forwarding included, before
/// it answers `503 UNAVAILABLE`. A system group that cannot commit (too few
/// voters answering, or a membership change waiting on members that do not)
/// otherwise left the write waiting until the proxy in front of merod cut the
/// connection at 30 s, so the caller saw a dropped request and not the reason.
pub const SYSTEM_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a write to an app group (a client's call, a host command, a timer's tick, a sweep, a
/// run's step) waits for the group's proposal lock, its pipeline and its commit before it
/// answers `503 UNAVAILABLE` ([`calimero_log::Deadline`]). A group whose leader lost its quorum
/// keeps that leader on openraft 0.10, so its writes otherwise waited for as long as the fault
/// lasted, and so did every proposal queued behind them. Twice [`SYSTEM_WRITE_TIMEOUT`]: an app
/// call's run holds the proposal lock while it runs, so a call may queue behind a few others
/// before its own commit. A write past it may still commit: the caller retries with the same
/// idempotency key, or a later pass redoes the step from state.
pub const APP_WRITE_TIMEOUT: Duration = Duration::from_secs(20);
const TAKE_OUT_WITHIN: Duration = Duration::from_secs(5); // see [`take_out_deadline`]

/// How long a token refresh may take, all its writes and waits included: under the 30 s at which
/// the proxy in front of merod cuts it off, which would lose the token it made.
pub(crate) const REFRESH_TIMEOUT: Duration = Duration::from_secs(25);

/// The least time a refresh's write is begun with ([`Node::sys_write_by`]).
const LEAST_WRITE_TIME: Duration = Duration::from_secs(2);

/// Whether a refresh that ends `by` has the time to begin a write.
pub(crate) fn time_to_write(by: tokio::time::Instant) -> bool {
    tokio::time::Instant::now() + LEAST_WRITE_TIME <= by
}

/// The refusals of a session's writes that the log itself decided, by their code: any other
/// answer to one leaves it undecided.
const LOG_REFUSALS: [&str; 2] = [
    crate::system::codes::REJECTED,
    crate::system::codes::REFRESH_EXCHANGED,
];

/// The one task opening a session group on a node for the refreshes that wait for it.
struct Opening {
    node: Arc<Node>,
    k: u32,
}

impl Opening {
    /// `None` while another opens group `k`.
    fn begin(node: Arc<Node>, k: u32) -> Option<Self> {
        let first = node
            .openings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(k);
        first.then(|| Self { node, k })
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        let _was = self
            .node
            .openings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.k);
    }
}

fn node_removed() -> ApiError {
    ApiError::new(
        503,
        "NODE_REMOVED",
        "this node is removed from the cluster; send this to another node",
    )
}

/// What [`Node::finish_removals`] keeps from one pass to the next.
#[derive(Debug, Default)]
pub(crate) struct RemovalPasses {
    /// The half-removed nodes it tried, the latest last.
    tried: Vec<NodeId>,
    /// The last pass finished no removal: the next leaves the turn to promotions.
    gives_way: bool,
    /// When the log last said why a node's removal waits, or (`None`) that a voter change does.
    warned: HashMap<Option<NodeId>, tokio::time::Instant>,
}

impl RemovalPasses {
    /// Whether to log now that `what` waits: at first, then every [`REMOVAL_WARN_EVERY`].
    fn warns(&mut self, what: Option<NodeId>) -> bool {
        let said = self.warned.get(&what);
        let due = said.is_none_or(|at| at.elapsed() >= REMOVAL_WARN_EVERY);
        if due {
            let _was = self.warned.insert(what, tokio::time::Instant::now());
        }
        due
    }
}

/// How often the log says again why a removal waits.
const REMOVAL_WARN_EVERY: Duration = Duration::from_secs(300);

/// Why a removed node is in the system group still.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StillMember {
    #[error("{0}")]
    NotNow(&'static str),
    #[error("the learners that would take its vote have not caught up: {0}")]
    LearnersBehind(String),
    #[error("too few of the voters left answer: nodes {0:?} do not")]
    VotersSilent(Vec<NodeId>),
    #[error(transparent)]
    NotChanged(WriteError),
}

/// How long one reconcile pass waits for a placed group's new voters to catch up. They stay
/// learners after it, and the next pass looks again.
const PLACED_CATCH_UP: Duration = Duration::from_secs(1);

/// The deadline of a system-family write made now ([`SYSTEM_WRITE_TIMEOUT`]).
pub(crate) fn system_write_deadline() -> calimero_log::Deadline {
    tokio::time::Instant::now() + SYSTEM_WRITE_TIMEOUT
}

/// The longest an app's replicas are asked for its stored bytes: past one that does not answer.
const STATS_WAIT: Duration = Duration::from_secs(2 * FORWARD_TIMEOUT.as_secs());

/// The deadline of an app-group write made now ([`APP_WRITE_TIMEOUT`]).
pub(crate) fn app_write_deadline() -> calimero_log::Deadline {
    tokio::time::Instant::now() + APP_WRITE_TIMEOUT
}

/// The deadline of taking the nodes a move dropped out of the app's group: a move that is done
/// answers after it, and the group's leader tries again later.
pub(crate) fn take_out_deadline() -> calimero_log::Deadline {
    tokio::time::Instant::now() + TAKE_OUT_WITHIN
}

/// How long root's leader leaves a recorded sign-up to its own request before it drives the
/// invite's unbind itself (`Node::settle_sign_ups`).
pub const SIGN_UP_SETTLE_GRACE: Duration = Duration::from_secs(5);

/// How often root's leader tries a recorded sign-up's unbind again: an invite with uses left
/// is not spent yet.
pub const SIGN_UP_SETTLE_RETRY: Duration = Duration::from_secs(30);

/// The recorded sign-ups root's leader drives at once, each an unbind that may read its
/// organization's tenant.
pub const SIGN_UP_SETTLES_AT_ONCE: usize = 16;

/// `503` unless a freshness round (`sys_fresh`, `org_fresh`, ...) caught the replica up: a
/// decision made on a replica that lags may be one the cluster already reversed.
pub(crate) fn require_caught_up(fresh: bool) -> Result<(), ApiError> {
    if fresh {
        Ok(())
    } else {
        Err(behind())
    }
}

/// The answer of a node that could not catch up in time to judge a request itself.
pub(crate) fn behind() -> ApiError {
    ApiError::unavailable_now(BEHIND)
}

/// What an upgrade run is told of an app it upgraded already (`RUN_UPGRADED`): done, no failure.
pub(crate) fn run_upgraded() -> ApiError {
    ApiError::new(409, RUN_UPGRADED, crate::system::RUN_MOVED_APP)
}

/// Which releases of a package [`Node::package_used_now`] judges: any one, the named one, or every
/// one root's mirror shows the account.
#[derive(Clone, Copy)]
pub(crate) enum Releases<'a> {
    Any,
    Named(&'a str),
    Shown,
}

/// A wait to catch up on a system-family group: root, an organization's (`tenant`) or a session
/// group. One that fails, or is dropped by a caller that waits no longer, is counted and names its
/// group in the log.
struct CatchUp {
    family: &'static str,
    group: GroupId,
    done: bool,
}

impl CatchUp {
    fn on(tenant: Option<GroupId>) -> Self {
        Self {
            family: tenant.map_or("root", |_| "tenant"),
            group: tenant.unwrap_or(SYSTEM_GROUP),
            done: false,
        }
    }

    /// ... on session group `k`.
    fn on_session(k: u32) -> Self {
        Self {
            family: "session",
            group: crate::system::shard::session_group(k),
            done: false,
        }
    }

    fn ended(mut self, caught_up: bool) -> bool {
        self.done = caught_up;
        caught_up
    }
}

impl Drop for CatchUp {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let Self { family, group, .. } = *self;
        crate::metrics::catch_up_failed(family);
        debug!(family, group, "did not catch up with the group in time");
    }
}

/// The code of a replica that waited to catch up and did not ([`not_caught_up`]).
pub(crate) const NOT_CAUGHT_UP: &str = "NOT_CAUGHT_UP";

/// The code an upgrade run knows an app it upgraded already by ([`run_upgraded`]).
pub(crate) const RUN_UPGRADED: &str = "RUN_UPGRADED";

/// How long the replica this node knows as an app's leader is asked alone for the newest entry.
const KNOWN_LEADER_WAIT: Duration = Duration::from_secs(1);

/// Why a replica that lags refuses to judge a request.
const BEHIND: &str = "this node could not catch up with the cluster; try again";
const ANOTHER_GROUP: &str = "an undo or a restore moves the app to a new group; try again";

/// [`require_caught_up`] for a request another node may have forwarded here: under a code the
/// node that forwarded it answers at once, where it would try `UNAVAILABLE` again.
pub(crate) fn not_caught_up() -> ApiError {
    ApiError::new(503, NOT_CAUGHT_UP, BEHIND)
}

/// How long a session revocation a session group did not take is tried again in the
/// background (`Node::revoke_sessions_everywhere`).
pub const REVOKE_RETRY_FOR: Duration = Duration::from_secs(300);

/// A command the system log refused at apply.
/// The largest blob (an app's file, a package's `.mpk`) a node keeps: it
/// reaches the other nodes base64-encoded inside one sealed request
/// (`calimero_sealed::server::MAX_SEALED_BYTES`), with 1 MiB left for the rest.
pub const MAX_BLOB_BYTES: usize = (calimero_sealed::server::MAX_SEALED_BYTES - (1 << 20)) / 4 * 3;

// The limits clients import from `calimero_primitives::limits` are the ones this node runs on
// ([Limits](https://calimero-network.github.io/core/protocol/limits/)).
const _: () = {
    use calimero_primitives::limits;
    assert!(limits::MAX_ENTRY_BYTES == calimero_log::MAX_ENTRY_BYTES);
    assert!(limits::MAX_ENTRY_BYTES == calimero_app_host::MAX_ENTRY_BYTES);
    assert!(limits::MAX_SEALED_BYTES == calimero_sealed::server::MAX_SEALED_BYTES);
    assert!(limits::MAX_BLOB_BYTES == MAX_BLOB_BYTES);
    // An append, which carries its entries as base64, fits one sealed request.
    assert!(calimero_log::MAX_ENTRY_BYTES < calimero_log::MAX_APPEND_BYTES);
    assert!(calimero_log::MAX_APPEND_BYTES < MAX_BLOB_BYTES);
    // An append left open does not outlast the wait for the store to close at a stop.
    assert!(calimero_log::MAX_APPEND_TIME.as_millis() < crate::STOP_WAIT.as_millis());
};

/// Run one step of a reconcile pass for at most [`SYSTEM_WRITE_TIMEOUT`]; `None` if cut short.
/// Only for steps that stay safe dropped and are redone from state on the next pass.
async fn within_step<F: Future>(fut: F) -> Option<F::Output> {
    tokio::time::timeout(SYSTEM_WRITE_TIMEOUT, fut).await.ok()
}

/// Whether an entry is in `g`'s log, uncommitted: a write of this leader's still in flight.
fn write_in_flight<M: calimero_log::Machine>(g: &Group<M>) -> bool {
    let st = g.status();
    st.last_log.is_some_and(|last| last > st.applied)
}

/// New work refused past a release deadline: `409 RELEASE_DEADLINE`, naming
/// the release to approve and its deadline in `details`.
pub fn stalled(stall: &crate::system::Stall) -> ApiError {
    ApiError::new(409, RELEASE_DEADLINE, &stall.message()).with_details(json!({
        "release": stall.release,
        "after": crate::system::rfc3339(stall.after),
        "afterSecs": stall.after,
    }))
}

/// `409 UPGRADE_PENDING`: `what` needs every node on `release`, and the nodes `behind` run
/// an older one (`None`: a release this node could not attest).
#[must_use]
pub fn upgrade_pending(what: &str, release: &str, behind: &[(NodeId, Option<String>)]) -> ApiError {
    let nodes: Vec<Value> = behind
        .iter()
        .map(|(id, release)| json!({ "node": id, "release": release }))
        .collect();
    ApiError::new(
        409,
        crate::api::UPGRADE_PENDING,
        &format!("{what} needs every node on this node's release or newer"),
    )
    .with_details(json!({ "release": release, "nodes": nodes }))
}

/// An install refused for want of a deployer grant: `403 DEPLOY_NOT_GRANTED`.
pub fn not_a_deployer() -> ApiError {
    rejected(crate::system::NOT_A_DEPLOYER)
}

pub(crate) fn file_too_large() -> ApiError {
    ApiError::new(
        413,
        "TOO_LARGE",
        &format!(
            "a file is limited to {} MiB",
            calimero_app_host::MAX_FILE_BYTES >> 20
        ),
    )
}

/// `401 UNAUTHENTICATED` for a visitor whose public link no longer admits visitors (revoked,
/// expired or turned off), judged on fresh state after its credential was taken
/// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
pub(crate) fn link_no_longer_admits() -> ApiError {
    ApiError::unauthenticated("this public link no longer admits visitors")
}

pub(crate) fn part_too_large() -> ApiError {
    ApiError::new(
        413,
        "TOO_LARGE",
        &format!(
            "one request holds a file of at most {} MiB: send a larger one in parts",
            crate::files::PART_BYTES >> 20
        ),
    )
}

pub(crate) fn blob_too_large() -> ApiError {
    ApiError::new(
        413,
        "TOO_LARGE",
        &format!(
            "a blob is limited to {} MiB (what reaches the other nodes)",
            MAX_BLOB_BYTES >> 20
        ),
    )
}

/// The refusal of an invite granting capabilities its creator lacks.
#[must_use]
pub fn cannot_grant_unheld() -> ApiError {
    rejected(crate::system::CANNOT_GRANT_UNHELD)
}

/// The refusal of capability bits no capability has.
#[must_use]
pub fn unknown_capabilities() -> ApiError {
    rejected(crate::system::UNKNOWN_CAPABILITIES)
}

/// `404 UNDECLARED_SECRET`: no release the deployment offers, nor one they reference (`uses`),
/// declares the secret.
#[must_use]
pub fn undeclared_secret() -> ApiError {
    rejected(crate::system::UNDECLARED_SECRET)
}

/// `409 OUTSIDE_DEPLOYMENT`: an upgrade of an instance from a deployment to a
/// release other than the one its deployment offers for it
/// (`SystemState::within_deployment`).
#[must_use]
pub fn outside_deployment() -> ApiError {
    rejected(crate::system::OUTSIDE_DEPLOYMENT)
}

/// The answer to a system command's refusal: the status and code of its kind
/// ([`crate::system::RejectionKind`]), whatever its wording.
#[must_use]
pub fn rejected(refused: impl Into<Rejection>) -> ApiError {
    let refused = refused.into();
    ApiError::new(refused.status(), refused.code(), refused.message())
}

fn status_of(e: &WriteError) -> ApiError {
    match e {
        WriteError::NotLeader { .. } => ApiError::unavailable("no leader yet; retry"),
        WriteError::Unavailable(m) => ApiError::unavailable(m),
        // The group did not commit in time (it may yet): only a retry with the caller's own
        // key is safe to repeat.
        WriteError::TimedOut { .. } => ApiError::unavailable(&e.to_string()),
        WriteError::TooLarge { .. } => ApiError::new(413, "TOO_LARGE", &e.to_string()),
    }
}

impl Node {
    /// Open storage, start the system group and every app group this node hosts.
    ///
    /// Everything the cluster shares or keeps across releases is keyed by
    /// `held` (K_c, `cluster_key::resolve`), not by this release's K_r.
    pub async fn start(config: Config, held: ClusterKey) -> eyre::Result<Arc<Self>> {
        let cluster_key = held.key;
        std::fs::create_dir_all(&config.data_dir)?;
        crate::api::clear_leftovers(&config.data_dir);
        remove_old_search_indexes(&config.data_dir);
        let receipt_key =
            crate::signing_key::load_or_create(&config.data_dir, &config.storage_key)?;
        let peer_transport = Arc::new(PeerTransport {
            node: Mutex::new(Weak::new()),
        });
        let engine = Engine::open(
            config.node_id,
            &config.data_dir,
            &cluster_key,
            Arc::clone(&peer_transport) as Arc<dyn Transport>,
            config.raft.clone(),
        )?;
        // Before anything that may refuse this start: with the key saved and no record, no later
        // start would found the cluster.
        if let Some(how) = held.founds {
            disk::Disk::of(&engine).put_node_meta(FOUNDING_ROW, &how)?;
        }
        // Before any group starts: a store older than mero-kms has seen
        // never serves (`rollback`).
        let checkpoints = match &config.rollback {
            Some(counter) => {
                crate::rollback::start(
                    &engine,
                    config.node_id,
                    Arc::clone(counter),
                    config.accept_rollback,
                )
                .await?
            }
            None => None,
        };
        let system = engine
            .start_group(
                SYSTEM_GROUP,
                SystemMachine::new(config.cluster.clone(), crate::system::shard::ShardId::Root),
            )
            .await?;
        let inflight = (config.max_inflight_requests > 0)
            .then(|| Arc::new(tokio::sync::Semaphore::new(config.max_inflight_requests)));
        let sealed = Arc::new(calimero_sealed::SealedTransport::generate(
            &calimero_sealed::SealedOptions {
                required: config.sealed_required,
                unsealed_paths: vec!["/attestation".into(), "/health".into()],
                handshakes_per_second: config.sealed_handshakes_per_second,
                peer_proof: Some(sealed_peer_proof(&cluster_key, &config.cluster)),
            },
        ));
        // Compiled components live in the node's data directory, which the host can
        // write: each artifact carries a MAC under a key derived from K_c, so only this
        // cluster's own compilations are ever loaded.
        let wasm = Arc::new(calimero_app_engine_wasmtime::WasmtimeEngine::new(
            config.data_dir.join("components"),
            &component::component_cache_key(&cluster_key),
        )?);
        wasm.observe_phases(Arc::new(|phase, took| {
            crate::metrics::run_phase(phase.into(), took);
        }));
        let compute_wasm = Arc::new(calimero_app_engine_wasmtime::WasmtimeEngine::for_compute()?);
        // A compute component's runs are timed by part as an app's are.
        compute_wasm.observe_phases(Arc::new(|phase, took| {
            crate::metrics::run_phase(phase.into(), took);
        }));
        let clock = Clock::new(config.clock_offset_ms);
        let quoter = crate::attest::Quoter::new(config.attestation);
        let http_timeout = SHARED_HTTP_TIMEOUT;
        // A test may give this node a shorter one (`testing::shared_http_timeout`).
        #[cfg(feature = "testing")]
        let http_timeout =
            crate::testing::shared_http_timeout_override(&config.data_dir).unwrap_or(http_timeout);
        let http = crate::peer_tls::peer_client(&config.tls_extra_roots)
            .timeout(http_timeout)
            .build()?;
        #[cfg(feature = "testing")]
        let quoter = quoter.for_node(&config.public_url);
        let compiler = crate::compile::Compiler::default();
        #[cfg(feature = "testing")]
        let compiler = compiler.for_node(&config.public_url);
        let sign_up_limit = crate::api::SignUpLimit::new(config.sign_ups_per_minute);
        let app_read_lease = config.app_read_lease;
        info!(lease = ?app_read_lease, own_clock_tsc = trusted_clock(&config.public_url), "app groups' read lease (None: auto)");
        let secret_ceilings = Arc::new(crate::secret_use::Ceilings::new(Arc::new(
            crate::secret_use::SystemLedger(Arc::clone(&system)),
        )));
        let differences = difference::Differences::load(&engine)?;
        let node = Arc::new(Self {
            cluster_secret: cluster_secret(&cluster_key, &config.cluster),
            cluster_identity: crate::backup::cluster_identity_key(&cluster_key)
                .verifying_key()
                .to_bytes(),
            cluster_key,
            key_releases: tokio::sync::Semaphore::new(crate::api::MAX_CONCURRENT_KEY_RELEASES),
            key_requests: tokio::sync::Semaphore::new(crate::api::MAX_HELD_KEY_REQUESTS),
            config,
            engine: Arc::clone(&engine),
            system,
            tenants: RwLock::new(HashMap::new()),
            sessions: RwLock::new(BTreeMap::new()),
            restoring_system: tokio::sync::Mutex::new(()),
            founding_warning: Mutex::new(Repeated::default()),
            registries_checked: Mutex::new(HashMap::new()),
            accounts_checked: Mutex::new(HashMap::new()),
            session_reads: (0..crate::system::shard::SESSION_SHARDS)
                .map(|_| ReadRounds::default())
                .collect(),
            tenant_reads: Mutex::default(),
            leader_indexes: read_index::LeaderIndexes::default(),
            org_leaders: org_read::OrgLeaders::default(),
            founding_seen: Mutex::default(),
            openings: Mutex::default(),
            unmeant_since: Mutex::default(),
            kept_tenants: Mutex::default(),
            backing_up: tokio::sync::Mutex::new(()),
            backup_asked: tokio::sync::Mutex::new(()),
            builds: crate::backup::build::Builds::default(),
            unkept_builds: Mutex::default(),
            backups_checked: Mutex::new(None),
            backup_files: backup_files::BackupFiles::default(),
            pieces: pieces::Pieces::default(),
            placing: tokio::sync::Mutex::new(()),
            inflight,
            apps: RwLock::new(HashMap::new()),
            engines: engines::Engines::new(wasm, compute_wasm),
            open_file_bytes: Arc::new(tokio::sync::Semaphore::new(component::MAX_OPEN_FILE_BYTES)),
            push_bytes: Arc::new(tokio::sync::Semaphore::new(component::MAX_PUSH_BYTES)),
            pending_file_bytes: Arc::new(tokio::sync::Semaphore::new(
                component::MAX_PENDING_FILE_BYTES,
            )),
            pinned_segments: Arc::default(),
            newly_listed: Arc::default(),
            placed: component::Placed::default(),
            late_replicas: component::LateReplicas::default(),
            segment_sweep: Mutex::default(),
            files_checks: Mutex::default(),
            check_turns: tokio::sync::Semaphore::new(restore_points::CHECKS_AT_ONCE),
            state_segments: Mutex::default(),
            kept_secrets: Mutex::default(),
            unneeded_secrets: Mutex::default(),
            uploads: component::Uploads::default(),
            blob_guards: Arc::default(),
            api_limits: crate::api::ApiLimits::new(sign_up_limit),
            #[cfg(feature = "testing")]
            probes: component::Probes::default(),
            clock,
            id_seqs: Mutex::new(HashMap::new()),
            ticking: Mutex::new(HashSet::new()),
            swept: Mutex::new(HashMap::new()),
            backups_written: crate::last_written::LastWritten::default(),
            peer_usage: Mutex::default(),
            xcall_retry: Mutex::new(HashMap::new()),
            delivery_retry: Mutex::new(HashMap::new()),
            actions_running: Mutex::new(crate::component::action::Runner::default()),
            action_retry: Mutex::new(HashMap::new()),
            actions_starting: Mutex::new(HashSet::new()),
            action_slots: Arc::new(tokio::sync::Semaphore::new(
                crate::component::action::MAX_ACTION_WORKERS,
            )),
            transport: sealed,
            receipt_key,
            recovery: recovery_disk::RecoveryWriter::default(),
            quoter,
            intervals: crate::attest::IntervalQuotes::default(),
            compiler,
            http,
            peers: peers::Peers::default(),
            challenges: Mutex::new(crate::api::Ceremonies::default()),
            event_streams: std::sync::Arc::default(),
            view_streams: Arc::new(crate::api::view_stream::streams()),
            export_streams: Arc::new(crate::api::view_stream::export_streams()),
            watches: crate::watch::Watches::default(),
            action_streams: Arc::default(),
            presence: crate::presence::Presence::default(),
            frontends: crate::app_host::FrontendCache::default(),
            consent: crate::consent_page::ConsentRequests::default(),
            account_requests: crate::account_page::AccountRequests::default(),
            account_grants: crate::account_page::ManageGrants::default(),
            joining: Mutex::default(),
            sign_ups_settling: Mutex::default(),
            copies_kept: Mutex::default(),
            left_groups: Mutex::default(),
            stored_groups: Mutex::new(engine.stored_groups()?),
            moving: Mutex::default(),
            moves_seen: Mutex::default(),
            upgrading: Mutex::default(),
            seeding: restore::Seeding::default(),
            api_key_turns: Mutex::default(),
            members_turn: Arc::default(),
            removed_at: std::sync::atomic::AtomicU64::new(0),
            asked_removed: Arc::default(),
            cluster_version: Mutex::default(),
            auto_updates: auto_updates::AutoUpdates::default(),
            peer_runtimes: Mutex::default(),
            jobs: job::JobNodes::default(),
            compute: component::ComputeState::default(),
            runs_kick: Arc::new(tokio::sync::Notify::new()),
            sys_reads: ReadRounds::default(),
            refusal_rounds: PacedRounds::default(),
            app_read_lease,
            clock_sources: Mutex::default(),
            lease_blockers: Mutex::default(),
            app_reads: Mutex::default(),
            newest_reads: Mutex::default(),
            sys_rounds: std::sync::atomic::AtomicU64::new(0),
            sys_checks: std::sync::atomic::AtomicU64::new(0),
            app_read_rounds: std::sync::atomic::AtomicU64::new(0),
            replica_strong_views: std::sync::atomic::AtomicU64::new(0),
            conflicts: std::sync::atomic::AtomicU64::new(0),
            segments_missing: std::sync::atomic::AtomicU64::new(0),
            differences,
            usage: Usage::default(),
            outbound_audit: Arc::default(),
            secret_ceilings,
            starting: tokio::sync::Mutex::new(()),
            stopping: tokio_util::sync::CancellationToken::new(),
            groups_stopped: tokio_util::sync::CancellationToken::new(),
            this: Mutex::new(Weak::new()),
            checkpoints,
        });
        *peer_transport.node.lock().map_err(|e| eyre::eyre!("{e}"))? = Arc::downgrade(&node);
        *node.this.lock().map_err(|e| eyre::eyre!("{e}"))? = Arc::downgrade(&node);

        let weak = Arc::downgrade(&node);
        engine.set_group_factory(move |gid| {
            let weak = weak.clone();
            Box::pin(async move {
                match weak.upgrade() {
                    Some(n) => n.start_app_group_if_replica(gid).await,
                    None => false,
                }
            })
        });

        let formed = node.system.raft().is_initialized().await?;
        let founds = if formed { None } else { node.founds(&held)? };
        if let Some(how) = founds {
            // Founding the cluster again, the founder forms the system group
            // alone and seeds it (`restore::refound`); the other nodes join as
            // registered learners, as added nodes do.
            let mut voters = node.config.peers.clone();
            if how != Founding::New {
                voters.retain(|id, _| *id == node.config.node_id);
            }
            #[cfg(feature = "testing")]
            crate::testing::founding_reached(&node.config.data_dir, "noted").await?;
            node.system.initialize(voters).await?;
        }
        Ok(node)
    }

    /// How this start founds a cluster, on a node whose system group is not formed; `None`: it
    /// joins one.
    fn founds(&self, held: &ClusterKey) -> eyre::Result<Option<Founding>> {
        let c = &self.config;
        match self.founding() {
            // It made its key and gave it to no node: there is no cluster on it to join.
            Ok(Some(how @ (Founding::New | Founding::Recovering))) => {
                let as_before = c.bootstrap
                    && c.restore_from.is_none()
                    && c.recover_from.is_some() == (how == Founding::Recovering);
                eyre::ensure!(
                    as_before,
                    "{} is that of a founder whose system group is not formed yet: start this node \
                     with --bootstrap again and the options it had, or on an empty data directory",
                    c.data_dir.display()
                );
                Ok(Some(how))
            }
            _ if c.bootstrap => held.how_it_founds(&c.data_dir).map(Some),
            // Its key is from backups, so its cluster may run already: this node founds none.
            Ok(Some(_)) => {
                self.founded()?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// K_c: the key the cluster's data, backups included, is sealed under.
    #[must_use]
    pub const fn cluster_key(&self) -> &[u8; 32] {
        &self.cluster_key
    }

    /// Read the system state as applied here.
    pub fn sys<R>(&self, f: impl FnOnce(&SystemState) -> R) -> R {
        self.system_shard(&crate::system::shard::ShardId::Root)
            .read_local(|m, _| f(&m.state))
    }

    /// [`Node::sys`] with the machine, for what it derives from the state
    /// (`SystemMachine::app_of_group`, `apps_on`, `group_may_hold`).
    pub fn sys_machine<R>(&self, f: impl FnOnce(&SystemMachine) -> R) -> R {
        self.system_shard(&crate::system::shard::ShardId::Root)
            .read_local(|m, _| f(m))
    }

    /// Whether this node holds organization `org`'s own record: it hosts the tenant group
    /// and the group is seeded. Otherwise [`Node::sys_org`] reads root's mirror, whose
    /// metadata is a same-size placeholder (`tenant_sync::root_view`), never served.
    #[must_use]
    pub(crate) fn tenant_holds(&self, org: &str) -> bool {
        !self.told_to_read_remotely(org)
            && self
                .hosted_tenant(org)
                .is_some_and(|g| g.read_local(|m, _| m.state.orgs.records.contains_key(org)))
    }

    /// Read the system state that holds organization `org`'s own data: its
    /// tenant group, or root for an organization root no longer has. The reader a request or a
    /// page uses to look up an org's members, teams, metadata or settings, so it
    /// follows the org to its shard without every caller knowing where it lives.
    /// A node that is a system voter hosts every tenant group, so this reads
    /// locally; a node that does not host it falls back to root
    /// (`Node::system_shard`) until forwarding lands.
    pub fn sys_org<R>(&self, org: &str, f: impl FnOnce(&SystemState) -> R) -> R {
        // An organization root no longer has (deleted) is read from root, where
        // it is gone, whatever its tenant group still holds.
        if self.sys(|s| s.tenant_groups.contains_key(org)) {
            // A tenant this node does not host, or has not seeded yet (an
            // organization made a moment ago), is read through root's mirror of
            // it: for a new organization, the record `CreateOrg` wrote.
            if let Some(g) = self
                .hosted_tenant(org)
                .filter(|_| !self.told_to_read_remotely(org))
                .filter(|g| g.read_local(|m, _| m.state.orgs.records.contains_key(org)))
            {
                return g.read_local(|m, _| f(&m.state));
            }
        }
        self.sys(f)
    }

    /// Wait until this node hosts organization `org`'s tenant group and its
    /// applied state holds the org (the node's reconcile forms and seeds it once
    /// `CreateOrg` commits on root), so a command routed to it finds it. Gives up
    /// at `deadline`; the write then falls back to the root group and the caller
    /// surfaces its refusal, as a system write that never found a leader does.
    /// `false`: root names no such organization here, and this node could not catch up with it.
    pub(crate) async fn await_tenant_ready(
        &self,
        org: &crate::types::OrgId,
        deadline: tokio::time::Instant,
    ) -> bool {
        // An organization root's directory does not name, once caught up, has no tenant group to
        // wait for: the command is refused as it stands, at once rather than after the deadline.
        if !self.sys(|s| s.orgs.records.contains_key(org)) {
            let caught_up = self.sys_fresh().await;
            if !self.sys(|s| s.orgs.records.contains_key(org)) {
                return caught_up;
            }
        }
        loop {
            let ready = self
                .tenants
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(org)
                .is_some_and(|g| g.read_local(|m, _| m.state.orgs.records.contains_key(org)));
            if ready || tokio::time::Instant::now() >= deadline {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Organization `org`'s record, read from the shard that owns it
    /// ([`Node::sys_org`]). The membership methods on [`SystemState`] take the
    /// org this returns, so they read an app's organization from its tenant
    /// group while reading the fleet, packages and guest records from root —
    /// the cross-shard access read the sharded control plane performs.
    #[must_use]
    pub fn org_of(&self, org: &str) -> Option<crate::types::Org> {
        // The tenant group is authoritative for the whole record (root mirrors
        // it, `system::tenant_sync`).
        self.sys_org(org, |s| s.orgs.records.get(org).cloned())
    }

    /// The standing of `accounts` in organization `org`
    /// (`types::Org::standing_of`), read from the organization's own shard, for
    /// a governance command that applies on the root group to carry
    /// (`SystemState::org_judged`;
    /// <https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    /// `503` when it cannot be read as of now: apply trusts what the command carries.
    pub(crate) async fn standing(
        &self,
        org: &str,
        accounts: &[&str],
    ) -> Result<Option<Box<crate::types::Org>>, ApiError> {
        let cut = |o: &crate::types::Org| o.standing_of(accounts.iter().copied());
        let (standing, _) = self.org_as_of_now(org, accounts, true, cut).await?;
        Ok(standing)
    }

    /// What `cut` keeps of organization `org`, which may hold only `accounts` of its rosters
    /// ([`Self::standing`]). `waits`: for a leader its group does not have yet.
    async fn org_as_of_now(
        &self,
        org: &str,
        accounts: &[&str],
        waits: bool,
        cut: impl Fn(&crate::types::Org) -> crate::types::Org,
    ) -> Result<(Option<Box<crate::types::Org>>, bool), ApiError> {
        #[cfg(feature = "testing")]
        if self
            .probes
            .standings_lag
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(not_caught_up());
        }
        // A node that holds no copy of the organization asks its tenant group's leader, which
        // answers as of a round begun after the request arrived (`node/org_read.rs`), never
        // root's mirror.
        self.await_org_placed(org).await;
        if self.reads_org_remotely(org) {
            let wait = CatchUp::on(self.tenant_group_of(org));
            let answered = self.org_from_leader(org, accounts, waits).await;
            require_caught_up(wait.ended(answered.is_some()))?;
            #[cfg(feature = "testing")]
            self.confirmed_held().await;
            return Ok((answered.flatten().map(|o| Box::new(cut(&o))), true));
        }
        // As of a round of the organization's tenant group: a demotion committed there
        // before the request is in the standing the command carries.
        require_caught_up(self.org_fresh(org).await)?;
        Ok((self.own_copy_of(org, |o| Box::new(cut(o)))?, false))
    }

    /// [`Node::standing`] of `account`, and on `teams`, for a command that carries one only once
    /// every node applies it ([`Feature::CarriedStandings`]): none before.
    /// `404` for an organization that is gone, which root's copy may still hold.
    pub(crate) async fn carried_standing(
        &self,
        org: &str,
        account: &str,
        teams: &[&crate::types::TeamId],
    ) -> Result<Option<Box<crate::types::Org>>, ApiError> {
        if self.feature_logged(Feature::CarriedStandings) {
            let cut =
                |o: &crate::types::Org| o.standing_on(account, teams.iter().map(|t| t.as_str()));
            let (standing, _) = self.org_as_of_now(org, &[account], true, cut).await?;
            let gone = || ApiError::not_found("no such organization");
            standing.map(Some).ok_or_else(gone)
        } else {
            Ok(None)
        }
    }

    /// Read with the root system state and organization `org` together: `f`
    /// takes the root state (fleet, packages, the account directory, the app
    /// directory) and the organization record from its own shard (its tenant
    /// group once the control plane is sharded). This is the cross-shard access
    /// read — an authorization or detail check that judges an org's membership
    /// or teams against root-held records reads both here, instead of a single
    /// `sys` that finds the org missing from root once its area has moved off it
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    pub(crate) fn sys_with_org<R>(
        &self,
        org: &str,
        f: impl FnOnce(&SystemState, Option<&crate::types::Org>) -> R,
    ) -> R {
        let owned = self.org_of(org);
        self.sys(|s| f(s, owned.as_ref()))
    }

    /// The standing of `accounts` (`types::Org::standing_of`) in every
    /// organization the deployment rules may judge them in — the cluster's owner,
    /// deployment `deployment`'s owner and the owner it is offered to (whose
    /// offerer is judged too), each of `also`, and every organization holding a
    /// deployer grant — each read from its own shard, for a deployment command
    /// to carry to root and for the gates to read through the `_with` readers
    /// (`SystemState::judged_orgs`;
    /// <https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    pub(crate) async fn deployment_standings(
        &self,
        accounts: &[&str],
        deployment: Option<&str>,
        also: &[&crate::system::Deployer],
    ) -> Result<Vec<crate::types::Org>, ApiError> {
        use crate::system::Deployer;
        let (orgs, offerer) = self.sys(|s| {
            let mut owners: Vec<Deployer> = also.iter().map(|d| (*d).clone()).collect();
            owners.extend(s.deployments.cluster_owner.clone());
            let mut offerer = None;
            if let Some(d) = deployment.and_then(|id| s.deployments.records.get(id)) {
                owners.push(d.owner.clone());
                if let Some(t) = &d.transfer {
                    owners.push(t.to.clone());
                    offerer = Some(t.offered_by.clone());
                }
            }
            owners.extend(
                s.deployments
                    .deployers
                    .keys()
                    .filter_map(|k| Deployer::from_key(k)),
            );
            let orgs: std::collections::BTreeSet<crate::types::OrgId> = owners
                .into_iter()
                .filter_map(|d| match d {
                    Deployer::Org(o) => Some(o),
                    Deployer::Account(_) => None,
                })
                .collect();
            (orgs, offerer)
        });
        let judged: Vec<&str> = accounts.iter().copied().chain(offerer.as_deref()).collect();
        let standings =
            futures_util::future::try_join_all(orgs.iter().map(|o| self.standing(o, &judged)))
                .await?;
        Ok(standings.into_iter().flatten().map(|b| *b).collect())
    }

    /// The organizations a release serves, each read from its own shard (its
    /// tenant group), as the `extra` map the release-visibility `*_with` readers
    /// take. A private release is visible to a member of an organization it
    /// serves, and that membership lives in the organization's tenant group once
    /// the control plane is sharded, so the node fans those organizations out
    /// here rather than reading stale membership from root
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    pub(crate) fn release_org_view(
        &self,
        package: &str,
    ) -> BTreeMap<crate::types::OrgId, crate::types::Org> {
        self.sys(|s| s.release_serving_orgs(package))
            .into_iter()
            .filter_map(|o| self.org_of(&o).map(|org| (o, org)))
            .collect()
    }

    /// Whether `who` may use a release of `package` ([`SystemState::package_used`]),
    /// the serving organizations read fresh from their shards. `frontend`: a
    /// session bound to the package's frontend.
    #[must_use]
    pub fn package_used_fresh(&self, package: &str, who: &str, frontend: bool) -> bool {
        let extra = self.release_org_view(package);
        self.sys(|s| s.package_used_with(package, who, frontend, &extra))
    }

    /// Whether `who` may use `releases` of `package` as of now: of the organizations they serve,
    /// those root's mirror has `who` in are asked ([`Node::standing`]), one that is gone or has
    /// `who` no more granting nothing. `503` when the others do not settle it and one did not
    /// answer.
    pub(crate) async fn package_used_now(
        &self,
        package: &str,
        releases: Releases<'_>,
        who: &str,
    ) -> Result<bool, ApiError> {
        let mut orgs: BTreeMap<crate::types::OrgId, crate::types::Org> = self.sys(|s| {
            let serves = match releases {
                Releases::Named(v) => (s.packages.records.get(package))
                    .and_then(|p| p.versions.get(v))
                    .map_or_else(Default::default, |v| v.orgs.clone()),
                Releases::Any | Releases::Shown => s.release_serving_orgs(package),
            };
            let of = |o| s.orgs.records.get(o).filter(|o| o.role(who).is_some());
            let asked = serves.iter().filter_map(of);
            asked
                .map(|o| (o.org_id.clone(), o.standing_of([])))
                .collect()
        });
        let used = |orgs: &_| {
            self.sys(|s| match releases {
                Releases::Any => s.package_used_with(package, who, false, orgs),
                Releases::Named(v) => (s.packages.records.get(package))
                    .and_then(|p| p.versions.get(v))
                    .is_some_and(|v| s.sees_release_from_with(v, who, false, orgs)),
                Releases::Shown => {
                    let mut shown = s.releases_used(package, who, false).peekable();
                    shown.peek().is_some()
                        && shown.all(|v| s.sees_release_from_with(v, who, false, orgs))
                }
            })
        };
        if used(&orgs) {
            return Ok(true);
        }
        let accounts = &[who];
        let asked = orgs.keys().cloned().collect::<Vec<_>>().into_iter();
        let mut answers: futures_util::stream::FuturesUnordered<_> = asked
            .map(|org| async move {
                let now = self.standing(&org, accounts).await;
                (org, now)
            })
            .collect();
        let mut behind = None;
        while let Some((org, now)) = futures_util::StreamExt::next(&mut answers).await {
            match now {
                Ok(Some(now)) => {
                    let _stale = orgs.insert(org, *now);
                    if used(&orgs) {
                        return Ok(true);
                    }
                }
                Ok(None) => {}
                Err(e) => behind = Some(e),
            }
        }
        behind.map_or(Ok(false), Err)
    }

    /// App `app_id`'s record and its organization as `accounts` see it, both as of a round of the
    /// organization's group begun after the call: from this node's copy, or from the group's
    /// leader where this node holds none. `503` when neither can say.
    pub(crate) async fn app_now(
        &self,
        app_id: &str,
        accounts: &[&str],
    ) -> Result<(AppRecord, Option<Box<crate::types::Org>>), ApiError> {
        self.app_now_asking(app_id, accounts, None, &mut None).await
    }

    /// [`Node::app_now`], leaving in `asked` the organization whose answer it ended waiting for:
    /// none once each had answered, untouched where root itself did not. For upgrade run `run`,
    /// which comes back to an app and so waits for no group's first leader, an app it upgraded
    /// already is refused ([`run_upgraded`]).
    pub(crate) async fn app_now_asking(
        &self,
        app_id: &str,
        accounts: &[&str],
        run: Option<&str>,
        asked: &mut Option<crate::types::OrgId>,
    ) -> Result<(AppRecord, Option<Box<crate::types::Org>>), ApiError> {
        let waits = run.is_none();
        require_caught_up(self.sys_fresh().await)?;
        let mut org = self.app(app_id).await?.org;
        loop {
            *asked = Some(org.clone());
            let seen = |o: &crate::types::Org| o.as_seen_by(accounts.iter().copied());
            let (judged, remotely) = self.org_as_of_now(&org, accounts, waits, seen).await?;
            let (app, upgraded) = if remotely {
                let answer = self.app_from_leader(&org, app_id, run).await;
                let (answer, upgraded) = answer.ok_or_else(behind)?;
                *asked = None;
                let app = match answer {
                    Some(app) => app,
                    // Gone from there, which root's mirror does not show yet.
                    None if self.feature_logged(Feature::CarriedStandings) => return Err(behind()),
                    // The leader named none: root's mirror answers.
                    None => self.app(app_id).await?,
                };
                (app, upgraded)
            } else {
                *asked = None;
                if self.left_unseen(app_id) {
                    return Err(behind());
                }
                let by_run = |s: &SystemState| run.is_some_and(|r| s.run_upgraded(r, app_id));
                let upgraded = self.sys_org(&org, by_run);
                (self.app(app_id).await?, upgraded)
            };
            if upgraded {
                return Err(run_upgraded());
            }
            if app.org == org {
                return Ok((app, judged));
            }
            // Moved meanwhile: the organization it is in now is asked.
            org = app.org;
        }
    }

    /// The organizations a deployment's serve check reads — its owner
    /// organization and every organization its offered releases serve — each
    /// read from its own shard (its tenant group), as the `extra` map
    /// [`SystemState::offer_serves_with`] takes. A deployment spans many
    /// customer organizations, so the node fans them out here
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    pub(crate) fn deployment_serve_view(
        &self,
        id: &str,
    ) -> BTreeMap<crate::types::OrgId, crate::types::Org> {
        let orgs: std::collections::BTreeSet<crate::types::OrgId> = self.sys(|s| {
            let Some(d) = s.deployments.records.get(id) else {
                return std::collections::BTreeSet::new();
            };
            let mut set = std::collections::BTreeSet::new();
            if let crate::system::Deployer::Org(o) = &d.owner {
                set.insert(o.clone());
            }
            for offer in d.apps.values() {
                if let Some(r) = s.offered_release(offer) {
                    set.extend(r.orgs.iter().cloned());
                }
            }
            set
        });
        orgs.into_iter()
            .filter_map(|o| self.org_of(&o).map(|org| (o, org)))
            .collect()
    }

    /// [`SystemState::sees_release`] with the organizations the release serves
    /// read fresh from their shards.
    #[must_use]
    pub fn sees_release_fresh(&self, v: &crate::system::PackageVersion, who: &str) -> bool {
        let extra: BTreeMap<crate::types::OrgId, crate::types::Org> = v
            .orgs
            .iter()
            .filter_map(|o| self.org_of(o).map(|org| (o.clone(), org)))
            .collect();
        self.sys(|s| s.sees_release_with(v, who, &extra))
    }

    /// Whether `who` may use `package@version` ([`SystemState::release_used`]),
    /// the serving organizations read fresh from their shards.
    #[must_use]
    pub fn release_used_fresh(&self, package: &str, version: &str, who: &str) -> bool {
        let extra = self.release_org_view(package);
        self.sys(|s| {
            s.packages
                .records
                .get(package)
                .and_then(|p| p.versions.get(version))
                .is_some_and(|v| s.sees_release_with(v, who, &extra))
        })
    }

    /// Whether `who` is a member of `org`, read from the organization's own shard
    /// (its tenant group).
    #[must_use]
    pub fn member_of_fresh(&self, org: &str, who: &str) -> bool {
        self.org_of(org)
            .and_then(|o| o.role(who))
            .is_some_and(|r| r >= crate::types::OrgRole::Member)
    }

    /// The system Raft group that serves a shard ([`crate::system::shard`]): the
    /// root group for [`ShardId::Root`] (today also the single system group), or
    /// an organization's tenant group once one exists. Until tenant groups are
    /// created the map is empty and every shard resolves to the root group, so
    /// routing through this is behaviour-preserving; it is the tenant-sharding
    /// backbone (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    pub(crate) fn system_shard(
        &self,
        shard: &crate::system::shard::ShardId,
    ) -> Arc<Group<SystemMachine>> {
        use crate::system::shard::ShardId;
        match shard {
            ShardId::Root => Arc::clone(&self.system),
            ShardId::Tenant(org) => self
                .tenants
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(org)
                .map_or_else(|| Arc::clone(&self.system), Arc::clone),
            ShardId::Session(k) => self
                .hosted_session(*k)
                .unwrap_or_else(|| Arc::clone(&self.system)),
        }
    }

    /// The group on this node that takes a command of `shard`; `None` for a session's while its
    /// group is not open here: root's, which is read in its place, would refuse it for good.
    pub(crate) fn writes_to(
        &self,
        shard: &crate::system::shard::ShardId,
    ) -> Option<Arc<Group<SystemMachine>>> {
        let closed = matches!(shard, crate::system::shard::ShardId::Session(k)
            if self.hosted_session(*k).is_none());
        (!closed || !self.in_system_group()).then(|| self.system_shard(shard))
    }

    /// The session group session `session` lives in, when this node hosts it;
    /// `None`: read root's copy.
    pub(crate) fn session_home(&self, session: &str) -> Option<Arc<Group<SystemMachine>>> {
        self.hosted_session(crate::system::shard::session_shard(session))
    }

    /// Read the state that holds session `session` (its session group when
    /// sessions shard, else root).
    pub(crate) fn session_sys<R>(&self, session: &str, f: impl FnOnce(&SystemState) -> R) -> R {
        match self.session_home(session) {
            Some(g) => g.read_local(|m, _| f(&m.state)),
            None => self.sys(f),
        }
    }

    /// Read the state that holds the session refresh token `token` names
    /// (`shard::refresh_shard`; root for an unsharded token).
    pub fn refresh_sys<R>(&self, token: &str, f: impl FnOnce(&SystemState) -> R) -> R {
        let group = crate::system::shard::refresh_shard(token).and_then(|k| self.hosted_session(k));
        match group {
            Some(g) => g.read_local(|m, _| f(&m.state)),
            None => self.sys(f),
        }
    }

    /// Bring the state holding refresh token `token`'s session up to its
    /// group's committed state ([`Node::sys_fresh`] for root), by a round of
    /// its own, never a leased one: it is asked when the token is not found
    /// here, and a leased index can predate the exchange that issued it (this
    /// client's previous refresh, a moment ago), which would call it unknown.
    pub(crate) async fn refresh_fresh(&self, token: &str) -> bool {
        match crate::system::shard::refresh_shard(token) {
            Some(k) => {
                let by = tokio::time::Instant::now() + self.config.read_wait;
                CatchUp::on_session(k).ended(self.session_group_opens(k, by).await)
                    && self.session_group_fresh_with(k, Duration::ZERO).await
            }
            None => self.sys_fresh_with(Duration::ZERO).await.1,
        }
    }

    /// Bring root and every session group this node hosts up to its committed
    /// state (leased rounds, as every freshness call): what an account's session
    /// list reads. `false` when any could not be reached.
    pub(crate) async fn sessions_fresh(&self) -> bool {
        let groups: Vec<u32> = self
            .hosted_sessions_by_shard()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        let (root, sessions) = tokio::join!(
            self.sys_fresh(),
            futures_util::future::join_all(groups.into_iter().map(|k| self.session_group_fresh(k))),
        );
        root && sessions.into_iter().all(|fresh| fresh)
    }

    /// Bring session `session`'s state up to its group's committed state
    /// ([`Node::sys_fresh`] for root).
    pub(crate) async fn session_fresh(&self, session: &str) -> bool {
        self.session_group_fresh(crate::system::shard::session_shard(session))
            .await
    }

    /// A read-index round on session group `k`: its leader's applied index
    /// once it confirmed it leads (asked of the leader when this node is not
    /// it), applied here; reused within the lease only inside an access check
    /// ([`Node::leased`]).
    async fn session_group_fresh(&self, k: u32) -> bool {
        self.session_group_fresh_with(k, access_lease()).await
    }

    /// [`Node::session_group_fresh`] with a read-index lease of `lease` (zero:
    /// a round of its own).
    async fn session_group_fresh_with(&self, k: u32, lease: Duration) -> bool {
        let wait = CatchUp::on_session(k);
        // A system voter that has not opened the group since it started (its
        // reconcile has not run yet) opens it now, as a write does.
        self.host_session_by(k, tokio::time::Instant::now() + self.catch_up_wait())
            .await;
        let Some(g) = self.hosted_session(k) else {
            return false;
        };
        let Some(rounds) = self.session_reads.get(k as usize) else {
            return false;
        };
        // A replica that knows no leader yet (this node just restarted, or the
        // group is electing) tries again until its wait is over, as root's rounds do
        // (`Node::sys_caught_up`): answering "behind" at once fails a refresh
        // the group could serve a moment later.
        let deadline = tokio::time::Instant::now() + self.catch_up_wait();
        loop {
            let read = self.index_of_leader(&g, read_index::IndexOf::Session { shard: k });
            let index = rounds.round(lease, Box::pin(read)).await;
            if let Some(i) = index {
                return wait.ended(g.wait_applied(i, self.catch_up_wait()).await);
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(SYS_FRESH_RETRY).await;
        }
    }

    /// This node's applied index of organization `org`'s tenant group, once it confirmed it
    /// leads that group: what `internal/tenant/index` answers a peer, from a round shared
    /// with the others asking at the same moment ([`led_read_index`]).
    pub(crate) async fn tenant_read_index(&self, org: &str) -> Result<u64, WriteError> {
        let g = self
            .hosted_tenant(org)
            .ok_or_else(|| WriteError::Unavailable("no such tenant group here".into()))?;
        led_read_index(&g, &self.tenant_round(org)).await
    }

    /// This node's applied index of session group `k`, once it confirmed it leads that
    /// group: what `internal/session/index` answers a peer, from a round shared with the
    /// others asking at the same moment ([`led_read_index`]).
    pub(crate) async fn session_read_index(&self, k: u32) -> Result<u64, WriteError> {
        let (Some(g), Some(rounds)) = (self.hosted_session(k), self.session_reads.get(k as usize))
        else {
            return Err(WriteError::Unavailable("no such session group here".into()));
        };
        led_read_index(&g, rounds).await
    }

    /// This node's applied index of the root system group, once it confirmed it leads it:
    /// what `internal/system/index` answers a peer, from a round shared with this node's
    /// own access checks and the other peers asking at the same moment ([`led_read_index`]).
    pub(crate) async fn system_read_index(&self) -> Result<u64, WriteError> {
        led_read_index(&self.system, &self.sys_reads).await
    }

    /// The read-index rounds of organization `org`'s tenant group on this node.
    fn tenant_round(&self, org: &str) -> Arc<ReadRounds> {
        Arc::clone(
            self.tenant_reads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(org.to_owned())
                .or_default(),
        )
    }

    /// Test hook: this node reports to root what it holds of organization `org`'s tenant group,
    /// as after any write of it.
    #[cfg(feature = "testing")]
    pub async fn report_org(&self, org: &str) {
        self.remirror(org).await;
    }

    /// Test hook: the read-index rounds this node began on organization `org`'s tenant group.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn tenant_rounds(&self, org: &str) -> u64 {
        let begun = &self.tenant_round(org).begun;
        begun.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A read-index round on organization `org`'s tenant group: its leader's applied index once
    /// it confirmed it leads (asked of the leader when this node is not it), applied here.
    /// `false` when this node holds no such group or could not catch up within `read_wait`.
    pub(crate) async fn tenant_group_fresh(&self, org: &str) -> bool {
        self.tenant_fresh_with(org, Duration::ZERO).await == Some(true)
    }

    /// Organization `org`'s own state, fresh for an access check or a standing a command
    /// carries: once this node applied a read index of the org's tenant group, taken in a
    /// round begun after the call (shared with the callers that arrive together, and
    /// reused within the lease only inside an access check, [`Node::leased`]), so a removal or demotion
    /// committed there before the request holds. Root's round (`Node::sys_fresh`) does not
    /// cover it: the organization's members, roles and teams live in its tenant group
    /// ([Access is judged fresh](https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh)).
    /// True at once for an organization root names no tenant group for (root holds it).
    /// Regression: `a_member_removed_from_the_org_does_not_reach_its_app_on_a_follower_behind`.
    pub(crate) async fn org_fresh(&self, org: &str) -> bool {
        self.org_fresh_with(org, access_lease()).await
    }

    /// [`Node::org_fresh`] with a read-index lease of `lease` (zero: a round begun after the
    /// call).
    async fn org_fresh_with(&self, org: &str, lease: Duration) -> bool {
        let wait = CatchUp::on(self.tenant_group_of(org));
        let caught_up = wait.ended(self.org_caught_up(org, lease).await);
        #[cfg(feature = "testing")]
        self.confirmed_held().await;
        caught_up
    }

    fn tenant_group_of(&self, org: &str) -> Option<GroupId> {
        self.sys(|s| s.tenant_groups.get(org).copied())
    }

    /// [`Node::org_fresh_with`], its failure not counted.
    async fn org_caught_up(&self, org: &str, lease: Duration) -> bool {
        if !self.sys(|s| s.tenant_groups.contains_key(org)) {
            return true;
        }
        self.await_org_placed(org).await;
        // An organization this node holds no copy of is never read fresh here: a request about
        // it is relayed to a node that holds it (`api/relay.rs`), and one that reaches this is
        // a route that does not relay yet, refused rather than judged on root's mirror.
        if self.reads_org_remotely(org) {
            tracing::warn!(target: "calimero::org_read", "fresh read of an organization this node holds no copy of");
            self.note_fresh_without_copy();
            return false;
        }
        // A tenant this node does not host or has not seeded yet (an organization made a
        // moment ago) is hosted and waited for now, as a write does, so the read is the
        // tenant's and not root's mirror of it (`Node::tenant_holds`).
        if !self.tenant_holds(org) {
            let deadline = tokio::time::Instant::now() + self.catch_up_wait();
            let _known = self.await_tenant_ready(&org.to_owned(), deadline).await;
        }
        let caught_up = self.tenant_fresh_with(org, lease).await == Some(true);
        // Its caller reads the copy next: that stays the one that answers for `read_wait`.
        if let Some(g) = self.hosted_tenant_copy(org).filter(|_| caught_up) {
            g.count_leaderless_anew();
        }
        // A new group gets its record from its first leader: awaited, as the caller reads it next.
        if caught_up && !self.tenant_holds(org) {
            let deadline = tokio::time::Instant::now() + self.catch_up_wait();
            let _known = self.await_tenant_ready(&org.to_owned(), deadline).await;
        }
        caught_up
    }

    /// Root, and organization `org`'s tenant group when given, as of rounds begun after the
    /// call (no lease), or `503`: for a decision that fails open on a replica that lags (an
    /// organization it lacks reads as unrestricted) and must not rest on an older round.
    pub(crate) async fn require_fresh(&self, org: Option<&str>) -> Result<(), ApiError> {
        let root = self.sys_fresh_with(Duration::ZERO).await.1;
        let tenant = match org {
            Some(org) => self.org_fresh_with(org, Duration::ZERO).await,
            None => true,
        };

        require_caught_up(root && tenant)
    }

    /// [`Node::sys_fresh_from`] and [`Node::org_fresh`] together: a request about
    /// organization `org` judged on root and on the organization's tenant group, both as of
    /// rounds begun after it arrived.
    pub(crate) async fn org_fresh_from(&self, index: Option<u64>, org: &str) -> bool {
        let (root, tenant) = tokio::join!(self.sys_fresh_from(index), self.org_fresh(org));
        // The caller reads this node's copy next.
        root && tenant && !self.reads_org_remotely(org)
    }

    /// How far this node applied organization `org`, for another replica to catch up to
    /// ([`Node::caught_up_for`]); `None` when it holds no copy of its own.
    pub(crate) fn org_index(&self, org: &str) -> Option<OrgIndex> {
        let g = self.hosted_tenant(org).filter(|_| self.tenant_holds(org))?;
        Some(OrgIndex {
            group: g.id(),
            index: g.applied(),
        })
    }

    /// `req` on `app`, which this node caught up for just now: its leader waits to be as far, with
    /// no round of its own.
    pub(crate) fn as_far_as_here(&self, app: &AppRecord, req: CallRequest) -> CallRequest {
        CallRequest {
            sys_index: Some(self.system.applied()),
            org_index: self.org_index(&app.org),
            ..req
        }
    }

    /// [`Node::org_index`] of the organization app `app_id` is in.
    pub(crate) fn org_index_of_app(&self, app_id: &str) -> Option<OrgIndex> {
        let org = self.sys(|s| s.apps.records.get(app_id).map(|a| a.org.clone()))?;
        self.org_index(&org)
    }

    /// Whether this replica may run `app_id`, which reads and is judged on its organization: it
    /// applied root and the organization as far as the node that sent the request had
    /// (`sys_index`, `org_index`), or as far as a round of its own where the request names none,
    /// within `read_wait`.
    pub(crate) async fn caught_up_for(
        &self,
        app_id: &str,
        sys_index: Option<u64>,
        org_index: Option<OrgIndex>,
    ) -> bool {
        self.caught_up_on(app_id, sys_index, org_index).await.0
    }

    /// [`Node::caught_up_for`], and the organization it waited for last: the app may move again
    /// once this answered.
    pub(crate) async fn caught_up_on(
        &self,
        app_id: &str,
        sys_index: Option<u64>,
        org_index: Option<OrgIndex>,
    ) -> (bool, Option<crate::types::OrgId>) {
        let org_now = || self.app_here(app_id).map(|a| a.org);
        let wait = async {
            let root = match sys_index {
                Some(_) => self.sys_fresh_from(sys_index).await,
                None => self.sys_caught_up().await,
            };
            // Read after root's wait: the organization the app is in now.
            let mut org = org_now().filter(|_| root);
            let mut last = None;
            while let Some(waited) = org {
                let wait = CatchUp::on(self.tenant_group_of(&waited));
                let caught_up = match (org_index, self.hosted_tenant(&waited)) {
                    (Some(at), Some(g)) if g.id() == at.group => {
                        g.wait_applied(at.index, self.config.read_wait).await
                    }
                    // While a replica moves here its organization may not be held yet: no route's
                    // mistake, so neither warned about nor counted as one.
                    _ if self.reads_org_remotely(&waited) => false,
                    _ => self.org_caught_up(&waited, Duration::ZERO).await,
                };
                if !wait.ended(caught_up) {
                    return (false, None);
                }
                // Moved during the wait: the new organization is waited for too.
                org = org_now().filter(|now| *now != waited);
                last = Some(waited);
            }
            (root && !self.left_unseen(app_id), last)
        };
        tokio::time::timeout(self.config.read_wait, wait)
            .await
            .unwrap_or((false, None))
    }

    /// Whether a credential is judged on a leased round now, outside any access check: its
    /// round may predate the request ([`Node::leased`]).
    pub(crate) fn leases_credentials(&self) -> bool {
        !self.config.sys_read_lease.is_zero() && ACCESS_LEASE.try_with(|_| ()).is_err()
    }

    /// [`Node::tenant_group_fresh`] with a read-index lease of `lease` (zero: a round begun
    /// after the call): whether this node caught up with the group's leader, `None` when no
    /// leader answered, this node does not host the group or its own copy is stopped.
    async fn tenant_fresh_with(&self, org: &str, lease: Duration) -> Option<bool> {
        let g = self.hosted_tenant(org)?;
        let rounds = self.tenant_round(org);
        let deadline = tokio::time::Instant::now() + self.catch_up_wait();
        loop {
            let of = read_index::IndexOf::Tenant {
                org: org.to_owned(),
            };
            let read = self.index_of_leader(&g, of);
            let index = rounds.round(lease, Box::pin(read)).await;
            if let Some(i) = index {
                return Some(g.wait_applied(i, self.catch_up_wait()).await);
            }
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(SYS_FRESH_RETRY).await;
        }
    }

    /// After root admitted a sign-up or finished an account recovery: put the
    /// session it opened into its session group (`PutSession`), where it lives
    /// (root keeps no copy: `CreateAccount` and `FinishAccountRecovery` carry
    /// the record for this, and the request knows it whole).
    pub(crate) async fn put_session(
        &self,
        hash: &str,
        record: crate::types::RefreshRecord,
    ) -> Result<(), ApiError> {
        let _put = self
            .sys_write(&SystemCmd::PutSession {
                hash: hash.to_owned(),
                record,
                exchanged: false,
            })
            .await?;
        Ok(())
    }

    /// Has `session`'s group remember it for as long as root's copy of it lasts, if there is one;
    /// called before the session ends (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    pub(crate) async fn note_session_moved(
        &self,
        session: &str,
        by: tokio::time::Instant,
    ) -> Result<(), ApiError> {
        let copies = self.sys(|s| s.sessions.tokens_of(session));
        let Some((hash, record)) = crate::system::moved_mark(session, &copies) else {
            return Ok(());
        };
        let noted = self.session_sys(session, |s| {
            let mut exchanged = s.sessions.exchanged_of(session).into_iter();
            exchanged.any(|r| r.expires_at >= record.expires_at)
        });
        if noted {
            return Ok(());
        }
        let _noted = self
            .sys_write_by(
                &SystemCmd::PutSession {
                    hash,
                    record,
                    exchanged: true,
                },
                by,
            )
            .await?;
        Ok(())
    }

    /// Whether `session` lives, or ended, in its session group: a copy root holds no longer
    /// counts.
    pub(crate) fn session_moved(&self, session: &str) -> bool {
        self.session_home(session)
            .is_some_and(|g| g.read_local(|m, _| m.state.sessions.holds(session)))
    }

    /// After root revoked every session of `actor` as of `now`
    /// (`RevokeAllSessions`, a finished account recovery), or those opened
    /// with `passkey` (`RemovePasskey`): revoke those its session groups hold
    /// too, one entry each (`RevokeShardSessions`), all at once. How many were
    /// revoked there.
    ///
    /// # Errors
    /// `503` when a session group did not take its entry within `SYSTEM_WRITE_TIMEOUT`:
    /// the sessions it holds still live, so the caller is never told they ended. Those
    /// groups are tried again in the background (`REVOKE_RETRY_FOR`); a revocation
    /// asked again revokes what is left (each entry is idempotent).
    pub(crate) async fn revoke_sessions_everywhere(
        &self,
        actor: &str,
        now: u64,
        passkey: Option<&str>,
    ) -> Result<u64, ApiError> {
        // Every group at once: an account-wide revocation should not take
        // sixteen round trips in a row.
        let mut cmds: Vec<SystemCmd> = (0..crate::system::shard::SESSION_SHARDS)
            .map(|shard| SystemCmd::RevokeShardSessions {
                actor: actor.to_owned(),
                now,
                shard,
                passkey: passkey.map(str::to_owned),
            })
            .collect();
        // Those root just ended by name too: a refresh under way may be moving one into its
        // group, which holds nothing of it yet.
        let on_root: Vec<String> = self.sys(|s| {
            let ended = s.sessions.revoked_at.iter();
            ended.filter(|(_, at)| *at >= now).map(|(s, _)| s).collect()
        });
        cmds.extend(on_root.into_iter().map(|session| SystemCmd::RevokeSession {
            session,
            actor: actor.to_owned(),
            now,
        }));
        let results =
            futures_util::future::join_all(cmds.iter().map(|cmd| self.sys_write(cmd))).await;
        let mut revoked = 0;
        let mut left = Vec::new();
        for (cmd, result) in cmds.into_iter().zip(results) {
            match result {
                Ok(out) => revoked += out["revoked"].as_u64().unwrap_or(0),
                Err(_) => left.push(cmd),
            }
        }
        if left.is_empty() {
            return Ok(revoked);
        }
        let groups = left
            .iter()
            .filter_map(SystemCmd::session_group)
            .collect::<BTreeSet<_>>()
            .len();
        warn!(
            groups,
            "a session revocation did not reach every session group; retrying"
        );
        if let Some(me) = self.this.lock().ok().and_then(|w| w.upgrade()) {
            self.spawn_until_stopped(async move {
                let until = tokio::time::Instant::now() + REVOKE_RETRY_FOR;
                while !left.is_empty() && tokio::time::Instant::now() < until {
                    tokio::time::sleep(SYS_FRESH_RETRY).await;
                    let tried = left.iter().map(|cmd| me.sys_write(cmd));
                    let mut results = futures_util::future::join_all(tried).await.into_iter();
                    left.retain(|_| results.next().is_none_or(|r| r.is_err()));
                }
                if !left.is_empty() {
                    warn!(
                        groups = left.len(),
                        "a session revocation gave up on some session groups"
                    );
                }
            });
        }
        Err(ApiError::unavailable(&format!(
            "{groups} of {} session groups did not revoke the sessions yet; they are retried, and asking again finishes it",
            crate::system::shard::SESSION_SHARDS
        )))
    }

    /// Root's system state with the sessions of every session group this node
    /// hosts folded in (`system::fold_sessions`): what a recovery file holds, so
    /// a cluster founded again from it keeps its sessions.
    pub(crate) fn sys_with_sessions(&self) -> SystemState {
        let mut state = self.sys(Clone::clone);
        for g in self.hosted_sessions() {
            g.read_local(|m, _| crate::system::fold_sessions(&mut state, &m.state));
        }
        state
    }

    /// Every system group's state this node holds (feature `testing`): root, then each
    /// tenant group (`tenant:<org>`) and session group (`session:<shard>`), named, as
    /// `benches/scale_load.rs` sizes them.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn system_family_states(&self) -> Vec<(String, SystemState)> {
        let mut out = vec![("root".to_owned(), self.sys(Clone::clone))];
        let tenants: Vec<(crate::types::OrgId, Arc<Group<SystemMachine>>)> = self
            .tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(o, g)| (o.clone(), Arc::clone(g)))
            .collect();
        for (org, g) in tenants {
            out.push((
                format!("tenant:{org}"),
                g.read_local(|m, _| m.state.clone()),
            ));
        }
        for (k, g) in self.hosted_sessions_by_shard() {
            out.push((format!("session:{k}"), g.read_local(|m, _| m.state.clone())));
        }
        out
    }

    /// Every system group this node hosts: root, its tenant groups and its session groups.
    pub(crate) fn system_family(&self) -> Vec<Arc<Group<SystemMachine>>> {
        let mut out = vec![Arc::clone(&self.system)];
        out.extend(
            self.tenants
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .values()
                .cloned(),
        );
        out.extend(self.hosted_sessions());
        out
    }

    /// Every session group this node hosts.
    pub(crate) fn hosted_sessions(&self) -> Vec<Arc<Group<SystemMachine>>> {
        self.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// Every session group this node hosts, with its shard.
    pub(crate) fn hosted_sessions_by_shard(&self) -> Vec<(u32, Arc<Group<SystemMachine>>)> {
        self.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(k, g)| (*k, Arc::clone(g)))
            .collect()
    }

    /// Test hook: the voters of organization `org`'s tenant group, as this node's replica shows
    /// them, sorted (`None` when this node does not host it).
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn tenant_voters(&self, org: &str) -> Option<Vec<NodeId>> {
        self.hosted_tenant(org).map(|g| {
            let mut v = g.status().voters;
            v.sort_unstable();
            v
        })
    }

    /// Test hook: this node's replica of organization `org`'s tenant group.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn tenant_replica(&self, org: &str) -> Option<Arc<Group<SystemMachine>>> {
        self.hosted_tenant(org)
    }

    /// Test hook: this node's copy of organization `org`'s tenant group, meant to hold it or not.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn tenant_copy(&self, org: &str) -> Option<Arc<Group<SystemMachine>>> {
        self.hosted_tenant_copy(org)
    }

    /// Test hook: how many tenant groups this node kept and could not start yet.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn kept_tenants_waiting(&self) -> usize {
        self.kept_tenants.lock().map_or(0, |k| k.len())
    }

    /// Test hook: the status of organization `org`'s tenant group on this node.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn tenant_status(&self, org: &str) -> Option<calimero_log::Status> {
        self.hosted_tenant(org).map(|g| g.status())
    }

    /// Test hook: ask the other voters of organization `org`'s tenant group to elect this node.
    #[cfg(feature = "testing")]
    pub async fn stand_for_tenant(&self, org: &str) {
        if let Some(g) = self.hosted_tenant(org) {
            let _asked = g.raft().trigger().elect(false).await;
        }
    }

    /// Test hook: the voters of every session group this node hosts, by shard, sorted.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn session_voters(&self) -> Vec<(u32, Vec<NodeId>)> {
        self.hosted_sessions_by_shard()
            .into_iter()
            .map(|(k, g)| {
                let mut v = g.status().voters;
                v.sort_unstable();
                (k, v)
            })
            .collect()
    }

    /// Test hook: the group id of every session group this node hosts, with whether this node
    /// leads it now.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn session_leads(&self) -> Vec<(GroupId, bool)> {
        self.hosted_sessions_by_shard()
            .into_iter()
            .map(|(k, g)| (crate::system::shard::session_group(k), g.status().is_leader))
            .collect()
    }

    /// Test hook: the id of every group this node leads now.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn groups_led(&self) -> BTreeSet<GroupId> {
        let (families, _) = self.control_groups(None, usize::MAX);
        let mut all: Vec<calimero_log::Status> = families.into_iter().map(|(_, _, s)| s).collect();
        let apps = self.apps.read();
        let apps = apps.unwrap_or_else(std::sync::PoisonError::into_inner);
        all.extend(apps.values().map(|g| g.status()));
        all.retain(|s| s.is_leader);
        all.into_iter().map(|s| s.group).collect()
    }

    /// Test hook: this node's replica of session group `k`.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn session_replica(&self, k: u32) -> Option<Arc<Group<SystemMachine>>> {
        self.hosted_session(k)
    }

    /// Test hook: the status of session group `k` on this node (`None` when it does not host it).
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn session_status(&self, k: u32) -> Option<calimero_log::Status> {
        self.hosted_session(k).map(|g| g.status())
    }

    /// Test hook: remove learners `ids` from session group `k`, as its leader here.
    ///
    /// # Errors
    /// When this node does not host the group, or its leader cannot change its members.
    #[cfg(feature = "testing")]
    pub async fn remove_session_learners(&self, k: u32, ids: BTreeSet<NodeId>) -> eyre::Result<()> {
        let g = self
            .hosted_session(k)
            .ok_or_else(|| eyre::eyre!("session group {k} is not hosted here"))?;
        g.remove_learners(ids, system_write_deadline())
            .await
            .map_err(|e| eyre::eyre!("{e}"))
    }

    /// Record each system-family group's state size for `/metrics`
    /// (`calimero_system_state_bytes`, `calimero_system_family_state_bytes`): the bytes of
    /// its rows here, as the log keeps them counted
    /// ([storage](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)).
    /// A group not counted yet is left as it was. Reads one record per group, off the
    /// async workers.
    pub(crate) async fn note_system_state_sizes(&self) {
        let mut groups: Vec<(&'static str, String, calimero_log::GroupId)> =
            vec![("root", String::new(), self.system.id())];
        groups.extend(
            self.tenants
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|(org, g)| ("tenant", org.to_string(), g.id())),
        );
        groups.extend(
            self.sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|(k, g)| ("session", k.to_string(), g.id())),
        );
        let engine = Arc::clone(&self.engine);
        let _noted = tokio::task::spawn_blocking(move || {
            for (family, group, id) in groups {
                if let Ok(Some(bytes)) = engine.state_bytes(id) {
                    crate::metrics::system_state_bytes(
                        family,
                        group,
                        usize::try_from(bytes).unwrap_or(usize::MAX),
                    );
                }
            }
        })
        .await;
    }

    /// What `/metrics` reports of the tenant and session groups this node hosts: per family,
    /// how many it votes in, holds as a learner and leads, and their applied indexes summed
    /// (rising with the entries this node applies of that family).
    pub(crate) fn family_metrics(&self) -> Vec<(&'static str, FamilyCounts)> {
        let tenants: Vec<Arc<Group<SystemMachine>>> = self
            .tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        let me = self.config.node_id;
        let count = |groups: &[Arc<Group<SystemMachine>>]| {
            let mut c = FamilyCounts::default();
            for g in groups {
                let st = g.status();
                if st.voters.contains(&me) {
                    c.voter += 1;
                } else if st.learners.contains(&me) {
                    c.learner += 1;
                }
                if st.is_leader {
                    c.leader += 1;
                }
                c.applied = c.applied.saturating_add(st.applied);
            }
            c
        };
        vec![
            ("tenant", count(&tenants)),
            ("session", count(&self.hosted_sessions())),
        ]
    }

    /// The control-plane groups this node hosts, as `(family, key, status)` in group-id
    /// order: root (`key` empty), each tenant group (its organization) and each session group
    /// (its shard); at most `limit` of them after group `after`, and the group to page from
    /// next while more are left. Only the page's groups are read. `GET /ops/groups` answers it.
    pub(crate) fn control_groups(
        &self,
        after: Option<GroupId>,
        limit: usize,
    ) -> (
        Vec<(&'static str, String, calimero_log::Status)>,
        Option<GroupId>,
    ) {
        let mut all: Vec<(&'static str, String, Arc<Group<SystemMachine>>)> =
            vec![("root", String::new(), Arc::clone(&self.system))];
        all.extend(
            self.tenants
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|(org, g)| ("tenant", org.to_string(), Arc::clone(g))),
        );
        all.extend(
            self.sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|(k, g)| ("session", k.to_string(), Arc::clone(g))),
        );
        all.retain(|(_, _, g)| after.is_none_or(|a| g.id() > a));
        all.sort_by_key(|(_, _, g)| g.id());
        let next = (all.len() > limit).then(|| all[limit - 1].2.id());
        all.truncate(limit);
        let page = all
            .into_iter()
            .map(|(family, key, g)| (family, key, self.family_status(&g)))
            .collect();
        (page, next)
    }

    /// Test hook: whether this node holds app group `group`, the app's current one or not.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn holds_app_group(&self, group: GroupId) -> bool {
        self.app_group(group).is_some()
    }

    /// Test hook: whether this node hosts organization `org`'s tenant group.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hosts_tenant(&self, org: &str) -> bool {
        self.hosted_tenant_copy(org).is_some()
    }

    /// Test hook: what this node holds of the system family, for `scale_load`'s per-node
    /// report: the tenant groups and session groups it hosts, and the entries it has applied
    /// on root, across those tenant groups and across those session groups.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn family_held(&self) -> FamilyHeld {
        let tenants: Vec<Arc<Group<SystemMachine>>> = self
            .tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        let sessions: Vec<Arc<Group<SystemMachine>>> = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        FamilyHeld {
            tenant_groups: tenants.len(),
            session_groups: sessions.len(),
            root_applied: self.system.applied(),
            tenant_applied: tenants.iter().map(|g| g.applied()).sum(),
            session_applied: sessions.iter().map(|g| g.applied()).sum(),
        }
    }

    /// Test hook: the group ids of the session groups (`shard::SESSION_SHARDS` of them).
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn session_group_ids() -> Vec<GroupId> {
        (0..crate::system::shard::SESSION_SHARDS)
            .map(crate::system::shard::session_group)
            .collect()
    }

    /// Test hook: the Raft status of root and of each session group this node hosts.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn root_and_session_statuses(&self) -> Vec<calimero_log::Status> {
        std::iter::once(self.system.status())
            .chain(
                self.hosted_sessions_by_shard()
                    .iter()
                    .map(|(_, g)| g.status()),
            )
            .collect()
    }

    /// Session group `k`, when this node hosts it.
    pub(crate) fn hosted_session(&self, k: u32) -> Option<Arc<Group<SystemMachine>>> {
        #[cfg(feature = "testing")]
        if crate::testing::session_groups_closed(&self.config.public_url) {
            return None;
        }
        self.sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&k)
            .cloned()
    }

    /// Host session group `k` (`shard::session_group`), formed on the system
    /// voters as a tenant group is (`Node::ensure_tenant_group`), without [`FOUNDER_HEAD_START`].
    async fn ensure_session_group(&self, k: u32) -> eyre::Result<Arc<Group<SystemMachine>>> {
        if let Some(g) = self.hosted_session(k) {
            // Hosted but never initialized (the voters were not all known yet
            // when it was first hosted): its founding voter initializes it now,
            // unless root records it formed (then it is joined, never refounded).
            if !self.sys(|s| s.formed_groups.contains(&g.id())) {
                self.initialize_on_system_voters(&g).await;
            }
            return Ok(g);
        }
        let starting = self.starting.lock().await;
        if let Some(g) = self.hosted_session(k) {
            return Ok(g);
        }
        let group = crate::system::shard::session_group(k);
        let machine = SystemMachine::new(
            self.config.cluster.clone(),
            crate::system::shard::ShardId::Session(k),
        );
        let g = self.engine.start_group(group, machine).await?;
        let _prev = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(k, Arc::clone(&g));
        // Not under `starting`: founding the group writes to root (up to two system writes),
        // and every other group's start (a peer's Raft batch naming an app group placed here, a
        // sign-in hosting its session group) waited behind it. Hosted now, a concurrent caller
        // finds it and founds it as well, which `initialize_on_system_voters` makes harmless.
        drop(starting);
        self.initialize_on_system_voters(&g).await;
        info!(shard = k, group, "hosting session group");
        Ok(g)
    }

    /// Host session group `k` now, on a member of the system group that does
    /// not yet: every member hosts them all (a voter as a voter, any other node
    /// as a learner), but the reconcile that opens them may not have run (a
    /// cluster just started, a node restarted), and a command or a read for an
    /// unhosted group would be judged on root, which holds no session's latest
    /// state.
    async fn host_session_now(&self, k: u32) {
        if self.hosted_session(k).is_some() || !self.in_system_group() {
            return;
        }
        #[cfg(feature = "testing")]
        crate::testing::pass_opening(&self.config.public_url).await;
        if let Err(e) = self.ensure_session_group(k).await {
            debug!(shard = k, error = %e, "session group not hosted yet");
        }
    }

    /// [`Node::host_session_now`], waited for until `deadline`.
    async fn host_session_by(&self, k: u32, deadline: tokio::time::Instant) {
        if self.in_system_group() {
            let _open = self.session_group_opens(k, deadline).await;
        }
    }

    /// Whether session group `k` is open here, tried until `deadline` ([`Node::host_session_now`]).
    async fn session_group_opens(&self, k: u32, deadline: tokio::time::Instant) -> bool {
        while self.hosted_session(k).is_none() {
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            self.open_session_group(k);
            tokio::time::sleep(SYS_FRESH_RETRY).await;
        }
        true
    }

    /// Opens session group `k` in a task of its own, so a group half opened is not dropped where
    /// a wait for it ends; one task per group, until the node stops.
    fn open_session_group(&self, k: u32) {
        let Some(me) = self.shared() else {
            return;
        };
        let Some(opening) = Opening::begin(me, k) else {
            return;
        };
        self.spawn_until_stopped(async move {
            opening.node.host_session_now(k).await;
        });
    }

    /// Initialize a system-family group (a tenant or session group) on the
    /// system voters, on its founding voter (`group % voters`), once every voter's address is
    /// known, and record it formed on root (`MarkGroupsFormed`); a group root
    /// records formed is never initialized again, and one whose voters are not
    /// all known yet is left for the next reconcile.
    async fn initialize_on_system_voters(&self, g: &Group<SystemMachine>) {
        let group = g.status().group;
        // Formed once: a group root records is joined (its members add this node), never
        // founded again under the same id.
        if self.sys(|s| s.formed_groups.contains(&group)) {
            return;
        }
        // Initialized already: marked (tried on every pass until it lands) once this node applied a
        // leader's entry, so most voters have the membership and the group outlives its founder.
        let st = g.status();
        if !st.voters.is_empty() {
            if st.applied >= 1 {
                self.mark_formed(group).await;
            }
            return;
        }
        let me = self.config.node_id;
        // Placed across the fleet, founded by its first placed voter
        // (`placement::family_voters` rotates the founder by group id), which becomes its first
        // leader, so the groups' leadership (and their write load) spreads from the start. Once
        // a group has waited `founding_grace` unformed (its founder is down), any of the voters
        // founds it instead.
        let prefers = |voters: &[NodeId]| voters.first() == Some(&me);
        let seen_for = {
            let mut seen = self
                .founding_seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            seen.entry(group)
                .or_insert_with(tokio::time::Instant::now)
                .elapsed()
        };
        let waited = seen_for >= self.founding_grace();
        // The membership is root's first `FoundGroup` for the group: every node that founds
        // it uses those voters, so two founders make one group (openraft takes the same
        // membership initialized on several nodes as one), never two.
        // One placement at a time on this node: each counts the ones recorded before it.
        let _placing = self.placing.lock().await;
        let mut recorded = self.sys(|s| s.founding.get(&group).cloned());
        if recorded.is_none() {
            let mut members = self.placed_voters(group);
            // The picked founder has not even recorded the voters: it is down or behind on root.
            // This voter puts itself first, so root's one record still names one founder. Not for
            // the session groups: founded once, at first boot, while the nodes are still starting.
            if seen_for >= FOUNDER_HEAD_START && crate::system::shard::is_tenant_group(group) {
                if let Some(at) = members.iter().position(|id| *id == me) {
                    members.rotate_left(at);
                }
            }
            if !(prefers(&members) || waited) || members.is_empty() {
                return;
            }
            let found = SystemCmd::FoundGroup {
                group,
                voters: members,
            };
            if Box::pin(self.sys_write(&found)).await.is_err() {
                return;
            }
            recorded = self.sys(|s| s.founding.get(&group).cloned());
        }
        let Some(members) = recorded else {
            return;
        };
        if !members.contains(&me) || !(prefers(&members) || waited) {
            return;
        }
        let voters: BTreeMap<NodeId, String> = self.sys(|s| {
            members
                .iter()
                .filter_map(|id| s.fleet.nodes.get(id).map(|n| (*id, n.addr.clone())))
                .collect()
        });
        if voters.len() != members.len() {
            return;
        }
        if let Err(e) = g.initialize(voters).await {
            debug!(error = %e, "system-family group not initialized yet");
        }
    }

    /// Record on root that system-family group `group` is formed (`MarkGroupsFormed`); a
    /// write that does not land is made again on the next pass, which finds the group
    /// initialized and not yet marked.
    async fn mark_formed(&self, group: GroupId) {
        #[cfg(feature = "testing")]
        if crate::testing::formed_marks_held(&self.config.cluster) {
            return;
        }
        let marked = Box::pin(self.sys_write(&SystemCmd::MarkGroupsFormed {
            groups: vec![group],
        }))
        .await;
        if marked.is_ok() {
            let _seen = self
                .founding_seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&group);
        }
    }

    /// How long a system-family group may wait unformed for its founder, recorded on root or
    /// not, before any of its voters founds it: a few elections, long enough for a founder that is up
    /// to have done it.
    fn founding_grace(&self) -> Duration {
        Duration::from_millis(self.config.raft.election_max_ms.saturating_mul(4))
    }

    /// Keep session group `k` in step, on the node that leads it: root's marks,
    /// and its voters the system group's.
    async fn tend_session_group(&self, k: u32, g: &Arc<Group<SystemMachine>>) {
        if !g.status().is_leader {
            return;
        }
        let lag = g
            .read_local(|m, _| {
                self.sys(|root| {
                    crate::system::tenant_marks_lag(&format!("session:{k}"), &m.state, root)
                })
            })
            .map(|cmd| with_session(cmd, k));
        // Each step bounded on its own, as `lead_tenant`'s are: the reconcile pass joins every
        // session group's tending, so one whose leader cannot commit (it lost its quorum and,
        // on openraft 0.10, keeps leading) held the whole pass, app hosting and tenant tending
        // included, for as long as the fault lasted. A write of ours still in the log commits
        // before any later entry of the group, so none is proposed behind it.
        if let Some(cmd) = lag.filter(|_| !write_in_flight(g)) {
            let _cut = within_step(self.write_tenant(g, &format!("session:{k}"), &cmd)).await;
        }
        if !write_in_flight(g) {
            let _cut = within_step(self.tend_placed_voters(g)).await;
        }
        let _cut = within_step(self.record_group_voters(g)).await;
        if !write_in_flight(g) {
            let _cut = within_step(self.add_system_learners(g)).await;
        }
        let mut struck = self.sys(|s| s.fleet.removed_nodes.clone());
        struck.retain(|id| g.status().learners.contains(id));
        if !write_in_flight(g) {
            let _cut = within_step(g.remove_learners(struck, system_write_deadline())).await;
        }
    }

    /// Bring session group `k`'s replica of root's records to what command
    /// `named` needs (the accounts it names, `system::tenant_sync`), before it
    /// is routed there: the group verifies a sign-in's assertion against the
    /// account's passkeys, which are root's. Root's marks are waited for here only when
    /// `read_here`.
    async fn sync_session(
        &self,
        k: u32,
        named: &std::collections::BTreeSet<String>,
        deadline: tokio::time::Instant,
        read_here: bool,
    ) -> Option<u64> {
        use crate::system::tenant_sync;
        let g = self.hosted_session(k)?;
        // Root's marks first (whether sign-ins carry proofs, the rules in
        // force), else the group judges a session command by the earliest ones.
        let lag = g.read_local(|m, _| {
            self.sys(|root| {
                crate::system::tenant_marks_lag(&format!("session:{k}"), &m.state, root)
            })
        });
        // Within the caller's deadline: the write this sync serves waits on the
        // same group, so a group that cannot apply must not hold it twice as long
        // (`refresh::sign_out_everywhere_is_not_answered_while_a_session_group_has_not_taken_it`).
        if let Some(cmd) = lag {
            let asked = tokio::time::Instant::now();
            let cmd = with_session(cmd, k);
            let _synced =
                Box::pin(self.sys_propose_until(&cmd, true, asked, deadline, read_here)).await;
        }
        loop {
            let (base, through, records) = g.read_local(|m, _| {
                self.system.read_local(|root, index| {
                    (
                        *m.state.root_through,
                        index,
                        tenant_sync::account_diff(&m.state, &root.state, named),
                    )
                })
            });
            if records.is_empty() {
                return None;
            }
            let cmd = SystemCmd::SyncTenantRoot {
                org: String::new(),
                base,
                through,
                records,
                session: Some(k),
            };
            let asked = tokio::time::Instant::now();
            if Box::pin(self.sys_propose_until(&cmd, true, asked, deadline, true))
                .await
                .is_ok()
            {
                return Some(through);
            }
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Test hook: the refresh record under `hash`, wherever it lives (root, or
    /// a session group this node hosts).
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn refresh_record(&self, hash: &str) -> Option<crate::types::RefreshRecord> {
        self.sys(|s| s.sessions.refresh.get(hash)).or_else(|| {
            self.hosted_sessions()
                .iter()
                .find_map(|g| g.read_local(|m, _| m.state.sessions.refresh.get(hash)))
        })
    }

    /// Test hook: the entries every session group this node hosts has in its
    /// log, summed: where the session family's writes go.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn session_log_entries(&self) -> u64 {
        self.hosted_sessions()
            .iter()
            .map(|g| g.status().last_log.unwrap_or(0))
            .sum()
    }

    /// Test hook: the last entry of organization `org`'s tenant group's log on this node
    /// (`None` when this node does not host it): where that organization's writes go.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn tenant_last_log(&self, org: &str) -> Option<u64> {
        self.hosted_tenant(org)
            .map(|g| g.status().last_log.unwrap_or(0))
    }

    /// Test hook: the organization app `app` belongs to as organization
    /// `org`'s tenant group holds it on this node — `None` when this node does
    /// not host that tenant or the tenant does not hold the app.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn tenant_app_org(&self, org: &str, app: &str) -> Option<String> {
        self.hosted_tenant(org)?
            .read_local(|m, _| m.state.apps.records.get(app).map(|a| a.org.clone()))
    }

    /// Test hook: whatever bytes a test forges (a raw system command, never
    /// judged by the API), written to this node's group of the shard the
    /// command routes to (`Node::shard_of`; root when it does not parse): a
    /// test appends to the log as a node that skipped every check would.
    #[cfg(feature = "testing")]
    pub async fn write_routed(
        &self,
        bytes: Vec<u8>,
    ) -> Result<(u64, Vec<u8>), calimero_log::WriteError> {
        let cmd = crate::system::decode_cmd(&bytes).ok();
        let shard = cmd
            .as_ref()
            .map_or(crate::system::shard::ShardId::Root, |cmd| {
                self.shard_of(cmd)
            });
        // Shards kept in step as any node's write keeps them (the replica a
        // tenant judges by); only the API's own checks are skipped.
        if let (crate::system::shard::ShardId::Tenant(org), Some(cmd)) = (&shard, &cmd) {
            let named = self.sys(|s| crate::system::tenant_sync::named_accounts(cmd, s));
            let deadline = tokio::time::Instant::now() + SYSTEM_WRITE_TIMEOUT;
            let _through = self.sync_tenant(org, deadline, &named, true).await;
        }
        let group = self.system_shard(&shard);
        #[cfg(feature = "testing")]
        let _before = (self.probes.routed_writes).fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match cmd {
            Some(cmd) => {
                self.write_shard(&group, &cmd, bytes, system_write_deadline())
                    .await
            }
            None => group.write(bytes, system_write_deadline()).await,
        }
    }

    /// Test hook: the tenant group's own view of its seeding — `None` when this
    /// node does not host it, else whether it holds the org record and whether
    /// `account` is projected with a usable passkey (the identity the tenant
    /// verifies consent against).
    #[cfg(feature = "testing")]
    pub fn tenant_seed(&self, org: &crate::types::OrgId, account: &str) -> Option<(bool, bool)> {
        self.tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(org)
            .map(|g| {
                g.read_local(|m, _| {
                    (
                        m.state.orgs.records.contains_key(org),
                        m.state
                            .accounts
                            .records
                            .get(account)
                            .is_some_and(|a| !a.passkeys.is_empty()),
                    )
                })
            })
    }

    /// Commit a system command through the system group's leader; `409
    /// FEATURE_NOT_ACTIVE` for one that uses a feature above the cluster
    /// version ([`Node::require_features`]), and the refusal `apply` would
    /// answer for one it judges refused already (`Node::sys_prejudge`).
    ///
    /// On the heap: so many handlers write that its state would fill their frames in a debug build.
    pub fn sys_write<'a>(
        &'a self,
        cmd: &'a SystemCmd,
    ) -> Pin<Box<dyn Future<Output = Result<Value, ApiError>> + Send + 'a>> {
        Box::pin(self.sys_write_routed(cmd))
    }

    /// [`Node::sys_write`], on this node or on one that holds the organization it is about.
    async fn sys_write_routed(&self, cmd: &SystemCmd) -> Result<Value, ApiError> {
        self.refuse_once_removed()?;
        // An organization's command, on a node that holds no copy of it, is written by a node
        // that does: judging it and bringing the tenant's replica of root in step need the
        // tenant's records (`internal/system/write`).
        if let crate::system::shard::ShardId::Tenant(org) = self.shard_of(cmd) {
            self.await_org_placed(&org).await;
            if self.reads_org_remotely(&org) {
                return self.sys_write_on_holder(&org, cmd).await;
            }
        }
        self.sys_write_here(cmd).await
    }

    /// [`Node::sys_write`] on this node, whether or not it holds the organization the command
    /// is about: for a write another node passed on (`internal/system/write`), never passed on
    /// again.
    pub(crate) async fn sys_write_here(&self, cmd: &SystemCmd) -> Result<Value, ApiError> {
        self.sys_write_until(cmd, system_write_deadline()).await
    }

    /// [`Node::sys_write_here`] of a session's command, one of several steps that end `by`
    /// together: not begun with less than [`LEAST_WRITE_TIME`] left, and `503` for every
    /// failure that is not the log's own refusal ([`LOG_REFUSALS`]).
    pub(crate) async fn sys_write_by(
        &self,
        cmd: &SystemCmd,
        by: tokio::time::Instant,
    ) -> Result<Value, ApiError> {
        if !time_to_write(by) {
            return Err(ApiError::unavailable(
                "too little time was left for this write; try again",
            ));
        }
        let limit = SYSTEM_WRITE_TIMEOUT;
        #[cfg(feature = "testing")]
        let limit = crate::testing::refresh_write_limit(&self.config.public_url).unwrap_or(limit);
        self.sys_write_until(cmd, by.min(tokio::time::Instant::now() + limit))
            .await
            .map_err(|e| {
                if e.status >= 500 || LOG_REFUSALS.contains(&e.code.as_str()) {
                    e
                } else {
                    ApiError::unavailable(&e.message)
                }
            })
    }

    /// [`Node::sys_write_here`] by `deadline`.
    async fn sys_write_until(
        &self,
        cmd: &SystemCmd,
        deadline: tokio::time::Instant,
    ) -> Result<Value, ApiError> {
        let asked = tokio::time::Instant::now();
        // Nothing is proposed that a node of the cluster cannot apply.
        self.require_features(&cmd.features()).await?;
        // Authority first: a caller who may not act learns that (or that the subject is
        // missing), never how full the state is.
        // One deadline for the whole write: its syncs, its prejudge's and the propose all
        // wait within it, so a group that cannot commit answers in `SYSTEM_WRITE_TIMEOUT`.
        let synced = self.sys_prejudge(cmd, deadline).await?;
        // A write past a bound on the system state is refused before it is logged. Apply judges
        // teams and metadata again, not a package's size
        // ([Quotas](https://calimero-network.github.io/core/protocol/limits/#quotas)).
        self.sys(|s| s.check_state_caps(cmd)).map_err(rejected)?;
        // The prejudge brought the routed group's replica of root in step
        // already: the propose does not again.
        let out = self
            .sys_propose_until(cmd, !synced, asked, deadline, reads_here(cmd))
            .await?;
        // A sign-in applied on its session group: root takes its account's half.
        if let SystemCmd::CreateRefresh { record, .. } = cmd {
            let _noted = Box::pin(self.sys_propose(&SystemCmd::NoteSignIn {
                record: record.clone(),
            }))
            .await;
        }
        Ok(out)
    }

    /// [`Node::sys_write`] of organization `org`'s command `cmd` by a node that holds the
    /// organization (`Node::org_holders`, its leader first), which judges and writes it as its
    /// own: sent to the first that answers, and only on to the next when one could not be
    /// reached, so a write that may have applied is never made twice. Root's mirror of the
    /// change is read here once it answered.
    async fn sys_write_on_holder(&self, org: &str, cmd: &SystemCmd) -> Result<Value, ApiError> {
        let holders = self.org_holders(org);
        let body = serde_json::to_value(cmd).map_err(|e| ApiError::internal(&e.to_string()))?;
        for id in holders {
            let Some(addr) = self.sys(|s| s.fleet.nodes.get(&id).map(|n| n.addr.clone())) else {
                continue;
            };
            match self.peer_post(&addr, "internal/system/write", &body).await {
                Ok(v) => {
                    let _caught_up = self.sys_fresh().await;
                    return Ok(v);
                }
                Err(e) => match e.downcast::<ApiError>() {
                    Ok(api) => return Err(api),
                    Err(e) => debug!(holder = id, error = %e, "a holder could not be reached"),
                },
            }
        }
        Err(ApiError::unavailable(
            "no node that holds this organization could be reached; try again",
        ))
    }

    /// Refuse, before it costs a log entry, a command `apply` would refuse
    /// ([`crate::system::prejudge`]). A refusal on this replica's state is
    /// judged again once it caught up ([`Node::sys_fresh`]): the write that
    /// allows the command (this request's own first one, made through
    /// another node) may not have applied here yet. A replica that cannot
    /// catch up proposes it, and `apply` judges it.
    /// Spec: <https://calimero-network.github.io/core/protocol/system-group/#judged-before-it-is-proposed>
    async fn sys_prejudge(
        &self,
        cmd: &SystemCmd,
        deadline: tokio::time::Instant,
    ) -> Result<bool, ApiError> {
        // Judged on the shard that will apply it: an organization's commands apply on its tenant group, whose membership and
        // invites root's copy does not hold.
        let routed = self.shard_of(cmd);
        if let crate::system::shard::ShardId::Session(k) = &routed {
            self.host_session_by(*k, deadline).await;
        }
        // A new organization's tenant may not be seeded here yet: wait for it as
        // the propose does, and leave a command it still cannot judge to `apply`.
        if let crate::system::shard::ShardId::Tenant(org) = &routed {
            let caught_up = self.await_tenant_ready(org, deadline).await;
            let ready = self
                .hosted_tenant(org)
                .is_some_and(|g| g.read_local(|m, _| m.state.orgs.records.contains_key(org)));
            if !ready {
                // An organization root's directory does not name (`await_tenant_ready` caught it
                // up) has no group to apply the command: refused here, never logged.
                if !self.sys(|s| s.orgs.records.contains_key(org)) {
                    require_caught_up(caught_up)?;
                    return Err(ApiError::not_found("no such organization"));
                }
                return Ok(false);
            }
        }
        // A command only a role in the organization may make, from an actor who holds none
        // there, is refused on the organization's own records before the tenant's replica of
        // root is synced: that sync is a log entry, which a refused write must not cost.
        if let crate::system::shard::ShardId::Tenant(org) = &routed {
            if let Some(refusal) = self.refused_without_role(org, cmd).await {
                return Err(rejected(refusal));
            }
        }
        let synced = !keeps_shards_in_step(cmd)
            && matches!(
                routed,
                crate::system::shard::ShardId::Tenant(_)
                    | crate::system::shard::ShardId::Session(_)
            );
        // The tenant judges it against its replica of root's records: bring
        // that replica to what the command needs first (the accounts and keys
        // it names, root as of now), and judge once this node's replica took it.
        if let crate::system::shard::ShardId::Tenant(org) = &routed {
            if !keeps_shards_in_step(cmd) {
                let named = self.sys(|s| tenant_accounts(cmd, s));
                if let Some(through) = self.sync_tenant(org, deadline, &named, true).await? {
                    self.await_tenant_through(org, through).await;
                }
            }
        }
        // A session group likewise judges against the accounts its command
        // names, synced first.
        if let crate::system::shard::ShardId::Session(k) = &routed {
            if !keeps_shards_in_step(cmd) {
                let named = self.sys(|s| session_accounts(cmd, s));
                if let (Some(through), Some(g)) = (
                    self.sync_session(*k, &named, deadline, reads_here(cmd))
                        .await,
                    self.hosted_session(*k),
                ) {
                    let applied_by =
                        deadline.min(tokio::time::Instant::now() + self.config.read_wait);
                    while g.read_local(|m, _| *m.state.root_through) < through
                        && tokio::time::Instant::now() < applied_by
                    {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            }
        }
        let shard = self.system_shard(&routed);
        let judge = || shard.read_local(|m, _| crate::system::prejudge(m, cmd));
        if judge().is_ok() {
            return Ok(synced);
        }
        // Judged again on the routed group caught up: a session group's write
        // (a `PutSession` this request made through its leader) may not have
        // applied on this node's replica yet, which root's round does not wait for.
        let round = async {
            match &routed {
                crate::system::shard::ShardId::Session(k) => self.session_group_fresh(*k).await,
                // An organization's write (an invite made through its leader, redeemed here) may
                // likewise not have applied on this node's replica of its tenant group.
                crate::system::shard::ShardId::Tenant(org) => self.tenant_group_fresh(org).await,
                crate::system::shard::ShardId::Root => self.sys_fresh().await,
            }
        };
        let caught_up = tokio::time::timeout_at(deadline, round).await;
        if !caught_up.unwrap_or(false) {
            return Ok(synced);
        }
        judge().map(|()| synced).map_err(rejected)
    }

    /// [`crate::system::refused_without_role`] on organization `org`'s tenant group: judged on
    /// this replica, and again once it applied a read index of the group begun after the call,
    /// since a role granted through another node a moment ago may not have applied here yet.
    /// `None` when the tenant lets it through, or this replica could not catch up (the command
    /// then takes the usual path, and `apply` judges it).
    async fn refused_without_role(
        &self,
        org: &str,
        cmd: &SystemCmd,
    ) -> Option<crate::system::Rejection> {
        let g = self.hosted_tenant(org)?;
        let judge = || g.read_local(|m, _| crate::system::refused_without_role(m, cmd));
        judge()?;
        if !self.tenant_group_fresh(org).await {
            return None;
        }
        judge()
    }

    /// [`Node::sys_write`] past the gate: only for `SetClusterVersion`, which
    /// the gate itself logs ([`Node::raise_cluster_version_once`] checks it on
    /// what every node supports).
    /// The shard a system command's state belongs to: its session's group, its
    /// org's tenant group when its area lives there (`shard::flipped`), else the
    /// root group. Both the
    /// local propose path ([`Node::sys_propose`]) and the peer-forward handler
    /// (`api::internal::internal_system`) resolve it this way, so a command that
    /// forwards to another node's leader still lands on the right shard
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    pub(crate) fn shard_of(&self, cmd: &SystemCmd) -> crate::system::shard::ShardId {
        self.sys(|s| cmd.shard_in(s))
    }

    /// Write `cmd` (`bytes`) to `group`, the one that applies it, where this node leads it. A sync
    /// of root's records and a run's move of an app are taken one at a time: the sync is written on
    /// what the moves before it noted.
    pub(crate) async fn write_shard(
        &self,
        group: &Group<SystemMachine>,
        cmd: &SystemCmd,
        bytes: Vec<u8>,
        deadline: tokio::time::Instant,
    ) -> Result<(u64, Vec<u8>), WriteError> {
        let in_turn = matches!(
            cmd,
            SystemCmd::SyncTenantRoot { session: None, .. }
                | SystemCmd::UpgradeApp { run: Some(_), .. }
        );
        if !in_turn {
            let written = group.write(bytes, deadline).await;
            #[cfg(feature = "testing")]
            if matches!(cmd, SystemCmd::UndoUpgrade { .. }) && written.is_ok() {
                let dir = &self.config.data_dir;
                crate::testing::undo_held(dir, crate::testing::UndoStep::Answer).await;
            }
            return written;
        }
        let build = |m: &SystemMachine, _, _| {
            let mut cmd = cmd.clone();
            if let SystemCmd::SyncTenantRoot { records, .. } = &mut cmd {
                crate::system::tenant_sync::keep_moved_since(records, &m.state);
            }
            let kept = crate::system::encode_cmd(&cmd).unwrap_or_else(|_| bytes.clone());
            Proposal::Append(kept)
        };
        let written = group.propose_led(build, deadline).await?;
        Ok((written.index, written.output))
    }

    /// Wait, until `deadline`, for this node's replica of `shard` to apply what a forwarded
    /// write's leader answered it committed at (`applied`: its group and index). A replica that
    /// does not apply it in time is answered all the same: the write did commit. An index of
    /// another group than this node routes the shard to (the leader hosts the organization's
    /// tenant group, this node not yet) is not waited for.
    async fn await_forwarded(
        &self,
        shard: &crate::system::shard::ShardId,
        applied: Option<(GroupId, u64)>,
        deadline: tokio::time::Instant,
    ) {
        let Some((group, index)) = applied else {
            return;
        };
        let g = self.system_shard(shard);
        if g.id() != group {
            return;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !g.wait_applied(index, left).await {
            debug!(
                group,
                index, "a forwarded system write had not applied here by its deadline"
            );
        }
    }

    pub(crate) async fn sys_propose(&self, cmd: &SystemCmd) -> Result<Value, ApiError> {
        let asked = tokio::time::Instant::now();
        self.sys_propose_until(cmd, true, asked, asked + SYSTEM_WRITE_TIMEOUT, true)
            .await
    }

    /// [`Node::sys_propose`] answered as soon as the write committed, also when this node
    /// forwarded it: for a write made on behalf of another (a tenant leader mirroring a
    /// forwarded command to root), whose caller catches up itself. Waiting here would hold the
    /// forwarding node's request past its own deadline while this replica lags.
    async fn sys_propose_committed(&self, cmd: &SystemCmd) -> Result<Value, ApiError> {
        let asked = tokio::time::Instant::now();
        self.sys_propose_until(cmd, true, asked, asked + SYSTEM_WRITE_TIMEOUT, false)
            .await
    }

    /// [`Node::sys_propose`], bringing the routed tenant or session group's
    /// replica of root in step first only when `sync` (the prejudge did not), all of it
    /// by `deadline`: long enough to ride out a system leader election, and never longer
    /// than the caller's `SYSTEM_WRITE_TIMEOUT` in all, syncs included. Bounded by the
    /// deadline, not by a count of tries, which a leaderless group used up in about 7.5 s
    /// (`a_system_write_waits_for_a_leader_until_its_deadline`). A write forwarded to another
    /// node's leader is answered once this node's replica applied it too, when `read_here`
    /// ([`Node::await_forwarded`]). A write that did not commit says how long it was waited for,
    /// from `asked`.
    async fn sys_propose_until(
        &self,
        cmd: &SystemCmd,
        sync: bool,
        asked: tokio::time::Instant,
        deadline: tokio::time::Instant,
        read_here: bool,
    ) -> Result<Value, ApiError> {
        cmd.check_id_lengths().map_err(rejected)?;
        let bytes =
            crate::system::encode_cmd(cmd).map_err(|e| ApiError::internal(&e.to_string()))?;
        let shard = self.shard_of(cmd);
        // A command bound for a tenant group must find it formed and seeded with
        // its org: an organization's first command can arrive before the node
        // has opened and seeded the tenant group its `CreateOrg` allocated (that
        // happens on the next reconcile). Wait for it, rather than fall back to
        // the root group, where role-aware apply refuses a command its area has
        // moved off root.
        // A session group verifies a sign-in against the account's passkeys:
        // bring its replica to the accounts the command names first.
        if let crate::system::shard::ShardId::Session(k) = &shard {
            self.host_session_by(*k, deadline).await;
            if sync && !keeps_shards_in_step(cmd) {
                let named = self.sys(|s| session_accounts(cmd, s));
                let _through = self.sync_session(*k, &named, deadline, read_here).await;
            }
        }
        if let crate::system::shard::ShardId::Tenant(org) = &shard {
            let _known = self.await_tenant_ready(org, deadline).await;
            // The tenant applies it against its replica of root's registries:
            // bring that replica to the root state this request read first.
            if sync && !keeps_shards_in_step(cmd) {
                let named = self.sys(|s| tenant_accounts(cmd, s));
                let _through = self.sync_tenant(org, deadline, &named, true).await?;
            }
        }
        for attempt in 0_u32.. {
            // A node that joined the system group meanwhile opens it now.
            if let crate::system::shard::ShardId::Session(k) = &shard {
                self.host_session_by(*k, deadline).await;
            }
            // Its session's group did not open here by the deadline.
            let Some(group) = self.writes_to(&shard) else {
                return Err(self.system_stalled(&shard, asked));
            };
            let Ok(written) = tokio::time::timeout_at(
                deadline,
                self.write_shard(&group, cmd, bytes.clone(), deadline),
            )
            .await
            else {
                return Err(self.system_stalled(&shard, asked));
            };
            match written {
                Ok((index, out)) => {
                    if let crate::system::shard::ShardId::Tenant(org) = &shard {
                        if !keeps_shards_in_step(cmd) {
                            self.mirror_tenant(org, index).await;
                        }
                    }
                    return output(&out).map_err(|e| rejected(&e));
                }
                Err(WriteError::NotLeader {
                    leader: Some((id, addr)),
                }) if id != self.config.node_id && !addr.is_empty() => {
                    // A leader that stopped answering holds the forward until the peer call
                    // gives up, long after the group elected another: stop waiting once this
                    // node sees one and send it there, within the write's deadline.
                    let body = serde_json::to_value(cmd).unwrap_or_default();
                    let forward = self.peer_post_applied(&addr, "internal/system", &body, deadline);
                    let moved = async {
                        while self.system_shard(&shard).status().leader == Some(id) {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    };
                    let forwarded = tokio::select! {
                        r = tokio::time::timeout_at(deadline, forward) => match r {
                            Ok(r) => Some(r),
                            Err(_) => return Err(self.system_stalled(&shard, asked)),
                        },
                        () = moved => None,
                    };
                    match forwarded {
                        None => {
                            debug!(attempt, leader = id, "system leader moved during a forward")
                        }
                        Some(Ok((v, applied))) => {
                            // Read-your-writes: this node answers once its own replica of the
                            // group applied the write, as it would had it led
                            // (<https://calimero-network.github.io/core/protocol/write-path/#forwarded-system-writes-are-read-where-they-were-asked>).
                            // A leader of an earlier release names no index: answered at once.
                            if read_here {
                                self.await_forwarded(&shard, applied, deadline).await;
                            }
                            // The leader mirrored a tenant's change to root
                            // before answering: read it here too.
                            if matches!(shard, crate::system::shard::ShardId::Tenant(_))
                                && !keeps_shards_in_step(cmd)
                            {
                                let _caught_up = self.sys_fresh().await;
                            }
                            return Ok(v);
                        }
                        Some(Err(e)) => match e.downcast::<ApiError>() {
                            Ok(api) if api.code != "UNAVAILABLE" => return Err(api),
                            _ => {}
                        },
                    }
                }
                Err(e @ WriteError::TooLarge { .. }) => return Err(status_of(&e)),
                Err(e) => debug!(attempt, error = %e, "system write not yet possible"),
            }
            if tokio::time::timeout_at(deadline, tokio::time::sleep(Duration::from_millis(150)))
                .await
                .is_err()
            {
                return Err(self.system_stalled(&shard, asked));
            }
        }
        Err(self.system_stalled(&shard, asked))
    }

    /// The `503` of a system write that did not commit by its deadline, waited for since
    /// `asked`, naming the group it was written to (root, or the session or
    /// tenant group `shard` routes to) as this node sees it:
    /// its leader, voters and learners, and on the leader the members whose
    /// log is behind. The write may still commit later; nothing here undoes it.
    fn system_stalled(
        &self,
        shard: &crate::system::shard::ShardId,
        asked: tokio::time::Instant,
    ) -> ApiError {
        use crate::system::shard::ShardId;
        let group = self.system_shard(shard);
        let status = group.status();
        let ids = |v: &[NodeId]| {
            v.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        // A session or tenant group this node hosts; root's when it hosts none.
        let which = match shard {
            ShardId::Session(k) if group.id() != self.system.id() => format!("session group {k}, "),
            ShardId::Tenant(_) if group.id() != self.system.id() => "tenant group, ".to_owned(),
            _ => String::new(),
        };
        let mut why = format!(
            "the system group did not commit this write in {} s ({which}leader {}, voters [{}], learners [{}]",
            asked.elapsed().as_secs(),
            status.leader.map_or_else(|| "none".to_owned(), |l| l.to_string()),
            ids(&status.voters),
            ids(&status.learners),
        );
        if status.is_leader {
            let metrics = group.metrics();
            let last = metrics.last_log_index.unwrap_or(0);
            let behind: Vec<NodeId> = metrics
                .replication
                .iter()
                .flatten()
                .filter(|(_, log)| log.map_or(0, |l| l.index) < last)
                .map(|(peer, _)| *peer)
                .collect();
            why.push_str(&format!(", behind the leader: [{}]", ids(&behind)));
        }
        why.push_str("); it may still apply once the group can commit");
        warn!(%why, "system write timed out");
        ApiError::unavailable(&why)
    }

    /// The voters and learners of app group `group` as this node's replica
    /// knows them; `None` when it does not host the group.
    #[must_use]
    pub fn group_members(&self, group: GroupId) -> Option<std::collections::BTreeSet<NodeId>> {
        let status = self.app_group(group)?.status();
        Some(
            status
                .voters
                .iter()
                .chain(status.learners.iter())
                .copied()
                .collect(),
        )
    }

    fn app_group(&self, group: GroupId) -> Option<Arc<Group<AppMachine>>> {
        self.apps.read().ok()?.get(&group).cloned()
    }

    /// The app's group, if this node is one of its replicas and its Raft core
    /// runs. A node the app moved off may still hold the group until reconcile
    /// drops it; it must forward instead of answering from a group it no longer
    /// belongs to. So must a replica whose core stopped (a disk error, an entry
    /// it could not apply): its state stays where the disk left it until the
    /// group restarts (`calimero_log::RESTART_FIRST`), while the others go on.
    /// Its copy may be empty, or held by an install: only for what asks who the replicas or the
    /// leader are.
    pub(crate) fn replica_group_even_empty(
        &self,
        app: &AppRecord,
    ) -> Option<Arc<Group<AppMachine>>> {
        if !app.replicas.contains(&self.config.node_id) {
            return None;
        }
        self.app_group(app.group).filter(|g| g.stopped().is_none())
    }

    /// [`Self::replica_group_even_empty`], unless this node is still getting its copy of the
    /// app or installs a newer one: then its requests go to another replica
    /// ([`Self::next_replica`]).
    pub(crate) fn replica_group(&self, app: &AppRecord) -> Option<Arc<Group<AppMachine>>> {
        self.replica_group_even_empty(app).filter(|g| has_copy(g))
    }

    /// Where `app`'s calls may be sent: its leader's address, when this node is a replica that
    /// does not lead the group and knows which node does. `None` when
    /// this node leads, holds no replica, or knows no leader. The API answers it as
    /// [`crate::api::LEADER_HEADER`], so a client sends its next request there instead of
    /// paying this node's forward
    /// ([Routing](https://calimero-network.github.io/core/protocol/write-path/)).
    pub(crate) fn app_leader_hint(&self, app: &AppRecord) -> Option<String> {
        let g = self.replica_group_even_empty(app)?;
        let status = g.status();
        if status.is_leader {
            return None;
        }
        let leader = status.leader.filter(|l| *l != self.config.node_id)?;
        self.addr_of(leader)
    }

    /// The address of a replica of `app` other than this node.
    pub(crate) fn other_replica(&self, app: &AppRecord) -> Option<String> {
        self.other_replicas(app).into_iter().next()
    }

    /// The address of the replica to pass a request on to: none of `tried`, until all of them
    /// were. The leader this node knows comes first, then the group's voters.
    pub(crate) fn next_replica(&self, app: &AppRecord, tried: &mut Vec<NodeId>) -> Option<String> {
        let (leader, voters) = self
            .replica_group_even_empty(app)
            .map(|g| g.status())
            .map_or((None, Vec::new()), |s| (s.leader, s.voters));
        let replicas: Vec<(NodeId, String)> =
            pass_on_order(&app.replicas, self.config.node_id, leader, &voters)
                .into_iter()
                .filter_map(|r| Some((r, self.addr_of(r)?)))
                .collect();
        if replicas.iter().all(|(r, _)| tried.contains(r)) {
            tried.clear();
        }
        let (id, addr) = replicas.into_iter().find(|(r, _)| !tried.contains(r))?;
        tried.push(id);
        Some(addr)
    }

    /// Bring this node's system replica up to what the cluster has committed,
    /// so a read here sees every write acknowledged anywhere (a read index:
    /// the leader confirms it leads and names its applied index, this node
    /// waits to apply it, at most `Config::read_wait`). Best effort: on no
    /// answer the read goes ahead; the result says whether this replica did
    /// catch up, for a caller that must not answer from a stale one.
    /// Callers that wait at the same moment share one round (`ReadRounds`).
    pub async fn sys_fresh(&self) -> bool {
        self.sys_fresh_index().await.1
    }

    /// [`Node::sys_fresh`], answering also the index the round named (`None`
    /// when no leader answered), for a request to carry to the other checks it
    /// makes ([`Node::sys_fresh_from`]), here or on the app's leader. A round of
    /// its own, or the leased one inside an access check (`Node::leased`).
    pub async fn sys_fresh_index(&self) -> (Option<u64>, bool) {
        self.sys_fresh_with(access_lease()).await
    }

    /// Run access check `check` under the read-index lease (`Config::sys_read_lease`):
    /// root's, the organizations' and the session groups' freshness helpers it calls reuse
    /// a round begun within the lease. A check that refuses (any error but `503`) is run again with
    /// no lease, every round its own, so the lease only ever delays a revocation, never a
    /// grant, a key, a session or anything else made through another node a moment ago
    /// ([Access is judged fresh](https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh)).
    /// Outside such a check every helper takes a round of its own, so code that looks again
    /// after a refresh (a passkey's origin, an organization made a moment ago, a session to
    /// revoke) never reads a leased state. A check inside another runs once: the outer one
    /// runs it again. Regressions: `access_gate::under_a_lease_*`.
    pub(crate) async fn leased<T, F, Fut>(&self, check: F) -> Result<T, ApiError>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<T, ApiError>>,
    {
        let lease = self.config.sys_read_lease;
        if lease.is_zero() || ACCESS_LEASE.try_with(|_| ()).is_ok() {
            return check().await;
        }
        match ACCESS_LEASE.scope(lease, check()).await {
            Ok(t) => Ok(t),
            // Behind a leased index, this replica is behind a newer one too.
            Err(e) if e.status == 503 => Err(e),
            Err(_) => ACCESS_LEASE.scope(Duration::ZERO, check()).await,
        }
    }

    /// Run an app's gate `check`, bounded as a whole: its rounds each wait
    /// [`Config::gate_wait`], and a refusal runs them again.
    pub(crate) async fn gated<T, F, Fut>(&self, check: F) -> Result<T, ApiError>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<T, ApiError>>,
    {
        let wait = self.config.gate_wait();
        let judged = CATCH_UP_WAIT.scope(wait, self.leased(check));
        tokio::time::timeout(wait, judged)
            .await
            .unwrap_or_else(|_| Err(behind()))
    }

    /// How long a freshness helper waits here: [`Config::gate_wait`] in an app's gate, else
    /// `Config::read_wait`.
    fn catch_up_wait(&self) -> Duration {
        CATCH_UP_WAIT
            .try_with(|wait| *wait)
            .unwrap_or(self.config.read_wait)
    }

    /// [`Node::sys_fresh_index`] with a read-index lease of `lease` (zero: a
    /// round of its own).
    pub(crate) async fn sys_fresh_with(&self, lease: Duration) -> (Option<u64>, bool) {
        let wait = CatchUp::on(None);
        let (index, caught_up) = self.sys_round_applied(lease).await;
        (index, wait.ended(caught_up))
    }

    /// [`Node::sys_fresh_with`], its failure not counted.
    async fn sys_round_applied(&self, lease: Duration) -> (Option<u64>, bool) {
        let index = self.sys_round(lease).await;
        let caught_up = match index {
            Some(i) => self.system.wait_applied(i, self.catch_up_wait()).await,
            None => false,
        };
        (index, caught_up)
    }

    /// Fresh system state for a request whose read-index round already named
    /// `index` (`Principal::sys_index`, `CallRequest::sys_index`): wait to
    /// apply it here, with no round of its own. `None`: run a round
    /// ([`Node::sys_fresh`]).
    ///
    /// Why that is as fresh as a round of its own: a round answers the system
    /// leader's applied index after it confirmed it still leads, and a caller
    /// takes only a round begun after it arrived (`ReadRounds`), so every
    /// system write committed before the request arrived is at or below
    /// `index`. Raft's log matching makes the entries up to `index` the same on
    /// every replica, and a replica's applied index only grows, so a state at
    /// or past `index`, on this node or any other, holds each of those writes:
    /// the removal, revocation or demotion committed before the request is
    /// seen by every check made for it. A write committed after the request
    /// arrived is concurrent with it, and either order is linearizable. When
    /// this replica cannot apply `index` in `Config::read_wait`, a round of its
    /// own would name an index at least as high, which it could not apply
    /// either; the result says so, as `sys_fresh`'s does.
    pub async fn sys_fresh_from(&self, index: Option<u64>) -> bool {
        match index {
            Some(i) => {
                let wait = CatchUp::on(None);
                wait.ended(self.system.wait_applied(i, self.catch_up_wait()).await)
            }
            None => self.sys_fresh().await,
        }
    }

    /// [`Node::sys_fresh`] that never goes ahead on its own: true only once this
    /// replica applied the index of a round begun after the call, so its state holds
    /// every system write committed before; a round no leader answers is tried again
    /// every [`SYS_FRESH_RETRY`] until its wait has passed (`Config::read_wait`, or an
    /// app's gate's). For what is judged with no request to answer, an event stream
    /// (`api::local_events`), which ends rather than judge on a state a removal may postdate.
    pub async fn sys_caught_up(&self) -> bool {
        self.sys_caught_up_index(self.catch_up_wait()).await.1
    }

    /// [`Node::sys_caught_up`] whose last round begins within `wait`, answering also the index a
    /// leader named (`None`: none answered).
    pub(crate) async fn sys_caught_up_index(&self, wait: Duration) -> (Option<u64>, bool) {
        // One wait, however many rounds it takes.
        let one = CatchUp::on(None);
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let (index, caught_up) = self.sys_round_applied(access_lease()).await;
            if index.is_some() || tokio::time::Instant::now() >= deadline {
                return (index, one.ended(caught_up));
            }
            tokio::time::sleep(SYS_FRESH_RETRY).await;
        }
    }

    /// Whether this node caught up with root as of the call, within `Config::read_wait`.
    /// Refusals share their rounds, begun at least [`REFUSAL_ROUND_EVERY`] apart.
    pub(crate) async fn caught_up_to_refuse(&self) -> bool {
        let wait = CatchUp::on(None);
        let caught_up = async {
            let round = self.refusal_rounds.round(self.sys_round(Duration::ZERO));
            match round.await {
                Some(i) => self.system.wait_applied(i, self.config.read_wait).await,
                None => false,
            }
        };
        let caught_up = tokio::time::timeout(self.config.read_wait, caught_up).await;
        wait.ended(caught_up.unwrap_or(false))
    }

    /// The index of a read-index round begun after this caller arrived,
    /// shared with the callers waiting at the same moment (`ReadRounds`).
    async fn sys_round(&self, lease: Duration) -> Option<u64> {
        #[cfg(feature = "testing")]
        if self
            .probes
            .system_outage
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return None;
        }

        let _prev = self
            .sys_checks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // A check served from a leased index runs no round of its own
        // (`Config::sys_read_lease`).
        self.sys_reads
            .round(lease, Box::pin(self.sys_read_index()))
            .await
    }

    /// One read-index round: the system leader's applied index, once it has
    /// confirmed it leads. `None` when no leader answers.
    async fn sys_read_index(&self) -> Option<u64> {
        let _prev = self
            .sys_rounds
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.index_of_leader(&self.system, read_index::IndexOf::Root)
            .await
    }

    /// The registered nodes whose attested release is older than this node's own,
    /// or that could not be attested, with what each named (`None`): until there are
    /// none, a setting only this release knows is not written, as `base_seq` is
    /// gated on the replicas' releases. An older node would drop the setting
    /// from what it applies, and its snapshots would bring it back to its default.
    pub async fn nodes_behind_release(&self) -> Vec<(NodeId, Option<String>)> {
        let own = self.own_release();
        let ids: Vec<NodeId> = self.sys(|s| {
            s.fleet
                .nodes
                .keys()
                .filter(|id| !s.fleet.removed_nodes.contains(id))
                .copied()
                .collect()
        });
        let releases = futures_util::future::join_all(
            ids.iter()
                .map(|id| async move { (*id, self.release_of_node(*id).await) }),
        )
        .await;
        releases
            .into_iter()
            .filter(|(_, r)| {
                r.as_deref().is_none_or(|r| {
                    crate::system::compare_versions(r, &own) == std::cmp::Ordering::Less
                })
            })
            .collect()
    }

    /// `409 UPGRADE_PENDING` while a registered node runs an older release: the gate for a
    /// cluster-wide write (`what`) that only this release understands.
    pub async fn require_current_release(&self, what: &str) -> Result<(), ApiError> {
        let behind = self.nodes_behind_release().await;
        if behind.is_empty() {
            return Ok(());
        }
        Err(upgrade_pending(what, &self.own_release(), &behind))
    }

    /// The release node `id` runs, as its verified attestation names it (this
    /// node's own for itself), attesting the node first if this one has not
    /// yet. `None` when it cannot be attested.
    pub async fn release_of_node(&self, id: NodeId) -> Option<String> {
        if id == self.config.node_id {
            return Some(self.own_release());
        }
        if self.sys(|s| s.job_nodes().any(|n| n.id == id)) {
            return self.job_attestation(id).await.ok().map(|p| p.release);
        }
        let addr = self.sys(|s| s.fleet.nodes.get(&id).map(|n| n.addr.clone()))?;
        if self.peers.release_at(&addr).is_none() {
            // Any sealed request attests it.
            let _ = self
                .peer_post(&addr, "internal/system/index", &json!({}))
                .await;
        }
        self.peers.release_at(&addr)
    }

    /// Whether the peer at `addr` may be sent `group`'s data: its attested
    /// release must be one the app's owner approved (requirement: no
    /// operator-driven upgrade reaches an app's data without that approval).
    /// The system group goes to every attested peer.
    async fn may_send(&self, addr: &str, group: GroupId) -> bool {
        if group == SYSTEM_GROUP {
            return true;
        }
        // Every heartbeat of every app group asks this: an index probe and a
        // cached decision ([`SystemMachine::group_may_hold`]), no scan or clone.
        if self.sys_machine(|m| m.app_of_group(group).is_none()) {
            return true;
        }
        if self.peers.release_at(addr).is_none() {
            // Not attested yet: any sealed request attests it.
            let _ = self
                .peer_post(addr, "internal/system/index", &json!({}))
                .await;
        }
        let release = self.peers.release_at(addr);
        // An app deleted meanwhile has no data left to send.
        self.sys_machine(|m| m.group_may_hold(group, release.as_deref()))
            .unwrap_or(true)
    }

    /// Whether a node attested on `release` may be given K_c. K_c opens every
    /// app's data at rest, so every app's approver must have approved it
    /// ([`SystemState::release_may_hold_every_app`]), judged on fresh state
    /// (`fresh`: this node's is, [`Node::sys_fresh`]). This node's own release
    /// needs no approval: that image holds K_c already (so a withdrawn release's
    /// lost node can be replaced). Before genesis, only this node's own release
    /// gets it.
    ///
    /// Spec: [The cluster key](https://calimero-network.github.io/core/protocol/encryption/#the-cluster-key-k_c)
    pub fn may_give_cluster_key(&self, release: &str, fresh: bool) -> bool {
        release == self.own_release()
            || fresh
                && self.sys(|s| {
                    !crate::cluster_key::is_being_founded(s)
                        && s.release_may_hold_every_app(release)
                })
    }

    /// A session token for `claims`, signed with this node's receipt key
    /// (attested with `purpose=receipts`), naming this node as its issuer.
    #[must_use]
    pub fn mint_session(&self, mut claims: calimero_identity::SessionClaims) -> String {
        claims.node = self.config.node_id;
        claims.key = calimero_identity::b64url(&self.receipt_public());
        calimero_identity::mint_session(&self.receipt_key.to_bytes(), &claims)
    }

    /// This node's receipt key (Ed25519 public).
    #[must_use]
    pub fn receipt_public(&self) -> [u8; 32] {
        self.receipt_key.verifying_key().to_bytes()
    }

    /// A receipt for `result`, entry `index` of `app_id`, signed by this node.
    #[must_use]
    pub fn receipt(
        &self,
        app_id: &str,
        index: u64,
        result: &Value,
    ) -> calimero_client::attest::Receipt {
        use calimero_client::attest::Receipt;
        use ed25519_dalek::Signer;
        let result_hash = Receipt::hash_result(result);
        let msg = Receipt::message(app_id, index, &result_hash, self.config.node_id);
        Receipt {
            app: app_id.to_owned(),
            index,
            result_hash,
            node: self.config.node_id,
            key: hex::encode(self.receipt_public()),
            signature: hex::encode(self.receipt_key.sign(&msg).to_bytes()),
        }
    }

    /// A proof that the passkey session of `account` asked this node to bind
    /// `nonce` for `audience`, valid for `ttl` seconds, signed with this
    /// node's receipt key (`POST /auth/account-proof`); `org` only once the
    /// caller checked that `account` administers it.
    #[must_use]
    pub fn account_proof(
        &self,
        account: &str,
        nonce: &str,
        audience: &str,
        org: Option<String>,
        ttl: u64,
    ) -> calimero_client::attest::AccountProof {
        use calimero_client::attest::{AccountProof, AccountStatement};
        use ed25519_dalek::Signer;
        let issued_at = crate::types::now_secs();
        let statement = AccountStatement {
            cluster: self.config.cluster.clone(),
            node: self.config.node_id,
            account: account.to_owned(),
            nonce: nonce.to_owned(),
            audience: audience.to_owned(),
            issued_at,
            expires_at: issued_at + ttl,
            org,
        };
        let signature = self.receipt_key.sign(&statement.message());
        AccountProof {
            statement,
            key: hex::encode(self.receipt_public()),
            signature: hex::encode(signature.to_bytes()),
        }
    }

    /// A job's receipt of `app` built from `source` as `version`, with this node's receipt key's
    /// signature over it (`calimero_client::receipt::job_receipt_message`).
    ///
    /// # Errors
    /// The receipt does not serialize.
    pub fn signed_job_receipt(
        &self,
        app: &str,
        version: u32,
        source: &crate::component::job_receipts::JobReceiptSource,
    ) -> Result<SignedJobReceipt, ApiError> {
        self.job_receipt_signer(app).sign(version, source)
    }

    /// A signer for `app`'s job receipts that outlives this borrow, for a view's host call.
    #[must_use]
    pub fn job_receipt_signer(&self, app: &str) -> JobReceiptSigner {
        JobReceiptSigner {
            cluster: hex::encode(self.cluster_identity()),
            node: self.config.node_id,
            key: self.receipt_key.clone(),
            app: app.to_owned(),
        }
    }

    /// The mero-tee release this node runs, as its attestation names it.
    #[must_use]
    pub fn own_release(&self) -> String {
        self.config
            .tee_release
            .clone()
            .unwrap_or_else(|| self.config.release.clone())
    }

    /// Read the system state, waiting up to two seconds for `f` to find
    /// something: a write committed through another node may not have been
    /// applied here yet (read-your-writes across nodes).
    pub async fn sys_until<T>(&self, f: impl Fn(&SystemState) -> Option<T>) -> Option<T> {
        let mut applied = self.system.subscribe_applied();
        let deadline = tokio::time::Instant::now() + self.config.read_wait;
        loop {
            if let Some(v) = self.sys(&f) {
                return Some(v);
            }
            if tokio::time::timeout_at(deadline, applied.changed())
                .await
                .is_err()
            {
                return self.sys(&f);
            }
        }
    }

    /// The app record, as applied here (waiting briefly for a fresh one).
    /// An app's id from either its id or its context id, hex (`SHA-256(app_id)`):
    /// the id SDK 0.12 apps saw and handed to each other and to their users, so
    /// either names the app here. A component reads its id with `env::app_id()`.
    #[must_use]
    pub fn canonical_app_id(&self, id: &str) -> String {
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return id.to_owned();
        }
        let wanted = id.to_ascii_lowercase();
        self.sys(|s| {
            s.apps
                .records
                .keys()
                .find(|a| hex::encode(calimero_identity::sha256(a.as_bytes())) == wanted)
                .cloned()
        })
        .unwrap_or_else(|| id.to_owned())
    }

    /// One not found here is looked for on a state that caught up with the
    /// system leader ([`Node::sys_fresh_index`]), which holds every app made
    /// before the request: missing there, it is missing, answered at once.
    /// Only when no leader answers does it wait for one ([`Node::sys_until`]).
    pub async fn app(&self, app_id: &str) -> Result<AppRecord, ApiError> {
        let find = |s: &SystemState| s.apps.records.get(app_id).cloned();
        let found = match self.app_here(app_id) {
            Some(app) => Some(app),
            None => match self.sys_fresh_index().await {
                (Some(_), _) => self.sys(find),
                (None, _) => self.sys_until(find).await,
            },
        };
        found.ok_or_else(|| ApiError::not_found("no such app"))
    }

    /// App `app_id`'s record as of root (`sys_index`, `Principal::sys_index`) and a read-index
    /// round of its organization's tenant group ([`Node::org_fresh_from`]), and whether both
    /// were applied here. The record is read again once the round is in, so a change committed before the request (a transfer, a
    /// grant) is in the record a route judges and answers, not only in the organization
    /// it reads beside it ([reads](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/reads.mdx)).
    pub(crate) async fn fresh_app(
        &self,
        app_id: &str,
        sys_index: Option<u64>,
    ) -> Result<(AppRecord, bool), ApiError> {
        let org = self.app(app_id).await?.org;
        let caught_up = self.org_fresh_from(sys_index, &org).await;
        let app = self.app(app_id).await?;
        // Moved during the wait: the round was the former organization's.
        let same = app.org == org && !self.left_unseen(app_id);
        Ok((app, caught_up && same))
    }

    /// [`Node::fresh_app`], or `503` when this node could not apply the rounds in time.
    pub(crate) async fn app_caught_up(
        &self,
        app_id: &str,
        sys_index: Option<u64>,
    ) -> Result<AppRecord, ApiError> {
        let (app, caught_up) = self.fresh_app(app_id, sys_index).await?;
        require_caught_up(caught_up)?;
        Ok(app)
    }

    /// App `app_id`'s record as this node holds it. The app's own tenant group is authoritative
    /// for it, and is what a request read its organization from: read there when this node
    /// hosts it, so the two reads come from one log.
    pub(crate) fn app_here(&self, app_id: &str) -> Option<AppRecord> {
        self.tenant_app(app_id)
            .or_else(|| self.sys(|s| s.apps.records.get(app_id).cloned()))
    }

    /// Whether `app_id`'s record as this node holds it names another group than `group`: a restore
    /// or an undo gave it that one.
    fn left_for(&self, app_id: &str, group: GroupId) -> bool {
        self.app_here(app_id).is_some_and(|a| a.group != group)
    }

    /// [`Self::left_for`] once this node is as far as `sys_index` and `org_index`, or a round of
    /// its own; asked of its organization's leader where this node holds no copy. `None`: unknown.
    async fn left_now(
        &self,
        app_id: &str,
        group: GroupId,
        (sys_index, org_index): (Option<u64>, Option<OrgIndex>),
    ) -> Option<bool> {
        if (self.app_here(app_id)).is_some_and(|a| self.reads_org_remotely(&a.org)) {
            let now = Box::pin(self.app_now(app_id, &[]));
            let now = tokio::time::timeout(self.config.read_wait, now).await;
            let (now, _org) = now.ok()?.ok()?;
            return Some(now.group != group);
        }
        let caught_up = self.caught_up_for(app_id, sys_index, org_index).await;
        caught_up.then(|| self.left_for(app_id, group))
    }

    async fn start_app_group_if_replica(&self, group: GroupId) -> bool {
        let app = self.sys(|s| s.apps.records.values().find(|a| a.group == group).cloned());
        match app {
            Some(app)
                if app.replicas.contains(&self.config.node_id)
                    && !app.restore.as_ref().is_some_and(|r| r.awaits_backup()) =>
            {
                self.ensure_app_group(&app).await.is_ok()
            }
            _ => false,
        }
    }

    /// Start the copies this node kept over a restart that their apps' records do not name it
    /// for: their groups may need its vote, and say whether it is out ([`Self::out_of`]).
    async fn start_stored_groups(&self) {
        let stored = (self.stored_groups.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for group in stored {
            let app = self.sys_machine(|m| m.app_of_group(group).cloned());
            let Some(app) = app.filter(|a| !a.restore.as_ref().is_some_and(|r| r.awaits_backup()))
            else {
                continue;
            };
            match self.ensure_app_group(&app).await {
                Ok(_) => {
                    let _started = (self.stored_groups.lock())
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&group);
                }
                Err(e) => warn!(app = %app.app_id, error = %e, "could not start a kept app group"),
            }
        }
    }

    async fn ensure_app_group(&self, app: &AppRecord) -> eyre::Result<Arc<Group<AppMachine>>> {
        if let Some(g) = self.app_group(app.group) {
            return Ok(g);
        }
        let _starting = self.starting.lock().await;
        if let Some(g) = self.app_group(app.group) {
            return Ok(g);
        }
        let mut machine = AppMachine::new(app.app_id.clone());
        machine.newly_listed = Some(Arc::clone(&self.newly_listed));
        let g = self.engine.start_group(app.group, machine).await?;
        g.set_read_lease(self.app_read_lease_now());
        let _prev = self
            .apps
            .write()
            .map_err(|e| eyre::eyre!("{e}"))?
            .insert(app.group, Arc::clone(&g));
        // Only `replicas[0]` initializes: at creation the node that forms the
        // group, later one that holds it already (openraft refuses to
        // initialize a node with a vote or a log, which `initialize` treats as
        // done). A move keeps the current replicas first (`api::ops::move_replicas`),
        // so a node that has not joined yet never forms a group of its own.
        if app.replicas.first() == Some(&self.config.node_id) {
            // A restore's seed forms the new group alone: it seeds the state,
            // then adds the others (`restore`).
            let members = if app.restore.is_some() {
                &app.replicas[..1]
            } else {
                &app.replicas[..]
            };
            let voters: BTreeMap<NodeId, String> = self.sys(|s| {
                members
                    .iter()
                    .filter_map(|id| s.fleet.nodes.get(id).map(|n| (*id, n.addr.clone())))
                    .collect()
            });
            g.initialize(voters).await?;
        }
        info!(app = %app.app_id, group = app.group, "hosting app group");
        self.warm_named_target(app);
        Ok(g)
    }

    /// Host an organization's tenant system group, forming it when this node is
    /// its initializer. Tenant groups are hosted by the system voters and
    /// mirror the system group's membership; the voter at `group % voters` forms the
    /// group (another once it waited [`FOUNDER_HEAD_START`], any of root's recorded founding
    /// voters once it waited `Node::founding_grace`), and the others host their own replica
    /// on their next reconcile, Raft bringing them in (openraft treats an already-formed
    /// group as done).
    /// A later slice spreads a tenant group's voters across zones instead of
    /// pinning them to the system voters
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    async fn ensure_tenant_group(
        &self,
        org: &crate::types::OrgId,
        group: GroupId,
    ) -> eyre::Result<Arc<Group<SystemMachine>>> {
        let hosted = self
            .tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(org)
            .cloned();
        if let Some(g) = hosted {
            if !self.sys(|s| s.formed_groups.contains(&g.id())) {
                self.initialize_on_system_voters(&g).await;
            }
            return Ok(g);
        }
        let starting = self.starting.lock().await;
        if let Some(g) = self
            .tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(org)
            .cloned()
        {
            return Ok(g);
        }
        let machine = SystemMachine::new(
            self.config.cluster.clone(),
            crate::system::shard::ShardId::Tenant(org.clone()),
        );
        let g = self.engine.start_group(group, machine).await?;
        let _prev = self
            .tenants
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(org.clone(), Arc::clone(&g));
        // Not under `starting` (see `ensure_session_group`).
        drop(starting);
        self.initialize_on_system_voters(&g).await;
        info!(org = %org, group, "hosting tenant group");
        Ok(g)
    }

    /// Wait for `account`'s turn to make an API key on this node, so its quota
    /// check, follow-ups and `CreateApiKey` never interleave with another's.
    pub async fn api_key_turn(self: &Arc<Self>, account: &str) -> KeyTurn {
        let turn = Arc::clone(
            self.api_key_turns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(account.to_owned())
                .or_default(),
        );
        let held = Arc::clone(&turn).lock_owned().await;
        KeyTurn {
            node: Arc::clone(self),
            account: account.to_owned(),
            turn,
            _held: held,
        }
    }

    /// Take out of `app`'s group, on its leader, the learners its record does not name: a move
    /// that dropped them as voters ended without doing it. One under way names old and new nodes.
    /// In a task of its own, as a group without a majority would hold up the pass.
    fn take_out_dropped(&self, app: &AppRecord, g: &Arc<Group<AppMachine>>) {
        let dropped = |g: &Group<AppMachine>, app: &AppRecord| -> BTreeSet<NodeId> {
            let learners = g.status().learners.into_iter();
            learners.filter(|id| !app.replicas.contains(id)).collect()
        };
        if !g.status().is_leader || dropped(g, app).is_empty() {
            return;
        }
        let Some(me) = self.shared() else {
            return;
        };
        let (app_id, g) = (app.app_id.clone(), Arc::clone(g));
        self.spawn_until_stopped(async move {
            // Before the guard: a leader without a majority must not keep a restore out.
            if me.members_led_here(&[g.id()].into()).await.is_empty() {
                return;
            }
            let Some(_moving) = me.begin_move(&app_id) else {
                return;
            };
            // The record as of now, not as of before the guard.
            let Ok(app) = me.app_caught_up(&app_id, None).await else {
                return;
            };
            let _held = me.move_step("taking out").await;
            let gone = g.remove_learners(dropped(&g, &app), take_out_deadline());
            if let Err(e) = gone.await {
                debug!(app = %app_id, error = %e, "nodes the app left stay learners for now");
            }
        });
    }

    /// The app groups hosted here that the app has left, as records read fresh say: an older one
    /// may name where the app was before it came back here, and this copy may be the only one.
    /// Of all of them, or of `only`.
    async fn app_groups_left(&self, only: Option<GroupId>) -> Vec<GroupId> {
        #[cfg(feature = "testing")]
        if crate::testing::app_groups_kept(&self.config.data_dir) {
            return Vec::new();
        }
        if self.app_groups_not_here(only).is_empty() || !self.sys_caught_up().await {
            return Vec::new();
        }
        // Root only mirrors an app's record: its organization's own group says where it is.
        let orgs: BTreeSet<crate::types::OrgId> = (self.app_groups_not_here(only).into_iter())
            .filter_map(|(_, org)| org)
            .collect();
        let behind = futures_util::future::join_all(orgs.into_iter().map(|org| async move {
            let caught_up = !self.meant_to_hold(&org) || self.org_fresh(&org).await;
            (!caught_up).then_some(org)
        }))
        .await;
        let behind: BTreeSet<_> = behind.into_iter().flatten().collect();
        (self.app_groups_not_here(only).into_iter())
            .filter(|(_, org)| org.as_ref().is_none_or(|org| !behind.contains(org)))
            .map(|(group, _)| group)
            .collect()
    }

    /// The app groups hosted here whose app's record, as applied here, names other nodes only,
    /// with its organization, or is gone. One its group just kept here ([`Self::out_of`]) is left
    /// out for a while, or until the record names this node again.
    fn app_groups_not_here(
        &self,
        only: Option<GroupId>,
    ) -> Vec<(GroupId, Option<crate::types::OrgId>)> {
        let me = self.config.node_id;
        let hosted: Vec<Arc<Group<AppMachine>>> = self
            .apps
            .read()
            .map(|a| a.values().cloned().collect())
            .unwrap_or_default();
        let now = tokio::time::Instant::now();
        let mut kept = (self.copies_kept.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        kept.retain(|_, until| *until > now);
        (hosted.into_iter())
            .filter(|g| only.is_none_or(|id| g.id() == id))
            .filter_map(|g| {
                // One index probe per hosted group, not a scan of every app.
                let Some(root) = self.sys_machine(|m| m.app_of_group(g.id()).cloned()) else {
                    return Some((g.id(), None));
                };
                let own = self.hosted_tenant(&root.org).is_some_and(|t| {
                    t.read_local(|m, _| {
                        (m.state.apps.records.get(&root.app_id))
                            .is_some_and(|a| a.replicas.contains(&me))
                    })
                });
                if own || root.replicas.contains(&me) {
                    let _back = kept.remove(&g.id());
                    return None;
                }
                (!kept.contains_key(&g.id())).then_some((g.id(), Some(root.org)))
            })
            .collect()
    }

    /// Of `groups`, whose apps' records name other nodes, those this node is out of: their leader
    /// says so, or no app uses the group any more. Without an answer, or with two that differ,
    /// this node keeps its copy, as a voter that lost its log could cost writes the group
    /// acknowledged. It asks itself too: a leader its majority confirms is not out.
    async fn out_of(&self, groups: Vec<GroupId>) -> Vec<GroupId> {
        let me = self.config.node_id;
        let (mut out, mut copies, mut asked) = (Vec::new(), Vec::new(), Vec::new());
        let mut asks: BTreeMap<NodeId, BTreeSet<GroupId>> = BTreeMap::new();
        for group in groups.into_iter().take(MEMBERS_PER_ASK) {
            let Some(app) = self.sys_machine(|m| m.app_of_group(group).cloned()) else {
                out.push(group);
                continue;
            };
            if let Some(g) = self.app_group(group) {
                copies.push((group, app.replicas, g));
            }
        }
        let known = copies.into_iter().map(|(group, named, g)| async move {
            let knows = tokio::time::timeout(MEMBERS_WAIT, g.known_members()).await;
            (group, named, knows)
        });
        let kept_for = |group, wait| {
            if let Ok(mut kept) = self.copies_kept.lock() {
                let _before = kept.insert(group, tokio::time::Instant::now() + wait);
            }
        };
        for (group, named, knows) in futures_util::future::join_all(known).await {
            let Ok(Ok(knows)) = knows else {
                kept_for(group, ASK_AGAIN);
                continue;
            };
            for id in (knows.iter().flatten().copied()).chain(named) {
                if id != me {
                    let _new = asks.entry(id).or_default().insert(group);
                }
            }
            asked.push((group, knows));
        }
        let led = asked.iter().map(|(group, _)| *group).collect();
        let (answers, led) = tokio::join!(self.ask_members(asks), self.members_led_here(&led));
        for (group, knows) in asked {
            let mut again = ASK_AGAIN;
            if led
                .get(&group)
                .is_some_and(|members| members.contains_key(&me))
            {
                warn!(group, "this node leads an app's group whose record names other nodes: send the app's move again");
                again = WARN_UNNAMED_EVERY;
            }
            let said = || (answers.values().chain([&led])).filter_map(|a| a.get(&group));
            if says_out(me, knows.as_ref(), said()) {
                out.push(group);
                continue;
            }
            if says_out(me, None, said()) {
                let members: Vec<_> = said().flat_map(|m| m.keys()).collect();
                warn!(group, ?members, knows = ?knows.iter().flatten().collect::<Vec<_>>(), "a copy of an app's group stays: the group's leader names no node this copy knows");
                again = WARN_UNNAMED_EVERY;
            }
            kept_for(group, again);
        }
        out
    }

    /// What each node answers about the groups `asks` names for it ([`Self::members_led_here`]).
    async fn ask_members(
        &self,
        asks: BTreeMap<NodeId, BTreeSet<GroupId>>,
    ) -> BTreeMap<NodeId, BTreeMap<GroupId, Members>> {
        let asked = asks.into_iter().map(|(id, groups)| async move {
            let addr = self.sys(|s| s.fleet.nodes.get(&id).map(|n| n.addr.clone()))?;
            let ask = json!({ "groups": groups });
            let said = self.peer_post(&addr, "internal/app-members", &ask);
            let said = tokio::time::timeout(MEMBERS_WAIT, said).await.ok()?.ok()?;
            Some((id, serde_json::from_value(said).ok()?))
        });
        let said = futures_util::future::join_all(asked).await;
        said.into_iter().flatten().collect()
    }

    /// The node that leads app group `group`, as its majority confirms, and the group's members,
    /// wherever the app's record says it is. Refused where leaders still name different members
    /// after an election: two groups run under one id, and a move could end the one with the data.
    pub(crate) async fn app_group_leader(
        &self,
        group: GroupId,
    ) -> Result<Option<(NodeId, Members)>, ApiError> {
        let me = self.config.node_id;
        let one = BTreeSet::from([group]);
        let mut pause = Some(Duration::from_millis(self.config.raft.election_max_ms));
        loop {
            let others: Vec<NodeId> = self.sys(|s| s.fleet.nodes.keys().copied().collect());
            let asks = (others.into_iter().filter(|id| *id != me))
                .map(|id| (id, one.clone()))
                .collect();
            let (mut said, here) =
                tokio::join!(self.ask_members(asks), self.members_led_here(&one));
            let _none = said.insert(me, here);
            let led: BTreeMap<NodeId, Members> = (said.into_iter())
                .filter_map(|(id, mut groups)| Some((id, groups.remove(&group)?)))
                .collect();
            if led.values().collect::<BTreeSet<_>>().len() <= 1 {
                return Ok(led.into_iter().next());
            }
            let Some(pause) = pause.take() else {
                let led: Vec<_> = (led.iter())
                    .map(|(id, members)| format!("node {id} leads nodes {:?}", members.keys()))
                    .collect();
                let said = format!(
                    "two groups hold this app: {}; move nothing and keep every copy",
                    led.join(", ")
                );
                return Err(ApiError::new(409, "APP_GROUP_SPLIT", &said));
            };
            tokio::time::sleep(pause).await;
        }
    }

    /// Ask each of `joining`, which a move of `app` adds to `g`, to wait for the group's leader
    /// ([`Self::await_app_leader`]). Only a leader its majority confirms asks, and only nodes that
    /// are no members; one that does not take it (an earlier release) joins as it is.
    pub(crate) async fn ask_to_await_leader(
        &self,
        app: &str,
        g: &Group<AppMachine>,
        joining: &[(NodeId, String)],
    ) -> Result<(), calimero_log::WriteError> {
        let members = g.confirmed_members().await?;
        let body = json!({ "app": app, "group": g.id() });
        let asks = (joining.iter().filter(|(id, _)| !members.contains_key(id))).map(|(id, addr)| {
            let asked = self.peer_post(addr, "internal/await-leader", &body);
            async move {
                match tokio::time::timeout(MEMBERS_WAIT, asked).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => debug!(app, node = id, error = %e, "a joining node does not wait for the leader"),
                    Err(_) => debug!(app, node = id, "a joining node did not answer in time"),
                }
            }
        });
        let _asked = futures_util::future::join_all(asks).await;
        Ok(())
    }

    /// Wait for the leader `from` of `group`, which a move of app `app_id` under way brings to
    /// this node: a copy left here stands for no election meanwhile, so the leader keeps its lead.
    pub(crate) async fn await_app_leader(
        &self,
        app_id: &str,
        group: GroupId,
        from: NodeId,
    ) -> Result<bool, ApiError> {
        // A node a move brings the app to may hold no copy of its organization, and reads root's mirror.
        self.require_fresh(None).await?;
        let org = self.app(app_id).await?.org;
        require_caught_up(!self.meant_to_hold(&org) || self.org_fresh(&org).await)?;
        let app = self.app(app_id).await?;
        let named = [self.config.node_id, from]
            .iter()
            .all(|id| app.replicas.contains(id));
        if app.group != group || app.moving.is_none() || !named {
            return Err(ApiError::conflict(
                "no move under way brings the app to this node",
            ));
        }
        let g = (self.ensure_app_group(&app).await)
            .map_err(|e| ApiError::unavailable(&format!("the app's group did not start: {e}")))?;
        (g.wait_for_leader(LEADER_HEARD_WITHIN).await)
            .map_err(|e| ApiError::unavailable(&format!("the app's group did not answer: {e}")))
    }

    /// The members of each of `groups` that this node leads, confirmed by a majority of it
    /// ([`Group::confirmed_members`]).
    pub(crate) async fn members_led_here(
        &self,
        groups: &BTreeSet<GroupId>,
    ) -> BTreeMap<GroupId, Members> {
        #[cfg(feature = "testing")]
        if crate::testing::unconfirmed(&self.config.data_dir) {
            return BTreeMap::new();
        }
        let led = (groups.iter())
            .filter_map(|id| self.app_group(*id))
            .filter(|g| g.status().is_leader);
        let said = led.map(|g| async move {
            let members = tokio::time::timeout(MEMBERS_WAIT / 2, g.confirmed_members()).await;
            Some((g.id(), members.ok()?.ok()?))
        });
        let said = futures_util::future::join_all(said).await;
        said.into_iter().flatten().collect()
    }

    /// Claim `app` for a replica move or a restore: `None` while another one of it runs
    /// here. The claim ends when the guard drops.
    #[must_use]
    pub fn begin_move(self: &Arc<Self>, app: &str) -> Option<MoveGuard> {
        let mut moving = self
            .moving
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !moving.insert(app.to_owned()) {
            return None;
        }
        Some(MoveGuard {
            node: Arc::clone(self),
            app: app.to_owned(),
        })
    }

    /// Claim `app` for an upgrade: `None` while another upgrade of it runs here. The claim ends
    /// when the guard drops.
    pub(crate) fn begin_upgrade(self: &Arc<Self>, app: &str) -> Option<UpgradeGuard> {
        let mut upgrading =
            (self.upgrading.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        upgrading.insert(app.to_owned()).then(|| UpgradeGuard {
            node: Arc::clone(self),
            app: app.to_owned(),
        })
    }

    /// On the system leader: every registered node that is not yet in the
    /// system group joins it as a learner (a node `/ops/nodes` added to a
    /// running cluster), and catches up from the log or a snapshot; then it
    /// knows the directory and can host app replicas. Runs in the background,
    /// one join per node at a time.
    fn admit_registered_nodes(&self) {
        let Some(me) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        let status = self.system_status();
        let members: std::collections::BTreeSet<NodeId> = status
            .voters
            .iter()
            .chain(status.learners.iter())
            .copied()
            .collect();
        let newcomers: Vec<(NodeId, String)> = self.sys(|s| {
            s.replica_nodes()
                .filter(|n| !members.contains(&n.id))
                .map(|n| (n.id, n.addr.clone()))
                .collect()
        });
        for (id, addr) in newcomers {
            let fresh = self
                .joining
                .lock()
                .map(|mut j| j.insert(id))
                .unwrap_or(false);
            if !fresh {
                continue;
            }
            let node = Arc::clone(&me);
            self.spawn_until_stopped(async move {
                if node.attests_as_replica(id, &addr).await
                    && node.joins_at_cluster_version(id, &addr).await
                {
                    node.admit(id, addr).await;
                }
                if let Ok(mut j) = node.joining.lock() {
                    let _was = j.remove(&id);
                }
            });
        }
    }

    /// Add node `id` to the system group as a learner, if it is registered at `addr` still.
    async fn admit(&self, id: NodeId, addr: String) {
        #[cfg(feature = "testing")]
        crate::testing::removal_parked(
            &self.config.public_url,
            crate::testing::RemovalStep::Admitting,
        )
        .await;
        let deadline = system_write_deadline();
        let added = {
            let Some(_turn) = self.system_members_turn(deadline).await else {
                return;
            };
            if !self.sys_caught_up().await
                || !self.sys(|s| s.replica_node(&id).is_some_and(|n| n.addr == addr))
            {
                return;
            }
            self.system.add_learner_unwaited(id, addr, deadline).await
        };
        // Up to `JOIN_WAIT` for it to catch up (a big state comes by snapshot); past it
        // the node stays a learner and catches up whenever it answers. Promotion checks
        // its lag on its own (`promote_learners`).
        let deadline = tokio::time::Instant::now() + restore::JOIN_WAIT;
        let joined = match added {
            Ok(index) => self.system.wait_caught_up(id, Some(index), deadline).await,
            Err(e) => Err(e),
        };
        match joined {
            Ok(()) => info!(node = id, "a registered node joined the system group"),
            Err(e) => warn!(node = id, error = %e, "a registered node could not join yet"),
        }
    }

    /// Whether the node at `addr` attests as a cluster node; one that does not
    /// (a job node registered as a replica) is never admitted, logged once.
    async fn attests_as_replica(&self, id: NodeId, addr: &str) -> bool {
        let attested = async {
            let url: Url = addr.parse()?;
            let attestor = self.peer_attestor(HttpAttestor {
                policy: self.config.peer_policy(),
                seen_release: Arc::default(),
            });
            calimero_sealed::client::Attest::attest_transport_key(&attestor, &self.http, &url)
                .await
                .map(|_key| ())
        };
        let Err(e) = attested.await else {
            self.peers.attested(id);
            return true;
        };
        let first = self.peers.first_unattested(id);
        if first {
            let unreachable = e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|r| r.is_connect() || r.is_timeout());
            let why = if unreachable {
                "a registered node is unreachable: not admitted yet"
            } else {
                "a registered node does not attest as a cluster node: not admitted"
            };
            warn!(node = id, error = %format!("{e:#}"), "{why}");
        }
        false
    }

    /// On the system leader: while the system group has fewer than
    /// [`SYSTEM_VOTERS`] voters, promote caught-up registered learners so it
    /// has exactly that many, in one membership change (joint consensus). A
    /// cluster started on one node never passes through 2 voters, which
    /// tolerate no failure and make every write wait on both: it waits until
    /// enough learners exist to reach 3. Never grows past 3. Runs in the
    /// background, one change at a time.
    fn promote_learners(&self) {
        let Ok(turn) = Arc::clone(&self.members_turn).try_lock_owned() else {
            return;
        };
        let status = self.system_status();
        if !status.is_leader || status.voters.len() >= SYSTEM_VOTERS {
            return;
        }
        let Some(me) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        let metrics = self.system.metrics();
        let last = metrics.last_log_index.unwrap_or(0);
        let members = metrics.membership_config.log_id().map(|l| l.index);
        let matched: BTreeMap<NodeId, Option<u64>> = metrics
            .replication
            .iter()
            .flatten()
            .map(|(peer, log)| (*peer, log.map(|l| l.index)))
            .collect();
        let (voter_zones, candidates) = self.sys(|s| {
            let zone = |id: &NodeId| {
                s.fleet
                    .nodes
                    .get(id)
                    .map(|n| n.zone.clone())
                    .unwrap_or_default()
            };
            let voter_zones: Vec<String> = status.voters.iter().map(zone).collect();
            let candidates: Vec<(NodeId, String)> = status
                .learners
                .iter()
                .filter(|l| s.replica_node(l).is_some() && !s.fleet.removed_nodes.contains(l))
                .filter(|l| {
                    let held = matched.get(l).copied().flatten();
                    caught_up(held, members, last)
                })
                .map(|l| (*l, zone(l)))
                .collect();
            (voter_zones, candidates)
        });
        let Some(voters) = grow_voters(&status.voters, &voter_zones, &candidates) else {
            return;
        };
        self.spawn_until_stopped(async move {
            // Bounded: the turn is given back, and a later pass tries again.
            let _turn = turn;
            match me
                .system
                .change_voters(voters.clone(), system_write_deadline())
                .await
            {
                Ok(()) => info!(?voters, "learners became system voters"),
                Err(e) => warn!(error = %e, "could not promote learners to system voters yet"),
            }
        });
    }

    /// Finish, on the system leader, the removal of a node that is struck from the fleet and
    /// in the system group still. One a pass, the one tried longest ago.
    fn finish_removals(&self) {
        #[cfg(feature = "testing")]
        if crate::testing::removals_held(&self.config.public_url) {
            return;
        }
        let Ok(mut turn) = Arc::clone(&self.members_turn).try_lock_owned() else {
            return;
        };
        if let Some(voters) = self.system.voters_half_changed_to() {
            let me = self.this.lock().ok().and_then(|w| w.upgrade());
            if let Some(me) = me.filter(|me| me.system_status().is_leader) {
                self.spawn_until_stopped(async move {
                    let deadline = system_write_deadline();
                    match me.system.change_voters(voters, deadline).await {
                        Ok(_) => {
                            let _was = turn.warned.remove(&None);
                        }
                        Err(e) if turn.warns(None) => {
                            warn!(error = %e, "a voter change of the leader before is not finished yet");
                        }
                        Err(_) => {}
                    }
                });
            }
            return;
        }
        // `promote_learners`, next in `reconcile`, first takes the learners that did catch up.
        if std::mem::take(&mut turn.gives_way) {
            return;
        }
        let tried_at = |id: &NodeId| turn.tried.iter().position(|t| t == id);
        let Some(id) = self.unfinished_removals().into_iter().min_by_key(tried_at) else {
            return;
        };
        let Some(me) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        self.spawn_until_stopped(async move {
            turn.tried.retain(|t| *t != id);
            turn.tried.push(id);
            match me.finish_removal(id).await {
                Ok(()) => {
                    let _was = turn.warned.remove(&Some(id));
                    info!(node = id, "a removed node left the system group");
                }
                Err(e) => {
                    turn.gives_way = true;
                    if turn.warns(Some(id)) {
                        warn!(node = id, reason = %e, "a removed node still counts in a group: its removal waits");
                    }
                }
            }
        });
    }

    /// On the system leader: the nodes struck from the fleet that are in the system group still,
    /// or that a tenant or session group votes on; that group's leader moves the vote
    /// ([`Node::tend_placed_voters`]).
    pub(crate) fn unfinished_removals(&self) -> Vec<NodeId> {
        let mut left = self.half_removed();
        let none_removed = self.sys(|s| s.fleet.removed_nodes.is_empty());
        if none_removed || !self.system_status().is_leader {
            return left;
        }
        let voters = self.family_voters_seen();
        self.sys(|s| {
            let voting = s
                .fleet
                .removed_nodes
                .iter()
                .filter(|id| voters.contains(id));
            left.extend(voting);
        });
        left.sort_unstable();
        left.dedup();
        left
    }

    /// [`Node::unfinished_removals`], and on the system leader each struck node that is in the
    /// group by its committed membership, though a newer one that leaves it out is written.
    pub(crate) fn uncommitted_removals(&self) -> Vec<NodeId> {
        let mut left = self.unfinished_removals();
        if self.system_status().is_leader {
            let struck = self.sys(|s| s.fleet.removed_nodes.clone());
            let committed = |id: &NodeId| self.system.committed_member_addr(*id).is_some();
            left.extend(struck.into_iter().filter(committed));
            left.sort_unstable();
            left.dedup();
        }
        left
    }

    /// The nodes that tenant and session groups count as voters, as [`Node::family_groups_voting_on`]
    /// reads them, but for the groups whose voters are not known here.
    fn family_voters_seen(&self) -> BTreeSet<NodeId> {
        let mut seen: BTreeSet<NodeId> = self.sys(|s| {
            let groups = s.tenant_groups.values();
            groups
                .filter_map(|g| s.group_voters.get(g).or_else(|| s.founding.get(g)))
                .flatten()
                .copied()
                .collect()
        });
        for g in self.hosted_sessions() {
            seen.extend(g.counted_voters().into_iter().chain(g.status().leader));
        }
        seen
    }

    /// On the system leader: the nodes struck from the fleet that are in the system group still.
    fn half_removed(&self) -> Vec<NodeId> {
        let status = self.system_status();
        if !status.is_leader {
            return Vec::new();
        }
        let members = [status.voters, status.learners].concat();
        let removed = self.sys(|s| s.fleet.removed_nodes.clone());
        crate::membership::half_removed(&members, &removed)
    }

    /// The fleet's version, and the nodes struck from that fleet whose removal that of `id` waits
    /// for: they and `id` vote in the system group, by its newest membership or by the committed
    /// one. A learner waits for none: the removal of a voter can wait for that learner to go.
    pub(crate) fn removals_before(&self, id: NodeId) -> (u64, Vec<NodeId>) {
        let (version, mut struck) = self.sys(|s| {
            (
                s.fleet.version(),
                Vec::from_iter(s.fleet.removed_nodes.iter().copied()),
            )
        });
        let voters = self.system.counted_voters();
        struck.retain(|s| voters.contains(s) && voters.contains(&id));
        (version, struck)
    }

    /// Whether an app or a placed group needs node `id` still.
    fn needs_node(&self, id: NodeId) -> bool {
        self.sys_machine(|m| m.apps_on(id).next().is_some())
            || !self.family_groups_voting_on(id).is_empty()
    }

    /// Whether this node itself is struck from the fleet: such a node judges no removal by its own
    /// copies of the groups.
    pub(crate) fn struck(&self) -> bool {
        self.sys(|s| s.fleet.removed_nodes.contains(&self.config.node_id))
    }

    /// Whether node `id` is struck from the fleet and out of the system group, by the newest and by
    /// the committed membership.
    pub(crate) fn has_left(&self, id: NodeId) -> bool {
        self.sys(|s| s.fleet.removed_nodes.contains(&id))
            && !self.is_raft_sender(id)
            && id != self.config.node_id
    }

    /// A peer that applied the system log up to `applied` said that this node was removed: believed
    /// of a peer further in that log than this node.
    pub(crate) fn told_removed(&self, applied: Option<u64>) {
        let mine = self.system.applied();
        if applied.is_none_or(|theirs| theirs <= mine) {
            return;
        }
        let now = mine + 1;
        let before = self
            .removed_at
            .swap(now, std::sync::atomic::Ordering::Relaxed);
        if before != now {
            warn!("this node was removed from the cluster: it refuses its clients' requests");
        }
    }

    /// Whether [`Node::told_removed`] holds still: a node that applies more of the system log is
    /// sent it, so it is a member again.
    fn was_told_removed(&self) -> bool {
        let at = self.removed_at.load(std::sync::atomic::Ordering::Relaxed);
        at != 0 && at == self.system.applied() + 1
    }

    /// The status of `g`, the system group or one placed like it, as this node reports it and acts
    /// on it: a node that was told it is removed leads the system group no more, whatever its own
    /// Raft core says, which hears no newer term.
    pub(crate) fn family_status(&self, g: &Group<SystemMachine>) -> calimero_log::Status {
        let mut status = g.status();
        if status.is_leader && g.id() == SYSTEM_GROUP && self.was_told_removed() {
            status.is_leader = false;
            status.leader = None;
        }
        status
    }

    /// [`Node::family_status`] of the system group.
    pub(crate) fn system_status(&self) -> calimero_log::Status {
        self.family_status(&self.system)
    }

    /// Ask two other nodes, the leader this node knows first and the rest in turn, whether it is in
    /// the cluster ([`Node::told_removed`]).
    fn ask_whether_removed(&self) {
        // Held until the round ends, so one round runs at a time.
        let Ok(mut asked) = Arc::clone(&self.asked_removed).try_lock_owned() else {
            return;
        };
        if asked.0.is_some_and(|at| at.elapsed() < REMOVED_ASK_EVERY) {
            return;
        }
        *asked = (Some(tokio::time::Instant::now()), asked.1.wrapping_add(1));
        let round = asked.1;
        let me = self.this.lock().ok().and_then(|w| w.upgrade());
        let Some(me) = me.filter(|_| !self.struck()) else {
            return;
        };
        let leader = self.system.status().leader;
        let mut others: Vec<(NodeId, String)> = self.sys(|s| {
            let nodes = s.replica_nodes().map(|n| (n.id, n.addr.clone()));
            nodes.filter(|(id, _)| *id != self.config.node_id).collect()
        });
        let first = round % others.len().max(1);
        others.rotate_left(first);
        others.sort_by_key(|(id, _)| Some(*id) != leader);
        self.spawn_until_stopped(async move {
            let _asked = asked;
            let (none, mut answered) = (json!({}), 0);
            for (_, addr) in others {
                let asked = me.peer_post_answer(&addr, "internal/clock", &none);
                let asked = tokio::time::timeout(Duration::from_secs(2), asked).await;
                answered += usize::from(matches!(asked, Ok(Ok(_))));
                if answered == 2 {
                    return;
                }
            }
        });
    }

    /// `503 NODE_REMOVED` on a node struck from the fleet that the system group's newest membership
    /// leaves out, or that a peer told so. Judged each time: a change that is not committed can be
    /// taken back.
    pub(crate) fn refuse_once_removed(&self) -> Result<(), ApiError> {
        let left = self.struck() && self.system.member_addr(self.config.node_id).is_none();
        if left || self.was_told_removed() {
            return Err(node_removed());
        }
        Ok(())
    }

    /// [`Node::refuse_once_removed`] for a client, which any other node can serve: from the strike
    /// on, though the node may lead and vote for its peers until it has left.
    pub(crate) fn refuse_clients_once_struck(&self) -> Result<(), ApiError> {
        if self.struck() || self.was_told_removed() {
            return Err(node_removed());
        }
        Ok(())
    }

    /// Ask the voter furthest along, of those that answer and are not struck, to lead the system
    /// group. With none, this node leads on, and asks again on a later pass.
    async fn hand_on_the_system_group(&self) {
        let voters = self.system.status().voters;
        let fit = self.fit_to_lead(&self.system, voters, &self.system.answering(), 0);
        if let Some(next) = fit.first().copied() {
            if let Err(e) = self.system.hand_lead_to(next).await {
                debug!(next, error = %e, "the lead was not handed on");
            }
        }
    }

    async fn finish_removal(&self, id: NodeId) -> Result<(), StillMember> {
        const NEEDED: StillMember =
            StillMember::NotNow("an app, or a tenant or session group, is on it still");
        const HANDED_ON: StillMember =
            StillMember::NotNow("this leader is removed itself, and asks another node to lead");
        const UNCONFIRMED: StillMember =
            StillMember::NotNow("the group did not confirm its leader");
        if self.struck() {
            // Also has an idle leader hear which voters answer.
            if !self.sys_caught_up().await {
                return Err(UNCONFIRMED);
            }
            self.hand_on_the_system_group().await;
            return Err(HANDED_ON);
        }
        // Before the wait for a learner: it can take the whole deadline.
        if self.needs_node(id) {
            return Err(NEEDED);
        }
        let voters = self.system_voters_without(id).await?;
        // The id may have been registered again since: judged on the newest state.
        if !self.sys_caught_up().await {
            return Err(UNCONFIRMED);
        }
        if !self.half_removed().contains(&id) {
            return Err(StillMember::NotNow("it is not half removed any more"));
        }
        if self.needs_node(id) {
            return Err(NEEDED);
        }
        #[cfg(feature = "testing")]
        crate::testing::removal_parked(
            &self.config.public_url,
            crate::testing::RemovalStep::Leaving,
        )
        .await;
        self.leave_system_group(id, voters).await
    }

    /// The turn to change the system group's members, waited for until `deadline`.
    pub(crate) async fn system_members_turn(
        &self,
        deadline: calimero_log::Deadline,
    ) -> Option<tokio::sync::MutexGuard<'_, RemovalPasses>> {
        tokio::time::timeout_at(deadline, self.members_turn.lock())
            .await
            .ok()
    }

    /// The system group's voters once `id` is gone. A registered learner takes the place of a
    /// removed voter while fewer than [`SYSTEM_VOTERS`] are left, and only once it has caught up
    /// (it holds the log as it was when asked). One that does not catch up in time is not skipped
    /// for a smaller voter set.
    pub(crate) async fn system_voters_without(
        &self,
        id: NodeId,
    ) -> Result<BTreeSet<NodeId>, StillMember> {
        let st = self.system.status();
        let mut voters: BTreeSet<NodeId> = st.voters.iter().copied().collect();
        if !voters.remove(&id) {
            return Ok(voters);
        }
        if voters.is_empty() {
            return Err(StillMember::NotNow("it is the last voter"));
        }
        let learners: Vec<NodeId> = self.sys(|s| {
            let others = st.learners.iter().copied().filter(|l| *l != id);
            others.filter(|l| s.replica_node(l).is_some()).collect()
        });
        let caught_up_by = self.leave_deadline();
        // Through the log as it is now, not by its lag alone.
        let through = self.system.metrics().last_log_index;
        let mut behind = Vec::new();
        for l in learners {
            if voters.len() >= SYSTEM_VOTERS {
                break;
            }
            match self.system.wait_caught_up(l, through, caught_up_by).await {
                Ok(()) => {
                    let _new = voters.insert(l);
                }
                Err(e) => behind.push(format!("{l} ({e})")),
            }
        }
        if voters.len() < SYSTEM_VOTERS && !behind.is_empty() {
            return Err(StillMember::LearnersBehind(behind.join(", ")));
        }
        #[cfg(feature = "testing")]
        crate::testing::removal_parked(
            &self.config.public_url,
            crate::testing::RemovalStep::VotersChosen,
        )
        .await;
        Ok(voters)
    }

    /// The members of `g` that answer this leader, itself among them. While `enough` do not, they
    /// are asked, as a quiet group's leader does not by itself, and given two heartbeats.
    async fn answering(
        &self,
        g: &Group<SystemMachine>,
        enough: impl Fn(&BTreeSet<NodeId>) -> bool,
    ) -> BTreeSet<NodeId> {
        for _ in 0..2 {
            let answering = g.answering();
            if enough(&answering) {
                return answering;
            }
            // A stopped core has no members that answer.
            let _asked = g.raft().trigger().heartbeat().await;
            tokio::time::sleep(Duration::from_millis(self.config.raft.heartbeat_ms)).await;
        }
        g.answering()
    }

    /// The system group's members that do not answer this leader ([`Node::answering`]).
    pub(crate) async fn silent_members(&self) -> Vec<NodeId> {
        if !self.sys_caught_up().await {
            return Vec::new();
        }
        let members: BTreeSet<NodeId> = self.system_members().into_iter().collect();
        let answering = self.answering(&self.system, |a| members.is_subset(a)).await;
        members.difference(&answering).copied().collect()
    }

    /// Refused unless most of `voters` answer in the system group ([`Node::most_answer`]).
    pub(crate) async fn can_go_on_with(
        &self,
        voters: &BTreeSet<NodeId>,
    ) -> Result<(), StillMember> {
        let most = self.most_answer(&self.system, voters).await;
        most.map_err(StillMember::VotersSilent)
    }

    /// Whether most of `voters` answer this leader of `g` ([`Node::answering`]); else those that
    /// do not.
    async fn most_answer(
        &self,
        g: &Group<SystemMachine>,
        voters: &BTreeSet<NodeId>,
    ) -> Result<(), Vec<NodeId>> {
        let most = |a: &BTreeSet<NodeId>| crate::membership::live_majority(voters, a);
        let answering = self.answering(g, most).await;
        if most(&answering) {
            Ok(())
        } else {
            Err(voters.difference(&answering).copied().collect())
        }
    }

    /// Until when a node's leaving of the system group is waited for, each of its steps.
    pub(crate) fn leave_deadline(&self) -> calimero_log::Deadline {
        #[cfg(feature = "testing")]
        if let Some(wait) = crate::testing::leave_wait_override(&self.config.public_url) {
            return tokio::time::Instant::now() + wait;
        }
        system_write_deadline()
    }

    /// Take `id` out of the system group, leaving `voters` ([`Node::system_voters_without`]).
    /// A voter change keeps every learner, so a learner is removed as one.
    pub(crate) async fn leave_system_group(
        &self,
        id: NodeId,
        voters: BTreeSet<NodeId>,
    ) -> Result<(), StillMember> {
        self.can_go_on_with(&voters).await?;
        // Bounded: a joint change needs a majority of the old voters and of the new, so it is
        // waited for until the deadline.
        let deadline = self.leave_deadline();
        let left = if self.system.status().learners.contains(&id) {
            self.system.remove_learners([id].into(), deadline).await
        } else {
            self.system.change_voters(voters, deadline).await
        };
        left.map_err(StillMember::NotChanged)
    }

    /// The operator key this node was configured with, as the state records it.
    fn operator_key(&self) -> Option<crate::proof::OperatorKey> {
        self.config
            .operator_key
            .as_ref()
            .map(|k| crate::proof::OperatorKey {
                key: k.to_ascii_lowercase(),
                cluster: self.config.cluster.clone(),
            })
    }

    /// Whether this node's app groups serve strong reads from a lease now: as the operator set
    /// it, or on `auto` while [`Node::clocks_trusted`] and the group's own voters are too.
    fn app_read_lease_now(&self) -> ReadLease {
        match self.app_read_lease {
            Some(on) => on.into(),
            None if self.clocks_trusted() => self.lease_among_trusted(),
            None => ReadLease::Off,
        }
    }

    /// Whether the tenant and session groups serve their read index from a lease now: on `auto`
    /// only, since an operator's `on` accepts the clocks for app data, not for who has access.
    fn family_read_lease_now(&self) -> ReadLease {
        match self.app_read_lease {
            Some(_) => ReadLease::Off,
            None => self.lease_among_trusted(),
        }
    }

    /// A lease for each group whose voters all run on `tsc`, by an answer that still counts.
    fn lease_among_trusted(&self) -> ReadLease {
        let lasts = self.clock_answer_lasts();
        let known = self
            .clock_sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let peers = known.iter().filter(|(_, a)| a.tsc == Some(true));
        let mut trusted: BTreeMap<NodeId, LeaseTime> =
            peers.map(|(id, a)| (*id, a.asked + lasts)).collect();
        let now = lease_clock().filter(|_| trusted_clock(&self.config.public_url));
        if let Some(now) = now {
            let _new = trusted.insert(self.config.node_id, now + lasts);
        }
        ReadLease::Among(Arc::new(trusted))
    }

    fn clock_answer_lasts(&self) -> Duration {
        #[cfg(feature = "testing")]
        if let Some(lasts) = crate::testing::clock_answer_lasts(&self.config.public_url) {
            return lasts;
        }
        CLOCK_ANSWER_LASTS
    }

    /// The other nodes whose clocks count, each as it is registered and reached now:
    /// [`app_group_voters`], and every voter of a group led here, which a node removed from the
    /// fleet can still be.
    fn clock_peers(&self) -> BTreeMap<NodeId, ClockPeer> {
        fn voters<M: Machine>(groups: &[Arc<Group<M>>], ids: &mut BTreeSet<NodeId>) {
            for g in groups.iter().filter(|g| g.status().is_leader) {
                ids.extend(g.counted_voters());
            }
        }
        let mut ids: BTreeSet<NodeId> =
            self.sys_machine(|m| app_group_voters(m).map(|n| n.id).collect());
        voters(&self.family_groups(), &mut ids);
        voters(&self.app_groups(), &mut ids);
        let _me = ids.remove(&self.config.node_id);
        let reached = ids.into_iter().filter_map(|id| {
            let epoch = self.sys(|s| s.fleet.node_epoch.get(&id).copied());
            let addr = self.replica_addr(id)?;
            Some((id, ClockPeer { addr, epoch }))
        });
        reached.collect()
    }

    fn app_groups(&self) -> Vec<Arc<Group<AppMachine>>> {
        self.apps
            .read()
            .map(|a| a.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Whether this node and all of [`app_group_voters`] run on `tsc`, whose rate no host sets:
    /// the leader's clock times the lease, each other voter's its refusal to vote.
    fn clocks_trusted(&self) -> bool {
        self.untrusted_clocks().is_empty()
    }

    /// The nodes [`Node::clocks_trusted`] fails on, each with the `reason` label of
    /// `calimero_read_lease_blocked`.
    fn untrusted_clocks(&self) -> BTreeMap<NodeId, &'static str> {
        let me = self.config.node_id;
        let nodes: Vec<NodeId> = self.sys_machine(|m| app_group_voters(m).map(|n| n.id).collect());
        let (now, lasts) = (lease_clock(), self.clock_answer_lasts());
        let known = self
            .clock_sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut untrusted: BTreeMap<NodeId, &'static str> = nodes
            .into_iter()
            .filter(|id| *id != me)
            .map(|id| {
                let answer = known.get(&id);
                let answer = answer.filter(|a| now.is_some_and(|now| now < a.asked + lasts));
                (id, answer.and_then(|a| a.tsc))
            })
            .filter_map(|(id, tsc)| match tsc {
                Some(true) => None,
                Some(false) => Some((id, "other_clock_source")),
                None => Some((id, "no_answer")),
            })
            .collect();
        if !trusted_clock(&self.config.public_url) {
            let _prev = untrusted.insert(me, "other_clock_source");
        }
        untrusted
    }

    /// Keep what blocks the `auto` leases of app groups now for `/metrics`; logged when whether
    /// they are on differs from the last pass.
    fn note_lease_blockers(&self) {
        let blockers = self.untrusted_clocks();
        let on = blockers.is_empty();
        let before = self
            .lease_blockers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(blockers.clone());
        if before.as_ref().map(BTreeMap::is_empty) == Some(on) {
            return;
        }
        if on {
            let nodes: Vec<NodeId> = before.unwrap_or_default().into_keys().collect();
            info!(was_blocked_by = ?nodes, "app groups' read lease is on: every node that can vote in an app group runs on tsc");
        } else {
            warn!(blocked_by = ?blockers, "app groups' read lease is off: every strong read costs a round to the followers");
        }
    }

    /// The app groups' read lease, for `/metrics`: whether the operator allows it, whether it
    /// is on, and the nodes that keep it off.
    pub(crate) fn read_lease_state(&self) -> (bool, bool, BTreeMap<NodeId, &'static str>) {
        let blockers = self
            .lease_blockers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let on = self
            .app_read_lease
            .unwrap_or_else(|| blockers.as_ref().is_some_and(BTreeMap::is_empty));
        (
            self.app_read_lease != Some(false),
            on,
            blockers.unwrap_or_default(),
        )
    }

    /// Forget the answers of nodes that vote no more, or are registered or reached differently now.
    fn drop_old_clock_answers(&self) {
        let peers = self.clock_peers();
        self.clock_sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|id, a| peers.get(id) == Some(&a.of));
    }

    /// Ask each of [`Node::clock_peers`] whose answer is older than `CLOCK_ASK_EVERY` for its
    /// clock source (`internal/clock`), all at once; one that does not answer is untrusted.
    async fn ask_clock_sources(&self) {
        #[cfg(feature = "testing")]
        let every =
            crate::testing::clock_ask_every(&self.config.public_url).unwrap_or(CLOCK_ASK_EVERY);
        #[cfg(not(feature = "testing"))]
        let every = CLOCK_ASK_EVERY;
        let Some(asked) = lease_clock() else {
            return;
        };
        let mut due = self.clock_peers();
        due.retain(|id, of| {
            let known = self
                .clock_sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let known = known.get(id).filter(|a| a.of == *of);
            known.is_none_or(|a| asked >= a.asked + every)
        });
        let answers = futures_util::future::join_all(due.into_iter().map(|(id, of)| async move {
            let tsc = tokio::time::timeout(
                Duration::from_secs(2),
                self.peer_post(&of.addr, "internal/clock", &json!({})),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|v| v["node"].as_u64() == Some(id))
            .and_then(|v| v["tsc"].as_bool());
            (id, ClockAnswer { of, tsc, asked })
        }))
        .await;
        self.clock_sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(answers);
        // A node may have been registered again while its answer was on the way.
        self.drop_old_clock_answers();
    }

    /// Give every group hosted here the read lease the operator and the voters' clocks allow now.
    /// Apart from [`Node::reconcile`], whose passes can outlast an answer.
    pub(crate) async fn tend_read_leases(&self) {
        if self.app_read_lease.is_none() {
            self.drop_old_clock_answers();
            // Before the asks too: a lease ends without waiting for them.
            self.set_read_leases();
            self.ask_clock_sources().await;
            self.note_lease_blockers();
        }
        self.set_read_leases();
    }

    fn set_read_leases(&self) {
        let lease = self.app_read_lease_now();
        for g in self.app_groups() {
            g.set_read_lease(lease.clone());
        }
        let lease = self.family_read_lease_now();
        for g in self.family_groups() {
            g.set_read_lease(lease.clone());
        }
    }

    /// Do what is left of founding this node's cluster ([`Founding`]). Answers whether the pass
    /// goes on: a node that knows no genesis writes nothing, and until a restored state is in
    /// place nobody joins.
    async fn found(&self) -> bool {
        let status = self.system_status();
        let empty = self.sys(is_being_founded);
        let mut wait = Duration::ZERO;
        let done = match self.founding() {
            // Written through whichever founding node leads: the flags are the founder's.
            Ok(Some(Founding::New)) if empty => match status.leader {
                Some(_) => self.write_genesis().await,
                None => Ok(()),
            },
            Ok(Some(Founding::New)) => self.genesis_applied().await,
            Ok(Some(how @ (Founding::Restoring | Founding::Recovering))) => {
                // Not beside a recovery the operator sent.
                let Some(_one) = (status.is_leader)
                    .then(|| self.restoring_system.try_lock().ok())
                    .flatten()
                else {
                    return false;
                };
                self.restore_system(how).await
            }
            Ok(None | Some(Founding::Founded)) if empty && status.is_leader => {
                wait = UNFOUNDED_WAIT;
                #[cfg(feature = "testing")]
                if let Some(shorter) = crate::testing::UNFOUNDED.get(&self.config.data_dir) {
                    wait = shorter;
                }
                Err(eyre::eyre!(
                    "this node leads the founding nodes and none of them founds the cluster: start \
                     the founder again; only if its data directory is lost, start them all on \
                     empty ones"
                ))
            }
            Ok(None | Some(Founding::Founded)) => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = &done {
            let mut warning = self
                .founding_warning
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if warning.due(tokio::time::Instant::now(), wait) {
                let error = format!("{e:#}");
                warn!(%error, "the cluster is not founded yet");
                #[cfg(feature = "testing")]
                crate::testing::FOUNDING_WARNING.set(&self.config.data_dir, error);
            }
        }
        done.is_ok() && !self.sys(is_being_founded)
    }

    /// How this node founds its cluster; `None`: it does not.
    pub fn founding(&self) -> eyre::Result<Option<Founding>> {
        self.engine.get_node_meta(FOUNDING_ROW)
    }

    /// Whether this node makes a new cluster whose system group no leader wrote to yet, as far as this
    /// node's log goes: it holds only the entry that formed the group. The peers need the cluster key
    /// to elect the first leader.
    #[must_use]
    pub fn awaits_the_first_leader(&self) -> bool {
        self.system.status().last_log == Some(0)
            && matches!(self.founding(), Ok(Some(Founding::New)))
    }

    async fn genesis_applied(&self) -> eyre::Result<()> {
        #[cfg(feature = "testing")]
        crate::testing::founding_reached(&self.config.data_dir, "genesis applied").await?;
        self.founded()
    }

    /// Note that this node's cluster is founded: from here on it founds none.
    pub(crate) fn founded(&self) -> eyre::Result<()> {
        self.disk().put_node_meta(FOUNDING_ROW, &Founding::Founded)
    }

    /// Fix the cluster's governance and register the configured peers. Every later node joins
    /// only through the operator's signed `/ops/nodes` (`RegisterNode` carries the operator's
    /// signature, checked where it applies).
    async fn write_genesis(&self) -> eyre::Result<()> {
        #[cfg(feature = "testing")]
        crate::testing::founding_reached(&self.config.data_dir, "genesis").await?;
        let nodes: Vec<NodeRecord> = self
            .config
            .peers
            .iter()
            .map(|(id, addr)| NodeRecord {
                id: *id,
                addr: addr.clone(),
                zone: String::new(),
                role: NodeRole::Replica,
                pool: String::new(),
                slots: 0,
            })
            .collect();
        // Judged by what this node applied, not by the answer: the next pass sees it.
        let written = self
            .sys_write(&SystemCmd::Genesis {
                governance: self.config.governance.clone(),
                release: Some(self.own_release()),
                operator_key: self.operator_key(),
                nodes,
            })
            .await;
        if let Err(e) = written {
            debug!(code = %e.code, "genesis not written by this pass");
        }
        Ok(())
    }

    /// Stop app group `group`, which no lookup finds any more, and drop its data.
    /// Whether its data is gone.
    async fn stop_app_group(
        &self,
        group: GroupId,
        stopped: Option<Arc<Group<AppMachine>>>,
    ) -> bool {
        // A deleted app's files go with it; an app restored into a new
        // group keeps them, as the restored state names them.
        let app_id = stopped
            .as_ref()
            .map(|g| g.read_local(|m, _| m.app_id.clone()));
        let deleted = app_id.is_some_and(|id| self.sys(|s| !s.apps.records.contains_key(&id)));
        if let Some(g) = stopped.filter(|_| deleted) {
            self.drop_deleted_files(&g);
        }
        let _held = self.move_step("removing").await;
        let removed = self.engine.remove_group(group).await;
        info!(group, "stopped hosting app group");
        removed.is_ok()
    }

    /// Bring hosted groups in line with the system state.
    pub async fn reconcile(&self) {
        // Idle groups go quiet (calimero_log's `quiet` module).
        self.engine.set_quiet(true);
        self.ask_whether_removed();
        // A leader voted out of a group hands it on.
        self.engine.set_transfer_leader(true);
        if !self.found().await {
            return;
        }
        if self.system_status().is_leader {
            self.raise_cluster_version();
            self.admit_registered_nodes();
            self.settle_sign_ups();
            self.finish_removals();
            self.promote_learners();
            self.auto_update();
        }
        // An app waiting for its backup (a cluster founded again) is hosted nowhere.
        // Through the replica index: this node's apps, not every app.
        let mine: Vec<AppRecord> = self.sys_machine(|m| {
            m.apps_on(self.config.node_id)
                .filter(|a| !a.restore.as_ref().is_some_and(|r| r.awaits_backup()))
                .cloned()
                .collect()
        });
        let restoring: BTreeSet<String> = mine
            .iter()
            .filter(|a| a.restore.is_some())
            .map(|a| a.app_id.clone())
            .collect();
        self.seeding.keep_only(&restoring);
        for app in mine {
            let g = match self.ensure_app_group(&app).await {
                Ok(g) => g,
                Err(e) => {
                    warn!(app = %app.app_id, error = %e, "could not start app group");
                    continue;
                }
            };
            // A restore that stopped half way is taken up again by the new group's leader.
            if restoring.contains(&app.app_id) {
                self.resume_restore(&app, &g);
            }
            // An SDK 0.12 app runs nothing here, its init included. A component app
            // may be given a bundle by an upgrade before its init applied (its init
            // timed out), and still needs its init then, on that bundle.
            // A group being restored is seeded from its backup, never initialized.
            let needs_init = app.executor == Kind::Component
                && app.restore.is_none()
                && g.status().is_leader
                && !g.installing()
                && g.read_local(|m, _| {
                    !m.state.initialized
                        && (m.state.bundle.is_none()
                            || (m.state.executor() == Some(Kind::Component)
                                && m.state.init_error.is_none()))
                });
            // Its write is bounded (`init_component`), so an app group that cannot commit (a
            // leader that lost its quorum keeps leading) holds this pass no longer than
            // `SYSTEM_WRITE_TIMEOUT`, and the apps after it, the session groups and the tenants
            // are still tended. While an entry of ours is still uncommitted in its log (a cut
            // init, or a call's), none is proposed behind it: it would wait out its bound for
            // nothing, every pass.
            if needs_init && !write_in_flight(&g) {
                if let Err(e) = self.init_component(&g, &app).await {
                    debug!(app = %app.app_id, error = %e.message, "init not yet possible");
                }
            }
            self.take_out_dropped(&app, &g);
        }
        self.start_stored_groups().await;
        self.stop_read_groups().await;
        // Stop groups this node no longer replicates.
        let left = self.app_groups_left(None).await;
        let until = tokio::time::Instant::now() + REMOVE_COPIES_FOR;
        for group in self.out_of(left).await {
            if tokio::time::Instant::now() >= until {
                break;
            }
            // Read again for each: the app may have come back while the ones before it went.
            if self.app_groups_left(Some(group)).await.is_empty() {
                // It came back, or the records cannot be read now: the next pass judges the rest.
                break;
            }
            // Asked again for each too: it may have become a member since.
            if self.out_of(vec![group]).await.is_empty() {
                continue;
            }
            if self.sys_machine(|m| m.app_of_group(group).is_some()) {
                if let Err(e) = self.engine.mark_left(group).await {
                    warn!(group, error = %e, "an app group stays: that it was left is not recorded");
                    continue;
                }
            }
            if self.leave_to_its_seed(group).await {
                continue;
            }
            if let Some(g) = self.app_group(group) {
                self.write_last_piece(&g, pieces::LAST_PIECE_WITHIN).await;
            }
            let stopped = self.apps.write().ok().and_then(|mut a| a.remove(&group));
            self.drop_left(group, stopped).await;
        }
        self.engines
            .keep_cuts_of(|app| self.hosted_even_empty(app).is_some());
        // Host the tenant system groups this node is a voter of: an
        // organization's own control plane lives in its tenant group, placed on
        // the system voters alongside the root system group. Nothing routes to
        // these groups until the routing flip; forming them early lets a tenant
        // group be ready the moment its org's first command is routed to it.
        // The session groups (sessions sharded by session id): voted on by the
        // system voters, as tenant groups are, and held by every other member of
        // the system group as a learner, so each node checks a session against
        // its group's state rather than root's copy.
        if self.in_system_group() {
            for k in 0..crate::system::shard::SESSION_SHARDS {
                if let Err(e) = self.ensure_session_group(k).await {
                    let error_kind = crate::log_safe::kind(e.as_ref());
                    warn!(shard = k, error_kind = %error_kind, "could not host session group");
                }
            }
        }
        // Every session group this node holds is tended, a system voter or not; tenant groups
        // are tended by `tend_tenant` on every member, which leads or not.
        {
            let sessions: Vec<(u32, Arc<Group<SystemMachine>>)> = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|(k, g)| (*k, Arc::clone(g)))
                .collect();
            futures_util::future::join_all(
                sessions.iter().map(|(k, g)| self.tend_session_group(*k, g)),
            )
            .await;
        }
        // Only the nodes meant to hold a tenant group
        // (`Node::meant_to_hold`: its voters and the replicas of its organization's apps) do,
        // and a node no longer meant to drops its copy after `TENANT_DROP_GRACE`.
        if self.in_system_group() {
            let mut tenants: Vec<(crate::types::OrgId, GroupId)> = Vec::new();
            let mut unmeant: Vec<crate::types::OrgId> = Vec::new();
            for (org, group, meant) in self.tenants_meant_here() {
                if meant {
                    tenants.push((org, group));
                } else {
                    unmeant.push(org);
                }
            }
            self.drop_unmeant_tenants(&tenants, unmeant).await;
            // Every tenant group at once: tending one waits on its members
            // (a learner's catch-up), and a membership change must reach them
            // all before the next node removal.
            futures_util::future::join_all(
                tenants
                    .into_iter()
                    .map(|(org, group)| self.tend_tenant(org, group)),
            )
            .await;
        }
        self.prune_deleted_tenants().await;
        // Last: it asks the organizations' groups, which this pass starts.
        self.drop_noted_groups().await;
    }

    /// Stop hosting the tenant groups of organizations root no longer names (deleted), and
    /// drop their data: a deleted organization's group is served, backed up and searched
    /// no more. Judged on root as of a read index taken now, so an organization this
    /// replica has not applied yet is never taken for a deleted one.
    async fn prune_deleted_tenants(&self) {
        let gone = |node: &Self| -> Vec<crate::types::OrgId> {
            let hosted: Vec<crate::types::OrgId> = node
                .tenants
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .keys()
                .cloned()
                .collect();
            node.sys(|s| {
                hosted
                    .into_iter()
                    .filter(|o| !s.tenant_groups.contains_key(o) && !s.orgs.records.contains_key(o))
                    .collect()
            })
        };
        if gone(self).is_empty() || !self.sys_caught_up().await {
            return;
        }
        for org in gone(self) {
            if let Err(e) = self.drop_tenant_restore(&org) {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(error_kind = %error_kind, "kept a deleted organization's restore");
            }
            if let Some(group) = self.stop_hosting_tenant(&org, false).await {
                info!(
                    group,
                    "stopped hosting a deleted organization's tenant group"
                );
            }
        }
    }

    /// Stop hosting organization `org`'s tenant group and drop its data; the group's id when
    /// this node hosted it. With `unless_voter`, a group that counts its vote goes on instead.
    async fn stop_hosting_tenant(
        &self,
        org: &crate::types::OrgId,
        unless_voter: bool,
    ) -> Option<GroupId> {
        let g = self
            .tenants
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(org)?;
        let group = g.id();
        drop(g);
        if unless_voter {
            let removed = self.engine.remove_group_unless_voter(group).await;
            if let Err(e) = &removed {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(group, error_kind = %error_kind, "could not finish dropping a tenant group");
            }
            if !matches!(removed, Ok(true)) {
                self.start_kept_tenant(org, group).await;
                return None;
            }
        } else {
            let _r = self.engine.remove_group(group).await;
        }
        let _gone = self
            .tenant_reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(org);
        crate::metrics::forget_family_state("tenant", &org.to_string());
        Some(group)
    }

    /// Start organization `org`'s tenant group again, which this node stopped and kept; one that
    /// does not start is tried again at the next reconcile.
    async fn start_kept_tenant(&self, org: &crate::types::OrgId, group: GroupId) {
        let started = self.ensure_tenant_group(org, group).await;
        let mut kept = self
            .kept_tenants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(e) = started {
            let error_kind = crate::log_safe::kind(e.as_ref());
            // Tried on every pass: said once.
            if kept.insert(org.clone(), group).is_none() {
                warn!(group, error_kind = %error_kind, "could not start a kept tenant group");
            }
        } else {
            let _started = kept.remove(org);
        }
    }

    /// Drop the tenant groups this node hosts but is no longer meant to (`unmeant`,
    /// [`Node::meant_to_hold`]), once each has been so for
    /// [`TENANT_DROP_GRACE`], so a node a group's voters are moving to, or an app replica
    /// moving off, is not dropped and added back in a turn. `meant` are the ones it keeps.
    async fn drop_unmeant_tenants(
        &self,
        meant: &[(crate::types::OrgId, GroupId)],
        unmeant: Vec<crate::types::OrgId>,
    ) {
        let kept = self
            .kept_tenants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for (org, group) in kept {
            self.start_kept_tenant(&org, group).await;
        }
        let due: Vec<crate::types::OrgId> = {
            let hosted = self
                .tenants
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut since = self
                .unmeant_since
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (org, _) in meant {
                let _kept = since.remove(org);
            }
            let now = tokio::time::Instant::now();
            unmeant
                .into_iter()
                .filter(|org| {
                    // One that still counts this node's vote goes on, not stopped to be kept.
                    let copy = hosted.get(org);
                    copy.is_some_and(|g| !g.counted_voters().contains(&self.config.node_id))
                })
                .filter(|org| {
                    now.duration_since(*since.entry(org.clone()).or_insert(now))
                        >= self.config.tenant_drop_grace
                })
                .collect()
        };
        for org in due {
            let _seen = self
                .unmeant_since
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&org);
            #[cfg(feature = "testing")]
            crate::testing::removal_parked(
                &self.config.public_url,
                crate::testing::RemovalStep::DroppingCopy,
            )
            .await;
            if let Some(group) = self.stop_hosting_tenant(&org, true).await {
                info!(
                    group,
                    "stopped hosting a tenant group this node neither votes in nor runs apps of"
                );
            }
        }
    }

    /// Resolves once root has deleted organization `org`: its tenant group never commits again.
    async fn org_deleted(&self, org: &str) {
        while self.sys(|s| s.tenant_groups.contains_key(org)) {
            tokio::time::sleep(SYS_FRESH_RETRY).await;
        }
    }

    /// Run `fut` until it ends, `SYSTEM_WRITE_TIMEOUT` passes or root deletes `org`; `None` if
    /// cut short. Only for steps that stay safe dropped and are redone from state next reconcile.
    async fn while_org_lives<F: Future>(&self, org: &str, fut: F) -> Option<F::Output> {
        tokio::select! {
            out = tokio::time::timeout(SYSTEM_WRITE_TIMEOUT, fut) => out.ok(),
            () = self.org_deleted(org) => None,
        }
    }

    /// What a tenant's leader keeps in step each reconcile. Each step is bounded on its own, so
    /// a slow one does not starve the later ones, and is redone from the groups' state.
    async fn lead_tenant(&self, g: &Group<SystemMachine>, org: &crate::types::OrgId) {
        let lag = g.read_local(|m, _| {
            self.sys(|root| crate::system::tenant_marks_lag(org, &m.state, root))
        });
        // A write of ours still in the log (a cut one) commits before any later entry of the
        // group, so none is proposed behind it (checked before each step): it would wait out
        // its bound for nothing.
        if let Some(cmd) = lag.filter(|_| !write_in_flight(g)) {
            let _cut = self
                .while_org_lives(org, self.write_tenant(g, org, &cmd))
                .await;
        }
        // Backstop of the write path: the replica of root's
        // registries and root's mirror of the tenant, each brought
        // level when a write did not (a node that failed between).
        if !write_in_flight(g) {
            let _cut = self.while_org_lives(org, self.tend_placed_voters(g)).await;
        }
        let _cut = self.while_org_lives(org, self.record_group_voters(g)).await;
        if !write_in_flight(g) {
            let _cut = self
                .while_org_lives(org, self.tend_tenant_learners(g, org))
                .await;
        }
        if !write_in_flight(g) {
            let soon = tokio::time::Instant::now() + Duration::from_secs(1);
            let _cut = self
                .while_org_lives(
                    org,
                    self.sync_tenant(org, soon, &std::collections::BTreeSet::new(), false),
                )
                .await;
        }
        let _cut = self
            .while_org_lives(org, self.mirror_tenant(org, g.applied()))
            .await;
        if !write_in_flight(g) {
            let _cut = Box::pin(self.while_org_lives(org, self.end_left_moves(g, org))).await;
        }
    }

    /// One tenant group's share of the reconcile: host it, seed it once, and on
    /// its leader keep it in step (root's marks, its voters the system
    /// group's, the replica of root's registries, root's mirror of it).
    async fn tend_tenant(&self, org: crate::types::OrgId, group: GroupId) {
        let g = match self.ensure_tenant_group(&org, group).await {
            Ok(g) => g,
            Err(e) => {
                // The error's words can quote what it failed on, so name
                // it by kind at this always-on level (`log_safe`).
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(org = %org, group, error_kind = %error_kind, "could not host tenant group");
                return;
            }
        };
        // Seed the tenant group once with its org record and a
        // projection of its members' passkeys, so it can authorize its
        // own commands from the log alone. The leader writes it (read
        // from the root directory); apply is idempotent, so a re-seed on
        // a later reconcile or another node changes nothing.
        let seeded = g.read_local(|m, _| m.state.orgs.records.contains_key(&org));
        // Bring the tenant to root's cluster-wide marks (cluster version,
        // rule marks), which its `apply` judges by: without them a
        // tenant applies under the earliest rules.
        if seeded && g.status().is_leader {
            self.lead_tenant(&g, &org).await;
        }
        if !seeded && !self.seeds_held() && g.status().is_leader && !write_in_flight(&g) {
            // First what only the tenant's own backup held: seeded, it takes changes. Each write
            // has a bound of its own, all of them together none, so a large restore ends.
            let restored = tokio::select! {
                restored = self.restore_tenant(&g, &org) => restored,
                () = self.org_deleted(&org) => return,
            };
            if let Err(e) = restored {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(org = %org, group, error_kind = %error_kind, "an organization is not restored yet");
                return;
            }
            if let Some((record, members, app_groups_from)) = self.sys(|s| {
                s.orgs.records.get(&org).map(|o| {
                    let members: Vec<crate::types::Account> = o
                        .members
                        .keys()
                        .filter_map(|a| s.accounts.records.get(a))
                        .collect();
                    (o.clone(), members, s.apps.highest_group_of(group))
                })
            }) {
                let (apps, moved_in) = self.sys(|s| {
                    let ours = s.apps.records.values().filter(|a| a.org == org);
                    let apps: Vec<crate::types::AppRecord> = ours.cloned().collect();
                    let by = |a: &crate::types::AppRecord| {
                        let by = s.apps.moved_in.get(&a.app_id)?;
                        Some((a.app_id.clone(), by.clone()))
                    };
                    let moved_in = apps.iter().filter_map(by).collect();
                    (apps, moved_in)
                });
                let cmd = SystemCmd::SeedTenant {
                    org: Box::new(record),
                    members,
                    app_groups_from,
                    apps,
                    moved_in,
                };
                match crate::system::encode_cmd(&cmd) {
                    Ok(bytes) => match self
                        .while_org_lives(&org, g.write(bytes, system_write_deadline()))
                        .await
                    {
                        Some(Err(e)) => {
                            debug!(org = %org, group, error = %e, "tenant seed not yet written");
                        }
                        Some(Ok(_)) => {}
                        None => debug!(org = %org, group, "tenant seed cut short"),
                    },
                    Err(e) => {
                        let error_kind = crate::log_safe::cbor(&e);
                        warn!(org = %org, error_kind = %error_kind, "a tenant seed does not serialize");
                    }
                }
            }
        }
    }

    /// Bring organization `org`'s tenant replica of root's registries to this
    /// node's root state (`SyncTenantRoot`, `system::tenant_sync`), before a
    /// command the tenant applies against it is routed there. The diff is taken
    /// against this node's view of the tenant; one the tenant refuses as stale
    /// (another node synced meanwhile) is taken again, until `deadline`. An error when the group
    /// could not take a raised cluster version: the command is then not written.
    pub(crate) async fn sync_tenant(
        &self,
        org: &str,
        deadline: tokio::time::Instant,
        named: &std::collections::BTreeSet<String>,
        fresh: bool,
    ) -> Result<Option<u64>, ApiError> {
        use crate::system::tenant_sync;
        let Some(g) = self.hosted_tenant(org) else {
            return Ok(None);
        };
        if !self.sys(|s| s.tenant_groups.contains_key(org)) {
            return Ok(None);
        }
        // Root as of now: a record written through another node a moment ago
        // (an offer, an install) is what the command may be judged by. The
        // reconcile backstop syncs what this node holds, with no read round.
        if fresh {
            let _caught_up = self.sys_fresh().await;
            // The cluster version first, else the group judges the command by an older one.
            let lag = g.read_local(|m, _| {
                self.sys(|root| crate::system::tenant_marks_lag(org, &m.state, root))
            });
            if let Some(cmd) = lag {
                let asked = tokio::time::Instant::now();
                let _synced =
                    Box::pin(self.sys_propose_until(&cmd, true, asked, deadline, true)).await?;
            }
        }
        let mut told = std::collections::BTreeSet::new();
        loop {
            // Root's registries change only by root's entries that may change
            // one: a replica that matched them at root's current registries
            // epoch needs them scanned no more (only the accounts the command
            // names), however many sign-ins and sign-ups root applied since.
            let checked = self
                .registries_checked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(org)
                .copied();
            // Likewise the members' accounts: those root changed since they last matched.
            let accounts_checked = self
                .accounts_checked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(org)
                .copied();
            let (base, through, epoch, accounts_mark, records) = g.read_local(|m, _| {
                self.system.read_local(|root, index| {
                    let epoch = root.registries_epoch();
                    let changed = accounts_checked.and_then(|c| root.accounts_changed_since(c));
                    (
                        *m.state.root_through,
                        index,
                        epoch,
                        root.accounts_mark(),
                        tenant_sync::root_diff(
                            &m.state,
                            &root.state,
                            org,
                            named,
                            checked != Some(epoch),
                            changed.as_ref(),
                        ),
                    )
                })
            });
            let mark = || {
                let _prev = self
                    .registries_checked
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(org.to_owned(), epoch);
                let _prev = self
                    .accounts_checked
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(org.to_owned(), accounts_mark);
            };
            if records.is_empty() {
                mark();
                return Ok(None);
            }
            let mut base = base;
            let mut synced = true;
            let mut sent = false;
            for chunk in tenant_sync::chunks(records) {
                let cmd = SystemCmd::SyncTenantRoot {
                    org: org.to_owned(),
                    base,
                    through,
                    records: chunk,
                    session: None,
                };
                if let Some(large) = tenant_sync::oversized(&cmd) {
                    if told.insert(large.package.map(str::to_owned)) {
                        error!(
                            org,
                            package = large.package,
                            bytes = large.size,
                            "a record of root's does not fit one log entry of an organization's group; a package's is left out"
                        );
                    }
                    // Sent once root's registries change and it fits again.
                    if large.package.is_some() {
                        continue;
                    }
                }
                if Box::pin(self.sys_propose(&cmd)).await.is_err() {
                    synced = false;
                    break;
                }
                sent = true;
                base = base.max(through);
            }
            if synced {
                mark();
                return Ok(sent.then_some(through));
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(None);
            }
            // Stale: let this node's view of the tenant catch up, then again.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait until root's mirror of organization `org` holds `account` as a member, mirroring
    /// the tenant again while it does not: a sign-up through an organization invite is
    /// admitted by root only once the tenant's redemption for it is mirrored there
    /// (`accounts::reserved_org`). `503` past `SYSTEM_WRITE_TIMEOUT`.
    pub(crate) async fn await_mirrored_member(
        &self,
        org: &str,
        account: &str,
    ) -> Result<(), ApiError> {
        let deadline = tokio::time::Instant::now() + SYSTEM_WRITE_TIMEOUT;
        loop {
            let _caught_up = self.sys_fresh().await;
            if self.sys(|s| {
                s.orgs
                    .records
                    .get(org)
                    .is_some_and(|o| o.members.contains_key(account))
            }) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(ApiError::unavailable(
                    "the organization's invite was redeemed but root has not recorded it yet; try again",
                ));
            }
            if let Some(index) = self.hosted_tenant(org).map(|g| g.applied()) {
                Box::pin(self.mirror_tenant(org, index)).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Root's leader moves each invited sign-up root recorded (`Orgs::unbinding`: its account
    /// committed) to its last step, the invite's unbind, through [`Node::unbind_if_spent`]:
    /// the step the sign-up's own request takes at once, retried here, so a node that failed
    /// between the account and the unbind, or a request that gave up, leaves no spent invite
    /// bound ([design, section 4](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#4-cross-family-flows-are-recorded-and-fewer)).
    /// An entry is first tried [`SIGN_UP_SETTLE_GRACE`] after this node first sees it, which
    /// leaves the request its turn, then every [`SIGN_UP_SETTLE_RETRY`] (an invite with uses
    /// left stays recorded until it is spent or revoked), at most [`SIGN_UP_SETTLES_AT_ONCE`]
    /// at a time. The step is idempotent: `UnbindInvite` of an invite no longer bound changes
    /// nothing.
    fn settle_sign_ups(&self) {
        let Some(me) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        let recorded: Vec<(String, String)> = self.sys(|s| {
            s.orgs
                .unbinding
                .iter()
                .filter(|(_, org)| s.orgs.none_waiting(org))
                .map(|(k, org)| (k.clone(), org.clone()))
                .collect()
        });
        let now = tokio::time::Instant::now();
        let due: Vec<(String, String)> = {
            let Ok(mut settling) = self.sign_ups_settling.lock() else {
                return;
            };
            settling.retain(|k, _| recorded.iter().any(|(r, _)| r == k));
            let mut due = Vec::new();
            for (key, org) in recorded {
                let next = settling
                    .entry(key.clone())
                    .or_insert(now + SIGN_UP_SETTLE_GRACE);
                if *next <= now && due.len() < SIGN_UP_SETTLES_AT_ONCE {
                    *next = now + SIGN_UP_SETTLE_RETRY;
                    due.push((key, org));
                }
            }
            due
        };
        for (key, org) in due {
            let node = Arc::clone(&me);
            self.spawn_until_stopped(async move {
                node.unbind_if_spent(&key, &org).await;
            });
        }
    }

    /// The unbind a request takes once the invite it spent may be spent out
    /// ([`Node::unbind_if_spent`]); root's leader takes the same step for any it misses
    /// ([`Node::settle_sign_ups`]).
    pub(crate) async fn unbind_after_request(&self, invite_key: &str, org: &str) {
        #[cfg(feature = "testing")]
        if crate::testing::request_unbind_skipped(&self.config.public_url) {
            return;
        }
        self.unbind_if_spent(invite_key, org).await;
    }

    /// Drop `invite_key` from root's routing directory once its tenant no longer holds the
    /// invite (used up or revoked) and every member the tenant admitted to `org` has an
    /// account on root: the directory names live invites only, and root admits a sign-up's
    /// account by it (`accounts::reserved_org`). A sign-up whose use was spent but whose
    /// `CreateAccount` has not committed yet keeps it bound, and its own call here unbinds
    /// it once its account is made: the tenant is read first, then root once its mirror of
    /// `org` holds the same members (the same `Org::members_digest`), so root holds every
    /// member the tenant admitted, and the last of them to commit its account sees every
    /// other's. Root keeps the members still waiting for an account (`Orgs::waiting`), so this
    /// reads one entry and hashes the member ids in memory, where it read every member's
    /// account. Best effort: a stale entry admits no one and routes a redemption to a tenant
    /// that refuses it, so a member left without an account by a sign-up that never
    /// finishes, which keeps every invite of `org` spent meanwhile bound, is harmless, as is a
    /// mirror that does not catch up in time.
    pub(crate) async fn unbind_if_spent(&self, invite_key: &str, org: &str) {
        let deadline = tokio::time::Instant::now() + SYSTEM_WRITE_TIMEOUT;
        loop {
            // A node that holds no copy of the organization asks its leader.
            let tenant = if self.reads_org_remotely(org) {
                self.spent_invite_members(org, invite_key).await
            } else {
                let _fresh = self.org_fresh(org).await;
                self.spent_here(invite_key, org)
            };
            let Some(tenant) = tenant else {
                return;
            };
            let _caught_up = self.sys_fresh().await;
            let mirrored = self.sys(|s| {
                s.orgs
                    .records
                    .get(org)
                    .is_some_and(|o| o.members_digest() == tenant)
            });
            if mirrored {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            if let Some(index) = self.hosted_tenant(org).map(|g| g.applied()) {
                Box::pin(self.mirror_tenant(org, index)).await;
            } else {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        if !self.sys(|s| s.orgs.none_waiting(org)) {
            return;
        }
        let _unbound = self
            .sys_write(&SystemCmd::UnbindInvite {
                invite_key: invite_key.to_owned(),
                org: org.to_owned(),
            })
            .await;
    }

    /// [`Node::unbind_if_spent`]'s question, on this node's copy of organization `org`: the
    /// digest of its member ids (`Org::members_digest`) once invite `invite_key` is spent;
    /// `None` while it is held.
    fn spent_here(&self, invite_key: &str, org: &str) -> Option<String> {
        self.hosted_tenant(org).and_then(|g| {
            g.read_local(|m, _| {
                (!m.state.orgs.invites.contains_key(invite_key)).then(|| {
                    m.state
                        .orgs
                        .records
                        .get(org)
                        .map(crate::types::Org::members_digest)
                        .unwrap_or_default()
                })
            })
        })
    }

    /// Bring root's mirror of organization `org`'s records to its tenant group
    /// as of tenant index `index` (`MirrorTenant`, `system::tenant_sync`), after
    /// the tenant applied a command that may change them, so root's machinery
    /// (app hosting, Raft admission, placement) and this node's reads see it.
    pub(crate) async fn mirror_tenant(&self, org: &str, index: u64) {
        use crate::system::tenant_sync;
        #[cfg(feature = "testing")]
        if crate::testing::mirror_held(&self.config.public_url) || crate::testing::mirror_held(org)
        {
            return;
        }
        let Some(g) = self.hosted_tenant(org) else {
            return;
        };
        // A deleted organization's tenant is mirrored no more, and one not yet
        // seeded holds nothing to mirror (its empty state would read as the
        // organization gone).
        if self.sys(|s| s.tenant_groups.get(org).copied()) != Some(g.id())
            || !g.read_local(|m, _| m.state.orgs.records.contains_key(org))
        {
            return;
        }
        let _applied = g.wait_applied(index, self.config.read_wait).await;
        let deadline = tokio::time::Instant::now() + SYSTEM_WRITE_TIMEOUT;
        loop {
            let diff = || {
                g.read_local(|m, tenant_index| {
                    self.sys(|root| {
                        (
                            root.mirrored.get(org).copied().unwrap_or_default(),
                            tenant_index,
                            tenant_sync::mirror_diff(org, root, &m.state),
                        )
                    })
                })
            };
            let (read, _, unconfirmed) = diff();
            if unconfirmed.is_empty() {
                return;
            }
            // A copy behind what root's mirror was made from would undo it, down to an app on its
            // way here: reported is only what the group's leader confirms after root was read.
            if self.tenant_fresh_with(org, Duration::ZERO).await != Some(true) {
                return;
            }
            #[cfg(feature = "testing")]
            crate::testing::park_mirror(&self.config.data_dir, org).await;
            let (mut base, through, records) = diff();
            // Another mirror came between: what was confirmed is older than root's now.
            if base != read {
                if tokio::time::Instant::now() < deadline {
                    continue;
                }
                return;
            }
            let mut mirrored = true;
            for chunk in tenant_sync::chunks(records) {
                let cmd = SystemCmd::MirrorTenant {
                    org: org.to_owned(),
                    group: g.id(),
                    base,
                    through,
                    records: chunk,
                };
                if Box::pin(self.sys_propose_committed(&cmd)).await.is_err() {
                    mirrored = false;
                    break;
                }
                base = self.sys(|root| tenant_sync::mirrored_after(root, base, through));
            }
            // Read-your-writes: this node's root applies the mirror before the
            // request that changed the tenant is answered.
            let _caught_up = self.sys_fresh().await;
            if mirrored || tokio::time::Instant::now() >= deadline {
                return;
            }
            // Deleted meanwhile, or its id another organization's now: root refuses every
            // mirror of this group (`tenant_sync::MIRROR_OF_DELETED_ORG`,
            // `MIRROR_OF_EARLIER_ORG`), so stop rather than retry.
            if self.sys(|s| s.tenant_groups.get(org).copied()) != Some(g.id()) {
                return;
            }
        }
    }

    /// App `app_id`'s record for a decision root's mirror must not make: the tenant's, else
    /// root's only where this node holds no record of the organization the mirror names.
    pub(crate) fn authoritative_app(&self, app_id: &str) -> Option<AppRecord> {
        self.tenant_app(app_id).or_else(|| {
            let app = self.sys(|s| s.apps.records.get(app_id).cloned())?;
            (!self.tenant_holds(&app.org)).then_some(app)
        })
    }

    /// Public link `link` of `app` while it admits visitors, on the organization's own record.
    pub(crate) fn admitting_link(&self, app: &AppRecord, link: &str) -> Option<LinkGrant> {
        let org = self.org_of(&app.org);
        (app.access.admitting_link(link, org.as_ref(), now_secs())).cloned()
    }

    /// Whether an instance here has public link `link`, in root's mirror or, made a moment ago, in
    /// its organization's own group.
    pub(crate) fn knows_link(&self, link: &str) -> bool {
        let has = |s: &SystemState| s.public_link(link).is_some();
        self.sys(has)
            || self
                .family_groups()
                .iter()
                .any(|g| g.read_local(|m, _| has(&m.state)))
    }

    /// Whether app `app_id` left the organization root's mirror still names, as this node's copy
    /// of that organization shows: where it is now, this node cannot say yet.
    pub(crate) fn left_unseen(&self, app_id: &str) -> bool {
        self.authoritative_app(app_id).is_none() && self.app_here(app_id).is_some()
    }

    /// App `app_id`'s record from its organization's tenant group, when this
    /// node hosts that group: its organization as root's
    /// mirror names it, else any hosted tenant holding it (an app made a moment
    /// ago, not mirrored yet).
    pub(crate) fn tenant_app(&self, app_id: &str) -> Option<AppRecord> {
        let named = self.sys(|s| s.apps.records.get(app_id).map(|a| a.org.clone()));
        if let Some(app) = named
            .filter(|org| !self.told_to_read_remotely(org))
            .and_then(|org| self.hosted_tenant(&org))
            .and_then(|g| g.read_local(|m, _| m.state.apps.in_use(app_id).cloned()))
        {
            return Some(app);
        }
        let tenants: Vec<Arc<Group<SystemMachine>>> = self
            .tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(org, _)| !self.told_to_read_remotely(org))
            .map(|(_, g)| Arc::clone(g))
            .collect();
        // Only an organization root still names: a deleted one's group (until the reconcile
        // drops it) serves no app.
        let live: Vec<Arc<Group<SystemMachine>>> = self.sys(|s| {
            tenants
                .into_iter()
                .filter(|g| s.tenant_groups.values().any(|id| *id == g.id()))
                .collect()
        });
        // Only a copy this node is meant to hold is current.
        let meant: std::collections::BTreeSet<GroupId> = self
            .tenants_meant_here()
            .into_iter()
            .filter_map(|(_, g, meant)| meant.then_some(g))
            .collect();
        let live: Vec<Arc<Group<SystemMachine>>> = live
            .into_iter()
            .filter(|g| meant.contains(&g.id()))
            .collect();
        live.iter()
            .find_map(|g| g.read_local(|m, _| m.state.apps.in_use(app_id).cloned()))
    }

    /// The system group's members, voters and learners: the nodes that host every tenant and
    /// session group, so the ones such a group can be placed on.
    fn system_members(&self) -> Vec<NodeId> {
        let st = self.system.status();
        st.voters.into_iter().chain(st.learners).collect()
    }

    /// The system members a tenant or session group may vote on: all of them, but those a test
    /// keeps out of placement (`testing::never_place`).
    fn placeable_members(&self) -> Vec<NodeId> {
        let mut members = self.system_members();
        members.retain(|id| self.placeable(*id));
        members
    }

    /// Whether placement may pick node `id`: always, but in a test that keeps it out
    /// (`testing::never_place`).
    fn placeable(&self, id: NodeId) -> bool {
        #[cfg(feature = "testing")]
        if crate::testing::unplaced(&self.config.cluster, id) {
            return false;
        }
        let _ = id;
        true
    }

    /// Every tenant and session group this node hosts (a system member hosts them all).
    fn family_groups(&self) -> Vec<Arc<Group<SystemMachine>>> {
        let mut groups: Vec<Arc<Group<SystemMachine>>> = self
            .tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        groups.extend(self.hosted_sessions());
        groups
    }

    /// How many tenant and session groups each node votes in, as this node's replicas of them
    /// show: every system member hosts them all, so any one sees the whole fleet's load.
    fn family_load(&self) -> BTreeMap<NodeId, usize> {
        let mut load = BTreeMap::new();
        let mut counted = std::collections::BTreeSet::new();
        // This node holds only some tenant groups: each counts by the voters root records for
        // it (`group_voters`), and only session groups by its copies.
        let mut groups = self.family_groups();
        groups.retain(|g| !crate::system::shard::is_tenant_group(g.id()));
        let recorded: Vec<(GroupId, Vec<NodeId>)> = self.sys(|s| {
            s.group_voters
                .iter()
                .filter(|(g, _)| crate::system::shard::is_tenant_group(**g))
                .map(|(g, v)| (*g, v.clone()))
                .collect()
        });
        for (group, voters) in recorded {
            let _new = counted.insert(group);
            for v in voters {
                *load.entry(v).or_default() += 1;
            }
        }
        for g in groups {
            let voters = g.status().voters;
            if !voters.is_empty() {
                let _new = counted.insert(g.id());
            }
            for v in voters {
                *load.entry(v).or_default() += 1;
            }
        }
        // Groups placed but whose voters root has not recorded yet (not formed, or formed and
        // not yet noted by their leader) count by the voters root founded them with, so a group
        // placed a moment ago weighs on the next one.
        let founding = self.sys(|s| s.founding.clone().into_inner());
        for (group, voters) in founding {
            if !counted.contains(&group) {
                for v in voters {
                    *load.entry(v).or_default() += 1;
                }
            }
        }
        load
    }

    /// The voters a new tenant or session group `group` is founded with
    /// (`placement::family_voters`), its founder first.
    fn placed_voters(&self, group: GroupId) -> Vec<NodeId> {
        let members = self.placeable_members();
        let load = self.family_load();
        self.sys(|s| {
            crate::placement::family_voters(
                s,
                &members,
                &[],
                &load,
                crate::placement::FAMILY_VOTERS,
                group,
            )
        })
    }

    /// The tenant and session groups that count node `id` among their voters, or that it still
    /// leads, as this node's replicas show: a node is removed only once there are none
    /// (`DELETE /ops/nodes/{id}`, which drains it first). A leader that voted itself out leads
    /// until the group elects another; removed before then, its messages would be refused and
    /// the group would wait an election timeout for a leader, its writes failing meanwhile.
    ///
    /// A replica here that has no voters yet (the group was founded elsewhere and has not
    /// added this node as a learner) cannot say: it counts by the voters root recorded for the
    /// group while it is founded (`SystemState::founding`), and as voting on `id` once it is
    /// formed, until this node learns its membership. Read as "no voters", it would let a node
    /// go while a group just placed on it still votes on it.
    pub fn family_groups_voting_on(&self, id: NodeId) -> Vec<GroupId> {
        // This node may hold no copy of a tenant group, or a copy it was removed from (frozen
        // at the voters it last saw): root's record of each tenant group's voters answers for
        // them, and only the session groups, which every system member holds, are read from
        // this node's copies.
        let voting: Vec<GroupId> = self.sys(|s| {
            s.tenant_groups
                .values()
                .filter(|g| {
                    s.group_voters
                        .get(*g)
                        .or_else(|| s.founding.get(*g))
                        .is_none_or(|v| v.contains(&id))
                })
                .copied()
                .collect()
        });
        let mut groups = self.family_groups();
        groups.retain(|g| !crate::system::shard::is_tenant_group(g.id()));
        let founding = self.sys(|s| {
            groups
                .iter()
                .filter_map(|g| s.founding.get(&g.id()).map(|v| (g.id(), v.clone())))
                .collect::<BTreeMap<GroupId, Vec<NodeId>>>()
        });
        groups
            .iter()
            .filter(|g| {
                let voters = g.counted_voters();
                if voters.is_empty() {
                    return founding.get(&g.id()).is_none_or(|v| v.contains(&id));
                }
                voters.contains(&id) || g.status().leader == Some(id)
            })
            .map(|g| g.id())
            .chain(voting)
            .collect()
    }

    /// Record tenant or session group `g`'s voters on root (`NoteGroupVoters`), on its leader,
    /// once root's record differs, so a node
    /// that holds no copy of the group knows whom to ask
    /// ([design](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
    /// A write that does not land is tried again on the next reconcile.
    async fn record_group_voters(&self, g: &Group<SystemMachine>) {
        let st = g.status();
        if !st.is_leader || !st.voters.contains(&self.config.node_id) {
            return;
        }
        let mut voters = g.counted_voters();
        let group = g.id();
        let recorded = self.sys(|s| {
            s.formed_groups
                .contains(&group)
                .then(|| s.group_voters.get(&group).cloned())
        });
        let Some(recorded) = recorded else {
            return;
        };
        if voters.is_empty() {
            return;
        }
        // A move of the group's voters names the new ones on root before they join
        // (`Node::tend_placed_voters`), so they hold the group; root keeps naming them while
        // one is still a learner catching up, that is while the move is under way: a voter
        // still has to go (unregistered or draining) or the group is short of voters. One of
        // them that has to go itself is named no more, or its removal would wait for the move.
        // Once the voters are settled, a learner root still names is left from a move that passed
        // it over because it did not answer: kept, root would name it for good
        // ([placement design](https://github.com/calimero-network/core/blob/master/docs/design/system-group-placement.md)).
        let stays = |v: &NodeId| {
            self.sys(|s| s.replica_node(v).is_some() && !s.fleet.draining_nodes.contains(v))
        };
        let settled = voters.len() >= crate::placement::FAMILY_VOTERS && voters.iter().all(stays);
        let mut named = recorded.clone().unwrap_or_default();
        named.retain(stays);
        if !settled && named.iter().any(|v| st.learners.contains(v)) {
            voters.extend(named);
        }
        let voters = Vec::from_iter(voters);
        if recorded.as_ref() == Some(&voters) {
            return;
        }
        let cmd = SystemCmd::NoteGroupVoters { group, voters };
        if let Err(e) = Box::pin(self.sys_write(&cmd)).await {
            debug!(group, error = %e.message, "group voters not yet recorded");
        }
    }

    /// Keep placed group `g`'s voters on its leader: every voter that is a registered replica
    /// node and not draining stays (at most `placement::FAMILY_VOTERS` of them: this leader,
    /// then the least loaded), one that is not is replaced, and a group with fewer is topped
    /// up as nodes join, each new voter chosen by
    /// `placement::family_voters` (zones the kept voters do not cover first, then the least
    /// loaded). A voter that is down but registered stays, as an app's replica does: three
    /// voters keep their quorum through one failure, and only a removal moves one. The new
    /// voters join as learners first and vote once they caught up; one that root names for the
    /// move is not exchanged for another while it answers.
    async fn tend_placed_voters(&self, g: &Group<SystemMachine>) {
        let st = g.status();
        // A leader that voted itself out leads only until the group elects another: it changes
        // nothing more (openraft takes a membership change from a group's voting leader only).
        if !st.is_leader || !st.voters.contains(&self.config.node_id) {
            return;
        }
        #[cfg(feature = "testing")]
        if crate::testing::placed_voters_held(&self.config.cluster) {
            return;
        }
        // Until root has it as formed, any founding voter may found it again on those voters.
        if !self.sys(|s| s.formed_groups.contains(&g.id())) {
            return;
        }
        let mut keep: Vec<NodeId> = self.sys(|s| {
            st.voters
                .iter()
                .copied()
                .filter(|v| s.replica_node(v).is_some() && !s.fleet.draining_nodes.contains(v))
                .collect()
        });
        let load = self.family_load();
        // A group founded on more voters (the system voters of a larger system group, as the
        // session groups are, founded with the cluster) keeps three: this leader, then the
        // least loaded.
        if keep.len() > crate::placement::FAMILY_VOTERS {
            let me = self.config.node_id;
            keep.sort_by_key(|v| (*v != me, load.get(v).copied().unwrap_or(0), *v));
            keep.truncate(crate::placement::FAMILY_VOTERS);
        }
        let need = crate::placement::FAMILY_VOTERS.saturating_sub(keep.len());
        if keep.len() == st.voters.len() && need == 0 {
            return;
        }
        let mut members = self.placeable_members();
        let recorded = self.sys(|s| s.group_voters.get(&g.id()).cloned());
        let learns = |id: &NodeId| st.learners.contains(id);
        // The nodes that this move, on an earlier pass, chose.
        let mut moving = recorded.clone().unwrap_or_default();
        moving.retain(|id| learns(id) && members.contains(id));
        let choose = |members: &[NodeId], keep: &[NodeId]| {
            let count = crate::placement::FAMILY_VOTERS.saturating_sub(keep.len());
            self.sys(|s| crate::placement::family_voters(s, members, keep, &load, count, g.id()))
        };
        let mut added = choose(&members, &keep);
        // A learner that does not answer is passed over while enough other members can vote.
        let answering = self
            .answering(g, |a| {
                let asked = added.iter().filter(|id| learns(id)).chain(&moving);
                asked.copied().all(|id| a.contains(&id))
            })
            .await;
        members.retain(|id| !learns(id) || answering.contains(id));
        // One chosen earlier goes first: this move raised its load, and it is catching up.
        let going = Vec::from_iter(moving.iter().copied().filter(|id| answering.contains(id)));
        let mut heard = choose(&going, &keep);
        heard.extend(choose(&members, &[&keep[..], &heard].concat()));
        if heard.len() == added.len() {
            added = heard;
        }
        let want: std::collections::BTreeSet<NodeId> = keep.iter().chain(&added).copied().collect();
        let have: std::collections::BTreeSet<NodeId> = st.voters.iter().copied().collect();
        // Never to no voters, and only for a change: a group whose voters all drain with no
        // node to take them keeps them until one joins.
        if want.is_empty() || want == have {
            return;
        }
        let joining: Vec<(NodeId, String)> = added
            .iter()
            .filter(|id| !st.learners.contains(id))
            .filter_map(|id| self.sys(|s| s.fleet.nodes.get(id).map(|n| (*id, n.addr.clone()))))
            .collect();
        // The new voters hold the group only once root names them (`Node::meant_to_hold`):
        // name the old and new voters together first. One passed over stays named, and so a learner
        // known not to answer, until the move ends (`Node::record_group_voters`).
        if !joining.is_empty() {
            let mut named = &have | &want;
            named.extend(moving);
            let named = Vec::from_iter(named);
            let group = g.id();
            if recorded.as_ref() != Some(&named) {
                let cmd = SystemCmd::NoteGroupVoters {
                    group,
                    voters: named,
                };
                if let Err(e) = Box::pin(self.sys_write(&cmd)).await {
                    debug!(group, error = %e.message, "moving voters not yet named on root");
                    return;
                }
            }
        }
        // Bounded: a new voter that is down, or slow to catch up, holds this pass no
        // longer than `PLACED_CATCH_UP`, and is made a voter on a later pass once it has caught
        // up, never before (a learner added on an earlier pass is checked as well).
        let deadline = system_write_deadline();
        let joined = futures_util::future::join_all(
            joining
                .into_iter()
                .map(|(id, addr)| g.add_learner_unwaited(id, addr, deadline)),
        )
        .await;
        if let Some(Err(e)) = joined.into_iter().find(Result::is_err) {
            debug!(error = %e, "placed group voters not yet added as learners");
            return;
        }
        let caught_up_by = tokio::time::Instant::now() + PLACED_CATCH_UP;
        let caught_up = futures_util::future::join_all(
            added
                .iter()
                .map(|id| g.wait_caught_up(*id, None, caught_up_by)),
        )
        .await;
        if let Some(Err(e)) = caught_up.into_iter().find(Result::is_err) {
            debug!(error = %e, "placed group voters not caught up yet");
            return;
        }
        // Only a leader that a majority follows changes the voters.
        if let Err(e) = g.read_strong(|_, _| ()).await {
            debug!(error = %e, "placed group did not confirm its leader");
            return;
        }
        if let Err(silent) = self.most_answer(g, &want).await {
            debug!(
                group = g.id(),
                ?silent,
                "most of the placed group's new voters do not answer"
            );
            return;
        }
        if let Err(e) = g.change_voters(want, deadline).await {
            debug!(error = %e, "placed group voters not yet changed");
        }
    }

    /// Keep tenant group `g`'s learners, on its voting leader: the
    /// nodes that run organization `org`'s apps join it (`Node::tenant_learners_wanted`) and
    /// every other learner is removed, so a tenant group lives on its voters and its apps'
    /// replicas only
    /// ([design](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
    async fn tend_tenant_learners(&self, g: &Group<SystemMachine>, org: &str) {
        let st = g.status();
        if !st.is_leader || !st.voters.contains(&self.config.node_id) {
            return;
        }
        let want = self.tenant_learners_wanted(org, g.id());
        let joining: Vec<(NodeId, String)> = want
            .iter()
            .filter(|id| !st.voters.contains(id) && !st.learners.contains(id))
            .filter_map(|id| self.sys(|s| s.fleet.nodes.get(id).map(|n| (*id, n.addr.clone()))))
            .collect();
        // Not waiting for each to catch up, as `add_system_learners` does not.
        for (id, addr) in joining {
            if let Err(e) = g
                .add_learner_unwaited(id, addr, system_write_deadline())
                .await
            {
                debug!(error = %e, "tenant group learner not yet added");
            }
        }
        let leaving: std::collections::BTreeSet<NodeId> = st
            .learners
            .iter()
            .copied()
            .filter(|id| !want.contains(id))
            .collect();
        if let Err(e) = g.remove_learners(leaving, system_write_deadline()).await {
            debug!(error = %e, "tenant group learners not yet removed");
        }
    }

    /// Add the system group's members that do not vote in tenant or session group `g` to it as
    /// learners, so every node reads an organization's records and every session's state from
    /// its own group, not root's copy: the system group's learners, and each system voter the
    /// group was not placed on.
    async fn add_system_learners(&self, g: &Group<SystemMachine>) {
        let st = g.status();
        // Only the group's voting leader changes its members (see `tend_placed_voters`).
        if !st.is_leader || !st.voters.contains(&self.config.node_id) {
            return;
        }
        let joining: Vec<(NodeId, String)> = self
            .system_members()
            .into_iter()
            .filter(|id| !st.voters.contains(id) && !st.learners.contains(id))
            .filter_map(|id| self.sys(|s| s.fleet.nodes.get(&id).map(|n| (id, n.addr.clone()))))
            .collect();
        // Not waiting for each to catch up: one that is down would hold this pass, and every
        // group the node tends after it, until it came back.
        for (id, addr) in joining {
            if let Err(e) = g
                .add_learner_unwaited(id, addr, system_write_deadline())
                .await
            {
                debug!(error = %e, "session group learner not yet added");
            }
        }
    }

    /// Whether this node is a member of the system group (a voter or a learner).
    fn in_system_group(&self) -> bool {
        let st = self.system.status();
        st.voters.contains(&self.config.node_id) || st.learners.contains(&self.config.node_id)
    }

    /// Mirror organization `org`'s tenant to root again as it stands here
    /// (`Node::mirror_tenant`): after a step that changed what root lets it
    /// mirror (a move's source let the app go).
    pub(crate) async fn remirror(&self, org: &str) {
        if let Some(g) = self.hosted_tenant(org) {
            self.mirror_tenant(org, g.applied()).await;
        }
    }

    /// Wait (up to `Config::read_wait`) until this node's replica of
    /// organization `org`'s tenant reflects root through `through`: a sync
    /// another node's leader wrote has applied here too.
    async fn await_tenant_through(&self, org: &str, through: u64) {
        let Some(g) = self.hosted_tenant(org) else {
            return;
        };
        let deadline = tokio::time::Instant::now() + self.config.read_wait;
        while g.read_local(|m, _| *m.state.root_through) < through
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Whether this node leads organization `org`'s tenant group. The system-family groups'
    /// leaders spread over the system voters (`initialize_on_system_voters`), so the node that
    /// leads root need not lead an organization's group.
    #[must_use]
    pub fn leads_org(&self, org: &str) -> bool {
        self.hosted_tenant(org)
            .is_some_and(|g| g.status().is_leader)
    }

    /// The tenant group of organization `org`, when this node hosts it and is meant to
    /// ([`Node::meant_to_hold`]): a copy kept through `TENANT_DROP_GRACE`, which its leader may
    /// have stopped updating, answers nothing.
    fn hosted_tenant(&self, org: &str) -> Option<Arc<Group<SystemMachine>>> {
        self.hosted_tenant_copy(org)
            .filter(|_| self.meant_to_hold(org))
    }

    /// The tenant group of organization `org` when this node hosts a copy, current or not.
    pub(crate) fn hosted_tenant_copy(&self, org: &str) -> Option<Arc<Group<SystemMachine>>> {
        self.tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(org)
            .cloned()
    }

    /// Write a node-made command (`SeedTenant`, `SyncTenantMarks`) straight to
    /// organization `org`'s tenant group `g`; a write that does not land is
    /// tried again on the next reconcile.
    async fn write_tenant(&self, g: &Group<SystemMachine>, org: &str, cmd: &SystemCmd) {
        match crate::system::encode_cmd(cmd) {
            Ok(bytes) => {
                if let Err(e) = g.write(bytes, system_write_deadline()).await {
                    debug!(org = %org, error = %e, "tenant write not yet made");
                }
            }
            Err(e) => {
                let error_kind = crate::log_safe::cbor(&e);
                warn!(org = %org, error_kind = %error_kind, "a tenant command does not serialize");
            }
        }
    }

    /// Store a bundle here and on every other node of the fleet, before the
    /// system log records it. Succeeds once a majority holds it; a node that
    /// missed it fetches it from a peer on first use.
    pub async fn replicate_bundle(&self, hash: &str, wasm: &[u8]) -> Result<(), ApiError> {
        self.disk()
            .put_blob(hash, wasm)
            .map_err(|e| ApiError::internal(&e.to_string()))?;
        let peers: Vec<String> = self.sys(|s| {
            s.replica_nodes()
                .filter(|n| n.id != self.config.node_id)
                .map(|n| n.addr.clone())
                .collect()
        });
        let body = json!({ "hash": hash, "wasm": calimero_log::Bytes(wasm.to_vec()) });
        let results = futures_util::future::join_all(
            peers
                .iter()
                .map(|addr| self.peer_post(addr, "internal/blob", &body)),
        )
        .await;
        let held = 1 + results.iter().filter(|r| r.is_ok()).count();
        for (addr, r) in peers.iter().zip(&results) {
            if let Err(e) = r {
                // The peer's error by its code: its message is the peer's words.
                let named = crate::log_safe::kind(e.as_ref());
                warn!(%addr, error_kind = %named, "bundle not stored on peer");
            }
        }
        if held * 2 <= peers.len() + 1 {
            return Err(ApiError::unavailable(
                "the bundle could not reach a majority of nodes",
            ));
        }
        Ok(())
    }

    /// A bundle's WASM: from this node's blob store, else from a peer.
    pub async fn bundle_wasm(&self, hash: &str) -> Result<Vec<u8>, ApiError> {
        if let Some(w) = self
            .engine
            .get_blob(hash)
            .map_err(|e| ApiError::internal(&e.to_string()))?
        {
            return Ok(w);
        }
        if !self.sys(|s| s.packages.bundles.contains_key(hash)) {
            return Err(ApiError::not_found("bundle not replicated here yet"));
        }
        // A package release is fetched from where it lives and verified again.
        if let Some(release) = self.release_of(hash) {
            return self.release_wasm(hash, &release).await;
        }
        let peers: Vec<String> = self.sys(|s| {
            s.replica_nodes()
                .filter(|n| n.id != self.config.node_id)
                .map(|n| n.addr.clone())
                .collect()
        });
        for addr in peers {
            let Ok(v) = self
                .peer_post(&addr, "internal/blob/get", &json!({ "hash": hash }))
                .await
            else {
                continue;
            };
            let Ok(wasm) = serde_json::from_value::<calimero_log::Bytes>(v["wasm"].clone()) else {
                continue;
            };
            if hex::encode(calimero_identity::sha256(&wasm.0)) == hash {
                self.disk()
                    .put_blob(hash, &wasm.0)
                    .map_err(|e| ApiError::internal(&e.to_string()))?;
                return Ok(wasm.0);
            }
        }
        Err(ApiError::unavailable("no peer holds the bundle"))
    }

    /// Why nothing leaves the cluster for `app_id` now, if so: its egress is off
    /// (`SystemState::egress_off`) as root or its organization's own group says here, or this
    /// node cannot see which organization it is in.
    pub(crate) fn no_egress(&self, app_id: &str) -> Option<NoEgress> {
        let Some(app) = self.authoritative_app(app_id) else {
            return self.app_here(app_id).map(|_| NoEgress::Unplaced);
        };
        self.sys(|s| s.egress_off(s.apps.records.get(app_id)?))
            .or_else(|| self.sys_org(&app.org, |s| s.egress_off(&app)))
            .map(|by| NoEgress::Off(by.who()))
    }

    /// The hosts approved now for `app_id`'s `package` signed by `signer`: by the operator, or by
    /// its organization as both root and the organization's own group say here.
    fn outbound_approval(
        &self,
        app_id: &str,
        package: &str,
        signer: &str,
    ) -> Option<calimero_outbound::Approval> {
        let (mut approval, operators) = self.sys(|s| {
            let app = s.apps.records.get(app_id)?;
            let a = s.outbound_approval(app, (package, signer))?;
            let approval = calimero_outbound::Approval {
                prefixes: a.prefixes.clone(),
                reviewed: a.reviewed.clone(),
            };
            Some((approval, s.operator_approves_outbound(package, signer)))
        })?;
        if !operators {
            let org = self.authoritative_app(app_id)?.org;
            self.sys_org(&org, |s| {
                let org = s.orgs.records.get(&org);
                let now = org.and_then(|o| o.outbound_approvals.get(signer));
                (approval.prefixes).retain(|p| now.is_some_and(|now| now.prefixes.contains(p)));
            });
        }
        Some(approval)
    }

    /// The outbound client for a writing run of `app_id` on `bundle`, or why it has none:
    /// the operator turned outbound off, the bundle is no signed release, or its release
    /// declares no prefix. A declared prefix not approved for the app
    /// still gets a client, whose refusal (`AWAITING_APPROVAL`, `NOT_APPROVED`)
    /// the app can show. Every client asks the egress switch before each request
    /// (`SystemState::egress_off`) and refuses with `EGRESS_OFF` while it is off.
    /// Each request waits at most `timeout`. The cluster operator's limited secrets meet
    /// their ceilings through `spend`, the run's.
    #[allow(
        clippy::too_many_arguments,
        reason = "each is the run's own: its app, bundle, counters, secrets, wait, text sink and spend"
    )]
    fn outbound_for(
        &self,
        app_id: &str,
        bundle: &str,
        sent: Arc<std::sync::atomic::AtomicU64>,
        own: &crate::component::InstanceSecrets,
        timeout: Duration,
        texts: Option<Arc<dyn calimero_outbound::TextSink>>,
        spend: &Arc<crate::secret_use::RunSpend>,
    ) -> Result<Arc<dyn calimero_outbound::OutboundHost>, NoOutbound> {
        let service = self
            .config
            .outbound
            .as_ref()
            .ok_or(NoOutbound::NotEnabled)?;
        // The release the app runs, when its record names one for this bundle: releases may
        // share a WASM, and each declares its own prefixes and secrets. Else (a record from
        // before, or a run on a bundle the record has moved past) the bundle's release.
        let record = self.sys(|s| s.apps.records.get(app_id).cloned());
        let release = record
            .filter(|a| a.bundle == bundle)
            .and_then(|a| self.release_of_app(&a))
            .or_else(|| self.release_of(bundle))
            .ok_or(NoOutbound::NoSignedRelease)?;
        let identity = self
            .sys(|s| {
                let signer = s
                    .packages
                    .records
                    .get(&release.at.package)?
                    .signer_id
                    .clone();
                Some(calimero_outbound::AppIdentity {
                    package: release.at.package.clone(),
                    signer: signer.clone(),
                    // The credentials the release binds: the outbound gate attaches each
                    // to its host's requests itself; a release binding none sends none.
                    secrets: release.version.secrets.clone(),
                    // The owner's own values, then the deployment's (read from this
                    // node's system state at run time), for names the release still
                    // binds and no operator's secret covers; the deployment's only for a
                    // release of a package it offers, whatever the record says it runs.
                    own: {
                        let mut own = crate::component::run_secrets(
                            own,
                            s.deployment_secrets_of(app_id, &release.at.package),
                            &release.version.secrets,
                        );
                        own.0.retain(|name, _| {
                            !s.operator_covers(name, (&release.at.package, &signer))
                        });
                        own
                    },
                    // Then the cluster operator's, for an instance it grants; then this
                    // node's own operator values.
                    operator: s
                        .operator_secrets_for(
                            app_id,
                            (release.at.package.as_str(), signer.as_str()),
                            &release.version.secrets,
                        )
                        .map(|(name, o)| {
                            // Its ceiling, for the grantees it reaches this run through:
                            // asked before it is attached, told once a request carried it
                            // ([The operator's ceiling](https://calimero-network.github.io/core/protocol/secrets/#the-operators-ceiling)).
                            // Made whenever the secret has limits, even when no grantee it
                            // names reached the run (a kind of grant the meter does not
                            // know): the secret's total still counts it.
                            let meter = (!o.limits.is_empty()).then(|| {
                                let reach = crate::secret_use::Reach {
                                    grantees: s.operator_grantees(name, app_id),
                                    org: (s.apps.records.get(app_id))
                                        .map(|a| crate::system::Grantee::Org(a.org.clone())),
                                };
                                calimero_outbound::SecretMeterRef(Arc::new(
                                    spend.meter(name, reach),
                                ))
                            });
                            let secret = calimero_outbound::Secret {
                                value: zeroize::Zeroizing::new(o.value.0.clone()),
                                hosts: o.hosts.iter().cloned().collect(),
                                meter,
                            };
                            (name.clone(), secret)
                        })
                        .collect(),
                })
            })
            .ok_or(NoOutbound::NoSignedRelease)?;
        // The bytes its requests send and receive, billed as the run is (`usage::egress`).
        // An app this node's state does not know has no payer: its bytes are not metered,
        // rather than starting its series over under an empty one.
        let bytes = self
            .sys(|s| {
                s.apps
                    .records
                    .get(app_id)
                    .map(|a| crate::usage::Billed::of(s, a))
            })
            .map_or_else(Arc::default, |billed| {
                self.usage.outbound_bytes(app_id, &billed)
            });
        // Weak: a run holds no node past its stop, and a stopped one sends nothing.
        let node = (self.shared()).map_or_else(Weak::new, |n| Arc::downgrade(&n));
        let (asked, app) = (node.clone(), app_id.to_owned());
        let (package, signer) = (identity.package.clone(), identity.signer.clone());
        let gate = service
            .for_run_metered(
                identity,
                release.version.outbound.clone(),
                Arc::new(move || asked.upgrade()?.outbound_approval(&app, &package, &signer)),
                app_id.to_owned(),
                sent,
                bytes,
                Arc::clone(&self.outbound_audit),
                timeout,
                texts,
            )
            .ok_or(NoOutbound::NoPrefix)?;
        // The egress switch, asked before each request on this node's copies, so one
        // turned off refuses the next request of a run already going, over every approval.
        let app = app_id.to_owned();
        Ok(calimero_outbound::egress_gated(
            gate,
            Arc::new(move || node.upgrade()?.no_egress(&app)),
            Arc::clone(&self.outbound_audit),
            app_id.to_owned(),
        ))
    }

    /// Logs what this node's runs spent with the operator's limited secrets
    /// (`NoteOperatorSecretUse`); what is not logged stays pending for the next time.
    ///
    /// Spec: [The operator's ceiling](https://calimero-network.github.io/core/protocol/secrets/#the-operators-ceiling)
    pub async fn flush_secret_use(&self) {
        let uses = self.secret_ceilings.take();
        if uses.is_empty() {
            return;
        }
        let logged = self
            .sys_write(&SystemCmd::NoteOperatorSecretUse { uses })
            .await;
        if let Err(e) = &logged {
            warn!(status = e.status, code = %e.code, "operator secret use not logged yet");
        }
        self.secret_ceilings.settle(logged.is_ok());
    }

    /// `app`'s outbound audit: the entries of every replica that answers and of
    /// this node, newest first, at most [`calimero_outbound::MAX_AUDIT_ENTRIES`].
    /// Each node keeps the requests its own runs made, so a leader change splits
    /// an instance's requests across nodes; `partial` says a replica did not answer.
    pub async fn outbound_log(
        &self,
        app: &AppRecord,
        after: Option<&str>,
        limit: usize,
    ) -> OutboundLog {
        let mut entries = self.outbound_audit.entries(&app.app_id);
        let mut partial = false;
        let body = json!({ "app": app.app_id });
        for id in app.replicas.iter().filter(|id| **id != self.config.node_id) {
            let Some(addr) = self.sys(|s| s.replica_node(id).map(|n| n.addr.clone())) else {
                partial = true;
                continue;
            };
            let theirs = self
                .peer_forward(&addr, "internal/outbound-log", &body)
                .await
                .ok()
                .and_then(|v| {
                    serde_json::from_value::<Vec<calimero_outbound::AuditEntry>>(
                        v["entries"].clone(),
                    )
                    .ok()
                });
            match theirs {
                Some(theirs) => entries.extend(
                    theirs
                        .into_iter()
                        .take(calimero_outbound::MAX_AUDIT_ENTRIES),
                ),
                None => partial = true,
            }
        }
        let (items, next) = audit_page(entries, after, limit);
        OutboundLog {
            items,
            next,
            partial,
        }
    }

    /// This node as the `Arc` it lives in, for work that outlives a borrowed request.
    pub(crate) fn shared(&self) -> Option<Arc<Self>> {
        self.this.lock().ok().and_then(|w| w.upgrade())
    }

    /// Run `work` in a task of its own that ends when it does or when the node stops, whichever
    /// comes first: a task that holds an `Arc<Node>` (an admission, a timer round, a restore's
    /// try) and waits on a peer or a group that does not answer otherwise held the node, and
    /// with it the store and its lock, past `Running::stop` (`STOP_WAIT`). Cut at a stop, the
    /// work is cut as a crash would cut it: work recomputed from state (a pass, a restore's
    /// try, an admission) is redone after a restart, but a delta is not (a file-bytes refund
    /// cut here is lost, as it is on a crash).
    pub(crate) fn spawn_until_stopped(&self, work: impl Future<Output = ()> + Send + 'static) {
        let stopping = self.stopping.clone();
        drop(tokio::spawn(async move {
            tokio::select! {
                () = stopping.cancelled() => {}
                () = work => {}
            }
        }));
    }

    pub async fn store_blob(&self, bytes: &[u8], app: Option<&str>) -> Result<String, ApiError> {
        if bytes.len() > MAX_BLOB_BYTES {
            return Err(blob_too_large());
        }
        let id = hex::encode(calimero_identity::sha256(bytes));
        self.disk()
            .put_guarded_blob(&self.blob_guards, &id, bytes)
            .map_err(|e| ApiError::internal(&e.to_string()))?;
        self.spread_blob(&id, bytes, app).await?;
        #[cfg(feature = "testing")]
        self.push_checkpoint().await;
        Ok(id)
    }

    /// Hand a blob this node holds to every other node that may hold it (for
    /// `app`'s blob, a node whose release `app`'s owner approved, as
    /// [`Self::may_send`] judges a Raft entry); `Ok` once a majority of those
    /// holds it.
    async fn spread_blob(&self, id: &str, bytes: &[u8], app: Option<&str>) -> Result<(), ApiError> {
        let peers = self.other_nodes();
        let group = app.and_then(|a| self.sys(|s| s.apps.records.get(a).map(|r| r.group)));
        let mut eligible = Vec::with_capacity(peers.len());
        for addr in peers {
            if group.is_none() || self.may_send(&addr, group.unwrap_or(SYSTEM_GROUP)).await {
                eligible.push(addr);
            }
        }
        let body = json!({ "hash": id, "wasm": calimero_log::Bytes(bytes.to_vec()) });
        let results = futures_util::future::join_all(
            eligible
                .iter()
                .map(|addr| self.peer_post(addr, "internal/blob", &body)),
        )
        .await;
        let held = 1 + results.iter().filter(|r| r.is_ok()).count();
        if held * 2 <= eligible.len() + 1 {
            return Err(ApiError::unavailable(
                "the blob could not reach a majority of nodes",
            ));
        }
        Ok(())
    }

    /// The address of every node but this one.
    fn other_nodes(&self) -> Vec<String> {
        self.sys(|s| {
            s.replica_nodes()
                .filter(|n| n.id != self.config.node_id)
                .map(|n| n.addr.clone())
                .collect()
        })
    }

    /// The address of every replica of `app` but this node.
    pub(crate) fn other_replicas(&self, app: &AppRecord) -> Vec<String> {
        self.sys(|s| {
            app.replicas
                .iter()
                .filter(|r| **r != self.config.node_id)
                .filter_map(|r| s.replica_node(r).map(|n| n.addr.clone()))
                .collect()
        })
    }

    /// Removes this node's bytes of the files of an app that was deleted (its group no longer
    /// hosted), but a segment another app hosted here lists too: a file is named by its content.
    fn drop_deleted_files(&self, g: &Group<AppMachine>) {
        let segments: Vec<String> = g.read_local(|m, _| {
            (m.state.component.blobs.records.values())
                .flat_map(|r| r.file.segments.clone())
                .collect()
        });
        self.delete_unheld_segments(segments.iter().map(String::as_str));
    }

    /// Whether `hash` is code (a bundle, a package release): any node may fetch it, and it is
    /// never deleted as a blob.
    pub(crate) fn is_code_blob(&self, hash: &str) -> bool {
        self.sys(|s| {
            s.packages.bundles.contains_key(hash)
                || s.packages
                    .records
                    .values()
                    .any(|p| p.versions.values().any(|v| v.mpk == hash))
        })
    }

    /// Hand `to` (nodes about to become replicas of `app`) the bytes the app
    /// needs that live outside its log: its bundles and every blob its state
    /// marks. They would otherwise be fetched from a peer on first use, and a
    /// cluster grown from one node holds them only on that node: once it is
    /// gone, nobody could run the app. `held` names what `to` already hold; answers
    /// everything they hold now. A put a node does not take is sent again for `again_within`.
    pub async fn hand_over_bytes(
        &self,
        app: &AppRecord,
        g: &Group<AppMachine>,
        to: &[(NodeId, String)],
        held: &HashSet<String>,
        again_within: Duration,
    ) -> Result<HashSet<String>, ApiError> {
        let mut now = held.clone();
        if to.is_empty() {
            return Ok(now);
        }
        let (bundle, compute) = g.read_local(|m, _| {
            let compute = m.state.component.head.compute_bundle.clone();
            (m.state.bundle.clone(), compute)
        });
        let bundle = bundle.unwrap_or_else(|| app.bundle.clone());
        for bundle in [Some(bundle), compute].into_iter().flatten() {
            if now.insert(bundle.clone()) {
                let wasm = self.bundle_wasm(&bundle).await?;
                self.hand_to(&bundle, wasm, to, again_within).await?;
            }
        }
        // One segment in memory at a time: an app may hold many large ones.
        let segments: Vec<String> = g.read_local(|m, _| {
            (m.state.component.blobs.records.values())
                .flat_map(|r| r.file.segments.clone())
                .collect()
        });
        for hash in segments {
            if !now.insert(hash.clone()) {
                continue;
            }
            let bytes =
                axum::body::Bytes::from(self.segment_from(&hash, &self.other_nodes()).await?);
            for (id, addr) in to {
                put_until_taken(*id, again_within, || {
                    self.put_segment_on(addr, &hash, bytes.clone())
                })
                .await?;
            }
        }
        Ok(now)
    }

    /// Store `bytes` (named by their hash) on each of `to`.
    async fn hand_to(
        &self,
        hash: &str,
        bytes: Vec<u8>,
        to: &[(NodeId, String)],
        again_within: Duration,
    ) -> Result<(), ApiError> {
        let body = json!({ "hash": hash, "wasm": calimero_log::Bytes(bytes) });
        for (id, addr) in to {
            put_until_taken(*id, again_within, || async {
                let _ok = self.peer_post(addr, "internal/blob", &body).await?;
                Ok(())
            })
            .await?;
        }
        Ok(())
    }

    /// The bytes of segment `hash` stored here, read off the async workers; one that is not its
    /// hash is dropped.
    pub(crate) fn local_segment(&self, hash: &str) -> Option<Vec<u8>> {
        #[cfg(feature = "testing")]
        let _n = (self.probes.segment_reads).fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let get = || {
            #[cfg(feature = "testing")]
            if let Some(wait) = crate::testing::DISK_WAIT.get(&self.config.data_dir) {
                std::thread::sleep(wait);
            }
            self.engine.get_segment(hash)
        };
        match off_workers(get) {
            Ok(Some(bytes))
                if off_workers(|| hex::encode(calimero_identity::sha256(&bytes))) == hash =>
            {
                Some(bytes)
            }
            Ok(Some(_)) => {
                warn!(segment = %hash, "a stored segment is not its hash; dropping it");
                let _dropped = self.disk().delete_segment(hash);
                None
            }
            _ => None,
        }
    }

    /// Segment `hash` from this node, else from `peers`, kept here after.
    pub(crate) async fn segment_from(
        &self,
        hash: &str,
        peers: &[String],
    ) -> Result<Vec<u8>, ApiError> {
        if let Some(bytes) = self.local_segment(hash) {
            return Ok(bytes);
        }
        for addr in peers {
            if let Ok(Some(bytes)) = self.ask_segment(addr, hash).await {
                return self.keep_segment(hash, bytes).await;
            }
        }
        Err(ApiError::unavailable("no peer holds the segment"))
    }

    /// Segment `hash` from the node at `addr`, checked; `None` where that says it has none.
    pub(super) async fn ask_segment(
        &self,
        addr: &str,
        hash: &str,
    ) -> eyre::Result<Option<Vec<u8>>> {
        let path = format!("internal/segment/{hash}");
        let resp = match self.peer_raw(addr, reqwest::Method::GET, &path, None).await {
            Ok(resp) => resp,
            Err(e) if (e.downcast_ref::<ApiError>()).is_some_and(|e| e.status == 404) => {
                return Ok(None)
            }
            Err(e) => return Err(e),
        };
        let bytes =
            calimero_sealed::client::read_body_capped(resp, crate::files::SEGMENT_BYTES).await?;
        if hex::encode(calimero_identity::sha256(&bytes)) != hash {
            eyre::bail!("{addr} answered other bytes than the segment's");
        }
        Ok(Some(bytes))
    }

    /// Stores segment `hash` on this node, off the async workers: a synced write of up to a segment.
    pub async fn keep_segment<B>(&self, hash: &str, bytes: B) -> Result<B, ApiError>
    where
        B: AsRef<[u8]> + Send + 'static,
    {
        #[cfg(feature = "testing")]
        if crate::testing::SEGMENTS_NOT_KEPT.get(&self.config.data_dir) == Some(true) {
            return Err(ApiError::internal("no space left"));
        }
        self.disk()
            .put_segment(hash, bytes.as_ref())
            .map(|()| bytes)
            .map_err(|e| ApiError::internal(&e.to_string()))
    }

    /// Store segment `hash` on the node at `addr`, raw.
    pub(crate) async fn put_segment_on(
        &self,
        addr: &str,
        hash: &str,
        bytes: axum::body::Bytes,
    ) -> eyre::Result<()> {
        let path = format!("internal/segment/{hash}");
        let _ok = self
            .peer_raw(addr, reqwest::Method::PUT, &path, Some(bytes))
            .await?;
        Ok(())
    }

    /// A blob's bytes from a peer (this node missed it), kept here after.
    pub async fn fetch_blob(&self, id: &str) -> Result<Vec<u8>, ApiError> {
        self.fetch_blob_from(id, &self.other_nodes()).await
    }

    /// [`Self::fetch_blob`] asking only `peers`.
    pub(crate) async fn fetch_blob_from(
        &self,
        id: &str,
        peers: &[String],
    ) -> Result<Vec<u8>, ApiError> {
        for addr in peers {
            let Ok(v) = self
                .peer_post(addr, "internal/blob/get", &json!({ "hash": id }))
                .await
            else {
                continue;
            };
            let Ok(bytes) = serde_json::from_value::<calimero_log::Bytes>(v["wasm"].clone()) else {
                continue;
            };
            if hex::encode(calimero_identity::sha256(&bytes.0)) == id {
                self.disk()
                    .put_blob(id, &bytes.0)
                    .map_err(|e| ApiError::internal(&e.to_string()))?;
                return Ok(bytes.0);
            }
        }
        Err(ApiError::unavailable("no peer holds the blob"))
    }

    /// What `app`'s storage holds, from a replica: this node's if it hosts the
    /// app, else one that does.
    pub async fn storage_stats(
        &self,
        app: &AppRecord,
    ) -> Result<crate::app::StorageStats, ApiError> {
        self.stats_from(app, false).await
    }

    /// [`Self::storage_stats`] as `app`'s leader answers it (a linearizable
    /// read), so a caller sees what it wrote through any node.
    pub async fn storage_stats_strong(
        &self,
        app: &AppRecord,
    ) -> Result<crate::app::StorageStats, ApiError> {
        self.stats_from(app, true).await
    }

    async fn stats_from(
        &self,
        app: &AppRecord,
        strong: bool,
    ) -> Result<crate::app::StorageStats, ApiError> {
        if let Some(g) = self.replica_group(app) {
            if !strong {
                return Ok(g.read_local(|m, _| m.storage_stats()));
            }
            if let Ok(stats) = g.read_strong(|m, _| m.storage_stats()).await {
                return Ok(stats);
            }
        }
        let body = json!({ "app": app.app_id, "strong": strong });
        let asked = async {
            for id in &app.replicas {
                let Some(addr) = self.sys(|s| s.replica_node(id).map(|n| n.addr.clone())) else {
                    continue;
                };
                if let Ok(v) = self.peer_forward(&addr, "internal/storage", &body).await {
                    if let Ok(stats) = serde_json::from_value::<StatsWire>(v) {
                        return Some(stats.into());
                    }
                }
            }
            None
        };
        (tokio::time::timeout(STATS_WAIT.min(self.request_wait()), asked).await)
            .ok()
            .flatten()
            .ok_or_else(|| ApiError::unavailable("no replica answered"))
    }

    /// When `app` last committed a write (Unix milliseconds,
    /// [`crate::app::AppMachine::last_write_ms`]), as a replica applied it:
    /// `Self::replica_progress`'s. `None` before the app's first write, and
    /// when no replica answered.
    pub async fn last_write_ms(&self, app: &AppRecord) -> Option<u64> {
        self.replica_progress(app).await?.last_write_ms
    }

    /// How far a replica of `app` got: this node's own if it hosts the app, else the
    /// first replica that answers `internal/last-write`. `None` when no replica answered.
    pub(crate) async fn replica_progress(&self, app: &AppRecord) -> Option<ReplicaProgress> {
        if let Some(g) = self.replica_group(app) {
            return Some(g.read_local(|m, _| ReplicaProgress {
                applied: Some(m.state.last_index),
                last_write_ms: m.last_write_ms(),
            }));
        }
        let body = json!({ "app": app.app_id });
        for id in &app.replicas {
            let Some(addr) = self.sys(|s| s.replica_node(id).map(|n| n.addr.clone())) else {
                continue;
            };
            if let Ok(v) = self.peer_forward(&addr, "internal/last-write", &body).await {
                return Some(ReplicaProgress {
                    // A replica on a release before answers without it.
                    applied: v["appliedIndex"].as_u64(),
                    last_write_ms: v["lastWriteMs"].as_u64(),
                });
            }
        }
        None
    }

    /// How far `app`'s group got, as far as its replicas can say: every replica asked at
    /// once (this node's own read if it is one, else `internal/last-write`), the furthest
    /// applied index and the latest write among those that answer. `None` unless a
    /// majority of the replicas answer (`furthest_progress`): any committed entry is
    /// on a majority, so the furthest of a majority holds it, where the first replica to
    /// answer may be behind. For an undo's lost writes (`api::undo::lost_writes`).
    pub async fn group_progress(&self, app: &AppRecord) -> Option<ReplicaProgress> {
        let body = json!({ "app": app.app_id });
        let answers = futures_util::future::join_all(app.replicas.iter().map(|id| {
            let body = &body;
            async move {
                if *id == self.config.node_id {
                    let g = self.hosted(&app.app_id)?;
                    return Some(g.read_local(|m, _| ReplicaProgress {
                        applied: Some(m.state.last_index),
                        last_write_ms: m.last_write_ms(),
                    }));
                }
                let addr = self.sys(|s| s.replica_node(id).map(|n| n.addr.clone()))?;
                let v = self
                    .peer_forward(&addr, "internal/last-write", body)
                    .await
                    .ok()?;
                Some(ReplicaProgress {
                    // A replica on a release before answers without it.
                    applied: v["appliedIndex"].as_u64(),
                    last_write_ms: v["lastWriteMs"].as_u64(),
                })
            }
        }))
        .await;
        let answers: Vec<ReplicaProgress> = answers.into_iter().flatten().collect();
        furthest_progress(&answers, app.replicas.len())
    }

    /// A component app's xcalls, `{ pending, deadLetters }`: this node's
    /// replica's if it hosts the app, else the first replica that answers
    /// `internal/xcalls`, as [`Self::storage_stats`].
    pub async fn app_xcalls(&self, app: &AppRecord) -> Result<Value, ApiError> {
        if let Some(g) = self.replica_group(app) {
            return Ok(g.read_local(|m, _| m.xcalls_report()));
        }
        let body = json!({ "app": app.app_id });
        for id in &app.replicas {
            let Some(addr) = self.sys(|s| s.replica_node(id).map(|n| n.addr.clone())) else {
                continue;
            };
            if let Ok(v) = self.peer_forward(&addr, "internal/xcalls", &body).await {
                return Ok(v);
            }
        }
        Err(ApiError::unavailable("no replica answered"))
    }

    /// After an app forgot blob `id`: delete its bytes on every node, unless
    /// another app still marks it or it is a bundle or a package release.
    pub async fn collect_blob(&self, id: &[u8; 32]) {
        let hex_id = hex::encode(id);
        if self.is_code_blob(&hex_id) {
            return;
        }
        let deletion = self.blob_guards.begin_deletion(&hex_id);
        if self.blob_in_use(id).await {
            return;
        }
        #[cfg(feature = "testing")]
        self.deletion_checkpoint().await;
        match self.disk().delete_blob(&deletion, &hex_id) {
            None => return,
            Some(Err(e)) => warn!(blob = %hex_id, error = %e, "blob not deleted"),
            Some(Ok(_)) => {}
        }
        let peers: Vec<String> = self.sys(|s| {
            s.replica_nodes()
                .filter(|n| n.id != self.config.node_id)
                .map(|n| n.addr.clone())
                .collect()
        });
        let body = json!({ "hash": hex_id });
        let _r = futures_util::future::join_all(
            peers
                .iter()
                .map(|addr| self.peer_post(addr, "internal/blob/delete", &body)),
        )
        .await;
    }

    /// Whether any app holds `id`, as each app's leader answers it (a lagging replica could miss
    /// a mark committed a moment ago). Unknown counts as
    /// in use: never delete what an app may need. Every deletion of bytes asks this.
    pub(crate) async fn blob_in_use(&self, id: &[u8; 32]) -> bool {
        let apps: Vec<AppRecord> = self.sys(|s| s.apps.records.values().cloned().collect());
        for app in &apps {
            if self.blob_held_strong(app, id).await.unwrap_or(true) {
                return true;
            }
        }
        false
    }

    /// Whether `app` holds `id`, as its leader answers it (a linearizable read); `None` when no
    /// replica could answer as leader.
    pub async fn blob_held_strong(&self, app: &AppRecord, id: &[u8; 32]) -> Option<bool> {
        self.blob_asked_strong(app, id, false).await
    }

    /// Whether `id` is one of `app`'s sealed files, as its leader answers it.
    pub async fn file_held_strong(&self, app: &AppRecord, id: &[u8; 32]) -> Option<bool> {
        self.blob_asked_strong(app, id, true).await
    }

    /// `id`'s size and seal if it is one of `app`'s sealed files, as its leader answers it;
    /// `None` if no replica answered as leader.
    pub async fn file_record_strong(
        &self,
        app: &AppRecord,
        id: &[u8; 32],
    ) -> Option<Option<(u64, crate::component::blobs::FileSeal)>> {
        let body = json!({
            "app": app.app_id, "id": hex::encode(id), "strong": true, "file": true, "record": true
        });
        self.ask_leader(
            app,
            body,
            |m| m.file_record(id),
            |v| {
                let Some(record) = v.get("record") else {
                    return Some(None);
                };
                let size = record["size"].as_u64()?;
                let seal = serde_json::from_value(record["seal"].clone()).ok()?;
                Some(Some((size, seal)))
            },
        )
        .await
    }

    /// The leader's answer to whether `id` is held (`file`: held as a sealed file).
    async fn blob_asked_strong(&self, app: &AppRecord, id: &[u8; 32], file: bool) -> Option<bool> {
        let body = json!({
            "app": app.app_id, "id": hex::encode(id), "strong": true, "file": file
        });
        self.ask_leader(
            app,
            body,
            |m| {
                if file {
                    m.is_sealed_file(id)
                } else {
                    m.holds_blob(id)
                }
            },
            |v| v["held"].as_bool(),
        )
        .await
    }

    /// A linearizable read of `app`'s state: here if this node leads it, else the first
    /// replica that answers `body` as leader, asked again until [`LEADER_ANSWER_WAIT`] passes.
    async fn ask_leader<T>(
        &self,
        app: &AppRecord,
        body: Value,
        ask: impl Fn(&AppMachine) -> T,
        parse: impl Fn(&Value) -> Option<T>,
    ) -> Option<T> {
        let deadline = tokio::time::Instant::now() + LEADER_ANSWER_WAIT;
        loop {
            if let Some(answer) = self.ask_leader_once(app, &body, &ask, &parse).await {
                return Some(answer);
            }
            let pause = tokio::time::sleep(Duration::from_millis(150));
            if tokio::time::timeout_at(deadline, pause).await.is_err() {
                return None;
            }
        }
    }

    /// One pass of [`Self::ask_leader`] over this node and the other replicas.
    async fn ask_leader_once<T>(
        &self,
        app: &AppRecord,
        body: &Value,
        ask: &impl Fn(&AppMachine) -> T,
        parse: &impl Fn(&Value) -> Option<T>,
    ) -> Option<T> {
        if let Some(g) = self.replica_group(app) {
            if let Ok(answer) = g.read_strong(|m, _| ask(m)).await {
                return Some(answer);
            }
        }
        let others: Vec<String> = self.sys(|s| {
            app.replicas
                .iter()
                .filter(|r| **r != self.config.node_id)
                .filter_map(|r| s.replica_node(r).map(|n| n.addr.clone()))
                .collect()
        });
        for addr in others {
            if let Ok(v) = self.peer_forward(&addr, "internal/blob/held", body).await {
                if let Some(answer) = parse(&v) {
                    return Some(answer);
                }
            }
        }
        None
    }

    pub async fn blob_held(&self, app: &AppRecord, id: &[u8; 32]) -> Result<bool, ApiError> {
        if let Some(g) = self.replica_group(app) {
            if g.read_local(|m, _| m.holds_blob(id)) {
                return Ok(true);
            }
        }
        let others: Vec<String> = self.sys(|s| {
            app.replicas
                .iter()
                .filter(|r| **r != self.config.node_id)
                .filter_map(|r| s.replica_node(r).map(|n| n.addr.clone()))
                .collect()
        });
        let body = json!({ "app": app.app_id, "id": hex::encode(id) });
        for addr in others {
            if let Ok(v) = self.peer_forward(&addr, "internal/blob/held", &body).await {
                if v["held"].as_bool() == Some(true) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Where a run of `app_id` on `bundle` is billed ([`crate::usage`]). Read
    /// before the run's proposal, outside the app group's locks.
    pub(crate) fn meter(&self, app_id: &str, bundle: &str) -> Meter {
        Meter {
            app: app_id.to_owned(),
            billed: self
                .sys(|s| {
                    s.apps
                        .records
                        .get(app_id)
                        .map(|a| crate::usage::Billed::of(s, a))
                })
                .unwrap_or_default(),
            bundle: bundle.to_owned(),
        }
    }

    /// Run `f`, one WASM run of `kind`, off the async workers ([`off_workers`]),
    /// add the CPU and memory it took (its `peak` memory, [`crate::usage::Usage::ran`])
    /// to `meter`'s app and its wall time to `calimero_wasm_run_duration_seconds`: on
    /// the thread that runs it, on this node, whatever becomes of its result.
    pub(crate) fn metered<R>(
        &self,
        meter: &Meter,
        kind: calimero_app_host::InvocationKind,
        f: impl FnOnce() -> R,
        peak: impl FnOnce(&R) -> Option<u64>,
    ) -> R {
        let (out, run) = off_workers(|| crate::usage::measure(f));
        self.count_run(meter, kind, run, peak(&out));
        out
    }

    /// Adds one finished WASM run to `meter`'s app and to the metrics ([`Self::metered`]).
    pub(crate) fn count_run(
        &self,
        meter: &Meter,
        kind: calimero_app_host::InvocationKind,
        run: crate::usage::Run,
        peak: Option<u64>,
    ) {
        self.usage.ran(meter, run, peak);
        crate::metrics::wasm_run(kind, run.wall);
        #[cfg(feature = "testing")]
        if kind == calimero_app_host::InvocationKind::Call {
            self.probes
                .call_runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(run.wall);
        }
    }

    /// Sample the state and blob bytes of every app hosted here
    /// (`calimero_app_state_bytes`, `calimero_app_blob_bytes`). Each app's scan
    /// holds its group's read lock, as `GET /apps/{app}/storage` does.
    pub fn sample_usage(&self) {
        let hosted: Vec<(String, crate::usage::Billed)> = self.sys(|s| {
            s.apps
                .records
                .values()
                .map(|a| (a.app_id.clone(), crate::usage::Billed::of(s, a)))
                .collect()
        });
        for (app, billed) in hosted {
            let Some(g) = self.hosted(&app) else {
                continue;
            };
            let stats = g.read_local(|m, _| m.storage_stats());
            self.usage
                .stored(&app, &billed, stats.bytes, stats.blob_bytes);
            self.usage.on_disk(
                &app,
                &billed,
                self.engine.group_disk_bytes(g.status().group),
            );
        }
    }

    /// Count an appended entry that applied as a conflict.
    fn count_conflict(&self, applied: &Applied) {
        if applied.conflict {
            let _prev = self
                .conflicts
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Apply a presence update here and pass it to every other node; it
    /// does not wait for them (presence is best effort, and refreshed).
    pub fn publish_presence(self: &Arc<Self>, u: crate::presence::Update) {
        if !self.presence.apply(&u, crate::types::now_ms()).spreads() {
            return;
        }
        let peers: Vec<String> = self.sys(|s| {
            s.replica_nodes()
                .filter(|n| n.id != self.config.node_id)
                .map(|n| n.addr.clone())
                .collect()
        });
        let node = Arc::clone(self);
        let body = serde_json::to_value(&u).unwrap_or_default();
        let group = self.sys(|s| s.apps.records.get(&u.app).map(|a| a.group));
        self.spawn_until_stopped(async move {
            // Only to nodes whose release may hold the app's data.
            let mut eligible = Vec::with_capacity(peers.len());
            for addr in peers {
                if let Some(g) = group {
                    if node.may_send(&addr, g).await {
                        eligible.push(addr);
                    }
                }
            }
            let _r = futures_util::future::join_all(
                eligible
                    .iter()
                    .map(|addr| node.peer_post(addr, "internal/presence", &body)),
            )
            .await;
        });
    }

    /// Run a call on this node, which must be the app group's leader.
    async fn call_local(
        &self,
        g: &Group<AppMachine>,
        req: &CallRequest,
    ) -> Result<Applied, WriteError> {
        // The caller's standing (org role, teams, read-only rows) and the app's group are read
        // below: they must include every change committed before the call, wherever it was.
        let of = (req.sys_index, req.org_index);
        match self.left_now(&req.app_id, g.id(), of).await {
            Some(false) => {}
            Some(true) => return Err(WriteError::Unavailable(ANOTHER_GROUP.into())),
            None => return Err(WriteError::Unavailable(BEHIND.into())),
        }
        if req.host && req.method == "__upgrade" {
            return self.upgrade_local(g, req).await;
        }
        // What reaches here is one of the node's own commands: a component's calls
        // are `call_component`'s, and an SDK 0.12 app runs nothing.
        let executor = g.read_local(|m, _| m.state.executor());
        if executor == Some(Kind::Component)
            && req.host
            && matches!(
                req.method.as_str(),
                "__bytes_egress" | "__egressed" | "__exported"
            )
        {
            return self.component_blob_cmd(g, req).await;
        }
        if executor == Some(Kind::Component)
            && req.host
            && matches!(req.method.as_str(), "__secret_set" | "__secret_clear")
        {
            return self.component_secret_cmd(g, req).await;
        }
        if executor == Some(Kind::Component)
            && req.host
            && matches!(req.method.as_str(), "__job_cancel" | "__jobs_transferred")
        {
            return self.component_job_cancel_cmd(g, req).await;
        }
        let why = match executor {
            Some(Kind::Component) => COMPONENT_REFUSES,
            Some(Kind::Wasmer) => crate::app::WASMER_GONE,
            None => return Err(WriteError::Unavailable(NOT_STARTED.into())),
        };
        Ok(Applied {
            index: g.applied(),
            status: Status::AppError,
            result: Value::Null,
            error: Value::String(why.into()),
            events: Vec::new(),
            conflict: false,
        })
    }

    /// Switch an app to a new bundle, running its migration export if named.
    async fn upgrade_local(
        &self,
        g: &Group<AppMachine>,
        req: &CallRequest,
    ) -> Result<Applied, WriteError> {
        // A group a restore still fills takes no code: naming some there would pass for the backup's
        // state. One the app left takes none either, nor one the upgrade was not judged on.
        let named = req.args.get("group").and_then(Value::as_u64);
        let takes_code = |a: &AppRecord| a.group == g.id() && a.restore.is_none();
        let present = self.sys(|s| s.apps.records.get(&req.app_id).is_some_and(takes_code));
        if !present || named.is_some_and(|group| group != g.id()) {
            return Err(WriteError::Unavailable(ANOTHER_GROUP.into()));
        }
        let bundle = req
            .args
            .get("bundle")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let compute_bundle = req
            .args
            .get("computeBundle")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let migrate = req
            .args
            .get("migrate")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // Judged from the executor the app's state names, or, before its `init`
        // applied (none named yet), the one the replicated app record names
        // (decided once, at creation); and from the target's WASM.
        let recorded = self
            .sys(|s| s.apps.records.get(&req.app_id).map(|a| a.executor))
            .unwrap_or(Kind::Wasmer);
        let from = g.read_local(|m, _| m.state.executor()).unwrap_or(recorded);
        let to = self
            .executor_of(&bundle)
            .await
            .map_err(|e| WriteError::Unavailable(e.message))?;
        let refused = match (from, to) {
            (Kind::Component, Kind::Component) => None,
            (Kind::Wasmer, _) => Some(crate::app::WASMER_GONE.to_owned()),
            (_, Kind::Wasmer) => Some(format!(
                "upgrade refused: {bundle}: {}",
                crate::error::UNSUPPORTED_BUNDLE
            )),
        };
        if let Some(why) = refused {
            return Ok(Applied {
                index: g.applied(),
                status: Status::AppError,
                result: Value::Null,
                error: Value::String(why),
                events: Vec::new(),
                conflict: false,
            });
        }
        let restore_point = (req.args.get("restorePoint"))
            .and_then(|point| serde_json::from_value(point.clone()).ok());
        let strict = true;
        let judged_on = match req
            .args
            .get("from")
            .map(|f| component::JudgedOn::parse(f, strict))
        {
            None => None,
            Some(Ok(judged)) => judged,
            Some(Err(why)) => {
                return Ok(Applied {
                    index: g.applied(),
                    status: Status::AppError,
                    result: Value::Null,
                    error: Value::String(why.to_owned()),
                    events: Vec::new(),
                    conflict: false,
                })
            }
        };
        self.upgrade_component(
            g,
            &bundle,
            compute_bundle.as_deref(),
            migrate.as_deref(),
            judged_on.as_ref(),
            restore_point,
        )
        .await
    }

    /// Run a call wherever the app's leader is.
    pub async fn call(&self, req: &CallRequest) -> Result<Applied, ApiError> {
        // The loop below retries forwards that timed out and calls that raced a
        // leader change; a call that did commit must replay, not run again.
        let keyed;
        let req = if req.idempotency_key.is_some() {
            req
        } else {
            let mut r = req.clone();
            r.idempotency_key = Some(format!(
                "{}{}",
                crate::app::NODE_KEY_PREFIX,
                calimero_identity::b64url(&calimero_identity::random::<16>())
            ));
            keyed = r;
            &keyed
        };
        let mut app = self.app(&req.app_id).await?;
        if app.executor == Kind::Wasmer {
            return Err(ApiError::unsupported_engine());
        }
        // A component's calls are `call_component`'s (the API routes them there);
        // only the node's own commands reach here.
        if !req.host {
            return Err(ApiError::new(409, "NOT_SUPPORTED", COMPONENT_REFUSES));
        }
        // The entry carries the arguments, so arguments past the cap never
        // fit: refuse here rather than forward a megabyte to the leader first.
        let args_len = serde_json::to_vec(&req.args).map_or(0, |a| a.len());
        if args_len > calimero_log::MAX_ENTRY_BYTES {
            return Err(status_of(&WriteError::TooLarge {
                size: args_len,
                max: calimero_log::MAX_ENTRY_BYTES,
            }));
        }
        let body = serde_json::to_value(req).map_err(|e| ApiError::internal(&e.to_string()))?;
        // Every try is bounded, but 30 of them that each wait on a peer that does not answer
        // (a forward's `FORWARD_TIMEOUT`) held the request for minutes: the tries stop at
        // `APP_WRITE_TIMEOUT`.
        let until = tokio::time::Instant::now() + self.request_wait();
        let mut last = ApiError::unavailable("the call could not be logged in time; try again");
        let mut tried = Vec::new();
        for _attempt in 0..30 {
            if tokio::time::Instant::now() >= until {
                break;
            }
            if self.left_for(&req.app_id, app.group) {
                app = self.app(&req.app_id).await?;
            }
            // A conflict (the diff was built on state a leader change replaced)
            // applied nothing and recorded no idempotency key: run it again.
            let target = if let Some(g) = self.replica_group(&app) {
                match self.call_local(&g, req).await {
                    Ok(a) if a.conflict => None,
                    Ok(a) => return Ok(a),
                    Err(WriteError::NotLeader {
                        leader: Some((id, addr)),
                    }) if id != self.config.node_id && !addr.is_empty() => Some(addr),
                    // No leader will take it either: answer now, as a forward does.
                    Err(e @ WriteError::TooLarge { .. }) => return Err(status_of(&e)),
                    // The group did not commit within `APP_WRITE_TIMEOUT`: `503` now, not 30
                    // tries that each wait as long. The entry may still commit: a retry with
                    // the caller's own key replays it; a node key is never shown to the caller.
                    Err(e @ WriteError::TimedOut { .. }) => return Err(status_of(&e)),
                    Err(e) => {
                        debug!(error = %e, "call not yet possible here");
                        last = status_of(&e);
                        None
                    }
                }
            } else {
                self.next_replica(&app, &mut tried)
            };
            if let Some(addr) = target {
                match self.peer_forward(&addr, "internal/call", &body).await {
                    Ok(v) => {
                        let a: Applied = serde_json::from_value(v)
                            .map_err(|e| ApiError::internal(&e.to_string()))?;
                        if !a.conflict && !from_empty_copy(&a) {
                            return Ok(a);
                        }
                    }
                    Err(e) => match e.downcast::<ApiError>() {
                        Ok(api) if api.code != "UNAVAILABLE" => return Err(api),
                        Ok(api) => last = api,
                        Err(_) => {}
                    },
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        Err(last)
    }

    /// Answer an internal call (from a peer): run it here, without forwarding
    /// further. The node's own commands (`req.host`) are the node's.
    pub async fn call_here_any(&self, req: &CallRequest) -> Result<Value, ApiError> {
        let app = self.app(&req.app_id).await?;
        if app.executor == Kind::Wasmer {
            return Err(ApiError::unsupported_engine());
        }
        if !req.host {
            crate::types::require_app_component(&app)?;
            let (a, opened) = self.call_here_component(&app, req).await?;
            #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
            let mut answer = component::applied_json(&a, &opened)?;
            #[cfg(feature = "testing")]
            crate::testing::answer_shaped(&self.config.data_dir, &mut answer);
            return Ok(answer);
        }
        let a = self.call_here(req).await?;
        serde_json::to_value(a).map_err(|e| ApiError::internal(&e.to_string()))
    }

    /// Answer an internal call (from a peer): run it here, without forwarding further.
    pub async fn call_here(&self, req: &CallRequest) -> Result<Applied, ApiError> {
        let app = self.app(&req.app_id).await?;
        #[cfg(feature = "testing")]
        if crate::testing::empty_copies_answer_as_earlier(&self.config.data_dir)
            && self.replica_group(&app).is_none()
        {
            return Ok(Applied {
                index: 0,
                status: Status::AppError,
                result: Value::Null,
                error: Value::String(crate::app::WASMER_GONE.into()),
                events: Vec::new(),
                conflict: false,
            });
        }
        let g = self
            .app_group(app.group)
            .filter(|g| has_copy(g))
            .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
        match self.call_local(&g, req).await {
            Ok(a) => Ok(a),
            Err(WriteError::NotLeader {
                leader: Some((id, addr)),
            }) if id != self.config.node_id && !addr.is_empty() => {
                let body =
                    serde_json::to_value(req).map_err(|e| ApiError::internal(&e.to_string()))?;
                let v = self
                    .peer_forward(&addr, "internal/call", &body)
                    .await
                    .map_err(|e| ApiError::unavailable(&e.to_string()))?;
                serde_json::from_value(v).map_err(|e| ApiError::internal(&e.to_string()))
            }
            Err(e) => Err(status_of(&e)),
        }
    }

    /// The applied index of the leader of `group`, `app_id`'s, asked of the leader at `addr`
    /// (`internal/app/index`): `None` when it does not answer one, or answers for the group of
    /// before a restore.
    async fn app_read_index(&self, addr: &str, app_id: &str, group: GroupId) -> Option<u64> {
        let asked = json!({ "appId": app_id });
        let answer = self.peer_forward(addr, "internal/app/index", &asked).await;
        index_of(&answer.ok()?, group)
    }

    /// App group `group`'s read-index rounds, shared by the strong views of its app on this
    /// node (`ReadRounds`).
    fn app_round(&self, group: GroupId) -> Arc<ReadRounds> {
        rounds_of(&self.app_reads, group)
    }

    /// A read index of `g`, the group of `app_id`, begun after this caller arrived and shared
    /// with the strong views of the app arriving at the same moment: its leader's applied
    /// index once it confirmed it leads, asked of the leader through `internal/app/index`
    /// when this node does not lead. `None` when no leader answered; the caller then takes
    /// the path of one view alone, which reports why.
    /// ([Strong views](https://calimero-network.github.io/core/protocol/reads/))
    async fn app_read_round(&self, g: &Group<AppMachine>, app_id: &str) -> Option<u64> {
        let rounds = self.app_round(g.id());
        rounds
            .round(
                Duration::ZERO,
                Box::pin(async {
                    let _prev = self
                        .app_read_rounds
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    #[cfg(feature = "testing")]
                    if let Some((leader, delay)) =
                        crate::testing::misled_read_round(&self.config.public_url)
                    {
                        tokio::time::sleep(delay).await;
                        return self.app_read_index(&leader, app_id, g.id()).await;
                    }
                    match g.read_strong(|_, applied| applied).await {
                        Ok(i) => Some(i),
                        Err(WriteError::NotLeader {
                            leader: Some((id, addr)),
                        }) if id != self.config.node_id && !addr.is_empty() => {
                            self.app_read_index(&addr, app_id, g.id()).await
                        }
                        Err(_) => None,
                    }
                }),
            )
            .await
    }

    /// The app's read index from whichever other replica leads: a replica that just joined does
    /// not know which.
    async fn ask_leader_index(&self, app_id: &str, group: GroupId) -> Option<u64> {
        let addrs: Vec<String> = self.sys(|s| {
            let app = s.apps.records.get(app_id)?;
            let others = app.replicas.iter().filter(|r| **r != self.config.node_id);
            Some(
                others
                    .filter_map(|r| s.replica_node(r).map(|n| n.addr.clone()))
                    .collect(),
            )
        })?;
        let mut asked: FuturesUnordered<_> = addrs
            .iter()
            .map(|a| self.app_read_index(a, app_id, group))
            .collect();
        while let Some(answer) = asked.next().await {
            if answer.is_some() {
                return answer;
            }
        }
        None
    }

    /// The newest entry of `g`, the group of `app_id`, as its leader confirms it: one question for
    /// all the streams that ask at the same moment.
    async fn newest_entry(&self, g: &Group<AppMachine>, app_id: &str) -> Option<u64> {
        rounds_of(&self.newest_reads, g.id())
            .round(Duration::ZERO, async {
                let others = || async { self.ask_leader_index(app_id, g.id()).await.ok_or(()) };
                let known = async {
                    match self.app_read_round(g, app_id).await {
                        Some(index) => Ok(index),
                        None => others().await,
                    }
                };
                // One remembered as the leader may never answer: the others are asked beside it.
                let beside = async {
                    tokio::time::sleep(KNOWN_LEADER_WAIT).await;
                    others().await
                };
                let first = futures_util::future::select_ok([known.boxed(), beside.boxed()]).await;
                first.ok().map(|(index, _other)| index)
            })
            .await
    }

    /// Whether this node shows, within `Config::read_wait`, that it applied all that `g`, the group
    /// of `app_id`, had confirmed when this was asked. `false` too when no leader answered.
    pub(crate) async fn applied_confirmed(&self, g: &Group<AppMachine>, app_id: &str) -> bool {
        let wait = self.config.read_wait;
        let applied = async {
            let index = self.newest_entry(g, app_id).await?;
            g.wait_applied(index, wait).await.then_some(())
        };
        matches!(tokio::time::timeout(wait, applied).await, Ok(Some(())))
    }

    /// Where a stream of `app_id`'s events from entry `from` on starts in `g`'s ring. A `from`
    /// past every entry ([`LIVE_EVENTS`], or an index of before a restore) is only the
    /// events after what the group's leader confirms now, or none would ever reach it.
    pub(crate) async fn event_place(
        &self,
        g: &Group<AppMachine>,
        app_id: &str,
        from: u64,
    ) -> Result<EventPlace, ApiError> {
        let (ring, applied) = g.read_local(|m, applied| (m.subscribe_events(), applied));
        let all = |from| EventPlace {
            from,
            next: 0,
            ring: ring.clone(),
            other_log: false,
        };
        if from <= applied + 1 {
            return Ok(all(from));
        }
        let end = *ring.borrow();
        let newest = (self.newest_entry(g, app_id).await)
            .ok_or_else(|| ApiError::unavailable("the app's leader did not answer"))?;
        if from <= newest + 1 {
            return Ok(all(from));
        }
        Ok(EventPlace {
            from: newest + 1,
            next: end,
            ring,
            other_log: from < LIVE_EVENTS,
        })
    }

    /// What `key` of `caller` was spent on, read at the app's read index; none when this node
    /// cannot tell, which the app's leader then judges.
    pub(crate) async fn recorded_call(
        &self,
        app_id: &str,
        caller: &Caller,
        key: &str,
    ) -> Option<crate::component::Spent> {
        let g = self.hosted(app_id)?;
        let index = self.app_read_round(&g, app_id).await?;
        g.wait_applied(index, self.config.read_wait)
            .await
            .then_some(())?;
        g.read_local(|m, _| m.component_record(caller, key))
    }

    /// This node's applied index of `app_id`'s group, once it confirmed it
    /// leads it, and that group: what `internal/app/index` answers.
    pub async fn app_read_index_here(&self, app_id: &str) -> Result<(GroupId, u64), ApiError> {
        let app = self.app(app_id).await?;
        let g = self.replica_group(&app).ok_or_else(|| {
            ApiError::new(421, "NOT_LEADER", "this node holds no replica of the app")
        })?;
        // A replica that does not lead answers at once, before it joins the group's rounds:
        // its own views' round may be forwarding to the node asking here, which would wait
        // on this one in turn (each held up to the forward's timeout in a leadership change).
        if !g.status().is_leader {
            return Err(ApiError::new(
                421,
                "NOT_LEADER",
                "this node does not lead the app's group",
            ));
        }
        // Followers asking at the same moment share one confirmation.
        let shared = self
            .app_round(g.id())
            .round(
                Duration::ZERO,
                Box::pin(async { g.read_strong(|_, applied| applied).await.ok() }),
            )
            .await;
        if let Some(index) = shared {
            return Ok((g.id(), index));
        }
        g.read_strong(|_, applied| (g.id(), applied))
            .await
            .map_err(|e| match e {
                WriteError::NotLeader { .. } => {
                    ApiError::new(421, "NOT_LEADER", "this node does not lead the app's group")
                }
                e => status_of(&e),
            })
    }

    async fn view_local(
        &self,
        g: &Group<AppMachine>,
        req: &ViewRequest,
    ) -> Result<ViewAnswer, ApiError> {
        if req.own_round && !self.caught_up_for(&req.app_id, None, None).await {
            return Err(not_caught_up());
        }
        if req.own_round && self.left_for(&req.app_id, g.id()) {
            return Err(ApiError::unavailable(ANOTHER_GROUP));
        }
        // An install may have begun while the view waited for its index.
        if g.installing() {
            return Err(ApiError::unavailable("this replica installs a snapshot"));
        }
        match g.read_local(|m, _| m.state.executor()) {
            Some(Kind::Component) => self.view_local_component(g, req).await,
            Some(Kind::Wasmer) => Err(ApiError::unsupported_engine()),
            None => Err(ApiError::unavailable(NOT_STARTED)),
        }
    }

    /// Run a read-only method. Its writes, if any, are discarded. A view that answers a stream
    /// is refused: only the routes that serve one ask for it (`Node::view_streamed`).
    pub async fn view(&self, req: &ViewRequest) -> Result<ViewAnswer, ApiError> {
        let answer = self.view_answering(req, false).await?;
        if answer.stream.is_empty() {
            return Ok(answer);
        }
        Err(ApiError::new(
            409,
            "STREAM_NOT_SERVED",
            "this view answers a stream, which only a direct view or method call receives",
        ))
    }

    /// [`Node::view`] that passes a stream answer on, for the routes that serve it.
    pub(crate) async fn view_streamed(&self, req: &ViewRequest) -> Result<ViewAnswer, ApiError> {
        self.view_answering(req, false).await
    }

    /// Runs a view here or on another replica. One a peer passed on (`passed_on`) goes no
    /// further from a node without a copy: the peer tries the next replica.
    pub(crate) async fn view_answering(
        &self,
        req: &ViewRequest,
        passed_on: bool,
    ) -> Result<ViewAnswer, ApiError> {
        // Every view (`/views`, `/intents` and `/methods` naming one, a forwarded
        // one, a synchronous xcall's) comes through here: refuse oversize
        // arguments before any lookup, forward or run.
        if component::args_len(&req.args) > MAX_ARGS_BYTES {
            return Err(component::args_too_large());
        }
        let app = self.app(&req.app_id).await?;
        self.refuse_while_restoring(&app).await?;
        if app.executor == Kind::Wasmer {
            return Err(ApiError::unsupported_engine());
        }
        if !matches!(
            req.method.as_str(),
            component::RUN_VIEW | component::JOB_RECEIPT_VIEW
        ) {
            crate::types::require_app_component(&app)?;
        }
        // Before the ABI check: a node without a copy may have to fetch and compile the app for it.
        if passed_on {
            self.refuse_without_copy(&app)?;
        }
        if !answered_by_node(req) {
            self.abi_gate_view(&app, req).await?;
        }
        // Like calls, ride out an election (e.g. right after the leader moved off).
        let until = tokio::time::Instant::now() + self.request_wait();
        let (mut last, mut tried) = (None, Vec::new());
        for _attempt in 0..30 {
            if tokio::time::Instant::now() >= until {
                break;
            }
            if passed_on {
                self.refuse_without_copy(&app)?;
            }
            match self.view_once(req, &mut tried).await {
                Err(e) if e.code == "UNAVAILABLE" => last = Some(e),
                other => return other,
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        Err(last.unwrap_or_else(|| ApiError::unavailable("the app has no leader")))
    }

    /// `503` while this node holds no copy of `app` that can answer.
    pub(crate) fn refuse_without_copy(&self, app: &AppRecord) -> Result<(), ApiError> {
        if self.replica_group(app).is_some() {
            return Ok(());
        }
        #[cfg(feature = "testing")]
        if crate::testing::empty_copies_answer_as_earlier(&self.config.data_dir) {
            return Err(ApiError::unsupported_engine());
        }
        Err(ApiError::unavailable("app not hosted here"))
    }

    async fn view_once(
        &self,
        req: &ViewRequest,
        tried: &mut Vec<NodeId>,
    ) -> Result<ViewAnswer, ApiError> {
        let app = self.app(&req.app_id).await?;
        if let Some(g) = self.replica_group(&app) {
            if req.strong {
                // Strong views arriving together share one read index (`Node::app_read_round`).
                let round = Box::pin(self.app_read_round(&g, &req.app_id)).await;
                if let Some(index) = round {
                    if g.wait_applied(index, self.config.read_wait).await {
                        if !g.status().is_leader {
                            let _prev = self
                                .replica_strong_views
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        return self.view_local(&g, req).await;
                    }
                }
                match g.read_strong(|_, applied| applied).await {
                    Ok(_) => return self.view_local(&g, req).await,
                    Err(WriteError::NotLeader {
                        leader: Some((id, addr)),
                    }) if id != self.config.node_id && !addr.is_empty() => {
                        // A read index: the leader confirms it leads and names
                        // its applied index, and this replica answers once it
                        // has applied that far, so the leader runs no WASM.
                        // Every write committed before the request is at or
                        // below that index (as for `Node::sys_fresh`). A
                        // leader on an earlier release (no route), or a
                        // replica that cannot catch up in `read_wait`, sends
                        // the view to the leader instead.
                        // A round that named an index this replica could not apply in
                        // `read_wait` is not asked again (it would wait as long once more):
                        // the view goes to the leader.
                        let again = match round {
                            Some(_) => None,
                            None => self.app_read_index(&addr, &req.app_id, g.id()).await,
                        };
                        if let Some(index) = again {
                            if g.wait_applied(index, self.config.read_wait).await {
                                let _prev = self
                                    .replica_strong_views
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                return self.view_local(&g, req).await;
                            }
                        }
                        return self.forward_view(&app, req, addr).await;
                    }
                    Err(e) => return Err(status_of(&e)),
                }
            }
            if req.min_index > 0 && !g.wait_applied(req.min_index, Duration::from_secs(2)).await {
                return Err(ApiError::new(
                    503,
                    NOT_CAUGHT_UP,
                    "this replica has not caught up to minIndex",
                ));
            }
            return self.view_local(&g, req).await;
        }
        let addr = self
            .next_replica(&app, tried)
            .ok_or_else(|| ApiError::unavailable("no replica known"))?;
        self.forward_view(&app, req, addr).await
    }

    /// Send `req` to the replica of `app` at `addr`, and, when that one could not catch up, to
    /// the others in turn. A view already forwarded here goes to one replica only, except an
    /// action's: it names no index, so a node that no longer has the app may try each once more.
    async fn forward_view(
        &self,
        app: &AppRecord,
        req: &ViewRequest,
        addr: String,
    ) -> Result<ViewAnswer, ApiError> {
        let body = self.view_to_forward(app, req);
        let send = |addr: String| {
            let body = &body;
            async move {
                let v = self
                    .peer_forward(&addr, "internal/view", body)
                    .await
                    .map_err(forwarded_view_error)?;
                serde_json::from_value(v).map_err(|e| ApiError::internal(&e.to_string()))
            }
        };
        let mut answer = send(addr.clone()).await;
        if req.sys_index.is_none() {
            for other in self.other_replicas(app).into_iter().filter(|a| *a != addr) {
                if !matches!(&answer, Err(e) if e.code == NOT_CAUGHT_UP) {
                    break;
                }
                answer = send(other).await;
            }
        }
        answer
    }

    /// `req` as another replica of `app` takes it: with how far this node, which admitted the
    /// caller, applied root and the app's organization, for that replica to be as far.
    fn view_to_forward(&self, app: &AppRecord, req: &ViewRequest) -> Value {
        let admitted = !req.own_round;
        let req = ViewRequest {
            sys_index: admitted.then(|| self.system.applied()),
            org_index: self.org_index(&app.org).filter(|_| admitted),
            ..req.clone()
        };
        serde_json::to_value(req).unwrap_or_default()
    }

    /// The app's group, if this node holds a copy of the app; `None` while it is still getting it
    /// or installs a newer one.
    #[must_use]
    pub fn hosted(&self, app_id: &str) -> Option<Arc<Group<AppMachine>>> {
        self.hosted_even_empty(app_id).filter(|g| has_copy(g))
    }

    /// The app's group on this node, though its copy may be empty or held by an install: only for
    /// what asks who the replicas or the leader are.
    #[must_use]
    pub fn hosted_even_empty(&self, app_id: &str) -> Option<Arc<Group<AppMachine>>> {
        let group = self.sys(|s| s.apps.records.get(app_id).map(|a| a.group))?;
        self.app_group(group)
    }

    #[must_use]
    /// Pick replicas for a new app among the nodes whose release is in
    /// `approved` (when the app's owner restricted releases) and not
    /// [retired](crate::system::SystemState::retired) at `now`, and whose
    /// runtime is not known to be older than `min_runtime` (its release's
    /// `minRuntimeVersion`, [`crate::runtime`]): spread over as many zones as
    /// those nodes are in, organization `org`'s tenant group voters first, then
    /// the least loaded ([`crate::placement::replicas`]), so the app adds no
    /// node to those that hold its organization (`Node::meant_to_hold`).
    pub async fn place(
        &self,
        org: &str,
        approved: Option<&std::collections::BTreeSet<String>>,
        now: u64,
        min_runtime: Option<&semver::Version>,
    ) -> Vec<NodeId> {
        // Past a release's deadline, a node on an older one keeps its apps
        // but takes no new one.
        let deadlines = self.sys(|s| s.any_deadline_passed(now));
        let mut allowed = Vec::new();
        for id in self.sys(|s| s.replica_nodes().map(|n| n.id).collect::<Vec<_>>()) {
            let ok = match (approved, deadlines) {
                (None, false) => true,
                (approved, _) => self.release_of_node(id).await.is_some_and(|r| {
                    approved.is_none_or(|set| set.contains(&r)) && !self.sys(|s| s.retired(&r, now))
                }),
            };
            if ok {
                allowed.push(id);
            }
        }
        allowed.retain(|id| self.placeable(*id));
        if let Some(min) = min_runtime {
            let runtimes = self.runtimes(&allowed).await;
            allowed.retain(|id| runtimes.get(id).is_none_or(|rt| !rt.short_of(min)));
        }
        // The voters root names for the organization's tenant group (`group_voters`, else the
        // voters it is being founded on): none for an organization without one yet.
        let voters = self.sys(|s| {
            s.tenant_groups
                .get(org)
                .and_then(|g| s.group_voters.get(g).or_else(|| s.founding.get(g)))
                .cloned()
                .unwrap_or_default()
        });
        self.sys(|s| crate::placement::replicas(s, &allowed, &voters, self.config.replicas))
    }

    /// Write encrypted snapshots of the app groups this node leads, and of
    /// the system group when it leads it (`Self::back_up`).
    /// Then copy the bytes of files the backups there wait for.
    pub async fn backup(&self) -> eyre::Result<crate::backup::BackupReport> {
        self.back_up_with_files(false).await
    }

    /// [`Self::backup`] of every group this node holds, leader or not: what a
    /// node of a cluster that lost a majority (no leader anywhere) still has,
    /// for founding the cluster again (`node::restore`).
    #[cfg(feature = "testing")]
    pub async fn backup_everything(&self) -> eyre::Result<crate::backup::BackupReport> {
        self.back_up_with_files(true).await
    }

    /// The states alone, for one who asks and waits (`everything`: of every group held, leader or
    /// not): the bytes of files they lack are noted, and the next [`Self::backup`] copies them.
    pub async fn backup_states(
        &self,
        everything: bool,
    ) -> eyre::Result<crate::backup::BackupReport> {
        let (report, failed) = self.back_up(everything).await?;
        self.answer_backup(report, failed)
    }

    async fn back_up_with_files(
        &self,
        everything: bool,
    ) -> eyre::Result<crate::backup::BackupReport> {
        let (report, mut failed) = self.back_up(everything).await?;
        for (app, e) in self.copy_backup_segments().await {
            if !failed.iter().any(|(subject, _)| *subject == app) {
                failed.push((app, e));
            }
        }
        self.answer_backup(report, failed)
    }

    fn answer_backup(
        &self,
        report: crate::backup::BackupReport,
        failed: Vec<(String, eyre::Report)>,
    ) -> eyre::Result<crate::backup::BackupReport> {
        if let Some((groups, good)) = self.backups_checked().map(|c| c.counts()) {
            if good < groups {
                warn!(groups, good, "not every group's newest backup is good");
            }
        }
        let mut failures = failed.into_iter();
        let Some((first, e)) = failures.next() else {
            return Ok(report);
        };
        let others: Vec<String> = failures.map(|(subject, _)| subject).collect();
        let also = if others.is_empty() {
            String::new()
        } else {
            format!(" (and {}: {})", others.len(), others.join(", "))
        };
        Err(e.wrap_err(format!(
            "backing up {first}{also}; {} other groups were backed up",
            report.backed_up.len()
        )))
    }

    /// What the last backup pass found in `--backup-dir` (`None`: none ended yet).
    pub(crate) fn backups_checked(&self) -> Option<Arc<crate::backup::Checked>> {
        self.backups_checked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn tell_checked(&self, checked: crate::backup::Checked) {
        *self
            .backups_checked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(checked));
    }

    /// Write backups into `--backup-dir`: a snapshot of each group this node
    /// leads (all of them with `everything`), each with its manifest
    /// ([`crate::backup`]), and beside them K_c wrapped under this node's K_r
    /// (once per release, `backup::keep_cluster_key`) and, with the system
    /// group's, the code its state names (`backup::keep_code`). Answers what
    /// it did with each group ([`crate::backup::BackupReport`]).
    ///
    /// It lists the groups first, then backs each up in turn, last the apps whose replica installs
    /// a snapshot, each once that ended ([`Self::copy_to_back_up`]). A group the node
    /// stopped holding meanwhile (an organization's tenant group it is no longer
    /// meant to hold, an app deleted or moved off) fails its snapshot with the
    /// group stopped: that group is skipped and named, as is one another node leads
    /// by then ([`Self::still_ours`]) or whose leader answered while this node's copy was
    /// behind, and the rest are backed up. Any other group's
    /// failure (a full disk) fails the backup, once the rest have been tried. A group whose
    /// Raft core stopped is backed up as far as it has applied
    /// ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).
    /// So does a copy of K_c that does not open. Whatever failed, the pass ends by checking each
    /// group's newest backup in the directory ([`crate::backup::check_newest`]) for
    /// [`Self::backups_checked`].
    ///
    /// A backup is the group's snapshot file as the log wrote it: streamed
    /// from disk, sealed frame by frame, never the whole state in memory.
    /// Its file work (the copy, the kept code and cluster key, each synced)
    /// runs off the async workers ([`off_workers`]).
    async fn back_up(
        &self,
        everything: bool,
    ) -> eyre::Result<(crate::backup::BackupReport, Vec<(String, eyre::Report)>)> {
        let mut report = crate::backup::BackupReport::default();
        let Some(dir) = self.config.backup_dir.clone() else {
            return Ok((report, Vec::new()));
        };
        // Its empty state, written last at a low index, would leave unclear which backup is the
        // newest.
        if self.sys(is_being_founded) {
            eyre::bail!("this node holds no cluster yet: it has nothing to back up");
        }
        // One backup at a time on this node: two of one snapshot share its temporary file.
        let _one = self.backing_up.lock().await;
        let release = self.own_release();
        self.check_backup_dir(&dir, &release).await?;
        let (kept, written_at) = off_workers(|| {
            let kept = crate::backup::keep_cluster_key(
                &dir,
                &release,
                &self.config.storage_key,
                &self.cluster_key,
            );
            (kept, crate::backup::key_copy_written_at(&dir, &release))
        });
        let last = self.backups_checked();
        let mut checked = crate::backup::Checked {
            at: 0,
            key_copy: crate::backup::KeyCopy {
                release,
                written_at,
                good: kept.is_ok(),
            },
            groups: BTreeMap::new(),
        };
        let listed = self.backup_groups(everything);
        let ours: Vec<_> = (listed.iter().map(|i| self.still_ours(i, everything))).collect();
        #[cfg(feature = "testing")]
        crate::testing::backup_listed(&dir).await;
        let mut failed: Vec<(String, eyre::Report)> = Vec::new();
        if let Err(e) = kept {
            warn!("the cluster key's copy in the backup directory is not good; the backup goes on");
            failed.push((crate::backup::KEYS.to_owned(), e));
        }
        // Asked together: a pass on a node cut off from every leader waits once, not once each.
        let fresh = futures_util::future::join_all(listed.iter().map(|item| async move {
            match item {
                Listed::Root => Some(self.sys_fresh().await),
                Listed::Session(k, _) => Some(self.session_group_fresh(*k).await),
                Listed::Tenant(org, _) => self.tenant_fresh_with(org, Duration::ZERO).await,
                Listed::App(..) => Some(true),
            }
        }))
        .await;
        if !everything {
            failed.extend(self.write_pieces(&dir, &listed).await);
        }
        let in_pieces = self.backs_apps_up_in_pieces();
        let mut covered: Vec<Covered> = Vec::new();
        let mut beside: BTreeMap<String, crate::backup::GroupBackup> = BTreeMap::new();
        let mut until = None;
        for ((item, ours), fresh) in listed.iter().zip(ours).zip(fresh) {
            let caught_up = fresh == Some(true);
            let subject = item.subject();
            // Its leader answered, and is another node: that one backs it up.
            if fresh.is_some() && !everything && self.led_elsewhere(item) {
                if !caught_up {
                    info!(
                        group = item.group(),
                        "skipped backing up a group left to its leader, which this node is behind"
                    );
                    report.skipped.push(subject);
                }
                continue;
            }
            // Asked after the catch-up above, which may have brought the first of it.
            if self.holds_nothing_of(item) {
                info!(
                    group = item.group(),
                    "skipped backing up a group this node holds nothing of yet"
                );
                report.skipped.push(subject);
                continue;
            }
            if let (Listed::App(app, g), false, true) = (item, everything, in_pieces) {
                if !ours() {
                    report.skipped.push(subject);
                    continue;
                }
                let before = last.as_ref().and_then(|l| l.groups.get(app));
                let found = off_workers(|| self.checked_pieces(app, g, before));
                // Its whole states go on until there is a full copy: until then they are all there is.
                if !before.is_some_and(CheckedGroup::is_of_states)
                    || !self.awaits_first_copy(app, g)
                {
                    let _none = checked.groups.insert(subject.clone(), found);
                    report.backed_up.push(subject);
                    continue;
                }
                let _none = beside.insert(subject.clone(), found.found);
            }
            let mut fault = (!caught_up).then_some(reason::BEHIND);
            if !caught_up {
                warn!(
                    group = item.group(),
                    "backing up a group this node could not bring up to its leader"
                );
            }
            let done = match item {
                Listed::Root => {
                    let done =
                        (self.back_up_group(&dir, &subject, &self.system, ours, || Ok(()))).await;
                    if matches!(done, Ok(Some(_))) {
                        if let Err(e) = off_workers(|| self.keep_code(&dir)) {
                            failed.push(("code".to_owned(), e));
                            fault = Some(reason::FAILED);
                        }
                    }
                    done
                }
                // Each session group from this node's replica brought up to its
                // group's leader (whoever leads it: the session groups' leadership
                // moves as it spreads over the voters, and a group backed up only by
                // its leader could be backed up by no one). A cluster founded again
                // folds their sessions into root's state (`Node::refound`).
                Listed::Session(_, g) | Listed::Tenant(_, g) => {
                    self.back_up_group(&dir, &subject, g, ours, || Ok(())).await
                }
                Listed::App(_, g) => {
                    let before = last.as_ref().and_then(|l| l.groups.get(&subject));
                    let waited = self.waits_of(&subject);
                    let hold = || {
                        let segments = g.read_local(|m, _| {
                            let hashes = m.listed_segments().cloned();
                            hashes
                                .map(SegmentHash::try_from)
                                .collect::<eyre::Result<_>>()
                        })?;
                        off_workers(|| self.hold_for_backup(&dir, &subject, segments, before))
                    };
                    // Checked again here: a restore or an undo may have moved the app to a new
                    // group since the list was taken, and this group's snapshot is not the app's.
                    let done = if ours() {
                        match self.copy_to_back_up(item, g, &mut until).await {
                            Ok(true) => self.back_up_group(&dir, &subject, g, ours, hold).await,
                            // No backup to name yet.
                            Ok(false) => {
                                let (applied, stopped) = (applied_here(g), self.is_stopped(item));
                                warn!(
                                    group = item.group(),
                                    applied,
                                    stopped,
                                    "nothing to back up of an app this node has no copy of yet"
                                );
                                report.behind.push(crate::backup::BehindGroup {
                                    subject: subject.clone(),
                                    index: None,
                                    applied,
                                });
                                covered.push(Covered {
                                    subject,
                                    group: g.id(),
                                    app: true,
                                    index: None,
                                    fault: Some(if stopped {
                                        reason::STOPPED
                                    } else {
                                        reason::BEHIND
                                    }),
                                });
                                continue;
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        Ok(None)
                    };
                    // Not written, and no later pass will. An error may come after it was.
                    let gone = || {
                        let there = || CheckedGroup::is_followed(before, &dir, &subject, g.id());
                        done.is_err() && !self.still_holds(item) && !off_workers(there)
                    };
                    if matches!(done, Ok(None)) || gone() {
                        if let Ok(waited) = waited {
                            off_workers(|| self.release_hold(&dir, &subject, waited));
                        }
                    }
                    done
                }
            };
            if self.is_stopped(item) {
                fault = Some(reason::STOPPED);
            } else if item.group().is_some_and(|g| self.differs(g)) {
                fault = Some(reason::DIFFERS);
            }
            let index = match done {
                Ok(None) => {
                    info!(
                        group = item.group(),
                        "skipped backing up a group that is not this node's to back up now"
                    );
                    report.skipped.push(subject);
                    continue;
                }
                Ok(Some((index, written))) => {
                    report.written += usize::from(written);
                    if !caught_up {
                        report.behind.push(crate::backup::BehindGroup {
                            subject: subject.clone(),
                            index: Some(index),
                            applied: index,
                        });
                    }
                    report.backed_up.push(subject.clone());
                    Some(index)
                }
                Err(e) if !self.still_holds(item) => {
                    let error_kind = crate::log_safe::kind(e.as_ref());
                    info!(
                        group = item.group(),
                        error_kind = %error_kind,
                        "skipped backing up a group this node stopped holding"
                    );
                    report.skipped.push(subject);
                    continue;
                }
                Err(e) => {
                    let error_kind = crate::log_safe::kind(e.as_ref());
                    warn!(group = item.group(), error_kind = %error_kind, "a group was not backed up; the backup goes on");
                    let why = if e.is::<backup_files::NoRoom>() {
                        reason::LOW_DISK
                    } else {
                        reason::FAILED
                    };
                    failed.push((subject.clone(), e));
                    fault = fault.filter(|f| *f == reason::STOPPED).or(Some(why));
                    None
                }
            };
            covered.push(Covered {
                subject,
                group: item.group().unwrap_or(self.system.id()),
                app: matches!(item, Listed::App(..)),
                index,
                fault,
            });
        }
        for c in covered {
            let newest = off_workers(|| {
                let last = last.as_ref().and_then(|l| l.groups.get(&c.subject));
                crate::backup::check_newest(&dir, &self.cluster_key, &c, last)
            });
            let mut unreadable = newest.damaged.is_some() && newest.found.index == c.index;
            if !newest.newest_opens() {
                let at = dir.join(&c.subject);
                let opens = |name: &str| {
                    let whole =
                        crate::backup::opens_whole(&at, &self.cluster_key, &c.subject, name, false);
                    matches!(whole, Ok(Some(_)))
                };
                let damaged = newest.damaged.as_deref();
                unreadable |= off_workers(|| self.backups_written.recheck(&at, damaged, opens));
            }
            if unreadable {
                report.unreadable.push(c.subject.clone());
            }
            let mut newest = newest;
            if c.app && in_pieces {
                newest.keep_segments();
            }
            if let Some(found) = beside.remove(&c.subject) {
                newest.found = found;
            }
            let _none = checked.groups.insert(c.subject, newest);
        }
        failed.extend(off_workers(|| self.note_backup_segments(&dir, checked)));
        Ok((report, failed))
    }

    /// Refuses `dir` as it is while it holds another cluster's backups, or a newer system backup
    /// than this node can write. A node that lags catches up first.
    async fn check_backup_dir(&self, dir: &std::path::Path, release: &str) -> eyre::Result<()> {
        use crate::backup::{check_none_newer, check_ours, SYSTEM};
        let (storage_key, cluster_key) = (&self.config.storage_key, &self.cluster_key);
        for subject in off_workers(|| check_ours(dir, release, storage_key, cluster_key))? {
            warn!(
                subject,
                "no backup of a group in the backup directory opens with this cluster's key: \
                 they are damaged, or another cluster's"
            );
        }
        let none_newer = || {
            off_workers(|| check_none_newer(dir, SYSTEM, self.system.id(), self.system.applied()))
        };
        if none_newer().is_err() {
            let _caught_up = self.sys_fresh().await;
        }
        none_newer()
    }

    /// Whether the Raft core of a group a backup listed is stopped here, so its snapshot stays
    /// where it stopped.
    fn is_stopped(&self, item: &Listed) -> bool {
        match item {
            Listed::Root => self.system.stopped(),
            Listed::Session(_, g) | Listed::Tenant(_, g) => g.stopped(),
            Listed::App(_, g) => g.stopped(),
        }
        .is_some()
    }

    /// The groups a backup takes, in the order it takes them: with `everything`
    /// every one, else those [`Self::backs_up`] says: the system group, each session group, each
    /// tenant group (its pending invites and used proofs are in no other backup: root mirrors
    /// its records, not those), then the app groups, each only while it is the group its
    /// app is in here ([`Self::serves_app`]). A group a restore or an undo moved its
    /// app out of is held until the next reconcile drops it, beside the app's new
    /// group: its snapshot is not the app's state, and is not backed up under the app.
    fn backup_groups(&self, everything: bool) -> Vec<Listed> {
        let mut listed = vec![Listed::Root];
        listed.extend(
            self.hosted_sessions_by_shard()
                .into_iter()
                .map(|(k, g)| Listed::Session(k, g)),
        );
        // Judged below with the lock released: `backs_up` takes it again.
        let tenants = self
            .tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        listed.extend(tenants.into_iter().map(|(o, g)| Listed::Tenant(o, g)));
        let mut groups: Vec<Arc<Group<AppMachine>>> = self
            .apps
            .read()
            .map(|a| a.values().cloned().collect())
            .unwrap_or_default();
        listed.retain(|item| everything || self.backs_up(item));
        groups.sort_by_key(|g| g.installing());
        for g in groups {
            let Some(app_id) = self.served_app(&g) else {
                continue;
            };
            let item = Listed::App(app_id, g);
            if everything || self.backs_up(&item) {
                listed.push(item);
            }
        }
        listed
    }

    /// Whether this node backs `item` up while its cluster has its leaders: an app group's and a
    /// tenant group's own leader, the system group's for that group and the session groups. The
    /// system group's leader also stands in for a tenant group it is meant to hold, unless
    /// another leader answers ([`Self::led_elsewhere`]); below
    /// [`Self::tenant_leaders_back_up`] it alone backs up tenant groups, every one it holds. A node
    /// that was told it is removed backs up none.
    fn backs_up(&self, item: &Listed) -> bool {
        if self.was_told_removed() {
            return false;
        }
        let leads_system = self.system_status().is_leader;
        match item {
            Listed::Root | Listed::Session(..) => leads_system,
            Listed::Tenant(..) if !self.tenant_leaders_back_up() => leads_system,
            Listed::Tenant(org, g) => {
                g.status().is_leader || (leads_system && self.meant_to_hold(org))
            }
            Listed::App(_, g) => g.status().is_leader,
        }
    }

    /// Whether every node runs a release whose tenant leaders back their groups up.
    fn tenant_leaders_back_up(&self) -> bool {
        self.feature_logged(crate::system::cluster_version::Feature::TenantLeaderBackups)
    }

    /// Whether `item` is a tenant group its own leader backs up, another node: judged once that
    /// leader answered, as the one a replica names may be long gone.
    fn led_elsewhere(&self, item: &Listed) -> bool {
        matches!(item, Listed::Tenant(_, g) if !g.status().is_leader)
            && self.tenant_leaders_back_up()
    }

    /// Whether `item` is a tenant or session group this node has applied nothing of and does not
    /// lead: its empty state, written last, would leave unclear which backup is the newest.
    fn holds_nothing_of(&self, item: &Listed) -> bool {
        match item {
            Listed::Session(_, g) | Listed::Tenant(_, g) => {
                g.applied() == 0 && !g.status().is_leader
            }
            Listed::Root | Listed::App(..) => false,
        }
    }

    /// Whether `item` is an app whose restore is not done: its group may hold a part of the backup.
    fn is_being_filled(&self, item: &Listed) -> bool {
        matches!(item, Listed::App(_, g) if self.sys_machine(|m| {
            m.app_of_group(g.id()).is_some_and(|a| a.restore.is_some())
        }))
    }

    /// Asked again just before `item`, just listed, is written: whether it is still this node's to
    /// back up, and no other leader was elected since. A node that lost the group would write an
    /// older state later than its new leader.
    fn still_ours<'a>(
        &'a self,
        item: &'a Listed,
        everything: bool,
    ) -> impl Fn() -> bool + Send + 'a {
        let leader = |item: &Listed| match item {
            Listed::Tenant(_, g) => {
                let s = g.status();
                (!s.is_leader).then_some((s.leader?, s.term))
            }
            _ => None,
        };
        let before = leader(item);
        move || {
            let served = !matches!(item, Listed::App(_, g) if !self.serves_app(g));
            let elected = || leader(item).filter(|l| Some(*l) != before).is_some();
            let ours = || self.backs_up(item) && !(self.tenant_leaders_back_up() && elected());
            served && !self.is_being_filled(item) && (everything || ours())
        }
    }

    /// Whether `g`, the group of `item`, has something of its app to back up, which a replica
    /// still getting its first copy has not. Waits until no install holds its state, so the
    /// backup is of the newer copy: all the waits of one backup end at `until`, set by the
    /// first, within a client's own timeout.
    async fn copy_to_back_up(
        &self,
        item: &Listed,
        g: &Group<AppMachine>,
        until: &mut Option<tokio::time::Instant>,
    ) -> eyre::Result<bool> {
        while g.installing() && self.still_holds(item) {
            let now = tokio::time::Instant::now();
            let until = *until.get_or_insert(now + self.request_wait() * 2);
            eyre::ensure!(now < until, "its replica still installs a snapshot");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        eyre::ensure!(
            self.still_holds(item),
            "this node stopped holding the group"
        );
        Ok(g.status().is_leader || g.read_local(|m, _| m.component_bundle().is_some()))
    }

    /// Whether app group `g` is the group its app is in, with this node one of its
    /// replicas: what keeps it held here (`Node::reconcile`).
    fn serves_app(&self, g: &Group<AppMachine>) -> bool {
        self.served_app(g).is_some()
    }

    /// The app [`Self::serves_app`] says `g` is the group of.
    fn served_app(&self, g: &Group<AppMachine>) -> Option<String> {
        self.sys_machine(|m| {
            let app = m.app_of_group(g.id())?;
            (app.replicas.contains(&self.config.node_id)).then(|| app.app_id.clone())
        })
    }

    /// Whether this node still holds the group a backup listed, as that same
    /// replica: one dropped (and maybe hosted again since) is not, nor an app
    /// group its app moved out of ([`Self::serves_app`]).
    fn still_holds(&self, item: &Listed) -> bool {
        match item {
            Listed::Root => true,
            Listed::Session(k, g) => self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(k)
                .is_some_and(|h| Arc::ptr_eq(h, g)),
            Listed::Tenant(org, g) => self
                .tenants
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(org)
                .is_some_and(|h| Arc::ptr_eq(h, g)),
            Listed::App(_, g) => {
                self.apps
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&g.id())
                    .is_some_and(|h| Arc::ptr_eq(h, g))
                    && self.serves_app(g)
            }
        }
    }

    /// A sealed file of what this node has applied of group `g`: its index, snapshot id and the
    /// lease that keeps it. Never an older one: a seal that fails or takes too long is an error.
    pub(crate) async fn fresh_snapshot<M: calimero_log::Machine>(
        &self,
        g: &Group<M>,
    ) -> eyre::Result<(u64, String, SnapshotLease)> {
        let bytes = self.engine.state_bytes(g.id())?;
        g.sealed_snapshot(seal_wait(bytes)).await
    }

    /// [`Self::fresh_snapshot`] of an app's group; `None` while it holds no app's state, as
    /// that of a replica still getting its copy.
    pub(crate) async fn app_snapshot(
        &self,
        g: &Group<AppMachine>,
    ) -> eyre::Result<Option<(u64, String, SnapshotLease)>> {
        let snap = self.fresh_snapshot(g).await?;
        let holds =
            off_workers(|| restore::holds_app(&self.cluster_key, g.id(), &snap.1, &snap.2))?;
        Ok(holds.then_some(snap))
    }

    /// Back up group `g` of `subject` (an app id, or `backup::SYSTEM`) into `dir`, as this node
    /// has applied it: the index of the backup there now, and whether it wrote one (`false`: one
    /// of that state is there already, and good). `None`, with nothing written, when the group is
    /// not `ours` once the snapshot is there. `hold` is called before a snapshot is taken, and
    /// again after it if more was applied meanwhile.
    async fn back_up_group<M: calimero_log::Machine>(
        &self,
        dir: &std::path::Path,
        subject: &str,
        g: &Group<M>,
        ours: impl Fn() -> bool,
        hold: impl Fn() -> eyre::Result<()>,
    ) -> eyre::Result<Option<(u64, bool)>> {
        if !ours() {
            return Ok(None);
        }
        let (at, applied) = (dir.join(subject), applied_here(g));
        if off_workers(|| self.backups_written.holds(&at, g.id(), applied)) {
            return Ok(Some((applied, false)));
        }
        off_workers(|| self.room_for_copy(dir, g.id()))?;
        hold()?;
        #[cfg(feature = "testing")]
        crate::testing::backup_listed(&at).await;
        let (index, snapshot_id, file) = self.fresh_snapshot(g).await?;
        if index > applied {
            hold()?;
        }
        if !ours() {
            return Ok(None);
        }
        let manifest = crate::backup::Manifest {
            format: crate::backup::FORMAT,
            merod: crate::RELEASE_VERSION.to_owned(),
            release: self.own_release(),
            app: subject.to_owned(),
            group: g.id(),
            index,
            snapshot_id,
            sha256: String::new(),
            written_at: crate::types::now_secs(),
            node: self.config.node_id,
        };
        off_workers(|| {
            let wrote = crate::backup::write(dir, &self.cluster_key, &file, &manifest)?;
            let id = crate::backup::stored_id(subject, &manifest.snapshot_id);
            let name = crate::backup::file_name(index, g.id(), &id);
            let sealed = at.join(format!("{name}{}", crate::backup::MANIFEST_SUFFIX));
            let files = vec![at.join(name), sealed];
            self.backups_written.note(at, g.id(), index, files);
            Ok(Some((index, wrote)))
        })
    }

    /// Keep in `dir` the code the system state names that this node holds:
    /// every bundle and package, by hash ([`crate::backup::keep_code`]).
    fn keep_code(&self, dir: &std::path::Path) -> eyre::Result<()> {
        let hashes: BTreeSet<String> = self.sys(|s| {
            s.packages
                .bundles
                .keys()
                .cloned()
                .chain(
                    s.packages
                        .records
                        .values()
                        .flat_map(|p| p.versions.values().map(|v| v.mpk.clone())),
                )
                .collect()
        });
        let code = dir.join(crate::backup::CODE);
        for hash in hashes {
            if code.join(&hash).exists() {
                continue;
            }
            if let Some(bytes) = self.engine.get_blob(&hash)? {
                let _kept = crate::backup::keep_code(dir, &self.cluster_key, &hash, &bytes)?;
            }
        }
        Ok(())
    }
}

/// A group [`Node::back_up`] listed, and what tells whether the node still holds it.
enum Listed {
    /// The system group (root), which a node never stops holding.
    Root,
    /// The session group of shard `k`.
    Session(u32, Arc<Group<SystemMachine>>),
    /// An organization's tenant group.
    Tenant(crate::types::OrgId, Arc<Group<SystemMachine>>),
    /// An app's group, under the app's id.
    App(String, Arc<Group<AppMachine>>),
}

impl Listed {
    /// The subject its backup is written under in `--backup-dir`.
    fn subject(&self) -> String {
        match self {
            Self::Root => crate::backup::SYSTEM.to_owned(),
            Self::Session(k, _) => crate::backup::session_subject(*k),
            Self::Tenant(org, _) => crate::backup::tenant_subject(org),
            Self::App(app, _) => app.clone(),
        }
    }

    /// The group's id, for the operator's log (`None`: the system group).
    fn group(&self) -> Option<GroupId> {
        match self {
            Self::Root => None,
            Self::Session(_, g) | Self::Tenant(_, g) => Some(g.id()),
            Self::App(_, g) => Some(g.id()),
        }
    }
}

/// The key this cluster's nodes prove an identified sealed handshake a peer's
/// with (`calimero_sealed::PEER_PROOF_HEADER`), so a stranger cannot spend the
/// peers' handshake budget: a MAC of the cluster name under K_c, apart from
/// [`cluster_secret`]'s.
/// Spec: <https://calimero-network.github.io/core/protocol/networking/#between-nodes>
pub(crate) fn sealed_peer_proof(
    cluster_key: &[u8; 32],
    cluster: &str,
) -> calimero_sealed::PeerProofKey {
    calimero_sealed::PeerProofKey::new(crate::backup::tag(
        cluster_key,
        format!("calimero.sealed.peer-proof.v1|{cluster}"),
    ))
}

/// What peers present as `x-cluster-auth`: a MAC of the cluster name under K_c.
fn cluster_secret(cluster_key: &[u8; 32], cluster: &str) -> String {
    calimero_identity::b64url(&crate::backup::tag(
        cluster_key,
        format!("calimero.cluster.v1|{cluster}"),
    ))
}

/// Runs `f`, a WASM run that may take up to its budget, without holding an
/// async worker: on the multi-threaded runtime, `block_in_place` hands this
/// worker's queued tasks to another worker for the run, so Raft heartbeats,
/// the system group and HTTP keep going beside it. The run cannot move to
/// `spawn_blocking` itself: it builds its proposal on the machine's read lock,
/// under the group's proposal lock, from borrowed state. Elsewhere (a
/// current-thread runtime, which `block_in_place` refuses) `f` runs in place.
pub(crate) fn off_workers<R>(f: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// Runs `attempt` until it succeeds or `within` has passed, `pause` apart; the last error otherwise.
pub(crate) async fn retry_within<T, E, F, Fut>(
    within: Duration,
    pause: Duration,
    mut attempt: F,
) -> Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let deadline = tokio::time::Instant::now() + within;
    loop {
        match attempt().await {
            Err(_) if tokio::time::Instant::now() + pause < deadline => {
                tokio::time::sleep(pause).await;
            }
            done => return done,
        }
    }
}

/// Whether a peer's answer `e` is a refusal it would repeat: a 4xx, but one that does not lead
/// now (`421`) or is busy (`429`).
fn refused_for_good(e: &eyre::Report) -> bool {
    e.downcast_ref::<ApiError>()
        .is_some_and(|api| (400..500).contains(&api.status) && !matches!(api.status, 421 | 429))
}

/// Runs `put`, which sends node `id` some of an app's bytes, until the node takes them or
/// `within` has passed; a refusal that would only repeat (a 4xx) ends it at once.
async fn put_until_taken<F, Fut>(id: NodeId, within: Duration, mut put: F) -> Result<(), ApiError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = eyre::Result<()>>,
{
    retry_within(within, HAND_OVER_AGAIN_PAUSE, || {
        let sent = put();
        async move {
            match sent.await {
                Err(e) if refused_for_good(&e) => Ok(Err(e)),
                taken => taken.map(Ok),
            }
        }
    })
    .await
    .and_then(|taken| taken)
    .map_err(|e| ApiError::unavailable(&format!("node {id} could not take the app's bytes: {e}")))
}

/// The furthest of `answers`, the replicas of a group of `replicas` that answered: the
/// highest applied index (`None` when an answer has none, from a release before, as it may
/// be the furthest) and the latest write. `None` below a majority of `replicas`.
pub(crate) fn furthest_progress(
    answers: &[ReplicaProgress],
    replicas: usize,
) -> Option<ReplicaProgress> {
    if answers.is_empty() || answers.len() < replicas / 2 + 1 {
        return None;
    }
    let applied = answers
        .iter()
        .map(|a| a.applied)
        .collect::<Option<Vec<u64>>>()
        .and_then(|i| i.into_iter().max());
    Some(ReplicaProgress {
        applied,
        last_write_ms: answers.iter().filter_map(|a| a.last_write_ms).max(),
    })
}

/// How far a replica of an app got (`Node::replica_progress`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplicaProgress {
    /// The index of the app's last entry it applied (`AppState::last_index`); `None` from
    /// a replica on a release before that answers without it.
    pub applied: Option<u64>,
    /// Its last write, Unix milliseconds; `None` before the app's first write.
    pub last_write_ms: Option<u64>,
}

#[cfg(test)]
mod retry_within_tests {
    use super::retry_within;
    use std::time::Duration;

    #[tokio::test]
    async fn it_retries_until_success_and_gives_up_with_the_last_error() {
        let mut calls = 0;
        let ok = retry_within(Duration::from_secs(5), Duration::from_millis(1), || {
            calls += 1;
            let n = calls;
            async move {
                if n < 3 {
                    Err(n)
                } else {
                    Ok(n)
                }
            }
        })
        .await;
        assert_eq!(ok, Ok(3));
        let mut calls = 0;
        let failed: Result<(), u32> =
            retry_within(Duration::from_millis(30), Duration::from_millis(10), || {
                calls += 1;
                let n = calls;
                async move { Err(n) }
            })
            .await;
        assert!(failed.is_err() && (2..=4).contains(&calls), "{calls} calls");
    }
}

#[cfg(test)]
mod removal_passes_tests {
    use super::{RemovalPasses, REMOVAL_WARN_EVERY};

    /// What waits is logged at first and then once in each [`REMOVAL_WARN_EVERY`], each apart.
    #[test]
    fn a_wait_is_logged_again_only_after_a_while() {
        let mut passes = RemovalPasses::default();
        assert!(passes.warns(None));
        assert!(!passes.warns(None));
        assert!(passes.warns(Some(3)), "a node's removal is another matter");
        let long_ago = tokio::time::Instant::now() - REMOVAL_WARN_EVERY;
        let _was = passes.warned.insert(None, long_ago);
        assert!(passes.warns(None));
        assert!(!passes.warns(None) && !passes.warns(Some(3)));
    }
}

#[cfg(test)]
mod says_out_tests {
    use std::collections::BTreeSet;

    use super::{says_out, Members};

    #[test]
    fn a_node_is_out_only_where_every_answer_names_the_same_others() {
        let of = |ids: &[u64]| ids.iter().map(|id| (*id, true)).collect::<Members>();
        let (others, with_me, unknown) = (of(&[2, 3]), of(&[1, 2]), of(&[4]));
        let out = |said: &[&Members]| says_out(1, Some(&[1, 2].into()), said.iter().copied());
        assert!(out(&[&others, &others]));
        assert!(!out(&[]));
        assert!(!out(&[&others, &with_me]));
        assert!(!out(&[&others, &unknown]));
        assert!(!out(&[&unknown]), "another group of the id");
        assert!(says_out(1, None, [&unknown].into_iter()), "no log");
        let nobody = says_out(1, Some(&BTreeSet::new()), [&unknown].into_iter());
        assert!(!nobody, "a log that names no member");
    }
}

#[cfg(test)]
mod put_until_taken_tests {
    use super::{put_until_taken, HAND_OVER_AGAIN_PAUSE};
    use crate::error::ApiError;

    /// How often a put to node 4 is made when the first is refused with `refusal`, and the result.
    async fn puts_after(refusal: ApiError) -> (u32, Result<(), ApiError>) {
        let mut puts = 0;
        let taken = put_until_taken(4, HAND_OVER_AGAIN_PAUSE * 4, || {
            puts += 1;
            let answer = if puts == 1 {
                Err(refusal.clone().into())
            } else {
                Ok(())
            };
            async move { answer }
        })
        .await;
        (puts, taken)
    }

    #[tokio::test]
    async fn a_busy_node_is_asked_again_and_a_lasting_refusal_is_not_repeated() {
        for busy in [
            ApiError::busy("busy"),
            ApiError::at_cap("BUSY", "busy"),
            ApiError::new(421, "NOT_LEADER", "elsewhere"),
        ] {
            let status = busy.status;
            let (puts, taken) = puts_after(busy).await;
            assert!(puts == 2 && taken.is_ok(), "{status}: {puts} puts");
        }
        let (puts, taken) = puts_after(ApiError::forbidden("not approved")).await;
        assert_eq!(puts, 1);
        let e = taken.unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (503, "UNAVAILABLE"));
        assert_eq!(
            e.message,
            "node 4 could not take the app's bytes: FORBIDDEN: not approved"
        );
    }
}

#[cfg(test)]
mod old_search_indexes_tests {
    use super::{remove_old_search_indexes, OLD_SEARCH_DIR};

    #[test]
    fn the_old_search_directory_is_deleted_and_the_rest_of_the_data_dir_kept() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join(OLD_SEARCH_DIR);
        std::fs::create_dir_all(old.join("app")).unwrap();
        std::fs::write(old.join("app/meta.json"), b"{}").unwrap();
        std::fs::write(dir.path().join("kept"), b"").unwrap();
        remove_old_search_indexes(dir.path());
        assert!(!old.exists());
        assert!(dir.path().join("kept").exists());
        remove_old_search_indexes(dir.path());
    }
}

#[cfg(test)]
mod pass_on_order_tests {
    use super::pass_on_order;

    #[test]
    fn the_leader_comes_first_then_the_voters_then_the_rest() {
        assert_eq!(
            pass_on_order(&[1, 2, 3, 4, 5], 4, Some(3), &[2, 3, 5]),
            [3, 2, 5, 1]
        );
        assert_eq!(pass_on_order(&[1, 2, 3], 1, None, &[]), [2, 3]);
    }
}

#[cfg(test)]
mod cluster_secret_tests {
    use super::cluster_secret;

    #[test]
    fn the_cluster_secret_matches_its_known_answer() {
        assert_eq!(
            cluster_secret(&[7; 32], "test"),
            "DMlHI6sAvDPbCJbzsN0QduVwNi6MriMe5KHoRHrNkB4"
        );
    }
}

#[cfg(test)]
mod repeated_tests {
    use super::*;

    /// Due once its wait has passed, then at intervals that double to an hour.
    #[test]
    fn a_repeated_warning_is_due_less_and_less_often() {
        for wait in [Duration::ZERO, UNFOUNDED_WAIT] {
            let started = tokio::time::Instant::now();
            let (mut warning, mut at) = (Repeated::default(), Vec::new());
            // Passes each 500 ms for four hours.
            for pass in 0..4 * 7200 {
                let now = started + Duration::from_millis(500) * pass;
                if warning.due(now, wait) {
                    at.push((now - started - wait).as_secs());
                }
            }
            assert_eq!(at, [0, 30, 90, 210, 450, 930, 1890, 3810, 7410, 11010]);
        }
    }
}

#[cfg(test)]
mod off_workers_tests {
    use std::time::{Duration, Instant};

    use super::off_workers;

    /// A run that holds its thread for 300 ms leaves the one async worker
    /// free: a task ticking every 10 ms never waits much longer than that.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_long_run_does_not_hold_an_async_worker() {
        let ticker = tokio::spawn(async {
            let mut worst = Duration::ZERO;
            let mut last = Instant::now();
            for _ in 0..40 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                worst = worst.max(last.elapsed());
                last = Instant::now();
            }
            worst
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        // On the worker, as a request handler's run is (the test's own body
        // runs on the thread that blocks on it, not on a worker).
        tokio::spawn(async { off_workers(|| std::thread::sleep(Duration::from_millis(300))) })
            .await
            .unwrap();
        let worst = ticker.await.unwrap();
        assert!(
            worst < Duration::from_millis(150),
            "a task waited {worst:?}"
        );
    }

    #[test]
    fn outside_a_runtime_it_runs_in_place() {
        assert_eq!(off_workers(|| 7), 7);
    }
}

#[cfg(test)]
mod capability_refusal_tests {
    use super::rejected;

    /// What the log refuses in an invite's or an organization's capabilities
    /// reaches the client under its own code, not as a bare message.
    #[test]
    fn the_logs_capability_refusals_have_their_own_codes() {
        let e = rejected(crate::system::CANNOT_GRANT_UNHELD);
        assert_eq!((e.status, e.code.as_str()), (403, "CANNOT_GRANT_UNHELD"));
        let e = rejected(crate::system::UNKNOWN_CAPABILITIES);
        assert_eq!((e.status, e.code.as_str()), (400, "UNKNOWN_CAPABILITIES"));
    }
}

#[cfg(test)]
mod reserved_view_tests {
    use super::*;

    fn view(method: &str, public_view: bool) -> ViewRequest {
        ViewRequest {
            strong: false,
            public_view,
            ..ViewRequest::new(
                "a".to_owned(),
                method.to_owned(),
                Value::Null,
                Caller::Public,
            )
        }
    }

    #[test]
    fn a_public_view_is_gated_by_the_abi_even_when_it_names_a_reserved_view() {
        for name in [RUN_VIEW, JOB_RECEIPT_VIEW, SECRETS_VIEW] {
            assert!(answered_by_node(&view(name, false)), "{name}");
            assert!(!answered_by_node(&view(name, true)), "{name}");
        }
        assert!(!answered_by_node(&view("publicEcho", false)));
    }
}

#[cfg(test)]
mod group_progress_tests {
    use super::{furthest_progress, ReplicaProgress};

    fn at(applied: Option<u64>, last: Option<u64>) -> ReplicaProgress {
        ReplicaProgress {
            applied,
            last_write_ms: last,
        }
    }

    #[test]
    fn the_furthest_of_a_majority_answers_never_a_lone_lagging_replica() {
        // One of three is no majority, however far it got.
        assert_eq!(furthest_progress(&[at(Some(9), Some(5))], 3), None);
        assert_eq!(furthest_progress(&[], 3), None);
        // Two of three: the furthest index and the latest write, from whichever saw them.
        assert_eq!(
            furthest_progress(&[at(Some(2), Some(7)), at(Some(9), Some(5))], 3),
            Some(at(Some(9), Some(7)))
        );
        // An answer without an index (a release before) may be the furthest: unknown.
        assert_eq!(
            furthest_progress(&[at(Some(9), None), at(None, Some(5))], 3),
            Some(at(None, Some(5)))
        );
    }
}

/// One page of the newest `MAX_AUDIT_ENTRIES` of an instance's outbound `entries`, newest first.
fn audit_page(
    mut entries: Vec<calimero_outbound::AuditEntry>,
    after: Option<&str>,
    limit: usize,
) -> (Vec<calimero_outbound::AuditEntry>, Option<String>) {
    entries.sort_by_key(|e| e.at_ms);
    let surplus = entries
        .len()
        .saturating_sub(calimero_outbound::MAX_AUDIT_ENTRIES);
    drop(entries.drain(..surplus));
    crate::report::newest_first_page(entries, |e| e.at_ms, after, limit)
}

#[cfg(test)]
mod audit_page_tests {
    use super::*;

    fn entry(at_ms: u64, path: &str) -> calimero_outbound::AuditEntry {
        calimero_outbound::AuditEntry {
            at_ms,
            method: "GET".to_owned(),
            host: "h".to_owned(),
            path: path.to_owned(),
            path_truncated: false,
            status: Some(200),
            failure: None,
            secrets: Vec::new(),
            request_bytes: 0,
            response_bytes: 0,
        }
    }

    fn paths(entries: &[calimero_outbound::AuditEntry]) -> Vec<String> {
        entries.iter().map(|e| e.path.clone()).collect()
    }

    /// The paths of every page after `next`, one entry a page.
    fn rest(entries: &[calimero_outbound::AuditEntry], mut next: Option<String>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Some(cursor) = next {
            let after = crate::report::key_of(&cursor).unwrap();
            let (page, n) = audit_page(entries.to_vec(), Some(&after), 1);
            seen.extend(paths(&page));
            next = n;
        }
        seen
    }

    #[test]
    fn outbound_pages_hold_when_the_oldest_entry_is_dropped_between_calls() {
        let mut ring: Vec<_> = (0..5).map(|i| entry(1_000, &format!("/p{i}"))).collect();
        let (first, next) = audit_page(ring.clone(), None, 2);
        let mut seen = paths(&first);
        let _dropped = ring.remove(0);
        ring.push(entry(1_000, "/fresh"));
        seen.extend(rest(&ring, next));
        let got: BTreeSet<_> = seen.iter().cloned().collect();
        assert_eq!(got.len(), seen.len(), "a repeat: {seen:?}");
        for p in ["/p1", "/p2", "/p3", "/p4"] {
            assert!(got.contains(p), "skipped {p}: {seen:?}");
        }
    }

    #[test]
    fn outbound_pages_hold_when_an_entry_is_added_between_calls() {
        let mut ring: Vec<_> = (0..5).map(|i| entry(1_000, &format!("/p{i}"))).collect();
        let (first, next) = audit_page(ring.clone(), None, 2);
        let mut seen = paths(&first);
        ring.push(entry(1_000, "/fresh"));
        seen.extend(rest(&ring, next));
        let got: BTreeSet<_> = seen.iter().cloned().collect();
        assert_eq!(got.len(), seen.len(), "a repeat: {seen:?}");
        for i in 0..5 {
            assert!(got.contains(&format!("/p{i}")), "skipped /p{i}: {seen:?}");
        }
    }
}

/// What `GET /apps/{app}/outbound-log` answers: the instance's outbound requests,
/// newest first, merged from this node and each replica (`partial`: one did not answer).
#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct OutboundLog {
    /// A page of the newest `MAX_AUDIT_ENTRIES`, newest first.
    pub items: Vec<calimero_outbound::AuditEntry>,
    pub next: Option<String>,
    /// A replica did not answer, so some of its runs' requests may be missing.
    pub partial: bool,
}

/// A node asked for its clock source, as it was registered and reached then.
#[derive(Debug, PartialEq, Eq)]
struct ClockPeer {
    addr: String,
    epoch: Option<u64>, // a node registered again may be another machine
}

#[derive(Debug)]
struct ClockAnswer {
    of: ClockPeer,
    tsc: Option<bool>, // `None`: it did not answer
    asked: LeaseTime,
}

/// The registered nodes that can vote in an app group: the replica nodes, and any an app names.
fn app_group_voters(m: &SystemMachine) -> impl Iterator<Item = &NodeRecord> {
    (m.state.fleet.nodes.values())
        .filter(|n| m.state.replica_node(&n.id).is_some() || m.apps_on(n.id).next().is_some())
}

/// Whether this node's clock source is the CPU's own time-stamp counter (`tsc`): under TDX the
/// host cannot change its rate, while a paravirtual clock (`kvm-clock`) is the host's to set.
/// The read lease (`Config::app_read_lease`) is on by default only then.
pub(crate) fn trusted_clock(public_url: &str) -> bool {
    // A test gives each node of an in-process cluster its own (`testing::report_clock_source`).
    #[cfg(feature = "testing")]
    if let Some(source) = crate::testing::reported_clock_source(public_url) {
        return source == "tsc";
    }
    #[cfg(not(feature = "testing"))]
    let _ = public_url;
    std::fs::read_to_string("/sys/devices/system/clocksource/clocksource0/current_clocksource")
        .is_ok_and(|s| s.trim() == "tsc")
}

/// Whether `cmd` is one the node writes to keep root and the tenant groups in
/// step (`system::tenant_sync`): never synced or mirrored around itself.
pub(crate) const fn keeps_shards_in_step(cmd: &SystemCmd) -> bool {
    matches!(
        cmd,
        SystemCmd::SeedTenant { .. }
            | SystemCmd::SyncTenantMarks { .. }
            | SystemCmd::SyncTenantRoot { .. }
            | SystemCmd::MirrorTenant { .. }
    )
}

/// The accounts tenant command `cmd` needs synced to its tenant group before it
/// is judged: every account it names, but the one it carries whole (a
/// redemption's redeemer, a new member's account), which the tenant registers
/// from the entry, so a sign-up through an organization invite costs no sync
/// write. A joint account is synced all the same: the tenant keeps the copy it has,
/// which may be from before a member accepted.
fn tenant_accounts(cmd: &SystemCmd, root: &SystemState) -> std::collections::BTreeSet<String> {
    let mut named = crate::system::tenant_sync::named_accounts(cmd, root);
    match cmd {
        SystemCmd::RedeemInvite {
            account,
            redeemer: Some(_),
            ..
        }
        | SystemCmd::SetOrgRole {
            account,
            member: Some(_),
            ..
        } if !root.is_joint(account) => {
            let _carried = named.remove(account);
        }
        _ => {}
    }
    named
}

/// The accounts session group command `cmd` needs root's copy of to be judged:
/// a sign-in's (`CreateRefresh`, whose passkey assertion is checked against
/// the account's passkeys). Every other session command is judged by the token
/// it names and its own records, so it syncs no account (`Node::sync_session`
/// then brings only root's marks), saving a write per sign-up and refresh.
fn session_accounts(cmd: &SystemCmd, root: &SystemState) -> std::collections::BTreeSet<String> {
    if matches!(cmd, SystemCmd::CreateRefresh { .. }) {
        crate::system::tenant_sync::named_accounts(cmd, root)
    } else {
        std::collections::BTreeSet::new()
    }
}

/// Whether the node that asks for `cmd` reads what it wrote: not after an exchange, whose token
/// is that node's own answer.
fn reads_here(cmd: &SystemCmd) -> bool {
    !matches!(cmd, SystemCmd::UseRefresh { .. })
}

/// `cmd` (a `SyncTenantMarks`) addressed to session group `k`.
fn with_session(cmd: SystemCmd, k: u32) -> SystemCmd {
    match cmd {
        SystemCmd::SyncTenantMarks {
            org,
            cluster_version,
            ..
        } => SystemCmd::SyncTenantMarks {
            org,
            cluster_version,
            session: Some(k),
        },
        other => other,
    }
}

/// `merod`'s read-index lease for access checks when none is set
/// (`--sys-read-lease-ms`): a revocation may lag at most this long on a replica
/// that has not applied it, while a refusal is always judged again on a round of
/// its own, so a grant or a new key is never delayed by it. Measured, it takes a
/// read's node CPU from about 3.2 ms to 0.64 ms on a quiet 3-node app; 50 ms gave
/// all of that gain in Confidential Docs' benchmarks
/// ([Access is judged fresh](https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh)).
pub const DEFAULT_SYS_READ_LEASE: Duration = Duration::from_millis(50);

/// The longest access-check lease a node takes (`Config::sys_read_lease`): the shortest
/// election timeout. Within the lease a revocation may lag on a node that has not applied it;
/// capped there, it never lags longer than the cluster takes to notice a leader gone, and a
/// value meant as seconds but given as milliseconds' thousands (`--sys-read-lease-ms 30000`)
/// is refused instead of holding revocations off for half a minute.
/// ([Access is judged fresh](https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh))
#[must_use]
pub fn max_sys_read_lease(raft: &calimero_log::Config) -> Duration {
    Duration::from_millis(raft.election_min_ms)
}

/// Refuse an access-check lease past [`max_sys_read_lease`].
///
/// # Errors
/// The lease is longer than the shortest election timeout.
pub fn check_sys_read_lease(lease: Duration, raft: &calimero_log::Config) -> eyre::Result<()> {
    let max = max_sys_read_lease(raft);
    if lease > max {
        eyre::bail!(
            "the access-check lease (--sys-read-lease-ms {}) is longer than the shortest election \
             timeout ({} ms): within it a revocation may lag on a node that has not applied it, \
             so it is capped there",
            lease.as_millis(),
            max.as_millis()
        );
    }
    Ok(())
}

#[cfg(test)]
mod index_of_tests {
    use serde_json::json;

    use super::index_of;

    /// A replica still on the group of before a restore names an index of another log.
    #[test]
    fn an_index_counts_only_for_the_group_asked_about() {
        assert_eq!(index_of(&json!({ "group": 7, "index": 3 }), 7), Some(3));
        assert_eq!(index_of(&json!({ "group": 5, "index": 100 }), 7), None);
        let earlier_release = json!({ "index": 3 });
        assert_eq!(index_of(&earlier_release, 7), Some(3));
        assert_eq!(index_of(&json!({}), 7), None);
    }
}

#[cfg(test)]
mod paced_rounds_tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::{Duration, PacedRounds, REFUSAL_ROUND_EVERY};

    /// Ask `paced` for a round that counts itself in `began` and takes `takes`.
    async fn ask(paced: &PacedRounds, began: &AtomicU32, takes: Duration) -> Option<u64> {
        let read = async {
            let n = began.fetch_add(1, Ordering::SeqCst) + 1;
            tokio::time::sleep(takes).await;
            Some(n.into())
        };
        paced.round(read).await
    }

    #[tokio::test]
    async fn callers_waiting_together_share_a_round() {
        let (paced, began) = (PacedRounds::default(), AtomicU32::new(0));
        let asked = (0..100).map(|_| ask(&paced, &began, Duration::from_millis(5)));
        let answers = futures_util::future::join_all(asked).await;
        assert_eq!(answers[0], Some(1));
        assert!(answers[1..].iter().all(|a| *a == Some(2)), "{answers:?}");
    }

    #[tokio::test]
    async fn rounds_begin_apart_whether_callers_stay_or_leave() {
        let (paced, began) = (PacedRounds::default(), AtomicU32::new(0));
        let start = std::time::Instant::now();
        // Each leaves while its round is under way, or before it may begin.
        for _ in 0..50 {
            let asked = ask(&paced, &began, Duration::from_millis(50));
            let _left = tokio::time::timeout(Duration::from_millis(10), asked).await;
        }
        // One that stays gets its answer.
        assert!(ask(&paced, &began, Duration::ZERO).await.is_some());
        let rounds = began.load(Ordering::SeqCst);
        assert!(
            REFUSAL_ROUND_EVERY * (rounds - 1) <= start.elapsed(),
            "{rounds}"
        );
    }
}

#[cfg(test)]
mod sys_read_lease_tests {
    use super::*;

    /// A lease up to the shortest election timeout is taken; a longer one is refused, naming
    /// both.
    #[test]
    fn an_access_check_lease_past_the_shortest_election_timeout_is_refused() {
        let raft = calimero_log::Config::default();
        let max = max_sys_read_lease(&raft);
        check_sys_read_lease(Duration::ZERO, &raft).unwrap();
        check_sys_read_lease(max, &raft).unwrap();
        let e = check_sys_read_lease(max + Duration::from_millis(1), &raft).unwrap_err();
        assert!(e.to_string().contains(&max.as_millis().to_string()), "{e}");
    }
}

#[cfg(test)]
mod stats_wire_tests {
    use super::StatsWire;
    use crate::app::StorageStats;
    use serde_json::json;

    #[test]
    fn a_stats_reply_from_an_earlier_release_has_no_hidden_files() {
        let old = json!({ "keys": 1, "bytes": 2, "blobBytes": 3, "blobs": [], "files": [] });
        let stats: StorageStats = serde_json::from_value::<StatsWire>(old).unwrap().into();
        assert_eq!(stats.hidden_files, 0);
        let new = json!({
            "keys": 1, "bytes": 2, "blobBytes": 3, "blobs": [], "files": [], "hiddenFiles": 4
        });
        let stats: StorageStats = serde_json::from_value::<StatsWire>(new).unwrap().into();
        assert_eq!(stats.hidden_files, 4);
    }
}

#[cfg(test)]
mod read_round_tests {
    use calimero_log::testing::move_lease_clock;

    use super::*;

    const LEASE: Duration = Duration::from_secs(60);
    const SECOND: Duration = Duration::from_secs(1);

    /// The index a caller gets with the lease clock `ahead`: 8 when it costs a round.
    async fn index_at(rounds: &ReadRounds, ahead: Option<Duration>) -> Option<u64> {
        move_lease_clock(ahead);
        rounds.round(LEASE, async { Some(8) }).await
    }

    /// A lease counts from the start of its round, on the clock that counts suspended time: the
    /// index a slow answer names is reused for no longer than the lease after the leader could
    /// have named it.
    #[tokio::test]
    async fn a_lease_counts_from_the_start_of_its_round() {
        let rounds = ReadRounds::default();
        let slow = async {
            move_lease_clock(Some(LEASE - 2 * SECOND));
            Some(7)
        };
        assert_eq!(rounds.round(LEASE, slow).await, Some(7));
        let within = index_at(&rounds, Some(LEASE - SECOND)).await;
        assert_eq!(within, Some(7), "within the lease");
        assert_eq!(index_at(&rounds, Some(LEASE)).await, Some(8), "past it");
    }

    /// Without the clock, no index is reused: neither one read before nor one read meanwhile.
    #[tokio::test]
    async fn a_lease_clock_that_cannot_be_read_costs_each_caller_a_round() {
        let rounds = ReadRounds::default();
        assert_eq!(rounds.round(LEASE, async { Some(7) }).await, Some(7));
        assert_eq!(index_at(&rounds, None).await, Some(8));
        let next = rounds.round(LEASE, async { Some(9) }).await;
        assert_eq!(next, Some(9), "the clock is still unreadable");
        move_lease_clock(Some(Duration::ZERO));
        let next = rounds.round(LEASE, async { Some(10) }).await;
        assert_eq!(next, Some(10), "the last round has no start");
    }

    /// Peers on either side of an upgrade read each other's requests: a field neither carries
    /// is left out, and one that is absent reads as none.
    #[test]
    fn an_index_not_carried_is_left_out_and_read_as_none() {
        let caller = Caller::Public;
        let call = CallRequest::new("app".into(), "m".into(), Value::Null, caller.clone());
        let mut sent = serde_json::to_value(&call).unwrap();
        assert!(sent.get("orgIndex").is_none(), "{sent}");
        let read: CallRequest = serde_json::from_value(sent.clone()).unwrap();
        assert_eq!(read.org_index, None);
        sent["fieldOfALaterRelease"] = serde_json::json!(1);
        assert!(serde_json::from_value::<CallRequest>(sent).is_ok());

        let view = ViewRequest::new("app".into(), "m".into(), Value::Null, caller);
        let sent = serde_json::to_value(&view).unwrap();
        assert!(sent.get("orgIndex").is_none() && sent.get("sysIndex").is_none());
        let read: ViewRequest = serde_json::from_value(sent).unwrap();
        assert_eq!((read.sys_index, read.org_index), (None, None));
    }
}

#[cfg(test)]
mod seal_wait_tests {
    use super::*;

    #[test]
    fn a_small_group_that_hangs_is_given_up_long_before_a_large_one() {
        let secs = |bytes| seal_wait(bytes).as_secs();
        assert_eq!(secs(Some(0)), 60);
        assert_eq!(secs(Some(10 << 30)), 60 + 512);
        assert_eq!(secs(None), 600);
    }
}

#[cfg(test)]
mod batch_answer_tests {
    use super::batch_answers;
    use calimero_log::RpcResponse;
    use reqwest::StatusCode;
    use serde_json::json;

    /// An error of the whole is what makes the batcher send each heartbeat alone.
    #[test]
    fn only_a_peer_that_knows_no_batches_is_sent_each_heartbeat() {
        let refused_here = || vec![None, Some(Err("not approved".to_owned())), None];
        for reply in [
            Ok((
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "code": "UNAVAILABLE" }),
            )),
            Ok((StatusCode::SERVICE_UNAVAILABLE, json!(null))),
            Ok((StatusCode::PAYLOAD_TOO_LARGE, json!(null))),
            Ok((StatusCode::OK, json!(null))),
            Err(eyre::eyre!("connection refused")),
        ] {
            let each = batch_answers(reply, refused_here()).expect("nothing is sent again");
            assert_eq!(each.len(), 3);
            assert!(each.iter().all(Result::is_err));
            assert!(matches!(&each[1], Err(e) if e == "not approved"));
        }
        let unknown = Ok((StatusCode::NOT_FOUND, json!(null)));
        let _each_alone = batch_answers(unknown, refused_here()).unwrap_err();

        let one = json!([RpcResponse::Error("a".to_owned())]);
        let _too_few = batch_answers(Ok((StatusCode::OK, one)), refused_here()).unwrap_err();
        let two = json!([
            RpcResponse::Error("a".to_owned()),
            RpcResponse::Error("b".to_owned())
        ]);
        let each = batch_answers(Ok((StatusCode::OK, two)), refused_here()).unwrap();
        assert!(matches!(&each[2], Ok(RpcResponse::Error(e)) if e == "b"));
    }
}
