//! The system group: fleet, app directory, identity and organizations.
//!
//! Commands are applied in log order on every node. Each command that acts for
//! someone carries that `actor`, and `apply` checks their authority against
//! the state the command applies to, so the log alone decides every outcome.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use calimero_bundle::UpgradeAuthority;
use calimero_collections::KeyPart;
use calimero_identity::Credential;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::error;

use crate::types::{
    Access, Account, AccountChange, AccountId, ApiKeyRecord, AppId, AppLineage, AppRecord,
    Audience, Components, Grant, Invite, NodeRecord, NodeRole, Org, OrgId, OrgRole, RefreshRecord,
    Team, TeamId, TeamJoin, TeamRole,
};

pub mod account_log;
mod accounts;
mod approvals;
mod apps;
pub mod backup_limits;
mod byte_caps;
pub mod cluster_version;
pub mod codes;
mod compute;
pub mod connection_caps;
mod deployments;
mod differences;
pub mod effects;
mod fleet;
mod founding_rows;
mod id_lengths;
pub mod joint;
mod orgs;
mod packages;
mod prejudge;
mod recovery;
mod rejection;
mod routing;
pub mod rows;
mod sessions;
/// The tenant-shard placement seam: see the module's own documentation.
pub mod shard;
mod sign_up;
mod state_caps;
pub mod tenant_sync;
mod updates;

pub use accounts::{AccountRows, Accounts, ActivityRows, CredentialRows};
pub use approvals::Approvals;
pub use approvals::{
    egress_args, managed_package_args, ApprovedReleases, Deadlines, EgressSet, ManagedPackages,
    OutboundApproved, VersionDeadline,
};
pub use apps::{Apps, CHANGED_WHILE_MOVING, MOVE_ENDED, MOVE_REPLACED, MOVE_WAITS};
pub use byte_caps::ByteCaps;
pub use compute::Compute;
pub use deployments::holds_secret_values;
pub use deployments::DeploymentTables;
pub use deployments::{
    check_deployment_sign_up, check_operator_secret, deployment_sign_up_args,
    operator_secret_statement, AppOffered, AppWithdrawn, ClusterOwnerNamed, DeployerGranted,
    DeployerRevoked, DeploymentAccepted, DeploymentDeleted, DeploymentGateSet, DeploymentMade,
    DeploymentOffered, DeploymentSecretCleared, DeploymentSecretSet, DeploymentSignUpSet,
    DeploymentTransferCancelled, GovernanceSet, OperatorSecretCleared, OperatorSecretView,
    SecretCap, SecretLimits, SecretUse, SecretUseNote, SignUpGate, BAD_GRANTEE, MAX_GATE_URL_BYTES,
    SECRET_TOTAL,
};
pub use deployments::{
    gate_args, unit_matches, utc_month, MAX_SECRET_LIMIT_PATTERN_BYTES, MAX_SECRET_LIMIT_UNITS,
    MAX_SECRET_USE_NOTES,
};
pub use deployments::{
    instance_cap_args, InstanceCap, InstanceCapSet, InstanceReservation, INSTANCE_RESERVATION_SECS,
};
pub use differences::{
    difference_args, DifferenceRecord, Sighting, DIFFERENCE_CHANGED, MAX_DIFFERING_NODES,
    MAX_SIGHTINGS, STILL_IN_GROUP,
};
pub use fleet::{Fleet, PriceTable};
pub use orgs::tenant_marks_lag;
pub use orgs::Orgs;
pub use orgs::{
    InviteRedeemed, OrgCreated, OrgDeleted, OrgRenamed, OrgSettingsSet, TeamCreated, TeamDeleted,
    AN_APP_MOVES,
};
pub use packages::Packages;
pub use packages::{
    AppNames, PublisherBound, Uninstalled, HANDOVER_NEEDS_APPROVE_RELEASES, HOST_LABEL_CHARS,
    MAX_APP_NAMES,
};
pub use prejudge::{prejudge, refused_without_role};
pub use recovery::Recovery;
pub use recovery::{RecoveryFinished, RecoveryStarted};
pub use sessions::{
    moved_mark, RefreshRows, RevokedAtRows, Rotated, RotatedRows, Sessions, SessionsRevoked,
    MAX_ROTATED_PER_SESSION, REFRESH_EXCHANGED, REVOKED_SESSION_KEEP_SECS,
};

/// What `ScopeApps` answers: the organization's mode after, and each package's app team.
#[derive(Debug, Serialize, Deserialize)]
pub struct AppTeamsScoped {
    pub mode: crate::types::OrgMode,
    pub teams: Vec<ScopedTeam>,
}

/// One package's app team in [`AppTeamsScoped`]: whether it was made, the instances moved onto
/// it, the rows added, how it is joined now and how many lost it by a close.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedTeam {
    pub package: String,
    pub team_id: TeamId,
    pub created: bool,
    pub apps: Vec<AppId>,
    pub added: usize,
    pub join: Option<TeamJoin>,
    pub dropped: usize,
}
pub use rejection::{Rejection, RejectionKind};
pub use sign_up::{InviteKeyAnswer, SignUps, DEPLOYMENT_NOT_OFFERED};
pub use updates::PolicyView;

/// Per-account limits, replicated so every node enforces the same ones at apply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Quotas {
    pub max_apps_per_account: u32,
    pub max_bundle_bytes_per_account: u64,
    pub max_api_keys_per_account: u32,
    /// Organizations one account owns, its own override aside ([`OrgQuotas::max_orgs`]). An
    /// organization made for a standalone instance counts.
    pub max_orgs_per_account: u32,
    /// Accounts the cluster takes in all: where sign-up is open
    /// ([`Governance::sign_up`]), this is what keeps it from growing without
    /// bound.
    pub max_accounts: u32,
    /// Plaintext bytes of the files an organization's apps hold (a personal
    /// organization's too).
    pub max_file_bytes_per_org: u64,
    /// Compute runs an organization (a personal one included) may have granted to job
    /// nodes at once; the rest wait their turn.
    pub max_concurrent_runs_per_org: u32,
    /// The declared fuel of an organization's granted runs, summed.
    pub compute_fuel_per_org: u64,
    /// Fuel a developer's apps may burn per UTC day, summed over its component apps;
    /// 0 (the default) is no limit. The developer is the one usage
    /// is billed to (`usage::developer`): the owner of the deployment an app
    /// was created from, else the app's organization or owner. Over it, a client's
    /// call or an xcall delivery to any of the developer's apps is refused before it
    /// runs (`429 QUOTA_EXCEEDED`); `init` and timer ticks still run, and still
    /// count. Checked where the call runs, against the apps' usage books, not at
    /// apply: those live in the app groups. A decimal string in JSON, so a JavaScript
    /// client never rounds it; a number is refused. Written only once every node runs a release that knows it
    /// (`UPGRADE_PENDING`, `Node::nodes_behind_release`).
    #[serde(with = "decimal_u64")]
    pub max_fuel_per_developer_per_day: u64,
    /// Teams one organization holds, app teams included
    /// (`state_caps::MAX_TEAMS_PER_ORG`), checked at apply.
    pub max_teams_per_org: u32,
    /// Metadata bytes one organization holds: its own, its members' and its teams'
    /// (`state_caps::MAX_METADATA_BYTES_PER_ORG`).
    pub max_metadata_bytes_per_org: u64,
    /// Metadata bytes of every organization one account owns, summed
    /// (`state_caps::MAX_METADATA_BYTES_PER_ACCOUNT`).
    pub max_metadata_bytes_per_account: u64,
    /// Request bodies one account has in flight on an app's leader, its keys together
    /// (`byte_caps`). Read when a body is admitted, so a change applies to the next one.
    pub max_bodies_per_account: u32,
    /// View streams one node serves at once (`byte_caps`); a change applies to the next stream.
    pub max_view_streams_per_node: u32,
    /// One account's share of a node's view streams.
    pub max_view_streams_per_account: u32,
    /// One app's share of a node's view streams.
    pub max_view_streams_per_app: u32,
    /// The share of callers without an account, per app.
    pub max_anonymous_view_streams_per_app: u32,
    /// The share of callers without an account, across every app of a node.
    pub max_anonymous_view_streams_per_node: u32,
    /// Starts of bytes egress one caller may make on one app per minute.
    pub max_egress_starts_per_minute: u32,
    /// Exports one node streams at once, whole-app ones included (`byte_caps`).
    #[serde(skip_serializing_if = "is_default_export_streams")]
    pub max_export_streams_per_node: u32,
    /// Of them, the single-file exports; the rest stay open for a whole-app export.
    #[serde(skip_serializing_if = "is_default_ref_export_streams")]
    pub max_ref_export_streams_per_node: u32,
    /// Connections one node takes from any caller (`connection_caps`).
    #[serde(skip_serializing_if = "is_default_client_connections")]
    pub max_client_connections_per_node: u32,
    /// Connections one node takes past them, for its peers and the operator.
    #[serde(skip_serializing_if = "is_default_reserved_connections")]
    pub max_reserved_connections_per_node: u32,
    /// Days a node keeps every backup it wrote (`backup_limits`).
    #[serde(skip_serializing_if = "backup_limits::is_default_kept_days")]
    pub backup_kept_days: u32,
    /// Days it keeps those of an app that was deleted.
    #[serde(skip_serializing_if = "backup_limits::is_default_deleted_app_kept_days")]
    pub deleted_app_backup_kept_days: u32,
    /// Hours it keeps files brought back for a restore, and states built for one.
    #[serde(skip_serializing_if = "backup_limits::is_default_restore_files_kept_hours")]
    pub restore_files_kept_hours: u32,
    /// Hours the build of a state for a restore may take.
    #[serde(skip_serializing_if = "backup_limits::is_default_restore_build_hours")]
    pub max_restore_build_hours: u32,
    /// Bytes of one app's log a node keeps until a backup has them.
    #[serde(skip_serializing_if = "backup_limits::is_default_log_bytes_per_app")]
    pub backup_log_bytes_per_app: u64,
    /// Of all apps' logs together; a share of its disk limits it too.
    #[serde(skip_serializing_if = "backup_limits::is_default_log_bytes_per_node")]
    pub backup_log_bytes_per_node: u64,
}

impl Quotas {
    /// Every limit, those a stored row leaves out at their defaults included, as the API shows them.
    pub fn to_api_json(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["maxExportStreamsPerNode"] = json!(self.max_export_streams_per_node);
        v["maxRefExportStreamsPerNode"] = json!(self.max_ref_export_streams_per_node);
        v["maxClientConnectionsPerNode"] = json!(self.max_client_connections_per_node);
        v["maxReservedConnectionsPerNode"] = json!(self.max_reserved_connections_per_node);
        v["backupKeptDays"] = json!(self.backup_kept_days);
        v["deletedAppBackupKeptDays"] = json!(self.deleted_app_backup_kept_days);
        v["restoreFilesKeptHours"] = json!(self.restore_files_kept_hours);
        v["maxRestoreBuildHours"] = json!(self.max_restore_build_hours);
        v["backupLogBytesPerApp"] = json!(self.backup_log_bytes_per_app);
        v["backupLogBytesPerNode"] = json!(self.backup_log_bytes_per_node);
        v
    }

    /// `serialize_with` for an API answer that carries the quotas.
    pub fn serialize_api<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_api_json().serialize(s)
    }
}

// Omitted at the default so a row an older release wrote keeps its bytes.
fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

fn is_default_export_streams(n: &u32) -> bool {
    *n == byte_caps::DEFAULT_EXPORT_STREAMS_PER_NODE
}

fn is_default_ref_export_streams(n: &u32) -> bool {
    *n == byte_caps::DEFAULT_REF_EXPORT_STREAMS_PER_NODE
}

fn is_default_client_connections(n: &u32) -> bool {
    *n == connection_caps::DEFAULT_CLIENT_CONNECTIONS_PER_NODE
}

fn is_default_reserved_connections(n: &u32) -> bool {
    *n == connection_caps::DEFAULT_RESERVED_CONNECTIONS_PER_NODE
}

/// A `u64` as a decimal string in JSON: digits only, no sign, no leading zero.
/// A JSON number is refused, so a client never sends a cap a JavaScript number has
/// already rounded.
mod decimal_u64 {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        let s = String::deserialize(d)?;
        let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !digits || (s.len() > 1 && s.starts_with('0')) {
            return Err(D::Error::custom(format!("{s:?} is not a decimal string")));
        }
        s.parse().map_err(D::Error::custom)
    }
}

mod decimal_u64_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Deserialize)]
    struct Decimal(#[serde(with = "super::decimal_u64")] u64);

    pub fn serialize<S: Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        v.map(|n| n.to_string()).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        Ok(Option::<Decimal>::deserialize(d)?.map(|Decimal(n)| n))
    }
}

/// One payer's limits in place of the cluster's; a field left out keeps the cluster's.
/// `max_orgs`, read for an `account:{id}` payer, replaces `maxOrgsPerAccount`.
/// `uncompressed_backups` is no limit: it is read for the organization an app is in, whoever pays.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OrgQuotas {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_runs: Option<u32>,
    #[serde(with = "decimal_u64_option", skip_serializing_if = "Option::is_none")]
    pub compute_fuel: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_file_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_orgs: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncompressed_backups: Option<bool>,
}

/// Which write of a replica move a `SetReplicas` is
/// ([Replica moves](https://calimero-network.github.io/core/protocol/replication/#replica-moves)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MoveStep {
    /// Records the old and new nodes together and the move ([`AppRecord::moving`]), on the record
    /// its writer read; spends the signature, which only this move can use from then on.
    Begin {
        org: OrgId, // a move to another organization can carry an older epoch there
        epoch: u64, // [`AppRecord::replicas_epoch`]
    },
    /// Records the target; refused once another move or a restore took this one's place.
    Finish,
}

/// The runs, fuel and file bytes `payer` may hold: its override, else the cluster's.
fn limits_of(
    quotas: &Quotas,
    overrides: &BTreeMap<String, OrgQuotas>,
    payer: &str,
) -> (u32, u64, u64) {
    let o = overrides.get(payer);
    (
        o.and_then(|o| o.max_concurrent_runs)
            .unwrap_or(quotas.max_concurrent_runs_per_org),
        o.and_then(|o| o.compute_fuel)
            .unwrap_or(quotas.compute_fuel_per_org),
        o.and_then(|o| o.max_file_bytes)
            .unwrap_or(quotas.max_file_bytes_per_org),
    )
}

/// Each developer's payer key ([`crate::usage::deployer_payer`]), with the members of its pool:
/// the organizations whose own limits it sums ([`SystemState::developer_pools`]).
type DeveloperPools = BTreeMap<String, BTreeSet<String>>;

/// The pool a run of `memory_mib` goes to: "" with no pools, else the smallest that fits.
fn pool_for(pools: &BTreeMap<String, PoolConfig>, memory_mib: u32) -> Option<String> {
    if pools.is_empty() {
        return Some(String::new());
    }
    pools
        .iter()
        .filter(|(_, p)| p.max_memory_mib >= memory_mib)
        .min_by_key(|(name, p)| (p.max_memory_mib, name.as_str()))
        .map(|(name, _)| name.clone())
}

/// `name` when `pools` defines that pool and a run of `memory_mib` fits it.
fn named_pool_for(
    pools: &BTreeMap<String, PoolConfig>,
    name: String,
    memory_mib: u32,
) -> Option<String> {
    let fits = pools.get(&name)?.max_memory_mib >= memory_mib;
    fits.then_some(name)
}

/// What the compute queue would grant one payer at once, past every run already in it: the free
/// places of each pool and the runs and fuel left under the payer's quotas. A job's tick
/// sizes the starts it makes by it.
#[derive(Clone, Debug)]
pub struct QueueRoom {
    pools: BTreeMap<String, PoolConfig>,
    places: BTreeMap<String, usize>,
    runs: usize,
    fuel: u64,
}

impl QueueRoom {
    /// Room for `runs` runs on a cluster with no pools (the node's tests use it too).
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn of(runs: usize) -> Self {
        Self {
            pools: BTreeMap::new(),
            places: BTreeMap::from([(String::new(), runs)]),
            runs,
            fuel: u64::MAX,
        }
    }

    /// How many runs of `fuel` and `memory_mib`, in the pool named `pool` or else placed by
    /// memory, the queue would grant now.
    #[must_use]
    pub fn fits(&self, fuel: u64, memory_mib: u32, pool: Option<&str>) -> usize {
        let places = self
            .pool(memory_mib, pool)
            .and_then(|p| self.places.get(&p).copied())
            .unwrap_or(0);
        let by_fuel = self
            .fuel
            .checked_div(fuel)
            .map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX));
        places.min(self.runs).min(by_fuel)
    }

    /// Counts `n` such runs as granted.
    pub fn take(&mut self, fuel: u64, memory_mib: u32, pool: Option<&str>, n: usize) {
        if let Some(p) = self.pool(memory_mib, pool) {
            if let Some(places) = self.places.get_mut(&p) {
                *places = places.saturating_sub(n);
            }
        }
        self.runs = self.runs.saturating_sub(n);
        self.fuel = self.fuel.saturating_sub(fuel.saturating_mul(n as u64));
    }

    fn pool(&self, memory_mib: u32, pool: Option<&str>) -> Option<String> {
        match pool {
            Some(name) => named_pool_for(&self.pools, name.to_owned(), memory_mib),
            None => pool_for(&self.pools, memory_mib),
        }
    }
}

impl Default for Quotas {
    fn default() -> Self {
        Self {
            max_apps_per_account: 100,
            max_bundle_bytes_per_account: 1024 * 1024 * 1024,
            max_api_keys_per_account: 50,
            max_orgs_per_account: 20,
            max_accounts: 100_000,
            max_file_bytes_per_org: 50_000_000_000,
            max_concurrent_runs_per_org: 4,
            compute_fuel_per_org: 10 * crate::limits::MAX_COMPUTE_FUEL,
            max_fuel_per_developer_per_day: 0,
            max_teams_per_org: state_caps::MAX_TEAMS_PER_ORG,
            max_metadata_bytes_per_org: state_caps::MAX_METADATA_BYTES_PER_ORG,
            max_metadata_bytes_per_account: state_caps::MAX_METADATA_BYTES_PER_ACCOUNT,
            max_bodies_per_account: byte_caps::DEFAULT_BODIES_PER_ACCOUNT,
            max_view_streams_per_node: byte_caps::DEFAULT_VIEW_STREAMS_PER_NODE,
            max_view_streams_per_account: byte_caps::DEFAULT_VIEW_STREAMS_PER_ACCOUNT,
            max_view_streams_per_app: byte_caps::DEFAULT_VIEW_STREAMS_PER_APP,
            max_anonymous_view_streams_per_app: byte_caps::DEFAULT_ANONYMOUS_VIEW_STREAMS_PER_APP,
            max_anonymous_view_streams_per_node: byte_caps::DEFAULT_ANONYMOUS_VIEW_STREAMS_PER_NODE,
            max_egress_starts_per_minute: byte_caps::DEFAULT_EGRESS_STARTS_PER_MINUTE,
            max_export_streams_per_node: byte_caps::DEFAULT_EXPORT_STREAMS_PER_NODE,
            max_ref_export_streams_per_node: byte_caps::DEFAULT_REF_EXPORT_STREAMS_PER_NODE,
            max_client_connections_per_node: connection_caps::DEFAULT_CLIENT_CONNECTIONS_PER_NODE,
            max_reserved_connections_per_node:
                connection_caps::DEFAULT_RESERVED_CONNECTIONS_PER_NODE,
            backup_kept_days: backup_limits::DEFAULT_BACKUP_KEPT_DAYS,
            deleted_app_backup_kept_days: backup_limits::DEFAULT_DELETED_APP_BACKUP_KEPT_DAYS,
            restore_files_kept_hours: backup_limits::DEFAULT_RESTORE_FILES_KEPT_HOURS,
            max_restore_build_hours: backup_limits::DEFAULT_MAX_RESTORE_BUILD_HOURS,
            backup_log_bytes_per_app: backup_limits::DEFAULT_BACKUP_LOG_BYTES_PER_APP,
            backup_log_bytes_per_node: backup_limits::DEFAULT_BACKUP_LOG_BYTES_PER_NODE,
        }
    }
}

/// The codes `AcquireRun` answers with when it refuses; a leader matches these, never text.
pub const RUN_NO_SUCH_APP: &str = "NO_SUCH_APP";
pub const RUN_NOT_PAYER: &str = "NOT_PAYER";
pub const RUN_FUEL_OVER_MAX: &str = "FUEL_OVER_RUN_MAX";
pub const RUN_FUEL_OVER_QUOTA: &str = "FUEL_OVER_QUOTA";
pub const RUN_RELEASED: &str = "RELEASED";
pub const RUN_APP_QUEUE_FULL: &str = "APP_QUEUE_FULL";
pub const RUN_NO_POOL: &str = "RUN_NO_POOL";
/// The apply error that refuses removing a pool that still has job nodes or runs.
pub const POOL_IN_USE: &str = "POOL_IN_USE: the pool still has job nodes or runs";
/// The pool a job node with no pool, and a run on a cluster with no pools, belongs to.
pub const DEFAULT_POOL: &str = "standard";
pub const MAX_ORG_QUOTAS: usize = 10_000; // payers with their own quota override
pub const MAX_PAYER_BYTES: usize = 128; // a payer id an override names
pub const MAX_POOLS: usize = 32; // pools one cluster defines
pub const MAX_POOL_NAME_BYTES: usize = 64; // a pool's name, also on a job node's record
/// The apply error for a pool set past `MAX_POOLS` or with an empty or too long name.
pub const BAD_POOLS: &str = "BAD_POOLS: at most 32 pools, each named with 1 to 64 bytes";
/// The apply error for an update policy whose hold is outside
/// `MIN_HOLD_HOURS..=MAX_HOLD_HOURS` ([`crate::types::UpgradePolicy`]).
pub const BAD_UPGRADE_POLICY: Rejection = Rejection::new(
    RejectionKind::BadUpgradePolicy,
    "BAD_UPGRADE_POLICY: holdHours is 24 (a day) to 168 (a week)",
);
/// The apply error for a red or unclassified update whose policy asks for a second
/// approver, without another owner's or admin's live first approval of it
/// ([`SystemState::update_gate`]).
pub const SECOND_APPROVAL_REQUIRED: Rejection =
    Rejection::new(RejectionKind::SecondApprovalRequired, "SECOND_APPROVAL_REQUIRED: this update is red and the app's policy asks for a second approver: another owner or admin approves it first (POST /apps/{app}/upgrade-approvals)");
/// The apply error for an update's class that leaves out a reason the log shows, or is
/// not one the classifier answers (red without a reason, green with one, too many).
pub const UPGRADE_CLASS_MISMATCH: Rejection = Rejection::new(
    RejectionKind::UpgradeClassMismatch,
    "UPGRADE_CLASS_MISMATCH: the update's class does not match the releases the log holds",
);
/// The refusal of an operator's statement past its expiry ([`SystemState::operator_time`]).
pub const OPERATOR_STATEMENT_EXPIRED: &str =
    "the operator's statement has expired: ask for it again and sign that one";
/// The apply error for a first approval where one approval applies the update: no second
/// approver in the app's policy, or a green update.
pub const ONE_APPROVAL: Rejection = Rejection::new(
    RejectionKind::OneApproval,
    "ONE_APPROVAL: this update needs one approval: upgrade the app (POST /apps/{app}/upgrade)",
);
/// The apply error for a new joint account while the operator has not turned them on
/// ([`SystemCmd::SetJointAccounts`]).
pub const JOINT_ACCOUNTS_OFF: Rejection = Rejection::new(
    RejectionKind::JointAccountsOff,
    "JOINT_ACCOUNTS_OFF: joint accounts are off on this cluster: its operator turns them on (POST /ops/joint-accounts)",
);
/// The apply error for a first approval of an update another owner or admin approved
/// first: that one waits for its second, which is an upgrade.
pub const APPROVAL_PENDING: Rejection =
    Rejection::new(RejectionKind::ApprovalPending, "APPROVAL_PENDING: another owner or admin approved this update already: apply it (POST /apps/{app}/upgrade)");
/// Who an update that applied on its own names as its actor (`UpgradeApp::auto`): its
/// app's update policy, never an account (no account id has this shape).
pub const AUTO_UPDATE: &str = "policy:auto-update";
/// The `code` of a failure noted for an update on its own whose app runs the release already, with
/// no undo left to record it with; its `group` is the app's then.
pub const NO_UNDO_LEFT: &str = "NO_UNDO_LEFT";
/// The apply error for an update proposed to apply on its own that the app's policy does
/// not let through: no `noDestinations` policy, a class other than green, a unit with a
/// destination before or after, an older release, a unit's member alone, or another
/// release than its deployment offers.
pub const AUTO_UPDATE_REFUSED: Rejection =
    Rejection::new(RejectionKind::AutoUpdateRefused, "AUTO_UPDATE_REFUSED: the app's update policy does not apply this update on its own; an owner or admin approves it");
/// The apply error for an update proposed to apply on its own before its hold passed,
/// judged on the release's logged install or offer time and the upgrade's own `at`.
pub const HOLD_NOT_OVER: Rejection = Rejection::new(
    RejectionKind::HoldNotOver,
    "HOLD_NOT_OVER: the update's hold has not passed since the release was logged",
);
/// The apply error for an update proposed to apply on its own without a restore point.
pub const RESTORE_POINT_REQUIRED: Rejection = Rejection::new(
    RejectionKind::RestorePointRequired,
    "RESTORE_POINT_REQUIRED: an update applies on its own only after a restore point",
);
/// The apply error for an undo of an app whose last upgrade left no restore point.
pub const NO_RESTORE_POINT: Rejection = Rejection::new(
    RejectionKind::NoRestorePoint,
    "NO_RESTORE_POINT: this app has no upgrade to undo",
);
/// The apply error for an undo logged more than `UNDO_WINDOW_SECS` after its upgrade.
pub const UNDO_WINDOW_PASSED: Rejection = Rejection::new(
    RejectionKind::UndoWindowPassed,
    "UNDO_WINDOW_PASSED: an upgrade is undone within 7 days of it, and this one is older",
);
/// The apply error for an undo of an app that no longer runs what its upgrade moved it
/// to, or is being restored from another backup.
pub const UNDO_STALE: Rejection = Rejection::new(
    RejectionKind::UndoStale,
    "UNDO_STALE: the app no longer runs the release its last upgrade moved it to",
);
/// The apply error for an upgrade that ran on, or took its restore point of, a group the app is
/// no longer in, or one a restore still fills: an undo or a restore gave it that one meanwhile.
pub const UPGRADED_GROUP_GONE: Rejection = Rejection::new(
    RejectionKind::UpgradedGroupGone,
    "an undo or a restore moved the app to a new group while it was upgraded: nothing was recorded",
);
/// The apply error for an undo whose apps or new groups are not those its instance's
/// restore points name (the instance and the members its unit's upgrade moved).
pub const UNDO_NOT_AS_NAMED: Rejection =
    Rejection::new(RejectionKind::UndoNotAsNamed, "UNDO_NOT_AS_NAMED: an undo reverts the instance and the members its upgrade moved, each seeded by the node that holds its restore point");
/// The apply error for a restore or an undo whose app is in another group than its seed read.
pub const APP_GROUP_CHANGED: Rejection = Rejection::new(
    RejectionKind::AppGroupChanged,
    "APP_GROUP_CHANGED: the app was restored or undone meanwhile, so nothing was changed; try again",
);
/// The apply error for an undo to a release that is no longer installed (a bundle another
/// release ships may remain, but the release itself and its frontend are gone).
pub const UNDO_RELEASE_GONE: Rejection = Rejection::new(
    RejectionKind::UndoReleaseGone,
    "UNDO_RELEASE_GONE: the release the app ran before is no longer installed",
);
/// The apply error for a price table whose version is not the current one plus one.
pub const PRICE_VERSION: &str = "PRICE_VERSION: the version must be the current one plus one";
/// The apply error for a price table with a zero fuel rate.
pub const BAD_PRICES: &str = "BAD_PRICES: the fuel rate per vCPU-second must be above zero";
/// Released run ids kept per app, so a late `AcquireRun` for one is refused.
pub const RELEASED_RUNS_KEPT: usize = 256;

type WaitingRun = (u64, String, String, u64, String); // seq, app, run, fuel, pool

/// A pool of job nodes: how many runs each takes and the largest run memory it admits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolConfig {
    pub runs_per_node: u32,
    pub max_memory_mib: u32,
}

/// A compute run waiting for, or holding, a place on a job node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSlot {
    pub payer: String,
    /// The fuel the run declares, reserved while it is granted.
    pub fuel: u64,
    /// Arrival order across the cluster; the longest-waiting organization is served first.
    pub seq: u64,
    pub granted: bool,
    /// The payer's fuel quota fell below the run's fuel: it will never be granted, and the
    /// leader ends it.
    #[serde(default)]
    pub refused: bool,
    /// The pool the run was admitted to; empty on a cluster with no pools.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pool: String,
}

/// How a quota refusal's message starts ([`Rejection::quota`]). Only the
/// wording: its status comes from its kind ([`RejectionKind::QuotaExceeded`]).
pub const QUOTA_PREFIX: &str = "quota exceeded";

/// The refusal when an app would run a compute component.
const COMPUTE_NOT_AN_APP: &str = "a compute component is run by job nodes, never as an app";

/// The refusal when an app names a compute component its bundle's release does not ship.
const COMPUTE_NOT_SHIPPED: &str = "that compute component is not shipped with the app's bundle";

/// The refusal when an app names a release that does not ship its bundle.
const RELEASE_NOT_SHIPPED: &str = "that release does not ship the app's bundle";

/// The refusal when a release ships a WASM a release of another package,
/// signed by another key, ships.
pub const SHIPS_IN_OTHER_PACKAGE: &str =
    "a WASM of this release ships in another signer's package; a WASM belongs to one signer";

/// The refusal when an upgrade would add or drop an app's app component.
const COMPONENTS_CHANGED: &str = "an app keeps the components it was made with";

/// The refusal when an app's components differ from its release's.
const COMPONENTS_NOT_RELEASES: &str = "the app's components are not its release's";

/// The actor the log records for what the operator does with its ops token
/// (installs, upgrades): never an account id, so it names no account.
pub const OPERATOR: &str = "operator";

/// `SetBackupKey` naming a key that is not 32 bytes of lowercase hex.
pub const BAD_BACKUP_KEY: &str = "a backup key is 64 lowercase hex characters, not all zeros";

/// `SetBackupKey` by someone who does not upgrade the holder's apps.
pub const NOT_BACKUP_HOLDER: &str =
    "only whoever upgrades these apps sets the key their backups open with";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleRecord {
    pub hash: String,
    /// The WASM itself lives in each node's blob store, under `hash`.
    pub size: u64,
    pub uploaded_by: AccountId,
    /// The package release this WASM came out of; `None` for a raw upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<PackageRef>,
}

/// One service of one package release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageRef {
    pub package: String,
    pub version: String,
    /// The service's name; `None` for a single-service bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// The bundle is the service's compute component, not the service itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compute: bool,
}

/// Where a release's `.mpk` came from, so a node that needs it knows where to get it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BundleSource {
    /// The operator's registry (`--registry-url`): every node fetches it from there.
    Registry,
    /// Uploaded as a file: held by a majority of nodes, fetched from a peer.
    Upload,
}

/// Who may use a release an account installed ([`SystemState::sees_release`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Visibility {
    /// The registry serves it to anyone: everyone here may use it.
    Public,
    /// A private registry package, or an upload: members of the organizations it was
    /// installed for ([`PackageVersion::orgs`]).
    Private,
}

/// A package: one publisher key, any number of releases.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageRecord {
    pub name: String,
    /// The publisher's key (`did:key`), pinned by the first release. Every
    /// later release must be signed by it (the `(package, signer)` identity).
    pub signer_id: String,
    /// The keys that signed it before, oldest first, each handed over to the next by its own
    /// signature (`HandOverPackage`). A pinned instance follows the chain; the first signer is
    /// the one before `signer_id`'s predecessor's. Left out when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previous_signers: Vec<String>,
    /// How many handovers the package has had, the generation the next one signs. Never
    /// lowered, so trimming `previous_signers` cannot make an old statement valid again.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub handovers: u64,
    /// The organization that governs the package after a handover, until it binds the current
    /// key; never read from the bindings of earlier keys, which their holders can still change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub governing_org: Option<OrgId>,
    /// The key that signed each release a handover left behind, by version: a release
    /// not listed is signed by `signer_id`. Left out when none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub version_signers: BTreeMap<String, String>,
    /// Who installed the first release; may uninstall releases.
    pub owner: AccountId,
    pub versions: BTreeMap<String, PackageVersion>,
}

/// What a compute method declares it may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MethodCaps {
    pub fuel: u64,
    pub memory_mib: u32,
    pub wall_secs: u32,
}

/// One app a release references in its signed manifest (`BundleManifest::uses`), as the
/// system state keeps it: what judges the secrets a deployment offering the release may hold
/// for the apps it uses ([`SystemState::used_releases`]). Unknown fields are read past, so a
/// later release may add to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseUse {
    /// The referenced package.
    pub package: String,
    /// The semver requirement its releases meet (`^0.1`).
    pub range: String,
    /// The release the app was built against (`calimero.lock`), inside `range`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The methods of the package this release calls as the person its run serves
    /// (`BundleUse::methods`); `None` in a record that did not keep them, whose manifest says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<String>>,
}

impl From<&calimero_bundle::BundleUse> for ReleaseUse {
    fn from(u: &calimero_bundle::BundleUse) -> Self {
        Self {
            package: u.package.clone(),
            range: u.range.clone(),
            version: u.version.clone(),
            methods: Some(u.methods.clone()),
        }
    }
}

/// Whether the release an app runs lists a method of another app's package as called as the
/// person its run serves ([`SystemState::declaration`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Declaration {
    Listed,
    Unlisted,
    /// The release's record did not keep its methods: only its manifest says.
    Unrecorded,
}

/// One release of a package, as its signed manifest describes it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageVersion {
    pub version: String,
    /// `hex(SHA-256)` of the `.mpk`: what a node that fetches it checks first.
    pub mpk: String,
    pub mpk_size: u64,
    pub source: BundleSource,
    /// Service name (`""` for a single-service bundle) -> the WASM's bundle hash.
    pub services: BTreeMap<String, String>,
    /// Which components the release has. `ComputeOnly`: `services` is empty and `compute`
    /// holds the single-service bundle's component under `""`.
    #[serde(default, skip_serializing_if = "Components::is_app")]
    pub components: Components,
    /// Service name -> its compute component's bundle hash, for the services that ship one.
    /// Never a service: no app runs it, and only job nodes do.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub compute: BTreeMap<String, String>,
    /// The caps of each compute method of its own compute component, read off its ABI at install.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub compute_methods: BTreeMap<String, MethodCaps>,
    /// Each part's WASM size by bundle hash, which is what it counts against the bundle quota.
    /// Absent in releases from before: every part then counts the whole `.mpk`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub part_sizes: BTreeMap<String, u64>,
    /// The manifest's display metadata (name, description, icon, ...).
    #[serde(default)]
    pub metadata: Value,
    /// URL prefixes the app may call out to (the manifest's signed `outbound`).
    #[serde(default)]
    pub outbound: Vec<String>,
    /// The credentials the release binds (`BundleManifest::secrets`): the node attaches
    /// each to its host's requests, in its header or body field, and no other. Empty for a
    /// release that binds none, whose requests carry no secret. Its shape changed in
    /// 1.0.0-rc.36 (one host and one place, from a list of hosts), a hard cutover: an
    /// `InstallPackage` an earlier release recorded is not read.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, calimero_bundle::BundleSecret>,
    /// The apps the release references (`BundleManifest::uses`), by reference name: a
    /// deployment offering it may hold the secrets their releases declare
    /// ([`SystemState::deployment_uses_declare`]). Left out when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub uses: BTreeMap<String, ReleaseUse>,
    pub installed_by: AccountId,
    pub installed_at: u64,
    /// Who installed this same release again after `installed_by` (an
    /// account, or [`OPERATOR`]): it is theirs to see and use too
    /// ([`SystemState::sees_release`]). Absent in records from before, and
    /// left out when empty, so such a record reads and writes as it did.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub installers: BTreeSet<AccountId>,
    /// Who upgrades the instances running this release, from its signed
    /// manifest ([`UpgradeAuthority`]); left out when `owner`.
    #[serde(default, skip_serializing_if = "UpgradeAuthority::is_owner")]
    pub upgrades: UpgradeAuthority,
    /// Where an instance of it may move, from its signed manifest
    /// ([`calimero_bundle::Lineage`]); left out when `free`.
    #[serde(default, skip_serializing_if = "calimero_bundle::Lineage::is_free")]
    pub lineage: calimero_bundle::Lineage,
    /// The origins its served page may also connect to, from its signed manifest
    /// (`frontend.connect`), so every node's update check counts them; left out when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frontend_connect: Vec<String>,
    /// The pages of its served frontend other websites may frame, from its signed manifest
    /// (`frontend.embed`), so every node's update check counts them; left out when empty.
    /// An older node drops it, so an install carrying any is
    /// [`Feature::EmbedPages`](cluster_version::Feature::EmbedPages)
    /// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frontend_embed: Vec<String>,
    /// Its signed manifest declares `bytes.egress`: its views may stream bytes to callers
    /// outside the owner and the organization's members, once the owner turns that on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bytes_egress: bool,
    /// The oldest runtime its signed manifest says it runs on
    /// (`minRuntimeVersion`), kept so placement and the reports judge it
    /// without the `.mpk` (`calimero_node::runtime`). Absent in releases recorded
    /// before, and dropped by a node on an earlier release: then it is read
    /// from the `.mpk` where it decides something (`Node::min_runtime_of`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_runtime_version: Option<String>,
    /// Which organization an instance of it is created in, from its signed manifest
    /// (`instanceOrg`, [`calimero_bundle::InstanceOrg`]). Absent where the manifest names
    /// none, whose mode the API then reads from its `.mpk` (`api::apps::instance_org_of`).
    /// Left out when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_org: Option<calimero_bundle::InstanceOrg>,
    /// Whether an instance of it takes guests, from its signed manifest (`guests`,
    /// [`calimero_bundle::GuestPolicy`]). Absent where the manifest names none, whose
    /// switch the API reads from its `.mpk` (`Node::release_guests`) and apply takes as
    /// `forbidden`. Left out when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guests: Option<calimero_bundle::GuestPolicy>,
    /// Public or private, as the registry served it (an upload is private); absent where
    /// it was not said ([`SystemState::sees_release`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    /// The organizations it was installed for, one more with each install for another.
    /// Left out when empty.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub orgs: BTreeSet<OrgId>,
}

impl PackageVersion {
    /// Its metadata as [`PackageRecord::tenant_view`] keeps it.
    pub(crate) fn tenant_metadata(&self) -> Value {
        let name = self.metadata.get("name");
        name.map_or(Value::Null, |name| json!({ "name": name }))
    }

    /// Take in the same `release` installed again: who installed it, for which organizations,
    /// and what this record had not kept yet.
    pub(crate) fn install_again(&mut self, release: Self) {
        if !self.installed_by_any(&release.installed_by) {
            let _new = self.installers.insert(release.installed_by);
        }
        for (name, u) in release.uses {
            let kept = self.uses.entry(name).or_insert_with(|| u.clone());
            if kept.methods.is_none() {
                kept.methods = u.methods;
            }
        }
        if self.instance_org.is_none() && release.instance_org.is_some() {
            self.instance_org = release.instance_org;
        }
        if self.guests.is_none() && release.guests.is_some() {
            self.guests = release.guests;
        }
        // The registry serving it to anyone makes it public; nothing makes it private again,
        // and a private install leaves a record from before as it is.
        if release.visibility == Some(Visibility::Public) {
            self.visibility = release.visibility;
        }
        self.orgs.extend(release.orgs);
    }

    /// Service name -> the bundle an app of this release runs: the app component, or the
    /// compute component when that is all the release has.
    #[must_use]
    pub fn app_parts(&self) -> &BTreeMap<String, String> {
        match self.components {
            Components::App => &self.services,
            Components::ComputeOnly => &self.compute,
        }
    }

    /// The release's compute component when it ships one without services.
    #[must_use]
    pub fn own_compute(&self) -> Option<&String> {
        self.compute.get("")
    }

    /// Every WASM the release records under `package`, with the part of the release it is:
    /// each service, then each service's compute component.
    fn parts<'a>(&'a self, package: &'a str) -> impl Iterator<Item = (&'a str, PackageRef)> {
        let at = move |service: &str, compute: bool| PackageRef {
            package: package.to_owned(),
            version: self.version.clone(),
            service: (!service.is_empty()).then(|| service.to_owned()),
            compute,
        };
        let services = self
            .services
            .iter()
            .map(move |(s, h)| (h.as_str(), at(s, false)));
        let computes = self
            .compute
            .iter()
            .map(move |(s, h)| (h.as_str(), at(s, true)));
        services.chain(computes)
    }

    /// What the part `hash` counts against the bundle quota.
    fn part_size(&self, hash: &str) -> u64 {
        self.part_sizes.get(hash).copied().unwrap_or(self.mpk_size)
    }

    /// Whether `who` installed this release, first or again.
    #[must_use]
    pub fn installed_by_any(&self, who: &str) -> bool {
        self.installed_by == who || self.installers.contains(who)
    }

    /// Its kind as a reader is told: a release the operator installed (the catalog) is
    /// everyone's, so public; else as recorded (`None`: recorded before it was kept).
    #[must_use]
    pub fn visibility_shown(&self) -> Option<Visibility> {
        if self.installed_by_any(OPERATOR) {
            return Some(Visibility::Public);
        }
        self.visibility
    }

    /// The accounts that installed it (the operator left out).
    fn installing_accounts(&self) -> impl Iterator<Item = &AccountId> {
        std::iter::once(&self.installed_by)
            .chain(&self.installers)
            .filter(|a| *a != OPERATOR)
    }
}

impl PackageRecord {
    /// A package `owner` installs the first release of, signed by `signer_id`: none recorded yet.
    pub(crate) fn new(name: String, signer_id: String, owner: AccountId) -> Self {
        Self {
            name,
            signer_id,
            previous_signers: Vec::new(),
            governing_org: None,
            handovers: 0,
            version_signers: BTreeMap::new(),
            owner,
            versions: BTreeMap::new(),
        }
    }

    /// What an organization's group keeps of it: each release's display metadata but its name (a
    /// new app team takes it) stays in root, which serves it.
    #[must_use]
    pub fn tenant_view(&self) -> Self {
        let mut view = self.clone();
        for v in view.versions.values_mut() {
            v.metadata = v.tenant_metadata();
        }
        view
    }

    /// Whether a handover left its mark: a count, earlier keys or per-version signers.
    #[must_use]
    pub fn has_handover_state(&self) -> bool {
        self.handovers > 0
            || !self.previous_signers.is_empty()
            || !self.version_signers.is_empty()
            || self.governing_org.is_some()
    }

    /// Hand it to the signing key `to`: every release here keeps the key that signed it.
    pub(crate) fn hand_over(&mut self, to: String) {
        self.handovers = self.generation() + 1;
        let from = std::mem::replace(&mut self.signer_id, to);
        for version in self.versions.keys() {
            let _kept = self
                .version_signers
                .entry(version.clone())
                .or_insert_with(|| from.clone());
        }
        self.previous_signers.push(from);
        if self.previous_signers.len() > packages::MAX_PREVIOUS_SIGNERS {
            let _oldest = self.previous_signers.remove(0);
        }
    }

    /// The generation the next handover signs: never below the keys kept, never lowered.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.handovers.max(self.previous_signers.len() as u64)
    }

    /// The key that signed `version`.
    #[must_use]
    pub fn signer_of(&self, version: &str) -> &str {
        self.version_signers
            .get(version)
            .map_or(self.signer_id.as_str(), String::as_str)
    }

    /// Whether `signer` signs this package now or did before a handover.
    #[must_use]
    pub fn signed_by(&self, signer: &str) -> bool {
        self.signer_id == signer || self.previous_signers.iter().any(|s| s == signer)
    }

    /// The newest release version (semver) that ships exactly `bundle` and `compute` in one
    /// service (a release with only a compute part ships it as both).
    #[must_use]
    pub fn shipping(&self, bundle: &str, compute: Option<&str>) -> Option<String> {
        self.versions
            .values()
            .filter(|v| {
                v.services.keys().chain(v.compute.keys()).any(|name| {
                    let part = v.services.get(name).or(v.compute.get(name));
                    part.map(String::as_str) == Some(bundle)
                        && v.compute.get(name).map(String::as_str) == compute
                })
            })
            .filter_map(|v| {
                semver::Version::parse(&v.version)
                    .ok()
                    .map(|s| (s, &v.version))
            })
            .max_by(|a, b| a.0.cmp(&b.0))
            .map(|(_, v)| v.clone())
    }

    /// Whether `v` keeps the package's upgrade declarations in order: in
    /// version order, `publisher` releases first, then `owner` ones, so a
    /// release never takes upgrades back from owners.
    #[must_use]
    pub fn upgrades_in_order(&self, version: &str, upgrades: UpgradeAuthority) -> bool {
        use std::cmp::Ordering::{Equal, Greater, Less};
        self.versions
            .values()
            .all(|u| match compare_versions(&u.version, version) {
                Less => !(u.upgrades.is_owner() && !upgrades.is_owner()),
                Greater => !(!u.upgrades.is_owner() && upgrades.is_owner()),
                Equal => true,
            })
    }

    /// The highest release by semver (a version that does not parse sorts first).
    #[must_use]
    pub fn latest(&self) -> Option<&PackageVersion> {
        self.latest_where(|_| true)
    }

    /// The highest release by semver among those `keep` holds of.
    pub fn latest_where(&self, keep: impl Fn(&PackageVersion) -> bool) -> Option<&PackageVersion> {
        self.versions
            .values()
            .filter(|v| keep(v))
            .max_by(|a, b| compare_versions(&a.version, &b.version))
    }
}

/// Semver order, falling back to the strings for a version that does not parse.
#[must_use]
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    match (semver::Version::parse(a), semver::Version::parse(b)) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        (Ok(_), Err(_)) => std::cmp::Ordering::Greater,
        (Err(_), Ok(_)) => std::cmp::Ordering::Less,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

/// When a cluster was founded again, and from a backup of when, as anyone may read it in `/health`
/// ([A cluster founded again](https://calimero-network.github.io/core/operate/security/#a-cluster-founded-again)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundedAgain {
    /// Unix seconds, by the founder's clock.
    pub at: u64,
    /// When the system backup or recovery file was written, Unix seconds; its state may be older.
    pub backup_at: u64,
}

/// Make `s`, a system state restored from a backup, that of the cluster
/// founded again on `founders` (`node::restore`, `--restore-from`): the
/// founders are the replica nodes now and every other replica node of the
/// cluster backed up is removed (job nodes, which hold nothing, stay), each
/// app keeps the founders among its replicas and is filled up to `replicas`
/// from them, and every app waits for its own backup
/// ([`crate::types::PendingRestore::AWAITING_BACKUP`]): its group is hosted
/// nowhere until the operator restores it. `founding_id`, newly drawn, tells its logs from those of
/// the cluster backed up, and `founded` says when this is. No session comes back: everyone signs in
/// again. Accounts, organizations, teams, packages, governance and the operator key are kept as
/// they were.
pub fn refound(
    s: &mut SystemState,
    founders: &[NodeRecord],
    replicas: usize,
    founding_id: String,
    founded: FoundedAgain,
) {
    *s.founding_id = Some(founding_id);
    *s.founded_again = Some(founded);
    s.sessions = sessions::Sessions::default();
    let new: BTreeSet<u64> = founders.iter().map(|n| n.id).collect();
    let gone: Vec<u64> = s
        .replica_nodes()
        .filter(|n| !new.contains(&n.id))
        .map(|n| n.id)
        .collect();
    for id in gone {
        let _gone = s.fleet.nodes.remove(&id);
        let _new = s.fleet.removed_nodes.insert(id);
        *s.fleet.node_epoch.entry(id).or_default() += 1;
    }
    for node in founders {
        let _was = s.fleet.removed_nodes.remove(&node.id);
        let _undrained = s.fleet.draining_nodes.remove(&node.id);
        *s.fleet.node_epoch.entry(node.id).or_default() += 1;
        let _prev = s.fleet.nodes.insert(node.id, node.clone());
    }
    // The new fleet forms the tenant and session groups afresh (each tenant is
    // seeded from root's mirror, `SeedTenant`), on voters of its own; root's record that the
    // old fleet formed them would keep it from founding any.
    s.formed_groups.clear();
    s.founding.clear();
    s.group_voters.clear();
    // Each tenant is seeded with this record: a stand-in would become the metadata itself.
    for org in s.orgs.records.values_mut() {
        if tenant_sync::is_stand_in(&org.metadata) {
            org.metadata = Value::Null;
        }
    }
    let fleet: Vec<u64> = s.replica_nodes().map(|n| n.id).collect();
    let want = replicas.min(fleet.len()).max(1);
    for app in s.apps.records.values_mut() {
        app.replicas.retain(|id| fleet.contains(id));
        for id in &fleet {
            if app.replicas.len() >= want {
                break;
            }
            if !app.replicas.contains(id) {
                app.replicas.push(*id);
            }
        }
        app.moving = None;
        app.restore = Some(crate::types::PendingRestore::AWAITING_BACKUP);
    }
}

/// Folds a session group's sessions into root's state `root`, as releases before 1.0.0-rc.50 did
/// when they founded a cluster again: in such a cluster each moves back into its group on its first
/// refresh (`MoveSession`). Tests only.
#[cfg(any(test, feature = "testing"))]
pub fn fold_sessions(root: &mut SystemState, group: &SystemState) {
    root.sessions.fold(&group.sessions);
    root.used_proofs.extend(group.used_proofs.iter());
}

/// The most voters root records for one tenant or session group (`NoteGroupVoters`): placement
/// gives each three (`FAMILY_VOTERS` in `calimero-node`'s placement); a group founded on a larger system
/// group's voters holds more until its leader trims them.
pub const MAX_GROUP_VOTERS: usize = 16;

/// How long a deleted organization still counts against its owner's
/// `maxOrgsPerAccount` (`Orgs::held_deleted`), in seconds: well past
/// the reconcile that drops its tenant group on every node that follows the
/// system group (`Node::prune_deleted_tenants`, every half second or so).
pub const DELETED_ORG_HOLD_SECS: u64 = 60;

/// A deleted organization that still counts against its owner's quota
/// (`Orgs::held_deleted`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldDeletedOrg {
    /// Its owner when it was deleted.
    pub owner: AccountId,
    /// When it was deleted (Unix seconds, the `DeleteOrg`'s time).
    pub at: u64,
}

/// Everything the system group replicates.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemState {
    /// The fleet area's tables ([`Fleet`]): the nodes, their pools and epochs, the price table, the cluster's and each payer's quotas and the operator's key. Flattened: the state reads and writes
    /// as it did when they were its own.
    #[serde(flatten)]
    pub fleet: fleet::Fleet,
    /// The apps area's tables ([`Apps`]): apps, their invites and delegations, the apps moved out and the file bytes counted per app and payer. Flattened: the state reads and writes
    /// as it did when they were its own.
    #[serde(flatten)]
    pub apps: apps::Apps,
    /// The packages area's tables ([`Packages`]): packages, bundles, publishers and package origins. Flattened: the state reads and writes
    /// as it did when they were its own.
    #[serde(flatten)]
    pub packages: packages::Packages,
    /// The accounts area's tables ([`Accounts`]): accounts, their activity, their passkeys'
    /// credentials and API keys. Flattened: the state reads and writes as it did when they
    /// were its own.
    #[serde(flatten)]
    pub accounts: accounts::Accounts,
    /// The recovery area's tables ([`Recovery`]): recovery codes, account recoveries under
    /// way and the recovery disk's backup keys. Flattened: the state reads and writes as it did
    /// when they were its own.
    #[serde(flatten)]
    pub recovery: recovery::Recovery,
    /// The sessions area's tables ([`Sessions`]): refresh tokens, exchanged ones,
    /// revoked sessions. Flattened: the state reads and writes as it did when they were its own.
    #[serde(flatten)]
    pub sessions: sessions::Sessions,
    /// The orgs area's tables ([`Orgs`]): organizations, their invites, the invite directory
    /// and the organizations deleted lately. Flattened: the state reads and writes as it did
    /// when they were its own.
    #[serde(flatten)]
    pub orgs: orgs::Orgs,
    /// The organization whose tenant group holds this state; `None` on root and on a
    /// session group. Not replicated: each machine knows its own shard
    /// (`SystemMachine::role`), and sets it at start and on every restore. On its own
    /// tenant an organization's record is the authority, so a governance command is
    /// judged by it, never by the standing it carries ([`Self::org_judged`]).
    #[serde(skip)]
    pub own_org: Option<OrgId>,
    /// The group store the rows are read from (none: a state held whole in memory). Never
    /// copied: a copy holds what it read ([`rows::Rows`]'s `Clone`).
    #[serde(skip)]
    store: rows::StoreSlot,
    /// Root-owned: the system shard that carries each organization's own state.
    /// An org's tenant group is allocated from `next_group` when the org is
    /// created and dropped when it is deleted, so a tenant's control plane lives
    /// in its own Raft group rather than the single system group. Empty until the
    /// first org is created under sharding; left out of a snapshot while empty, so
    /// state written before sharding reads and writes as it did
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub tenant_groups: TrackedMap<OrgId, u64>,
    /// Root-owned: the next tenant group id to hand out, monotonic across org
    /// deletions so a tenant group id is never reused. Starts from
    /// `shard::TENANT_GROUP_BASE`; left out of a snapshot while unset, so state
    /// written before sharding reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::zero")]
    pub next_tenant_group: Tracked<u64>,
    /// Tenant-owned: the root index this tenant's replica of root's registries
    /// reflects (`SyncTenantRoot`, `tenant_sync`); 0 on root and before sharding.
    #[serde(default, skip_serializing_if = "rows::skip::zero")]
    pub root_through: Tracked<u64>,
    /// Root-owned: for each organization, the index of its tenant group that
    /// root's mirror of its records reflects (`MirrorTenant`, `tenant_sync`).
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub mirrored: TrackedMap<OrgId, u64>,
    /// Root-owned: the system-family groups (tenant and session groups) a node
    /// has initialized (`MarkGroupsFormed`). A group root names here is joined,
    /// never initialized again: a node that starts hosting it before its
    /// members add it would otherwise found a second, empty group under the
    /// same id.
    #[serde(default, skip_serializing_if = "rows::skip::empty_set")]
    pub formed_groups: TrackedSet<u64>,
    /// Root-owned: the voters each system-family group not yet formed is founded with
    /// (`FoundGroup`, the first one logged for a group). Every one of them initializes it
    /// with exactly these, so a founder that is down is replaced without ever founding two
    /// groups of different memberships under one id. Kept once the group is formed, until its
    /// leader records its voters (`group_voters`, `NoteGroupVoters`), so placement counts it
    /// meanwhile (`Feature::FoundingUntilVoters`; below it, dropped once the group is formed).
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub founding: TrackedMap<u64, Vec<u64>>,
    /// Root-owned: the voters each formed system-family group (a tenant or session group) has
    /// now, as its leader last recorded them (`NoteGroupVoters`),
    /// so a node that holds no copy of a group knows whom to ask
    /// ([design](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
    /// Dropped with its tenant's organization.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub group_voters: TrackedMap<u64, Vec<u64>>,
    /// The rules the cluster was deployed with, written once at genesis
    /// (`SystemCmd::Genesis`) and attested with every receipt key. `None` is
    /// state from before governance, which reads as [`Governance::default`].
    #[serde(default)]
    pub governance: Tracked<Option<Governance>>,
    /// The approvals area's tables ([`Approvals`]): the operator's outbound approvals, release deadlines and approved releases. Flattened: the state reads and writes
    /// as it did when they were its own.
    #[serde(flatten)]
    pub approvals: approvals::Approvals,
    /// The proofs decisions were logged with ([`crate::proof`]), each usable
    /// once: a node cannot log a decision again after its maker reversed it.
    #[serde(default)]
    pub used_proofs: Rows<UsedProofRows>,
    /// Sign-ups, sign-ins, refreshes, counters and API key revocations carry
    /// their proofs from genesis on, and a
    /// sign-in's or sign-up's proof is recorded in [`Self::used_proofs`] with the
    /// expiry of the session it opened, which its passkey signed, and forgotten
    /// once that expiry passes.
    ///
    /// The latest time (an entry's own `now`, never a clock) up to which
    /// expired proofs were forgotten: a sign-in whose session expires by
    /// then is refused, since its proof may have been forgotten. 0: none
    /// forgotten yet. Left out when 0.
    #[serde(default, skip_serializing_if = "rows::skip::zero")]
    pub proofs_forgotten_through: Tracked<u64>,
    /// The latest time an operator's decision applied in this group was taken at (Unix seconds,
    /// never past the expiry it was signed with): a statement that expired before it is refused.
    /// Left out when 0.
    #[serde(default, skip_serializing_if = "rows::skip::zero")]
    pub operator_time: Tracked<u64>,
    /// The active cluster version ([`cluster_version`]): the newest core
    /// release every node supports, logged at genesis
    /// ([`cluster_version::GENESIS_CLUSTER_VERSION`]) and raised by the system
    /// leader (`SetClusterVersion`), only ever raised. `None` before genesis.
    /// Left out when `None`, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::none")]
    pub cluster_version: Tracked<Option<String>>,
    /// What tells this founding of the cluster from its others, drawn as it was founded again
    /// from a backup or recovery files ([`refound`]); `None` in a cluster never founded again.
    /// Read from [`cluster_version::Feature::ProvenHistory`] on. Left out when `None`, so state
    /// from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::none")]
    pub founding_id: Tracked<Option<String>>,
    /// The last time the cluster was founded again ([`refound`]); `None` in one never founded again,
    /// or by a release that did not note it. Left out when `None`, as [`Self::founding_id`].
    #[serde(default, skip_serializing_if = "rows::skip::none")]
    pub founded_again: Tracked<Option<FoundedAgain>>,
    /// The deployments area's tables ([`DeploymentTables`]): deployers, the cluster owner, deployments, their secrets and the operator's secrets. Flattened: the state reads and writes
    /// as it did when they were its own.
    #[serde(flatten)]
    pub deployments: deployments::DeploymentTables,
    /// The sign-up area's table ([`SignUps`]): the cluster's sign-up invites. Flattened: the
    /// state reads and writes as it did when it was its own.
    #[serde(flatten)]
    pub sign_up: sign_up::SignUps,
    /// The compute area's tables ([`Compute`]): the compute runs queued or granted and their counters. Flattened: the state reads and writes
    /// as it did when they were its own.
    #[serde(flatten)]
    pub compute: compute::Compute,
}

/// Who holds the key that opens an app's recovery-disk backups: the party
/// that upgrades it ([`SystemState::backup_holder`]); shared with clients,
/// which read the files.
pub use rows::{Rows, Tracked, TrackedMap, TrackedSet};

/// [`Apps::delegations`](crate::system::Apps::delegations): per account, per source app, the target apps and the methods
/// granted on each.
pub type Delegations = BTreeMap<AccountId, BTreeMap<AppId, BTreeMap<AppId, Vec<String>>>>;

/// [`SystemState::used_proofs`]'s table: a proof spent -> when it is forgotten (Unix seconds;
/// `None`: kept for good), indexed by that time, so the expired ones are a range of the index.
pub struct UsedProofRows;
impl rows::Collection for UsedProofRows {
    const NAME: &'static str = "usedProofs";
    type Key = String;
    type Value = Option<u64>;
    const INDEXES: &'static [calimero_collections::table::FieldSet] = &[("expiry", &["expiry"])];
    fn field(value: &Option<u64>, _field: &str) -> KeyPart {
        value.map_or(KeyPart::None, |at| KeyPart::Int(at.into()))
    }
}

/// [`Orgs::records`]'s layout: each organization's record at `("orgs", "m", lead, org)`
/// without its members, their capabilities and their metadata, which are maps of their own
/// under the organization (`("orgMembers", "c", lead, org, "m", account)`, and
/// `orgCapabilities`, `orgMemberMetadata` alike), so a membership change writes the member's
/// rows, not the organization's. `lead` is the organization's hash in the `orgs` family
/// ([`rows::lead`]), so a range of the family is a contiguous range of each.
pub struct OrgRows;

/// The maps an organization's members are kept in, beside its record ([`OrgRows`]).
const ORG_MEMBERS: &str = "orgMembers";
const ORG_CAPABILITIES: &str = "orgCapabilities";
const ORG_MEMBER_METADATA: &str = "orgMemberMetadata";

/// The path of `org`'s map in the map of maps `name`: `(name, "c", lead, encode(org))`.
fn org_map(name: &str, org: &str) -> Vec<KeyPart> {
    use calimero_collections::ToKey;
    vec![
        KeyPart::Str(name.into()),
        KeyPart::Str("c".into()),
        rows::lead(shard::Family::Orgs, org),
        KeyPart::Bytes(calimero_collections::encoding::key::encode(&org.to_key())),
    ]
}

/// Write what changed between `old` and `new` of the map at `path`, key by key.
fn write_changes<V: Serialize + PartialEq>(
    store: &mut rows::Store,
    path: &[KeyPart],
    what: &str,
    old: Option<&BTreeMap<AccountId, V>>,
    new: Option<&BTreeMap<AccountId, V>>,
) {
    let empty = BTreeMap::new();
    let (old, new) = (old.unwrap_or(&empty), new.unwrap_or(&empty));
    let keys: BTreeSet<&AccountId> = old.keys().chain(new.keys()).collect();
    for k in keys {
        let (o, n) = (old.get(k), new.get(k));
        if o != n {
            rows::write_entry(store, path, what, &[KeyPart::Str(k.clone())], o, n);
        }
    }
}

impl rows::Layout<OrgId, Org> for OrgRows {
    fn load(store: &rows::Store, name: &str) -> BTreeMap<OrgId, Org> {
        let led: BTreeMap<(u64, OrgId), Org> =
            rows::load_map(store, &[KeyPart::Str(name.into())], name);
        let mut orgs: BTreeMap<OrgId, Org> =
            led.into_iter().map(|((_, id), org)| (id, org)).collect();
        for (id, org) in &mut orgs {
            org.members = rows::load_map(store, &org_map(ORG_MEMBERS, id), ORG_MEMBERS);
            org.capabilities =
                rows::load_map(store, &org_map(ORG_CAPABILITIES, id), ORG_CAPABILITIES);
            org.member_metadata = rows::load_map(
                store,
                &org_map(ORG_MEMBER_METADATA, id),
                ORG_MEMBER_METADATA,
            );
        }
        orgs
    }

    fn write(store: &mut rows::Store, name: &str, k: &OrgId, old: Option<&Org>, new: Option<&Org>) {
        let head = |o: &Org| Org {
            members: BTreeMap::new(),
            capabilities: BTreeMap::new(),
            member_metadata: BTreeMap::new(),
            ..o.clone()
        };
        let (old_head, new_head) = (old.map(head), new.map(head));
        rows::write_entry(
            store,
            &[KeyPart::Str(name.into())],
            name,
            &rows::owned(shard::Family::Orgs, k),
            old_head.as_ref(),
            new_head.as_ref(),
        );
        write_changes(
            store,
            &org_map(ORG_MEMBERS, k),
            ORG_MEMBERS,
            old.map(|o| &o.members),
            new.map(|o| &o.members),
        );
        write_changes(
            store,
            &org_map(ORG_CAPABILITIES, k),
            ORG_CAPABILITIES,
            old.map(|o| &o.capabilities),
            new.map(|o| &o.capabilities),
        );
        write_changes(
            store,
            &org_map(ORG_MEMBER_METADATA, k),
            ORG_MEMBER_METADATA,
            old.map(|o| &o.member_metadata),
            new.map(|o| &o.member_metadata),
        );
    }
}

/// Calls `$m!` with every small field of [`SystemState`]: each is one row
/// ([`rows`]), keyed by its name.
macro_rules! small_fields {
    ($m:ident) => {
        $m!(
            next_tenant_group,
            root_through,
            governance,
            proofs_forgotten_through,
            operator_time,
            cluster_version,
            founding_id,
            founded_again
        )
    };
}

/// Calls `$m!` with every map field of [`SystemState`] ([`rows::TrackedMap`]).
macro_rules! map_fields {
    ($m:ident) => {
        $m!(tenant_groups, mirrored, founding, group_voters)
    };
}

/// Calls `$m!` with every set field of [`SystemState`] ([`rows::TrackedSet`]).
macro_rules! set_fields {
    ($m:ident) => {
        $m!(formed_groups)
    };
}

/// Calls `$m!` with every table of [`SystemState`] ([`rows::Rows`]).
macro_rules! table_fields {
    ($m:ident) => {
        $m!(used_proofs)
    };
}

/// A copy held whole in memory: it reads no group, so it stays what it was when copied
/// (every row is read into its own store).
impl Clone for SystemState {
    fn clone(&self) -> Self {
        let mut copy = Self::default();
        copy.attach(self.to_store());
        copy.own_org = self.own_org.clone();
        copy
    }
}

/// The state as tables ([`rows`]): read from a group's store, written through the batch of the
/// entry that changes it.
///
/// Spec: [The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)
impl SystemState {
    /// Read `store` from now on: the small fields, maps and sets as it holds them, the tables
    /// from it as they are asked for. Whatever was held before goes.
    pub fn attach(&mut self, store: rows::Store) {
        store.reset();
        macro_rules! load {
            ($($f:ident),*) => { $( self.$f = Tracked::load(&store, stringify!($f)); )* };
        }
        small_fields!(load);
        macro_rules! load_map {
            ($($f:ident),*) => { $( self.$f = TrackedMap::load(&store, stringify!($f)); )* };
        }
        map_fields!(load_map);
        macro_rules! load_set {
            ($($f:ident),*) => { $( self.$f = TrackedSet::load(&store, stringify!($f)); )* };
        }
        set_fields!(load_set);
        macro_rules! attach {
            ($($f:ident),*) => { $( self.$f.attach(store.clone()); )* };
        }
        table_fields!(attach);
        self.accounts.attach(&store);
        self.recovery.attach(&store);
        self.sign_up.attach(&store);
        self.orgs.attach(&store);
        self.fleet.attach(&store);
        self.packages.attach(&store);
        self.apps.attach(&store);
        self.compute.attach(&store);
        self.approvals.attach(&store);
        self.deployments.attach(&store);
        self.sessions.attach(&store);
        self.store = rows::StoreSlot(Some(store));
    }

    /// The store the state reads, if any.
    pub fn store(&self) -> Option<&rows::Store> {
        self.store.0.as_ref()
    }

    /// Hand what the entry applying changed to its batch: each table's rows it wrote, each
    /// map's and set's keys it changed, and each small field it took mutably whose bytes
    /// changed. A state with no store forgets which those were.
    pub fn flush(&mut self, tx: &mut dyn rows::RowWrites) {
        if self.own_org.is_none() {
            self.settle_waiting();
        }
        let mut store = self.store.0.clone().unwrap_or_default();
        macro_rules! flush {
            ($($f:ident),*) => { $( self.$f.flush(stringify!($f), &mut store); )* };
        }
        small_fields!(flush);
        map_fields!(flush);
        set_fields!(flush);
        self.accounts.flush(&mut store);
        self.recovery.flush(&mut store);
        self.sign_up.flush(&mut store);
        self.orgs.flush(&mut store);
        self.fleet.flush(&mut store);
        self.packages.flush(&mut store);
        self.apps.flush(&mut store);
        self.compute.flush(&mut store);
        self.approvals.flush(&mut store);
        self.deployments.flush(&mut store);
        self.sessions.flush(&mut store);
        if self.store.0.is_none() {
            return;
        }
        if let Some(fault) = store.take_fault() {
            tx.fail(&format_args!("the system state does not write: {fault}"));
        }
        store.flush(tx);
    }

    /// The batch committed: the store lets go of what it held for it.
    pub fn committed(&mut self) {
        if let Some(store) = &self.store.0 {
            store.committed();
        }
    }

    /// Every row of the state, in a store of its own.
    fn to_store(&self) -> rows::Store {
        let mut out = rows::Store::default();
        macro_rules! write {
            ($($f:ident),*) => { $( self.$f.write(stringify!($f), &mut out); )* };
        }
        small_fields!(write);
        macro_rules! write_all {
            ($($f:ident),*) => { $( self.$f.write_all(stringify!($f), &mut out); )* };
        }
        map_fields!(write_all);
        set_fields!(write_all);
        macro_rules! copy {
            ($($f:ident),*) => { $( self.$f.copy_rows(&out); )* };
        }
        table_fields!(copy);
        self.accounts.write(&mut out);
        self.recovery.write(&mut out);
        self.sign_up.write(&mut out);
        self.orgs.write(&mut out);
        self.fleet.write(&mut out);
        self.packages.write(&mut out);
        self.apps.write(&mut out);
        self.compute.write(&mut out);
        self.approvals.write(&mut out);
        self.deployments.write(&mut out);
        self.sessions.write(&mut out);
        out
    }

    /// Every row of the state as a store holds it, `(key, value)`: what seeds a group with a
    /// state read whole ([`Self::from_rows`] reads them back).
    ///
    /// # Errors
    /// A value that does not encode.
    pub fn to_rows(&self) -> eyre::Result<rows::RowPairs> {
        let out = self.to_store();
        if let Some(fault) = out.take_fault() {
            eyre::bail!("the system state does not encode: {fault}");
        }
        Ok(out.all_rows())
    }

    /// A state held whole in memory from its rows (a snapshot's or a backup's), in any order.
    ///
    /// # Errors
    /// A row that does not decode.
    pub fn from_rows<'r>(
        rows: impl IntoIterator<Item = (&'r [u8], &'r [u8])>,
    ) -> eyre::Result<Self> {
        let store = rows::Store::default();
        for (key, value) in rows {
            store.put_raw(key, value);
        }
        let mut s = Self::default();
        s.attach(store.clone());
        if let Some(fault) = store.take_fault() {
            eyre::bail!("the system state does not read: {fault}");
        }
        Ok(s)
    }
}

pub use calimero_primitives::governance::BackupHolder;

/// A holder's backup key: the X25519 public key (hex) the recovery disk
/// encrypts its backups to. The private half never reaches a node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupKey {
    pub holder: BackupHolder,
    pub public_key: String,
    /// Unix seconds: the command's own time.
    pub set_at: u64,
    /// The account that set it, or [`OPERATOR`].
    pub set_by: AccountId,
}

/// What a holder's recovery files carry of the system state beside its
/// apps' own: enough to bring them back on a cluster founded from nothing
/// ([`SystemState::holder_slice`]). Never another holder's apps, and of the
/// accounts only what signing in takes.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HolderSlice {
    pub holder: BackupHolder,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<Org>,
    pub accounts: Vec<SliceAccount>,
    pub apps: BTreeMap<AppId, AppRecord>,
    /// The bundles those apps run, and the releases that ship them.
    pub bundles: BTreeMap<String, BundleRecord>,
    pub packages: BTreeMap<String, PackageRecord>,
}

/// An account as a [`HolderSlice`] carries it: who it is and the passkeys it
/// signs in with, nothing it holds elsewhere.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SliceAccount {
    pub account_id: AccountId,
    pub name: String,
    pub created_at: u64,
    pub passkeys: Vec<Credential>,
    /// The account's [`Account::passkey_sites`]. Absent: a slice
    /// written before they were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passkey_sites: Option<BTreeMap<String, String>>,
}

/// One app an `ImportHolder` brings back: the replicas its new group gets
/// (the seed first) and the recovery file it is restored from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedApp {
    pub app_id: AppId,
    pub replicas: Vec<u64>,
    pub source: crate::types::RestoreSource,
}

/// What the operator's signature on an `ImportHolder` states: the holder,
/// the slice file's hash and each app's file and hash.
#[must_use]
pub fn import_holder_args(
    holder: &BackupHolder,
    slice_sha256: &str,
    apps: &[ImportedApp],
) -> Value {
    json!({
        "holder": holder.key(),
        "slice": slice_sha256,
        "apps": apps
            .iter()
            .map(|a| json!({ "app": a.app_id, "file": a.source.name, "sha256": a.source.sha256 }))
            .collect::<Vec<_>>(),
    })
}

/// `ImportHolder` where the operator upgrades apps, or for the operator.
pub const NOT_IMPORTABLE: &str =
    "only an organization's or account's files are imported, where owners upgrade apps";

/// `ImportHolder` of something this cluster holds already.
pub const ALREADY_HERE: &str =
    "this cluster holds that organization, account, app or passkey already";

/// The largest a backup key's hex is: 32 bytes.
pub const BACKUP_KEY_HEX_LEN: usize = 64;

/// A backup key as the log takes it: 64 lowercase hex, not all zeros (an
/// X25519 key that agrees on nothing).
#[must_use]
pub fn backup_key_fits(public_key: &str) -> bool {
    public_key.len() == BACKUP_KEY_HEX_LEN
        && public_key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && public_key.bytes().any(|b| b != b'0')
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A cluster sign-up invite: issued by the operator (its signature) or the
/// cluster's owner (a passkey), it lets `uses_left` people create an account
/// before `expires_at`, whatever the sign-up policy. Where sign-up is
/// `closed` it is the only way in: a pre-authorization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignUpInvite {
    /// Unix seconds; judged against the sign-up's own time.
    pub expires_at: u64,
    pub uses_left: u32,
    /// [`OPERATOR`], or the owner-side account.
    pub created_by: AccountId,
    /// Unix seconds.
    pub created_at: u64,
}

/// An invite presented at sign-up (`CreateAccount::invite`): the token's
/// public key and its key's signature over the new account and the time
/// ([`crate::proof::sign_invite_redeem`]), made by the node the person gave
/// the token to. An organization invite or a cluster sign-up invite.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignUpRedemption {
    pub invite_key: String,
    /// Unix seconds, signed: the invite's expiry is judged against it.
    pub now: u64,
    pub signature: String,
}

/// How the sign-up policy let an account in ([`SystemState::admits`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// No invite, on an `open` cluster.
    Open,
    /// An organization invite: the account joins its organization.
    OrgInvite,
    /// A cluster sign-up invite.
    SignUpInvite,
}

/// How a refusal of a sign-up under the cluster's policy starts
/// ([`Rejection::sign_up`]). Only the wording: the API answers it `403
/// SIGN_UP_REFUSED` for its kind ([`RejectionKind::SignUpRefused`]).
pub const SIGN_UP_PREFIX: &str = "sign-up refused";

/// A refusal: no organization invite is kept under that token. The last use
/// of an invite removes it, as does deleting its organization, so a used-up
/// invite reads the same as one that never existed.
pub const INVITE_GONE: &str = "this invite was used up, revoked or never existed";

/// What `DeleteTeam` answers when its team's subtree holds apps and the
/// command carries no passkey consent over them.
pub const DELETE_TEAM_NEEDS_CONSENT: &str =
    "deleting a team that holds apps needs the deleter's passkey";
/// What `TransferApp` answers to someone who neither owns the app (as a
/// member of its organization, for an organization's app) nor administers
/// its organization.
pub const ONLY_MANAGERS_TRANSFER: &str =
    "only the app's owner, while a member of its organization, or an organization admin may transfer it";
/// A refusal: the organization invite is past its expiry.
pub const INVITE_EXPIRED: &str = "this invite has expired";
/// A refusal: renaming an organization is its owner's or an admin's.
pub const ONLY_ADMINS_RENAME: &str = "only the organization's owner and admins rename it";
/// A refusal: making, changing or dropping an app team, scoping apps, or
/// creating the first instance of a package without one in an organization
/// whose apps have app teams, is installing an app there: an admin's.
/// Refusal of a `DeleteApp` under the whole-unit rule naming a unit's member: it goes with
/// the instance whose release created it.
pub const UNIT_MEMBER: Rejection = Rejection::new(
    RejectionKind::UnitMember,
    "this app is a member of an instance's unit: it is deleted with that instance, not alone",
);
/// Refusal of a `DeleteApp` whose `members` are not the instance's unit as it stands.
pub const UNIT_NOT_AS_NAMED: &str = "the unit's members are not the ones the delete names";

pub const ONLY_ADMINS_INSTALL: &str =
    "only the organization's owner and admins install apps in it and change its app teams";
/// How far up a unit [`SystemState::guest_holder`] walks: a unit nests at most
/// `api::apps::MAX_UNIT_DEPTH` deep, so this leaves room and bounds a cycle.
pub const MAX_UNIT_LINKS_UP: usize = 8;

/// A refusal: the organization turned egress off, so it approves no outbound host
/// until it is on again; the API answers it `409 EGRESS_OFF`.
pub const EGRESS_OFF: Rejection = Rejection::new(
    RejectionKind::EgressOff,
    "egress is off for this organization: turn it on before approving outbound hosts",
);

/// A refusal: the package is one the operator manages
/// ([`Approvals::managed_packages`]), so only the operator approves its outbound prefixes,
/// for every app of it; the API answers it `403 OPERATOR_MANAGED`.
///
/// Spec: [Packages the operator manages](https://calimero-network.github.io/core/protocol/governance/#packages-the-operator-manages)
pub const OPERATOR_MANAGED: Rejection = Rejection::new(
    RejectionKind::OperatorManaged,
    "the cluster's operator manages this package: only it approves its outbound prefixes",
);

/// Who turned egress off for an app ([`SystemState::egress_off`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EgressOff {
    /// Its organization, for every app of it.
    Org,
    /// The instance itself.
    Instance,
}

impl EgressOff {
    /// Who, as a refusal and a page name it.
    #[must_use]
    pub const fn who(self) -> &'static str {
        match self {
            Self::Org => "its organization",
            Self::Instance => "the instance",
        }
    }

    /// Its name on the wire (`offBy`).
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::Org => "organization",
            Self::Instance => "instance",
        }
    }
}

/// An organization's settings, as `SetOrgSettings` changes them and its consent states them
/// (camelCase, a setting left out kept as it is).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrgSettings {
    /// Whether its instances take guests ([`crate::types::Org::allow_guests`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_guests: Option<bool>,
    /// Whether its instances' public links admit visitors
    /// ([`crate::types::Org::allow_public_links`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_public_links: Option<bool>,
    /// Whether other websites may frame its instances' marked pages
    /// ([`crate::types::Org::allow_embedding`]); an older node cannot decode it, so it is
    /// [`Feature::EmbedSites`](cluster_version::Feature::EmbedSites).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_embedding: Option<bool>,
}

impl OrgSettings {
    /// Whether it changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.allow_guests.is_none()
            && self.allow_public_links.is_none()
            && self.allow_embedding.is_none()
    }
}

/// Public links one instance holds at most ([`crate::types::PublicLink`]).
pub const MAX_PUBLIC_LINKS_PER_APP: usize = 16;
/// Public links the cluster holds at most: they are a small field of the system state, held
/// in memory and written whole.
pub const MAX_PUBLIC_LINKS: usize = 10_000;
/// A public link's label, at most this many characters.
pub const MAX_PUBLIC_LINK_LABEL_CHARS: usize = 64;
/// The most calls a minute a public link may give one visitor (its `ratePerMinute`).
pub const MAX_PUBLIC_LINK_RATE: u32 = 600;
/// A public link's `ratePerMinute` when its request names none.
pub const DEFAULT_PUBLIC_LINK_RATE: u32 = 60;
/// The largest `maxBodyBytes` a public link may set: a call's byte body is one segment of
/// 16 MiB at most
/// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
pub const MAX_PUBLIC_LINK_BODY_BYTES: u64 = 16 << 20;
/// A refusal: the instance's organization turned public links off.
pub const PUBLIC_LINKS_OFF: &str = "the instance's organization does not allow public links";
/// A refusal: a public link gone, revoked or never made.
pub const PUBLIC_LINK_GONE: &str = "this public link was revoked or never existed";

/// The arguments a public link's consent states: its key and terms, `maxBodyBytes` only when
/// the link takes bodies, so a link without them states what it always did.
#[must_use]
pub fn public_link_args(link_key: &str, link: &crate::types::PublicLink) -> Value {
    let mut args = json!({
        "linkKey": link_key,
        "label": link.label,
        "expiresAt": link.expires_at,
        "ratePerMinute": link.rate_per_minute,
    });
    if link.max_body_bytes > 0 {
        args["maxBodyBytes"] = link.max_body_bytes.into();
    }
    args
}

/// The arguments the consent of a public link's new body allowance states
/// (`<app> / __set_public_link_bodies`).
#[must_use]
pub fn public_link_bodies_args(link_key: &str, max_body_bytes: u64) -> Value {
    json!({ "linkKey": link_key, "maxBodyBytes": max_body_bytes })
}

/// The arguments an instance invite's consent states: its key and terms, and its scope when
/// it carries one.
#[must_use]
pub fn app_invite_args(invite_key: &str, invite: &crate::types::AppInvite) -> Value {
    let mut args = json!({
        "inviteKey": invite_key,
        "expiresAt": invite.expires_at,
        "uses": invite.uses_left,
    });
    if let Some(scope) = &invite.scope {
        args["scope"] = scope.clone();
    }
    args
}

/// Pending invites one instance holds at most ([`crate::types::AppInvite`]).
pub const MAX_APP_INVITES_PER_APP: usize = 64;
/// Pending instance invites the cluster holds at most: they are a small field of the system
/// state, held in memory and written whole.
pub const MAX_APP_INVITES: usize = 10_000;
/// Uses one instance invite admits at most.
pub const MAX_APP_INVITE_USES: u32 = 1_000;
/// How long an instance invite lasts at most, from when it is made.
pub const MAX_APP_INVITE_TTL_SECS: u64 = 90 * 24 * 3600;
/// A refusal: the instance's release or its organization does not allow guests
/// ([`SystemState::guests_allowed`]).
pub const GUESTS_NOT_ALLOWED: Rejection = Rejection::new(
    RejectionKind::GuestsNotAllowed,
    "this instance takes no guests: its release or its organization does not allow them",
);
/// A refusal: an instance invite gone, used up or never made.
pub const APP_INVITE_GONE: &str = "this invite was used up, revoked or never existed";

/// A refusal: an organization's app is handed only to a member of it.
pub const NEW_OWNER_NOT_A_MEMBER: &str = "the new owner is not a member of the app's organization";
/// A refusal: a standing grant of every app added later ([`Org::all_apps`]),
/// by invite or set on a member, is the owner's or an admin's.
pub const ONLY_ADMINS_ALL_APPS: &str =
    "only the organization's owner and admins give someone every app added later";
/// A refusal: below admin, a team's rows, capabilities and default are set
/// only on a team the actor sees ([`team_grant_refusal`]).
pub const TEAM_NOT_SEEN: Rejection = Rejection::new(
    RejectionKind::TeamNotSeen,
    "below admin, only a team you are in or lead has its rows, capabilities or default set",
);
/// A refusal: an organization invite whose creator could no longer make it.
pub const INVITE_CREATOR_LACKS: Rejection = Rejection::new(
    RejectionKind::InviteCreatorLacks,
    "this invite's creator can no longer give what it grants; ask for a new invite",
);
/// A refusal: capability bits that no capability has.
pub const UNKNOWN_CAPABILITIES: Rejection = Rejection::new(
    RejectionKind::UnknownCapabilities,
    "capabilities name a bit no capability has",
);
/// A refusal: an invite grants no capability its creator does not hold.
pub const CANNOT_GRANT_UNHELD: Rejection = Rejection::new(
    RejectionKind::CannotGrantUnheld,
    "an invite or a team row grants only capabilities its maker holds; only the owner and admins grant any",
);
/// A refusal: the package has an app team in this organization already.
pub const APP_TEAM_EXISTS: &str = "this package has an app team in this organization already";

/// What `LinkApp` answers to someone who does not manage both apps.
pub const ONLY_MANAGERS_LINK: &str = "only who manages both apps attaches one to the other";

/// What `MoveApp` answers to someone who does not manage the app where it is
/// now ([`SystemState::manages_app`]).
pub const ONLY_MANAGERS_MOVE: &str =
    "only the app's owner, while a member of its organization, or an organization admin may move it";
/// What `MoveApp` answers to someone who is not an admin or the owner of the
/// organization the app would move to.
pub const ONLY_ADMINS_MOVE_IN: &str =
    "only an admin or the owner of the target organization may move an app into it";
/// What `MoveApp` answers when the app's access is a team other than its
/// package's app team: that team's leads, read-only rows and capabilities are
/// grants of the organization it is in, which the target's admins never saw.
pub const MOVE_NEEDS_APP_TEAM: &str = "the app's access is a team other than its package's app team; give it organization or app-team access first";
/// What `MoveApp` answers when the app's owner would not be a member of the
/// target organization: an organization's app is owned by one of its members.
pub const MOVE_OWNER_NOT_IN_TARGET: &str = "the app's owner is not a member of the target organization; invite them, transfer the app to a member, or bring the members along";
/// What `MoveApp` answers when the target approves none of the releases that
/// hold the app now: its replicas would be sent none of its data.
pub const MOVE_RELEASES_DISJOINT: &str =
    "the target organization approves none of the releases that hold this app; approve one first";

/// How many cluster sign-up invites a cluster keeps at once.
pub const MAX_SIGN_UP_INVITES: usize = 10_000;

/// How many accounts one cluster sign-up invite may create.
pub const MAX_SIGN_UP_INVITE_USES: u32 = 10_000;

/// What a cluster sign-up invite's issuer signs (`cluster /
/// __create_sign_up_invite / ...`): its public key and its terms.
#[must_use]
pub fn sign_up_invite_args(invite_key: &str, invite: &SignUpInvite) -> Value {
    json!({
        "inviteKey": invite_key,
        "uses": invite.uses_left,
        "expiresAt": invite.expires_at,
    })
}

/// An owner's list of the apps it offers on this cluster. Customers create
/// instances from its offers ([`AppRecord::deployment`]); whoever
/// [acts for](SystemState::acts_for) its owner changes it, each with their
/// own passkey.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Deployment {
    pub id: String,
    /// Shown to customers ("acme-labs").
    pub name: String,
    /// An account, or an organization whose org-wide `MANAGE_PACKAGE`
    /// holders manage it.
    pub owner: Deployer,
    /// App name -> the release it offers.
    pub apps: BTreeMap<String, Offer>,
    pub created_by: AccountId,
    pub created_at: u64,
    /// An offer to hand it to another owner, waiting for that owner's acceptance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<PendingTransfer>,
    /// Its last hand-over: its customers' next update sheet names the new owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transferred: Option<Transferred>,
    /// Who may sign up through it, and how many (`SetDeploymentSignUp`). Absent until its
    /// managers set one, and the record reads and writes as before: under the `deployments`
    /// policy it then takes no sign-ups (a deployment opts in), under any other the
    /// cluster's policy alone judges a sign-up through it ([`SystemState::admits_through`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_up: Option<DeploymentSignUp>,
}

/// Who may create an account through a deployment ([`DeploymentSignUp::policy`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeploymentSignUpPolicy {
    /// Anyone, within its allowance and its total.
    #[default]
    Open,
    /// No one: only accounts that exist already use it.
    None,
}

/// A deployment's sign-up setting: who may sign up through it, how many a minute in the cluster and
/// how many in all, judged where `CreateAccount` applies. Spec: [Sign-up through a deployment](https://calimero-network.github.io/core/protocol/governance/#sign-up-through-a-deployment)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeploymentSignUp {
    pub policy: DeploymentSignUpPolicy,
    /// Accounts a minute through it, for the whole cluster whatever its node count.
    pub per_minute: u32,
    /// Accounts ever made through it.
    pub total: u64,
}

/// What a manager's setting takes for the allowance and total it leaves out (`PUT
/// /deployments/{id}/sign-up`). A deployment that never set one has no setting, not these.
impl Default for DeploymentSignUp {
    fn default() -> Self {
        Self {
            policy: DeploymentSignUpPolicy::Open,
            per_minute: DEFAULT_DEPLOYMENT_SIGN_UPS_PER_MINUTE,
            total: DEFAULT_DEPLOYMENT_SIGN_UP_TOTAL,
        }
    }
}

/// The [`DeploymentSignUp::per_minute`] a manager's setting takes when it names none.
pub const DEFAULT_DEPLOYMENT_SIGN_UPS_PER_MINUTE: u32 = 10;
/// The most [`DeploymentSignUp::per_minute`] a deployment sets.
pub const MAX_DEPLOYMENT_SIGN_UPS_PER_MINUTE: u32 = 600;
/// The [`DeploymentSignUp::total`] a manager's setting takes when it names none.
pub const DEFAULT_DEPLOYMENT_SIGN_UP_TOTAL: u64 = 10_000;

/// The accounts made through one deployment ([`sign_up::SignUps::deployments`]): in all, and in the
/// minute (Unix seconds / 60) its allowance is counted in now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentSignUps {
    pub total: u64,
    pub minute: u64,
    pub in_minute: u32,
}

/// A deployment offered to `to` ([`SystemCmd::OfferDeployment`]), accepted before
/// [`TRANSFER_TTL_SECS`] after `offered_at`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingTransfer {
    pub to: Deployer,
    pub offered_by: AccountId,
    pub offered_at: u64,
}

impl PendingTransfer {
    /// Whether it may still be accepted at `at`, the accepting command's own time.
    #[must_use]
    pub const fn live(&self, at: u64) -> bool {
        at <= self.offered_at.saturating_add(TRANSFER_TTL_SECS)
    }
}

/// Whom a deployment came from, and when it changed hands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transferred {
    pub from: Deployer,
    pub at: u64,
}

/// One app a deployment offers: the release new instances of it run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Offer {
    pub package: String,
    pub version: String,
    pub added_by: AccountId,
    pub added_at: u64,
}

/// How many deployments one owner keeps.
pub const MAX_DEPLOYMENTS_PER_OWNER: usize = 16;

/// How long an offer of a deployment to another owner waits for its acceptance: 7 days.
pub const TRANSFER_TTL_SECS: u64 = 7 * 24 * 60 * 60;

/// Why a second offer of a deployment is refused while one waits.
pub const TRANSFER_PENDING: Rejection = Rejection::new(
    RejectionKind::TransferPending,
    "this deployment is offered to another owner already; cancel that offer first",
);

/// Why an acceptance is refused past [`TRANSFER_TTL_SECS`].
pub const TRANSFER_LAPSED: Rejection = Rejection::new(
    RejectionKind::TransferLapsed,
    "the offer of this deployment lapsed; ask its owner to offer it again",
);

/// Why an acceptance or a cancel finds nothing to act on.
pub const NO_TRANSFER: Rejection = Rejection::new(
    RejectionKind::NoTransfer,
    "this deployment is not offered to that owner",
);

/// Why a manager who is not its organization's owner or an admin may not offer a deployment
/// to another owner ([`SystemState::hands_over`]).
pub const NOT_HANDING_OVER: Rejection =
    Rejection::new(RejectionKind::NotHandingOver, "an organization's deployment is offered to another owner by the organization's owner or an admin");

/// Why an acceptance is refused while the receiver may not use a release the deployment
/// offers: the offer would stop serving its customers ([`SystemState::offer_serves`]).
pub const OFFERS_NOT_USABLE: Rejection = Rejection::new(
    RejectionKind::OffersNotUsable,
    "the receiver may not use every release this deployment offers; install them for it first",
);

/// Why an acceptance is refused once whoever offered the deployment may no longer hand it
/// over (removed, their role lowered, or the organization recovered by another owner).
pub const TRANSFER_STALE: Rejection = Rejection::new(
    RejectionKind::TransferStale,
    "whoever offered this deployment may no longer hand it over; ask its owner to offer it again",
);

/// How many deployments a cluster keeps.
pub const MAX_DEPLOYMENTS: usize = 10_000;

/// How many apps one deployment offers.
pub const MAX_APPS_PER_DEPLOYMENT: usize = 64;

/// The longest deployment name, in characters, and the longest app name or
/// deployment id, in bytes.
pub const MAX_DEPLOYMENT_NAME_CHARS: usize = 64;

/// How many secret values one deployment keeps
/// ([`DeploymentTables::deployment_secrets`](crate::system::DeploymentTables::deployment_secrets)), each at most
/// [`crate::secrets::MAX_SECRET_VALUE_BYTES`]: as many as one release declares
/// ([`calimero_bundle::MAX_SECRETS`]).
pub const MAX_SECRETS_PER_DEPLOYMENT: usize = calimero_bundle::MAX_SECRETS;

/// How many deployment secret values a cluster keeps in all: they are one small field of
/// the system state, held in memory and written whole, so they stay under 16 MiB together.
pub const MAX_DEPLOYMENT_SECRETS: usize = 4096;

/// Why a deployment's secret is refused: no release it offers declares the name, nor (for
/// an entry judged by `SetDeploymentSecret::used`) one an offered release references.
pub const UNDECLARED_SECRET: Rejection =
    Rejection::new(RejectionKind::UndeclaredSecret, "no release this deployment offers, or one they use, declares that secret; offer one that does first");

/// The names of a secret a deployment reaches ([`SystemState::deployment_declarers`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecretDeclarers {
    /// The deployment's apps whose offered release declares it, or references one that does.
    pub apps: BTreeSet<String>,
    /// The releases that declare it, as (`package`, `version`).
    pub declared_by: BTreeSet<(String, String)>,
}

/// Why an upgrade of an instance from a deployment is refused: it names a
/// release other than the one the deployment offers for the instance's package
/// (`SystemState::within_deployment`).
pub const OUTSIDE_DEPLOYMENT: Rejection =
    Rejection::new(RejectionKind::OutsideDeployment, "an instance from a deployment runs the release its deployment offers: its developer decides which, and its owner accepts it or not");

/// Why a move of a pinned instance (`AppRecord::lineage`) is refused: it names a raw bundle, another
/// package, or a package now signed by another key (`SystemState::within_lineage`).
pub const OUTSIDE_LINEAGE: Rejection = Rejection::new(
    RejectionKind::OutsideLineage,
    "a pinned instance moves only to a release of its own package, signed by its own publisher",
);

/// Why a move of a pinned instance to an older release, or one whose version is not semver, is
/// refused (`SystemState::within_lineage`).
pub const LINEAGE_OLDER_RELEASE: Rejection = Rejection::new(
    RejectionKind::LineageOlderRelease,
    "a pinned instance never moves to an older release",
);

/// Why clearing a deployment's secret is refused: it holds no value of it.
pub const NO_DEPLOYMENT_SECRET: Rejection = Rejection::new(
    RejectionKind::NotFound,
    "this deployment holds no value of that secret",
);

pub const MAX_OPERATOR_SECRETS: usize = 16; // secrets the cluster operator keeps
pub const MAX_OPERATOR_SECRET_SCOPE: usize = 16; // packages, signers or hosts one secret names
pub const MAX_OPERATOR_SECRET_HOST_BYTES: usize = 253; // a DNS name's longest
pub const MAX_OPERATOR_SECRET_GRANTS: usize = 4096; // instances and organizations one secret names
pub const TYPED_ID_CHARS: usize = 22; // an app or organization id: 16 random bytes, base64url

/// Why a change of the operator's secrets is refused: its signature names another version
/// than the next, so another change landed since it was signed.
pub const OPERATOR_SECRET_VERSION: Rejection = Rejection::new(
    RejectionKind::OperatorSecretVersion,
    "the operator's secrets changed since this was signed: sign it again",
);

/// Why clearing an operator secret is refused: the cluster holds none of that name.
pub const NO_OPERATOR_SECRET: Rejection = Rejection::new(
    RejectionKind::NotFound,
    "the operator holds no secret of that name",
);

/// A deployment's id: derived from the nonce its creator's consent signed,
/// so the consent binds it and no node picks another (32 lowercase hex
/// characters: URL- and command-line-safe).
#[must_use]
pub fn deployment_id(nonce: &str) -> String {
    let digest = calimero_identity::sha256(format!("calimero.deployment.v1\0{nonce}").as_bytes());
    hex::encode(&digest[..16])
}

/// Whether `c` is a character a name or label must not hold: a control character, or one
/// that is invisible or reorders the text around it (`General_Category=Cf`: bidi controls such
/// as U+202E, zero-width characters, the soft hyphen, tag characters), so a name that reads as
/// another's, or reverses what follows it, is refused.
#[must_use]
pub fn hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

/// A deployment's name: what customers see, one line of at most
/// [`MAX_DEPLOYMENT_NAME_CHARS`] characters.
///
/// # Errors
/// Empty, too long, padded or holding a control or invisible character ([`hidden_char`]).
pub fn deployment_name_fits(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty()
        || name.trim() != name
        || name.chars().count() > MAX_DEPLOYMENT_NAME_CHARS
        || name.chars().any(hidden_char)
    {
        return Err("a deployment's name is 1 to 64 characters on one line");
    }
    Ok(())
}

/// The longest organization name, in characters.
pub const MAX_ORG_NAME_CHARS: usize = 64;

/// An organization's name, as it is created ([`SystemCmd::CreateOrg`]) and
/// renamed ([`SystemCmd::RenameOrg`]): what its members and invitees read,
/// one line of at most [`MAX_ORG_NAME_CHARS`] characters.
///
/// # Errors
/// Empty, too long, padded or holding a control character.
pub fn org_name_fits(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty()
        || name.trim() != name
        || name.chars().count() > MAX_ORG_NAME_CHARS
        || name.chars().any(hidden_char)
    {
        return Err("an organization's name is 1 to 64 characters on one line");
    }
    Ok(())
}

/// An app's name in a deployment, or a deployment's id: a path segment
/// (`/deployments/{id}/apps/{app}`, `/d/{id}/`), so ASCII letters, digits,
/// `.`, `_` and `-`, starting with a letter or digit, at most
/// [`MAX_DEPLOYMENT_NAME_CHARS`] bytes.
///
/// # Errors
/// Anything else.
pub fn deployment_segment_fits(s: &str) -> Result<(), &'static str> {
    let fits = !s.is_empty()
        && s.len() <= MAX_DEPLOYMENT_NAME_CHARS
        && s.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !fits {
        return Err("an app name is 1 to 64 letters, digits, '.', '_' or '-', starting with a letter or digit");
    }
    Ok(())
}

pub use calimero_primitives::governance::{Authority, Deployers, Deployments, Governance, SignUp};

/// An account, or an organization, as a deployer or the cluster's owner.
/// Its JSON names the kind: `{"account":"<id>"}`, `{"org":"<id>"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Deployer {
    Account(AccountId),
    Org(OrgId),
}

impl Deployer {
    /// Its key in [`DeploymentTables::deployers`](crate::system::DeploymentTables::deployers).
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Account(a) => format!("account:{a}"),
            Self::Org(o) => format!("org:{o}"),
        }
    }

    /// The deployer [`Self::key`] names.
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        if let Some(a) = key.strip_prefix("account:") {
            return Some(Self::Account(a.to_owned()));
        }
        key.strip_prefix("org:").map(|o| Self::Org(o.to_owned()))
    }
}

/// The cluster operator's value of a secret ([`DeploymentTables::operator_secrets`](crate::system::DeploymentTables::operator_secrets)): sent only for
/// a release of one of `packages` signed by one of `signers`, to one of `hosts`, by an
/// instance `grants` names or one of an organization it names. Its `Debug` never shows the
/// value.
///
/// Spec: [The cluster operator's secrets](https://calimero-network.github.io/core/protocol/secrets/#the-cluster-operators-secrets)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorSecret {
    pub value: crate::secrets::SecretValue,
    /// The first 16 hex digits of the value's SHA-256, to tell values apart.
    pub fingerprint: String,
    /// Unix seconds.
    pub set_at: u64,
    pub packages: BTreeSet<String>,
    pub signers: BTreeSet<String>,
    pub hosts: BTreeSet<String>,
    /// Empty: no instance gets it.
    #[serde(default)]
    pub grants: BTreeSet<Grantee>,
    /// What each grantee's runs may spend with it in a UTC month; empty: no ceiling, and
    /// left out then, so a secret set before reads and writes as it did.
    #[serde(default, skip_serializing_if = "SecretLimits::is_empty")]
    pub limits: SecretLimits,
}

/// Whom an operator secret is granted to: one instance, every instance of an
/// organization, or every instance created from a deployment (its unit's members
/// included). Its JSON is `app:<id>`, `org:<id>` or `deployment:<id>`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Grantee {
    App(AppId),
    Org(OrgId),
    /// Gated by [`cluster_version::Feature::DeploymentGrants`].
    ///
    /// Spec: [The cluster operator's secrets](https://calimero-network.github.io/core/protocol/secrets/#the-cluster-operators-secrets)
    Deployment(String),
}

impl Grantee {
    /// Whether it names an id shaped as this cluster mints them: [`TYPED_ID_CHARS`]
    /// base64url characters, not starting with `-`, for an instance or an organization; 32
    /// lowercase hex digits ([`deployment_id`]) for a deployment.
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        match self {
            Self::App(id) | Self::Org(id) => {
                id.len() == TYPED_ID_CHARS
                    && !id.starts_with('-')
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            }
            Self::Deployment(id) => {
                id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            }
        }
    }
}

impl From<Grantee> for String {
    fn from(g: Grantee) -> Self {
        match g {
            Grantee::App(a) => format!("app:{a}"),
            Grantee::Org(o) => format!("org:{o}"),
            Grantee::Deployment(d) => format!("deployment:{d}"),
        }
    }
}

impl TryFrom<String> for Grantee {
    type Error = &'static str;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        if let Some(a) = s.strip_prefix("app:") {
            return Ok(Self::App(a.to_owned()));
        }
        if let Some(d) = s.strip_prefix("deployment:") {
            return Ok(Self::Deployment(d.to_owned()));
        }
        s.strip_prefix("org:")
            .map(|o| Self::Org(o.to_owned()))
            .ok_or("a grantee is `app:<id>`, `org:<id>` or `deployment:<id>`")
    }
}

/// A grant to install apps where deployments are granted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployerGrant {
    /// When it ends (Unix seconds, judged against an install's own time);
    /// `None`: it does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// When it was granted (Unix seconds).
    pub granted_at: u64,
    /// Who granted it: [`OPERATOR`], or the owner-side account.
    pub granted_by: AccountId,
}

impl DeployerGrant {
    /// Whether it still lets its holder install at `now`.
    #[must_use]
    pub fn live(&self, now: u64) -> bool {
        self.until.is_none_or(|until| now < until)
    }
}

/// Why an organization without a recovery key may not own a deployment, nor remove its key
/// while it owns one ([`SystemState::keeps_recoverable`]); the API answers it `409
/// RECOVERY_KEY_REQUIRED` (`node::rejected`).
pub const RECOVERY_KEY_REQUIRED: Rejection = Rejection::new(
    RejectionKind::RecoveryKeyRequired,
    "an organization that owns a deployment holds a recovery key, so a lost passkey never locks the deployment: set one first, and rotate it rather than remove it",
);

/// What an install is refused with where deployments are granted and the
/// installer holds no live grant; the API answers it `403
/// DEPLOY_NOT_GRANTED` (`node::rejected`).
pub const NOT_A_DEPLOYER: Rejection =
    Rejection::new(RejectionKind::DeployNotGranted, "This cluster only lets Calimero Cloud deployers install apps; ask the cluster's owner or operator for a deployer grant.");

// Refusals more than one area answers. Each is `400 REJECTED`, the kind the
// bare message it names was answered with; the message is what a client reads.

/// A refusal: the command names an app the directory does not hold.
pub const NO_SUCH_APP: Rejection = Rejection::new(RejectionKind::Rejected, "no such app");
/// A refusal: the command names a deployment that does not exist.
pub const NO_SUCH_DEPLOYMENT: Rejection =
    Rejection::new(RejectionKind::Rejected, "no such deployment");
/// A refusal: the command names an organization that does not exist.
pub const NO_SUCH_ORG: Rejection = Rejection::new(RejectionKind::Rejected, "no such organization");
/// A refusal: the command names a package that is not installed.
pub const NO_SUCH_PACKAGE: Rejection = Rejection::new(RejectionKind::Rejected, "no such package");
/// A refusal: the command names a team its organization does not have.
pub const NO_SUCH_TEAM: Rejection = Rejection::new(RejectionKind::Rejected, "no such team");
/// A refusal: the command names an account that does not exist.
pub const UNKNOWN_ACCOUNT: Rejection = Rejection::new(RejectionKind::Rejected, "unknown account");
/// A refusal: an organization of that id exists already.
pub const ORG_EXISTS: Rejection = Rejection::new(RejectionKind::Rejected, "organization exists");
/// A refusal: a consent states another change than the command makes.
pub const CONSENT_FOR_ANOTHER_CHANGE: Rejection =
    Rejection::new(RejectionKind::Rejected, "the consent is for another change");
/// A refusal: an invite of that key exists already.
pub const INVITE_EXISTS: Rejection = Rejection::new(RejectionKind::Rejected, "invite exists");
/// A refusal: an invite's redemption was spent before.
pub const REDEMPTION_USED: Rejection =
    Rejection::new(RejectionKind::Rejected, "that redemption was used already");
/// A refusal: a team's rows, or its default capabilities, set by someone who
/// neither manages the team nor holds `MANAGE_MEMBERS` there.
pub const MAY_NOT_MANAGE_TEAM: Rejection =
    Rejection::new(RejectionKind::Rejected, "not allowed to manage this team");
/// A refusal: a passkey of that credential id is registered already.
pub const CREDENTIAL_REGISTERED: Rejection =
    Rejection::new(RejectionKind::Rejected, "credential already registered");
/// A refusal: a refresh token of that id was issued already.
pub const REFRESH_ISSUED: Rejection =
    Rejection::new(RejectionKind::Rejected, "refresh token already issued");
/// A refusal: the command needs the cluster's governance, which genesis writes.
pub const NO_GOVERNANCE: Rejection =
    Rejection::new(RejectionKind::Rejected, "the cluster has no governance yet");
/// A refusal: a release is installed for an organization its installer is not a member of,
/// or an account installs a private release for none.
pub const NOT_AN_ORG_MEMBER: &str =
    "an account installs a private release for an organization it is a member of";

/// How many deployer grants a cluster keeps.
pub const MAX_DEPLOYERS: usize = 10_000;

/// Whose release approvals a change is to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ReleaseScope {
    Org {
        org: OrgId,
    },
    /// Every app, by the operator: only where the deployment gave it this
    /// decision ([`Governance`]).
    Cluster,
}

/// How a refusal of new work past a release deadline starts
/// ([`Stall::rejection`]). Only the wording: the API answers it `409
/// RELEASE_DEADLINE` for its kind ([`RejectionKind::ReleaseDeadline`]).
pub const DEADLINE_PREFIX: &str = "new work stopped";

/// How many releases may carry a deadline at once.
pub const MAX_RELEASE_DEADLINES: usize = 64;

/// How many packages the operator may manage at once ([`Approvals::managed_packages`]).
pub const MAX_MANAGED_PACKAGES: usize = 64;

/// The longest release version a deadline names.
pub const MAX_RELEASE_VERSION_BYTES: usize = 64;

/// Why a scope (an organization, or an account's own apps) may start no new
/// work: the newest release whose deadline has passed and that the scope has
/// not approved (nor anything newer), and that deadline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stall {
    pub release: String,
    /// Unix seconds.
    pub after: u64,
}

impl Stall {
    /// The refusal ([`RejectionKind::ReleaseDeadline`]), naming the release
    /// to approve and its deadline.
    #[must_use]
    pub fn rejection(&self) -> Rejection {
        Rejection::with(RejectionKind::ReleaseDeadline, self.message())
    }

    /// The refusal's message.
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "{DEADLINE_PREFIX}: approve mero-tee release {} (its deadline, {}, has passed); \
             apps already running keep running",
            self.release,
            rfc3339(self.after)
        )
    }
}

/// Unix seconds as RFC 3339 (UTC), or the number itself past what that writes.
#[must_use]
pub fn rfc3339(secs: u64) -> String {
    i64::try_from(secs)
        .ok()
        .and_then(|s| time::OffsetDateTime::from_unix_timestamp(s).ok())
        .and_then(|t| {
            t.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| secs.to_string())
}

#[cfg(test)]
mod time_format_tests {
    /// The strings chrono wrote before the node moved to `time` (RUSTSEC-2026-0543): the API
    /// keeps answering them byte for byte.
    #[test]
    fn times_read_as_they_did() {
        assert_eq!(super::rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(super::rfc3339(1_763_164_800), "2025-11-15T00:00:00Z");
        assert_eq!(super::rfc3339(1_763_208_245), "2025-11-15T12:04:05Z");
        assert_eq!(super::rfc3339(u64::MAX), u64::MAX.to_string());
    }
}

/// What a package signing key signs to bind it to an organization on a
/// cluster: the cluster's name, the organization, the key itself, and the
/// binding's generation (how many bindings the key has had there), so a
/// signature binds one organization once and is never replayed, on this
/// cluster or another, after the key moved on.
#[must_use]
pub fn publisher_binding_message(
    cluster: &str,
    org: &str,
    signer_id: &str,
    generation: u64,
) -> Vec<u8> {
    format!("calimero-publisher-binding/v1\n{cluster}\n{org}\n{signer_id}\n{generation}")
        .into_bytes()
}

/// What a package's current signing key signs to hand the package to `to`: the cluster's name,
/// the package, both keys and the handover's generation (how many the package has had), so a
/// statement hands one package over once, on this cluster only, and is never replayed after
/// the package moved on.
#[must_use]
pub fn package_handover_message(
    cluster: &str,
    package: &str,
    from: &str,
    to: &str,
    generation: u64,
) -> Vec<u8> {
    format!("calimero-package-handover/v1\n{cluster}\n{package}\n{from}\n{to}\n{generation}")
        .into_bytes()
}

/// The longest signer id or cluster name a binding names.
pub const MAX_BINDING_FIELD_BYTES: usize = 128;

/// Which organization publishes the packages a signing key signs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublisherBinding {
    /// The organization the key is bound to.
    pub org: OrgId,
    /// How many bindings the key has had; the next one signs this number.
    pub generation: u64,
}

/// A package signing key's signature binding it to an organization: the key
/// (base64url of its 32 Ed25519 bytes) and its signature over
/// [`publisher_binding_message`] (base64url of 64 bytes).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublisherProof {
    pub public_key: String,
    pub signature: String,
}

impl PublisherProof {
    /// Whether this is `signer_id`'s key signing `message`.
    #[must_use]
    pub fn proves(&self, signer_id: &str, message: &[u8]) -> bool {
        let (Ok(key), Ok(sig)) = (
            calimero_identity::from_b64url(&self.public_key),
            calimero_identity::from_b64url(&self.signature),
        ) else {
            return false;
        };
        let (Ok(key), Ok(sig)) = (<[u8; 32]>::try_from(key), <[u8; 64]>::try_from(sig)) else {
            return false;
        };
        if calimero_bundle::derive_signer_id_did_key(&key) != signer_id {
            return false;
        }
        let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&key) else {
            return false;
        };
        key.verify_strict(message, &ed25519_dalek::Signature::from_bytes(&sig))
            .is_ok()
    }
}

/// `addr` as the same node's other spellings share it: scheme and host
/// lowercased, the default port dropped, trailing slashes trimmed.
#[must_use]
pub fn normalize_addr(addr: &str) -> String {
    match url::Url::parse(addr) {
        Ok(u) if u.origin().is_tuple() => format!(
            "{}{}",
            u.origin().ascii_serialization(),
            u.path().trim_end_matches('/')
        ),
        _ => addr.trim_end_matches('/').to_ascii_lowercase(),
    }
}

impl SystemState {
    /// The nodes that hold apps and the cluster key: every site that picks nodes for the
    /// cluster's own work goes through this, never `nodes` directly.
    pub fn replica_nodes(&self) -> impl Iterator<Item = &NodeRecord> {
        self.fleet
            .nodes
            .values()
            .filter(|n| n.role == NodeRole::Replica)
    }

    /// The replica nodes that are not being drained for their removal.
    pub fn staying_nodes(&self) -> impl Iterator<Item = u64> + '_ {
        self.replica_nodes()
            .map(|n| n.id)
            .filter(|id| !self.fleet.draining_nodes.contains(id))
    }

    /// The replica node `id`, if it is one.
    #[must_use]
    pub fn replica_node(&self, id: &u64) -> Option<&NodeRecord> {
        self.fleet
            .nodes
            .get(id)
            .filter(|n| n.role == NodeRole::Replica)
    }

    /// The nodes that only run compute.
    pub fn job_nodes(&self) -> impl Iterator<Item = &NodeRecord> {
        self.fleet
            .nodes
            .values()
            .filter(|n| n.role == NodeRole::Job)
    }

    /// The owner of the deployment `app` was created from, once the feature is logged: who
    /// pays its per-payer quotas.
    fn paying_owner(&self, app: &AppRecord) -> Option<&Deployer> {
        let d = app.deployment.as_ref()?;
        self.cluster_brings(cluster_version::Feature::DeploymentQuotaPayer)
            .then(|| self.deployments.records.get(d).map(|d| &d.owner))
            .flatten()
    }

    /// Who `app` counts against for the per-payer quotas: its deployment's owner when
    /// the feature is logged, else its organization ([`crate::usage::app_org`]).
    #[must_use]
    pub fn quota_payer(&self, app: &AppRecord) -> String {
        self.paying_owner(app)
            .map_or_else(|| crate::usage::app_org(app), crate::usage::deployer_payer)
    }

    /// The organization whose own limits cap `app` inside its payer's pool: its own, for an
    /// instance of a deployment whose owner pays.
    #[must_use]
    pub fn customer_of(&self, app: &AppRecord) -> Option<String> {
        self.paying_owner(app).map(|_| crate::usage::app_org(app))
    }

    /// The scope of `app`'s files that has the least room: its payer's pool, or its customer's
    /// share of it. `(key in payer_file_bytes, bytes held, bytes allowed)`.
    #[must_use]
    pub fn file_room(&self, app: &AppRecord) -> (String, u64, u64) {
        let payer = self.quota_payer(app);
        let pool = (self.file_bytes(&payer), self.payer_quotas(&payer).2);
        let share = self.customer_of(app).map(|c| {
            let key = crate::usage::share_key(&payer, &c);
            (key.clone(), self.file_bytes(&key), self.own_quotas(&c).2)
        });
        let room = |(_, used, quota): &(String, u64, u64)| quota.saturating_sub(*used);
        let pool = (payer, pool.0, pool.1);
        match share {
            Some(share) if room(&share) < room(&pool) => share,
            _ => pool,
        }
    }

    /// The `payer_file_bytes` keys `app`'s files count under: its payer's, and its customer's
    /// share of it.
    pub fn share_keys(&self, app: &AppRecord) -> Vec<String> {
        let payer = self.quota_payer(app);
        let share = self
            .customer_of(app)
            .map(|c| crate::usage::share_key(&payer, &c));
        std::iter::once(payer).chain(share).collect()
    }

    /// Counts the compute runs of `app_id` against its `quota_payer`, and grants what that frees.
    fn repay_slots(&mut self, app_id: &str) {
        if self.set_slot_payers(app_id) {
            self.grant_runs();
        }
    }

    /// Sets the payer of `app_id`'s run slots to its `quota_payer`: whether it has any.
    fn set_slot_payers(&mut self, app_id: &str) -> bool {
        let Some(payer) = self.apps.records.get(app_id).map(|a| self.quota_payer(a)) else {
            return false;
        };
        let Some(slots) = self.compute.runs.get_mut(app_id) else {
            return false;
        };
        for slot in slots.values_mut() {
            slot.payer.clone_from(&payer);
        }
        true
    }

    /// The members of each developer's pool once the feature is logged: its customers' organizations,
    /// and itself when it keeps apps of its own. Read from the apps, never stored.
    fn developer_pools(&self) -> DeveloperPools {
        let mut pools: DeveloperPools = BTreeMap::new();
        let mut direct = BTreeSet::new();
        for app in self.apps.records.values() {
            if let Some(owner) = self.paying_owner(app) {
                let _new = pools
                    .entry(crate::usage::deployer_payer(owner))
                    .or_default()
                    .insert(crate::usage::app_org(app));
            } else if app.deployment.is_none() {
                let _new = direct.insert(crate::usage::app_org(app));
            }
        }
        for (developer, members) in &mut pools {
            if direct.contains(developer) {
                let _new = members.insert(developer.clone());
            }
        }
        pools
    }

    /// The sum of the own limits ([`Self::own_quotas`]) of `members`.
    fn sum_of_limits(&self, members: &BTreeSet<String>) -> (u32, u64, u64) {
        members.iter().map(|m| self.own_quotas(m)).fold(
            (0_u32, 0_u64, 0_u64),
            |(runs, fuel, bytes), (r, f, b)| {
                (
                    runs.saturating_add(r),
                    fuel.saturating_add(f),
                    bytes.saturating_add(b),
                )
            },
        )
    }

    /// Counts every app's file bytes and compute runs against `quota_payer` again, after
    /// something that moves it (the feature turning on, a deployment changing hands).
    fn requota(&mut self) {
        let mut sums = BTreeMap::new();
        for (id, bytes) in self.apps.app_file_bytes.iter() {
            if let Some(app) = self.apps.records.get(id) {
                for key in self.share_keys(app) {
                    let total: &mut u64 = sums.entry(key).or_default();
                    *total = total.saturating_add(*bytes);
                }
            }
        }
        let _old = self.apps.payer_file_bytes.replace(sums);
        let apps: Vec<AppId> = self.compute.runs.keys().cloned().collect();
        for id in &apps {
            let _had = self.set_slot_payers(id);
        }
        self.grant_runs();
    }

    /// The organizations `account` may own: its payer override, else `maxOrgsPerAccount`.
    #[must_use]
    pub fn max_orgs_of(&self, account: &str) -> u32 {
        self.fleet
            .org_quotas
            .get(&format!("account:{account}"))
            .and_then(|q| q.max_orgs)
            .unwrap_or(self.fleet.quotas.max_orgs_per_account)
    }

    /// The `(runs, fuel, file bytes)` `payer` ([`Self::quota_payer`]) may hold; a developer's pool is its
    /// override where it has one, else the sum of its customers' own limits.
    #[must_use]
    pub fn payer_quotas(&self, payer: &str) -> (u32, u64, u64) {
        self.quotas_with(self.developer_pool(payer).as_ref(), payer)
    }

    /// [`Self::developer_pools`] for one payer alone: only a payer that owns a deployment reads the apps,
    /// so other payers' quotas cost no pass over every app.
    fn developer_pool(&self, payer: &str) -> Option<BTreeSet<String>> {
        if !self.cluster_brings(cluster_version::Feature::DeploymentQuotaPayer) {
            return None;
        }
        let owned: BTreeSet<&str> = self
            .deployments
            .records
            .values()
            .filter(|d| crate::usage::deployer_payer(&d.owner) == payer)
            .map(|d| d.id.as_str())
            .collect();
        if owned.is_empty() {
            return None;
        }
        let mut members = BTreeSet::new();
        let mut direct = false;
        for app in self.apps.records.values() {
            match app.deployment.as_deref() {
                Some(d) if owned.contains(d) => {
                    let _new = members.insert(crate::usage::app_org(app));
                }
                None => direct = direct || crate::usage::app_org(app) == payer,
                Some(_) => {}
            }
        }
        if members.is_empty() {
            return None;
        }
        if direct {
            let _new = members.insert(payer.to_owned());
        }
        Some(members)
    }

    /// [`Self::payer_quotas`] with the developers' pools read once, for a pass judging many payers: a
    /// developer's limit is its override where it has one, else the sum of its pool's own limits.
    fn quotas_in(&self, pools: &DeveloperPools, payer: &str) -> (u32, u64, u64) {
        self.quotas_with(pools.get(payer), payer)
    }

    /// [`Self::quotas_in`] given `payer`'s pool members (`None`: it is no developer).
    fn quotas_with(&self, members: Option<&BTreeSet<String>>, payer: &str) -> (u32, u64, u64) {
        let Some(members) = members else {
            return self.own_quotas(payer);
        };
        let (runs, fuel, bytes) = self.sum_of_limits(members);
        let set = self.fleet.org_quotas.get(payer);
        (
            set.and_then(|o| o.max_concurrent_runs).unwrap_or(runs),
            set.and_then(|o| o.compute_fuel).unwrap_or(fuel),
            set.and_then(|o| o.max_file_bytes).unwrap_or(bytes),
        )
    }

    /// The `(runs, fuel, file bytes)` limits of `org` itself: its override, else the cluster's.
    /// A customer's share of a developer's pool is capped at these.
    #[must_use]
    pub fn own_quotas(&self, org: &str) -> (u32, u64, u64) {
        limits_of(&self.fleet.quotas, &self.fleet.org_quotas, org)
    }

    /// The pool a run of `memory_mib` goes to: "" with no pools, else the smallest that fits.
    #[must_use]
    pub fn pool_for(&self, memory_mib: u32) -> Option<String> {
        pool_for(&self.fleet.pools, memory_mib)
    }

    /// The pool `slot` counts against (a slot from before pools belongs to the default one).
    fn slot_pool<'a>(&self, slot: &'a RunSlot) -> &'a str {
        match (self.fleet.pools.is_empty(), slot.pool.as_str()) {
            (true, _) => "",
            (false, "") => DEFAULT_POOL,
            (false, pool) => pool,
        }
    }

    /// The pool the leader dispatches run `run` of `app` to, as `grant_runs` counts it.
    #[must_use]
    pub fn dispatch_pool(&self, app: &str, run: &str) -> Option<String> {
        self.run_slot(app, run)
            .map(|slot| self.slot_pool(slot).to_owned())
    }

    /// Whether `node` serves `pool`; every job node does on a cluster with no pools.
    #[must_use]
    pub fn node_in_pool(&self, node: &NodeRecord, pool: &str) -> bool {
        self.fleet.pools.is_empty() || Self::node_pool(node) == pool
    }

    fn node_pool(node: &NodeRecord) -> &str {
        if node.pool.is_empty() {
            DEFAULT_POOL
        } else {
            &node.pool
        }
    }

    /// The runs `pool`'s job nodes take at once; a pool the cluster does not define has none.
    #[must_use]
    pub fn pool_capacity(&self, pool: &str) -> usize {
        if self.fleet.pools.is_empty() {
            return self.job_nodes().map(|n| n.slots as usize).sum();
        }
        let Some(config) = self.fleet.pools.get(pool) else {
            return 0;
        };
        self.job_nodes()
            .filter(|n| Self::node_pool(n) == pool)
            .map(|n| n.slots.min(config.runs_per_node) as usize)
            .sum()
    }

    /// Sets the file bytes an app holds, and its payer's total with it.
    fn set_app_file_bytes(&mut self, app_id: &str, now: u64) {
        let Some(app) = self.apps.records.get(app_id) else {
            return;
        };
        let keys = self.share_keys(app);
        let before = self.apps.app_file_bytes.get(app_id).copied().unwrap_or(0);
        for key in keys {
            let total = self.apps.payer_file_bytes.entry(key.clone()).or_default();
            *total = total.saturating_sub(before).saturating_add(now);
            if *total == 0 {
                let _gone = self.apps.payer_file_bytes.remove(&key);
            }
        }
        if now == 0 {
            let _gone = self.apps.app_file_bytes.remove(app_id);
        } else {
            let _prev = self.apps.app_file_bytes.insert(app_id.to_owned(), now);
        }
    }

    /// The members of `app_id`'s unit: the apps its release created with it (its `links`),
    /// and theirs in turn, that still exist; in order. Empty for an app that created none.
    #[must_use]
    pub fn unit_of(&self, app_id: &str) -> Vec<AppId> {
        let mut members = BTreeSet::new();
        let mut next = vec![app_id];
        while let Some(id) = next.pop() {
            let Some(a) = self.apps.records.get(id) else {
                continue;
            };
            for m in a.links.values() {
                if m != app_id && self.apps.records.contains_key(m) && members.insert(m.clone()) {
                    next.push(m);
                }
            }
        }
        members.into_iter().collect()
    }

    /// How many instances are above `app_id` in its unit: 0 for an app no unit holds.
    /// Walks at most [`MAX_UNIT_LINKS_UP`], which bounds a cycle.
    #[must_use]
    pub fn unit_depth(&self, app_id: &str) -> usize {
        let mut depth = 0;
        let mut up = app_id;
        while let Some(parent) = self.unit_parent(up) {
            depth += 1;
            if depth >= MAX_UNIT_LINKS_UP {
                break;
            }
            up = parent;
        }
        depth
    }

    /// The instance whose unit `app_id` is a member of: the app whose `links` name it. For an
    /// app a joint account owns, only one it owns too in the same organization: a unit shares
    /// its guest list, and anyone may make an app that names another.
    #[must_use]
    pub fn unit_parent(&self, app_id: &str) -> Option<&str> {
        let joint = (self.apps.records.get(app_id)).filter(|app| self.is_joint(&app.owner));
        let theirs =
            |a: &AppRecord| joint.is_none_or(|app| a.owner == app.owner && a.org == app.org);
        self.apps
            .records
            .values()
            .find(|a| a.app_id != app_id && a.links.values().any(|l| l == app_id) && theirs(a))
            .map(|a| a.app_id.as_str())
    }

    /// Whether `app_id` is a unit member its instance's release no longer uses under its link's
    /// name (an upgrade made it and failed, or a newer release dropped it): it is deleted alone.
    #[must_use]
    pub fn spare_member(&self, app_id: &str) -> bool {
        let Some(instance) = self
            .unit_parent(app_id)
            .and_then(|p| self.apps.records.get(p))
        else {
            return false;
        };
        let Some(name) = instance
            .links
            .iter()
            .find_map(|(name, m)| (m == app_id).then_some(name))
        else {
            return false;
        };
        let Some(running) = self.running(instance) else {
            return false;
        };
        // Spare only where the logged release shows its `uses`: an uninstalled one is unknown.
        self.packages
            .records
            .get(&running.package)
            .and_then(|p| p.versions.get(&running.version))
            .is_some_and(|v| !v.uses.contains_key(name))
    }

    /// Removes an app, the file bytes counted against its payer and the compute runs it held.
    fn remove_app(&mut self, app_id: &str) {
        self.set_app_file_bytes(app_id, 0);
        let _gone = self.apps.records.remove(app_id);
        // Root would hand an app deleted here to where it went once, not delete it.
        if self.cluster_brings(cluster_version::Feature::WaitingMoves) {
            let _note = self.apps.moved_out.remove(app_id);
        }
        self.apps.differences.retain(|_, r| r.app != app_id);
        let _left = self.apps.earlier_groups.remove(app_id);
        self.forget_app_origins(app_id);
        self.forget_operator_grants(&Grantee::App(app_id.to_owned()));
        // A grant from or to the app goes with it. The accounts and apps that name it are
        // found by reading, so only their rows are written.
        let granting: Vec<AccountId> = self
            .apps
            .delegations
            .iter()
            .filter(|(_, sources)| {
                sources.contains_key(app_id)
                    || sources.values().any(|targets| targets.contains_key(app_id))
            })
            .map(|(account, _)| account.clone())
            .collect();
        for account in granting {
            let Some(sources) = self.apps.delegations.get_mut(&account) else {
                continue;
            };
            let _from = sources.remove(app_id);
            for targets in sources.values_mut() {
                let _to = targets.remove(app_id);
            }
            sources.retain(|_, t| !t.is_empty());
            if sources.is_empty() {
                let _gone = self.apps.delegations.remove(&account);
            }
        }
        // An app attached elsewhere is detached with it; a unit member's link stays, as the
        // record that it was made with the instance.
        let attaching: Vec<AppId> = self
            .apps
            .records
            .iter()
            .filter(|(_, a)| a.attached.values().any(|t| t == app_id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in attaching {
            if let Some(a) = self.apps.records.get_mut(&id) {
                a.attached.retain(|_, t| t != app_id);
            }
        }
        let _ring = self.compute.released_runs.remove(app_id);
        self.apps.app_invites.retain(|_, i| i.app != app_id);
        if self.compute.runs.remove(app_id).is_some() {
            self.grant_runs();
        }
    }

    /// The slot of `run` of `app`.
    #[must_use]
    pub fn run_slot(&self, app: &str, run: &str) -> Option<&RunSlot> {
        self.compute.runs.get(app)?.get(run)
    }

    pub(crate) fn slots(&self) -> impl Iterator<Item = (&String, &RunSlot)> {
        self.compute
            .runs
            .iter()
            .flat_map(|(app, runs)| runs.values().map(move |slot| (app, slot)))
    }

    /// The keys `slot`'s load counts under: its payer, and its customer's share of that pool.
    pub(crate) fn slot_keys(&self, app: &str, slot: &RunSlot) -> Vec<String> {
        let share = self
            .apps
            .records
            .get(app)
            .and_then(|a| self.customer_of(a))
            .map(|c| crate::usage::share_key(&slot.payer, &c));
        std::iter::once(slot.payer.clone()).chain(share).collect()
    }

    /// The `(runs, fuel, file bytes)` limits `slot`'s load is judged against, by key: its
    /// payer's, and its customer's own limits for its share of the pool.
    fn slot_limits(
        &self,
        pools: &DeveloperPools,
        app: &str,
        slot: &RunSlot,
    ) -> Vec<(String, (u32, u64, u64))> {
        let customer = self.apps.records.get(app).and_then(|a| self.customer_of(a));
        let mut limits = vec![(slot.payer.clone(), self.quotas_in(pools, &slot.payer))];
        if let Some(c) = customer {
            let key = crate::usage::share_key(&slot.payer, &c);
            limits.push((key, self.own_quotas(&c)));
        }
        limits
    }

    /// The most fuel one run of `app` may ask: the least of its payer's and its customer's.
    #[must_use]
    pub fn fuel_cap(&self, app: &AppRecord) -> u64 {
        let payer = self.payer_quotas(&self.quota_payer(app)).1;
        self.customer_of(app)
            .map_or(payer, |c| payer.min(self.own_quotas(&c).1))
    }

    /// [`Self::fuel_cap`] with the developers' pools read once.
    fn fuel_cap_in(&self, pools: &DeveloperPools, app: &AppRecord) -> u64 {
        let payer = self.quotas_in(pools, &self.quota_payer(app)).1;
        self.customer_of(app)
            .map_or(payer, |c| payer.min(self.own_quotas(&c).1))
    }

    /// The granted runs each pool holds, and the `(runs, fuel)` each payer holds.
    fn held(&self) -> (BTreeMap<String, usize>, BTreeMap<String, (u32, u64)>) {
        let mut granted_in: BTreeMap<String, usize> = BTreeMap::new();
        let mut load: BTreeMap<String, (u32, u64)> = BTreeMap::new();
        for (app, slot) in self.slots().filter(|(_, s)| s.granted && !s.refused) {
            *granted_in
                .entry(self.slot_pool(slot).to_owned())
                .or_default() += 1;
            for key in self.slot_keys(app, slot) {
                let held = load.entry(key).or_default();
                held.0 += 1;
                held.1 = held.1.saturating_add(slot.fuel);
            }
        }
        (granted_in, load)
    }

    /// What the queue would grant `payer` now: places not granted in each pool, and its quotas
    /// less the runs it holds or waits on.
    #[must_use]
    pub fn queue_room(&self, payer: &str) -> QueueRoom {
        let (granted_in, load) = self.held();
        let (held, mut fuel) = load.get(payer).copied().unwrap_or_default();
        let mut runs = held as usize;
        let waiting = self.compute.runs.values().flat_map(BTreeMap::values);
        for slot in waiting.filter(|s| !s.granted && !s.refused && s.payer == payer) {
            runs += 1;
            fuel = fuel.saturating_add(slot.fuel);
        }
        let names = std::iter::once(String::new())
            .filter(|_| self.fleet.pools.is_empty())
            .chain(self.fleet.pools.keys().cloned());
        let places = names
            .map(|pool| {
                let used = granted_in.get(&pool).copied().unwrap_or(0);
                let free = self.pool_capacity(&pool).saturating_sub(used);
                (pool, free)
            })
            .collect();
        let (max_runs, max_fuel, _) = self.payer_quotas(payer);
        QueueRoom {
            pools: self.fleet.pools.clone(),
            places,
            runs: (max_runs as usize).saturating_sub(runs),
            fuel: max_fuel.saturating_sub(fuel),
        }
    }

    /// Why a run the queue has not granted waits, by the tests `grant_runs` applies: no place in
    /// its pool at all, every place held, its payer at the run quota, then at the fuel quota.
    #[must_use]
    pub fn wait_reason(&self, app: &str, run: &str) -> Option<&'static str> {
        let slot = self
            .run_slot(app, run)
            .filter(|s| !s.granted && !s.refused)?;
        let pool = self.slot_pool(slot);
        let capacity = self.pool_capacity(pool);
        let (granted_in, load) = self.held();
        let limits = self.slot_limits(&self.developer_pools(), app, slot);
        let held = |key: &String| load.get(key).copied().unwrap_or_default();
        if capacity == 0 {
            Some("NO_CAPACITY")
        } else if granted_in.get(pool).copied().unwrap_or(0) >= capacity {
            Some("POOL_FULL")
        } else if limits.iter().any(|(k, l)| held(k).0 >= l.0) {
            Some("PAYER_AT_RUN_QUOTA")
        } else if limits
            .iter()
            .any(|(k, l)| held(k).1.saturating_add(slot.fuel) > l.1)
        {
            Some("PAYER_AT_FUEL_QUOTA")
        } else {
            None
        }
    }

    /// Grants waiting runs up to the job nodes' places, to the payers in turn (longest served
    /// first); a payer at a quota is passed over for the pass. Granted runs stay.
    fn grant_runs(&mut self) {
        let pools = self.developer_pools();
        let over: Vec<(String, String)> = self
            .compute
            .runs
            .iter()
            .flat_map(|(app, runs)| runs.iter().map(move |(run, slot)| (app, run, slot)))
            .filter(|(app, _, slot)| {
                let cap = self.apps.records.get(*app).map_or_else(
                    || self.quotas_in(&pools, &slot.payer).1,
                    |record| self.fuel_cap_in(&pools, record),
                );
                !slot.granted && slot.fuel > cap
            })
            .map(|(app, run, _)| (app.clone(), run.clone()))
            .collect();
        for (app, run) in over {
            if let Some(slot) = self
                .compute
                .runs
                .get_mut(&app)
                .and_then(|r| r.get_mut(&run))
            {
                slot.refused = true;
            }
        }
        let (mut granted_in, mut load) = self.held();
        // Waiting runs by group: a customer's share of a pool, or a payer's own runs.
        let mut waiting: BTreeMap<String, (String, Vec<WaitingRun>)> = BTreeMap::new();
        for (app, runs) in &*self.compute.runs {
            for (run, slot) in runs.iter().filter(|(_, s)| !s.refused && !s.granted) {
                let group = self.slot_keys(app, slot).pop().unwrap_or_default();
                waiting
                    .entry(group)
                    .or_insert_with(|| (slot.payer.clone(), Vec::new()))
                    .1
                    .push((
                        slot.seq,
                        app.clone(),
                        run.clone(),
                        slot.fuel,
                        self.slot_pool(slot).to_owned(),
                    ));
            }
        }
        let mut waiting: BTreeMap<String, (String, VecDeque<_>)> = waiting
            .into_iter()
            .map(|(group, (payer, mut runs))| {
                runs.sort();
                (group, (payer, runs.into()))
            })
            .collect();
        let mut grants = Vec::new();
        let mut passed = BTreeSet::new();
        loop {
            let next = waiting
                .iter()
                .filter(|(group, _)| !passed.contains(*group))
                .filter_map(|(group, (payer, queue))| {
                    let served = self.compute.run_served.get(payer).copied().unwrap_or(0);
                    Some((served, queue.front()?.0, group.clone()))
                })
                .min();
            let Some((_, _, group)) = next else { break };
            let Some((payer, queue)) = waiting.get_mut(&group) else {
                break;
            };
            let payer = payer.clone();
            let Some((_, app, run, fuel, pool)) = queue.pop_front() else {
                break;
            };
            // A full pool stays full for this pass: the run waits, the group's next may go.
            let used = granted_in.entry(pool.clone()).or_default();
            if *used >= self.pool_capacity(&pool) {
                continue;
            }
            let Some(slot) = self.run_slot(&app, &run) else {
                continue;
            };
            let limits = self.slot_limits(&pools, &app, slot);
            let fits = limits.iter().all(|(key, (max_runs, max_fuel, _))| {
                let held = load.get(key).copied().unwrap_or_default();
                held.0 < *max_runs && held.1.saturating_add(fuel) <= *max_fuel
            });
            if fits {
                for (key, _) in limits {
                    let held = load.entry(key).or_default();
                    held.0 += 1;
                    held.1 += fuel;
                }
                *used += 1;
                *self.compute.run_grants += 1;
                let _prev = self
                    .compute
                    .run_served
                    .insert(payer, *self.compute.run_grants);
                grants.push((app, run));
            } else {
                let _new = passed.insert(group);
            }
        }
        for (app, run) in grants {
            if let Some(slot) = self
                .compute
                .runs
                .get_mut(&app)
                .and_then(|r| r.get_mut(&run))
            {
                slot.granted = true;
            }
        }
        let payers: BTreeSet<&String> = self
            .compute
            .runs
            .values()
            .flat_map(BTreeMap::values)
            .map(|slot| &slot.payer)
            .collect();
        self.compute
            .run_served
            .retain(|payer, _| payers.contains(payer));
    }

    /// The file bytes held by the apps `payer` ([`Self::quota_payer`]) counts.
    #[must_use]
    pub fn file_bytes(&self, payer: &str) -> u64 {
        self.apps.payer_file_bytes.get(payer).copied().unwrap_or(0)
    }

    /// The releases approved to hold `app`'s data: its organization's (or its
    /// publisher's, [`Self::approved_for_release`]). Empty means none was ever
    /// recorded, which leaves the app unrestricted.
    #[must_use]
    pub fn approved_releases(&self, app: &AppRecord) -> Option<&BTreeSet<String>> {
        self.approved_for_release(self.governing_release(app), &app.org)
    }

    /// The organization that publishes the package `signer` signs: the one
    /// that proved it holds the key and still exists.
    #[must_use]
    pub fn publisher_of_signer(&self, signer: &str) -> Option<&OrgId> {
        self.packages
            .publishers
            .get(signer)
            .map(|b| &b.org)
            .filter(|o| self.orgs.records.contains_key(o.as_str()))
    }

    /// The organization that governs `package` signed by `signer`: after a handover the one
    /// stored on the package until it binds the current key, else the key's own binding.
    #[must_use]
    pub fn publisher_for_package(&self, package: &str, signer: &str) -> Option<&OrgId> {
        let stored = self
            .packages
            .records
            .get(package)
            .filter(|p| p.signer_id == signer)
            .and_then(|p| p.governing_org.as_ref());
        match stored {
            Some(org) => Some(org),
            None => self.publisher_of_signer(signer),
        }
    }

    /// The generation the next binding of `signer` signs.
    #[must_use]
    pub fn binding_generation(&self, signer: &str) -> u64 {
        self.packages.publishers.get(signer).map_or_else(
            || {
                self.packages
                    .unbound_publishers
                    .get(signer)
                    .copied()
                    .unwrap_or(0)
            },
            |b| b.generation,
        )
    }

    /// Whether `account` holds `APPROVE_RELEASES` in `org`, whoever holds
    /// release approvals: what binding a publisher key takes, since the
    /// binding decides whose approvals cover the key's packages.
    #[must_use]
    pub fn holds_approve_releases(&self, org: &str, account: &str) -> bool {
        self.holds_approve_releases_at(self.orgs.records.get(org), account)
    }

    /// [`Self::holds_approve_releases`] reading the organization from its own
    /// shard (its tenant group when sharded), for the access gate
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    #[must_use]
    pub fn holds_approve_releases_at(&self, org: Option<&Org>, account: &str) -> bool {
        org.is_some_and(|o| {
            o.role(account).is_some_and(|r| r >= OrgRole::Member)
                && o.may(account, None, crate::types::caps::APPROVE_RELEASES)
        })
    }

    /// The organization that publishes `release` (a governing release:
    /// [`Self::governing_release`]); `None` for a raw upload or a package
    /// whose key is bound to no organization.
    #[must_use]
    pub fn publisher_of(&self, release: Option<&PackageRef>) -> Option<&OrgId> {
        let package = self.packages.records.get(&release?.package)?;
        self.publisher_for_package(&package.name, &package.signer_id)
    }

    /// Whether `release` declares `bytes.egress`; a raw upload declares nothing.
    #[must_use]
    pub fn declares_bytes_egress(&self, release: Option<&PackageRef>) -> bool {
        let version = release.and_then(|r| {
            self.packages
                .records
                .get(&r.package)?
                .versions
                .get(&r.version)
        });
        version.is_some_and(|v| v.bytes_egress)
    }

    /// The release whose rules govern an app running `app.bundle`: its
    /// upgrades, its publisher and so its release approvals
    /// ([`Self::governing`]).
    #[must_use]
    pub fn governing_release<'a>(&'a self, app: &'a AppRecord) -> Option<&'a PackageRef> {
        // When it took its bundle: created with it, or upgraded to it since.
        let since = app
            .last_upgrade
            .as_ref()
            .filter(|u| u.ok && u.to == app.bundle)
            .map_or(app.created_at, |u| u.at);
        self.governing(app.release.as_ref(), &app.bundle, since)
    }

    /// The release whose rules govern `bundle`, named as release `release`
    /// and taken at `since`: `release` itself, never merely the first one
    /// recorded as shipping the same WASM. Without one (a raw upload, a
    /// bundle named by hash, a record from before releases were kept), the
    /// release the bundle is recorded from, if it was installed by `since`:
    /// a release installed later does not take over an app running a raw
    /// upload of the same WASM.
    #[must_use]
    pub fn governing<'a>(
        &'a self,
        release: Option<&'a PackageRef>,
        bundle: &str,
        since: u64,
    ) -> Option<&'a PackageRef> {
        if release.is_some() {
            return release;
        }
        let recorded = self
            .packages
            .bundles
            .get(bundle)
            .and_then(|b| b.package.as_ref());
        recorded.filter(|r| {
            self.packages
                .records
                .get(&r.package)
                .and_then(|p| p.versions.get(&r.version))
                .is_some_and(|v| v.installed_at <= since)
        })
    }

    /// The releases approved to hold an app of `org` governed by `release`
    /// ([`Self::governing_release`]): the operator's where it holds release
    /// approvals; else the release's publisher's, for every instance of its
    /// package; else, for a raw upload or an unbound package, the app's own
    /// organization's ([`Self::approved_for`]).
    #[must_use]
    pub fn approved_for_release(
        &self,
        release: Option<&PackageRef>,
        org: &str,
    ) -> Option<&BTreeSet<String>> {
        match self.publisher_of(release) {
            Some(p) if self.governance().releases == Authority::Owner => self.approved_for(p),
            _ => self.approved_for(org),
        }
    }

    /// Whether `who` (an account, or [`OPERATOR`]) may use the release `v`: list it,
    /// install, create, upgrade to or offer it. Everyone, for a release the operator
    /// installed (the cluster's own catalog); the operator, only those. A public release:
    /// everyone. A private one: a member of an organization it was installed for; installed
    /// for none (its installers were in none), its installing accounts. A release
    /// recorded before either (`visibility` absent): whoever installed it, an account
    /// sharing an organization with an installing account, and an account that reaches an
    /// app running one of its services. Anyone else is answered as if it were not installed.
    #[must_use]
    pub fn sees_release(&self, v: &PackageVersion, who: &str) -> bool {
        if v.installed_by_any(OPERATOR) {
            return true;
        }
        if who == OPERATOR {
            return false;
        }
        match v.visibility {
            Some(Visibility::Public) => true,
            Some(Visibility::Private) if v.orgs.is_empty() => v.installed_by_any(who),
            Some(Visibility::Private) => v.orgs.iter().any(|o| self.member_of(o, who)),
            None => {
                v.installed_by_any(who)
                    || v.installing_accounts().any(|installer| {
                        self.orgs
                            .records
                            .values()
                            .any(|o| o.role(installer).is_some() && o.role(who).is_some())
                    })
                    || self.reaches_release(v, who)
            }
        }
    }

    /// Whether `who` may read the facts of the release `v` of `package` (its name and version
    /// where an instance runs it): [`Self::sees_release`], or `who` reaches an app running it
    /// (one that names no release, only when `v` is not recorded private).
    #[must_use]
    pub fn reads_release(&self, package: &str, v: &PackageVersion, who: &str) -> bool {
        self.sees_release(v, who) || self.reads_release_through_an_app(package, v, who)
    }

    /// [`Self::reads_release`] with the organizations the release serves read
    /// from `extra` when it holds them (the cross-shard read convention at
    /// [`Self::member_of`]); the instance branch still reads this state.
    #[must_use]
    pub fn reads_release_with(
        &self,
        package: &str,
        v: &PackageVersion,
        who: &str,
        extra: &BTreeMap<OrgId, Org>,
    ) -> bool {
        self.sees_release_with(v, who, extra) || self.reads_release_through_an_app(package, v, who)
    }

    /// [`Self::newest_read`] judging release visibility with `extra`
    /// ([`Self::reads_release_with`]).
    #[must_use]
    pub fn newest_read_with(
        &self,
        package: &str,
        who: &str,
        frontend: bool,
        extra: &BTreeMap<OrgId, Org>,
    ) -> Option<&PackageVersion> {
        self.packages.records.get(package)?.latest_where(|v| {
            (frontend && v.visibility.is_none()) || self.reads_release_with(package, v, who, extra)
        })
    }

    /// The instance half of [`Self::reads_release`]: `who` reaches an app that
    /// runs this release.
    fn reads_release_through_an_app(&self, package: &str, v: &PackageVersion, who: &str) -> bool {
        who != OPERATOR
            && self.apps.records.values().any(|a| {
                // Releases may share a WASM: an app runs the one its record names, and
                // one naming none is never told a private sibling.
                a.release
                    .as_ref()
                    .map_or(v.visibility != Some(Visibility::Private), |r| {
                        r.package == package && r.version == v.version
                    })
                    && v.app_parts().values().any(|h| *h == a.bundle)
                    && self.may_reach(a, Some(who), self.orgs.records.get(&a.org))
            })
    }

    /// Whether `who` reaches an app running one of `v`'s services.
    fn reaches_release(&self, v: &PackageVersion, who: &str) -> bool {
        self.apps.records.values().any(|a| {
            v.app_parts().values().any(|h| *h == a.bundle)
                && self.may_reach(a, Some(who), self.orgs.records.get(&a.org))
        })
    }

    /// [`Self::sees_release`] for a session bound to the package's frontend (`frontend`):
    /// a release recorded before `visibility` keeps the rule from before, every release of
    /// it; any other, what the account sees.
    #[must_use]
    pub fn sees_release_from(&self, v: &PackageVersion, who: &str, frontend: bool) -> bool {
        (frontend && v.visibility.is_none()) || self.sees_release(v, who)
    }

    // Cross-shard organization reads come in three shapes, by convention, because
    // an organization's membership lives in its own tenant group once the control
    // plane is sharded while this state is the root group's
    // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>):
    //
    //   * a plain method (`member_of`, `sees_release`, `acts_for`, `offer_serves`,
    //     `approves_releases`, `team_apps`, …) reads the organization from **this**
    //     machine's own state — the common case, and the only one `apply` may use;
    //   * its `_with` twin (for a read that spans many organizations, e.g. a
    //     release's serving orgs) takes an `extra: &BTreeMap<OrgId, Org>` of
    //     organizations resolved from their tenant shards, preferring it over this
    //     state (`org_for`); its `_at` twin (for a single organization already
    //     resolved) takes that `Option<&Org>` directly;
    //   * the leader fans the organizations out and fills `extra` (or the one
    //     `Option<&Org>`) before it proposes or answers, in `Node`'s `*_fresh` /
    //     `*_view` helpers (`node.rs`), so `apply` and the twin never read a peer.
    //
    // A gate on a sharded read calls the `_with`/`_at` form through one of those
    // `Node` helpers; a local read calls the plain method.

    /// Whether `who` is a member (or above) of `org`.
    #[must_use]
    pub fn member_of(&self, org: &str, who: &str) -> bool {
        self.orgs
            .records
            .get(org)
            .and_then(|o| o.role(who))
            .is_some_and(|r| r >= OrgRole::Member)
    }

    /// The organization record for `org`, preferring `extra` — organizations the
    /// caller resolved from their own shards (their tenant groups) and passed in
    /// — over this (root) state. Release visibility reads an organization's
    /// membership, which lives in its tenant group once the control plane is
    /// sharded, so the node fans those organizations out and passes them here.
    /// Who acts for an organization is judged by [`Self::org_judged`] instead
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    fn org_for<'a>(&'a self, org: &str, extra: &'a BTreeMap<OrgId, Org>) -> Option<&'a Org> {
        extra.get(org).or_else(|| self.orgs.records.get(org))
    }

    /// [`Self::member_of`] reading the organization from `extra` when it holds it.
    #[must_use]
    pub fn member_of_with(&self, org: &str, who: &str, extra: &BTreeMap<OrgId, Org>) -> bool {
        self.org_for(org, extra)
            .and_then(|o| o.role(who))
            .is_some_and(|r| r >= OrgRole::Member)
    }

    /// [`Self::sees_release`] reading the organizations a private release serves
    /// from `extra` (their tenant groups), for the access gate. The legacy
    /// (`visibility` absent) branch still reads root; genesis-sharded clusters
    /// record visibility on every release.
    #[must_use]
    pub fn sees_release_with(
        &self,
        v: &PackageVersion,
        who: &str,
        extra: &BTreeMap<OrgId, Org>,
    ) -> bool {
        if v.installed_by_any(OPERATOR) {
            return true;
        }
        if who == OPERATOR {
            return false;
        }
        match v.visibility {
            Some(Visibility::Public) => true,
            Some(Visibility::Private) if v.orgs.is_empty() => v.installed_by_any(who),
            Some(Visibility::Private) => v.orgs.iter().any(|o| self.member_of_with(o, who, extra)),
            None => self.sees_release(v, who),
        }
    }

    /// [`Self::sees_release_from`] with the organizations resolved from `extra`.
    #[must_use]
    pub fn sees_release_from_with(
        &self,
        v: &PackageVersion,
        who: &str,
        frontend: bool,
        extra: &BTreeMap<OrgId, Org>,
    ) -> bool {
        (frontend && v.visibility.is_none()) || self.sees_release_with(v, who, extra)
    }

    /// Whether `who` may use one of `package`'s releases ([`Self::package_used`]),
    /// the serving organizations resolved from `extra`.
    #[must_use]
    pub fn package_used_with(
        &self,
        package: &str,
        who: &str,
        frontend: bool,
        extra: &BTreeMap<OrgId, Org>,
    ) -> bool {
        self.packages.records.get(package).is_some_and(|p| {
            p.versions
                .values()
                .any(|v| self.sees_release_from_with(v, who, frontend, extra))
        })
    }

    /// The distinct organizations every release of `package` serves
    /// ([`PackageVersion::orgs`]): the node fans these out through its shards to
    /// build the `extra` map the `*_with` readers take.
    #[must_use]
    pub fn release_serving_orgs(&self, package: &str) -> BTreeSet<OrgId> {
        self.packages
            .records
            .get(package)
            .map_or_else(BTreeSet::new, |p| {
                p.versions
                    .values()
                    .flat_map(|v| v.orgs.iter().cloned())
                    .collect()
            })
    }

    /// The organizations `v` was installed for that `who` is a member of: never another.
    pub fn release_orgs_of<'a>(
        &'a self,
        v: &'a PackageVersion,
        who: &'a str,
    ) -> impl Iterator<Item = &'a crate::types::Org> + 'a {
        v.orgs
            .iter()
            .filter(move |o| self.member_of(o, who))
            .filter_map(|o| self.orgs.records.get(o))
    }

    // The lookups below are how a route reads a release a client names; anything else
    // answers as if it were not installed (`tests/it/release_lookups.rs`).

    /// The releases of `package` that `who` may use ([`Self::sees_release`]); `frontend`: a
    /// session bound to the package's frontend ([`Self::sees_release_from`]).
    pub fn releases_used<'a>(
        &'a self,
        package: &str,
        who: &'a str,
        frontend: bool,
    ) -> impl Iterator<Item = &'a PackageVersion> + 'a {
        self.packages
            .records
            .get(package)
            .into_iter()
            .flat_map(|p| p.versions.values())
            .filter(move |v| self.sees_release_from(v, who, frontend))
    }

    /// `package` if `who` may use one of its releases ([`Self::releases_used`]).
    #[must_use]
    pub fn package_used(&self, package: &str, who: &str, frontend: bool) -> Option<&PackageRecord> {
        let p = self.packages.records.get(package)?;
        p.versions
            .values()
            .any(|v| self.sees_release_from(v, who, frontend))
            .then_some(p)
    }

    /// `package@version` if `who` may use it ([`Self::sees_release`]).
    #[must_use]
    pub fn release_used(&self, package: &str, version: &str, who: &str) -> Option<&PackageVersion> {
        self.packages
            .records
            .get(package)?
            .versions
            .get(version)
            .filter(|v| self.sees_release(v, who))
    }

    /// The newest release of `package` that `who` may use.
    #[must_use]
    pub fn newest_used(&self, package: &str, who: &str) -> Option<&PackageVersion> {
        self.packages
            .records
            .get(package)?
            .latest_where(|v| self.sees_release(v, who))
    }

    /// The newest release of `package` whose facts `who` reads ([`Self::reads_release`]); a
    /// session bound to its frontend (`frontend`) also every release recorded before
    /// `visibility`.
    #[must_use]
    pub fn newest_read(&self, package: &str, who: &str, frontend: bool) -> Option<&PackageVersion> {
        self.packages.records.get(package)?.latest_where(|v| {
            (frontend && v.visibility.is_none()) || self.reads_release(package, v, who)
        })
    }

    /// `to`, for an instance `app` from a deployment, when the move stays on that deployment
    /// ([`Self::within_deployment`]: its offer that still serves, or a unit member's target in
    /// `run`), whether or not its owner may use the release otherwise.
    #[must_use]
    pub fn release_offered_to(
        &self,
        app: &AppRecord,
        to: &PackageRef,
        run: Option<&str>,
    ) -> Option<&PackageVersion> {
        app.deployment.as_ref()?;
        self.within_deployment(app, Some(to), run).ok()?;
        self.packages
            .records
            .get(&to.package)?
            .versions
            .get(&to.version)
    }

    /// Whether a release of a package signed by `signer`, installed by `actor` and private to
    /// `private_for` (`None`: not private), may pin `m` of `module`: one
    /// `actor` may use that is not recorded private, the operator's, its own signer's, or a
    /// private one installed for every organization the installing release is private to, which
    /// must name at least one: the actor's own memberships never widen a release private to none.
    /// One recorded before `visibility` pins only for the operator's install or its own signer.
    #[must_use]
    pub fn may_pin(
        &self,
        module: &PackageRecord,
        m: &PackageVersion,
        actor: &str,
        signer: &str,
        private_for: Option<&BTreeSet<OrgId>>,
    ) -> bool {
        let own = m.installed_by_any(OPERATOR) || module.signer_id == signer;
        self.sees_release(m, actor)
            && match m.visibility {
                Some(Visibility::Public) => true,
                Some(Visibility::Private) => {
                    own || private_for
                        .is_some_and(|orgs| !orgs.is_empty() && orgs.is_subset(&m.orgs))
                }
                None => own,
            }
    }

    /// Whether the release `m` is private to organizations and `who` belongs to one of them, an
    /// organization read from `extra` when it holds it ([`Self::member_of_with`]).
    #[must_use]
    pub fn installed_for_member(
        &self,
        m: &PackageVersion,
        who: &str,
        extra: &BTreeMap<OrgId, Org>,
    ) -> bool {
        who != OPERATOR
            && m.visibility == Some(Visibility::Private)
            && m.orgs.iter().any(|o| self.member_of_with(o, who, extra))
    }

    /// Whether `hash` is a release's compute component, which no app runs.
    #[must_use]
    pub fn is_compute_bundle(&self, hash: &str) -> bool {
        self.packages
            .bundles
            .get(hash)
            .and_then(|b| b.package.as_ref())
            .is_some_and(|at| at.compute)
    }

    /// The components of the release `r` names; an app from a raw upload has an app component.
    #[must_use]
    pub fn components_of(&self, r: Option<&PackageRef>) -> Components {
        r.and_then(|r| {
            self.packages
                .records
                .get(&r.package)?
                .versions
                .get(&r.version)
        })
        .map_or(Components::App, |v| v.components)
    }

    /// Whether `r` names an installed release whose service `r.service` is
    /// `bundle`: what an app recorded as running `r` must run.
    #[must_use]
    pub fn release_ships(&self, r: &PackageRef, bundle: &str) -> bool {
        let service = r.service.as_deref().unwrap_or_default();
        !r.compute
            && self
                .packages
                .records
                .get(&r.package)
                .and_then(|p| p.versions.get(&r.version))
                .and_then(|v| v.app_parts().get(service))
                .is_some_and(|h| h == bundle)
    }

    /// The one release whose service is `bundle`; none when no release ships it
    /// or several do, as releases may share a WASM.
    #[must_use]
    pub fn sole_release_of(&self, bundle: &str) -> Option<PackageRef> {
        let mut found = None;
        for (name, p) in &*self.packages.records {
            for v in p.versions.values() {
                for (service, hash) in v.app_parts() {
                    if hash != bundle {
                        continue;
                    }
                    if found.is_some() {
                        return None;
                    }
                    found = Some(PackageRef {
                        package: name.clone(),
                        version: v.version.clone(),
                        service: (!service.is_empty()).then(|| service.clone()),
                        compute: false,
                    });
                }
            }
        }
        found
    }

    /// The release `app` runs: the one its record names, else, for a record
    /// without it, the only release shipping its bundle ([`Self::sole_release_of`]).
    #[must_use]
    pub fn running_release(&self, app: &AppRecord) -> Option<PackageRef> {
        app.release
            .clone()
            .or_else(|| self.sole_release_of(&app.bundle))
    }

    /// Whether `app` runs a release of `package` ([`Self::running_release`]).
    #[must_use]
    pub fn runs_package(&self, app: &AppRecord, package: &str) -> bool {
        self.running_release(app)
            .is_some_and(|r| r.package == package)
    }

    /// The compute component `bundle` alone names: the one every release `who` sees ships with it,
    /// none if none does, an error if they differ.
    pub fn compute_of(&self, bundle: &str, who: &str) -> Result<Option<String>, &'static str> {
        let shipped: BTreeSet<Option<&String>> = self
            .packages
            .records
            .values()
            .flat_map(|p| p.versions.values())
            .filter(|v| self.sees_release(v, who))
            .flat_map(|v| {
                v.app_parts()
                    .iter()
                    .filter(|(_, main)| *main == bundle)
                    .map(|(service, _)| v.compute.get(service))
            })
            .collect();
        match shipped.len() {
            0 | 1 => Ok(shipped.into_iter().next().flatten().cloned()),
            _ => Err("releases that share this bundle ship different compute components; name the package and version"),
        }
    }

    /// Whether `who` may name the bundle `hash` for an app: it must be
    /// recorded, and if a package release ships it, one such release must be
    /// visible to `who`; the uploader of a raw bundle always names it, while a release's
    /// first installer, recorded as `uploaded_by` too, counts only beside a release recorded
    /// before `visibility`. An uploader is told from an installer by not being one of the
    /// installers of the release the row names.
    #[must_use]
    pub fn sees_bundle(&self, hash: &str, who: &str) -> bool {
        let Some(b) = self.packages.bundles.get(hash) else {
            return false;
        };
        if self.is_compute_bundle(hash) {
            return false;
        }
        let mut shipped = self
            .packages
            .records
            .values()
            .flat_map(|p| p.versions.values())
            .filter(|v| v.app_parts().values().any(|h| h == hash))
            .peekable();
        let uploaded_raw = b.uploaded_by == who
            && !b.package.as_ref().is_some_and(|r| {
                self.packages
                    .records
                    .get(&r.package)
                    .and_then(|p| p.versions.get(&r.version))
                    .is_some_and(|v| v.installed_by_any(who))
            });
        uploaded_raw
            || shipped.peek().is_none()
            || shipped.any(|v| {
                self.sees_release(v, who) || (v.visibility.is_none() && b.uploaded_by == who)
            })
    }

    /// [`Self::approved_releases`] for an app of `org`, before it exists.
    #[must_use]
    pub fn approved_for(&self, org: &str) -> Option<&BTreeSet<String>> {
        if self.governance().releases == Authority::Operator {
            let set = &self.approvals.operator_releases;
            return (!set.is_empty()).then_some(set);
        }
        let set = &self.orgs.records.get(org)?.approved_releases;
        (!set.is_empty()).then_some(set)
    }

    /// What `app`'s organization approved for apps of `package` signed by `signer` to call
    /// out to: the operator's approval where it holds outbound approvals, or where it
    /// manages the package ([`Self::operator_manages`]), whatever the organization approved.
    #[must_use]
    pub fn outbound_approval(
        &self,
        app: &AppRecord,
        (package, signer): (&str, &str),
    ) -> Option<&crate::types::OutboundApproval> {
        if self.operator_approves_outbound(package, signer) {
            return self.approvals.operator_outbound.get(signer);
        }
        self.orgs
            .records
            .get(&app.org)?
            .outbound_approvals
            .get(signer)
    }

    /// Whether the operator's approval, not an organization's, lets apps of `package` signed by
    /// `signer` call out.
    #[must_use]
    pub fn operator_approves_outbound(&self, package: &str, signer: &str) -> bool {
        self.governance().outbound == Authority::Operator || self.operator_manages(package, signer)
    }

    /// Whether the operator manages `package` signed by `signer`
    /// ([`Approvals::managed_packages`]): then only its cluster-wide approval lets the
    /// package's apps call out, in every organization, and no organization approves it.
    ///
    /// Spec: [Packages the operator manages](https://calimero-network.github.io/core/protocol/governance/#packages-the-operator-manages)
    #[must_use]
    pub fn operator_manages(&self, package: &str, signer: &str) -> bool {
        self.approvals
            .managed_packages
            .get(package)
            .is_some_and(|managed| managed == signer)
    }

    /// [`Self::operator_manages`] for `package` as its pinned signer signs it now.
    #[must_use]
    pub fn operator_manages_package(&self, package: &str) -> bool {
        self.signer_of(package)
            .is_some_and(|signer| self.operator_manages(package, signer))
    }

    /// Who turned egress off for `app`, if anyone: its organization
    /// ([`crate::types::Org::egress_off`]) before the instance itself
    /// ([`crate::types::AppRecord::egress_off`]). While it is off no outbound request
    /// leaves the cluster for the app, whatever was approved (`Node::outbound_for`).
    #[must_use]
    pub fn egress_off(&self, app: &AppRecord) -> Option<EgressOff> {
        if self
            .orgs
            .records
            .get(&app.org)
            .is_some_and(|o| o.egress_off)
        {
            return Some(EgressOff::Org);
        }
        app.egress_off.then_some(EgressOff::Instance)
    }

    /// Whether `app` can carry data out of the cluster now: its egress is on
    /// ([`Self::egress_off`]) and its release declares outbound prefixes or bytes egress. An
    /// app with no signed release (a raw bundle) has neither.
    #[must_use]
    pub fn sends_out(&self, app: &AppRecord) -> bool {
        if self.egress_off(app).is_some() {
            return false;
        }
        self.app_release(app)
            .and_then(|r| {
                self.packages
                    .records
                    .get(&r.package)?
                    .versions
                    .get(&r.version)
            })
            .is_some_and(|v| !v.outbound.is_empty() || v.bytes_egress)
    }

    /// The release `app` runs, if installed: the one it records
    /// (`AppRecord::release`), else the one its bundle came out of (as
    /// `Node::release_of_app`).
    fn app_release<'a>(&'a self, app: &'a AppRecord) -> Option<&'a PackageRef> {
        let at = match &app.release {
            Some(at) => at,
            None => self.packages.bundles.get(&app.bundle)?.package.as_ref()?,
        };
        let _installed = self
            .packages
            .records
            .get(&at.package)?
            .versions
            .get(&at.version)?;
        Some(at)
    }

    /// The apps an organization's upgrade run of `package` covers: its apps
    /// (with `team`, that team's, and with `cascade` the teams below it too)
    /// that run a release of `package`.
    #[must_use]
    pub fn org_run_apps(
        &self,
        org: &str,
        package: &str,
        team: Option<&str>,
        cascade: bool,
    ) -> Vec<AppId> {
        let Some(o) = self.orgs.records.get(org) else {
            return Vec::new();
        };
        let teams: Option<Vec<String>> = team.map(|t| {
            if cascade {
                o.subtree(t)
            } else {
                vec![t.to_owned()]
            }
        });
        self.apps
            .records
            .values()
            .filter(|a| a.org == org)
            .filter(|a| match &teams {
                None => true,
                Some(ts) => a.access.teams().into_iter().any(|t| ts.contains(t)),
            })
            .filter(|a| self.app_release(a).is_some_and(|r| r.package == package))
            .map(|a| a.app_id.clone())
            .collect()
    }

    /// The instances a publisher's run of `package` covers: every one running a
    /// release of `package` (`app_release`, as `org_run_apps` and
    /// `run_may_move` judge it) that `account` may upgrade, those of the
    /// organizations it is an owner or admin of.
    #[must_use]
    pub fn published_run_apps(&self, package: &str, account: &str) -> Vec<AppId> {
        self.apps
            .records
            .values()
            .filter(|a| {
                self.app_release(a).is_some_and(|r| r.package == package)
                    && self.may_upgrade(a, account)
            })
            .map(|a| a.app_id.clone())
            .collect()
    }

    /// The apps a new run of `org` covers, from the state and the method its
    /// consent names: a publisher's run every instance of its package the
    /// starter may upgrade, a retry the apps the run it repeats failed on,
    /// any other the organization's apps in its scope ([`Self::org_run_apps`]).
    pub fn upgrade_run_apps(
        &self,
        org: &str,
        run: &crate::types::UpgradeRun,
        consent: &Value,
    ) -> Vec<AppId> {
        self.upgrade_run_apps_with(org, run, consent, None)
    }

    /// [`Self::upgrade_run_apps`], a publisher's run covering `published` when
    /// given (the apps root's mirror found, `SystemCmd::StartUpgradeRun`).
    pub fn upgrade_run_apps_with(
        &self,
        org: &str,
        run: &crate::types::UpgradeRun,
        consent: &Value,
        published: Option<&[AppId]>,
    ) -> Vec<AppId> {
        let st = serde_json::from_value::<crate::proof::Statement>(consent.clone()).ok();
        match st.as_ref().map(|st| st.method.as_str()) {
            Some("__upgrade_unit") => st
                .and_then(|st| {
                    // The instance the consent names, if it runs the run's package, and
                    // those of its linked members the run gives a target.
                    let root = st.args()["app"].as_str()?.to_owned();
                    let a = self.apps.records.get(&root).filter(|a| a.org == org)?;
                    if !self
                        .app_release(a)
                        .is_some_and(|r| r.package == run.package)
                    {
                        return None;
                    }
                    let mut apps = vec![root];
                    apps.extend(
                        a.links
                            .values()
                            .filter(|m| {
                                run.targets.contains_key(*m) && self.apps.records.contains_key(*m)
                            })
                            .cloned(),
                    );
                    Some(apps)
                })
                .unwrap_or_default(),
            Some("__upgrade_published") => published.map_or_else(
                || self.published_run_apps(&run.package, &run.by),
                <[AppId]>::to_vec,
            ),
            Some("__upgrade_org_retry") => st
                .and_then(|st| {
                    let prev = st.args()["run"].as_str().map(str::to_owned)?;
                    let prev = self.orgs.records.get(org)?.upgrade_runs.get(&prev)?;
                    Some(
                        prev.failed
                            .keys()
                            .filter(|a| self.apps.records.contains_key(*a))
                            .cloned()
                            .collect(),
                    )
                })
                .unwrap_or_default(),
            _ => self.org_run_apps(org, &run.package, run.team.as_deref(), run.cascade),
        }
    }

    /// Whether run `r` may move `app` now: an app it names and has not
    /// upgraded or failed yet, still on a release of the run's package, to
    /// the run's version or a newer one.
    ///
    /// # Errors
    /// Why it may not: [`NOT_IN_RUN`], [`RUN_MOVED_APP`], [`RUN_OTHER_PACKAGE`],
    /// [`RUN_OLDER_RELEASE`] or, where nothing else is against it, [`RUN_UNDONE`].
    pub fn run_may_move(
        &self,
        r: &crate::types::UpgradeRun,
        app: &AppRecord,
    ) -> Result<(), &'static str> {
        if !r.apps.contains(&app.app_id) {
            return Err(NOT_IN_RUN);
        }
        if r.done.contains(&app.app_id) || r.failed.contains_key(&app.app_id) {
            return Err(RUN_MOVED_APP);
        }
        let (package, version) = r.target_of(&app.app_id);
        let Some(at) = self.app_release(app).filter(|at| at.package == package) else {
            return Err(RUN_OTHER_PACKAGE);
        };
        if compare_versions(version, &at.version) == std::cmp::Ordering::Less {
            return Err(RUN_OLDER_RELEASE);
        }
        // Last: an entry whose code runs already passes it alone.
        if self.undone_since(Some(&r.run_id), app) {
            return Err(RUN_UNDONE);
        }
        Ok(())
    }

    /// Whether an undo took `app` back since run `run` began, or in the same second: the run then
    /// moves it no more. Only from `Feature::WholeUndos` on.
    #[must_use]
    pub fn undone_since(&self, run: Option<&str>, app: &AppRecord) -> bool {
        let undo = app.last_upgrade.as_ref().and_then(|u| u.last_undo());
        let (Some(undo), Some(run)) = (undo, run) else {
            return false;
        };
        let mut orgs = self.orgs.records.values();
        self.cluster_brings(cluster_version::Feature::WholeUndos)
            && (orgs.find_map(|o| o.upgrade_runs.get(run))).is_some_and(|r| undo.at >= r.started_at)
    }

    /// The rules this cluster was deployed with.
    #[must_use]
    pub fn governance(&self) -> Governance {
        self.governance.clone().unwrap_or_default()
    }

    /// Whether `account` may install apps (packages, raw bundles) at `now`,
    /// the install's own time: anyone where deployments are open; where they
    /// are granted, the operator, an account holding a live grant of its own,
    /// or one holding `MANAGE_PACKAGE` organization-wide in an
    /// organization holding one. Creating instances of a release one sees is
    /// not an install.
    #[must_use]
    pub fn may_deploy(&self, account: &str, now: u64) -> bool {
        self.may_deploy_with(account, now, &BTreeMap::new())
    }

    /// [`Self::may_deploy`] reading each organization that holds a grant from
    /// `extra` when it holds it (the cross-shard read convention at
    /// [`Self::member_of`]).
    #[must_use]
    pub fn may_deploy_with(&self, account: &str, now: u64, extra: &BTreeMap<OrgId, Org>) -> bool {
        if account == OPERATOR || self.governance().deployments == Deployments::Open {
            return true;
        }
        let own = Deployer::Account(account.to_owned()).key();
        if self
            .deployments
            .deployers
            .get(&own)
            .is_some_and(|g| g.live(now))
        {
            return true;
        }
        self.deployments.deployers.iter().any(|(key, g)| {
            g.live(now)
                && matches!(Deployer::from_key(key), Some(Deployer::Org(o)) if self.manages_apps(self.org_judged(&o, extra.get(&o)), account, None))
        })
    }

    /// Whether `account` may create, at `at`, an instance of `release` from no deployment's
    /// offer: whoever [may deploy](Self::may_deploy) then, and anyone for a release the
    /// operator installed. Having installed the release is not enough: a revoked grant ends it.
    #[must_use]
    pub fn creates_outside_offers(
        &self,
        account: &str,
        release: Option<&PackageRef>,
        at: u64,
    ) -> bool {
        self.may_deploy(account, at)
            || release.is_some_and(|r| {
                self.packages
                    .records
                    .get(&r.package)
                    .and_then(|p| p.versions.get(&r.version))
                    .is_some_and(|v| v.installed_by_any(OPERATOR))
            })
    }

    /// Whether `actor` may move `app` to `bundle` (from `release`) at `at`: an instance
    /// from a deployment, or one moving within its package, may; else only into what
    /// `actor` [creates outside offers](Self::creates_outside_offers).
    #[must_use]
    pub fn upgrades_outside_offers(
        &self,
        app: &AppRecord,
        actor: &str,
        release: Option<&PackageRef>,
        bundle: &str,
        at: u64,
    ) -> bool {
        if app.deployment.is_some() {
            return true;
        }
        let from = app
            .release
            .as_ref()
            .map(|r| r.package.as_str())
            .or_else(|| self.package_of(app));
        let to = release.map(|r| r.package.as_str()).or_else(|| {
            let b = self.packages.bundles.get(bundle)?;
            b.package.as_ref().map(|r| r.package.as_str())
        });
        (from.is_some() && from == to) || self.creates_outside_offers(actor, release, at)
    }

    /// The owner that grants deployers: the cluster's owner where governance
    /// says `deployers: owner` and the operator has named it; `None` while
    /// the operator grants them.
    #[must_use]
    pub fn deployers_owner(&self) -> Option<&Deployer> {
        if self.governance().deployers != Deployers::Owner {
            return None;
        }
        self.deployments.cluster_owner.as_ref()
    }

    /// Whether `account` acts for `owner`: it is that account, or holds
    /// `MANAGE_PACKAGE` organization-wide in that organization.
    #[must_use]
    pub fn acts_for(&self, owner: &Deployer, account: &str) -> bool {
        match owner {
            Deployer::Account(a) => a == account,
            Deployer::Org(o) => self.manages_apps_self(o, account, None),
        }
    }

    /// The organizations a root-applied command carries the actor's standing in
    /// (`Org::standing_of`), keyed by each one's own id, as the `extra` map the
    /// `_with` readers take: a standing filed under another organization's key is
    /// never read for it
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    #[must_use]
    pub fn judged_orgs(standings: Vec<Org>) -> BTreeMap<OrgId, Org> {
        standings
            .into_iter()
            .map(|o| (o.org_id.clone(), o))
            .collect()
    }

    /// [`Self::acts_for`] reading the owner organization from `extra` (its tenant
    /// group), for the deployment-serve gate
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    #[must_use]
    pub fn acts_for_with(
        &self,
        owner: &Deployer,
        account: &str,
        extra: &BTreeMap<OrgId, Org>,
    ) -> bool {
        match owner {
            Deployer::Account(a) => a == account,
            Deployer::Org(o) => self.manages_apps(self.org_judged(o, extra.get(o)), account, None),
        }
    }

    /// Whether `owner` itself holds a live deployer grant at `now`, or deployments are open:
    /// what a deployment's receiver needs ([`SystemCmd::AcceptDeployment`]).
    #[must_use]
    pub fn granted(&self, owner: &Deployer, now: u64) -> bool {
        self.governance().deployments == Deployments::Open
            || self
                .deployments
                .deployers
                .get(&owner.key())
                .is_some_and(|g| g.live(now))
    }

    /// Whether `owner` may own a deployment: an organization holds a recovery key, so a
    /// lost passkey never locks its deployments; an account always may.
    #[must_use]
    pub fn keeps_recoverable(&self, owner: &Deployer) -> bool {
        let Deployer::Org(o) = owner else {
            return true;
        };
        self.orgs
            .records
            .get(o)
            .is_some_and(|o| o.recovery.is_some())
    }

    /// Whether `org`'s recovery key may be removed: not while it owns a deployment
    /// ([`Self::keeps_recoverable`]).
    #[must_use]
    pub fn may_remove_recovery(&self, org: &str) -> bool {
        let owner = Deployer::Org(org.to_owned());
        !self.deployments.records.values().any(|d| d.owner == owner)
    }

    /// Whether `app`'s deployment changed hands since a person last saw its owner: since the
    /// instance was created or a person's own upgrade of it applied after a hand-over
    /// (`AppRecord::owner_seen_at`). Times are whole seconds, so the same second counts as after.
    #[must_use]
    pub fn handed_over_unseen(&self, app: &AppRecord) -> bool {
        self.transferred_at(app)
            .is_some_and(|at| at >= app.owner_seen_at.unwrap_or(app.created_at))
    }

    /// When `app`'s deployment last changed hands, if it ever did.
    #[must_use]
    pub fn transferred_at(&self, app: &AppRecord) -> Option<u64> {
        let d = self.deployments.records.get(app.deployment.as_ref()?)?;
        d.transferred.as_ref().map(|t| t.at)
    }

    /// Whether `actor` may hand `owner`'s deployment to another owner: the account itself,
    /// or an owner or admin of the organization (more than managing it, which
    /// `MANAGE_PACKAGE` gives).
    #[must_use]
    pub fn hands_over(&self, owner: &Deployer, actor: &str) -> bool {
        match owner {
            Deployer::Account(a) => a == actor,
            Deployer::Org(o) => self.is_org_admin_self(o, actor),
        }
    }

    /// [`Self::hands_over`] reading the owner organization from `extra` when it
    /// holds it (the cross-shard read convention at [`Self::member_of`]).
    #[must_use]
    pub fn hands_over_with(
        &self,
        owner: &Deployer,
        actor: &str,
        extra: &BTreeMap<OrgId, Org>,
    ) -> bool {
        match owner {
            Deployer::Account(a) => a == actor,
            Deployer::Org(o) => self.is_org_admin(self.org_judged(o, extra.get(o)), actor),
        }
    }

    /// `owner`'s kind (`account` or `org`) and its name, `None` once it is gone.
    #[must_use]
    pub fn deployer_named(&self, owner: &Deployer) -> (&'static str, Option<String>) {
        match owner {
            Deployer::Account(a) => (
                "account",
                self.accounts.records.get(a).map(|a| a.name.clone()),
            ),
            Deployer::Org(o) => ("org", self.orgs.records.get(o).map(|o| o.name.clone())),
        }
    }

    /// Deployment `id` as a customer is shown it: names are not unique, so never its
    /// name alone, but with its id and its owner (`{ id, name, owner: { kind, name } }`),
    /// and, once it changed hands, whom it came from and when (`transferred`).
    #[must_use]
    pub fn deployment_shown(&self, id: &str) -> Option<Value> {
        let d = self.deployments.records.get(id)?;
        let (kind, name) = self.deployer_named(&d.owner);
        let mut shown =
            json!({ "id": d.id, "name": d.name, "owner": { "kind": kind, "name": name } });
        if let Some(t) = &d.transferred {
            let (kind, name) = self.deployer_named(&t.from);
            shown["transferred"] =
                json!({ "from": { "kind": kind, "name": name }, "at": rfc3339(t.at) });
        }
        Some(shown)
    }

    /// [`Self::admits`] for an invite key presented at `now`, by a sign-up through
    /// `deployment` (`None`: through none).
    ///
    /// # Errors
    /// The refusal ([`RejectionKind::SignUpRefused`]).
    pub fn admits_key(
        &self,
        invite: Option<(&str, u64)>,
        deployment: Option<&str>,
    ) -> Result<Admission, Rejection> {
        let admission = match invite {
            None => Admission::Open,
            Some((key, now)) => {
                if let Some(i) = self.sign_up.invites.get(key) {
                    if i.expires_at <= now || i.uses_left == 0 {
                        return Err(Rejection::sign_up("the invite has expired"));
                    }
                    Admission::SignUpInvite
                } else if let Some(i) = self.orgs.invites.get(key) {
                    if i.expires_at <= now || i.uses_left == 0 {
                        return Err(Rejection::sign_up("the invite has expired"));
                    }
                    if !self.orgs.records.contains_key(&i.org) {
                        return Err(Rejection::sign_up("the invite's organization is gone"));
                    }
                    Admission::OrgInvite
                } else if self
                    .orgs
                    .invite_org
                    .get(key)
                    .is_some_and(|org| self.orgs.records.contains_key(org))
                {
                    // The invite lives on its organization's tenant group (
                    // sharded): root admits by its routing directory, and the
                    // redemption is the tenant's, after the account exists.
                    Admission::OrgInvite
                } else {
                    return Err(Rejection::sign_up(
                        "this invite was used up, revoked or never existed",
                    ));
                }
            }
        };
        match (self.governance().sign_up, admission) {
            (SignUp::Open, _)
            | (
                SignUp::Invite | SignUp::Deployments,
                Admission::OrgInvite | Admission::SignUpInvite,
            )
            | (SignUp::Closed, Admission::SignUpInvite) => Ok(admission),
            // The deployment's own setting judges it ([`Self::admits_through`]).
            (SignUp::Deployments, Admission::Open) if deployment.is_some() => Ok(admission),
            (SignUp::Deployments, Admission::Open) => Err(Rejection::sign_up(
                "this cluster takes new accounts through a deployment that allows sign-up, or by invite",
            )),
            (SignUp::Invite, Admission::Open) => {
                Err(Rejection::sign_up("this cluster takes new accounts by invite only"))
            }
            (SignUp::Closed, _) => Err(
                Rejection::sign_up("this cluster takes only accounts its operator or owner pre-authorized with a sign-up invite"),
            ),
        }
    }

    /// Spend one use of an organization invite for `account`, which joins
    /// the organization (and the teams the invite names) at the invite's role,
    /// or keeps a higher one. Everything is checked before anything changes.
    ///
    /// A redemption that changes nothing for the account (a member already, at
    /// the invite's role or above, in every named team the organization still
    /// has) answers the organization and spends no use: an owner opening their
    /// own link leaves it for the person it was made for. An invite gives only
    /// what its creator could still give ([`Self::invite_creator_stands`]), and
    /// every app added later only from an admin. Judged on the state alone, so
    /// every replica agrees.
    fn redeem_org_invite(
        &mut self,
        invite_key: &str,
        account: &str,
        now: u64,
    ) -> Result<OrgId, Rejection> {
        let inv = self.orgs.invites.get(invite_key).ok_or(INVITE_GONE)?;
        if inv.expires_at <= now || inv.uses_left == 0 {
            return Err(INVITE_EXPIRED.into());
        }
        let all_apps = inv.all_apps && self.is_org_admin_self(&inv.org, &inv.created_by);
        let o = self
            .orgs
            .records
            .get(&inv.org)
            .ok_or("no such organization")?;
        // The handover left no invite, so one here came from elsewhere, and nobody alone adds people.
        if self.joint_owns(Some(o)) {
            return Err(INVITE_CREATOR_LACKS);
        }
        // A creator removed (or unknown), demoted below the invite's role, or no
        // longer seeing a team it names gives nothing, so a removed admin's
        // invite does not bring them back as one.
        if !Self::invite_creator_stands(o, inv) {
            return Err(INVITE_CREATOR_LACKS);
        }
        let unchanged = o.members.get(account).is_some_and(|r| *r >= inv.role)
            && (!all_apps || o.all_apps.contains(account))
            && inv.teams.iter().all(|t| {
                o.teams
                    .get(t)
                    .is_none_or(|team| team.members.contains_key(account))
            });
        if unchanged {
            return Ok(inv.org.clone());
        }
        let inv = self.orgs.invites.get_mut(invite_key).ok_or(INVITE_GONE)?;
        inv.uses_left -= 1;
        let inv = inv.clone();
        if inv.uses_left == 0 {
            let _prev = self.orgs.invites.remove(invite_key);
        }
        // What its creator may grant now: a demoted, stripped or removed
        // creator's invite hands out no more than they could.
        let granted = self.orgs.records.get(&inv.org).and_then(|o| {
            o.role(&inv.created_by)?;
            inv.capabilities.map(|c| c & o.org_caps(&inv.created_by))
        });
        let o = self
            .orgs
            .records
            .get_mut(&inv.org)
            .ok_or("no such organization")?;
        let role = o
            .members
            .get(account)
            .copied()
            .map_or(inv.role, |r| r.max(inv.role));
        let new_member = !o.members.contains_key(account);
        let _prev = o.members.insert(account.to_owned(), role);
        if let (Some(bits), true) = (granted, new_member) {
            let _prev = o.capabilities.insert(account.to_owned(), bits);
        }
        if all_apps {
            let _new = o.all_apps.insert(account.to_owned());
        }
        for t in &inv.teams {
            if let Some(team) = o.teams.get_mut(t) {
                let _prev = team.members.entry(account.to_owned()).or_insert(false);
            }
        }
        Ok(inv.org)
    }

    /// Whether `inv`'s creator could still make it in `o`: a member at or
    /// above its role and, below admin, seeing every team it names that still
    /// exists, as [`SystemCmd::CreateInvite`] judged them when it was made.
    fn invite_creator_stands(o: &Org, inv: &Invite) -> bool {
        let Some(role) = o.role(&inv.created_by) else {
            return false;
        };
        if inv.role > role {
            return false;
        }
        role >= OrgRole::Admin
            || inv
                .teams
                .iter()
                .filter(|t| o.teams.contains_key(*t))
                .all(|t| o.sees_team(&inv.created_by, t))
    }

    /// Whether `actor` runs the cluster's sign-up now (its policy and its
    /// sign-up invites): the operator until the cluster's owner is named
    /// (where governance says `deployers: owner`), then whoever acts for the
    /// owner, never the operator.
    ///
    /// # Errors
    /// Someone else.
    pub fn runs_sign_up(&self, actor: &str) -> Result<(), &'static str> {
        match self.deployers_owner() {
            None if actor == OPERATOR => Ok(()),
            None => Err("the operator runs this cluster's sign-up"),
            Some(owner) if actor != OPERATOR && self.acts_for(owner, actor) => Ok(()),
            Some(_) => Err("this cluster's owner runs its sign-up"),
        }
    }

    /// Whether `deployer` is an account or organization that exists.
    #[must_use]
    pub fn exists(&self, deployer: &Deployer) -> bool {
        match deployer {
            Deployer::Account(a) => self.accounts.records.contains_key(a),
            Deployer::Org(o) => self.orgs.records.contains_key(o),
        }
    }

    /// The release `offer` names, if it is installed.
    #[must_use]
    pub fn offered_release(&self, offer: &Offer) -> Option<&PackageVersion> {
        self.packages
            .records
            .get(&offer.package)?
            .versions
            .get(&offer.version)
    }

    /// Whether `d`'s offer of `v` still serves: someone who acts for its owner may use `v`.
    /// A release every member of the owning organization may use is answered by whether one
    /// of them acts for it; only a release recorded before `visibility` is judged member by
    /// member.
    #[must_use]
    pub fn offer_serves(&self, d: &Deployment, v: &PackageVersion) -> bool {
        let candidates: Vec<&str> = match &d.owner {
            Deployer::Account(a) => vec![a],
            Deployer::Org(o) => {
                let mut members = self
                    .orgs
                    .records
                    .get(o)
                    .into_iter()
                    .flat_map(|o| o.members.keys());
                let for_all = v.installed_by_any(OPERATOR)
                    || v.visibility == Some(Visibility::Public)
                    || (v.visibility == Some(Visibility::Private) && v.orgs.contains(o));
                if for_all {
                    return members.any(|m| self.acts_for(&d.owner, m));
                }
                members.map(String::as_str).collect()
            }
        };
        candidates
            .into_iter()
            .any(|m| self.acts_for(&d.owner, m) && self.sees_release(v, m))
    }

    /// [`Self::offer_serves`] reading the deployment owner's organization and
    /// the release's serving organizations from `extra` (their tenant groups),
    /// for the deployment-serve gate
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    #[must_use]
    pub fn offer_serves_with(
        &self,
        d: &Deployment,
        v: &PackageVersion,
        extra: &BTreeMap<OrgId, Org>,
    ) -> bool {
        let owner_org = match &d.owner {
            Deployer::Account(_) => None,
            Deployer::Org(o) => self.org_for(o, extra),
        };
        let candidates: Vec<&str> = match &d.owner {
            Deployer::Account(a) => vec![a],
            Deployer::Org(o) => {
                let for_all = v.installed_by_any(OPERATOR)
                    || v.visibility == Some(Visibility::Public)
                    || (v.visibility == Some(Visibility::Private) && v.orgs.contains(o));
                if for_all {
                    return owner_org
                        .into_iter()
                        .flat_map(|o| o.members.keys())
                        .any(|m| self.acts_for_with(&d.owner, m, extra));
                }
                owner_org
                    .into_iter()
                    .flat_map(|o| o.members.keys())
                    .map(String::as_str)
                    .collect()
            }
        };
        candidates
            .into_iter()
            .any(|m| self.acts_for_with(&d.owner, m, extra) && self.sees_release_with(v, m, extra))
    }

    /// Whether a release `d` offers declares secret `name`
    /// (`PackageVersion::secrets`).
    #[must_use]
    pub fn deployment_declares(&self, d: &Deployment, name: &str) -> bool {
        d.apps.values().any(|o| {
            self.offered_release(o)
                .is_some_and(|v| v.secrets.contains_key(name))
        })
    }

    /// The installed releases `v` of `package` references (`PackageVersion::uses`), each
    /// with its package: every installed release of a referenced package inside the
    /// reference's range (the one its lock pinned among them), which is what an app it
    /// creates may run, then and after an upgrade within the range. A range that does not
    /// parse reaches none, nor does a release no one acting for `d`'s owner may use
    /// ([`Self::offer_serves`]) unless `package`'s signer signs it ([`Self::same_signer`]).
    pub fn used_releases<'a>(
        &'a self,
        d: &'a Deployment,
        package: &'a str,
        v: &'a PackageVersion,
    ) -> impl Iterator<Item = (&'a str, &'a PackageVersion)> + 'a {
        v.uses.values().flat_map(move |u| {
            let range = semver::VersionReq::parse(&u.range).ok();
            let same_signer = self.same_signer(package, &u.package);
            self.packages
                .records
                .get(&u.package)
                .into_iter()
                .flat_map(|p| p.versions.values())
                .filter(move |r| {
                    range.as_ref().is_some_and(|range| {
                        semver::Version::parse(&r.version).is_ok_and(|ver| range.matches(&ver))
                    }) && (same_signer || self.offer_serves(d, r))
                })
                .map(move |r| (u.package.as_str(), r))
        })
    }

    /// Whether packages `a` and `b` are pinned to one signer: a publisher composing its own
    /// packages, whose unit takes a member of either whoever may use it (`unit_members`).
    #[must_use]
    pub fn same_signer(&self, a: &str, b: &str) -> bool {
        matches!(
            (self.packages.records.get(a), self.packages.records.get(b)),
            (Some(a), Some(b)) if a.signer_id == b.signer_id
        )
    }

    /// Whether a release that a release `d` offers references
    /// ([`Self::used_releases`]) declares secret `name`: the apps it creates read the
    /// deployment's value of it, where they carry the deployment.
    #[must_use]
    pub fn deployment_uses_declare(&self, d: &Deployment, name: &str) -> bool {
        d.apps.values().any(|o| {
            self.offered_release(o).is_some_and(|v| {
                self.used_releases(d, &o.package, v)
                    .any(|(_, r)| r.secrets.contains_key(name))
            })
        })
    }

    /// Each secret name a release reachable from `d` declares (an offered one, or one an
    /// offered release references), with the offered apps that reach it and the
    /// releases (`package`, `version`) that declare it.
    #[must_use]
    pub fn deployment_declarers(&self, d: &Deployment) -> BTreeMap<String, SecretDeclarers> {
        let mut out: BTreeMap<String, SecretDeclarers> = BTreeMap::new();
        for (app, o) in &d.apps {
            let Some(v) = self.offered_release(o) else {
                continue;
            };
            let reached = std::iter::once((o.package.as_str(), v))
                .chain(self.used_releases(d, &o.package, v));
            for (package, r) in reached {
                for name in r.secrets.keys() {
                    let row = out.entry(name.clone()).or_default();
                    let _new = row.apps.insert(app.clone());
                    let _new = row
                        .declared_by
                        .insert((package.to_owned(), r.version.clone()));
                }
            }
        }
        out
    }

    /// Whether `d` offers a release of `package`, any version, or a release it
    /// offers references `package` ([`Self::used_releases`]: the apps of its
    /// unit run it): the code its deployment's secrets may reach. A package's
    /// signer is pinned, so only its publisher signs another release of it;
    /// code of any other package (an instance's owner's own, say) never gets
    /// the deployment's values.
    #[must_use]
    pub fn deployment_covers(&self, d: &Deployment, package: &str) -> bool {
        d.apps.values().any(|o| {
            o.package == package
                || self.offered_release(o).is_some_and(|v| {
                    self.used_releases(d, &o.package, v)
                        .any(|(p, _)| p == package)
                })
        })
    }

    /// Whether moving `app` to `release` keeps it on its deployment's offer:
    /// only the deployment's managers decide which release its instances run
    /// (`OfferApp`), and the instance's owner accepts it or not. An instance
    /// from no deployment may go anywhere; one from a deployment only to the
    /// exact release the deployment offers for its package (the package it
    /// runs), never a raw bundle, another version or another package.
    ///
    /// # Errors
    /// [`OUTSIDE_DEPLOYMENT`] when the move leaves the offer.
    pub fn within_deployment(
        &self,
        app: &AppRecord,
        release: Option<&PackageRef>,
        run: Option<&str>,
    ) -> Result<(), Rejection> {
        let Some(id) = app.deployment.as_deref() else {
            return Ok(());
        };
        let d = self.deployments.records.get(id).ok_or(OUTSIDE_DEPLOYMENT)?;
        let to = release.ok_or(OUTSIDE_DEPLOYMENT)?;
        // Only an offer that still serves.
        let serves = |o: &Offer| {
            self.offered_release(o)
                .is_some_and(|v| self.offer_serves(d, v))
        };
        if app
            .release
            .as_ref()
            .is_some_and(|r| r.package != to.package)
        {
            return Err(OUTSIDE_DEPLOYMENT);
        }
        // A unit's member carries its instance's deployment but runs a package
        // the deployment does not offer: it moves only within its own package
        // (checked above), and only with its unit, in a run that takes the
        // unit's instance to the release the deployment offers (each member's
        // target comes from that release's `uses`, `UpgradeRun::target_of`).
        // Never alone, and never in a run to a release the developer did not
        // offer, which would move the members though the instance stays.
        if let Some(parent) = self.unit_parent(&app.app_id) {
            let unit_run = run
                .and_then(|id| {
                    self.orgs
                        .records
                        .values()
                        .find_map(|o| o.upgrade_runs.get(id))
                })
                .filter(|r| {
                    r.targets.contains_key(&app.app_id)
                        && self
                            .apps
                            .records
                            .get(parent)
                            .and_then(|p| p.release.as_ref())
                            .is_some_and(|p| p.package == r.package)
                        && d.apps
                            .values()
                            .any(|o| o.package == r.package && o.version == r.version && serves(o))
                });
            return unit_run.map(|_| ()).ok_or(OUTSIDE_DEPLOYMENT);
        }
        if !d
            .apps
            .values()
            .any(|o| o.package == to.package && o.version == to.version && serves(o))
        {
            return Err(OUTSIDE_DEPLOYMENT);
        }
        Ok(())
    }

    /// Whether moving `app` to `release` keeps it on its lineage ([`AppRecord::lineage`]): a
    /// release of its package, still signed by its signer, and no older by semver than its floor
    /// or the release it runs. The operator is held to it too; an unpinned instance goes anywhere.
    ///
    /// # Errors
    /// [`OUTSIDE_LINEAGE`], or [`LINEAGE_OLDER_RELEASE`] for an older or non-semver version.
    pub fn within_lineage(
        &self,
        app: &AppRecord,
        release: Option<&PackageRef>,
    ) -> Result<(), Rejection> {
        self.on_lineage(app, release)?;
        let (Some(lineage), Some(to)) = (&app.lineage, release) else {
            return Ok(());
        };
        let runs = self.lineage_runs(app, lineage);
        if lineage.at_least(&to.version, runs.as_deref()) {
            Ok(())
        } else {
            Err(LINEAGE_OLDER_RELEASE)
        }
    }

    /// Whether moving `app` to `release` leaves its lineage ([`Self::on_lineage`]): `app` is
    /// pinned and `release` is not of it.
    #[must_use]
    pub fn leaves_lineage(&self, app: &AppRecord, release: Option<&PackageRef>) -> bool {
        app.lineage.is_some() && self.on_lineage(app, release).is_err()
    }

    /// What the owner's passkey states of a move to `release` off a lineage (`moveLineage` in the
    /// `__upgrade` statement): the target's package, version and the signer the instance is
    /// pinned to, plus the release's own signer when a handover made it another. `None` when
    /// its package is not installed.
    #[must_use]
    pub fn lineage_move_args(&self, release: &PackageRef) -> Option<Value> {
        let record = self.packages.records.get(&release.package)?;
        let mut args = json!({
            "package": release.package, "version": release.version, "signer": record.signer_id,
        });
        let built = record.signer_of(&release.version);
        if built != record.signer_id {
            args["releaseSigner"] = json!(built);
        }
        Some(args)
    }

    /// Where `app`'s move to `release` leaves its lineage: `None` when it stays on it
    /// ([`Self::within_lineage`]), or the new lineage of the owner's explicit move off it. That is
    /// a person's own upgrade (not the operator's, a run's, an update on its own or an API
    /// key's) to a release of another package, carrying the class that says it, once the
    /// cluster version brings it. Versions of unrelated packages are not compared: the new
    /// lineage's floor is the release it moves to.
    ///
    /// # Errors
    /// [`OUTSIDE_LINEAGE`], or [`LINEAGE_OLDER_RELEASE`] from [`Self::within_lineage`].
    pub fn lineage_after(
        &self,
        app: &AppRecord,
        release: Option<&PackageRef>,
        by_person: bool,
        class: Option<&crate::types::UpgradeClass>,
    ) -> Result<Option<AppLineage>, Rejection> {
        if self.on_lineage(app, release).is_ok() {
            return self.within_lineage(app, release).map(|()| None);
        }
        let says_move = class.is_some_and(|c| {
            c.reasons
                .iter()
                .any(|r| matches!(r, calimero_bundle::update::Reason::MovesLineage { .. }))
        });
        let (Some(lineage), Some(to)) = (&app.lineage, release) else {
            return Err(OUTSIDE_LINEAGE);
        };
        let signer = self.packages.records.get(&to.package).map(|p| &p.signer_id);
        let (Some(signer), true) = (
            signer.filter(|_| to.package != lineage.package),
            by_person && says_move && self.cluster_brings(cluster_version::Feature::LineageMove),
        ) else {
            return Err(OUTSIDE_LINEAGE);
        };
        if semver::Version::parse(&to.version).is_err() {
            return Err(OUTSIDE_LINEAGE);
        }
        Ok(Some(AppLineage {
            package: to.package.clone(),
            signer_id: signer.clone(),
            floor: to.version.clone(),
        }))
    }

    /// Whether `release` is of `app`'s lineage, in any order: a release of its package, still
    /// signed by its signer. An undo goes back along it; an unpinned instance goes anywhere.
    ///
    /// # Errors
    /// [`OUTSIDE_LINEAGE`].
    pub fn on_lineage(
        &self,
        app: &AppRecord,
        release: Option<&PackageRef>,
    ) -> Result<(), Rejection> {
        let Some(lineage) = &app.lineage else {
            return Ok(());
        };
        release
            .filter(|r| r.package == lineage.package && self.signs_lineage(lineage))
            .map(|_| ())
            .ok_or(OUTSIDE_LINEAGE)
    }

    /// Whether a restore of `app` onto `bundle` and `compute` stays on its lineage: one release
    /// of its package, still signed by its signer, ships exactly that code (no compute part
    /// matching only a release without one).
    ///
    /// # Errors
    /// [`OUTSIDE_LINEAGE`].
    pub fn ships_on_lineage(
        &self,
        app: &AppRecord,
        bundle: &str,
        compute: Option<&str>,
    ) -> Result<(), Rejection> {
        let Some(lineage) = &app.lineage else {
            return Ok(());
        };
        if self.signs_lineage(lineage) && self.lineage_shipping(lineage, bundle, compute).is_some()
        {
            Ok(())
        } else {
            Err(OUTSIDE_LINEAGE)
        }
    }

    /// Whether a restore of `app` onto `bundle` and `compute` takes it to older code: the
    /// release of its lineage that ships exactly that code is older than its floor or the
    /// release it runs. An unpinned instance: never.
    #[must_use]
    pub fn restores_older(&self, app: &AppRecord, bundle: &str, compute: Option<&str>) -> bool {
        let Some(lineage) = &app.lineage else {
            return false;
        };
        let runs = self.lineage_runs(app, lineage);
        !self
            .lineage_shipping(lineage, bundle, compute)
            .is_some_and(|v| lineage.at_least(&v, runs.as_deref()))
    }

    /// The newest release version of `lineage`'s package that ships exactly `bundle` and
    /// `compute` in one service (a release with only a compute part ships it as both).
    #[must_use]
    pub fn lineage_shipping(
        &self,
        lineage: &AppLineage,
        bundle: &str,
        compute: Option<&str>,
    ) -> Option<String> {
        self.packages
            .records
            .get(&lineage.package)?
            .shipping(bundle, compute)
    }

    /// The release version of its lineage a pinned `app` runs: its record's, else the newest one
    /// that ships its code. Judged beside the floor, never instead of it.
    #[must_use]
    pub fn lineage_runs(&self, app: &AppRecord, lineage: &AppLineage) -> Option<String> {
        app.release
            .as_ref()
            .map(|r| r.version.clone())
            .or_else(|| self.lineage_shipping(lineage, &app.bundle, app.compute_bundle.as_deref()))
    }

    /// The organization the operator's statement about `app_id` names, from
    /// [`cluster_version::Feature::OperatorStatements`] on: the one the app is in, which keeps
    /// what was used there, so none is good again where the app moves to.
    #[must_use]
    pub fn statement_org(&self, app_id: &str) -> Option<&str> {
        if !self.cluster_brings(cluster_version::Feature::OperatorStatements) {
            return None;
        }
        self.apps.records.get(app_id).map(|a| a.org.as_str())
    }

    /// `args` of the operator's statement about `app_id`, with the organization where one names it
    /// ([`Self::statement_org`]).
    #[must_use]
    pub fn app_statement(&self, app_id: &str, mut args: Value) -> Value {
        if let Some(org) = self.statement_org(app_id) {
            args["org"] = json!(org);
        }
        args
    }

    /// What the operator signs for a restore of `app_id` out of `group` onto `replicas`: all of
    /// it. Below [`cluster_version::Feature::OperatorStatements`] the backup, for a pinned
    /// instance the bundle and compute part it will run too, judged where it applies, and that
    /// the backup's secret values are used, only where they are.
    #[must_use]
    pub fn restore_args(
        &self,
        app_id: &str,
        source: &crate::types::RestoreSource,
        (bundle, compute): (&str, Option<&str>),
        (group, replicas): (u64, &[u64]),
        use_backup_secrets: bool,
    ) -> Value {
        if self.cluster_brings(cluster_version::Feature::OperatorStatements) {
            return json!({
                "org": self.statement_org(app_id),
                "backup": source.name,
                "sha256": source.sha256,
                "index": source.index,
                "unproven": source.is_unproven(),
                "group": group,
                "replicas": replicas,
                "bundle": bundle,
                "computeBundle": compute,
                "useBackupSecrets": use_backup_secrets,
            });
        }
        let mut args = if self
            .apps
            .records
            .get(app_id)
            .is_some_and(|a| a.lineage.is_some())
        {
            json!({ "backup": source.name, "sha256": source.sha256, "bundle": bundle,
                "computeBundle": compute })
        } else {
            json!({ "backup": source.name, "sha256": source.sha256 })
        };
        if use_backup_secrets {
            args["useBackupSecrets"] = json!(true);
        }
        args
    }

    /// Whether `lineage`'s package is installed here, signed by its signer.
    fn signs_lineage(&self, lineage: &AppLineage) -> bool {
        self.packages
            .records
            .get(&lineage.package)
            .is_some_and(|p| p.signed_by(&lineage.signer_id))
    }

    /// The secret values of the deployment `app_id` was created from, by name,
    /// for a run of `package`: what the outbound gate attaches where the
    /// release binds `NAME` and the instance set no value of its own. `None` for an instance from no
    /// deployment, one deleted since, or a run of a package the deployment does
    /// not offer or reference ([`Self::deployment_covers`]): its managers set
    /// the values for the code they ship, and no other code gets them, whatever the record
    /// says it runs.
    #[must_use]
    pub fn deployment_secrets_of(
        &self,
        app_id: &str,
        package: &str,
    ) -> Option<&crate::secrets::InstanceSecrets> {
        let id = self.apps.records.get(app_id)?.deployment.as_deref()?;
        let d = self.deployments.records.get(id)?;
        if !self.deployment_covers(d, package) {
            return None;
        }
        self.deployments.deployment_secrets.get(id)
    }

    /// The signer of `package`'s releases, the other half of an operator secret's scope.
    pub fn signer_of(&self, package: &str) -> Option<&str> {
        self.packages
            .records
            .get(package)
            .map(|p| p.signer_id.as_str())
    }

    /// Whether the operator's secret `name` is scoped to `package` and `signer`: then it is the
    /// only instance-level source of the name for that release, granted or not.
    ///
    /// Spec: [The cluster operator's secrets](https://calimero-network.github.io/core/protocol/secrets/#the-cluster-operators-secrets)
    pub fn operator_covers(&self, name: &str, (package, signer): (&str, &str)) -> bool {
        self.deployments
            .operator_secrets
            .get(name)
            .is_some_and(|s| s.packages.contains(package) && s.signers.contains(signer))
    }

    /// The operator's secrets a run of `app_id` on a release of `package` signed by `signer`,
    /// declaring `declared`, may attach: scoped to that package, signer and the binding's host,
    /// and granted to the instance, to the organization it is in now, so a moved instance
    /// loses an org's grant, or to the deployment it was created from while that deployment
    /// stands.
    ///
    /// Spec: [The cluster operator's secrets](https://calimero-network.github.io/core/protocol/secrets/#the-cluster-operators-secrets)
    pub fn operator_secrets_for<'a>(
        &'a self,
        app_id: &str,
        (package, signer): (&'a str, &'a str),
        declared: &'a BTreeMap<String, calimero_bundle::BundleSecret>,
    ) -> impl Iterator<Item = (&'a String, &'a OperatorSecret)> + 'a {
        let app = Grantee::App(app_id.to_owned());
        let record = self.apps.records.get(app_id);
        let org = record.map(|a| Grantee::Org(a.org.clone()));
        let deployment = record
            .and_then(|a| a.deployment.as_ref())
            .filter(|d| self.deployments.records.contains_key(*d))
            .map(|d| Grantee::Deployment(d.clone()));
        self.deployments
            .operator_secrets
            .iter()
            .filter(move |(name, s)| {
                declared
                    .get(*name)
                    .is_some_and(|d| s.hosts.contains(&d.host))
                    && s.packages.contains(package)
                    && s.signers.contains(signer)
                    && [Some(&app), org.as_ref(), deployment.as_ref()]
                        .into_iter()
                        .flatten()
                        .any(|g| s.grants.contains(g))
            })
    }

    /// Through which grantees the operator's secret `name` reaches `app_id` now: the instance,
    /// its organization, the deployment it was created from while that deployment stands, or
    /// any of them together; what a run carrying it spends counts toward each.
    ///
    /// Spec: [The operator's ceiling](https://calimero-network.github.io/core/protocol/secrets/#the-operators-ceiling)
    #[must_use]
    pub fn operator_grantees(&self, name: &str, app_id: &str) -> Vec<Grantee> {
        let Some(secret) = self.deployments.operator_secrets.get(name) else {
            return Vec::new();
        };
        let record = self.apps.records.get(app_id);
        let org = record.map(|a| Grantee::Org(a.org.clone()));
        let deployment = record
            .and_then(|a| a.deployment.as_ref())
            .filter(|d| self.deployments.records.contains_key(*d))
            .map(|d| Grantee::Deployment(d.clone()));
        [Some(Grantee::App(app_id.to_owned())), org, deployment]
            .into_iter()
            .flatten()
            .filter(|g| secret.grants.contains(g))
            .collect()
    }

    /// Drop `grantee`'s grants of the operator's secrets: an instance deleted, moved or handed
    /// on, or an organization or a deployment deleted, is not the one granted, and an id used
    /// again inherits nothing. A drop moves the version, so a grant signed before it is stale.
    pub(crate) fn forget_operator_grants(&mut self, grantee: &Grantee) {
        let held: Vec<String> = self
            .deployments
            .operator_secrets
            .iter()
            .filter(|(_, s)| s.grants.contains(grantee))
            .map(|(name, _)| name.clone())
            .collect();
        for name in &held {
            if let Some(s) = self.deployments.operator_secrets.get_mut(name) {
                let _gone = s.grants.remove(grantee);
            }
            self.forget_secret_use(name, grantee);
        }
        if !held.is_empty() {
            *self.deployments.operator_secrets_version += 1;
        }
    }

    /// Whether the logged cluster version brings `feature` to every node: a
    /// rule judged from state at this log position, so replicas agree.
    #[must_use]
    pub fn cluster_brings(&self, feature: cluster_version::Feature) -> bool {
        self.cluster_version
            .as_deref()
            .is_some_and(|v| compare_versions(v, feature.since()) != std::cmp::Ordering::Less)
    }

    /// Whether a member whose row on an open team is read-only may not make it a member's.
    #[must_use]
    pub fn readers_stay(&self) -> bool {
        self.cluster_brings(cluster_version::Feature::WaitingMoves)
    }

    /// Whether `group` is a session group, or the tenant group of an organization that exists.
    #[must_use]
    pub(crate) fn is_family_group(&self, group: u64) -> bool {
        shard::is_session_group(group)
            || (shard::is_tenant_group(group) && self.tenant_groups.values().any(|g| *g == group))
    }

    /// Whether `app` takes guests: the release it runs allows them (`guests: allowed` in
    /// its signed manifest, recorded on the release; a release recorded without it, a raw
    /// bundle, or none, does not) and its organization does not turn them off
    /// ([`crate::types::Org::allow_guests`]). The stricter switch wins.
    #[must_use]
    pub fn guests_allowed(&self, app: &AppRecord, org: Option<&Org>) -> bool {
        let release = app.release.as_ref().and_then(|r| {
            self.packages
                .records
                .get(&r.package)
                .and_then(|p| p.versions.get(&r.version))
        });
        let developer =
            release.and_then(|v| v.guests) == Some(calimero_bundle::GuestPolicy::Allowed);
        developer && org.is_some_and(|o| o.allow_guests)
    }

    /// The instance whose guest list judges `app`: the top of its unit (the app whose
    /// `links` hold it, transitively, at most [`MAX_UNIT_LINKS_UP`] steps), else itself.
    #[must_use]
    pub fn guest_holder<'a>(&'a self, app: &'a AppRecord) -> &'a AppRecord {
        let mut at = app;
        for _ in 0..MAX_UNIT_LINKS_UP {
            match self
                .unit_parent(&at.app_id)
                .and_then(|p| self.apps.records.get(p))
            {
                Some(parent) => at = parent,
                None => break,
            }
        }
        at
    }

    /// Whether `account` reaches `app` as its guest:
    /// listed on the instance that holds its guest list ([`Self::guest_holder`]: `app`, or
    /// the instance whose unit created it) and that instance takes guests
    /// ([`Self::guests_allowed`]). Judged on the state of the moment, so a guest taken off
    /// the list, or a switch turned off, stops reaching it at once.
    #[must_use]
    pub fn guest_reaches(&self, app: &AppRecord, account: &str, org: Option<&Org>) -> bool {
        let holder = self.guest_holder(app);
        holder.access.names(account) && self.guests_allowed(holder, org)
    }

    /// Whether `account` is a guest of `app` and not a member of its organization: it
    /// reaches the app only as a guest ([`Self::guest_reaches`]).
    #[must_use]
    pub fn is_guest(&self, app: &AppRecord, account: &str, org: Option<&Org>) -> bool {
        org.and_then(|o| o.role(account)).is_none() && self.guest_reaches(app, account, org)
    }

    /// The scope of `account`'s grant on `app` ([`crate::types::Grant::Account`]): on `app`
    /// itself, else on the instance whose unit made it ([`Self::guest_holder`]), as a guest's
    /// reach is judged. The app reads it (`env::grant_scope`); the node never does.
    #[must_use]
    pub fn grant_scope(&self, app: &AppRecord, account: &str) -> Option<Value> {
        app.access
            .scope_of(account)
            .or_else(|| self.guest_holder(app).access.scope_of(account))
            .cloned()
    }

    /// The public link under `link_key` and the instance whose grants hold it
    /// ([`crate::types::Grant::Link`]). Links live in their instances' grant lists, so this
    /// looks through the instances: a visitor's request, and making a link, are its only
    /// callers.
    #[must_use]
    pub fn public_link(&self, link_key: &str) -> Option<(&AppRecord, &crate::types::LinkGrant)> {
        self.apps
            .records
            .values()
            .find_map(|a| a.access.link(link_key).map(|l| (a, l)))
    }

    /// Whether `actor` may change `app`'s grants (who it names, its invites): whoever may
    /// change its access ([`Self::owner_acts`], or [`Self::may_set_access`] keeping its member
    /// grants: a team's leads on their team's instance, else who manages the organization's
    /// apps).
    #[must_use]
    pub fn manages_grants(&self, app: &AppRecord, actor: &str, org: Option<&Org>) -> bool {
        self.owner_acts(app, actor, org) || self.may_set_access(app, &app.access, actor, org)
    }

    /// The organizations `account` may create an app in (`member` or above), by id.
    #[must_use]
    pub fn orgs_of(&self, account: &str) -> Vec<&OrgId> {
        self.orgs
            .records
            .iter()
            .filter(|(_, o)| o.role(account).is_some_and(|r| r >= OrgRole::Member))
            .map(|(id, _)| id)
            .collect()
    }

    /// Who holds the key that opens `app`'s recovery-disk backups: whoever
    /// upgrades it. The operator where governance gives it app upgrades;
    /// else the app's owner: its organization (every app has one, its owner's
    /// personal organization at the least). A package that declares `upgrades: publisher` still
    /// gives the key to the owner: a publisher ships code into attested
    /// nodes and never sees an instance's data, which the key would open.
    #[must_use]
    pub fn backup_holder(&self, app: &AppRecord) -> BackupHolder {
        if self.governance().app_upgrades == Authority::Operator {
            return BackupHolder::Operator;
        }
        BackupHolder::Org(app.org.clone())
    }

    /// The apps whose backups open with `holder`'s key.
    pub fn apps_of_holder<'a>(
        &'a self,
        holder: &'a BackupHolder,
    ) -> impl Iterator<Item = &'a AppRecord> + 'a {
        self.apps
            .records
            .values()
            .filter(move |app| self.backup_holder(app) == *holder)
    }

    /// `holder`'s [`HolderSlice`]: an organization with its apps and the
    /// accounts of its members and its apps' owners, or an account with its
    /// personal apps; the bundles and package releases they run. The
    /// operator's is the whole state (a `system` recovery file), not a slice.
    #[must_use]
    pub fn holder_slice(&self, holder: &BackupHolder) -> HolderSlice {
        let apps: BTreeMap<AppId, AppRecord> = self
            .apps_of_holder(holder)
            .map(|a| (a.app_id.clone(), a.clone()))
            .collect();
        let org = match holder {
            BackupHolder::Org(org) => self.orgs.records.get(org).cloned(),
            _ => None,
        };
        let mut people: BTreeSet<&str> = apps.values().map(|a| a.owner.as_str()).collect();
        match holder {
            BackupHolder::Account(account) => {
                let _new = people.insert(account);
            }
            BackupHolder::Org(_) => {
                if let Some(o) = &org {
                    people.extend(o.members.keys().map(String::as_str));
                }
            }
            BackupHolder::Operator => {}
        }
        let accounts = people
            .into_iter()
            .filter_map(|id| self.accounts.records.get(id))
            .map(|a| SliceAccount {
                account_id: a.account_id.clone(),
                name: a.name.clone(),
                created_at: a.created_at,
                passkeys: a.passkeys.clone(),
                passkey_sites: Some(a.passkey_sites.clone()),
            })
            .collect();
        let hashes: BTreeSet<&String> = apps
            .values()
            .flat_map(|a| std::iter::once(&a.bundle).chain(a.compute_bundle.as_ref()))
            .collect();
        let bundles: BTreeMap<String, BundleRecord> = hashes
            .into_iter()
            .filter_map(|h| self.packages.bundles.get(h).map(|b| (h.clone(), b.clone())))
            .collect();
        let packages = bundles
            .values()
            .filter_map(|b| b.package.as_ref())
            .map(|p| p.package.as_str())
            .chain(
                apps.values()
                    .filter_map(|a| a.release.as_ref().map(|r| r.package.as_str())),
            )
            .filter_map(|p| {
                self.packages
                    .records
                    .get(p)
                    .map(|r| (p.to_owned(), r.clone()))
            })
            .collect();
        HolderSlice {
            holder: holder.clone(),
            org,
            accounts,
            apps,
            bundles,
            packages,
        }
    }

    /// Whether `actor` may set `holder`'s backup key: the operator its own
    /// where it upgrades apps; where owners do, an organization's owner and
    /// admins (those who approve its upgrades, [`Self::approves_upgrades`]:
    /// a backup opens every app's state, as new code reads it), and an account
    /// its own.
    #[must_use]
    pub fn may_set_backup_key(
        &self,
        holder: &BackupHolder,
        actor: &str,
        standing: Option<&Org>,
    ) -> bool {
        let by_operator = self.governance().app_upgrades == Authority::Operator;
        match holder {
            BackupHolder::Operator => by_operator && actor == OPERATOR,
            BackupHolder::Org(org) => {
                !by_operator && self.approves_upgrades_at(self.org_judged(org, standing), actor)
            }
            BackupHolder::Account(account) => {
                !by_operator && actor == account && self.accounts.records.contains_key(account)
            }
        }
    }

    /// Who upgrades an app governed by `release`
    /// ([`Self::governing_release`]): its declaration; a raw upload is its
    /// owner's.
    #[must_use]
    pub fn upgrades_of(&self, release: Option<&PackageRef>) -> UpgradeAuthority {
        release
            .and_then(|r| {
                self.packages
                    .records
                    .get(&r.package)?
                    .versions
                    .get(&r.version)
            })
            .map_or(UpgradeAuthority::Owner, |v| v.upgrades)
    }

    /// The publisher that upgrades an app governed by `release`: only when
    /// it declares `publisher` and its key is bound to an organization.
    #[must_use]
    pub fn upgraded_by_publisher(&self, release: Option<&PackageRef>) -> Option<&OrgId> {
        if self.upgrades_of(release).is_owner() {
            return None;
        }
        self.publisher_of(release)
    }

    /// Whether moving an app governed by release `from` to one governed by
    /// `to` keeps upgrades where they may go: never from an `owner` release
    /// to a `publisher` one.
    #[must_use]
    pub fn upgrade_keeps_authority(
        &self,
        from: Option<&PackageRef>,
        to: Option<&PackageRef>,
    ) -> bool {
        !(self.upgrades_of(from).is_owner() && !self.upgrades_of(to).is_owner())
    }

    /// Whether `app`'s package is upgraded by its publisher while no
    /// organization has bound the publisher's key: then nobody upgrades it.
    #[must_use]
    pub fn upgrades_unbound(&self, app: &AppRecord) -> bool {
        let r = self.governing_release(app);
        !self.upgrades_of(r).is_owner() && self.publisher_of(r).is_none()
    }

    /// Whether upgrade key `key` may move `app_id` to `bundle` at `at`: the
    /// key upgrades that app, has not expired, and `bundle` is a service of
    /// an installed release of the key's package, whose pinned signer is
    /// still the one the key names. Who may upgrade the app, deadlines and
    /// authority are the upgrade's own rules, judged as for a passkey.
    ///
    /// # Errors
    /// The key is not an upgrade key, or not for this app or this release.
    pub fn key_may_upgrade<'k>(
        &self,
        key: &'k ApiKeyRecord,
        app_id: &str,
        bundle: &str,
        at: u64,
    ) -> Result<&'k crate::types::UpgradeScope, &'static str> {
        let scope = key
            .upgrades
            .as_ref()
            .ok_or("this API key does not upgrade apps")?;
        if scope.app != app_id {
            return Err("this API key upgrades another app");
        }
        if key.expires_at <= at {
            return Err("this API key had expired");
        }
        let package = self
            .packages
            .records
            .get(&scope.package)
            .filter(|p| p.signer_id == scope.signer)
            .ok_or("this API key's package is not installed under the signer it names")?;
        if !package
            .versions
            .values()
            .any(|v| v.app_parts().values().any(|h| h == bundle))
        {
            return Err("this API key upgrades only to signed releases of its package");
        }
        Ok(scope)
    }

    /// Whether `key`'s own limits admit `app`: its list of apps, its package (that of the
    /// release the app runs) and its organization. Its account's access is judged apart.
    #[must_use]
    pub fn key_admits(&self, key: &ApiKeyRecord, app: &AppRecord) -> bool {
        key.apps.as_ref().is_none_or(|a| a.contains(&app.app_id))
            && key.org.as_ref().is_none_or(|o| *o == app.org)
            && key
                .package
                .as_ref()
                .is_none_or(|p| self.runs_package(app, p))
    }

    /// Whether `record` may be made with upgrade scope `scope`: nothing
    /// else scoped, an app its account may upgrade now, running a release
    /// of the package, whose pinned signer the scope names.
    ///
    /// # Errors
    /// The scope names another app, package or signer, or the account may
    /// not upgrade the app.
    pub fn upgrade_key_fits(
        &self,
        record: &ApiKeyRecord,
        scope: &crate::types::UpgradeScope,
    ) -> Result<(), &'static str> {
        if record.apps.is_some()
            || record.method_scoped()
            || record.read_only
            || record.allow_confirm
        {
            return Err("an upgrade key has no other scope");
        }
        let app = self.apps.records.get(&scope.app).ok_or("no such app")?;
        if !self.may_upgrade(app, &record.account) {
            return Err(NOT_AN_UPGRADE_APPROVER);
        }
        let package = self
            .packages
            .records
            .get(&scope.package)
            .ok_or("no such package")?;
        if package.signer_id != scope.signer {
            return Err("the package is signed by another key");
        }
        let runs = package
            .versions
            .values()
            .any(|v| v.app_parts().values().any(|h| *h == app.bundle));
        if !runs {
            return Err("the app does not run a release of that package");
        }
        Ok(())
    }

    /// Whether `account` may upgrade `app`: an owner or admin of the app's organization
    /// ([`Self::approves_upgrades`]), whatever its package declares, and nobody else: not
    /// the app's creator as a member, a team's lead or a holder of `MANAGE_PACKAGE`,
    /// nor the publisher's organization for an instance elsewhere.
    #[must_use]
    pub fn may_upgrade(&self, app: &AppRecord, account: &str) -> bool {
        self.approves_upgrades(&app.org, account)
    }

    /// Whether `account` approves the upgrades of `org`'s apps: its owner or an admin
    /// (`OrgRole::Admin` or above). Every app of `org` is theirs to upgrade, on any team,
    /// of any package.
    #[must_use]
    pub fn approves_upgrades(&self, org: &str, account: &str) -> bool {
        self.is_org_admin_self(org, account)
    }

    /// [`Self::approves_upgrades`] reading the organization from its own shard
    /// (the cross-shard read convention at [`Self::member_of`]).
    #[must_use]
    pub fn approves_upgrades_at(&self, org: Option<&Org>, account: &str) -> bool {
        self.is_org_admin(org, account)
    }

    /// Organization `org` as a governance command applied on this (root) state
    /// judges who acts in it: the `standing` the command carries
    /// ([`crate::types::Org::standing_of`], read from the organization's tenant
    /// group at propose) when it is this organization's, else this state's own
    /// copy, when no standing is carried. A standing of another
    /// organization is never used, nor any standing on the organization's own tenant
    /// group, whose record is newer than one read at propose, nor, once the cluster version
    /// brings `CarriedStandings`, one of an organization a joint account owns here.
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>)
    #[must_use]
    pub fn org_judged<'a>(&'a self, org: &str, standing: Option<&'a Org>) -> Option<&'a Org> {
        let own = self.orgs.records.get(org);
        if self.own_org.as_deref() == Some(org)
            || (self.cluster_brings(cluster_version::Feature::CarriedStandings)
                && self.joint_owns(own))
        {
            return own;
        }
        standing.filter(|o| o.org_id == org).or(own)
    }

    /// Whether `standing` is of an organization deleted since it was read. Apart from
    /// [`Self::org_judged`], whose answer older entries replay on.
    pub(crate) fn outlived(&self, org: &str, standing: Option<&Org>) -> bool {
        standing.is_some() && !self.orgs.records.contains_key(org)
    }

    /// Organization `org` as a command that carries a copy of it (`carried`, read from its tenant
    /// group at propose) is judged: the copy, except that where this state holds the record and a
    /// joint account owns it, only that record says who acts there.
    #[must_use]
    pub fn org_carried<'a>(&'a self, org: &str, carried: Option<&'a Org>) -> Option<&'a Org> {
        let own = self.orgs.records.get(org);
        if self.joint_owns(own) {
            return own;
        }
        carried.or(own)
    }

    /// Whether `actor` manages the apps an instance with `access` is: on each team it admits
    /// (every team grant), else organization-wide
    /// ([`Self::manages_apps`]).
    #[must_use]
    pub fn manages_access(&self, org: Option<&Org>, actor: &str, access: &Access) -> bool {
        let teams = access.teams();
        if teams.is_empty() {
            return self.manages_apps(org, actor, None);
        }
        teams
            .into_iter()
            .all(|t| self.manages_apps(org, actor, Some(t)))
    }

    /// The package whose release `app` runs; `None` for a raw upload.
    #[must_use]
    pub fn package_of(&self, app: &AppRecord) -> Option<&str> {
        self.packages
            .bundles
            .get(&app.bundle)?
            .package
            .as_ref()
            .map(|r| r.package.as_str())
    }

    /// Whether `actor`, not `app`'s owner, may change its access to `to`:
    /// someone who manages the organization's apps (`MANAGE_PACKAGE`,
    /// [`Self::manages_apps`]) where the app is now and where it goes, on its
    /// each team its grants name, organization-wide for grants with no team
    /// ([`Self::manages_access`]). Org admins and the owner hold it everywhere, a
    /// team's leads on their team.
    #[must_use]
    pub fn may_set_access(
        &self,
        app: &AppRecord,
        to: &Access,
        actor: &str,
        org: Option<&Org>,
    ) -> bool {
        self.manages_access(org, actor, &app.access) && self.manages_access(org, actor, to)
    }

    /// Whether `account` holds `app`'s owner powers: it owns the app and, for
    /// an organization's app, is a member of that organization (`member` or
    /// above, as owning an app there takes) and, for an app on a team (an
    /// app team, a private channel under it), in that team. An owner who
    /// left, was removed or was made a guest, or who left or was removed
    /// from the app's team, keeps the name on the record but none of its
    /// powers (its access, metadata, transfer, deletion, upgrades, upgrade
    /// keys, files and blobs), as [`Self::may_reach`] no longer lets them
    /// reach it. A personal app is its owner's alone.
    #[must_use]
    pub fn owner_acts(&self, app: &AppRecord, account: &str, org: Option<&Org>) -> bool {
        if app.owner != account {
            return false;
        }
        let Some(o) = org else {
            return false;
        };
        o.role(account).is_some_and(|r| r >= OrgRole::Member)
            && self.owner_in_team(app, account, org)
    }

    /// Whether `app`'s team, if it is on one, holds `owner`: an owner reaches
    /// and manages an app on a team only while they are in it.
    fn owner_in_team(&self, app: &AppRecord, owner: &str, org: Option<&Org>) -> bool {
        let teams = app.access.teams();
        if teams.is_empty() || app.access.org_wide() || app.access.names(owner) {
            return true;
        }
        org.is_some_and(|o| teams.into_iter().any(|t| o.in_team(owner, t)))
    }

    /// Whether `account` manages `app` as a whole (transfers or deletes it,
    /// sets its metadata, deletes its blobs, reads its usage):
    /// [`Self::owner_acts`], or an admin of its organization, so an
    /// organization cleans up the app of an owner who left.
    #[must_use]
    pub fn manages_app(&self, app: &AppRecord, account: &str, org: Option<&Org>) -> bool {
        self.owner_acts(app, account, org) || self.is_org_admin(org, account)
    }

    /// Whether `actor` sees (and may revoke) the organization invite `inv`:
    /// an admin or the owner of its organization, its creator while still a
    /// member, or whoever manages every team it names (an invite naming no
    /// team is organization-wide: an admin's).
    #[must_use]
    pub fn sees_invite(&self, inv: &Invite, actor: &str, org: Option<&Org>) -> bool {
        let Some(o) = org else {
            return false;
        };
        let Some(role) = o.role(actor) else {
            return false;
        };
        role >= OrgRole::Admin
            || inv.created_by == actor
            || (!inv.teams.is_empty()
                && inv
                    .teams
                    .iter()
                    .all(|t| o.teams.contains_key(t) && o.manages_team(actor, t)))
    }
}

/// Whether `actor` may write a row, a row's capabilities or the default of
/// `team` granting `bits`: below admin, only on a team they see, and only bits they hold
/// organization-wide, as an invite's ([`SystemCmd::CreateInvite`]). An
/// org-wide `MANAGE_MEMBERS`, which [`Org::may`] falls back to on a team
/// without a row, opens no restricted team, and nobody below admin grants
/// themselves or anyone else a capability they lack (such as
/// `MANAGE_PACKAGE`, which manages the team's apps and their access).
///
/// # Errors
///
/// [`TEAM_NOT_SEEN`], [`UNKNOWN_CAPABILITIES`] or [`CANNOT_GRANT_UNHELD`].
pub fn team_grant_refusal(
    o: &Org,
    team: &str,
    actor: &str,
    bits: Option<u32>,
) -> Result<(), Rejection> {
    if bits.is_some_and(|c| !Org::defined_caps(c)) {
        return Err(UNKNOWN_CAPABILITIES);
    }
    if o.role(actor).is_some_and(|r| r >= OrgRole::Admin) {
        return Ok(());
    }
    if !o.sees_team(actor, team) {
        return Err(TEAM_NOT_SEEN);
    }
    if bits.is_some_and(|c| !o.may_grant(actor, c)) {
        return Err(CANNOT_GRANT_UNHELD);
    }
    Ok(())
}

/// `account`'s row in `team` at `role` (with `capabilities`, else what a new
/// row takes), as `actor` sets it: [`SystemCmd::SetTeamMember`]'s rule, which
/// [`SystemCmd::SetTeamMembers`] applies to each of its teams.
fn set_team_row(
    o: &mut Org,
    team: &str,
    account: &str,
    role: TeamRole,
    capabilities: Option<u32>,
    actor: &str,
    readers_stay: bool, // `SystemState::readers_stay`
) -> Result<(), Rejection> {
    use crate::types::caps;

    let Some(t) = o.teams.get(team) else {
        return Err("no such team".into());
    };
    // Joining an open team one reaches anyway writes one's own row.
    let joins_self = actor == account
        && role == TeamRole::Member
        && t.join == TeamJoin::Everyone
        && if readers_stay {
            o.writes_team(actor, team)
        } else {
            o.in_team(actor, team)
        };
    let manages = o.manages_team(actor, team)
        || (role != TeamRole::Lead && o.may(actor, Some(team), caps::MANAGE_MEMBERS));
    if !joins_self && !manages {
        return Err("not allowed to manage this team".into());
    }
    team_grant_refusal(o, team, actor, capabilities)?;
    if o.role(account).is_none() {
        return Err("only organization members join teams".into());
    }
    // A new row takes what the member holds organization-wide, and the
    // team's default on top.
    let default = o
        .capabilities
        .get(account)
        .copied()
        .unwrap_or(o.default_capabilities)
        | t.default_capabilities.unwrap_or(0);
    let t = o.teams.get_mut(team).ok_or("no such team")?;
    let _was = t.removed.remove(account);
    let _prev = t.members.insert(account.to_owned(), role == TeamRole::Lead);
    if role == TeamRole::ReadOnly {
        let _new = t.read_only.insert(account.to_owned());
    } else {
        let _was = t.read_only.remove(account);
    }
    match capabilities {
        Some(c) => {
            let _prev = t.capabilities.insert(account.to_owned(), c);
        }
        None => {
            let _kept = t.capabilities.entry(account.to_owned()).or_insert(default);
        }
    }
    Ok(())
}

/// Take `account`'s row in `team` and in every team below it, as `actor` removes it or `account` leaves: [`SystemCmd::RemoveTeamMember`]'s
/// rule, which [`SystemCmd::RemoveTeamMembers`] applies to each of its teams.
fn remove_team_row(
    o: &mut Org,
    team: &str,
    account: &str,
    actor: &str,
) -> Result<(), &'static str> {
    if actor != account && !o.manages_team(actor, team) {
        return Err("not allowed to manage this team");
    }
    if !o.teams.contains_key(team) {
        return Err("no such team");
    }
    // The teams below go too (a private channel under an app's team): a
    // direct row there would keep them in. Whoever manages `team` manages
    // those; a leaver leaves them.
    for id in &o.subtree(team) {
        if let Some(t) = o.teams.get_mut(id) {
            let _prev = t.members.remove(account);
            let _was = t.read_only.remove(account);
            let _caps = t.capabilities.remove(account);
        }
    }
    let t = o.teams.get_mut(team).ok_or("no such team")?;
    // A removal, and a leave too, keeps them from coming back by
    // inheritance: an open team would otherwise put a leaver straight back,
    // and a read-only leaver would shed the role. They return only when a
    // lead re-adds them or an invite names the team.
    let _new = t.removed.insert(account.to_owned());
    Ok(())
}

/// Whether `actor` may set `account`'s `rows` in `o`, judged as
/// [`SystemCmd::SetTeamMembers`] applies them, on a copy: the consent page
/// asks it before it shows a page the log would refuse.
///
/// # Errors
///
/// The refusal `SetTeamMembers` would answer.
pub fn judge_team_rows(
    o: &Org,
    account: &str,
    rows: &[TeamRow],
    actor: &str,
    readers_stay: bool, // `SystemState::readers_stay`
) -> Result<(), Rejection> {
    check_team_batch(rows.iter().map(|r| r.team.as_str()))?;
    let mut next = o.clone();
    for row in rows {
        let role = row.role.unwrap_or(TeamRole::Member);
        set_team_row(
            &mut next,
            &row.team,
            account,
            role,
            row.capabilities,
            actor,
            readers_stay,
        )?;
    }
    Ok(())
}

/// Whether `actor` may take `account` out of `teams` of `o`, judged as
/// [`SystemCmd::RemoveTeamMembers`] applies it, on a copy.
///
/// # Errors
///
/// The refusal `RemoveTeamMembers` would answer.
pub fn judge_remove_team_rows(
    o: &Org,
    account: &str,
    teams: &[String],
    actor: &str,
) -> Result<(), &'static str> {
    check_team_batch(teams.iter().map(String::as_str))?;
    let mut next = o.clone();
    for team in teams {
        remove_team_row(&mut next, team, account, actor)?;
    }
    Ok(())
}

/// A batch of team rows names 1 to [`MAX_TEAM_BATCH`] teams, each once.
///
/// # Errors
///
/// When it names none, too many, or one twice.
pub fn check_team_batch<'a>(
    teams: impl ExactSizeIterator<Item = &'a str>,
) -> Result<(), &'static str> {
    if teams.len() == 0 {
        return Err("name at least one team");
    }
    if teams.len() > MAX_TEAM_BATCH {
        return Err("too many teams in one step");
    }
    let mut seen = BTreeSet::new();
    for t in teams {
        if !seen.insert(t) {
            return Err("a team is named twice");
        }
    }
    Ok(())
}

impl SystemState {
    /// `MANAGE_PACKAGE`: whether `account` may upgrade `org`'s apps
    /// (on `team`, or org-wide when `None`) and approve its outbound hosts.
    /// The owner, an admin, a team's lead, or a member holding the capability
    /// there; never someone outside the organization or below member.
    #[must_use]
    pub fn manages_apps(&self, org: Option<&Org>, account: &str, team: Option<&str>) -> bool {
        org.is_some_and(|o| {
            o.role(account).is_some_and(|r| r >= OrgRole::Member)
                && o.may(account, team, crate::types::caps::MANAGE_PACKAGE)
        })
    }

    /// `APPROVE_RELEASES`: whether `account` may approve (or withdraw) the
    /// mero-tee releases that hold `org`'s apps. The owner, an admin, or a
    /// member granted the capability organization-wide (a team grant does not
    /// reach it: one approval covers every app of the organization); never
    /// someone outside it or below member, and nobody where the operator
    /// holds release approvals.
    #[must_use]
    pub fn approves_releases(&self, org: &str, account: &str) -> bool {
        self.governance().releases == Authority::Owner && self.holds_approve_releases(org, account)
    }

    /// [`Self::approves_releases`] reading the organization from its own shard:
    /// the cluster governance is root's (`self`), the member's capability is the
    /// organization's, passed from the shard that owns it
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    #[must_use]
    pub fn approves_releases_at(&self, org: Option<&Org>, account: &str) -> bool {
        self.governance().releases == Authority::Owner
            && self.holds_approve_releases_at(org, account)
    }

    /// Who may approve `org`'s releases ([`Self::approves_releases`]).
    #[must_use]
    pub fn release_approvers(&self, org: &str) -> Vec<AccountId> {
        self.release_approvers_at(self.orgs.records.get(org))
    }

    /// [`Self::release_approvers`] reading the organization from its own shard
    /// (its tenant group when sharded): its members and their capabilities are
    /// the organization's, the cluster governance is root's
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    #[must_use]
    pub fn release_approvers_at(&self, org: Option<&Org>) -> Vec<AccountId> {
        org.map_or_else(Vec::new, |o| {
            o.members
                .keys()
                .filter(|a| self.approves_releases_at(Some(o), a))
                .cloned()
                .collect()
        })
    }

    /// Whether a scope whose approved releases are `approved` has lost new
    /// work at `now`: some release's deadline has passed and the newest
    /// release it approved is older than that release. The newest such
    /// release is named, since approving it lifts every one. `None` approved
    /// (state from before approvals) is unrestricted, and so never stalled.
    #[must_use]
    pub fn stalled(&self, approved: Option<&BTreeSet<String>>, now: u64) -> Option<Stall> {
        let newest = approved?.iter().max_by(|a, b| compare_versions(a, b))?;
        self.approvals
            .release_deadlines
            .iter()
            .filter(|(r, after)| **after <= now && compare_versions(newest, r).is_lt())
            .max_by(|a, b| compare_versions(a.0, b.0))
            .map(|(r, after)| Stall {
                release: r.clone(),
                after: *after,
            })
    }

    /// [`Self::stalled`] for the set `org` holds itself: what governs the
    /// packages it publishes and its own apps of unbound packages.
    #[must_use]
    pub fn stalled_for(&self, org: &str, now: u64) -> Option<Stall> {
        self.stalled(self.approved_for(org), now)
    }

    /// [`Self::stalled`] for an app of `org` governed by `release`: judged on
    /// the set that governs it ([`Self::approved_for_release`]).
    #[must_use]
    pub fn stalled_for_release(
        &self,
        release: Option<&PackageRef>,
        org: &str,
        now: u64,
    ) -> Option<Stall> {
        self.stalled(self.approved_for_release(release, org), now)
    }

    /// Whether `actor` may install no release at `now`. An installed release
    /// belongs to its installer, who may use it in their own apps or in any
    /// organization they are a member of, so the install is refused only when
    /// every one of those scopes is stalled; the app it would become is
    /// judged on its own (`CreateApp`). The operator's installs never are.
    /// A release of a bound key is judged on its publisher's set instead.
    #[must_use]
    pub fn install_stalled(
        &self,
        actor: &str,
        (package, signer): (&str, &str),
        now: u64,
    ) -> Option<Stall> {
        if actor == OPERATOR {
            return None;
        }
        if let Some(p) = self.publisher_for_package(package, signer) {
            if self.governance().releases == Authority::Owner {
                return self.stalled_for(p, now);
            }
        }
        // Refused only when every organization they may use it in is stalled;
        // an account in none yet gets a personal organization, made on the
        // release it is created through, with its first app.
        let mut stalls = self
            .orgs
            .records
            .values()
            .filter(|o| o.role(actor).is_some_and(|r| r >= OrgRole::Member))
            .map(|o| self.stalled_for(&o.org_id, now));
        let first = stalls.next()?;
        if first.is_none() || stalls.any(|s| s.is_none()) {
            return None;
        }
        first
    }

    /// Whether a node on `release` is past a deadline at `now`: some newer
    /// release's deadline has passed. Such a node keeps the apps it holds but
    /// is placed no new one.
    #[must_use]
    pub fn retired(&self, release: &str, now: u64) -> bool {
        self.approvals
            .release_deadlines
            .iter()
            .any(|(r, after)| *after <= now && compare_versions(release, r).is_lt())
    }

    /// Whether any release's deadline has passed at `now`.
    #[must_use]
    pub fn any_deadline_passed(&self, now: u64) -> bool {
        self.approvals
            .release_deadlines
            .values()
            .any(|after| *after <= now)
    }

    /// The deadlines as the read APIs show them, oldest release first.
    #[must_use]
    pub fn deadlines_json(&self) -> Vec<VersionDeadline> {
        let mut out: Vec<(&String, &u64)> = self.approvals.release_deadlines.iter().collect();
        out.sort_by(|a, b| compare_versions(a.0, b.0));
        out.into_iter()
            .map(|(r, after)| VersionDeadline {
                version: r.clone(),
                after: rfc3339(*after),
                after_secs: *after,
            })
            .collect()
    }

    /// Whether a node on `release` may hold `app`'s data. `None` is a node
    /// whose release is not known yet, which may not.
    #[must_use]
    pub fn release_may_hold(&self, app: &AppRecord, release: Option<&str>) -> bool {
        self.release_may_hold_in(app, release, self.orgs.records.get(&app.org))
    }

    /// [`Self::release_may_hold`] with the app's organization `org` as its shard holds it. A
    /// publisher that approves for it and is another organization is read here.
    #[must_use]
    pub fn release_may_hold_in(
        &self,
        app: &AppRecord,
        release: Option<&str>,
        org: Option<&Org>,
    ) -> bool {
        let publisher = self.publisher_of(self.governing_release(app));
        let governance = self.governance().releases;
        let approver = match publisher {
            Some(p) if governance == Authority::Owner => p,
            _ => &app.org,
        };
        let approved = if governance != Authority::Operator && *approver == app.org {
            org.map(|o| &o.approved_releases)
                .filter(|set| !set.is_empty())
        } else {
            self.approved_for(approver)
        };
        approved.is_none_or(|set| release.is_some_and(|r| set.contains(r)))
    }

    /// Whether a node on `release` may be given the cluster key, which opens
    /// every app's data at rest: every app's approver approved it
    /// ([`Self::release_may_hold`]; the operator is every app's, where it holds
    /// release approvals). A cluster with no app has none to ask.
    ///
    /// Spec: [The cluster key](https://calimero-network.github.io/core/protocol/encryption/#the-cluster-key-k_c)
    #[must_use]
    pub fn release_may_hold_every_app(&self, release: &str) -> bool {
        self.apps
            .records
            .values()
            .all(|app| self.release_may_hold(app, Some(release)))
    }

    /// Whether a node on `release` may vouch for `account` (sign its
    /// sessions): a release the operator approved where it holds release
    /// approvals; else one an organization it belongs to approved (its
    /// personal one, made at sign-up, included). An account none of whose
    /// organizations recorded an approval is unrestricted, as its apps are.
    #[must_use]
    pub fn release_may_serve_account(&self, account: &str, release: &str) -> bool {
        if self.governance().releases == Authority::Operator {
            return self.approvals.operator_releases.is_empty()
                || self.approvals.operator_releases.contains(release);
        }
        let sets: Vec<&BTreeSet<String>> = self
            .orgs
            .records
            .values()
            .filter(|o| o.role(account).is_some())
            .map(|o| &o.approved_releases)
            .filter(|set| !set.is_empty())
            .collect();
        sets.is_empty() || sets.iter().any(|set| set.contains(release))
    }

    /// Forget revocations no token can outlive, exchanged refresh tokens past their expiry
    /// ([`Sessions::prune`]), some expired live ones and, once proofs expire, the expired proofs.
    pub(super) fn prune_sessions(&mut self, now: u64) {
        self.sessions.prune(now);
        self.forget_expired_sign_ins(now);
        self.forget_expired_proofs(now);
    }

    /// Forget some expired live tokens ([`Sessions::forget_expired`]), once the cluster version
    /// brings it.
    fn forget_expired_sign_ins(&mut self, now: u64) {
        if self.cluster_brings(cluster_version::Feature::ExpiredSignIns) {
            self.sessions.forget_expired(now);
        }
    }

    /// Forget the proofs whose session expired by `now` (an entry's own time):
    /// a sign-in that expired by then is refused before its proof is checked
    /// against [`Self::used_proofs`] ([`Self::proofs_forgotten_through`]).
    fn forget_expired_proofs(&mut self, now: u64) {
        // The expiry index from 0 through `now`: the proofs kept for good (no expiry) sort
        // before it, and none after `now` is read.
        let expired = self.used_proofs.find(
            "expiry",
            &[],
            Some(vec![KeyPart::Int(0)]),
            Some(vec![KeyPart::Int(i128::from(now) + 1)]),
        );
        if let Some(through) = expired.iter().filter_map(|(_, at)| *at).max() {
            *self.proofs_forgotten_through = (*self.proofs_forgotten_through).max(through);
        }
        for (proof, _) in expired {
            let _gone = self.used_proofs.remove(&proof);
        }
    }
}

impl SystemState {
    pub fn account_of_credential(&self, cred_id: &str) -> Option<(Account, Credential)> {
        let account = self
            .accounts
            .records
            .get(&self.accounts.credentials.get(cred_id)?)?;
        let cred = account.passkeys.iter().find(|c| c.id == cred_id)?.clone();
        Some((account, cred))
    }

    /// Whether `account` may reach `app` at all: through one of its grants
    /// (`Self::grants_reach`). Nobody without an account does.
    #[must_use]
    pub fn may_reach(&self, app: &AppRecord, account: Option<&str>, org: Option<&Org>) -> bool {
        account.is_some_and(|a| self.grants_reach(app, a, org))
    }

    /// [`Self::may_reach`] reading the app's organization from this state. For a
    /// state that holds the org (tests, and a tenant machine applying its own
    /// org's entry); the gate passes the org from its shard explicitly.
    #[must_use]
    pub fn may_reach_self(&self, app: &AppRecord, account: Option<&str>) -> bool {
        self.may_reach(app, account, self.orgs.records.get(&app.org))
    }

    /// [`Self::is_guest`] reading the app's organization from this state.
    #[must_use]
    pub fn is_guest_self(&self, app: &AppRecord, account: &str) -> bool {
        self.is_guest(app, account, self.orgs.records.get(&app.org))
    }

    /// [`Self::receives`] reading the app's organization from this state.
    #[must_use]
    pub fn receives_self(
        &self,
        app: &AppRecord,
        audience: &Audience,
        emitter: Option<&str>,
        account: Option<&str>,
    ) -> bool {
        self.receives(
            app,
            audience,
            emitter,
            account,
            self.orgs.records.get(&app.org),
        )
    }

    /// Whether the release `source` runs lists `method` of `target`'s package under
    /// `uses.<ref>.methods`. An app with no release, or a target with none, lists nothing.
    #[must_use]
    pub fn declaration(&self, source: &AppRecord, target: &AppRecord, method: &str) -> Declaration {
        let (Some(from), Some(to)) = (self.running_release(source), self.running_release(target))
        else {
            return Declaration::Unlisted;
        };
        let Some(release) =
            (self.packages.records.get(&from.package)).and_then(|p| p.versions.get(&from.version))
        else {
            return Declaration::Unrecorded;
        };
        let mut uses = release.uses.values().filter(|u| u.package == to.package);
        let mut unrecorded = false;
        for u in uses.by_ref() {
            match &u.methods {
                Some(m) if m.iter().any(|x| x == method) => return Declaration::Listed,
                Some(_) => {}
                None => unrecorded = true,
            }
        }
        if unrecorded {
            Declaration::Unrecorded
        } else {
            Declaration::Unlisted
        }
    }

    /// Whether `account` lets `source`'s runs for them call `method` of `target` as them.
    #[must_use]
    pub fn delegates(&self, account: &str, source: &str, target: &str, method: &str) -> bool {
        self.apps
            .delegations
            .get(account)
            .and_then(|s| s.get(source))
            .and_then(|t| t.get(target))
            .is_some_and(|m| m.iter().any(|x| x == method))
    }

    /// [`Self::may_reach`] for a signed-in `a`: [`Grant::Anyone`] admits every account.
    /// Someone outside the organization reaches it as a guest
    /// ([`Self::guest_reaches`]: named here, or on the instance whose unit made it, while both
    /// switches allow), or, named in an organization flagged personal, as a personal app's list
    /// did. A member reaches it as its owner (while in a team it admits, when it admits teams
    /// only) or through a grant: the organization (an `app_only` guest of it never), a team
    /// they are in, or their name; a name, and the owner of an instance only names admit, only
    /// while they are in the package's app team where it has one.
    fn grants_reach(&self, app: &AppRecord, a: &str, org: Option<&Org>) -> bool {
        let grants = app.access.grants();
        if app.access.anyone() {
            return true;
        }
        // The app's organization comes from its shard (its tenant group when the
        // control plane is sharded), not from `self`, which holds the fleet,
        // packages and guest records this still reads
        // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        let Some(o) = org else {
            return false;
        };
        if o.role(a).is_none() {
            return (o.personal && app.access.names(a)) || self.guest_reaches(app, a, org);
        }
        let in_app_team = || {
            self.app_team_of(app, org)
                .is_none_or(|team| o.in_team(a, &team.team_id))
        };
        if a == app.owner
            && self.owner_in_team(app, a, org)
            && (!app.access.named_only() || in_app_team())
        {
            return true;
        }
        grants.iter().any(|g| match g {
            Grant::Org => !o.app_only(a),
            Grant::Team { team } => o.in_team(a, team),
            Grant::Account { account, .. } => account == a && in_app_team(),
            Grant::Anyone => true,
            // A site admits its sessions, and a link its visitors: never an account.
            Grant::Site | Grant::Link(_) => false,
        })
    }

    /// The app team of `app`'s package in its organization `org` (its shard's),
    /// if both are there. `self` provides the package the app instances.
    #[must_use]
    pub fn app_team_of<'a>(&self, app: &AppRecord, org: Option<&'a Org>) -> Option<&'a Team> {
        let o = org?;
        o.app_team(self.package_of(app)?)
    }

    /// Whether `account` (`None`: anonymous) receives an event of `app` sent to
    /// `audience` by `emitter`: it must still reach the app, and be in the
    /// audience as the system state stands at this moment, so a removed member
    /// stops receiving at once.
    #[must_use]
    pub fn receives(
        &self,
        app: &AppRecord,
        audience: &Audience,
        emitter: Option<&str>,
        account: Option<&str>,
        org: Option<&Org>,
    ) -> bool {
        self.may_reach(app, account, org) && self.hears(app, audience, emitter, account, org)
    }

    /// [`Self::receives`] for an `account` already judged to reach `app` (a site's session,
    /// which no grant to its account admits): whether it is in `audience`.
    #[must_use]
    pub fn hears(
        &self,
        app: &AppRecord,
        audience: &Audience,
        emitter: Option<&str>,
        account: Option<&str>,
        org: Option<&Org>,
    ) -> bool {
        // Every audience below names the app's own organization, which comes
        // from its shard; an event cannot address another organization's roster.
        let org = |id: &str| (app.org == id).then_some(org).flatten();
        match (audience, account) {
            (Audience::All, _) => true,
            (_, None) => false,
            (Audience::Caller, Some(a)) => emitter == Some(a),
            (Audience::Accounts { accounts }, Some(a)) => accounts.iter().any(|x| x == a),
            (Audience::Team { team }, Some(a)) => org(&app.org).is_some_and(|o| o.in_team(a, team)),
            (Audience::OrgMembers { org: id }, Some(a)) => {
                org(id).is_some_and(|o| o.role(a).is_some_and(|r| r >= OrgRole::Member))
            }
            (Audience::OrgAdmins { org: id }, Some(a)) => {
                org(id).is_some_and(|o| o.role(a).is_some_and(|r| r >= OrgRole::Admin))
            }
            // Visitors only: no account is one.
            (Audience::Visitors { .. }, Some(_)) => false,
        }
    }

    /// Whether the public link visitor with `key` hears an event sent to `audience`, whose run a
    /// visitor with key `emitter` ran (if one did): one addressed to its key, or a `caller` event
    /// of its own run. A visitor never hears `all` or any account's audience
    /// ([Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors)).
    #[must_use]
    pub fn visitor_hears(audience: &Audience, emitter: Option<&str>, key: &str) -> bool {
        match audience {
            Audience::Visitors { keys } => keys.iter().any(|k| k == key),
            Audience::Caller => emitter == Some(key),
            _ => false,
        }
    }

    /// [`Self::team_apps`] reading the organization from its own shard (its
    /// tenant group when sharded): the team structure is the organization's, the
    /// app directory it filters is root's (`self`)
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    #[must_use]
    pub fn team_apps_at(&self, org: Option<&Org>, team: &str) -> Vec<AppId> {
        let Some(o) = org.filter(|o| o.teams.contains_key(team)) else {
            return Vec::new();
        };
        let gone = o.subtree(team);
        self.apps
            .records.values()
            // Every team it admits is going: an instance that keeps another way in (another
            // team, a grant to the organization) stays and loses only those grants.
            .filter(|a| {
                let teams = a.access.teams();
                a.org == o.org_id
                    && !teams.is_empty()
                    && !a.access.org_wide()
                    && teams.into_iter().all(|t| gone.contains(t))
            })
            .map(|a| a.app_id.clone())
            .collect()
    }

    /// Whether `account` may make another API key: it exists and is below
    /// `maxApiKeysPerAccount`.
    ///
    /// # Errors
    /// Why not, as `CreateApiKey` refuses it.
    pub fn api_key_room(&self, account: &str) -> Result<(), Rejection> {
        if !self.accounts.records.contains_key(account) {
            return Err("unknown account".into());
        }
        let keys = self
            .accounts
            .api_keys
            .values()
            .filter(|k| k.account == account)
            .count();
        if keys >= self.fleet.quotas.max_api_keys_per_account as usize {
            return Err(Rejection::quota("API keys"));
        }
        Ok(())
    }

    /// Records `entry` in `account`'s activity ([`Accounts::activity`]); none
    /// for an account the state does not hold.
    pub fn record_activity(&mut self, account: &str, entry: crate::types::ActivityEntry) {
        if self.accounts.records.contains_key(account) {
            crate::types::record_activity(
                &mut self
                    .accounts
                    .activity
                    .entry(account.to_owned())
                    .or_default(),
                entry,
            );
        }
    }

    #[must_use]
    pub fn is_org_admin(&self, org: Option<&Org>, account: &str) -> bool {
        org.and_then(|o| o.role(account))
            .is_some_and(|r| r >= OrgRole::Admin)
    }

    /// [`Self::is_org_admin`] reading `org` from this state (apply, tests).
    #[must_use]
    pub fn is_org_admin_self(&self, org: &str, account: &str) -> bool {
        self.is_org_admin(self.orgs.records.get(org), account)
    }

    /// [`Self::manages_apps`] reading `org` from this state.
    #[must_use]
    pub fn manages_apps_self(&self, org: &str, account: &str, team: Option<&str>) -> bool {
        self.manages_apps(self.orgs.records.get(org), account, team)
    }

    /// [`Self::manages_access`] reading `org` from this state.
    #[must_use]
    pub fn manages_access_self(&self, org: &str, actor: &str, access: &Access) -> bool {
        self.manages_access(self.orgs.records.get(org), actor, access)
    }

    /// [`Self::may_set_access`] reading the app's org from this state.
    #[must_use]
    pub fn may_set_access_self(&self, app: &AppRecord, to: &Access, actor: &str) -> bool {
        self.may_set_access(app, to, actor, self.orgs.records.get(&app.org))
    }

    /// [`Self::owner_acts`] reading the app's org from this state.
    #[must_use]
    pub fn owner_acts_self(&self, app: &AppRecord, account: &str) -> bool {
        self.owner_acts(app, account, self.orgs.records.get(&app.org))
    }

    /// [`Self::sees_invite`] reading the invite's org from this state.
    #[must_use]
    pub fn sees_invite_self(&self, inv: &Invite, actor: &str) -> bool {
        self.sees_invite(inv, actor, self.orgs.records.get(&inv.org))
    }
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    hex::decode(s).ok()?.try_into().ok()
}

/// The subject a decision over `scope` names, as the API states it.
fn scope_subject(scope: &ReleaseScope, _actor: &str) -> String {
    match scope {
        ReleaseScope::Org { org } => format!("org:{org}"),
        ReleaseScope::Cluster => "cluster".to_owned(),
    }
}

/// Judge the proof a decision carries before it applies:
/// a person's passkey consent over exactly this change, or the operator's
/// signature over it. Answers what marks the proof used, if it carries one.
/// Every node reaches the same answer from the same state, so a forged or
/// missing proof is refused on every replica, whoever proposed it.
///
/// # Errors
/// The proof is missing, does not verify, was used before, or states
/// another change.
pub fn authorize(s: &SystemState, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    authorize_at(s, cmd).map(|(used, _)| used)
}

/// [`authorize`], with when the operator's decision was taken
/// ([`SystemState::operator_time`]); 0 for a command that spends no operator statement.
fn authorize_at(s: &SystemState, cmd: &SystemCmd) -> Result<(Option<String>, u64), Rejection> {
    let proofs = Proofs::over(s);
    joint::refuse_unsigned(s, cmd)?;
    let used = match cmd.area() {
        Area::Fleet => fleet::authorize(&proofs, cmd),
        Area::Packages => packages::authorize(&proofs, cmd),
        Area::Apps => apps::authorize(&proofs, cmd),
        Area::Compute => compute::authorize(&proofs, cmd),
        Area::Accounts => accounts::authorize(&proofs, cmd),
        Area::Sessions => sessions::authorize(&proofs, cmd),
        Area::Recovery => recovery::authorize(&proofs, cmd),
        Area::Approvals => approvals::authorize(&proofs, cmd),
        Area::Deployments => deployments::authorize(&proofs, cmd),
        Area::SignUp => sign_up::authorize(&proofs, cmd),
        Area::Orgs => orgs::authorize(&proofs, cmd),
        Area::Updates => updates::authorize(&proofs, cmd),
    }?;
    Ok((used, proofs.taken_at.get()))
}

/// The checks a command's proof is judged with ([`authorize`]), over the
/// state it applies to.
struct Proofs<'a> {
    s: &'a SystemState,
    /// When the operator's statement judged here was taken ([`Self::fresh_operator`]).
    taken_at: std::cell::Cell<u64>,
}

impl<'a> Proofs<'a> {
    const fn over(s: &'a SystemState) -> Self {
        Self {
            s,
            taken_at: std::cell::Cell::new(0),
        }
    }

    /// `actor`'s passkey consent, verified under a passkey the account has; a joint account's
    /// is its members' ([`joint::verify`]).
    fn consent_of(
        &self,
        actor: &str,
        consent: &Value,
    ) -> Result<(crate::proof::Statement, String), &'static str> {
        let account = self
            .s
            .accounts
            .records
            .get(actor)
            .ok_or("unknown account")?;
        if let Some(rule) = &account.joint {
            return joint::verify(self.s, actor, rule, consent);
        }
        crate::proof::verify_consent(consent, &account.passkeys)
    }

    /// The operator's signature, under the key recorded at genesis, of any age and nonce: a move
    /// under way goes on with the one it spent.
    fn operator(
        &self,
        proof: &Value,
    ) -> Result<(crate::proof::OperatorProof, String), &'static str> {
        crate::proof::verify_operator(proof, self.s.fleet.operator_key.as_ref(), false)
    }

    /// The operator's signature, neither used before nor expired by the group's own time
    /// ([`SystemState::operator_time`]).
    fn fresh_operator(
        &self,
        proof: &Value,
    ) -> Result<(crate::proof::Statement, String), &'static str> {
        let (proof, used) = self.operator(proof)?;
        if self
            .s
            .cluster_brings(cluster_version::Feature::OperatorStatements)
        {
            let expires = proof.statement.expires_at()?;
            if proof.at.max(*self.s.operator_time) > expires {
                return Err(OPERATOR_STATEMENT_EXPIRED);
            }
            // `at` is not signed, so the time it moves is bounded by the expiry, which is.
            let signed = expires.saturating_sub(crate::proof::OPERATOR_STATEMENT_SECS);
            self.taken_at.set(proof.at.min(signed));
        }
        self.fresh((proof.statement, used))
    }

    /// A proof not used before.
    fn fresh(
        &self,
        (statement, used): (crate::proof::Statement, String),
    ) -> Result<(crate::proof::Statement, String), &'static str> {
        if self.s.used_proofs.contains_key(&used) {
            return Err("that consent was used already");
        }
        Ok((statement, used))
    }

    /// The statement says exactly this change.
    #[allow(clippy::unused_self, reason = "read beside the other checks")]
    fn states(
        &self,
        st: &crate::proof::Statement,
        subject: &str,
        method: &str,
        args: &dyn Fn(&Value) -> bool,
    ) -> Result<(), &'static str> {
        if st.subject == subject && st.method == method && args(&st.args()) {
            Ok(())
        } else {
            Err("the consent is for another change")
        }
    }

    /// The operator's signature, not used before, stating `method` on the
    /// cluster with arguments `accepts` takes.
    fn operator_signed(
        &self,
        proof: &Value,
        method: &str,
        accepts: &dyn Fn(&Value) -> bool,
    ) -> Result<Option<String>, Rejection> {
        let (statement, used) = self.fresh_operator(proof)?;
        self.states(&statement, "cluster", method, accepts)?;
        Ok(Some(used))
    }

    /// A deployer grant or revocation: the operator's signature while it
    /// grants deployers, else the passkey consent of the account acting for
    /// the cluster's owner; never the other one's.
    fn deployer_proof(
        &self,
        actor: &str,
        proof: Option<&Value>,
        consent: Option<&Value>,
    ) -> Result<(crate::proof::Statement, String), &'static str> {
        match (self.s.deployers_owner(), proof, consent) {
            (None, Some(proof), None) if actor == OPERATOR => self.fresh_operator(proof),
            (None, ..) => Err("the operator grants this cluster's deployers, with its signature"),
            (Some(_), None, Some(consent)) => self.fresh(self.consent_of(actor, consent)?),
            (Some(_), ..) => Err("this cluster's owner grants its deployers, with a passkey"),
        }
    }

    /// The sign-up policy and sign-up invites: the same two parties.
    fn sign_up_proof(
        &self,
        actor: &str,
        proof: Option<&Value>,
        consent: Option<&Value>,
    ) -> Result<(crate::proof::Statement, String), &'static str> {
        match (self.s.deployers_owner(), proof, consent) {
            (None, Some(proof), None) if actor == OPERATOR => self.fresh_operator(proof),
            (None, ..) => Err("the operator runs this cluster's sign-up, with its signature"),
            (Some(_), None, Some(consent)) => self.fresh(self.consent_of(actor, consent)?),
            (Some(_), ..) => Err("this cluster's owner runs its sign-up, with a passkey"),
        }
    }
}

/// The area a [`SystemCmd`] belongs to: the module under `system/` that
/// judges its proof and applies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    /// The fleet: nodes, quotas, pools, genesis, the cluster version (`system/fleet.rs`).
    Fleet,
    /// Bundles, package releases, publishers and package origins (`system/packages.rs`).
    Packages,
    /// The app directory: instances, upgrades, transfers, moves, replicas, restores (`system/apps.rs`).
    Apps,
    /// The compute queue and file-byte charges (`system/compute.rs`).
    Compute,
    /// Accounts, passkeys and API keys (`system/accounts.rs`).
    Accounts,
    /// Refresh tokens, their exchange and reuse, and revoked sessions (`system/sessions.rs`).
    Sessions,
    /// Account and organization recovery (`system/recovery.rs`).
    Recovery,
    /// Release approvals, release deadlines and outbound approvals (`system/approvals.rs`).
    Approvals,
    /// Deployers, the cluster's owner, deployments and the operator's secrets (`system/deployments.rs`).
    Deployments,
    /// The sign-up policy and sign-up invites (`system/sign_up.rs`).
    SignUp,
    /// Organizations, members, teams and invites (`system/orgs.rs`).
    Orgs,
    /// Update policies and first approvals of red updates (`system/updates.rs`).
    Updates,
}

impl SystemCmd {
    /// The area this command belongs to; every command names one.
    pub const fn area(&self) -> Area {
        match self {
            Self::RegisterNode { .. } => Area::Fleet,
            Self::RemoveNode { .. } | Self::DrainNode { .. } | Self::SetJobNodeSlots { .. } => {
                Area::Fleet
            }
            Self::PutBundle { .. } => Area::Packages,
            Self::InstallPackage { .. } => Area::Packages,
            Self::UninstallPackage { .. } => Area::Packages,
            Self::CreateApp { .. } => Area::Apps,
            Self::UpgradeApp { .. } => Area::Apps,
            Self::SetUpgradePolicy { .. } => Area::Updates,
            Self::ApproveUpgrade { .. } => Area::Updates,
            Self::UndoUpgrade { .. } => Area::Updates,
            Self::TransferApp { .. } | Self::SpendJointExport { .. } => Area::Apps,
            Self::MoveApp { .. } => Area::Apps,
            Self::ReleaseApp { .. } | Self::KeepApp { .. } | Self::LandApp { .. } => Area::Apps,
            Self::SetDelegation { .. } => Area::Apps,
            Self::LinkApp { .. } => Area::Apps,
            Self::SetEmbedSites { .. } => Area::Apps,
            Self::DeleteApp { .. } => Area::Apps,
            Self::ChargeFileBytes { .. } => Area::Compute,
            Self::AcquireRun { .. } => Area::Compute,
            Self::ReleaseRun { .. } => Area::Compute,
            Self::SetReplicas { .. } => Area::Apps,
            Self::ReportDifference { .. }
            | Self::NoteAgreement { .. }
            | Self::DecideDifference { .. } => Area::Apps,
            Self::RestoreApp { .. } => Area::Apps,
            Self::FinishRestore { .. } => Area::Apps,
            Self::SetAccess { .. } => Area::Apps,
            Self::CreateAccount { .. } => Area::Accounts,
            Self::AddPasskey { .. } => Area::Accounts,
            Self::RemovePasskey { .. } => Area::Accounts,
            Self::RevokeAllSessions { .. } => Area::Sessions,
            Self::RefreshReused { .. } => Area::Sessions,
            Self::PutSession { .. }
            | Self::MoveSession { .. }
            | Self::RevokeShardSessions { .. } => Area::Sessions,
            Self::NoteSignIn { .. } => Area::Accounts,
            Self::SetSignCount { .. } => Area::Accounts,
            Self::CreateApiKey { .. } => Area::Accounts,
            Self::RevokeApiKey { .. } => Area::Accounts,
            Self::SetAccountRecoveryKey { .. } => Area::Recovery,
            Self::RemoveAccountRecoveryKey { .. } => Area::Recovery,
            Self::StartAccountRecovery { .. } => Area::Recovery,
            Self::CancelAccountRecovery { .. } => Area::Recovery,
            Self::FinishAccountRecovery { .. } => Area::Recovery,
            Self::CancelAccountChange { .. } | Self::FinishAccountChange { .. } => Area::Accounts,
            Self::CreateJointAccount { .. }
            | Self::AcceptJointAccount { .. }
            | Self::ApproveJointAction { .. }
            | Self::WithdrawJointApproval { .. } => Area::Accounts,
            Self::SetBackupKey { .. } => Area::Recovery,
            Self::ImportHolder { .. } => Area::Recovery,
            Self::CreateRefresh { .. } => Area::Sessions,
            Self::UseRefresh { .. } => Area::Sessions,
            Self::OpenAppSession { .. } => Area::Sessions,
            Self::RevokeSession { .. } => Area::Sessions,
            Self::SetQuotas { .. } => Area::Fleet,
            Self::SetOrgQuotas { .. } => Area::Fleet,
            Self::SetPools { .. } => Area::Fleet,
            Self::SetPriceTable { .. } => Area::Fleet,
            Self::SetJointAccounts { .. } => Area::Fleet,
            Self::CreateOrg { .. } => Area::Orgs,
            Self::RenameOrg { .. } => Area::Orgs,
            Self::Genesis { .. } => Area::Fleet,
            Self::SetClusterVersion { .. } => Area::Fleet,
            Self::SetOperatorRelease { .. } => Area::Approvals,
            Self::SetReleaseApproval { .. } => Area::Approvals,
            Self::BindPublisher { .. }
            | Self::HandOverPackage { .. }
            | Self::SetAppNames { .. } => Area::Packages,
            Self::SetReleaseDeadline { .. } => Area::Approvals,
            Self::GrantDeployer { .. } => Area::Deployments,
            Self::RevokeDeployer { .. } => Area::Deployments,
            Self::SetDeploymentsGranted { .. } => Area::Deployments,
            Self::SetSignUp { .. } => Area::SignUp,
            Self::CreateSignUpInvite { .. } => Area::SignUp,
            Self::RevokeSignUpInvite { .. } => Area::SignUp,
            Self::SetClusterOwner { .. } => Area::Deployments,
            Self::CreateDeployment { .. } => Area::Deployments,
            Self::OfferApp { .. } => Area::Deployments,
            Self::WithdrawApp { .. } => Area::Deployments,
            Self::AddPackageOrigin { .. } => Area::Packages,
            Self::RemovePackageOrigin { .. } => Area::Packages,
            Self::AddAppOrigin { .. } | Self::RemoveAppOrigin { .. } => Area::Packages,
            Self::DeleteDeployment { .. } => Area::Deployments,
            Self::OfferDeployment { .. }
            | Self::AcceptDeployment { .. }
            | Self::CancelDeploymentTransfer { .. } => Area::Deployments,
            Self::SetDeploymentSecret { .. } => Area::Deployments,
            Self::ClearDeploymentSecret { .. } => Area::Deployments,
            Self::SetDeploymentGate { .. } => Area::Deployments,
            Self::SetDeploymentSignUp { .. } => Area::Deployments,
            Self::SetInstanceCap { .. }
            | Self::ReserveInstance { .. }
            | Self::ReleaseInstance { .. } => Area::Deployments,
            Self::SetOperatorSecret { .. }
            | Self::ClearOperatorSecret { .. }
            | Self::GrantOperatorSecret { .. }
            | Self::RevokeOperatorSecret { .. }
            | Self::NoteOperatorSecretUse { .. } => Area::Deployments,
            Self::SetOutboundApproval { .. } | Self::SetManagedPackage { .. } => Area::Approvals,
            Self::SetEgress { .. } => Area::Approvals,
            Self::DeleteOrg { .. } => Area::Orgs,
            Self::SeedTenant { .. } | Self::RestoreTenant { .. } => Area::Orgs,
            Self::SyncTenantMarks { .. } => Area::Orgs,
            Self::SyncTenantRoot { .. } | Self::MirrorTenant { .. } => Area::Orgs,
            Self::MarkGroupsFormed { .. } | Self::FoundGroup { .. } => Area::Orgs,
            Self::NoteGroupVoters { .. } => Area::Orgs,
            Self::BindInvite { .. } | Self::UnbindInvite { .. } => Area::Orgs,
            Self::SetOrgMetadata { .. } => Area::Orgs,
            Self::SetMemberMetadata { .. } => Area::Orgs,
            Self::SetAppMetadata { .. } => Area::Apps,
            Self::SetPasskeyLabel { .. } => Area::Accounts,
            Self::UpgradeFailed { .. } => Area::Apps,
            Self::StartUpgradeRun { .. } => Area::Apps,
            Self::FinishUpgradeRun { .. } => Area::Apps,
            Self::NoteRunOutcome { .. } => Area::Apps,
            Self::SetAlias { .. } => Area::Apps,
            Self::SetOrgRole { .. } => Area::Orgs,
            Self::RemoveOrgMember { .. } => Area::Orgs,
            Self::CreateTeam { .. } => Area::Orgs,
            Self::SetTeamMember { .. } => Area::Orgs,
            Self::SetTeamMembers { .. } => Area::Orgs,
            Self::UpdateTeam { .. } => Area::Orgs,
            Self::DeleteTeam { .. } => Area::Orgs,
            Self::SetCapabilities { .. } => Area::Orgs,
            Self::SetAllApps { .. } => Area::Orgs,
            Self::SetDefaultCapabilities { .. } => Area::Orgs,
            Self::RemoveTeamMember { .. } => Area::Orgs,
            Self::RemoveTeamMembers { .. } => Area::Orgs,
            Self::CreateInvite { .. } => Area::Orgs,
            Self::RedeemInvite { .. } => Area::Orgs,
            Self::RevokeInvite { .. } => Area::Orgs,
            Self::SetOrgSettings { .. } => Area::Orgs,
            Self::CreateAppInvite { .. } => Area::Apps,
            Self::RevokeAppInvite { .. } => Area::Apps,
            Self::RedeemAppInvite { .. } => Area::Apps,
            Self::CreatePublicLink { .. } => Area::Apps,
            Self::RevokePublicLink { .. } => Area::Apps,
            Self::SetPublicLinkBodies { .. } => Area::Apps,
            Self::ScopeApps { .. } => Area::Orgs,
            Self::SetRecoveryKey { .. } => Area::Recovery,
            Self::StartRecovery { .. } => Area::Recovery,
            Self::CancelRecovery { .. } => Area::Recovery,
            Self::FinishRecovery { .. } => Area::Recovery,
        }
    }

    /// The shard a command's state belongs to ([`shard::Scope`]) — the first,
    /// behaviour-preserving half of tenant routing. A command that names an
    /// organization routes to that org's shard; one that names an app routes to
    /// the app's org (resolved from root state at propose). `CreateOrg` and
    /// `DeleteOrg` are root lifecycle operations — root owns the tenant-group
    /// registry. Everything else — the fleet, the package registry, cluster
    /// governance, account identity and recovery, and the session/invite
    /// commands that still need their org field (the session-sharding slice adds
    /// it) — stays on root. Nothing moves until the gate turns on and tenant
    /// groups exist (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    pub fn scope(&self) -> shard::Scope {
        self.scope_of()
    }

    /// Whether this command applies on its organization's tenant group: every command of the areas moved there (`shard::flipped`:
    /// the organization's structure, its apps and their updates), and the
    /// organization-scoped commands of the governance areas that write the
    /// organization's or its apps' records (egress, its release and outbound
    /// approvals, its recovery key and recoveries). Root keeps everything else
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    #[must_use]
    pub fn on_tenant(&self) -> bool {
        if shard::flipped(self.area()) {
            return true;
        }
        matches!(
            self,
            Self::SetEgress { .. }
                | Self::SetReleaseApproval {
                    scope: ReleaseScope::Org { .. },
                    ..
                }
                | Self::SetOutboundApproval {
                    scope: ReleaseScope::Org { .. },
                    ..
                }
                | Self::SetRecoveryKey { .. }
                | Self::StartRecovery { .. }
                | Self::CancelRecovery { .. }
                | Self::FinishRecovery { .. }
        )
    }

    /// The session group this command applies on once sessions shard
    /// ([`shard::session_shard`]): the session family's commands, by the
    /// session they open, exchange or revoke. `None` for any other command.
    #[must_use]
    pub fn session_group(&self) -> Option<u32> {
        match self {
            Self::CreateRefresh { record, .. }
            | Self::UseRefresh { record, .. }
            | Self::OpenAppSession { record, .. }
            | Self::PutSession { record, .. } => Some(shard::session_shard(&record.session)),
            Self::RevokeSession { session, .. }
            | Self::MoveSession { session, .. }
            | Self::RefreshReused {
                session: Some(session),
                ..
            } => Some(shard::session_shard(session)),
            Self::RefreshReused {
                session: None,
                shard: Some(shard),
                ..
            } => (*shard < shard::SESSION_SHARDS).then_some(*shard),
            Self::RevokeShardSessions { shard, .. }
            | Self::SyncTenantRoot {
                session: Some(shard),
                ..
            }
            | Self::SyncTenantMarks {
                session: Some(shard),
                ..
            } => Some(*shard),
            _ => None,
        }
    }

    /// The shard this command applies on: its session's group, its
    /// organization's tenant group (read from `s`, [`Self::tenant_in`]), or root.
    #[must_use]
    pub fn shard_in(&self, s: &SystemState) -> shard::ShardId {
        if let Some(k) = self.session_group() {
            return shard::ShardId::Session(k);
        }
        shard::shard_for(self.tenant_in(s))
    }

    /// The organization whose tenant group applies this command
    /// ([`Self::on_tenant`]), an app's or an invite's read from `s`: root's
    /// mirror where a write is routed, the tenant's own records where it
    /// applies. `None` for a command root applies, or whose app is unknown in `s`.
    #[must_use]
    pub fn tenant_in(&self, s: &SystemState) -> Option<OrgId> {
        use shard::Scope;
        if !self.on_tenant() {
            return None;
        }
        shard::tenant_of(&self.scope(), |scope| match scope {
            Scope::OfApp(id) => s.apps.records.get(id).map(|a| a.org.clone()),
            Scope::OfAppInvite(key) => s
                .apps
                .app_invites
                .get(key)
                .and_then(|i| s.apps.records.get(&i.app))
                .map(|a| a.org.clone()),
            _ => None,
        })
    }

    fn scope_of(&self) -> shard::Scope {
        use shard::Scope;
        match self {
            // Org structure, teams, invites, org-scoped governance and recovery.
            Self::RenameOrg { org, .. }
            | Self::SetOrgMetadata { org, .. }
            | Self::SetMemberMetadata { org, .. }
            | Self::SetOrgRole { org, .. }
            | Self::RemoveOrgMember { org, .. }
            | Self::CreateTeam { org, .. }
            | Self::SetTeamMember { org, .. }
            | Self::SetTeamMembers { org, .. }
            | Self::UpdateTeam { org, .. }
            | Self::DeleteTeam { org, .. }
            | Self::SetCapabilities { org, .. }
            | Self::SetAllApps { org, .. }
            | Self::SetDefaultCapabilities { org, .. }
            | Self::RemoveTeamMember { org, .. }
            | Self::RemoveTeamMembers { org, .. }
            | Self::RevokeInvite { org, .. }
            | Self::SetOrgSettings { org, .. }
            | Self::ScopeApps { org, .. }
            | Self::SetEgress { org, .. }
            | Self::StartUpgradeRun { org, .. }
            | Self::FinishUpgradeRun { org, .. }
            | Self::NoteRunOutcome { org, .. }
            | Self::SetUpgradePolicy { org, .. }
            | Self::SetRecoveryKey { org, .. }
            | Self::StartRecovery { org, .. }
            | Self::CancelRecovery { org, .. }
            | Self::FinishRecovery { org, .. } => Scope::Org(org.clone()),
            // Seeded into the organization's own tenant group.
            Self::SeedTenant { org, .. } => Scope::Org(org.org_id.clone()),
            Self::RestoreTenant { org, .. } => Scope::Org(org.clone()),
            Self::SyncTenantMarks { org, .. } | Self::SyncTenantRoot { org, .. } => {
                Scope::Org(org.clone())
            }
            // Root's mirror of a tenant is root's own state.
            Self::MirrorTenant { .. } => Scope::Cluster,
            // An invite and its redemption live in the organization's tenant
            // group: the invite carries its org directly; the redemption's org is
            // resolved from the root `invite_org` directory at propose and baked
            // in (`None`: cluster-routed to root, where the invite is not).
            Self::CreateInvite { invite, .. } => Scope::Org(invite.org.clone()),
            Self::RedeemInvite { org: Some(org), .. } => Scope::Org(org.clone()),
            // The invite routing directory is cluster-wide root state.
            Self::BindInvite { .. } | Self::UnbindInvite { .. } => Scope::Cluster,
            // A new app carries its org directly.
            Self::CreateApp { app, .. } => Scope::Org(app.org.clone()),
            // An organization's release and outbound approvals; the operator's
            // (`ReleaseScope::Cluster`) are root's.
            Self::SetReleaseApproval {
                scope: ReleaseScope::Org { org },
                ..
            }
            | Self::SetOutboundApproval {
                scope: ReleaseScope::Org { org },
                ..
            } => Scope::Org(org.clone()),
            // A move applies on the target once the source's records are baked in.
            Self::MoveApp {
                to_org,
                source: Some(_),
                ..
            } => Scope::Org(to_org.clone()),
            // By the source it names: root may name the target already.
            Self::ReleaseApp {
                judged: Some(judged),
                ..
            } => Scope::Org(judged.app.org.clone()),
            Self::KeepApp { org, .. } | Self::LandApp { org, .. } => Scope::Org(org.clone()),
            Self::ReleaseApp { app_id, .. } => Scope::OfApp(app_id.clone()),
            // An instance's invites and links live with the instance.
            Self::CreateAppInvite { invite, .. } => Scope::OfApp(invite.app.clone()),
            Self::CreatePublicLink { link, .. } => Scope::OfApp(link.app.clone()),
            Self::RedeemAppInvite { invite_key, .. } => Scope::OfAppInvite(invite_key.clone()),
            // Commands on an existing app → the app's owning org (resolved from
            // the root directory at propose).
            Self::UpgradeApp { app_id, .. }
            | Self::ApproveUpgrade { app_id, .. }
            | Self::UndoUpgrade { app_id, .. }
            | Self::TransferApp { app_id, .. }
            | Self::SpendJointExport { app_id, .. }
            | Self::MoveApp { app_id, .. }
            | Self::DeleteApp { app_id, .. }
            | Self::SetReplicas { app_id, .. }
            | Self::RestoreApp { app_id, .. }
            | Self::FinishRestore { app_id, .. }
            | Self::SetAccess { app_id, .. }
            | Self::LinkApp { app_id, .. }
            | Self::SetEmbedSites { app_id, .. }
            | Self::SetAppMetadata { app_id, .. }
            | Self::UpgradeFailed { app_id, .. }
            | Self::RevokeAppInvite { app_id, .. }
            | Self::RevokePublicLink { app_id, .. }
            | Self::SetPublicLinkBodies { app_id, .. }
            | Self::ChargeFileBytes { app_id, .. } => Scope::OfApp(app_id.clone()),
            // Fleet, packages, compute queue, cluster governance, sign-up,
            // account identity + recovery, and the session/invite commands whose
            // org field is added by a later slice: all root for now.
            _ => Scope::Cluster,
        }
    }
}

/// What a person consents to when creating an API key: every field of the
/// record but the account (the statement's subject), and the hash of the
/// key, so the log cannot record another key under the same consent.
#[must_use]
pub fn api_key_args(
    hash: &str,
    record: &ApiKeyRecord,
    then: &[crate::types::SignedFollowUp],
) -> Value {
    let mut args = json!({
        "hash": hash,
        "keyId": record.key_id,
        "label": record.label,
        "apps": record.apps,
        "methods": record.methods,
        "readOnly": record.read_only,
        "allowConfirm": record.allow_confirm,
        "expiresAt": record.expires_at,
    });
    // Only an upgrade key states its scope: every other key's consent reads
    // the bytes it did before upgrade keys.
    if let (Some(scope), Some(obj)) = (&record.upgrades, args.as_object_mut()) {
        let _prev = obj.insert("upgrades".to_owned(), json!(scope));
    }
    // Likewise a pipeline scope, which only a key made on 1.0.0-rc.45 or earlier carries.
    if let (Some(pipelines), Some(obj)) = (&record.legacy_pipelines, args.as_object_mut()) {
        let _prev = obj.insert("pipelines".to_owned(), json!(pipelines));
    }
    // Likewise a package key's package and organization.
    if let Some(obj) = args.as_object_mut() {
        for (name, limit) in [("package", &record.package), ("org", &record.org)] {
            if let Some(limit) = limit {
                let _prev = obj.insert(name.to_owned(), json!(limit));
            }
        }
    }
    // Likewise `then`, stated only by a key made with follow-up calls.
    if let Some(obj) = args.as_object_mut().filter(|_| !then.is_empty()) {
        let _prev = obj.insert("then".to_owned(), json!(then));
    }
    args
}

impl SystemCmd {
    /// When the session a sign-in or a sign-up opens expires, as its passkey
    /// signed it ([`sign_in_args`], [`account_args`]): when its proof may be
    /// forgotten (its value in [`SystemState::used_proofs`]).
    #[must_use]
    pub const fn signed_session_expiry(&self) -> Option<u64> {
        match self {
            Self::CreateRefresh { record, .. } => Some(record.expires_at),
            Self::CreateAccount {
                refresh: Some(grant),
                ..
            } => Some(grant.record.expires_at),
            _ => None,
        }
    }
}

/// A refresh token as the log keeps it: under its hash, with its record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshGrant {
    pub hash: String,
    pub record: RefreshRecord,
}

/// What a sign-in's challenge states (`session / __sign_in`): the refresh
/// token it opens, by hash and key, its session and its expiry. Made before
/// the passkey is asked, so it names no account: the passkey that signs it
/// names the account, and must be the one the record names.
#[must_use]
pub fn sign_in_args(
    hash: &str,
    record: &RefreshRecord,
    then: &[crate::types::SignInFollowUp],
) -> Value {
    let mut args = json!({
        "refresh": hash,
        "key": record.key,
        "session": record.session,
        "expiresAt": record.expires_at,
    });
    // Named only when the session is bound to one, so a sign-in without it is
    // signed in the bytes it was before.
    if let Some(holder) = &record.holder {
        args["holder"] = json!(holder);
    }
    // Likewise the step-ups the same passkey approves with it.
    if !then.is_empty() {
        args["then"] = json!(then);
    }
    // And the packages the session may open.
    if !record.opens.is_empty() {
        args["opens"] = json!(record.opens);
    }
    args
}

/// What a new account's passkey signs at sign-up (`account:<id> /
/// __create_account`): the whole account (its passkey, name and approved
/// release among it) and the session the sign-up opens.
#[must_use]
pub fn account_args(account: &Account, refresh: Option<&RefreshGrant>) -> Value {
    json!({ "account": account, "refresh": refresh })
}

/// What a person consents to when creating an invite: its public key
/// ([`crate::proof::invite_key`]) and its terms.
#[must_use]
pub fn invite_args(invite_key: &str, invite: &Invite) -> Value {
    let mut args = json!({
        "inviteKey": invite_key,
        "role": invite.role,
        "teams": invite.teams,
        "expiresAt": invite.expires_at,
        "uses": invite.uses_left,
    });
    // Named only when it is given, so an invite without it is consented to
    // in the bytes it was before.
    if invite.all_apps {
        args["allApps"] = json!(true);
    }
    if let Some(bits) = invite.capabilities {
        args["capabilities"] = json!(bits);
    }
    args
}

/// What a person consents to when giving a member every app added later, or
/// stopping it (`__set_all_apps`).
#[must_use]
pub fn all_apps_args(account: &str, all_apps: bool) -> Value {
    json!({ "account": account, "allApps": all_apps })
}

/// What a person consents to when setting default capabilities
/// (`__set_default_capabilities`): the organization's as before, or a team's.
#[must_use]
pub fn default_capabilities_args(team: Option<&str>, capabilities: u32) -> Value {
    match team {
        None => json!({ "capabilities": capabilities }),
        Some(t) => json!({ "team": t, "capabilities": capabilities }),
    }
}

/// The most teams one `SetTeamMembers` or `RemoveTeamMembers` names.
pub const MAX_TEAM_BATCH: usize = 64;

/// One team of a [`SystemCmd::SetTeamMembers`]: the row as a single
/// `SetTeamMember` would set it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TeamRow {
    pub team: TeamId,
    /// The row's role (absent: `member`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<TeamRole>,
    /// The row's capabilities (absent: a new row takes the organization's
    /// and the team's default; an existing row keeps its own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<u32>,
}

/// What a person consents to when deleting a team whose subtree holds `apps`
/// (`org:<org> / __delete_team`): `{ team, apps }`, plus `keepApps: true` when those
/// apps stay without the team's grants (`DeleteTeam { keep_apps }`), so a deletion
/// consented as before reads as it did.
#[must_use]
pub fn delete_team_args(team: &str, apps: &[AppId], keep_apps: bool) -> Value {
    if keep_apps {
        json!({ "team": team, "apps": apps, "keepApps": true })
    } else {
        json!({ "team": team, "apps": apps })
    }
}

/// What a person consents to when setting one account's rows in several
/// teams (`org:<org> / __set_team_members`).
#[must_use]
pub fn team_members_args(account: &str, teams: &[TeamRow]) -> Value {
    json!({ "account": account, "teams": teams })
}

/// What a person consents to when taking one account's rows from several
/// teams, or leaving them (`org:<org> / __remove_team_members`).
#[must_use]
pub fn remove_team_members_args(account: &str, teams: &[TeamId]) -> Value {
    json!({ "account": account, "teams": teams })
}

/// The most packages one `ScopeApps` names.
pub const MAX_SCOPE_PACKAGES: usize = 64;
/// The most instances one package of a `ScopeApps` names.
pub const MAX_SCOPE_INSTANCES: usize = 1024;
/// The most accounts one package of a `ScopeApps` keeps on a close.
pub const MAX_SCOPE_KEEP: usize = 1024;
/// The longest app team name, in characters.
pub const MAX_APP_TEAM_NAME_CHARS: usize = 64;

/// An upgrade, upgrade run or upgrade key by an account that is not an owner or admin of
/// the app's organization.
pub const NOT_AN_UPGRADE_APPROVER: &str =
    "only an owner or admin of the app's organization approves its upgrades";
/// An `UpgradeApp { run }` the run does not name.
pub const NOT_IN_RUN: &str = "the upgrade is not one its run names";
/// An `UpgradeApp { run }` for an app the run already moved or failed.
pub const RUN_MOVED_APP: &str = "the run has upgraded this app already";
/// An `UpgradeApp { run }` for an app an undo took back since the run began.
pub const RUN_UNDONE: &str = "an undo took the app back since the run began";
/// An `UpgradeApp { run }` for an app that no longer runs the run's package.
pub const RUN_OTHER_PACKAGE: &str = "the app no longer runs the run's package";
/// An `UpgradeApp { run }` that would move an app to an older release.
pub const RUN_OLDER_RELEASE: &str = "an upgrade run does not move an app to an older release";

/// One package of a [`SystemCmd::ScopeApps`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScopeApp {
    pub package: String,
    /// The app team's name when one is made (absent: the package's display
    /// name, else the package).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The instances to move (absent: every organization-access instance of
    /// the package here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instances: Option<Vec<AppId>>,
    /// Open (`everyone`) or close (`invite`) this package's app team in this
    /// step, and no other team (absent: as the step's `shared` says). Naming
    /// it on any package leaves `shared` unset to mean "no other team".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join: Option<TeamJoin>,
    /// Closing (`join: invite`) only: who keeps the app. Absent: everyone
    /// who reaches it now gets a row of their own, so nobody loses it. A
    /// list: the team's leads and those accounts (members of the
    /// organization) keep it, each with a row, and everyone else in it, by
    /// a row or by inheritance, loses it, with their rows in the teams below
    /// it (a private channel under the app's team), as a removal from the
    /// team takes them. They are not barred: opening it again lets them in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<Vec<AccountId>>,
    /// Whether the app team's members make restricted teams below it
    /// (private channels): `true` adds `CREATE_CHILD_TEAM` to its default
    /// capabilities and to every row there that sets its own, `false` takes
    /// it out of both (absent: as they are, or, for a team made here, as a
    /// new app team's default). An app team made before that default gets
    /// it only this way. Naming it on any package leaves `shared` unset to
    /// mean "no other team", as `join` does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_teams: Option<bool>,
}

/// What an admin consents to when scoping apps (`org:<org> / __scope_apps`):
/// the request as made; the teams and rows it leads to are judged at apply.
#[must_use]
pub fn scope_apps_args(apps: Option<&[ScopeApp]>, shared: Option<bool>) -> Value {
    json!({ "apps": apps, "shared": shared })
}

/// What a person consents to when moving an app to another organization
/// (`<app> / __move`).
#[must_use]
/// What `POST /apps/{app}/move` answers: where the app went, its access there, whether an app
/// team was made, the accounts brought in and the invites revoked.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppMoved {
    app_id: String,
    from: String,
    org: String,
    grants: crate::types::Access,
    created: bool,
    added: Vec<String>,
    revoked_invites: u64,
}

pub fn move_app_args(to_org: &str, bring_members: bool) -> Value {
    json!({ "toOrg": to_org, "bringMembers": bring_members })
}

/// Root's accounting a sharded `MoveApp` carries to the target's tenant
/// ([`SystemCmd::MoveApp`]): loaded for the move's judgment, never kept there.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovePayer {
    pub app_file_bytes: BTreeMap<AppId, u64>,
    pub payer_file_bytes: BTreeMap<String, u64>,
    pub compute: BTreeMap<AppId, BTreeMap<String, RunSlot>>,
}

/// What the target judged a move of an app to another organization on: the source lets go only
/// of this ([`SystemCmd::ReleaseApp`]).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JudgedMove {
    pub app: AppRecord,                     // as the source held it
    pub reached: Vec<(AccountId, OrgRole)>, // who is brought along, at their role in the source
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub read_only: BTreeSet<AccountId>, // who of them only reads it
    pub owner_reached: bool,                // whether its owner reached it
    pub nonce: String,                      // the move's id
}

/// Where an app that left an organization went ([`SystemCmd::ReleaseApp`]).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MovedOut {
    To(OrgId),                       // to a target that held it already
    By { to: OrgId, nonce: String }, // to one where the move `nonce` waited
}

impl MovedOut {
    #[must_use]
    pub fn to(&self) -> &OrgId {
        match self {
            Self::To(to) | Self::By { to, .. } => to,
        }
    }
}

/// A move into this organization its source has not let go of, or that did not land yet: no app,
/// member or team of the organization, and no reader's to see.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingMove {
    pub to: OrgId, // this organization
    pub judged: JudgedMove,
    pub actor: AccountId,
}

/// What a person consents to when setting an update policy
/// (`org:<org> / __set_upgrade_policy`): the app it is for (`null`: the organization's)
/// and the policy (`null`: dropped).
#[must_use]
pub fn upgrade_policy_args(
    app: Option<&str>,
    policy: Option<&crate::types::UpgradePolicy>,
) -> Value {
    json!({ "app": app, "policy": policy })
}

/// What a person consents to with the first approval of a red update
/// (`<app> / __approve_upgrade`): the release, each unit member's target, and the class
/// they were shown.
#[must_use]
pub fn approve_upgrade_args(
    package: &str,
    version: &str,
    targets: &BTreeMap<AppId, crate::types::RunTarget>,
    class: &crate::types::UpgradeClass,
) -> Value {
    json!({ "package": package, "version": version, "targets": targets, "class": class })
}

/// What a delegation's consent states (`<source> / __delegate`): the app it reaches and the
/// methods called there as the person.
#[must_use]
pub fn delegation_args(target: &str, methods: &[String]) -> Value {
    json!({ "target": target, "methods": methods })
}

/// What an attach's consent states (`<app> / __link`): the reference's name and the app
/// attached under it, `null` to detach.
#[must_use]
pub fn link_app_args(name: &str, target: Option<&str>) -> Value {
    json!({ "name": name, "target": target })
}

/// What the consent of an instance's new embed sites states (`<app> / __set_embed_sites`):
/// the whole list, in the order given.
#[must_use]
pub fn embed_sites_args(sites: &[String]) -> Value {
    json!({ "sites": sites })
}

/// The most websites an instance's owner may name to frame its marked pages; a wildcard
/// site (`https://*.example.com`) counts as one
/// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
pub const MAX_EMBED_SITES: usize = 16;

/// Why `sites` cannot be an instance's embed sites, or `None` when they can: more than
/// [`MAX_EMBED_SITES`], one that is not an origin as `frontend.connect` writes one
/// (`https://` and a DNS name of two labels or more, the leftmost optionally `*`, no port,
/// path or upper case: [`calimero_bundle::is_connect_origin`], so `*` alone is refused), or
/// one listed twice. The API answers the refusal's code; apply refuses the same.
#[must_use]
pub fn embed_sites_refusal(sites: &[String]) -> Option<EmbedSitesRefusal> {
    if sites.len() > MAX_EMBED_SITES {
        return Some(EmbedSitesRefusal::TooMany);
    }
    let mut seen = BTreeSet::new();
    sites
        .iter()
        .find(|site| !calimero_bundle::is_connect_origin(site) || !seen.insert(site.as_str()))
        .map(|site| EmbedSitesRefusal::Bad(site.clone()))
}

/// What [`embed_sites_refusal`] refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbedSitesRefusal {
    /// More than [`MAX_EMBED_SITES`].
    TooMany,
    /// This site is not an origin `https://` and a DNS name, or is listed twice.
    Bad(String),
}

impl EmbedSitesRefusal {
    /// The API's code for it.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::TooMany => "TOO_MANY_EMBED_SITES",
            Self::Bad(_) => "BAD_EMBED_SITE",
        }
    }

    /// What it tells the person.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::TooMany => format!("an instance names at most {MAX_EMBED_SITES} websites that may frame its pages"),
            Self::Bad(site) => format!(
                "{site} is not a website that may frame a page: name each once, as https:// and a DNS name (its leftmost label may be *), with no port or path"
            ),
        }
    }
}

/// The most apps one instance has attached (as a release names at most this many references).
pub const MAX_ATTACHED: usize = calimero_bundle::MAX_USES;

/// The id a `ScopeApps` (or a `MoveApp`) with `nonce` gives a new app team of `package`: the
/// first of a short series not taken in `org` and not starting with `-`.
fn app_team_id(org: &Org, nonce: &str, package: &str) -> TeamId {
    (0u32..)
        .map(|i| {
            let h = calimero_identity::sha256(format!("{nonce}/{package}/{i}").as_bytes());
            calimero_identity::b64url(&h[..16])
        })
        .find(|id| !id.starts_with('-') && !org.teams.contains_key(id))
        .unwrap_or_default()
}

/// A change to the system group. Logged as `{ "op": <name>, "args": <its fields> }`, its name
/// first, so a replica decodes it in one pass: an internally tagged entry (its fields beside
/// `op`) was read into a buffer and then again, whatever the codec
/// ([Format versions](https://calimero-network.github.io/core/protocol/storage/#format-versions)).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "camelCase")]
pub enum SystemCmd {
    /// Into the directory: the operator's (`cluster / __register_node /
    /// { id, addr, zone }`). The nodes a cluster starts with come with
    /// `Genesis`.
    RegisterNode {
        node: NodeRecord,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// Out of the directory; refused while an app keeps a replica on it.
    RemoveNode {
        id: u64,
        /// [`Fleet::version`] as the leader read it when it found no node struck earlier among
        /// the system group's voters: refused once the fleet changed since. `None` below
        /// [`cluster_version::Feature::RepeatedRemovals`], and for a node struck already.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fleet_version: Option<u64>,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// Mark node `id` draining (`Fleet::draining_nodes`): the first step of its removal
    /// while a tenant or session group still votes on it, written by the system leader for
    /// `DELETE /ops/nodes/{id}`. Placement picks a draining node for nothing, and each such
    /// group's leader moves its vote off it; the removal then goes ahead
    /// ([placement design](https://github.com/calimero-network/core/blob/master/docs/design/system-group-placement.md)).
    DrainNode {
        id: u64,
        /// Drained while apps still keep replicas on it (`POST /ops/nodes/{id}/drain`), so they
        /// can be moved onto the nodes that stay, however few
        /// ([`cluster_version::Feature::DrainBeforeMoves`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        before_moves: bool,
        /// The operator's signature for the removal (`cluster / __remove_node / { id }`),
        /// judged but not spent: the `RemoveNode` that ends the removal spends it.
        #[serde(default)]
        proof: Value,
    },
    /// The system leader records the runs job node `id` reported taking at once, once the
    /// attestation it verified (which binds the count) was made for registration `epoch`
    /// of that id. No proof: it is the nodes' own.
    SetJobNodeSlots {
        id: u64,
        epoch: u64,
        slots: u32,
    },
    PutBundle {
        hash: String,
        size: u64,
        actor: AccountId,
        /// When it was uploaded (Unix seconds): a deployer grant is judged
        /// at this time. Absent (0) in entries from before.
        #[serde(default)]
        at: u64,
    },
    /// Record a verified package release. The node that verified the `.mpk`
    /// proposes it; `apply` re-checks the signer pin and the quota.
    InstallPackage {
        package: String,
        signer_id: String,
        release: PackageVersion,
    },
    /// Remove a release (or every release) of a package no app runs.
    UninstallPackage {
        package: String,
        version: Option<String>,
        actor: AccountId,
    },
    CreateApp {
        app: Box<AppRecord>,
        /// The app's organization as the proposing node read it from the org's
        /// shard (its tenant group) at propose, baked in so every replica judges
        /// the app's membership, capability, team and grant checks against the
        /// same organization — the resolve-at-propose the sharded control plane
        /// needs, since `apply` cannot read another shard
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        /// Absent: the checks read the organization from this state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        org: Option<Box<crate::types::Org>>,
        /// A unit's member created from its instance's deployment (`app.deployment`): the
        /// release the deployment offers for the instance, whose offer covers the member's
        /// own release. Absent for an app that is no unit's member.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit_offer: Option<PackageRef>,
        /// A member its instance's upgrade adds: the instance it joins, linked in this entry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        join: Option<crate::types::UnitJoin>,
    },
    UpgradeApp {
        app_id: AppId,
        bundle: String,
        /// The compute component of the release `bundle` is taken from, which only the
        /// caller knows when releases share an app component; `None` for a raw upload.
        #[serde(default)]
        compute_bundle: Option<String>,
        /// The operator upgraded it (`actor` empty): allowed only where the
        /// deployment gave it app upgrades, and then nobody else may.
        #[serde(default)]
        by_operator: bool,
        actor: AccountId,
        /// When the upgrade began (Unix seconds), for the app's upgrade
        /// record; release deadlines are judged at this time, the one the
        /// API judged them at before the migration ran.
        #[serde(default)]
        at: u64,
        /// The organization-wide run it belongs to.
        #[serde(default)]
        run: Option<String>,
        /// The owner's passkey assertion over this upgrade.
        #[serde(default)]
        consent: Value,
        /// The release the app moves to (`AppRecord::release`), which must
        /// ship `bundle`; it may be one with the app's own bundle (a
        /// frontend-only release). `None` for a raw upload.
        #[serde(default)]
        release: Option<PackageRef>,
        /// What the classifier said of this app's move (`calimero_bundle::update`, the app
        /// and the members it has, as they run when it moves), computed where it was
        /// proposed. Apply re-derives what the log holds (each release's signer, its
        /// `outbound` and secret hosts) and refuses a class
        /// that leaves out a reason the log shows ([`SystemState::check_class`]), so a red
        /// update is never logged as green; it is recorded on the app's `last_upgrade`.
        /// Absent for a raw upload and where the release could not be read, which every
        /// rule then takes as red.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<crate::types::UpgradeClass>,
        /// It applies on its own under the app's update policy, proposed by the system
        /// leader (`node::auto_updates`) with no person's consent: `actor` is
        /// [`AUTO_UPDATE`], and apply judges the policy, the class, the hold and the
        /// destinations again from the log
        /// ([`SystemState::auto_update_gate`]).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        auto: bool,
        /// The restore point taken just before the upgrade ran
        /// ([`crate::types::TakenRestorePoint`]): recorded as the app's
        /// `restore_point`, which its owner or an admin may undo for
        /// [`crate::types::UNDO_WINDOW_SECS`]. Absent: the app keeps no restore point
        /// after it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        restore_point: Option<crate::types::TakenRestorePoint>,
        /// The app's group that runs `bundle` now: refused once the app is in another one
        /// ([`UPGRADED_GROUP_GONE`]). Only from [`cluster_version::Feature::WholeUndos`] on. A node
        /// that does not know yet that it is active leaves it out, and its entry is recorded though
        /// the app's present group may not run `bundle`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<u64>,
    },
    /// Set the update policy of an organization (`app` absent) or of one of its apps, or
    /// drop it (`policy` absent: an app then follows its organization's, an organization
    /// the defaults): an owner or admin of the organization
    /// ([`SystemState::approves_upgrades`]), with passkey consent over
    /// `org:<org> / __set_upgrade_policy / ` [`upgrade_policy_args`]. `hold_hours` outside
    /// `MIN_HOLD_HOURS..=MAX_HOLD_HOURS` is refused ([`BAD_UPGRADE_POLICY`]).
    SetUpgradePolicy {
        org: OrgId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app: Option<AppId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        policy: Option<crate::types::UpgradePolicy>,
        actor: AccountId,
        /// The actor's passkey consent over it ([`crate::proof`]).
        #[serde(default)]
        consent: Value,
        /// The actor's standing in the organization (`Org::standing_of`),
        /// read at propose from the organization's own shard (its tenant group
        /// once the control plane is sharded): `apply` runs on the root group,
        /// whose copy of the organization holds only what `CreateOrg` wrote, so
        /// it judges the actor against this instead. Absent: read from this state's
        /// own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// The first approval of a red update of `app_id` where its policy asks for a second
    /// approver: an owner or admin of its organization, with passkey consent over
    /// `<app> / __approve_upgrade / ` [`approve_upgrade_args`]. Logged as
    /// [`crate::types::PendingApproval`]; another owner or admin then applies the update
    /// (`UpgradeApp`, [`SystemState::update_gate`]).
    ApproveUpgrade {
        app_id: AppId,
        package: String,
        version: String,
        /// A unit's upgrade: each member it moves to its own release.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        targets: BTreeMap<AppId, crate::types::RunTarget>,
        /// The class the approver was shown, judged against the log as `UpgradeApp`'s is.
        class: crate::types::UpgradeClass,
        actor: AccountId,
        /// When (Unix seconds), from the proposing node's clock.
        at: u64,
        #[serde(default)]
        consent: Value,
        /// The standing in the app's organization (`Org::standing_of`) of the
        /// actor and of the account whose first approval it may meet,
        /// read at propose from the organization's own shard (its tenant group
        /// once the control plane is sharded): `apply` runs on the root group,
        /// whose copy of the organization holds only what `CreateOrg` wrote, so
        /// it judges the actor against this instead. Absent: read from this state's
        /// own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// Undo `app_id`'s last upgrade within [`crate::types::UNDO_WINDOW_SECS`] of it
    /// (judged at `at`): an owner or admin of its organization, with passkey consent
    /// over `<app> / __undo_upgrade / ` [`SystemState::undo_args`]. Every app in `apps`
    /// (the instance, and the members its unit's upgrade moved in the same run) goes back
    /// to the release it ran before and, where the upgrade ran on its group, into a new
    /// group seeded from its restore point by the node that holds it (`apps[id][0]`),
    /// as `RestoreApp` does: whatever it wrote since is gone. The one move to an older
    /// release.
    UndoUpgrade {
        app_id: AppId,
        /// Each app it reverts, with its new group's replicas (the restore point's
        /// holder first), or none for an app whose upgrade ran nothing on its group.
        apps: BTreeMap<AppId, Vec<u64>>,
        actor: AccountId,
        /// When (Unix seconds), from the proposing node's clock.
        at: u64,
        /// The actor chose the restore points' secret values over the apps' present ones
        /// ([`SystemState::undo_args`] says so).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        use_backup_secrets: bool,
        /// The group each app leaves, refused where it is in another one by then. Only from
        /// `Feature::PresentSecrets` on.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        left: BTreeMap<AppId, crate::types::LeftGroup>,
        #[serde(default)]
        consent: Value,
        /// The actor's standing in the organization (`Org::standing_of`),
        /// read at propose from the organization's own shard (its tenant group
        /// once the control plane is sharded): `apply` runs on the root group,
        /// whose copy of the organization holds only what `CreateOrg` wrote, so
        /// it judges the actor against this instead. Absent: read from this state's
        /// own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    TransferApp {
        app_id: AppId,
        to: AccountId,
        actor: AccountId,
        /// The actor's passkey assertion over this transfer.
        #[serde(default)]
        consent: Value,
        /// The app's organization as its own shard (its tenant group) holds it,
        /// baked at propose: `apply` runs on the root group and cannot read
        /// another shard, so it judges the owner's and the new owner's membership
        /// against this rather than root's copy. Absent: read from this
        /// state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        org: Option<Box<crate::types::Org>>,
    },
    /// Move an app instance to another organization, its data where it is:
    /// whoever manages it where it is now ([`SystemState::manages_app`]; a
    /// personal app's owner) and is an admin or the owner of `to_org`, with
    /// their passkey consent (`<app> / __move` / [`move_app_args`]). Its
    /// files, compute runs and quotas go to the target's payer; its access to
    /// the target's app team of its package (organization access in a legacy
    /// target); `bring_members` adds the people of its organization who
    /// reach it to the target too. `SystemState::move_app` has the rules.
    MoveApp {
        app_id: AppId,
        to_org: OrgId,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// Bring the source organization's members who reach the app: into
        /// the target (at their role there, capped at member), and into the
        /// target app team. Absent: `false`.
        #[serde(default)]
        bring_members: bool,
        /// Random, from the API: a new app team's id derives from it
        /// (`app_team_id`), so every replica makes the same one.
        #[serde(default)]
        nonce: String,
        /// The move applies on the target organization's
        /// tenant group, which holds neither the app nor its source: the app's
        /// record, the source organization's record and its members' accounts,
        /// read at propose from the source's tenant, so the target judges the
        /// move whole; the source then lets the app go (`ReleaseApp`). Absent:
        /// judged on this state's own records
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app: Option<Box<AppRecord>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<Box<Org>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        accounts: Vec<Account>,
        /// Root's accounting the move is judged by, read at propose (root
        /// holds it; the target's tenant does not): the file bytes the app
        /// holds and the target pays for, and the compute runs of the app and
        /// of the target's apps.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payer: Option<Box<MovePayer>>,
        /// The move is judged here and waits ([`WaitingMove`]) until [`Self::LandApp`]; answers
        /// the [`JudgedMove`]. Always from [`cluster_version::Feature::WaitingMoves`] on.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        waits: bool,
    },
    /// The second half of a `MoveApp`: the source
    /// organization's tenant group lets app `app_id` go to `to_org`, once the
    /// target applied the move. Carries the move's own consent, judged again
    /// here against the source's records (the actor manages the app where it
    /// is), so a node cannot take an app out of an organization without it.
    /// Written by the node after the target applied the move
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    ReleaseApp {
        app_id: AppId,
        to_org: OrgId,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        #[serde(default)]
        bring_members: bool,
        /// What the target judged: refused unless the app's record is this one still and
        /// exactly those named reach it, at that role. Absent where the target took the app already.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        judged: Option<Box<JudgedMove>>,
    },
    /// Settles a move out of `org` that its own request did not end: where the app is still
    /// here its record changes, so no release judged before applies after. Answers `released`,
    /// whether `org` let it go by the move `nonce`. Written by the node, on `org`'s tenant group.
    KeepApp {
        org: OrgId,
        app_id: AppId,
        nonce: String,
    },
    /// Ends the move `nonce` waiting in `org`: the app, its people and its team rows arrive
    /// where the source `released` it, else nothing of it stays. The source has let go, so
    /// nothing is judged again. Written by the node, on `org`'s tenant group.
    LandApp {
        org: OrgId,
        app_id: AppId,
        nonce: String,
        released: bool,
    },
    DeleteApp {
        app_id: AppId,
        actor: AccountId,
        /// The whole unit: the apps the instance's release created with it, theirs
        /// included ([`SystemState::unit_of`]), deleted with it; the entry names exactly
        /// them (none for an app without members), and a unit's member is not deleted
        /// alone ([`UNIT_MEMBER`]).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        members: Vec<AppId>,
    },
    /// Counts `delta` bytes more (less, when negative) of files against an app's payer. A
    /// charge past `Quotas::max_file_bytes_per_org` is refused; a refund stops at zero.
    ChargeFileBytes {
        app_id: AppId,
        delta: i64,
    },
    /// Queues a compute run of `app` and grants what the job nodes and quotas allow; a queued run
    /// answers its state. `payer` is the app's ([`SystemState::quota_payer`]).
    AcquireRun {
        app: AppId,
        run: String,
        payer: String,
        fuel: u64,
        /// The run's memory cap, which picks its pool; absent (0) from a leader that sends none.
        #[serde(default)]
        memory_mib: u32,
        /// A step's named pool: the run goes there (it must fit `memory_mib`) instead
        /// of by memory.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pool: Option<String>,
    },
    /// Frees a run's place (finished, or never to run) and grants the next waiting runs.
    ReleaseRun {
        app: AppId,
        run: String,
    },
    /// The operator moves an app (`<app> / __set_replicas / { replicas }`,
    /// the sorted target): one signature covers the move's two writes
    /// ([`MoveStep`], [`authorize`]).
    SetReplicas {
        app_id: AppId,
        replicas: Vec<u64>,
        /// Which of the move's writes this is; `None` below [`cluster_version::Feature::ReplicaMoveSteps`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<MoveStep>,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// Node `by` reports that replicas of an app had different states at one log index
    /// ([`DifferenceRecord`]). Taken from a peer only where that is `by`.
    ReportDifference {
        app_id: AppId,
        /// The app's group they are in, also one it left since.
        group: u64,
        index: u64,
        /// `calimero_log::DIGEST_VERSION` of the digests.
        version: u32,
        /// Each node's state digest there, hex.
        digests: BTreeMap<u64, String>,
        /// More differences than these were seen and could not be kept until reported.
        #[serde(default)]
        more: bool,
        /// [`SystemState::founding_id`] of the logs it was seen in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        founding: Option<String>,
        /// [`Sighting::agreed`], as far as the reporter knows.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        agreed: BTreeMap<u64, u64>,
        /// The node that writes it to the log, where its own digest is as the report says: a node
        /// that takes it from a peer sets it anew.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirmed: Option<u64>,
        by: u64,
        at: u64,
    },
    /// Node `by`, which leads `group`, had the same state at `index` as `nodes`: a later difference
    /// of one that differed before is a new one ([`DifferenceRecord::agree`]).
    NoteAgreement {
        group: u64,
        index: u64,
        nodes: BTreeSet<u64>,
        by: u64,
    },
    /// The operator decides on what one sighting of a difference shows, or without `right` that no
    /// replica of a group the app left was right, or signs off that a record was `full`
    /// (`<app> / __digest_difference / { group, index, seen, right }`, [`difference_args`]).
    /// It changes no replica.
    DecideDifference {
        app_id: AppId,
        group: u64,
        /// The sighting's log index; none for the whole record.
        index: Option<u64>,
        /// [`Sighting::seen`], or [`DifferenceRecord::seen`] for the whole record.
        seen: String,
        /// The digest (hex) of the state that was right.
        right: Option<String>,
        /// The record `seen` is of, where only the node that found it has it: root refuses a report
        /// on a group it does not know the app ran on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        record: Option<Box<DifferenceRecord>>,
        at: u64,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// The operator restores an app from its sealed backup
    /// (`<app> / __restore_app / { backup, sha256 }`, `calimero_node::backup`): the
    /// app moves to a new group, which `replicas[0]` seeds from the backup
    /// before it adds the others ([`crate::types::PendingRestore`]), and runs
    /// the bundle the backup's state names.
    RestoreApp {
        app_id: AppId,
        replicas: Vec<u64>,
        bundle: String,
        #[serde(default)]
        compute_bundle: Option<String>,
        source: crate::types::RestoreSource,
        /// The operator chose the backup's secret values over the app's present ones
        /// ([`SystemState::restore_args`] says so).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        use_backup_secrets: bool,
        /// The group the app leaves, refused where it is in another one by then. Only from
        /// `Feature::PresentSecrets` on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<crate::types::LeftGroup>,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// The seed of a restore holds the backup in `group` on every replica:
    /// the app takes calls again.
    FinishRestore {
        app_id: AppId,
        group: u64,
        /// The seed read the app's secret values again once the restore was logged.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        secrets_confirmed: bool,
    },
    /// Replace an app's grants ([`Access`], as `grants`).
    SetAccess {
        app_id: AppId,
        #[serde(rename = "grants")]
        access: Access,
        actor: AccountId,
        /// The app's organization from its own shard (its tenant group), baked
        /// at propose so `apply` on the root group judges who may set access and
        /// validates the grants against it, not root's copy. Absent: read from
        /// this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        org: Option<Box<crate::types::Org>>,
    },
    /// A new account, with the session its sign-up opens. Carries the new
    /// passkey's assertion over [`account_args`] (`account:<id> /
    /// __create_account`): only the passkey's holder makes the account it
    /// opens, with the release and the session it states. Judged against the
    /// cluster's sign-up policy ([`Governance::sign_up`]); `invite`: an
    /// organization invite (the account joins it) or a cluster sign-up
    /// invite, spent once here.
    CreateAccount {
        account: Account,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invite: Option<SignUpRedemption>,
        /// The sign-up's first refresh token.
        #[serde(default)]
        refresh: Option<RefreshGrant>,
        /// The new passkey's consent ([`crate::proof`]).
        #[serde(default)]
        consent: Value,
        /// When the sign-up was taken (Unix seconds): the passkey's added
        /// and last sign-in time and the session's opening
        /// ([`crate::types::PasskeyTimes`]). Outside what the passkey signs,
        /// so a release that does not know it checks the same consent. 0 (a
        /// sign-up an earlier release logged): unknown.
        #[serde(default, skip_serializing_if = "is_zero")]
        at: u64,
    },
    /// A new passkey, approved by one the account already has.
    AddPasskey {
        account: AccountId,
        credential: Credential,
        /// The actor's passkey consent over it ([`crate::proof`]).
        #[serde(default)]
        consent: Value,
        /// When it was added (Unix seconds); 0 (an earlier release's
        /// entry): unknown.
        #[serde(default, skip_serializing_if = "is_zero")]
        at: u64,
    },
    /// Remove a passkey and revoke every session opened with it.
    RemovePasskey {
        account: AccountId,
        credential_id: String,
        #[serde(default)]
        now: u64,
        /// The actor's passkey consent over it ([`crate::proof`]).
        #[serde(default)]
        consent: Value,
    },
    /// Revoke every session of `actor` (sign out everywhere).
    RevokeAllSessions {
        actor: AccountId,
        now: u64,
    },
    /// An exchanged refresh token came back: revoke its session. When the token was bound to a
    /// holder key, `holder_proof` is that key's proof for it, made within
    /// [`crate::proof::HOLDER_PROOF_SKEW_SECS`] of `now` and checked at apply: a copy of an
    /// old token taken off the device cannot end the session it belonged to. Absent for an
    /// unbound token, and in every entry logged before holder keys.
    RefreshReused {
        hash: String,
        now: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        holder_proof: Option<crate::types::HolderProof>,
        /// The session the reused token belongs to, so the write routes to that
        /// session's group (sessions sharded, `shard::session_shard`). Absent
        /// with the sharding off
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        /// The session shard the token names (`rt_s<k>.`, [`shard::refresh_shard`]), for a
        /// node that does not know the token's session: the reuse is still logged in the group
        /// that exchanged the token, not in root, which never held it. `session` decides when
        /// both are set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shard: Option<u32>,
    },
    /// Node-written, never from a client: a session root opened (a sign-up's,
    /// an account recovery's), put into its session group, where sessions live
    /// once they shard. Keeps a record already there
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    PutSession {
        hash: String,
        record: RefreshRecord,
        /// It goes to the group's exchanged tokens: with it the group remembers a session root
        /// still holds a copy of, for as long as that copy lasts.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        exchanged: bool,
    },
    /// Node-written: `session`, which root alone holds after a founding from backups, moves into
    /// its group whole, `tokens` being every live one of root's copy. Changes nothing where the
    /// group holds anything of it already, its end included, and answers whether it moved
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    MoveSession {
        session: String,
        tokens: Vec<(String, RefreshRecord)>,
    },
    /// Node-written after a sign-in's `CreateRefresh` applied on its session
    /// group: its account's half on root — the passkey's last sign-in and the
    /// activity entry
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    NoteSignIn {
        record: RefreshRecord,
    },
    /// Node-written after `RevokeAllSessions` on root: revoke account `actor`'s
    /// sessions held in session group `shard` as of `now` (an account's
    /// sessions spread over every group, `shard::session_shard`)
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    RevokeShardSessions {
        actor: AccountId,
        now: u64,
        shard: u32,
        /// Only the sessions opened with this passkey (after `RemovePasskey`);
        /// none: every session of the account.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        passkey: Option<String>,
    },
    /// A passkey's counter moved: carries the assertion that moved it,
    /// which only the authenticator signs.
    SetSignCount {
        credential_id: String,
        count: u32,
        #[serde(default)]
        assertion: Value,
    },
    CreateApiKey {
        hash: String,
        record: ApiKeyRecord,
        /// The account's passkey consent over [`api_key_args`].
        #[serde(default)]
        consent: Value,
        /// The confirm calls the consent approved with the key, run before it
        /// ([`api_key_args`]'s `then`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        then: Vec<crate::types::SignedFollowUp>,
    },
    RevokeApiKey {
        key_id: String,
        actor: AccountId,
        /// The actor's passkey consent (`account:<a> / __revoke_api_key /
        /// { keyId }`, [`crate::proof`]).
        #[serde(default)]
        consent: Value,
    },
    /// Set the account's recovery code, replacing any it had: recorded
    /// under the code's public key ([`crate::proof::recovery_key`]).
    SetAccountRecoveryKey {
        account: AccountId,
        recovery_key: String,
        /// The account's passkey consent over `{ recoveryKey }`
        /// (`account:<a> / __set_recovery`).
        consent: Value,
        /// When it was asked (Unix seconds), where a replacement waits from; outside what the
        /// passkey signs, 0 unknown.
        #[serde(default, skip_serializing_if = "is_zero")]
        at: u64,
    },
    /// Remove the account's recovery code.
    RemoveAccountRecoveryKey {
        account: AccountId,
        /// The account's passkey consent (`account:<a> / __remove_recovery
        /// {}`).
        consent: Value,
        /// When it was asked, as `SetAccountRecoveryKey`'s.
        #[serde(default, skip_serializing_if = "is_zero")]
        at: u64,
    },
    /// Start recovering an account that lost its passkeys: spend the code
    /// `recovery_key` stands for and log `credential` as the passkey it may
    /// add, [`crate::types::RECOVERY_DELAY_SECS`] after `at`, unless one of
    /// the account's passkeys cancels first. `signature` is the code key's
    /// ([`crate::proof::sign_recover`] over the account, the credential and
    /// `at`), made by the node the person typed the code into.
    StartAccountRecovery {
        recovery_key: String,
        account: AccountId,
        credential: Credential,
        at: u64,
        signature: String,
    },
    /// Cancel the recovery under way for `account` that would add
    /// `credential_id`: a passkey the account already has, with its consent
    /// (`account:<a> / __cancel_recovery / { credentialId }`).
    CancelAccountRecovery {
        account: AccountId,
        credential_id: String,
        consent: Value,
        /// When it was asked (Unix seconds), where the cancelling passkey's age is judged;
        /// outside what the passkey signs, 0 unknown.
        #[serde(default, skip_serializing_if = "is_zero")]
        at: u64,
    },
    /// Cancel `account`'s change under way with a passkey's consent (`account:<a> /
    /// __cancel_change / { change }`), judged at `at` ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
    CancelAccountChange {
        account: AccountId,
        change: AccountChange,
        consent: Value,
        at: u64,
    },
    /// Finish `account`'s change under way once ready, judged at `at`; no passkey, one approved
    /// it when it started.
    FinishAccountChange {
        account: AccountId,
        change: AccountChange,
        at: u64,
    },
    /// Make joint account `account`, held by `members` together, `threshold` of whom approve
    /// what it does. `actor`, one of them, accepts by making it (`account:<actor> /
    /// __create_joint_account /` [`joint::create_args`]); it holds and does nothing until the
    /// others accept too. `account` is made from the rule ([`crate::types::JointRule::id`]).
    CreateJointAccount {
        account: AccountId,
        /// [`crate::types::JointRule::salt`].
        salt: String,
        name: String,
        members: BTreeSet<AccountId>,
        threshold: u32,
        actor: AccountId,
        at: u64,
        consent: Value,
    },
    /// Member `actor` accepts joint account `account` (`account:<joint> /
    /// __accept_joint_account /` [`joint::accept_args`]).
    AcceptJointAccount {
        account: AccountId,
        actor: AccountId,
        consent: Value,
    },
    /// Member `actor` approves `action` for joint account `account` until `expires_at`, judged
    /// at `at` (`account:<joint> / __approve_joint_action /` [`joint::approve_args`]). The first
    /// approval proposes it. The action itself is its own command, carrying the approvals
    /// ([`crate::types::JointConsent`]).
    ApproveJointAction {
        account: AccountId,
        action: crate::proof::Statement,
        expires_at: u64,
        actor: AccountId,
        at: u64,
        consent: Value,
    },
    /// Member `actor` takes back their approval of `action` (`account:<joint> /
    /// __withdraw_joint_approval /` [`joint::withdraw_args`]); without any left it is forgotten.
    /// Approvals a node already copied into a command still count there.
    WithdrawJointApproval {
        account: AccountId,
        action: crate::proof::Statement,
        actor: AccountId,
        consent: Value,
    },
    /// Joint account `actor`'s approved export of `app_id` to its member `to`: the whole app, or
    /// file `reference` (`<app> / __export` or `__export_ref /` [`joint::export_args`]). It
    /// changes nothing but that its approvals are used; the node streams only once it applied.
    SpendJointExport {
        app_id: AppId,
        to: AccountId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        actor: AccountId,
        consent: Value,
    },
    /// Finish a recovery once its delay passed, judged at `at`: add the
    /// passkey the start logged, end every session the account had, revoke
    /// its API keys (`revoke_api_keys`), and open `refresh`. `consent` is
    /// that passkey's sign-in assertion over [`sign_in_args`] of `refresh`
    /// (`session / __sign_in`), as `CreateRefresh` carries.
    FinishAccountRecovery {
        account: AccountId,
        at: u64,
        refresh: RefreshGrant,
        consent: Value,
    },
    /// Bring an organization's or account's apps back from its recovery files
    /// (`POST /recover/holder`) on a cluster that does not hold them: the
    /// holder's slice (`slice`, its org or account, the accounts of its
    /// people with their passkeys, its apps' records, bundles and releases)
    /// is added, each app in `apps` gets a new group with `seed` (the node
    /// that holds its file) as its first replica and waits there for it
    /// (`PendingRestore`, as `RestoreApp`), and the holder's backup key is the
    /// one its files were sealed to. Refused where the operator upgrades apps,
    /// or where the org, account, an app or a passkey is here already. `proof`
    /// is the operator's signature over `cluster / __recover_holder /`
    /// [`import_holder_args`]: the cluster admits it; the keys that opened
    /// the files came from the holder.
    ImportHolder {
        holder: BackupHolder,
        slice: Box<HolderSlice>,
        /// The SHA-256 of the slice file's body, as the proof names it.
        slice_sha256: String,
        public_key: String,
        seed: u64,
        apps: Vec<ImportedApp>,
        at: u64,
        proof: Value,
    },
    /// Set (or replace) the public key the recovery disk encrypts `holder`'s
    /// backups to ([`Recovery::backup_keys`]). `proof` is the operator's
    /// signature for [`BackupHolder::Operator`], else `actor`'s passkey
    /// consent; either over `<holder key> / __set_backup_key / { publicKey }`.
    /// Judged at apply by [`SystemState::may_set_backup_key`].
    SetBackupKey {
        holder: BackupHolder,
        public_key: String,
        actor: AccountId,
        at: u64,
        proof: Value,
        /// The actor's standing at propose ([`SystemState::org_judged`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// A sign-in's refresh token: carries the sign-in's assertion, whose
    /// challenge states [`sign_in_args`] (`session / __sign_in`).
    CreateRefresh {
        hash: String,
        record: RefreshRecord,
        #[serde(default)]
        consent: Value,
        /// The step-ups the sign-in's passkey approved with it, each logged on its own with
        /// this consent.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        then: Vec<crate::types::SignInFollowUp>,
    },
    /// A refresh token exchanged for the next: signed with the old token's
    /// key ([`crate::proof::refresh_use_message`]), which only its holder has.
    UseRefresh {
        old_hash: String,
        new_hash: String,
        record: RefreshRecord,
        now: u64,
        #[serde(default)]
        signature: String,
    },
    /// A session's holder opens another app of its publisher in the same browser: a token of its
    /// own, `hash`, in the same session, bound to that app and its holder key. Judged by the
    /// packages the session's passkey approved ([`RefreshRecord::opens`]) and signed with the
    /// key of `from`, the session's live token ([`crate::proof::open_app_message`]).
    /// Spec: [Sessions that open other apps](https://calimero-network.github.io/core/protocol/identities/#sessions-that-open-other-apps)
    OpenAppSession {
        from: String,
        hash: String,
        record: RefreshRecord,
        now: u64,
        signature: String,
    },
    RevokeSession {
        session: String,
        actor: AccountId,
        #[serde(default)]
        now: u64,
    },
    SetQuotas {
        quotas: Quotas,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// The operator sets one payer's quota overrides (`cluster / __set_org_quotas / { payer,
    /// quotas }`); all `None` removes them.
    SetOrgQuotas {
        payer: String,
        quotas: OrgQuotas,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// The operator caps the instances made from `deployment` (`cluster / __set_instance_cap
    /// / { deployment, cap }`, [`instance_cap_args`]); a cap that bounds nothing removes it.
    SetInstanceCap {
        deployment: String,
        cap: InstanceCap,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// Node-written, before an install from `deployment` makes anything: holds a place under its cap for
    /// `app`, refused `429 QUOTA_EXCEEDED` past it; root judges every install in order.
    ReserveInstance {
        deployment: String,
        /// The id the instance is created with.
        app: AppId,
        /// The install's time (Unix seconds), the instance's `createdAt`.
        at: u64,
    },
    /// Node-written: an install that held a place under `deployment`'s cap failed before its instance
    /// was made, so the place goes now, not when it expires.
    ReleaseInstance {
        deployment: String,
        /// The id the instance would have been created with.
        app: AppId,
    },
    /// The operator sets the compute pools (`cluster / __set_pools / { pools }`).
    SetPools {
        pools: BTreeMap<String, PoolConfig>,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// The operator sets the price table (`cluster / __set_price_table / { table }`).
    SetPriceTable {
        table: PriceTable,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// The operator turns the making of joint accounts on or off (`cluster /
    /// __set_joint_accounts / { allowed }`); those already made are unaffected.
    SetJointAccounts {
        allowed: bool,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    CreateOrg {
        org_id: OrgId,
        name: String,
        actor: AccountId,
        /// The release of the node the org was created through: approved from
        /// the start, so its apps run where the org began.
        #[serde(default)]
        release: Option<String>,
        /// The organization's recovery key (base64url Ed25519 public key),
        /// if the creator set one ([`crate::types::OrgRecovery`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recovery_key: Option<String>,
        /// When it was created (Unix seconds; the recovery key's `setAt`).
        #[serde(default)]
        at: u64,
        /// A package whose app team the new organization starts with, made
        /// in the same entry as `ScopeApps` makes one for a package with no
        /// instances yet, the creator its lead (the consent page's
        /// `createOrg` asked from that package's frontend). Left out when
        /// none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app_team: Option<String>,
        /// The organization-wide capabilities its members hold unless set for
        /// them ([`crate::types::Org::default_capabilities`]), set in this
        /// entry. Left out when none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<u32>,
    },
    /// Rename an organization: its owner or an admin, with their passkey
    /// consent (`org:<org> / __rename_org / { name }`), to a name that fits
    /// as a new one's must ([`org_name_fits`]). Every reader of the name
    /// (the organization, `/auth/me`, an invite redeemed later) answers the
    /// new one: nothing else keeps a copy.
    RenameOrg {
        org: OrgId,
        name: String,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
    },
    /// The cluster's rules, from the founder's configuration. Accepted
    /// once, before anyone has an account: after that they are fixed, so an
    /// operator cannot change who upgrades the apps once people rely on it.
    Genesis {
        governance: Governance,
        /// The founding node's release: where the operator holds release
        /// approvals, it holds the apps until the operator approves another.
        #[serde(default)]
        release: Option<String>,
        /// The operator's verify key (`--operator-key`), if configured.
        #[serde(default)]
        operator_key: Option<crate::proof::OperatorKey>,
        /// The nodes the cluster starts with (`--peers`): every later node
        /// joins through the operator's signed `RegisterNode`.
        #[serde(default)]
        nodes: Vec<NodeRecord>,
    },
    /// The system leader raises the active cluster version
    /// ([`SystemState::cluster_version`]) to `version`, once every registered
    /// node advertises it or newer (`nodes`: each one's, by id). Only forward;
    /// no proof: it is the nodes' own.
    SetClusterVersion {
        version: String,
        /// As `[[id, version], ...]`: `SystemCmd` is internally tagged, and
        /// serde reads such an enum through a buffer that keeps a JSON
        /// object's keys as strings, which a `u64` key does not take.
        #[serde(with = "cluster_version::node_versions")]
        nodes: BTreeMap<u64, String>,
    },
    /// Where the operator holds release approvals, it approves (or
    /// withdraws) a mero-tee release for every app's data.
    SetOperatorRelease {
        version: String,
        approved: bool,
        /// The operator's signature over this decision ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// A mero-tee release is approved (or withdrawn) for an org's apps by
    /// whoever holds `APPROVE_RELEASES` there, or by an account for its own
    /// apps outside one. Logged with the passkey consent.
    SetReleaseApproval {
        scope: ReleaseScope,
        version: String,
        approved: bool,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing in the organization (`Org::standing_of`),
        /// read at propose from the organization's own shard (its tenant group
        /// once the control plane is sharded): `apply` runs on the root group,
        /// whose copy of the organization holds only what `CreateOrg` wrote, so
        /// it judges the actor against this instead. Absent: read from this state's
        /// own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// Bind a package signing key to an organization: the key's own
    /// signature over [`publisher_binding_message`] at the key's current
    /// generation, proposed by a member of that organization holding
    /// `APPROVE_RELEASES`, with a passkey assertion. Binding again (to
    /// another organization) takes a new signature from the same key; the
    /// organization it leaves cannot keep it.
    BindPublisher {
        signer_id: String,
        org: OrgId,
        /// The cluster's name, as the signature binds it.
        cluster: String,
        proof: PublisherProof,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing at propose ([`SystemState::org_judged`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// A package's current signing key hands it to `to`: releases signed by `to` are accepted
    /// from then on, the old key's no longer, and the package's pinned instances follow. The
    /// proof is `from`'s signature over [`package_handover_message`] at the package's current
    /// generation. Anyone signed in may carry the statement; the keys' signatures are the authority.
    HandOverPackage {
        package: String,
        from: String,
        to: String,
        /// The cluster's name, as the signature binds it.
        cluster: String,
        proof: PublisherProof,
        /// `to`'s signature over the same statement: the key that takes the package holds
        /// its private half.
        to_proof: PublisherProof,
        actor: AccountId,
        /// The actor's standing at propose ([`SystemState::org_judged`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// The operator sets (`Some`, Unix seconds) or lifts (`None`) the
    /// deadline after which a scope that has not approved `version` (or a
    /// newer release) starts no new work. Availability only: it moves no data
    /// and blocks no approval.
    SetReleaseDeadline {
        version: String,
        after: Option<u64>,
        /// The operator's signature over this deadline
        /// (`cluster / __release_deadline / { version, after }`).
        #[serde(default)]
        proof: Value,
    },
    /// Let `deployer` install apps (until `until`, Unix seconds, if set)
    /// where deployments are granted. Granted by the operator (`actor`
    /// [`OPERATOR`], its signature in `proof`) or, where the cluster's owner
    /// grants deployers ([`SystemState::deployers_owner`]), by an account
    /// acting for it (its passkey `consent`), never the other one. Granting
    /// again replaces the grant.
    GrantDeployer {
        deployer: Deployer,
        #[serde(default)]
        until: Option<u64>,
        /// When it was granted (Unix seconds).
        at: u64,
        actor: AccountId,
        /// `cluster / __grant_deployer / { deployer, until }`, signed with
        /// the operator key.
        #[serde(default)]
        proof: Option<Value>,
        /// The same statement, as the owner-side account's passkey consent.
        #[serde(default)]
        consent: Option<Value>,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// End `deployer`'s grant: it installs nothing new; what it installed,
    /// and the apps running it, stay. Authorized as [`SystemCmd::GrantDeployer`]
    /// (`__revoke_deployer`, `{ deployer }`).
    RevokeDeployer {
        deployer: Deployer,
        at: u64,
        actor: AccountId,
        #[serde(default)]
        proof: Option<Value>,
        #[serde(default)]
        consent: Option<Value>,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// The operator moves the cluster's deployments from `open` to `granted`
    /// (`cluster / __deployments_granted / {}`): once, never back. It changes
    /// the governance every receipt key attests.
    SetDeploymentsGranted {
        #[serde(default)]
        proof: Value,
    },
    /// Set the cluster's sign-up policy (`cluster / __sign_up / { policy }`):
    /// the operator's signature (`proof`) until the cluster's owner is named,
    /// then the owner-side account's passkey (`consent`), never the other.
    /// It changes the governance every receipt key attests.
    SetSignUp {
        policy: SignUp,
        actor: AccountId,
        #[serde(default)]
        proof: Option<Value>,
        #[serde(default)]
        consent: Option<Value>,
    },
    /// A cluster sign-up invite, recorded under its token's public key (the
    /// token is never logged), authorized as [`SystemCmd::SetSignUp`] over
    /// [`sign_up_invite_args`] (`__create_sign_up_invite`).
    CreateSignUpInvite {
        invite_key: String,
        invite: SignUpInvite,
        actor: AccountId,
        #[serde(default)]
        proof: Option<Value>,
        #[serde(default)]
        consent: Option<Value>,
    },
    /// Withdraw a cluster sign-up invite (`__revoke_sign_up_invite`,
    /// `{ inviteKey }`); accounts it created stay.
    RevokeSignUpInvite {
        invite_key: String,
        actor: AccountId,
        #[serde(default)]
        proof: Option<Value>,
        #[serde(default)]
        consent: Option<Value>,
    },
    /// The operator names the cluster's owner where governance says
    /// `deployers: owner` (`cluster / __cluster_owner / { owner }`): once; it
    /// grants deployers from then on.
    SetClusterOwner {
        owner: Deployer,
        #[serde(default)]
        proof: Value,
    },
    /// An empty deployment of `owner`, created by an account acting for it
    /// (`cluster / __create_deployment / { name, owner }`, its passkey
    /// `consent`); `id` is [`deployment_id`] of that consent's nonce. Where
    /// deployments are granted, `actor` needs a live deployer grant at `at`.
    CreateDeployment {
        id: String,
        name: String,
        owner: Deployer,
        actor: AccountId,
        at: u64,
        #[serde(default)]
        consent: Value,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// Offer `package@version`, installed already, as `app` in `deployment`,
    /// adding the entry or moving it to another release of its package
    /// (`deployment:{id} / __offer_app / { app, package, version }`). By a
    /// manager who sees the release, with a live grant where deployments are
    /// granted.
    OfferApp {
        deployment: String,
        app: String,
        package: String,
        version: String,
        actor: AccountId,
        at: u64,
        #[serde(default)]
        consent: Value,
        /// The organizations the offered release serves, each read from its own
        /// shard (its tenant group) at propose, so `apply` on the root group can
        /// judge whether the manager sees the release (a member of an
        /// organization it serves) without reading another shard. Empty: the
        /// check reads this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        serving: Vec<crate::types::Org>,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// Remove `app` from `deployment` (`__withdraw_app / { app }`): refused
    /// while an instance created from the deployment runs its package. The
    /// release stays installed.
    WithdrawApp {
        deployment: String,
        app: String,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// Register `origin` for `package`'s frontend, its ceremonies verified
    /// against `rp_id` (`package:{package} / __add_origin / { origin, rpId }`,
    /// the manager's passkey `consent`; [`crate::origins`]). `served`: the
    /// cluster serves the frontend on it too (a custom domain; the consent
    /// then names `served: true`). Left out when false, so a command from
    /// before reads as it did.
    AddPackageOrigin {
        package: String,
        origin: String,
        rp_id: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        served: bool,
        /// [`crate::origins::PackageOrigin::registration`]; empty from a release before.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        registration: String,
        actor: AccountId,
        at: u64,
        #[serde(default)]
        consent: Value,
        /// The actor's standing at propose ([`SystemState::org_judged`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// Remove a registered origin (`package:{package} / __remove_origin /
    /// { origin }`): the sessions opened there end with it.
    RemovePackageOrigin {
        package: String,
        origin: String,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing at propose ([`SystemState::org_judged`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// Register `origin` for app instance `app_id` (`{app_id} / __add_origin /
    /// { origin, rpId }`, the passkey `consent` of a manager of the instance):
    /// its sessions reach that instance alone ([`crate::origins`]).
    AddAppOrigin {
        app_id: AppId,
        origin: String,
        rp_id: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        registration: String,
        actor: AccountId,
        at: u64,
        #[serde(default)]
        consent: Value,
        /// The actor's standing at propose ([`SystemState::org_judged`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// Remove an instance's origin (`{app_id} / __remove_origin / { origin }`).
    RemoveAppOrigin {
        app_id: AppId,
        origin: String,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing at propose ([`SystemState::org_judged`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// A manager of `deployment` offers it to `to`, another owner
    /// (`deployment:{id} / __offer_deployment / { to }`); one offer waits at a time.
    OfferDeployment {
        deployment: String,
        to: Deployer,
        actor: AccountId,
        at: u64,
        #[serde(default)]
        consent: Value,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// A manager of `to` accepts the offer of `deployment` to it made at `offered_at`
    /// (`deployment:{id} / __accept_deployment / { to, offeredAt }`): `to` becomes its
    /// owner, and the previous owner's secret values are dropped.
    AcceptDeployment {
        deployment: String,
        to: Deployer,
        offered_at: u64,
        actor: AccountId,
        at: u64,
        #[serde(default)]
        consent: Value,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// A manager of either side drops the offer of `deployment`
    /// (`deployment:{id} / __cancel_deployment_transfer / {}`).
    CancelDeploymentTransfer {
        deployment: String,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// Remove a deployment that offers nothing and no instance came from
    /// (`__delete_deployment / {}`). Its secret values go with it.
    DeleteDeployment {
        deployment: String,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// A manager of `deployment` sets its value of secret `name`, which a
    /// release it offers declares (`deployment:{id} / __set_secret / { name,
    /// fingerprint }`, the manager's passkey `consent`: the value's
    /// fingerprint, never the value). Every instance created from it uses the
    /// value unless it set its own. `value` never shows in `Debug`.
    SetDeploymentSecret {
        deployment: String,
        name: String,
        value: crate::secrets::SecretValue,
        actor: AccountId,
        at: u64,
        #[serde(default)]
        consent: Value,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// A manager removes the deployment's value of `name`
    /// (`deployment:{id} / __clear_secret / { name }`): its instances fall
    /// back to the operator's.
    ClearDeploymentSecret {
        deployment: String,
        name: String,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read — its owner, the owner it is offered to, the
        /// organizations holding deployer grants, the cluster's owner — read at
        /// propose from each organization's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor against these (keyed by their own
        /// `org_id`). Empty: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// A manager of `deployment` names its sign-up gate, or with `gate: None` drops it
    /// (`deployment:{id} / __set_gate / { gate }`, the manager's passkey `consent`): a sign-up
    /// through the deployment on the node's sign-in page then needs the gate's signed admission
    /// for its account request first ([`SignUpGate`]).
    SetDeploymentGate {
        deployment: String,
        #[serde(default)]
        gate: Option<SignUpGate>,
        actor: AccountId,
        at: u64,
        #[serde(default)]
        consent: Value,
        /// As [`SystemCmd::SetDeploymentSecret::standings`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// A manager of `deployment` sets who may sign up through it, how many a minute and how
    /// many in all (`deployment:{id} / __set_sign_up / { signUp }`, the manager's passkey
    /// `consent`).
    SetDeploymentSignUp {
        deployment: String,
        sign_up: DeploymentSignUp,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing (`Org::standing_of`) in each organization the
        /// deployment rules read, read at propose from each organization's own shard, as
        /// [`SystemCmd::SetDeploymentSecret`]'s
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
    },
    /// The operator sets its value of secret `name`, scoped to `packages`, `signers` and
    /// `hosts`, signed over [`operator_secret_statement`] (the value's fingerprint, never the
    /// value). A name it holds keeps its grants. `value` never shows in `Debug`.
    SetOperatorSecret {
        name: String,
        value: crate::secrets::SecretValue,
        packages: BTreeSet<String>,
        signers: BTreeSet<String>,
        hosts: BTreeSet<String>,
        /// The monthly ceiling per grantee ([`SecretLimits`]); left out when empty, so an
        /// entry without one applies as before.
        #[serde(default, skip_serializing_if = "SecretLimits::is_empty")]
        limits: SecretLimits,
        at: u64,
        /// [`DeploymentTables::operator_secrets_version`](crate::system::DeploymentTables::operator_secrets_version) once it applies.
        version: u64,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// A node adds what runs on it spent with the operator's limited secrets
    /// ([`SecretUseNote`]): requests it sent carrying one, and units those runs reported.
    /// Written by the node, never by a caller, and it moves no version.
    NoteOperatorSecretUse {
        uses: Vec<SecretUseNote>,
    },
    /// The operator removes its secret `name`, signed over [`operator_secret_statement`].
    ClearOperatorSecret {
        name: String,
        version: u64,
        #[serde(default)]
        proof: Value,
    },
    /// The operator grants its secret `name` to `grantee`, signed over
    /// [`operator_secret_statement`]; a grant it holds changes nothing.
    GrantOperatorSecret {
        name: String,
        grantee: Grantee,
        version: u64,
        #[serde(default)]
        proof: Value,
    },
    /// The operator revokes `grantee`'s grant of its secret `name`, signed over
    /// [`operator_secret_statement`]; a grant it does not hold changes nothing.
    RevokeOperatorSecret {
        name: String,
        grantee: Grantee,
        version: u64,
        #[serde(default)]
        proof: Value,
    },
    /// The owner approves URL prefixes for a package's publisher to call out
    /// to, in an org's apps or their own outside one. `selection` is the latest release's declared
    /// list or chosen prefixes; `replace` sets exactly those (how a prefix is
    /// revoked), else they are added. Logged with the passkey consent.
    SetOutboundApproval {
        scope: ReleaseScope,
        package: String,
        selection: calimero_primitives::outbound::OutboundSelection,
        #[serde(default)]
        replace: bool,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing (`Org::standing_of`) in the organization the
        /// scope names and in every organization the package's releases serve,
        /// read at propose from each one's own shard: `apply` runs on the root
        /// group, whose copy of an organization holds only what `CreateOrg`
        /// wrote, so it judges the actor, and which release it reads, against
        /// these (keyed by their own `org_id`). Empty: read from this
        /// state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        standings: Vec<crate::types::Org>,
        /// The newest release of the package the actor reads, as root's mirror
        /// of every organization finds it at propose: an actor may read a
        /// private release through an instance in another organization, which
        /// this organization's tenant group (where it applies)
        /// does not hold. Absent: none is read
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reads_version: Option<String>,
        /// Its place in the `then` of the sign-in whose consent it carries, instead of a
        /// consent of its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_sign_in: Option<usize>,
    },
    /// The operator manages (`managed: true`) or stops managing `package` signed by `signer`
    /// ([`Approvals::managed_packages`]), signed over `cluster / __manage_package / { package,
    /// signer, managed }`: while it manages it, only its cluster-wide outbound approval
    /// covers the package's apps, in every organization, and no organization approves the
    /// package (`403 OPERATOR_MANAGED`). Gated by
    /// [`cluster_version::Feature::ManagedPackages`].
    ///
    /// Spec: [Packages the operator manages](https://calimero-network.github.io/core/protocol/governance/#packages-the-operator-manages)
    SetManagedPackage {
        package: String,
        signer: String,
        managed: bool,
        /// The operator's signature over it ([`crate::proof`]).
        #[serde(default)]
        proof: Value,
    },
    /// The operator sets every name packages are served at under the apps domain
    /// ([`Packages::app_names`], name -> package), signed over `cluster / __app_names /
    /// { names }`: the whole map, so a name left out is gone.
    ///
    /// Spec: [Named hosts](https://calimero-network.github.io/core/protocol/packages/#named-hosts)
    SetAppNames {
        names: BTreeMap<String, String>,
        #[serde(default)]
        proof: Value,
    },
    /// Turn egress off (`egress: false`) or back on for every app of an organization, or
    /// with `app` for that instance alone ([`crate::types::Org::egress_off`],
    /// [`crate::types::AppRecord::egress_off`]): the organization's owner or an admin, with
    /// passkey consent (`org:<org> / __set_egress / { app, egress }`). Off, no outbound
    /// request leaves the cluster for the apps it covers, over every approval, and the
    /// organization approves no new outbound host. Not gated: a node of an earlier release
    /// cannot decode it (a hard cutover).
    SetEgress {
        org: OrgId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app: Option<AppId>,
        egress: bool,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// The actor's standing in the organization (`Org::standing_of`),
        /// read at propose from the organization's own shard (its tenant group
        /// once the control plane is sharded): `apply` runs on the root group,
        /// whose copy of the organization holds only what `CreateOrg` wrote, so
        /// it judges the actor against this instead. Absent: read from this state's
        /// own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standing: Option<Box<crate::types::Org>>,
    },
    /// The owner deletes the organization: its teams, invites and apps go
    /// with it. Logged with the owner's passkey consent.
    DeleteOrg {
        org: OrgId,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
        /// When it was deleted (Unix seconds): for [`DELETED_ORG_HOLD_SECS`]
        /// after, the organization still counts against its owner's
        /// `maxOrgsPerAccount` (`Orgs::held_deleted`), while every
        /// node drops its tenant group. Outside what the consent signs, as
        /// `CreateOrg`'s `at` is. 0: not held.
        #[serde(default, skip_serializing_if = "is_zero")]
        at: u64,
    },
    /// Node-written, never from a client: seeds an organization's own record and
    /// a projection of its members' account identity (their passkeys) into the
    /// organization's tenant group when the node forms it, so the tenant group
    /// can authorize its own commands from the log alone — `consent_of` reads the
    /// member passkeys this carries. Applied only on the matching tenant machine,
    /// and idempotent (re-seeding is a no-op). The tenant-sharding backbone
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    SeedTenant {
        org: Box<crate::types::Org>,
        members: Vec<crate::types::Account>,
        /// Where the tenant's `next_group` counts up from
        /// ([`Apps::highest_group_of`]).
        #[serde(default, skip_serializing_if = "is_zero")]
        app_groups_from: u64,
        /// The organization's apps root holds when the tenant forms (an
        /// organization imported with its apps, `ImportHolder`): the tenant is
        /// authoritative for them from here on.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        apps: Vec<crate::types::AppRecord>,
        /// Of those, the ones root was handed by a move and has no report of yet
        /// ([`Apps::moved_in`]).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        moved_in: BTreeMap<AppId, String>,
    },
    /// Node-written, never from a client, once: what a cluster founded again
    /// from its backups puts back into an organization's tenant group before
    /// seeding it from root's mirror (`SeedTenant`), which holds neither: its
    /// pending invites, the proofs it had used and its operator time, as the tenant's own backup
    /// held them (`Node::refound`), in as many entries as they take. Trusted at
    /// the same attestation boundary as the seed; idempotent (an invite already
    /// there is kept). Refused once the group holds the organization, from
    /// [`cluster_version::Feature::OperatorStatements`] on.
    RestoreTenant {
        org: OrgId,
        invites: Vec<(String, Invite)>,
        used_proofs: Vec<String>,
        #[serde(default, skip_serializing_if = "is_zero")]
        operator_time: u64, // [`SystemState::operator_time`]
    },
    /// Node-written, never from a client: brings an organization's tenant group
    /// (or a session group) to the cluster version its root group logged.
    /// `apply` judges an entry by the version logged before it on its own log,
    /// and a tenant group's log is not root's, so without this a tenant would
    /// judge every command below the cluster version. The tenant's leader
    /// writes it whenever the tenant lags root's version, which only ever
    /// rises. Applied only on a tenant machine
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    SyncTenantMarks {
        org: OrgId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cluster_version: Option<String>,
        /// For a session group (`shard::session_group`) rather than a tenant.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<u32>,
    },
    /// Node-written, never from a client: brings organization `org`'s tenant
    /// replica of root's cluster-wide registries (packages, bundles, the fleet,
    /// governance, quotas, deployments) to root's records as of root index
    /// `through`, computed against the replica as of `base` (refused unless the
    /// replica is still there). Applied only on a tenant machine
    /// (`tenant_sync`; <https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    SyncTenantRoot {
        org: OrgId,
        base: u64,
        through: u64,
        #[serde(default)]
        records: Vec<tenant_sync::RootRecord>,
        /// For a session group (`shard::session_group`) rather than a tenant:
        /// the accounts its session commands name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<u32>,
    },
    /// Node-written, never from a client: brings root's mirror of organization
    /// `org`'s records (its organization record, its apps and their invites) to
    /// its tenant group's as of tenant index `through`, computed against the
    /// mirror as of `base` (refused unless the mirror is still there). Applied
    /// only on root (`tenant_sync`;
    /// <https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    MirrorTenant {
        org: OrgId,
        /// The tenant group the records were read from: refused unless root still binds `org`
        /// to it, so a mirror of a deleted organization never lands on a new one that took
        /// its id.
        group: u64,
        base: u64,
        through: u64,
        #[serde(default)]
        records: Vec<tenant_sync::TenantRecord>,
    },
    /// Node-written, never from a client: system-family groups (tenant and
    /// session groups) a node initialized, recorded on root so no node ever
    /// initializes them again (`SystemState::formed_groups`).
    MarkGroupsFormed {
        groups: Vec<u64>,
    },
    /// Node-written, never from a client: the voters system-family group `group` is founded
    /// with (`SystemState::founding`). The first one logged for a group not yet formed
    /// holds; any later one changes nothing.
    FoundGroup {
        group: u64,
        voters: Vec<u64>,
    },
    /// Node-written, never from a client: the voters formed system-family group `group` (a
    /// tenant or session group) has now, written by its leader when root's record differs
    /// (`SystemState::group_voters`), so a node that holds no copy of the group knows whom
    /// to ask ([design](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
    NoteGroupVoters {
        group: u64,
        voters: Vec<u64>,
    },
    /// Record an organization invite in the root routing directory
    /// ([`Orgs::invite_org`]): `invite_key` belongs to `org`. Written to
    /// the root group alongside the `CreateInvite` that stores the invite on the
    /// org's tenant group, so the redeem path can find the invite's tenant from
    /// the token alone. Carries no authority — the redemption is authorized on
    /// the tenant against its own invite record
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    BindInvite {
        invite_key: String,
        org: OrgId,
    },
    /// Drop `invite_key` from the root routing directory once its invite is used up or
    /// revoked on `org`'s tenant group and every sign-up it admitted has its account
    /// (`Node::unbind_if_spent`, which decides when to log it); a key bound to another
    /// organization is left. Carries no authority, as `BindInvite`
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    UnbindInvite {
        invite_key: String,
        org: OrgId,
    },
    SetOrgMetadata {
        org: OrgId,
        metadata: Value,
        actor: AccountId,
    },
    SetMemberMetadata {
        org: OrgId,
        account: AccountId,
        metadata: Value,
        actor: AccountId,
    },
    /// `account` lets `source`'s runs for them call `methods` of `target` as them (the
    /// target sees the person as its caller), with their passkey (`<source> / __delegate /
    /// { target, methods }`, [`delegation_args`]); `methods: None` takes it back, which
    /// needs no consent.
    SetDelegation {
        account: AccountId,
        source: AppId,
        target: AppId,
        methods: Option<Vec<String>>,
        #[serde(default)]
        consent: Value,
    },
    /// Attaches `target` under `name`, one of the `attach` references of the release the app
    /// runs (`AppRecord::attached`), or detaches it (`None`). The manager of both apps, with
    /// passkey consent (`<app> / __link / { name, target }`, [`link_app_args`]).
    LinkApp {
        app_id: AppId,
        name: String,
        target: Option<AppId>,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
    },
    /// Name the websites that may frame the pages the instance's release marks, replacing
    /// the ones named before (`AppRecord::embed_sites`; empty: none, nothing frames it): its
    /// owner or an admin of its organization, with passkey consent
    /// (`<app> / __set_embed_sites / { sites }`, [`embed_sites_args`]). At most
    /// [`MAX_EMBED_SITES`], each an origin as `frontend.connect` writes one, none twice
    /// ([`embed_sites_refusal`]). An older node cannot decode it:
    /// [`Feature::EmbedSites`](cluster_version::Feature::EmbedSites)
    /// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
    SetEmbedSites {
        app_id: AppId,
        sites: Vec<String>,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
    },
    SetAppMetadata {
        app_id: AppId,
        metadata: Value,
        actor: AccountId,
        /// The app's organization from its own shard (its tenant group), baked
        /// at propose so `apply` on root judges owner and admin against it.
        /// Absent: read from this state's own copy
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        org: Option<Box<crate::types::Org>>,
    },
    SetPasskeyLabel {
        account: AccountId,
        credential: String,
        label: String,
    },
    /// An upgrade that did not run (its migration failed, or it was refused
    /// on the app's group): the app keeps its bundle, and says why.
    UpgradeFailed {
        app_id: AppId,
        bundle: String,
        by: String,
        at: u64,
        error: Value,
        #[serde(default)]
        run: Option<String>,
        /// The release the upgrade was to, when it named one.
        #[serde(default)]
        release: Option<PackageRef>,
        /// The release the app ran when an update on its own began (`by` is
        /// [`AUTO_UPDATE`]; `None` for any other): apply notes nothing when the app has
        /// moved since or already runs the target, as another move won.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_release: Option<PackageRef>,
    },
    StartUpgradeRun {
        org: OrgId,
        run: Box<crate::types::UpgradeRun>,
        /// The starter's passkey consent over the run, or the operator's
        /// signature for an operator's run; each app's `UpgradeApp` of the
        /// run is then judged by the run.
        #[serde(default)]
        consent: Value,
        /// A publisher's run covers instances in many organizations, which
        /// the publisher's tenant group (where the run applies)
        /// does not hold: the apps it covers, as root's mirror finds them at
        /// propose ([`SystemState::published_run_apps`]). Absent: the
        /// apps this state holds
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        published: Option<Vec<AppId>>,
    },
    FinishUpgradeRun {
        org: OrgId,
        run_id: String,
    },
    /// Node-written: record on run `run_id` of organization `org` how one of
    /// its apps in **another** organization fared (`error`: why it failed;
    /// none: done). That app's upgrade applies on its own
    /// organization's tenant group, which notes it only on its copy of the run;
    /// the run's own tenant learns it from this. Applied only where the run is
    /// and the app is one of it
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    NoteRunOutcome {
        org: OrgId,
        run_id: String,
        app_id: AppId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Value>,
    },
    /// An account names an app (`Some`) or drops the name (`None`).
    SetAlias {
        account: AccountId,
        alias: String,
        app: Option<AppId>,
    },
    SetOrgRole {
        org: OrgId,
        account: AccountId,
        role: OrgRole,
        actor: AccountId,
        /// The actor's passkey consent over it ([`crate::proof`]).
        #[serde(default)]
        consent: Value,
        /// The account's identity (its passkeys), read from the root account
        /// directory at propose: this applies on the
        /// organization's tenant group, which holds only its members' accounts
        /// (`SeedTenant`), so it registers a new member from the entry, as
        /// `RedeemInvite` registers its redeemer. Absent: none is registered
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        member: Option<Box<Account>>,
    },
    /// Remove a member, or (`account == actor`) leave.
    RemoveOrgMember {
        org: OrgId,
        account: AccountId,
        actor: AccountId,
        /// The actor's passkey consent over it ([`crate::proof`]).
        #[serde(default)]
        consent: Value,
    },
    CreateTeam {
        org: OrgId,
        team_id: TeamId,
        name: String,
        parent: Option<TeamId>,
        join: TeamJoin,
        actor: AccountId,
    },
    SetTeamMember {
        org: OrgId,
        team: TeamId,
        account: AccountId,
        lead: bool,
        /// The row's role; `lead` alone answers for rows written before roles.
        #[serde(default)]
        role: Option<TeamRole>,
        /// The row's capabilities; a new row takes the organization's default.
        #[serde(default)]
        capabilities: Option<u32>,
        actor: AccountId,
        /// The actor's passkey consent over it ([`crate::proof`]).
        #[serde(default)]
        consent: Value,
    },
    /// `account`'s rows in several teams of `org` at once, with one passkey
    /// consent (`org:<org> / __set_team_members`, [`team_members_args`]):
    /// each row judged as its own [`SystemCmd::SetTeamMember`] would be, and
    /// none set unless every one holds.
    SetTeamMembers {
        org: OrgId,
        account: AccountId,
        teams: Vec<TeamRow>,
        actor: AccountId,
        consent: Value,
    },
    /// Change a team: its name, whether it is open, where it hangs (`parent`:
    /// `Some(None)` moves it to the top), what the app keeps about it.
    UpdateTeam {
        org: OrgId,
        team: TeamId,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        join: Option<TeamJoin>,
        #[serde(
            default,
            deserialize_with = "crate::types::present",
            skip_serializing_if = "Option::is_none"
        )]
        parent: Option<Option<TeamId>>,
        #[serde(default)]
        metadata: Option<Value>,
        actor: AccountId,
    },
    /// Delete a team, the teams below it and their apps.
    DeleteTeam {
        org: OrgId,
        team: TeamId,
        actor: AccountId,
        /// The actor's passkey consent, over the apps that go with the team
        /// (`org:<org> / __delete_team / { team, apps }`, [`SystemState::team_apps`]).
        #[serde(default)]
        consent: Value,
        /// Keep the instances the team's subtree alone admits ([`SystemState::team_apps`]):
        /// they lose its team grants and keep their other grants (named members, guests,
        /// `anyone`, links); with none left, the owner alone (an empty grant list). Absent
        /// (`false`): they are deleted. Stated in the consent (`keepApps: true`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        keep_apps: bool,
    },
    /// A member's capabilities, organization-wide (`team: None`) or in a team.
    SetCapabilities {
        org: OrgId,
        #[serde(default)]
        team: Option<TeamId>,
        account: AccountId,
        capabilities: u32,
        actor: AccountId,
        /// The actor's passkey consent over it ([`crate::proof`]).
        #[serde(default)]
        consent: Value,
    },
    /// Give a member every app added to the organization from now on
    /// (`all_apps: true`, [`crate::types::Org::all_apps`]), or stop it: the
    /// owner's or an admin's, with their passkey consent (`org:<org> /
    /// __set_all_apps / { account, allApps }`). Apps already there are not
    /// touched.
    SetAllApps {
        org: OrgId,
        account: AccountId,
        all_apps: bool,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
    },
    /// The capabilities members hold unless set for them: organization-wide
    /// (`team: None`), or everyone in `team` on top of their own.
    SetDefaultCapabilities {
        org: OrgId,
        /// Absent in entries from before, which set the organization's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        team: Option<TeamId>,
        capabilities: u32,
        actor: AccountId,
        /// The actor's passkey consent over it ([`crate::proof`]).
        #[serde(default)]
        consent: Value,
    },
    RemoveTeamMember {
        org: OrgId,
        team: TeamId,
        account: AccountId,
        actor: AccountId,
        /// The actor's passkey consent over it ([`crate::proof`]).
        #[serde(default)]
        consent: Value,
    },
    /// Take `account` out of several teams of `org` at once (or, `account ==
    /// actor`, leave them), with one passkey consent (`org:<org> /
    /// __remove_team_members`, [`remove_team_members_args`]): each judged as
    /// its own [`SystemCmd::RemoveTeamMember`] (the rows below included)
    /// would be, and none taken unless every one holds.
    RemoveTeamMembers {
        org: OrgId,
        account: AccountId,
        teams: Vec<TeamId>,
        actor: AccountId,
        consent: Value,
    },
    /// An invite, recorded under its token's public key
    /// ([`crate::proof::invite_key`]); the token itself is never logged.
    CreateInvite {
        invite_key: String,
        invite: Invite,
        actor: AccountId,
        /// The actor's passkey consent over [`invite_args`].
        #[serde(default)]
        consent: Value,
    },
    /// Redeem an invite for `account`: `signature` is the token's key's
    /// ([`crate::proof::sign_invite_redeem`]), made by the node the redeemer
    /// handed the token to.
    RedeemInvite {
        invite_key: String,
        account: AccountId,
        now: u64,
        #[serde(default)]
        signature: String,
        /// The organization this invite belongs to, resolved at propose from the
        /// root `invite_org` directory so the command routes to that org's tenant
        /// group (the invite record and the membership both live there). Absent
        /// when the directory names none: it then routes to root
        /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        org: Option<OrgId>,
        /// The redeemer's account identity (its passkeys), read from the root
        /// account directory at propose and carried so the tenant group can
        /// register the new member from the entry alone — the redeemer is not yet
        /// a seeded member, so the tenant does not hold their account. Trusted at
        /// the same attestation boundary as the tenant seed's member projection;
        /// the redemption itself is authorized by the bearer token, re-verified
        /// on the tenant against its own invite record.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        redeemer: Option<Box<Account>>,
    },
    /// Withdraw an invite before it is used up: its creator, an admin, or
    /// whoever manages every team it names ([`SystemState::sees_invite`]),
    /// with their passkey consent (`org:<org> / __revoke_invite /
    /// { inviteKey }`).
    RevokeInvite {
        org: OrgId,
        invite_key: String,
        actor: AccountId,
        consent: Value,
    },
    /// Change an organization's settings ([`OrgSettings`]: whether its instances take
    /// guests, [`crate::types::Org::allow_guests`]): its owner or an admin, with passkey
    /// consent (`org:<org> / __set_org_settings / settings`). A setting left out is kept.
    SetOrgSettings {
        org: OrgId,
        settings: OrgSettings,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
    },
    /// Mint an instance invite ([`crate::types::AppInvite`]): whoever manages the instance's
    /// guests ([`SystemState::manages_grants`]), with passkey consent over
    /// [`app_invite_args`] (`<app> / __create_app_invite`), on any instance. Only the token's
    /// public key is logged.
    CreateAppInvite {
        invite_key: String,
        invite: crate::types::AppInvite,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
    },
    /// Withdraw an instance invite: its creator or whoever manages the instance's guests,
    /// with passkey consent (`<app> / __revoke_app_invite / { inviteKey }`).
    RevokeAppInvite {
        app_id: AppId,
        invite_key: String,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
    },
    /// Make a public link of an instance ([`crate::types::PublicLink`]): whoever may change
    /// its access ([`SystemState::manages_grants`]), with passkey consent over
    /// [`public_link_args`] (`<app> / __create_public_link`), while its organization allows
    /// public links. Only the token's public key is logged.
    CreatePublicLink {
        link_key: String,
        link: crate::types::PublicLink,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
    },
    /// Revoke a public link: its creator or whoever may change the instance's access, with
    /// passkey consent (`<app> / __revoke_public_link / { linkKey }`). It admits nobody from
    /// the next request.
    RevokePublicLink {
        app_id: AppId,
        link_key: String,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
    },
    /// Set the largest byte body a public link's visitor may send (`maxBodyBytes`, 0: none):
    /// whoever may change the instance's access, with passkey consent over
    /// [`public_link_bodies_args`] (`<app> / __set_public_link_bodies`)
    /// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
    SetPublicLinkBodies {
        app_id: AppId,
        link_key: String,
        max_body_bytes: u64,
        actor: AccountId,
        #[serde(default)]
        consent: Value,
    },
    /// Redeem an instance invite: `account` joins the instance's guest list. Carries the
    /// token key's signature over the redemption (`proof::sign_invite_redeem`), so a node
    /// that only saw the log cannot redeem one. One already listed spends no use.
    RedeemAppInvite {
        invite_key: String,
        account: AccountId,
        now: u64,
        signature: String,
    },
    /// Give apps their own access lists in one step: for each package
    /// named (absent: every package with an instance an `org` grant admits
    /// here), find or make its app team ([`crate::types::Team::app_package`]),
    /// give every person who reaches its instances now a row there, and give
    /// the instances its `team` grant in place of `org`. `shared` (absent: whether the
    /// organization then holds two app teams or more) closes every app team,
    /// rows filled in first, so nobody loses an app. A package's own `join`
    /// opens or closes its team alone ([`ScopeApp::join`], `shared` absent
    /// then means no other team changes), a close keeping everyone who
    /// reaches it or only the accounts named ([`ScopeApp::keep`]). An
    /// admin's, with their passkey consent over [`scope_apps_args`].
    ScopeApps {
        org: OrgId,
        #[serde(default)]
        apps: Option<Vec<ScopeApp>>,
        #[serde(default)]
        shared: Option<bool>,
        /// Random, from the API: new teams' ids derive from it
        /// (`app_team_id`), so every replica makes the same ones.
        nonce: String,
        actor: AccountId,
        consent: Value,
    },
    /// Set, rotate (`Some`) or remove (`None`) an organization's recovery
    /// key: the owner's, with their passkey consent (`org:<org> /
    /// __set_recovery_key / { publicKey }`). Cancels a pending recovery.
    SetRecoveryKey {
        org: OrgId,
        public_key: Option<String>,
        at: u64,
        actor: AccountId,
        consent: Value,
    },
    /// Start handing `org` to `account`: `signature` is the recovery key's
    /// ([`calimero_identity::recovery::sign_recovery`]) over `org`, `account`
    /// and `nonce`, made by whoever holds the seed. It may finish
    /// [`crate::types::RECOVERY_DELAY_SECS`] after `at`.
    StartRecovery {
        org: OrgId,
        account: AccountId,
        nonce: String,
        signature: String,
        at: u64,
    },
    /// Cancel the recovery handing `org` to `account`: the owner's, with
    /// their passkey consent (`__cancel_recovery / { account }`).
    CancelRecovery {
        org: OrgId,
        account: AccountId,
        actor: AccountId,
        consent: Value,
    },
    /// Finish a recovery once its delay passed: the account it names, with
    /// its passkey consent (`__finish_recovery / { org }`). The account
    /// becomes the owner; the previous owner leaves the organization and its
    /// apps there become the new owner's.
    FinishRecovery {
        org: OrgId,
        at: u64,
        actor: AccountId,
        consent: Value,
    },
}

/// The longest passkey label or alias, in characters.
const MAX_LABEL_CHARS: usize = 64;

/// How many aliases one account keeps.
const MAX_ALIASES: usize = 1000;

/// Refuses metadata over [`crate::types::MAX_METADATA_BYTES`].
fn metadata_fits(metadata: &Value) -> Result<(), &'static str> {
    if serde_json::to_vec(metadata).map_or(usize::MAX, |v| v.len())
        > crate::types::MAX_METADATA_BYTES
    {
        return Err("metadata is larger than 16 KiB");
    }
    Ok(())
}

/// The account activity entry for the passkey consent `cmd` carries, which
/// [`authorize`] verified and marked `used`: the account whose passkey gave
/// it, the method and subject it states, at the time it carries. None for an
/// operator's or an API key's proof, and for a consent with no time (a
/// sign-in's, whose entry comes from its session, or one an earlier release
/// logged), so replaying an earlier release's log adds nothing. A key's
/// follow-ups add one entry each, the call it approved.
fn approval_of(
    s: &SystemState,
    cmd: &SystemCmd,
    used: &str,
) -> Option<(AccountId, Vec<crate::types::ActivityEntry>)> {
    // The command's fields, under `args` (`{ "op", "args" }`).
    let Ok(Value::Object(mut tagged)) = serde_json::to_value(cmd) else {
        return None;
    };
    let Some(Value::Object(fields)) = tagged.remove("args") else {
        return None;
    };
    let consent = fields.into_iter().find_map(|(_, v)| {
        v.get("assertion")?;
        let c: crate::proof::Consent = serde_json::from_value(v).ok()?;
        (c.at > 0 && c.used().ok()? == used).then_some(c)
    })?;
    let passkey = consent.assertion.credential_id;
    let account = s.accounts.credentials.get(&passkey)?.clone();
    let text = |t: &str| t.chars().take(crate::types::ACTIVITY_TEXT_CHARS).collect();
    let entry = |method: &str, subject: &str| crate::types::ActivityEntry {
        at: consent.at,
        passkey: passkey.clone(),
        what: crate::types::Activity::Approval {
            method: text(method),
            subject: text(subject),
        },
    };
    let follow_ups = match cmd {
        SystemCmd::CreateApiKey { then, .. } => then.as_slice(),
        _ => &[],
    };
    let entries = std::iter::once(entry(&consent.statement.method, &consent.statement.subject))
        .chain(follow_ups.iter().map(|f| entry(&f.method, &f.app)))
        .collect();
    Some((account, entries))
}

/// The activity entry of a sign-in that opened `record`'s session, at its
/// opening (0, an earlier release's: none).
fn sign_in_of(record: &RefreshRecord) -> Option<crate::types::ActivityEntry> {
    Some(crate::types::ActivityEntry {
        at: record.opened_at,
        passkey: record.passkey.clone()?,
        what: crate::types::Activity::SignIn {
            app: record.app.clone(),
            origin: record.origin.clone(),
        },
    })
    .filter(|e| e.at > 0)
}

/// The system group's state machine.
#[derive(Default)]
pub struct SystemMachine {
    pub state: SystemState,
    /// The log index of the entry being applied (0 outside the log, in
    /// tests).
    index: u64,
    /// This cluster's name (`--cluster`): what a publisher binding is checked
    /// against at apply. It is fixed for a cluster's life (the storage key is
    /// derived from it), so every replica and every replay judges alike.
    cluster: String,
    /// Indexes and approval decisions derived from `state`, for the Raft
    /// messages of every app group ([`routing`]); dropped whenever `state`
    /// changes through [`Machine::apply`] or [`Machine::restore`].
    routing: routing::Routing,
    /// Which shard this machine is: the cluster-wide `Root` (group 1), or an
    /// organization's `Tenant` group. `apply` judges each command against this —
    /// a command routes to, and so applies on, exactly the shard that owns it
    /// ([`SystemCmd::shard_in`]); one that reaches the wrong shard is a routing bug,
    /// refused rather than applied. Defaults to `Root`.
    role: shard::ShardId,
    /// Which version of root's registries (the records a tenant replicates,
    /// `tenant_sync::root_diff`) this machine's state holds: taken anew from
    /// [`next_registries_epoch`] by every entry that may change one and by
    /// every restore, never by one that cannot (a sign-in, a sign-up without an
    /// invite, a key), so `Node::sync_tenant` scans a tenant's replica again only
    /// once root's registries may have moved. Local to this process, never
    /// logged or snapshotted: apply reads nothing from it.
    registries_epoch: u64,
    /// The accounts root's entries changed ([`account_log`]), for `Node::sync_tenant`. Local
    /// to this process, as `registries_epoch`.
    accounts_log: account_log::AccountLog,
    /// What an organization's backup holds of its state ([`founding_rows`]).
    founding: founding_rows::FoundingRows,
    /// Unit tests only: a machine made with `default()` applies every shard's
    /// commands, so one machine exercises every area's rules; one made with
    /// [`Self::new`] checks its role as a node's does.
    #[cfg(test)]
    every_shard: EveryShard,
}

/// Whether a unit test's machine applies every shard's commands (see
/// `SystemMachine::every_shard`): yes unless it was made for a role.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
struct EveryShard(bool);

#[cfg(test)]
impl Default for EveryShard {
    fn default() -> Self {
        Self(true)
    }
}

impl SystemMachine {
    /// The system machine of the cluster named `cluster`, serving `role`.
    #[must_use]
    pub fn new(cluster: String, role: shard::ShardId) -> Self {
        let state = SystemState {
            own_org: role.tenant_org(),
            ..SystemState::default()
        };
        Self {
            cluster,
            founding: founding_rows::FoundingRows::of(state.own_org.as_deref()),
            state,
            role,
            registries_epoch: next_registries_epoch(),
            #[cfg(test)]
            every_shard: EveryShard(false),
            ..Self::default()
        }
    }

    /// The root group's machine of the cluster named `cluster`: what group 1, the system
    /// group, applies with (the fuzz targets drive it).
    #[must_use]
    pub fn root(cluster: String) -> Self {
        Self::new(cluster, shard::ShardId::Root)
    }

    /// Unit tests only: every row of the state as a snapshot carries them.
    #[cfg(test)]
    pub fn snapshot_rows(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.state.to_rows().expect("the system state encodes")
    }

    /// Unit tests only: hold `rows` (a snapshot's, [`Self::snapshot_rows`]) as a replica
    /// that installed them does.
    #[cfg(test)]
    pub fn install(&mut self, rows: &[(Vec<u8>, Vec<u8>)]) {
        self.state = SystemState::from_rows(rows.iter().map(|(k, v)| (&k[..], &v[..])))
            .expect("the rows read back");
        self.reopen().expect("restores");
    }

    /// Unit tests only: the machine of the cluster named `cluster` that applies
    /// every shard's commands, as `default()`'s does.
    #[cfg(test)]
    pub fn every_shard(cluster: &str) -> Self {
        Self {
            cluster: cluster.to_owned(),
            ..Self::default()
        }
    }

    /// Whether `apply` checks that a command routed to this machine's role
    /// (always, but for a unit test's `default()` machine).
    const fn checks_its_shard(&self) -> bool {
        #[cfg(test)]
        {
            !self.every_shard.0
        }
        #[cfg(not(test))]
        {
            true
        }
    }

    /// The app group `group` replicates: an index probe, not a scan.
    #[must_use]
    pub fn app_of_group(&self, group: u64) -> Option<&AppRecord> {
        self.routing.app_of_group(&self.state, group)
    }

    /// The apps that name `node` a replica, by app id.
    pub fn apps_on(&self, node: u64) -> impl Iterator<Item = &AppRecord> + '_ {
        self.routing.apps_on(&self.state, node)
    }

    /// [`SystemState::release_may_hold`] for the app `group` replicates,
    /// cached until the state next changes; `None` for a group no app has.
    #[must_use]
    pub fn group_may_hold(&self, group: u64, release: Option<&str>) -> Option<bool> {
        self.routing.group_may_hold(&self.state, group, release)
    }

    /// The version of root's registries this state holds (see the field):
    /// equal at two reads only if no entry that may change a registry applied
    /// between them.
    #[must_use]
    pub const fn registries_epoch(&self) -> u64 {
        self.registries_epoch
    }

    /// Where this machine's log of changed accounts stands ([`account_log`]).
    #[must_use]
    pub const fn accounts_mark(&self) -> account_log::AccountMark {
        self.accounts_log.mark()
    }

    /// The accounts this machine's entries changed after `mark`, or `None` when it cannot
    /// tell ([`account_log::AccountLog::since`]).
    #[must_use]
    pub fn accounts_changed_since(
        &self,
        mark: account_log::AccountMark,
    ) -> Option<BTreeSet<AccountId>> {
        self.accounts_log.since(mark)
    }

    /// Drop what [`Self::app_of_group`], [`Self::apps_on`] and
    /// [`Self::group_may_hold`] derived: for a change to `state` made
    /// outside the log (tests).
    pub fn forget_routing(&mut self) {
        self.routing.forget();
    }
}

/// A registries epoch no machine of this process has held
/// ([`SystemMachine::registries_epoch`]): process-wide, so a group's machine made
/// again (a snapshot install, a group hosted again) never repeats one an
/// earlier machine had when a tenant's replica was checked against it.
fn next_registries_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Whether applying `cmd` leaves root's registries as they were (the records
/// `tenant_sync::root_diff` scans whole: packages, bundles, nodes,
/// deployments, publishers, package origins, the cluster's records, and the
/// organizations they name). Only the account and sign-up policy commands,
/// the frequent ones, are named; any other command takes a new epoch. A sign-up with an invite
/// may add its account to an organization, which a registry may name, so it
/// takes one too.
const fn keeps_registries(cmd: &SystemCmd) -> bool {
    match cmd {
        SystemCmd::CreateAccount { invite, .. } => invite.is_none(),
        _ => matches!(cmd.area(), Area::Accounts | Area::Sessions | Area::SignUp),
    }
}

fn ok(v: Value) -> Vec<u8> {
    // `Value`'s `Display` is its compact JSON and cannot fail.
    json!({ "ok": v }).to_string().into_bytes()
}

fn err(refused: &Rejection) -> Vec<u8> {
    refused.to_output()
}

/// Read a system command's output: its value, or its refusal of the kind
/// the answer's `code` names ([`Rejection::from_output`]).
///
/// # Errors
/// The command was refused, or the output is not JSON.
pub fn output(bytes: &[u8]) -> Result<Value, Rejection> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| Rejection::from(e.to_string()))?;
    if let Some(e) = v.get("err") {
        return Err(Rejection::from_output(&v, e));
    }
    Ok(v.get("ok").cloned().unwrap_or(Value::Null))
}

/// What `AcquireRun` answers when it refuses; `retryable` says a later acquire may succeed.
fn acquire_refused(code: &str, retryable: bool) -> Value {
    json!({ "state": "refused", "code": code, "retryable": retryable })
}

impl SystemMachine {
    /// Apply `cmd`, only once its proof holds ([`authorize`]): refused if it
    /// is new work its scope has lost ([`Self::new_work_refusal`]), else by its
    /// own rules. The proof is spent only when the command applies.
    fn run(&mut self, cmd: SystemCmd) -> Result<Value, Rejection> {
        // This command routed to this shard, so this shard owns it: one that
        // reaches the wrong system shard is a routing bug, refused not applied
        // ([`SystemCmd::shard_in`]). `SeedTenant` and the sync commands are the
        // node's own, written straight to the group they keep in step.
        // On a tenant, a command for an app (or invite) it does not hold is its
        // own still, and is refused by its own rules (`no such app`).
        let mut routed = cmd.shard_in(&self.state);
        if let (shard::ShardId::Tenant(org), shard::ShardId::Root) = (&self.role, &routed) {
            if cmd.on_tenant() {
                routed = shard::ShardId::Tenant(org.clone());
            }
        }
        if self.checks_its_shard()
            && !matches!(
                cmd,
                SystemCmd::SeedTenant { .. }
                    | SystemCmd::SyncTenantMarks { .. }
                    | SystemCmd::SyncTenantRoot { .. }
            )
            && routed != self.role
        {
            return Err("this command reached the wrong system shard".into());
        }
        let (used, taken_at) = authorize_at(&self.state, &cmd)?;
        if let Some(stall) = self.new_work_refusal(&cmd) {
            return Err(stall.rejection());
        }
        // Found before it applies: the command may remove the passkey.
        let approval = used
            .as_deref()
            .and_then(|used| approval_of(&self.state, &cmd, used));
        // A sign-in's proof is forgotten once its session expires: one whose
        // session expired by the last time proofs were forgotten may be a
        // forgotten proof logged again.
        let expiry = if used.is_some() {
            cmd.signed_session_expiry()
        } else {
            None
        };
        if expiry.is_some_and(|at| at <= *self.state.proofs_forgotten_through) {
            return Err("that sign-in's session has expired: sign in again".into());
        }
        let out = self.run_authorized(cmd)?;
        if let Some(used) = used {
            let _new = self.state.used_proofs.insert(used, expiry);
        }
        if taken_at > *self.state.operator_time {
            *self.state.operator_time = taken_at;
        }
        if let Some((account, entries)) = approval {
            for entry in entries {
                self.state.record_activity(&account, entry);
            }
        }
        Ok(out)
    }

    /// [`Self::run`] without the proof: the command's own rules and the
    /// new-work refusal, for tests of those rules.
    #[cfg(test)]
    fn run_unproven(&mut self, cmd: SystemCmd) -> Result<Value, Rejection> {
        if let Some(stall) = self.new_work_refusal(&cmd) {
            return Err(stall.rejection());
        }
        self.run_authorized(cmd)
    }

    /// Creating an app, upgrading one or installing a release is new work:
    /// past a release's deadline, refused for a scope that has not approved
    /// it. Judged at the time the command carries (the proposing node's
    /// clock, stamped once and replicated with it), so every replica, and
    /// every replay, decides the same. Anything else, calls included, goes on.
    fn new_work_refusal(&self, cmd: &SystemCmd) -> Option<Stall> {
        let s = &self.state;
        match cmd {
            SystemCmd::CreateApp { app, .. } => {
                s.stalled_for_release(s.governing_release(app), &app.org, app.created_at)
            }
            SystemCmd::UpgradeApp {
                app_id,
                bundle,
                at,
                release,
                ..
            } => {
                let a = s.apps.records.get(app_id)?;
                let to = s.governing(release.as_ref(), bundle, *at);
                s.stalled_for_release(to, &a.org, *at)
            }
            SystemCmd::InstallPackage {
                package,
                release,
                signer_id,
            } => s.install_stalled(
                &release.installed_by,
                (package, signer_id),
                release.installed_at,
            ),
            _ => None,
        }
    }

    /// Apply `cmd` by its own rules, its proof already judged ([`Self::run`]).
    fn run_authorized(&mut self, cmd: SystemCmd) -> Result<Value, Rejection> {
        if !keeps_registries(&cmd) {
            self.registries_epoch = next_registries_epoch();
        }
        // A landing takes nothing away, also where it makes the package's app team.
        let lands = matches!(cmd, SystemCmd::LandApp { .. });
        let held = (!lands).then(|| self.state.held_by_who_moves_in());
        let m = &mut Apply {
            state: &mut self.state,
            role: &self.role,
            cluster: &self.cluster,
        };
        let applied = match cmd.area() {
            Area::Fleet => fleet::apply(m, cmd),
            Area::Packages => packages::apply(m, cmd),
            Area::Apps => apps::apply(m, cmd),
            Area::Compute => compute::apply(m, cmd),
            Area::Accounts => accounts::apply(m, cmd),
            Area::Sessions => sessions::apply(m, cmd),
            Area::Recovery => recovery::apply(m, cmd),
            Area::Approvals => approvals::apply(m, cmd),
            Area::Deployments => deployments::apply(m, cmd),
            Area::SignUp => sign_up::apply(m, cmd),
            Area::Orgs => orgs::apply(m, cmd),
            Area::Updates => updates::apply(m, cmd),
        };
        self.state.leave_waiting_moves(&held.unwrap_or_default());
        applied
    }
}

/// What an area's `apply` sees while it applies an entry: the state it changes, the shard
/// this machine is and the cluster's name. Nothing else of the machine
/// (its routing cache, its registries epoch) and nothing outside it: the crate reaches no
/// clock, peer or log, and an area reaches only what every replica holds alike at this entry,
/// so it decides the same on each.
///
/// Spec: [The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)
pub(crate) struct Apply<'m> {
    pub(crate) state: &'m mut SystemState,
    /// Which shard applies it ([`SystemCmd::shard_in`]).
    pub(crate) role: &'m shard::ShardId,
    /// This cluster's name (`--cluster`), fixed for the cluster's life.
    pub(crate) cluster: &'m str,
}

/// A refusal: no account recovery code is (still) known under that key.
pub const UNKNOWN_RECOVERY_CODE: &str = "unknown or used recovery code";
/// A refusal: a recovery of the account is under way already.
pub const ACCOUNT_RECOVERY_PENDING: Rejection = Rejection::new(
    RejectionKind::RecoveryPending,
    "a recovery of this account is under way",
);
/// A refusal: no recovery of the account is under way (for that passkey).
pub const NO_ACCOUNT_RECOVERY_PENDING: &str = "no recovery of this account is under way";

/// A refusal: the organization holds no recovery key.
pub const NO_RECOVERY_KEY: Rejection = Rejection::new(
    RejectionKind::NoRecoveryKey,
    "this organization has no recovery key",
);
/// A refusal: a recovery is under way already.
pub const RECOVERY_PENDING: Rejection = Rejection::new(
    RejectionKind::RecoveryPending,
    "a recovery of this organization is under way",
);
/// A refusal: the bundle a backup's state runs is no longer installed.
pub const RESTORE_BUNDLE_GONE: &str =
    "the bundle the backup's state runs is no longer installed: install that release again first";
/// A refusal: no recovery under way for that account.
pub const NO_RECOVERY_PENDING: &str =
    "no recovery of this organization is under way for that account";
/// A refusal: a change of that kind is under way already
/// ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
pub const CHANGE_PENDING: Rejection = Rejection::new(
    RejectionKind::ChangePending,
    "a change of this kind is under way: cancel it or wait for it to finish",
);
/// A refusal: the change's wait has not passed.
pub const CHANGE_NOT_READY: Rejection = Rejection::new(
    RejectionKind::ChangeNotReady,
    "the change may finish only once its wait has passed",
);
/// A refusal: no such change is under way.
pub const NO_CHANGE_PENDING: Rejection =
    Rejection::new(RejectionKind::NotFound, "no such change is under way");
/// A refusal: the passkey is newer than what it would cancel
/// ([Older passkeys outrank newer ones](https://calimero-network.github.io/core/protocol/identities/#older-passkeys-outrank-newer-ones)).
pub const PASSKEY_TOO_NEW: Rejection = Rejection::new(
    RejectionKind::PasskeyTooNew,
    "a passkey added recently, or after this started, cannot cancel it: use an older passkey",
);
/// A refusal: the recovery's delay has not passed.
pub const RECOVERY_NOT_READY: Rejection = Rejection::new(
    RejectionKind::RecoveryNotReady,
    "the recovery may finish only once its delay has passed",
);
/// A refusal: someone but the owner manages the recovery key.
pub const OWNER_ONLY_RECOVERY: &str = "only the organization's owner manages its recovery";

/// A recovery key as the organization keeps it, refused unless it is an
/// Ed25519 public key.
fn recovery_key_of(public_key: String, at: u64) -> Result<crate::types::OrgRecovery, &'static str> {
    let _key = calimero_identity::recovery::parse_public(&public_key)
        .map_err(|_| "a recovery key is a base64url Ed25519 public key")?;
    Ok(crate::types::OrgRecovery {
        public_key,
        set_at: at,
        pending: None,
    })
}

/// A system command as the bytes it is logged as: CBOR (`crate::stored::entry`).
///
/// # Errors
/// What its `Serialize` refuses (nothing a command holds: no NaN).
pub fn encode_cmd(cmd: &SystemCmd) -> Result<Vec<u8>, calimero_cbor::Error> {
    crate::stored::entry(cmd)
}

/// A system log entry's command.
///
/// # Errors
/// When it is not a command this release decodes.
pub fn decode_cmd(bytes: &[u8]) -> Result<SystemCmd, calimero_cbor::Error> {
    crate::stored::read(bytes)
}

/// The system machine as the log runs it: `calimero-node` drives these as a
/// `calimero_log::Machine`, handing it the group's rows and each batch.
impl SystemMachine {
    /// Read the state from `store` (the group's rows) from now on.
    pub fn attach_store(&mut self, store: rows::Store) {
        self.state.attach(store);
        self.state.own_org = self.role.tenant_org();
    }

    /// Apply the log entry `command` at `index`, handing what it wrote to `tx`: its answer,
    /// and what it may change for live views when it applied ([`effects`]). An entry that does
    /// not decode, or that met a row it could not read, stops the group (`tx.fail`);
    /// `undecodable` counts one that does not decode and answers the count so far.
    pub fn apply_entry(
        &mut self,
        index: u64,
        command: &[u8],
        tx: &mut dyn rows::RowWrites,
        undecodable: impl FnOnce() -> u64,
    ) -> (Vec<u8>, Option<effects::SysEffect>) {
        self.index = index;
        // `apply` reads the rows, never a table's read cache (`rows::Collection::CACHED`).
        if let Some(store) = self.state.store() {
            store.applying(true);
        }
        // Whatever the entry changes, what was derived from the state goes.
        self.routing.forget();
        // A fault a reader met outside the log is not this entry's.
        let _before = self.state.store().and_then(rows::Store::take_fault);
        let out = match decode_cmd(command) {
            Ok(cmd) => {
                let effect = match &cmd {
                    SystemCmd::MirrorTenant { org, records, .. } => {
                        effects::mirror_effect(&self.state, org, records)
                    }
                    _ => effects::effect_of(&cmd),
                };
                match self.run(cmd) {
                    Ok(v) => (ok(v), Some(effect)),
                    Err(e) => (err(&e), None),
                }
            }
            Err(e) => {
                // A feature gate keeps every entry within what each node
                // applies (`cluster_version`): one that does not decode here
                // was written by a later release (this node rolled back, or
                // joined on an older one). Skipping it would leave this node
                // serving a state the others no longer have (a revoked key
                // still working here), so the group stops on it instead.
                // Named, never quoted: a decoder's words can quote the entry (a name, an
                // email), and the operator reads this line and the stop reason.
                let n = undecodable();
                let named = crate::log_safe::cbor(&e);
                error!(index, error_kind = %named, undecodable = n,
                    "a system entry this node cannot decode: the system group stops here; run a release that reads it");
                tx.fail(&format_args!(
                    "system entry {index} does not decode: {named}"
                ));
                (
                    err(&Rejection::from(format!("malformed command: {e}"))),
                    None,
                )
            }
        };
        // A row this entry read but could not (a storage fault, a row of another shape)
        // stops the group here, as a read through the batch would: the entry may have
        // applied differently from the other replicas.
        if let Some(fault) = self.state.store().and_then(rows::Store::take_fault) {
            tx.fail(&format_args!("system entry {index}: {fault}"));
        }
        let touched = self.state.accounts.records.take_touched();
        if self.state.own_org.is_none() {
            self.accounts_log.note(touched);
        }
        let state = &mut self.state;
        self.founding.note(index, tx, |tx| state.flush(tx));
        if let Some(store) = self.state.store() {
            store.applying(false);
        }
        out
    }

    /// The batch committed: the store lets go of what it held for it.
    pub fn committed(&mut self) {
        self.state.committed();
    }

    /// Read the state again from the group's rows (after a restart, a snapshot install, or
    /// the group's Raft core stopping); a machine with no store (a unit test's) holds its rows
    /// itself, and keeps them.
    ///
    /// # Errors
    /// A row that does not read back.
    pub fn reopen(&mut self) -> eyre::Result<()> {
        if let Some(store) = self.state.store().cloned() {
            self.state.attach(store.clone());
            if let Some(fault) = store.take_fault() {
                eyre::bail!("the system state does not read back: {fault}");
            }
        }
        self.state.own_org = self.role.tenant_org();
        self.routing.forget();
        self.registries_epoch = next_registries_epoch();
        self.accounts_log = account_log::AccountLog::default();
        self.founding = founding_rows::FoundingRows::of(self.state.own_org.as_deref());
        Ok(())
    }

    /// The log index of the entry last applied (0 outside the log).
    #[must_use]
    pub const fn index(&self) -> u64 {
        self.index
    }
}

#[cfg(test)]
mod queue_tests;

#[cfg(test)]
mod answer_tests;
#[cfg(test)]
mod prop_tests;
#[cfg(test)]
mod rows_tests;
#[cfg(test)]
mod tests;
