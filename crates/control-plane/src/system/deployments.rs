//! System commands for deployers, the cluster's owner and deployments.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either
//! is one call to a function of its own, in the order of the arms, and each
//! refusal of this area's own rules is a named [`Rejection`] below.
//! The `SystemState` queries only this area calls are in its `impl SystemState` block.
//!
//! This area owns its tables ([`DeploymentTables`]): deployers, the cluster owner, deployments, their secrets and the operator's secrets.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::*;

pub const INSTANCE_RESERVATION_SECS: u64 = 10 * 60; // seconds an unmade instance's place counts

/// The deployments area's tables. [`SystemState`] holds them flattened (`deployments`), so the state's rows
/// and its JSON are what they were when these were its own fields: each keeps its row name.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentTables {
    /// Who may install apps where deployments are granted
    /// ([`Governance::deployments`]), by [`Deployer::key`]
    /// (`account:<id>`, `org:<id>`); [`SystemState::may_deploy`] judges them.
    /// Left out when empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub deployers: TrackedMap<String, DeployerGrant>,
    /// The cluster's owner (`SetClusterOwner`), named once by the operator
    /// where governance says `deployers: owner`; from then on it grants
    /// deployers, not the operator.
    #[serde(default, skip_serializing_if = "rows::skip::none")]
    pub cluster_owner: Tracked<Option<Deployer>>,
    /// Deployments by id: each an owner's list of the apps it offers, every
    /// entry naming one installed release ([`Deployment`]). Left out when
    /// empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    #[serde(rename = "deployments")]
    pub records: TrackedMap<String, Deployment>,
    /// The values a deployment's managers set for secrets its offered releases
    /// declare (`SetDeploymentSecret`), by deployment id, then name: every
    /// instance created from it uses one unless it set its own. Never in an
    /// answer, a report or a log line: only the outbound gate reads a value
    /// (`Node::outbound_for`, [`SystemState::deployment_secrets_of`]); the
    /// routes answer each one's fingerprint. Left out when empty, so state from
    /// before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub deployment_secrets: TrackedMap<String, crate::secrets::InstanceSecrets>,
    /// The sign-up gate each deployment's managers named (`SetDeploymentGate`), by deployment
    /// id: a sign-up through it on the node's sign-in page needs the gate's admission first
    /// ([`SignUpGate`]). Left out when empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub deployment_gates: TrackedMap<String, SignUpGate>,
    /// The cluster operator's secret values (`SetOperatorSecret`), by name, each scoped to
    /// packages, signers and hosts and reaching only the instances it grants
    /// ([`SystemState::operator_secrets_for`]). Never in an answer, a report or a log line.
    /// Left out when empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub operator_secrets: TrackedMap<String, OperatorSecret>,
    /// How many changes the operator's secrets took: each signed change names the next, so an
    /// unused signature goes stale once another lands. Left out when 0.
    #[serde(default, skip_serializing_if = "rows::skip::zero")]
    pub operator_secrets_version: Tracked<u64>,
    /// What each grantee spent this month with each of the operator's limited secrets, by
    /// secret name, then grantee (`app:<id>`, `org:<id>`) or the secret's total over every run
    /// that carried it ([`SECRET_TOTAL`]): the sums of the nodes'
    /// `NoteOperatorSecretUse` ([`SecretUse`]). A grant revoked or dropped takes its row with
    /// it (never the total's), and the secret cleared all of them. Left out when empty, so state from before reads and
    /// writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub operator_secret_use: TrackedMap<String, BTreeMap<String, SecretUse>>,
    /// The operator's cap on each deployment's instances (`SetInstanceCap`), by deployment id.
    /// Left out when empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub instance_caps: TrackedMap<String, InstanceCap>,
    /// The places installs hold under a deployment's cap (`ReserveInstance`), by instance id. Left
    /// out when empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub instance_reservations: TrackedMap<AppId, InstanceReservation>,
    /// The installs admitted in a minute under a deployment's rate, by deployment id. Left out when
    /// empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub instance_windows: TrackedMap<String, InstanceWindow>,
}

impl DeploymentTables {
    /// Read `store`: each field as it holds it ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.deployers = TrackedMap::load(store, "deployers");
        self.cluster_owner = Tracked::load(store, "cluster_owner");
        self.records = TrackedMap::load(store, "deployments");
        self.deployment_secrets = TrackedMap::load(store, "deployment_secrets");
        self.deployment_gates = TrackedMap::load(store, "deployment_gates");
        self.operator_secrets = TrackedMap::load(store, "operator_secrets");
        self.operator_secrets_version = Tracked::load(store, "operator_secrets_version");
        self.operator_secret_use = TrackedMap::load(store, "operator_secret_use");
        self.instance_caps = TrackedMap::load(store, "instance_caps");
        self.instance_reservations = TrackedMap::load(store, "instance_reservations");
        self.instance_windows = TrackedMap::load(store, "instance_windows");
    }

    /// Hand what changed to `store` ([`SystemState::flush`]).
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.deployers.flush("deployers", store);
        self.cluster_owner.flush("cluster_owner", store);
        self.records.flush("deployments", store);
        self.deployment_secrets.flush("deployment_secrets", store);
        self.deployment_gates.flush("deployment_gates", store);
        self.operator_secrets.flush("operator_secrets", store);
        self.operator_secrets_version
            .flush("operator_secrets_version", store);
        self.operator_secret_use.flush("operator_secret_use", store);
        self.instance_caps.flush("instance_caps", store);
        self.instance_reservations
            .flush("instance_reservations", store);
        self.instance_windows.flush("instance_windows", store);
    }

    /// Every row of these fields, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.deployers.write_all("deployers", out);
        self.cluster_owner.write("cluster_owner", out);
        self.records.write_all("deployments", out);
        self.deployment_secrets.write_all("deployment_secrets", out);
        self.deployment_gates.write_all("deployment_gates", out);
        self.operator_secrets.write_all("operator_secrets", out);
        self.operator_secrets_version
            .write("operator_secrets_version", out);
        self.operator_secret_use
            .write_all("operator_secret_use", out);
        self.instance_caps.write_all("instance_caps", out);
        self.instance_reservations
            .write_all("instance_reservations", out);
        self.instance_windows.write_all("instance_windows", out);
    }
}

/// What `SetDeploymentsGranted` answers: the cluster's governance after.
#[derive(Debug, Serialize, Deserialize)]
pub struct GovernanceSet {
    pub governance: Governance,
}

/// What `SetClusterOwner` answers: the owner named.
#[derive(Debug, Serialize, Deserialize)]
pub struct ClusterOwnerNamed {
    pub owner: Deployer,
}

/// What `GrantDeployer` answers: the grant's key, whom it names and its terms.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeployerGranted {
    pub key: String,
    pub deployer: Deployer,
    pub grant: DeployerGrant,
}

/// What `RevokeDeployer` answers: the key of the grant withdrawn.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeployerRevoked {
    pub key: String,
}

/// What `CreateDeployment` answers: its id and record.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeploymentMade {
    pub id: String,
    pub deployment: Deployment,
}

/// What `OfferApp` answers: the offer now in force.
#[derive(Debug, Serialize, Deserialize)]
pub struct AppOffered {
    pub deployment: String,
    pub app: String,
    pub offer: Offer,
}

/// What `WithdrawApp` answers.
#[derive(Debug, Serialize, Deserialize)]
pub struct AppWithdrawn {
    pub deployment: String,
    pub app: String,
}

/// What `DeleteDeployment` answers.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeploymentDeleted {
    pub deployment: String,
}

/// What `OfferDeployment` answers: the offer as logged.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeploymentOffered {
    pub deployment: String,
    pub transfer: PendingTransfer,
}

/// What `AcceptDeployment` answers: its new and previous owner, the secret names dropped,
/// and whether a sign-up gate was.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentAccepted {
    pub deployment: String,
    pub owner: Deployer,
    pub from: Deployer,
    pub secrets_dropped: Vec<String>,
    pub gate_dropped: bool,
}

/// What `CancelDeploymentTransfer` answers.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeploymentTransferCancelled {
    pub deployment: String,
}

/// The operator's cap on one deployment's instances: how many exist at once, and how many installs the cluster admits a minute.
/// Spec: [Instance cap](https://calimero-network.github.io/core/protocol/governance/#instance-cap)
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstanceCap {
    /// Instances made from it that exist at once, the apps a unit creates with one not
    /// counted ([`SystemState::instances_from`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u32>,
    /// Installs admitted for it in one minute of the commands' own times (Unix seconds / 60),
    /// counted once for the whole cluster, however many nodes it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_minute: Option<u32>,
}

impl InstanceCap {
    /// Whether it bounds nothing.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.total.is_none() && self.per_minute.is_none()
    }
}

/// A place an install holds under its deployment's cap (`ReserveInstance`), counted until root holds its instance or it expires.
/// Spec: [Instance cap](https://calimero-network.github.io/core/protocol/governance/#instance-cap)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstanceReservation {
    pub deployment: String,
    /// The install's time (Unix seconds), the instance's `createdAt`.
    pub at: u64,
}

/// The installs admitted under a deployment's rate in one minute, counted at reservation so a
/// deleted instance gives nothing back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstanceWindow {
    pub minute: u64,
    pub count: u32,
}

/// Whether a place an install holds still counts at `at`: [`INSTANCE_RESERVATION_SECS`]
/// past its own time. One stamped after `at` (a proposer's clock ahead) counts.
fn reservation_live(r: &InstanceReservation, at: u64) -> bool {
    r.at.saturating_add(INSTANCE_RESERVATION_SECS) > at
}

/// What the operator signs to set a deployment's instance cap (`cluster / __set_instance_cap
/// / { deployment, cap }`).
#[must_use]
pub fn instance_cap_args(deployment: &str, cap: &InstanceCap) -> Value {
    json!({ "deployment": deployment, "cap": cap })
}

/// Why an instance from a deployment, or the organization made for it, is refused: the
/// deployment holds as many instances as its cap allows, or admitted as many this minute.
fn instances_full() -> Rejection {
    Rejection::quota("instances of this deployment")
}

/// What `SetInstanceCap` answers: the cap now in force (empty: none).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceCapSet {
    pub deployment: String,
    pub cap: InstanceCap,
}

/// What `SetDeploymentSecret` answers: never the value, its fingerprint.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentSecretSet {
    pub deployment: String,
    pub name: String,
    pub fingerprint: String,
    pub set_by: String,
    pub set_at: u64,
}

/// A deployment's sign-up gate: where the node's sign-in page sends a person signing up
/// through the deployment before their passkey is made (`url`, the account request bound in),
/// and the Ed25519 key whose signed admission for that request the node accepts (`key`,
/// base64url of 32 bytes; [`crate::proof::admission_message`]). What runs at the gate (a
/// captcha, an email code) is the gate's: the node names no provider.
///
/// Spec: [Sign-up gates](https://calimero-network.github.io/core/protocol/consent-page/#sign-up-gates)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignUpGate {
    /// An `https` URL (`http` on a localhost name, for a gate beside a local node), at most
    /// [`MAX_GATE_URL_BYTES`], with no fragment: the page adds the request's parameters to it.
    pub url: String,
    /// Base64url of the gate's Ed25519 public key.
    pub key: String,
}

/// The longest URL a sign-up gate is named with.
pub const MAX_GATE_URL_BYTES: usize = 512;
/// The bytes of a gate's Ed25519 public key.
const GATE_KEY_BYTES: usize = 32;

/// A sign-up gate whose URL is not one the page may send a person to.
const BAD_GATE_URL: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a sign-up gate's URL is https (http on a localhost name), without a fragment, at most 512 bytes",
);
/// A sign-up gate whose key is not an Ed25519 public key.
const BAD_GATE_KEY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a sign-up gate's key is an Ed25519 public key: 32 bytes, base64url",
);
/// A removal of a gate the deployment does not have.
const NO_DEPLOYMENT_GATE: Rejection = Rejection::new(
    RejectionKind::NotFound,
    "this deployment names no sign-up gate",
);

impl SignUpGate {
    /// Whether the gate is one a deployment may name: its URL a web page the sign-in page may
    /// send a person to, its key an Ed25519 public key.
    ///
    /// # Errors
    /// `400 REJECTED`, saying which.
    pub fn check(&self) -> Result<(), Rejection> {
        if self.url.len() > MAX_GATE_URL_BYTES {
            return Err(BAD_GATE_URL);
        }
        let url = url::Url::parse(&self.url).map_err(|_| BAD_GATE_URL)?;
        let loopback = url.host_str().is_some_and(crate::origins::is_localhost);
        let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
        if !scheme_ok || url.fragment().is_some() || url.host().is_none() {
            return Err(BAD_GATE_URL);
        }
        let key = calimero_identity::from_b64url(&self.key).map_err(|_| BAD_GATE_KEY)?;
        if key.len() != GATE_KEY_BYTES {
            return Err(BAD_GATE_KEY);
        }
        Ok(())
    }
}

/// What `SetDeploymentGate` answers: the deployment's gate after (`None`: dropped).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentGateSet {
    pub deployment: String,
    pub gate: Option<SignUpGate>,
}

/// What a manager consents to when naming or dropping a deployment's gate (`deployment:{id} /
/// __set_gate`).
#[must_use]
pub fn gate_args(gate: Option<&SignUpGate>) -> Value {
    json!({ "gate": gate })
}

/// What `SetDeploymentHub` answers: the hub named, or `None` once cleared.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeploymentHubSet {
    pub deployment: String,
    pub hub: Option<AppId>,
}

/// Why `SetDeploymentHub` refuses an instance: not one of the deployment its owner holds
/// ([`SystemState::holds_hub`]).
pub const HUB_NOT_HELD: &str =
    "a deployment's hub is an instance of that deployment its owner holds, in the owner's organization";

/// What `ClearDeploymentSecret` answers.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeploymentSecretCleared {
    pub deployment: String,
    pub name: String,
}

/// What `SetDeploymentSignUp` answers: the setting now in force.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentSignUpSet {
    pub deployment: String,
    pub sign_up: DeploymentSignUp,
}

/// What a manager consents to when setting a deployment's sign-up
/// (`deployment:{id} / __set_sign_up`): the whole setting.
#[must_use]
pub fn deployment_sign_up_args(sign_up: &DeploymentSignUp) -> Value {
    json!({ "signUp": sign_up })
}

/// Whether a deployment's sign-up setting is one apply takes: 1 to [`MAX_DEPLOYMENT_SIGN_UPS_PER_MINUTE`]
/// a minute and a total of at least 1. `400 REJECTED` naming the bounds.
pub fn check_deployment_sign_up(sign_up: &DeploymentSignUp) -> Result<(), Rejection> {
    if !(1..=MAX_DEPLOYMENT_SIGN_UPS_PER_MINUTE).contains(&sign_up.per_minute) || sign_up.total == 0
    {
        return Err(Rejection::with(
            RejectionKind::Rejected,
            format!(
                "a deployment's sign-up takes 1 to {MAX_DEPLOYMENT_SIGN_UPS_PER_MINUTE} accounts \
                 a minute, and a total of at least 1"
            ),
        ));
    }
    Ok(())
}

/// An operator secret as `SetOperatorSecret` and `GET /ops/secrets` answer it: never the
/// value, its fingerprint.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorSecretView {
    pub name: String,
    pub fingerprint: String,
    pub set_at: u64,
    pub packages: BTreeSet<String>,
    pub signers: BTreeSet<String>,
    pub hosts: BTreeSet<String>,
    pub grants: BTreeSet<String>,
    /// Its monthly ceiling per grantee; left out when it has none.
    #[serde(default, skip_serializing_if = "SecretLimits::is_empty")]
    pub limits: SecretLimits,
}

impl OperatorSecretView {
    #[must_use]
    pub fn of(name: &str, s: &OperatorSecret) -> Self {
        Self {
            name: name.to_owned(),
            fingerprint: s.fingerprint.clone(),
            set_at: s.set_at,
            packages: s.packages.clone(),
            signers: s.signers.clone(),
            hosts: s.hosts.clone(),
            grants: s.grants.iter().cloned().map(String::from).collect(),
            limits: s.limits.clone(),
        }
    }
}

/// The most unit patterns one secret's [`SecretLimits`] names.
pub const MAX_SECRET_LIMIT_UNITS: usize = 16;
/// The most a pattern of [`SecretLimits::units`] spans: a reported unit's longest
/// (`MAX_USAGE_UNIT_BYTES`), and its `*`.
pub const MAX_SECRET_LIMIT_PATTERN_BYTES: usize = 129;
/// The most grantees one `NoteOperatorSecretUse` names.
pub const MAX_SECRET_USE_NOTES: usize = 1024;

/// The operator's monthly ceiling on one of its secrets: per grantee (each instance, or each
/// organization, it grants), and in `total` over everything the secret reached. Reached, a
/// request that would carry the secret is refused (`SecretLimitReached`) and the secret is not
/// attached, until the UTC month turns.
///
/// `requests` counts the requests a node sent carrying the secret: the node counts them, so
/// no app can avoid it. `units` caps what the runs that carried it reported with
/// `env::usage`, by pattern: a unit's name, or a prefix ending in `*` (`tokens_in:*`, or
/// `*` for every unit). Reported usage is the app's own word, so unit limits come with a
/// request limit beside them, per grantee and in `total` alike ([`Self::check`]).
///
/// Spec: [The operator's ceiling](https://calimero-network.github.io/core/protocol/secrets/#the-operators-ceiling)
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretLimits {
    /// Requests carrying the secret, per grantee and month.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
    /// Reported units per grantee and month, by pattern.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub units: BTreeMap<String, u64>,
    /// The secret's month over every grantee and instance it reached, whatever grant it
    /// reached them through: per-grantee limits leave the sum of many grantees unbounded.
    #[serde(default, skip_serializing_if = "SecretCap::is_empty")]
    pub total: SecretCap,
}

/// A secret's month over every grantee and instance it reached ([`SecretLimits::total`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretCap {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub units: BTreeMap<String, u64>,
}

impl SecretCap {
    /// No total.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.requests.is_none() && self.units.is_empty()
    }

    /// The first limit `used` reached, `{limit} a month`.
    #[must_use]
    pub fn reached(&self, used: &SecretUse) -> Option<String> {
        cap_reached(self.requests, &self.units, used)
    }
}

/// The first of `requests` and `units` that `used` reached, `{limit} a month`.
fn cap_reached(
    requests: Option<u64>,
    units: &BTreeMap<String, u64>,
    used: &SecretUse,
) -> Option<String> {
    if let Some(limit) = requests.filter(|l| used.requests >= *l) {
        return Some(format!("{limit} requests a month"));
    }
    units.iter().find_map(|(pattern, limit)| {
        let spent = used.units.get(pattern).copied().unwrap_or(0);
        (spent >= *limit).then(|| format!("{limit} of {pattern} a month"))
    })
}

/// Whether `requests` and `units` are a well-formed cap.
fn check_cap(requests: Option<u64>, units: &BTreeMap<String, u64>) -> Result<(), Rejection> {
    if units.len() > MAX_SECRET_LIMIT_UNITS || !units.keys().all(|p| is_unit_pattern(p)) {
        return Err(Rejection::with(
            RejectionKind::Rejected,
            format!(
                "a secret's limits name at most {MAX_SECRET_LIMIT_UNITS} units, each a unit \
                 name of [a-z0-9_:./-], or a prefix of one ending in `*`"
            ),
        ));
    }
    if !units.is_empty() && requests.is_none() {
        return Err(UNITS_WITHOUT_REQUESTS);
    }
    Ok(())
}

impl SecretLimits {
    /// No ceiling at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.requests.is_none() && self.units.is_empty() && self.total.is_empty()
    }

    /// Whether these limits are well formed: per grantee and in `total`, at most
    /// [`MAX_SECRET_LIMIT_UNITS`] patterns, each a unit name or a prefix of one ending in
    /// `*`, and a request limit beside any.
    ///
    /// # Errors
    /// `400 REJECTED` naming what does not hold.
    pub fn check(&self) -> Result<(), Rejection> {
        check_cap(self.requests, &self.units)?;
        check_cap(self.total.requests, &self.total.units)
    }

    /// The first per-grantee limit `used` reached, worded for the app's developer: never the
    /// secret.
    #[must_use]
    pub fn reached(&self, used: &SecretUse) -> Option<String> {
        cap_reached(self.requests, &self.units, used)
    }

    /// The unit patterns kept for a grantee (`Some`) or the total (`None`).
    #[must_use]
    pub fn patterns(&self, grantee: Option<&Grantee>) -> &BTreeMap<String, u64> {
        if grantee.is_some() {
            &self.units
        } else {
            &self.total.units
        }
    }

    /// Whether use is kept for a grantee (`Some`) or the total (`None`).
    #[must_use]
    pub fn keeps(&self, grantee: Option<&Grantee>) -> bool {
        if grantee.is_some() {
            self.requests.is_some() || !self.units.is_empty()
        } else {
            !self.total.is_empty()
        }
    }
}

/// Whether `pattern` matches a unit name or a prefix of one ending in `*`.
fn is_unit_pattern(pattern: &str) -> bool {
    let name = pattern.strip_suffix('*').unwrap_or(pattern);
    pattern.len() <= MAX_SECRET_LIMIT_PATTERN_BYTES
        && (name.len() < pattern.len() || !name.is_empty())
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b':' | b'.' | b'/' | b'-'))
}

/// Whether the [`SecretLimits::units`] pattern `pattern` covers the reported unit `unit`.
#[must_use]
pub fn unit_matches(pattern: &str, unit: &str) -> bool {
    pattern
        .strip_suffix('*')
        .map_or(pattern == unit, |prefix| unit.starts_with(prefix))
}

/// The UTC month of `unix_secs`, as `yyyymm` (202612): what a secret's ceiling resets on.
#[must_use]
pub fn utc_month(unix_secs: u64) -> u32 {
    let at = i64::try_from(unix_secs)
        .ok()
        .and_then(|s| time::OffsetDateTime::from_unix_timestamp(s).ok())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    u32::try_from(at.year()).unwrap_or(0) * 100 + u32::from(u8::from(at.month()))
}

/// What one grantee spent with one of the operator's secrets in the UTC month `month`
/// (`yyyymm`): the requests sent carrying it, and the units of each of the secret's
/// [`SecretLimits::units`] patterns its runs reported.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretUse {
    pub month: u32,
    #[serde(default)]
    pub requests: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub units: BTreeMap<String, u64>,
}

impl SecretUse {
    /// This use as of month `month`: itself in that month, nothing in a later one.
    #[must_use]
    pub fn in_month(&self, month: u32) -> Self {
        if self.month == month {
            self.clone()
        } else {
            Self {
                month,
                ..Self::default()
            }
        }
    }

    /// Adds `other`, of the same month.
    pub fn add(&mut self, other: &Self) {
        self.requests = self.requests.saturating_add(other.requests);
        for (pattern, n) in &other.units {
            let held = self.units.entry(pattern.clone()).or_default();
            *held = held.saturating_add(*n);
        }
    }
}

/// One line of a `NoteOperatorSecretUse`: what runs that carried the operator's secret
/// `name` spent for `grantee` in `use_.month`; no grantee: toward the secret's total, which
/// every run carrying it adds to, whatever grant it reached the run through.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretUseNote {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grantee: Option<Grantee>,
    #[serde(rename = "use")]
    pub use_: SecretUse,
}

/// What `ClearOperatorSecret` answers.
#[derive(Debug, Serialize, Deserialize)]
pub struct OperatorSecretCleared {
    pub name: String,
}

/// The method and arguments the operator signs for a change of its secrets: the change
/// (a value by its SHA-256 and fingerprint, never the value) and the version it makes, so a
/// signature another change outdated is stale. `None` for any other command.
#[must_use]
pub fn operator_secret_statement(cmd: &SystemCmd) -> Option<(&'static str, Value)> {
    Some(match cmd {
        SystemCmd::SetOperatorSecret {
            name,
            value,
            packages,
            signers,
            hosts,
            limits,
            version,
            ..
        } => {
            let mut args = json!({ "name": name, "fingerprint": value.fingerprint(),
                "digest": value.digest(), "packages": packages, "signers": signers,
                "hosts": hosts, "version": version });
            // Only a secret with a ceiling states it: one without signs what it signed before.
            if let (false, Some(obj)) = (limits.is_empty(), args.as_object_mut()) {
                let _prev = obj.insert("limits".to_owned(), json!(limits));
            }
            ("__set_operator_secret", args)
        }
        SystemCmd::ClearOperatorSecret { name, version, .. } => (
            "__clear_operator_secret",
            json!({ "name": name, "version": version }),
        ),
        SystemCmd::GrantOperatorSecret {
            name,
            grantee,
            version,
            ..
        } => (
            "__grant_operator_secret",
            json!({ "name": name, "grantee": grantee, "version": version }),
        ),
        SystemCmd::RevokeOperatorSecret {
            name,
            grantee,
            version,
            ..
        } => (
            "__revoke_operator_secret",
            json!({ "name": name, "grantee": grantee, "version": version }),
        ),
        _ => return None,
    })
}

/// An operator secret's name, value and scope as apply takes them, judged by the API first
/// too: a secret's name, a value that fits, and 1 to [`MAX_OPERATOR_SECRET_SCOPE`] packages,
/// `did:key` signers and lowercase hosts without a port.
///
/// # Errors
/// The refusal of the first that does not hold.
pub fn check_operator_secret(
    name: &str,
    value: &crate::secrets::SecretValue,
    packages: &BTreeSet<String>,
    signers: &BTreeSet<String>,
    hosts: &BTreeSet<String>,
) -> Result<(), Rejection> {
    if !calimero_bundle::is_secret_name(name) {
        return Err(BAD_SECRET_NAME);
    }
    if !value.fits() {
        return Err(crate::secrets::SECRET_VALUE_SIZE.into());
    }
    let sized = |list: &BTreeSet<String>, ok: &dyn Fn(&str) -> bool| {
        (1..=MAX_OPERATOR_SECRET_SCOPE).contains(&list.len()) && list.iter().all(|i| ok(i))
    };
    let named = |i: &str| !i.is_empty() && i.len() <= calimero_bundle::MAX_USE_FIELD_BYTES;
    let signer = |i: &str| named(i) && calimero_bundle::is_signer_id_did_key(i);
    let host = |i: &str| {
        i.len() <= MAX_OPERATOR_SECRET_HOST_BYTES
            && calimero_bundle::outbound_host(&format!("https://{i}/")).as_deref() == Some(i)
    };
    if !sized(packages, &named) || !sized(signers, &signer) || !sized(hosts, &host) {
        return Err(bad_operator_scope());
    }
    Ok(())
}

// This area's refusals. Each is `400 REJECTED`, the kind the bare message it
// names was answered with; the message is what a client reads.

/// A deployer, owner or cluster owner named that is neither an account nor
/// an organization.
const NO_SUCH_ACCOUNT_OR_ORG: Rejection =
    Rejection::new(RejectionKind::Rejected, "no such account or organization");
/// A deployer grant that ends no later than it is made.
const GRANT_ENDS_BEFORE_MADE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a deployer grant ends after it is made",
);
/// A new deployer grant past [`MAX_DEPLOYERS`].
const TOO_MANY_DEPLOYERS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "too many deployer grants; revoke an old one first",
);
/// A revocation of a grant the cluster does not keep.
const NO_SUCH_GRANT: Rejection = Rejection::new(RejectionKind::Rejected, "no such deployer grant");
/// `SetDeploymentsGranted` on a cluster whose deployments are granted already.
const GRANTED_ALREADY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this cluster's deployments are granted already",
);
/// A cluster owner named where the operator grants deployers.
const NO_OWNER_TO_NAME: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this cluster's operator grants its deployers; it has no owner to name",
);
/// A cluster owner named a second time.
const OWNER_NAMED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this cluster's owner is named already",
);
/// A deployment created by someone who does not act for its owner.
const NOT_FOR_OWNER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a deployment is created by its owner account, or by MANAGE_PACKAGE in its organization",
);
/// A deployment of that id exists already.
const DEPLOYMENT_EXISTS: Rejection =
    Rejection::new(RejectionKind::Rejected, "that deployment exists");
/// An offer of a release the manager does not see installed.
const INSTALL_FIRST: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "install the release before offering it",
);
/// An offer that moves an app to another package.
const OFFER_KEEPS_PACKAGE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an app moves to another release of its own package; withdraw it to offer another package",
);
/// A withdrawal of an app the deployment does not offer.
const NO_SUCH_OFFER: Rejection =
    Rejection::new(RejectionKind::Rejected, "the deployment offers no such app");
/// A withdrawal while an instance from the deployment runs that app.
const OFFER_RUNS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an instance created from this deployment still runs that app; withdraw it once none does",
);
/// A deployment deleted while it offers apps.
const STILL_OFFERS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the deployment still offers apps; withdraw them first",
);
/// A deployment deleted while an instance from it exists.
const INSTANCE_EXISTS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an instance created from this deployment still exists",
);
/// An offer of a deployment to the owner it has.
const OWNS_IT_ALREADY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the deployment is that owner's already",
);
/// An acceptance by someone who does not act for the owner it is offered to.
const NOT_THE_RECEIVER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a deployment is accepted by the account it is offered to, or by MANAGE_PACKAGE in that organization",
);
/// A cancellation by someone who acts for neither end of the offer.
const NOT_AN_END_OF_THE_OFFER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an offer of a deployment is cancelled by a manager of its owner or of the owner it is offered to",
);
/// A secret's name outside `A-Z`, `0-9` and `_`, or not starting with a letter.
const BAD_SECRET_NAME: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a secret's name is A-Z, 0-9 and _, starting with a letter",
);
/// A grant of an operator secret to an id this cluster never mints.
pub const BAD_GRANTEE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a grantee is `app:<id>`, `org:<id>` or `deployment:<id>`, an id as the cluster mints them",
);
/// Unit limits with no request limit: units are what the app reports, so the node's own
/// count of requests backs them.
const UNITS_WITHOUT_REQUESTS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a secret's unit limits need a request limit beside them: units are what the app \
     reports, requests are what the node counts",
);
/// An operator secret whose packages, signers or hosts are none, too many or malformed.
fn bad_operator_scope() -> Rejection {
    Rejection::with(
        RejectionKind::Rejected,
        format!(
            "an operator secret names 1 to {MAX_OPERATOR_SECRET_SCOPE} packages, did:key signers \
             and lowercase hosts without a port"
        ),
    )
}

/// Judge the proof a command of this area carries ([`super::authorize`]).
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        SystemCmd::GrantDeployer {
            deployer,
            until,
            actor,
            proof,
            consent,
            ..
        } => {
            let (statement, used) =
                proofs.deployer_proof(actor, proof.as_ref(), consent.as_ref())?;
            proofs.states(&statement, "cluster", "__grant_deployer", &|args| {
                args["deployer"] == json!(deployer) && args["until"] == json!(until)
            })?;
            Ok(Some(used))
        }
        SystemCmd::RevokeDeployer {
            deployer,
            actor,
            proof,
            consent,
            ..
        } => {
            let (statement, used) =
                proofs.deployer_proof(actor, proof.as_ref(), consent.as_ref())?;
            proofs.states(&statement, "cluster", "__revoke_deployer", &|args| {
                args["deployer"] == json!(deployer)
            })?;
            Ok(Some(used))
        }
        SystemCmd::SetDeploymentsGranted { proof } => {
            proofs.operator_signed(proof, "__deployments_granted", &|_| true)
        }
        SystemCmd::SetClusterOwner { owner, proof } => {
            proofs.operator_signed(proof, "__cluster_owner", &|args| {
                args["owner"] == json!(owner)
            })
        }
        SystemCmd::CreateDeployment {
            id,
            name,
            owner,
            actor,
            consent,
            ..
        } => authorize_create(proofs, id, name, owner, actor, consent),
        SystemCmd::OfferApp {
            deployment,
            app,
            package,
            version,
            actor,
            consent,
            ..
        } => manager_consent(proofs, actor, consent, deployment, "__offer_app", &|args| {
            args["app"] == json!(app)
                && args["package"] == json!(package)
                && args["version"] == json!(version)
        }),
        SystemCmd::WithdrawApp {
            deployment,
            app,
            actor,
            consent,
            ..
        } => manager_consent(
            proofs,
            actor,
            consent,
            deployment,
            "__withdraw_app",
            &|args| args["app"] == json!(app),
        ),
        SystemCmd::OfferDeployment {
            deployment,
            to,
            actor,
            consent,
            ..
        } => manager_consent(
            proofs,
            actor,
            consent,
            deployment,
            "__offer_deployment",
            &|args| args["to"] == json!(to),
        ),
        // Bound to the one offer the receiver saw: a cancelled and repeated offer needs a
        // new acceptance.
        SystemCmd::AcceptDeployment {
            deployment,
            to,
            offered_at,
            actor,
            consent,
            ..
        } => manager_consent(
            proofs,
            actor,
            consent,
            deployment,
            "__accept_deployment",
            &|args| args["to"] == json!(to) && args["offeredAt"] == json!(offered_at),
        ),
        SystemCmd::CancelDeploymentTransfer {
            deployment,
            actor,
            consent,
            ..
        } => manager_consent(
            proofs,
            actor,
            consent,
            deployment,
            "__cancel_deployment_transfer",
            &|_| true,
        ),
        SystemCmd::DeleteDeployment {
            deployment,
            actor,
            consent,
            ..
        } => manager_consent(
            proofs,
            actor,
            consent,
            deployment,
            "__delete_deployment",
            &|_| true,
        ),
        SystemCmd::SetDeploymentSecret {
            deployment,
            name,
            value,
            actor,
            consent,
            ..
        } => {
            // The consent names the value's fingerprint, worked out here from the value
            // the entry carries: no node swaps in another value under it.
            let fingerprint = value.fingerprint();
            manager_consent(
                proofs,
                actor,
                consent,
                deployment,
                "__set_secret",
                &|args| args["name"] == json!(name) && args["fingerprint"] == json!(fingerprint),
            )
        }
        SystemCmd::ClearDeploymentSecret {
            deployment,
            name,
            actor,
            consent,
            ..
        } => manager_consent(
            proofs,
            actor,
            consent,
            deployment,
            "__clear_secret",
            &|args| args["name"] == json!(name),
        ),
        SystemCmd::SetDeploymentGate {
            deployment,
            gate,
            actor,
            consent,
            ..
        } => manager_consent(proofs, actor, consent, deployment, "__set_gate", &|args| {
            *args == gate_args(gate.as_ref())
        }),
        SystemCmd::SetInstanceCap {
            deployment,
            cap,
            proof,
        } => proofs.operator_signed(proof, "__set_instance_cap", &|a| {
            *a == instance_cap_args(deployment, cap)
        }),
        SystemCmd::SetDeploymentSignUp {
            deployment,
            sign_up,
            actor,
            consent,
            ..
        } => manager_consent(
            proofs,
            actor,
            consent,
            deployment,
            "__set_sign_up",
            &|args| *args == deployment_sign_up_args(sign_up),
        ),
        SystemCmd::SetDeploymentHub {
            deployment,
            hub,
            actor,
            consent,
            ..
        } => manager_consent(proofs, actor, consent, deployment, "__set_hub", &|args| {
            args["hub"] == json!(hub)
        }),
        cmd @ (SystemCmd::SetOperatorSecret { version, proof, .. }
        | SystemCmd::ClearOperatorSecret { version, proof, .. }
        | SystemCmd::GrantOperatorSecret { version, proof, .. }
        | SystemCmd::RevokeOperatorSecret { version, proof, .. }) => {
            // SAFETY: the arm matched one of the commands the statement names.
            let (method, args) = operator_secret_statement(cmd).expect("an operator secret change");
            let used = proofs.operator_signed(proof, method, &|a| *a == args)?;
            if *version != *proofs.s.deployments.operator_secrets_version + 1 {
                return Err(OPERATOR_SECRET_VERSION);
            }
            Ok(used)
        }
        _ => Ok(None),
    }
}

/// `actor`'s passkey consent, not used before, stating `method` on the
/// deployment (`deployment:<id>`) with arguments `accepts` takes.
fn manager_consent(
    proofs: &Proofs<'_>,
    actor: &str,
    consent: &Value,
    deployment: &str,
    method: &str,
    accepts: &dyn Fn(&Value) -> bool,
) -> Result<Option<String>, Rejection> {
    let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
    proofs.states(
        &statement,
        &format!("deployment:{deployment}"),
        method,
        accepts,
    )?;
    Ok(Some(used))
}

/// A `CreateDeployment`: the actor's consent over its name and owner, and
/// the id is the consent's own, so a node cannot pick another.
fn authorize_create(
    proofs: &Proofs<'_>,
    id: &str,
    name: &str,
    owner: &Deployer,
    actor: &str,
    consent: &Value,
) -> Result<Option<String>, Rejection> {
    let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
    proofs.states(&statement, "cluster", "__create_deployment", &|args| {
        args["name"] == json!(name) && args["owner"] == json!(owner)
    })?;
    if id != deployment_id(&statement.nonce) {
        return Err(CONSENT_FOR_ANOTHER_CHANGE);
    }
    Ok(Some(used))
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let state = &mut *m.state;
    match cmd {
        SystemCmd::GrantDeployer {
            deployer,
            until,
            at,
            actor,
            standings,
            ..
        } => grant_deployer(state, deployer, until, at, (actor, standings)),
        SystemCmd::RevokeDeployer {
            deployer,
            actor,
            standings,
            ..
        } => {
            state.grants_deployers_with(&actor, &SystemState::judged_orgs(standings))?;
            let key = deployer.key();
            let _gone = state
                .deployments
                .deployers
                .remove(&key)
                .ok_or(NO_SUCH_GRANT)?;
            Ok(json!(DeployerRevoked { key }))
        }
        SystemCmd::SetDeploymentsGranted { .. } => {
            let governance = state.governance.as_mut().ok_or(NO_GOVERNANCE)?;
            if governance.deployments == Deployments::Granted {
                return Err(GRANTED_ALREADY);
            }
            governance.deployments = Deployments::Granted;
            Ok(json!(GovernanceSet {
                governance: governance.clone()
            }))
        }
        SystemCmd::SetClusterOwner { owner, .. } => set_cluster_owner(state, owner),
        cmd @ SystemCmd::CreateDeployment { .. } => create_deployment(state, cmd),
        SystemCmd::OfferApp {
            deployment,
            app,
            package,
            version,
            actor,
            at,
            serving,
            standings,
            ..
        } => offer_app(
            state,
            deployment,
            app,
            (package, version),
            (actor, standings),
            at,
            serving,
        ),
        SystemCmd::WithdrawApp {
            deployment,
            app,
            actor,
            standings,
            ..
        } => withdraw_app(
            state,
            deployment,
            app,
            &actor,
            &SystemState::judged_orgs(standings),
        ),
        SystemCmd::OfferDeployment {
            deployment,
            to,
            actor,
            at,
            standings,
            ..
        } => offer_deployment(state, deployment, to, (actor, standings), at),
        cmd @ SystemCmd::AcceptDeployment { .. } => accept_deployment(state, cmd),
        SystemCmd::CancelDeploymentTransfer {
            deployment,
            actor,
            standings,
            ..
        } => cancel_deployment_transfer(
            state,
            deployment,
            &actor,
            &SystemState::judged_orgs(standings),
        ),
        SystemCmd::DeleteDeployment {
            deployment,
            actor,
            standings,
            ..
        } => delete_deployment(
            state,
            deployment,
            &actor,
            &SystemState::judged_orgs(standings),
        ),
        SystemCmd::SetDeploymentSecret {
            deployment,
            name,
            value,
            actor,
            at,
            standings,
            ..
        } => set_deployment_secret(
            state,
            (deployment, name, value),
            &actor,
            at,
            &SystemState::judged_orgs(standings),
        ),
        SystemCmd::ClearDeploymentSecret {
            deployment,
            name,
            actor,
            standings,
            ..
        } => clear_deployment_secret(
            state,
            deployment,
            name,
            &actor,
            &SystemState::judged_orgs(standings),
        ),
        SystemCmd::SetDeploymentGate {
            deployment,
            gate,
            actor,
            standings,
            ..
        } => set_deployment_gate(
            state,
            deployment,
            gate,
            &actor,
            &SystemState::judged_orgs(standings),
        ),
        SystemCmd::SetDeploymentSignUp {
            deployment,
            sign_up,
            actor,
            standings,
            ..
        } => set_deployment_sign_up(
            state,
            deployment,
            sign_up,
            &actor,
            &SystemState::judged_orgs(standings),
        ),
        SystemCmd::SetDeploymentHub {
            deployment,
            hub,
            actor,
            standings,
            ..
        } => set_deployment_hub(
            state,
            deployment,
            hub,
            &actor,
            &SystemState::judged_orgs(standings),
        ),
        SystemCmd::SetOperatorSecret {
            name,
            value,
            packages,
            signers,
            hosts,
            limits,
            at,
            ..
        } => set_operator_secret(state, (name, value), (packages, signers, hosts), limits, at),
        SystemCmd::ClearOperatorSecret { name, .. } => {
            let _gone = state
                .deployments
                .operator_secrets
                .remove(&name)
                .ok_or(NO_OPERATOR_SECRET)?;
            let _spent = state.deployments.operator_secret_use.remove(&name);
            *state.deployments.operator_secrets_version += 1;
            Ok(json!(OperatorSecretCleared { name }))
        }
        SystemCmd::NoteOperatorSecretUse { uses } => Ok(note_secret_use(state, uses)),
        SystemCmd::GrantOperatorSecret { name, grantee, .. } => {
            change_operator_grant(state, &name, grantee, true)
        }
        SystemCmd::RevokeOperatorSecret { name, grantee, .. } => {
            change_operator_grant(state, &name, grantee, false)
        }
        SystemCmd::SetInstanceCap {
            deployment, cap, ..
        } => set_instance_cap(state, deployment, cap),
        SystemCmd::ReserveInstance {
            deployment,
            app,
            at,
        } => reserve_instance(state, deployment, app, at),
        SystemCmd::ReleaseInstance { deployment, app } => {
            release_instance(state, &deployment, &app);
            Ok(json!({ "deployment": deployment, "app": app }))
        }
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached deployments::apply"),
    }
}

/// Grant (or renew) a deployer: whoever grants deployers, for an account or
/// organization that exists, ending after it is made, within [`MAX_DEPLOYERS`].
fn grant_deployer(
    state: &mut SystemState,
    deployer: Deployer,
    until: Option<u64>,
    at: u64,
    (actor, standings): (AccountId, Vec<Org>),
) -> Result<Value, Rejection> {
    state.grants_deployers_with(&actor, &SystemState::judged_orgs(standings))?;
    if !state.exists(&deployer) {
        return Err(NO_SUCH_ACCOUNT_OR_ORG);
    }
    if until.is_some_and(|end| end <= at) {
        return Err(GRANT_ENDS_BEFORE_MADE);
    }
    let key = deployer.key();
    if !state.deployments.deployers.contains_key(&key)
        && state.deployments.deployers.len() >= MAX_DEPLOYERS
    {
        return Err(TOO_MANY_DEPLOYERS);
    }
    let grant = DeployerGrant {
        until,
        granted_at: at,
        granted_by: actor,
    };
    let _prev = state
        .deployments
        .deployers
        .insert(key.clone(), grant.clone());
    Ok(json!(DeployerGranted {
        key,
        deployer,
        grant
    }))
}

/// Name the cluster's owner, once, where the owner grants deployers.
fn set_cluster_owner(state: &mut SystemState, owner: Deployer) -> Result<Value, Rejection> {
    if state.governance().deployers != Deployers::Owner {
        return Err(NO_OWNER_TO_NAME);
    }
    if state.deployments.cluster_owner.is_some() {
        return Err(OWNER_NAMED);
    }
    if !state.exists(&owner) {
        return Err(NO_SUCH_ACCOUNT_OR_ORG);
    }
    *state.deployments.cluster_owner = Some(owner.clone());
    Ok(json!(ClusterOwnerNamed { owner }))
}

/// Create a deployment: by someone who acts for its owner and may deploy, an
/// organization owner holding a recovery key where that is required, under a new id
/// and a name that fit, within the bounds per owner and in all.
fn create_deployment(state: &mut SystemState, cmd: SystemCmd) -> Result<Value, Rejection> {
    let SystemCmd::CreateDeployment {
        id,
        name,
        owner,
        actor,
        at,
        standings,
        ..
    } = cmd
    else {
        // SAFETY: `apply` sends only a `CreateDeployment` here.
        unreachable!("create_deployment applies a CreateDeployment")
    };
    if !state.accounts.records.contains_key(&actor) {
        return Err(UNKNOWN_ACCOUNT);
    }
    deployment_segment_fits(&id)?;
    deployment_name_fits(&name)?;
    if !state.exists(&owner) {
        return Err(NO_SUCH_ACCOUNT_OR_ORG);
    }
    let extra = SystemState::judged_orgs(standings);
    if !state.acts_for_with(&owner, &actor, &extra) {
        return Err(NOT_FOR_OWNER);
    }
    if !state.may_deploy_with(&actor, at, &extra) {
        return Err(NOT_A_DEPLOYER);
    }
    if !state.keeps_recoverable(&owner) {
        return Err(RECOVERY_KEY_REQUIRED);
    }
    if state.deployments.records.contains_key(&id) {
        return Err(DEPLOYMENT_EXISTS);
    }
    if state
        .deployments
        .records
        .values()
        .filter(|deployment| deployment.owner == owner)
        .count()
        >= MAX_DEPLOYMENTS_PER_OWNER
    {
        return Err(Rejection::quota("deployments per owner"));
    }
    if state.deployments.records.len() >= MAX_DEPLOYMENTS {
        return Err(Rejection::quota("deployments"));
    }
    let deployment = Deployment {
        id: id.clone(),
        name,
        owner,
        apps: BTreeMap::new(),
        created_by: actor,
        created_at: at,
        transfer: None,
        transferred: None,
        sign_up: None,
        hub: None,
    };
    let out = json!(DeploymentMade {
        id: id.clone(),
        deployment: deployment.clone(),
    });
    let _prev = state.deployments.records.insert(id, deployment);
    Ok(out)
}

/// The deployment, for an actor who manages it.
fn managed_deployment<'s>(
    state: &'s SystemState,
    deployment: &str,
    actor: &str,
    extra: &BTreeMap<OrgId, Org>,
) -> Result<&'s Deployment, Rejection> {
    let record = state
        .deployments
        .records
        .get(deployment)
        .ok_or(NO_SUCH_DEPLOYMENT)?;
    state.manages_deployment_with(record, actor, extra)?;
    Ok(record)
}

/// Offer an app (a release the manager sees installed) in a deployment, or
/// move it to another release of its package, within [`MAX_APPS_PER_DEPLOYMENT`].
fn offer_app(
    state: &mut SystemState,
    deployment: String,
    app: String,
    (package, version): (String, String),
    (actor, standings): (AccountId, Vec<Org>),
    at: u64,
    serving: Vec<crate::types::Org>,
) -> Result<Value, Rejection> {
    let judged = SystemState::judged_orgs(standings);
    let record = managed_deployment(state, &deployment, &actor, &judged)?;
    if !state.may_deploy_with(&actor, at, &judged) {
        return Err(NOT_A_DEPLOYER);
    }
    deployment_segment_fits(&app)?;
    // A release the manager may not see is answered as missing. The
    // organizations a private release serves are baked from their own shards
    // (their tenant groups), so the visibility check judges membership against
    // them rather than root's copy
    // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    let extra: std::collections::BTreeMap<crate::types::OrgId, crate::types::Org> =
        serving.into_iter().map(|o| (o.org_id.clone(), o)).collect();
    let seen = state
        .packages
        .records
        .get(&package)
        .and_then(|recorded| recorded.versions.get(&version))
        .is_some_and(|release| state.sees_release_with(release, &actor, &extra));
    if !seen {
        return Err(INSTALL_FIRST);
    }
    match record.apps.get(&app) {
        Some(offer) if offer.package != package => return Err(OFFER_KEEPS_PACKAGE),
        Some(_) => {}
        None if record.apps.len() >= MAX_APPS_PER_DEPLOYMENT => {
            return Err(Rejection::quota("apps per deployment"));
        }
        None => {}
    }
    let offer = Offer {
        package,
        version,
        added_by: actor,
        added_at: at,
    };
    let out = json!(AppOffered {
        deployment: deployment.clone(),
        app: app.clone(),
        offer: offer.clone(),
    });
    if let Some(record) = state.deployments.records.get_mut(&deployment) {
        let _prev = record.apps.insert(app, offer);
    }
    Ok(out)
}

/// Withdraw an offered app, once no instance from the deployment runs it.
fn withdraw_app(
    state: &mut SystemState,
    deployment: String,
    app: String,
    actor: &str,
    extra: &BTreeMap<OrgId, Org>,
) -> Result<Value, Rejection> {
    let record = managed_deployment(state, &deployment, actor, extra)?;
    let offer = record.apps.get(&app).ok_or(NO_SUCH_OFFER)?;
    let running = state.apps.records.values().any(|instance| {
        instance.deployment.as_deref() == Some(deployment.as_str())
            && state.ships(&offer.package, &instance.bundle)
    });
    if running {
        return Err(OFFER_RUNS);
    }
    if let Some(record) = state.deployments.records.get_mut(&deployment) {
        let _gone = record.apps.remove(&app);
    }
    Ok(json!(AppWithdrawn { deployment, app }))
}

/// Offer a deployment to another owner: a manager who may hand it over, to an
/// account or organization that exists and is not its owner, while no offer is live.
fn offer_deployment(
    state: &mut SystemState,
    deployment: String,
    to: Deployer,
    (actor, standings): (AccountId, Vec<Org>),
    at: u64,
) -> Result<Value, Rejection> {
    let extra = SystemState::judged_orgs(standings);
    let record = managed_deployment(state, &deployment, &actor, &extra)?;
    if !state.hands_over_with(&record.owner, &actor, &extra) {
        return Err(NOT_HANDING_OVER);
    }
    if !state.exists(&to) {
        return Err(NO_SUCH_ACCOUNT_OR_ORG);
    }
    if to == record.owner {
        return Err(OWNS_IT_ALREADY);
    }
    if record.transfer.as_ref().is_some_and(|offer| offer.live(at)) {
        return Err(TRANSFER_PENDING);
    }
    let transfer = PendingTransfer {
        to,
        offered_by: actor,
        offered_at: at,
    };
    let out = json!(DeploymentOffered {
        deployment: deployment.clone(),
        transfer: transfer.clone(),
    });
    if let Some(record) = state.deployments.records.get_mut(&deployment) {
        record.transfer = Some(transfer);
    }
    Ok(out)
}

/// Accept the live offer of a deployment the receiver saw, while whoever made it may
/// still hand it over: the receiver a deployer holding what it needs, every offer still
/// serving under its new owner. The previous owner's secret values stay theirs: an
/// offer the new owner makes could otherwise declare a name and send its value to a
/// host of its own.
fn accept_deployment(state: &mut SystemState, cmd: SystemCmd) -> Result<Value, Rejection> {
    let SystemCmd::AcceptDeployment {
        deployment,
        to,
        offered_at,
        actor,
        at,
        standings,
        ..
    } = cmd
    else {
        // SAFETY: `apply` sends only an `AcceptDeployment` here.
        unreachable!("accept_deployment applies an AcceptDeployment")
    };
    let record = state
        .deployments
        .records
        .get(&deployment)
        .ok_or(NO_SUCH_DEPLOYMENT)?;
    let extra = SystemState::judged_orgs(standings);
    if !state.acts_for_with(&to, &actor, &extra) {
        return Err(NOT_THE_RECEIVER);
    }
    let offer = record
        .transfer
        .as_ref()
        .filter(|offer| offer.to == to && offer.offered_at == offered_at)
        .ok_or(NO_TRANSFER)?;
    if !state.hands_over_with(&record.owner, &offer.offered_by, &extra) {
        return Err(TRANSFER_STALE);
    }
    if !offer.live(at) {
        return Err(TRANSFER_LAPSED);
    }
    if !state.granted(&to, at) {
        return Err(NOT_A_DEPLOYER);
    }
    if !state.keeps_recoverable(&to) {
        return Err(RECOVERY_KEY_REQUIRED);
    }
    if state
        .deployments
        .records
        .values()
        .filter(|other| other.owner == to)
        .count()
        >= MAX_DEPLOYMENTS_PER_OWNER
    {
        return Err(Rejection::quota("deployments per owner"));
    }
    let theirs = Deployment {
        owner: to.clone(),
        ..record.clone()
    };
    let serves = |app_offer| {
        state
            .offered_release(app_offer)
            .is_none_or(|release| state.offer_serves(&theirs, release))
    };
    if !record.apps.values().all(serves) {
        return Err(OFFERS_NOT_USABLE);
    }
    let from = record.owner.clone();
    let dropped: Vec<String> = state
        .deployments
        .deployment_secrets
        .remove(&deployment)
        .map(|held| held.into_keys().collect())
        .unwrap_or_default();
    let gate_dropped = state
        .deployments
        .deployment_gates
        .remove(&deployment)
        .is_some();
    let out = json!(DeploymentAccepted {
        deployment: deployment.clone(),
        owner: to.clone(),
        from: from.clone(),
        secrets_dropped: dropped,
        gate_dropped,
    });
    if let Some(record) = state.deployments.records.get_mut(&deployment) {
        record.owner = to;
        record.transfer = None;
        record.transferred = Some(Transferred { from, at });
    }
    // The new owner does not hold the previous owner's hub.
    state.recheck_hub(&deployment);
    if state.cluster_brings(super::cluster_version::Feature::DeploymentQuotaPayer) {
        state.requota();
    }
    Ok(out)
}

/// Cancel a deployment's offer: whoever acts for its owner or for the owner it is
/// offered to.
fn cancel_deployment_transfer(
    state: &mut SystemState,
    deployment: String,
    actor: &str,
    extra: &BTreeMap<OrgId, Org>,
) -> Result<Value, Rejection> {
    let record = state
        .deployments
        .records
        .get(&deployment)
        .ok_or(NO_SUCH_DEPLOYMENT)?;
    let offer = record.transfer.as_ref().ok_or(NO_TRANSFER)?;
    if !state.acts_for_with(&record.owner, actor, extra)
        && !state.acts_for_with(&offer.to, actor, extra)
    {
        return Err(NOT_AN_END_OF_THE_OFFER);
    }
    if let Some(record) = state.deployments.records.get_mut(&deployment) {
        record.transfer = None;
    }
    Ok(json!(DeploymentTransferCancelled { deployment }))
}

/// Delete a deployment that offers nothing and no instance came from, with
/// its secrets.
fn delete_deployment(
    state: &mut SystemState,
    deployment: String,
    actor: &str,
    extra: &BTreeMap<OrgId, Org>,
) -> Result<Value, Rejection> {
    let record = managed_deployment(state, &deployment, actor, extra)?;
    if !record.apps.is_empty() {
        return Err(STILL_OFFERS);
    }
    if state
        .apps
        .records
        .values()
        .any(|instance| instance.deployment.as_deref() == Some(deployment.as_str()))
    {
        return Err(INSTANCE_EXISTS);
    }
    let _gone = state.deployments.records.remove(&deployment);
    let _secrets = state.deployments.deployment_secrets.remove(&deployment);
    let _gate = state.deployments.deployment_gates.remove(&deployment);
    let _cap = state.deployments.instance_caps.remove(&deployment);
    let _window = state.deployments.instance_windows.remove(&deployment);
    state
        .deployments
        .instance_reservations
        .retain(|_, r| r.deployment != deployment);
    let _counted = state.sign_up.deployments.remove(&deployment);
    state.forget_operator_grants(&Grantee::Deployment(deployment.clone()));
    Ok(json!(DeploymentDeleted { deployment }))
}

/// Set a deployment's sign-up setting: a manager of it. The accounts made through it so far
/// still count against the new total; the allowance's minute starts afresh.
fn set_deployment_sign_up(
    state: &mut SystemState,
    deployment: String,
    sign_up: DeploymentSignUp,
    actor: &str,
    extra: &BTreeMap<OrgId, Org>,
) -> Result<Value, Rejection> {
    let _managed = managed_deployment(state, &deployment, actor, extra)?;
    check_deployment_sign_up(&sign_up)?;
    let record = state
        .deployments
        .records
        .get_mut(&deployment)
        .ok_or(NO_SUCH_DEPLOYMENT)?;
    record.sign_up = Some(sign_up.clone());
    // Undoes a minute a far-future stamp pushed forward; the total stays.
    if let Some(mut made) = state.sign_up.deployments.get(&deployment).cloned() {
        (made.minute, made.in_minute) = (0, 0);
        let _prev = state.sign_up.deployments.insert(deployment.clone(), made);
    }
    Ok(json!(DeploymentSignUpSet {
        deployment,
        sign_up
    }))
}

/// Name a deployment's hub, an instance of it its owner holds ([`SystemState::holds_hub`]),
/// or clear it: a manager of the deployment.
fn set_deployment_hub(
    state: &mut SystemState,
    deployment: String,
    hub: Option<AppId>,
    actor: &str,
    extra: &BTreeMap<OrgId, Org>,
) -> Result<Value, Rejection> {
    let record = managed_deployment(state, &deployment, actor, extra)?;
    if hub.as_deref().is_some_and(|h| !state.holds_hub(record, h)) {
        return Err(HUB_NOT_HELD.into());
    }
    if let Some(record) = state.deployments.records.get_mut(&deployment) {
        record.hub.clone_from(&hub);
    }
    Ok(json!(DeploymentHubSet { deployment, hub }))
}

/// Set a deployment's secret: a well-formed name a release it offers, or one
/// an offered release uses, declares, a value that fits,
/// within the bounds per deployment and in all. The answer never holds the value.
fn set_deployment_secret(
    state: &mut SystemState,
    (deployment, name, value): (String, String, crate::secrets::SecretValue),
    actor: &str,
    at: u64,
    extra: &BTreeMap<OrgId, Org>,
) -> Result<Value, Rejection> {
    let record = managed_deployment(state, &deployment, actor, extra)?;
    if !calimero_bundle::is_secret_name(&name) {
        return Err(BAD_SECRET_NAME);
    }
    if !value.fits() {
        return Err(crate::secrets::SECRET_VALUE_SIZE.into());
    }
    let declared =
        state.deployment_declares(record, &name) || state.deployment_uses_declare(record, &name);
    if !declared {
        return Err(UNDECLARED_SECRET);
    }
    check_secret_room(state, &deployment, &name)?;
    let secret = crate::secrets::InstanceSecret {
        fingerprint: value.fingerprint(),
        value,
        set_by: format!("account:{actor}"),
        set_at: at,
    };
    // What the routes answer of it: never the value.
    let out = json!(DeploymentSecretSet {
        deployment: deployment.clone(),
        name: name.clone(),
        fingerprint: secret.fingerprint.clone(),
        set_by: secret.set_by.clone(),
        set_at: at,
    });
    let _prev = state
        .deployments
        .deployment_secrets
        .entry(deployment)
        .or_default()
        .insert(name, secret);
    Ok(out)
}

/// A new secret name fits within [`MAX_SECRETS_PER_DEPLOYMENT`] and
/// [`MAX_DEPLOYMENT_SECRETS`]; a name already held replaces its value.
fn check_secret_room(state: &SystemState, deployment: &str, name: &str) -> Result<(), Rejection> {
    let held = state.deployments.deployment_secrets.get(deployment);
    if held.is_some_and(|secrets| secrets.contains_key(name)) {
        return Ok(());
    }
    if held.is_some_and(|secrets| secrets.len() >= MAX_SECRETS_PER_DEPLOYMENT) {
        return Err(Rejection::quota("secrets per deployment"));
    }
    let all: usize = state
        .deployments
        .deployment_secrets
        .values()
        .map(BTreeMap::len)
        .sum();
    if all >= MAX_DEPLOYMENT_SECRETS {
        return Err(Rejection::quota("deployment secrets"));
    }
    Ok(())
}

/// Clear a deployment's secret it holds.
fn clear_deployment_secret(
    state: &mut SystemState,
    deployment: String,
    name: String,
    actor: &str,
    extra: &BTreeMap<OrgId, Org>,
) -> Result<Value, Rejection> {
    let _managed = managed_deployment(state, &deployment, actor, extra)?;
    let held = state.deployments.deployment_secrets.get_mut(&deployment);
    if held.and_then(|secrets| secrets.remove(&name)).is_none() {
        return Err(NO_DEPLOYMENT_SECRET);
    }
    if state
        .deployments
        .deployment_secrets
        .get(&deployment)
        .is_some_and(BTreeMap::is_empty)
    {
        let _empty = state.deployments.deployment_secrets.remove(&deployment);
    }
    Ok(json!(DeploymentSecretCleared { deployment, name }))
}

/// Name a deployment's sign-up gate, or drop it: a manager of it, a gate it may name.
fn set_deployment_gate(
    state: &mut SystemState,
    deployment: String,
    gate: Option<SignUpGate>,
    actor: &str,
    extra: &BTreeMap<OrgId, Org>,
) -> Result<Value, Rejection> {
    let _managed = managed_deployment(state, &deployment, actor, extra)?;
    match &gate {
        Some(g) => {
            g.check()?;
            let _prev = state
                .deployments
                .deployment_gates
                .insert(deployment.clone(), g.clone());
        }
        None => {
            if state
                .deployments
                .deployment_gates
                .remove(&deployment)
                .is_none()
            {
                return Err(NO_DEPLOYMENT_GATE);
            }
        }
    }
    Ok(json!(DeploymentGateSet { deployment, gate }))
}

/// Set the operator's cap on the instances made from `deployment`, one that exists; a cap
/// that bounds nothing removes it.
fn set_instance_cap(
    state: &mut SystemState,
    deployment: String,
    cap: InstanceCap,
) -> Result<Value, Rejection> {
    if !state.deployments.records.contains_key(&deployment) {
        return Err(NO_SUCH_DEPLOYMENT);
    }
    if cap.per_minute.is_none() {
        let _gone = state.deployments.instance_windows.remove(&deployment);
    }
    if cap.is_empty() {
        let _gone = state.deployments.instance_caps.remove(&deployment);
    } else {
        let _prev = state
            .deployments
            .instance_caps
            .insert(deployment.clone(), cap.clone());
    }
    Ok(json!(InstanceCapSet { deployment, cap }))
}

/// Hold a place for instance `app` under `deployment`'s cap at `at`, refused `429 QUOTA_EXCEEDED`
/// past it; held with no cap too, so a cap set mid-install counts it.
fn reserve_instance(
    state: &mut SystemState,
    deployment: String,
    app: AppId,
    at: u64,
) -> Result<Value, Rejection> {
    if !state.deployments.records.contains_key(&deployment) {
        return Err(NO_SUCH_DEPLOYMENT);
    }
    state.forget_instance_reservations(at);
    if state.apps.records.contains_key(&app)
        || state.deployments.instance_reservations.contains_key(&app)
    {
        return Err(super::apps::APP_EXISTS);
    }
    state.instance_room(&deployment, at)?;
    state.count_admission(&deployment, at);
    let _prev = state.deployments.instance_reservations.insert(
        app.clone(),
        InstanceReservation {
            deployment: deployment.clone(),
            at,
        },
    );
    Ok(json!({ "deployment": deployment, "app": app }))
}

/// Give back the place an install held for instance `app` under `deployment`'s cap, one
/// that failed before the instance was made. A place another deployment holds is kept.
fn release_instance(state: &mut SystemState, deployment: &str, app: &str) {
    if state
        .deployments
        .instance_reservations
        .get(app)
        .is_some_and(|r| r.deployment == deployment)
    {
        let _gone = state.deployments.instance_reservations.remove(app);
    }
}

/// Set the operator's secret `name`, within [`MAX_OPERATOR_SECRETS`]: a name it holds takes
/// the new value and scope and keeps its grants. The answer never holds the value.
fn set_operator_secret(
    state: &mut SystemState,
    (name, value): (String, crate::secrets::SecretValue),
    (packages, signers, hosts): (BTreeSet<String>, BTreeSet<String>, BTreeSet<String>),
    limits: SecretLimits,
    at: u64,
) -> Result<Value, Rejection> {
    check_operator_secret(&name, &value, &packages, &signers, &hosts)?;
    limits.check()?;
    state.operator_secret_room(&name)?;
    let grants = state
        .deployments
        .operator_secrets
        .get(&name)
        .map(|s| s.grants.clone())
        .unwrap_or_default();
    let secret = OperatorSecret {
        fingerprint: value.fingerprint(),
        value,
        set_at: at,
        packages,
        signers,
        hosts,
        grants,
        limits,
    };
    let out = json!(OperatorSecretView::of(&name, &secret));
    let _prev = state.deployments.operator_secrets.insert(name, secret);
    *state.deployments.operator_secrets_version += 1;
    Ok(out)
}

/// Grant the operator's secret `name` to `grantee`, within [`MAX_OPERATOR_SECRET_GRANTS`], or
/// revoke its grant. A grant already as asked changes nothing, the version included. A
/// deployment is granted only while it stands: its grant goes when it is deleted.
fn change_operator_grant(
    state: &mut SystemState,
    name: &str,
    grantee: Grantee,
    grant: bool,
) -> Result<Value, Rejection> {
    if !grantee.is_well_formed() {
        return Err(BAD_GRANTEE);
    }
    if let Grantee::Deployment(id) = &grantee {
        if grant && !state.deployments.records.contains_key(id) {
            return Err(NO_SUCH_DEPLOYMENT);
        }
    }
    state.operator_grant_room(name, &grantee, grant)?;
    let secret = state
        .deployments
        .operator_secrets
        .get_mut(name)
        .ok_or(NO_OPERATOR_SECRET)?;
    let changed = if grant {
        secret.grants.insert(grantee.clone())
    } else {
        secret.grants.remove(&grantee)
    };
    let out = json!(OperatorSecretView::of(name, secret));
    if changed {
        if !grant {
            state.forget_secret_use(name, &grantee);
        }
        *state.deployments.operator_secrets_version += 1;
    }
    Ok(out)
}

/// Add each note to its grantee's use of the month it names: a later month starts it over,
/// an earlier one (a node's note from before the month turned) is past and dropped. Only a
/// secret with limits, and a grant it still holds, keep use, and only of the unit patterns
/// its limits name now. Answers how many notes counted.
fn note_secret_use(state: &mut SystemState, uses: Vec<SecretUseNote>) -> Value {
    let mut counted = 0_u64;
    for note in uses.into_iter().take(MAX_SECRET_USE_NOTES) {
        let Some(secret) = state.deployments.operator_secrets.get(&note.name) else {
            continue;
        };
        let grantee = note.grantee.as_ref();
        // A grantee's line counts while it holds its grant; the total's always.
        if !secret.limits.keeps(grantee) || grantee.is_some_and(|g| !secret.grants.contains(g)) {
            continue;
        }
        let patterns: BTreeSet<String> = secret.limits.patterns(grantee).keys().cloned().collect();
        let mut add = note.use_;
        add.units.retain(|pattern, _| patterns.contains(pattern));
        let mut rows = state
            .deployments
            .operator_secret_use
            .get(&note.name)
            .cloned()
            .unwrap_or_default();
        let key = use_key(note.grantee.as_ref());
        let held = rows.get(&key).cloned().unwrap_or_default();
        let mut now = match held.month.cmp(&add.month) {
            std::cmp::Ordering::Greater => continue,
            std::cmp::Ordering::Less => SecretUse {
                month: add.month,
                ..SecretUse::default()
            },
            std::cmp::Ordering::Equal => held,
        };
        now.add(&add);
        now.units.retain(|pattern, _| patterns.contains(pattern));
        let _prev = rows.insert(key, now);
        let _prev = state
            .deployments
            .operator_secret_use
            .insert(note.name, rows);
        counted += 1;
    }
    json!({ "counted": counted })
}

/// The row of [`DeploymentTables::operator_secret_use`] a grantee's use is kept in
/// (`app:<id>`, `org:<id>`), or the secret's total (`total`, which no grantee is named).
fn use_key(grantee: Option<&Grantee>) -> String {
    grantee.map_or_else(|| SECRET_TOTAL.to_owned(), |g| String::from(g.clone()))
}

/// The key of a secret's total in [`DeploymentTables::operator_secret_use`].
pub const SECRET_TOTAL: &str = "total";

impl SystemState {
    /// What `grantee` spent with the operator's secret `name` in UTC month `month`
    /// (`yyyymm`), or with no grantee what every run that carried it spent: nothing in a
    /// month no node noted yet.
    #[must_use]
    pub fn secret_use(&self, name: &str, grantee: Option<&Grantee>, month: u32) -> SecretUse {
        self.deployments
            .operator_secret_use
            .get(name)
            .and_then(|rows| rows.get(&use_key(grantee)))
            .map_or_else(
                || SecretUse {
                    month,
                    ..SecretUse::default()
                },
                |u| u.in_month(month),
            )
    }

    /// Drop what `grantee` spent with the operator's secret `name`: its grant is gone.
    pub(crate) fn forget_secret_use(&mut self, name: &str, grantee: &Grantee) {
        let key = String::from(grantee.clone());
        let Some(mut rows) = self
            .deployments
            .operator_secret_use
            .get(name)
            .filter(|rows| rows.contains_key(&key))
            .cloned()
        else {
            return;
        };
        let _gone = rows.remove(&key);
        if rows.is_empty() {
            let _gone = self.deployments.operator_secret_use.remove(name);
        } else {
            let _prev = self
                .deployments
                .operator_secret_use
                .insert(name.to_owned(), rows);
        }
    }

    /// Whether the operator may grant (`grant`) or revoke `grantee`'s grant of its secret
    /// `name`: one it holds, a new grant within [`MAX_OPERATOR_SECRET_GRANTS`].
    ///
    /// # Errors
    /// `404` for a secret it does not hold, `429 QUOTA_EXCEEDED` for a new grant past the bound.
    pub fn operator_grant_room(
        &self,
        name: &str,
        grantee: &Grantee,
        grant: bool,
    ) -> Result<(), Rejection> {
        let secret = self
            .deployments
            .operator_secrets
            .get(name)
            .ok_or(NO_OPERATOR_SECRET)?;
        if grant
            && !secret.grants.contains(grantee)
            && secret.grants.len() >= MAX_OPERATOR_SECRET_GRANTS
        {
            return Err(Rejection::quota("operator secret grants"));
        }
        Ok(())
    }

    /// Whether the operator may set secret `name`: one it holds, or a new one within
    /// [`MAX_OPERATOR_SECRETS`].
    ///
    /// # Errors
    /// `429 QUOTA_EXCEEDED` for a new name past the bound.
    pub fn operator_secret_room(&self, name: &str) -> Result<(), Rejection> {
        if self.deployments.operator_secrets.contains_key(name)
            || self.deployments.operator_secrets.len() < MAX_OPERATOR_SECRETS
        {
            return Ok(());
        }
        Err(Rejection::quota("operator secrets"))
    }

    /// Whether `actor` may grant or revoke deployers now: the operator while
    /// it grants them, else whoever acts for the cluster's owner, that owner
    /// organization read from `extra` when it holds it (the cross-shard read
    /// convention at [`Self::member_of`]).
    fn grants_deployers_with(
        &self,
        actor: &str,
        extra: &BTreeMap<OrgId, Org>,
    ) -> Result<(), &'static str> {
        match self.deployers_owner() {
            None if actor == OPERATOR => Ok(()),
            None => Err("the operator grants this cluster's deployers"),
            Some(owner) if actor != OPERATOR && self.acts_for_with(owner, actor, extra) => Ok(()),
            Some(_) => Err("this cluster's owner grants its deployers"),
        }
    }

    /// The instances that count against `deployment`'s cap at `at`: those root holds, a unit's apps
    /// not counted, and the places installs hold for instances it does not hold yet.
    #[must_use]
    pub fn instances_from(&self, deployment: &str, at: u64) -> u64 {
        // A unit's member is marked by the node (`metadata.unit`), not by its instance's `links`:
        // a member whose instance was never made is not an instance either.
        let made = self
            .apps
            .records
            .values()
            .filter(|a| a.deployment.as_deref() == Some(deployment))
            .filter(|a| a.metadata.get("unit").is_none())
            .count();
        let held = self
            .deployments
            .instance_reservations
            .iter()
            .filter(|(app, r)| {
                r.deployment == deployment
                    && reservation_live(r, at)
                    && !self.apps.records.contains_key(*app)
            })
            .count();
        (made + held) as u64
    }

    /// The installs admitted for `deployment` in the minute of `at` (Unix seconds); a stamp
    /// behind the minute already counted (a proposer's clock behind another's) counts in it.
    #[must_use]
    pub fn admitted_in_minute(&self, deployment: &str, at: u64) -> u32 {
        self.deployments
            .instance_windows
            .get(deployment)
            .filter(|w| w.minute >= at / 60)
            .map_or(0, |w| w.count)
    }

    /// Count an install admitted for `deployment` at `at`, when its rate is bounded: a later
    /// minute starts a window of its own, an earlier one counts in the window held.
    fn count_admission(&mut self, deployment: &str, at: u64) {
        if self
            .deployments
            .instance_caps
            .get(deployment)
            .is_none_or(|cap| cap.per_minute.is_none())
        {
            return;
        }
        let window = InstanceWindow {
            minute: self
                .deployments
                .instance_windows
                .get(deployment)
                .map_or(at / 60, |w| w.minute.max(at / 60)),
            count: self.admitted_in_minute(deployment, at).saturating_add(1),
        };
        let _prev = self
            .deployments
            .instance_windows
            .insert(deployment.to_owned(), window);
    }

    /// Forget the places that expired as of `at`, or whose instance root holds now (it counts
    /// itself from here on).
    pub(crate) fn forget_instance_reservations(&mut self, at: u64) {
        let apps = &self.apps.records;
        self.deployments
            .instance_reservations
            .retain(|app, r| reservation_live(r, at) && !apps.contains_key(app));
    }

    /// Whether `deployment` takes one more instance at `at`: under its cap's total and its rate.
    /// # Errors: `429 QUOTA_EXCEEDED`.
    pub fn instance_room(&self, deployment: &str, at: u64) -> Result<(), Rejection> {
        let Some(cap) = self.deployments.instance_caps.get(deployment) else {
            return Ok(());
        };
        if cap
            .total
            .is_some_and(|total| self.instances_from(deployment, at) >= u64::from(total))
        {
            return Err(instances_full());
        }
        if cap
            .per_minute
            .is_some_and(|rate| self.admitted_in_minute(deployment, at) >= rate)
        {
            return Err(instances_full());
        }
        Ok(())
    }

    /// Whether some release of `package` ships the WASM `bundle`.
    #[must_use]
    pub fn ships(&self, package: &str, bundle: &str) -> bool {
        self.packages.records.get(package).is_some_and(|p| {
            p.versions
                .values()
                .any(|v| v.app_parts().values().any(|h| h == bundle))
        })
    }

    /// Whether `app` may be `d`'s hub: an instance of `d` that `d`'s owner holds, in the
    /// owner's organization (an account's personal one, which it owns).
    ///
    /// Spec: [Deployment hubs](https://calimero-network.github.io/core/protocol/xcall/#deployment-hubs)
    #[must_use]
    pub fn holds_hub(&self, d: &Deployment, app: &str) -> bool {
        let Some(a) = self.apps.records.get(app) else {
            return false;
        };
        if a.deployment.as_deref() != Some(d.id.as_str()) {
            return false;
        }
        match &d.owner {
            Deployer::Org(org) => a.org == *org,
            Deployer::Account(account) => {
                a.owner == *account
                    && self.orgs.records.get(&a.org).is_some_and(|o| {
                        o.personal && o.members.get(account) == Some(&crate::types::OrgRole::Owner)
                    })
            }
        }
    }

    /// The hub of deployment `deployment`, while its owner still holds it: what every
    /// delivery across organizations is judged by.
    #[must_use]
    pub fn hub_of(&self, deployment: &str) -> Option<&str> {
        let d = self.deployments.records.get(deployment)?;
        let hub = d.hub.as_deref()?;
        self.holds_hub(d, hub).then_some(hub)
    }

    /// Clear `deployment`'s hub once its owner no longer holds it (deleted, moved, handed
    /// to someone else, or the deployment changed hands): the record never names an
    /// instance that no longer passes.
    pub(crate) fn recheck_hub(&mut self, deployment: &str) {
        let Some(d) = self.deployments.records.get(deployment) else {
            return;
        };
        let stale = d.hub.as_deref().is_some_and(|hub| !self.holds_hub(d, hub));
        if !stale {
            return;
        }
        if let Some(d) = self.deployments.records.get_mut(deployment) {
            d.hub = None;
        }
    }

    /// Whether `actor` may change `d`: [`Self::acts_for`] its owner.
    /// The owner organization is read from `extra` when it holds it (the
    /// cross-shard read convention at [`Self::member_of`]).
    fn manages_deployment_with(
        &self,
        d: &Deployment,
        actor: &str,
        extra: &BTreeMap<OrgId, Org>,
    ) -> Result<(), &'static str> {
        if actor == OPERATOR || !self.acts_for_with(&d.owner, actor, extra) {
            return Err(
                "only the deployment's owner, or MANAGE_PACKAGE in its organization, may manage it",
            );
        }
        Ok(())
    }
}
