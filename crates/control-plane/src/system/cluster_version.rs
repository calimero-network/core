//! The cluster version: the newest entry shapes every node of the cluster
//! applies the same way.
//!
//! Old and new nodes replicate one system log through a rolling upgrade. A
//! node stops a group on an entry it cannot decode, so an entry only a newer
//! release understands (a new command, or a field on an old one that changes
//! what it does) must not reach the log while an older node replicates it.
//! Each such shape is a [`Feature`] with the release that first applies it; a
//! node refuses to propose a feature above the active version
//! (`409 FEATURE_NOT_ACTIVE`, [`NotActive`]).
//!
//! The active version is the newest version every node supports. Genesis logs
//! [`GENESIS_CLUSTER_VERSION`] (1.0.0): 1.0.0 was a hard cutover, its clusters
//! were founded again and no log of a release candidate before it is read, so
//! every rule up to it is on from the first entry. The system leader then logs
//! the next one ([`SystemCmd::SetClusterVersion`]) once every registered node
//! advertises it, and it only moves forward: after it, a node below it is not
//! admitted to the system group. Above the logged version, until the leader
//! logs the next one, a proposing node judges by what the nodes advertise now
//! ([`floor`]). Apply reads only the logged version at the entry's own
//! position ([`SystemState::cluster_brings`]), so a log replays unchanged.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{compare_versions, PackageRecord, SystemCmd, SystemState, MAX_RELEASE_VERSION_BYTES};

/// An entry shape a node on an earlier release cannot apply as this one does.
/// A new command, or a new field with new meaning, adds one here with the
/// release it first ships in ([`Feature::since`]) and names it in
/// [`SystemCmd::features`]. Every rule of 1.0.0 is on from genesis, so no
/// feature before it is listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    /// `SetClusterVersion` itself.
    ClusterVersion,
    /// Root keeps a system-family group's founding voters (`SystemState::founding`) once it
    /// is formed (`MarkGroupsFormed`), until its leader records its voters
    /// (`NoteGroupVoters`), so a group just formed still weighs on its voters when the next
    /// one is placed. An apply rule, judged at the entry's position
    /// (`SystemState::cluster_brings`); no command is refused for it.
    FoundingUntilVoters,
    /// The operator's monthly ceiling on a secret it grants: `SetOperatorSecret` with
    /// `limits`, and the nodes' `NoteOperatorSecretUse`
    /// ([The operator's ceiling](https://calimero-network.github.io/core/protocol/secrets/#the-operators-ceiling)).
    OperatorSecretLimits,
    /// `SetManagedPackage`: packages only the operator approves outbound prefixes for.
    ManagedPackages,
    /// A grant of an operator's secret to a deployment (`Grantee::Deployment`).
    DeploymentGrants,
    /// A call entry's egress row (`CallEntry::egressed`) and the apps its files came from
    /// (`CallEntry::opened`), kept in the call's idempotency record: an older node applies
    /// such a call without logging the row.
    CallEgressRows,
    /// A page session's idempotency key (`page:`) takes the retention class of the key it wraps,
    /// for an entry the leader marked (`CallEntry::page_key`): an older node gives it its own.
    PageKeyRetention,
    /// `HandOverPackage`: a package's signing key hands it to another, and its pinned instances
    /// follow.
    PackageHandover,
    /// An `UpgradeApp` carrying `Reason::MovesLineage`: the owner moves a pinned instance to
    /// another lineage.
    LineageMove,
    /// A release's record keeps the methods it calls as the person (`ReleaseUse::methods`), and
    /// an outbox row whether its sender's release lists its method (`XcallOut::declared`): an
    /// older node drops both.
    DeclaredXcalls,
    /// A deployment's instances count against its owner's per-payer quotas, each customer capped
    /// at its own limit inside the pool, which is the sum of its customers' limits unless the
    /// operator overrides it (`quota_payer`, `payer_quotas`). An apply rule.
    DeploymentQuotaPayer,
    /// A deployment's sign-up gate (`SetDeploymentGate`): a command an older node does not
    /// know ([Sign-up gates](https://calimero-network.github.io/core/protocol/consent-page/#sign-up-gates)).
    DeploymentGates,
    /// The operator's cap on the instances made from a deployment (`SetInstanceCap`), and
    /// the place an install holds under it (`ReserveInstance`), judged where it applies.
    InstanceCaps,
    /// Passkey removals and code changes wait and older passkeys outrank newer ones; an older
    /// node applies them at once
    /// ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
    ChangeWaits,
    /// Sign-up through a deployment: the `deployments` policy, a deployment's sign-up setting and
    /// the deployment an account came through. An older node applies such an account as one naming none.
    DeploymentSignUp,
    /// `CreateApp::join`: a member an instance's upgrade adds is linked into the instance as
    /// it is created; an older node would create it unlinked.
    UnitJoin,
    /// A call entry marked `ring_events`: its `node:` key's idempotency record keeps where its
    /// events sit in the app's event ring instead of a copy of them, and a replay reads them
    /// back from the ring. An older node would keep the copy, so the replicas' rows differ.
    RingReplayEvents,
    /// Joint accounts (`CreateJointAccount`, `AcceptJointAccount`, `ApproveJointAction`,
    /// `WithdrawJointApproval`, `SpendJointExport`): an older node knows neither the commands nor the consent such an account acts with
    /// ([Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)).
    JointAccounts,
    /// Public-link visitors on the presence routes, and a member's presence addressed to
    /// visitors (`to`): `internal/presence` then carries fields an older node drops, so the
    /// routes refuse visitors and `to` until the logged cluster version brings it. A route
    /// rule; no log entry carries it
    /// ([Visitors](https://calimero-network.github.io/core/protocol/presence/#visitors)).
    VisitorPresence,
    /// Events addressed to public link visitors: the `visitors` audience and an event's
    /// `visitor` (its visitor emitter, for `caller`) in an app entry, which an older node cannot
    /// decode or would apply otherwise, and visitors on `/events`
    /// ([Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors)).
    VisitorEvents,
    /// Byte bodies from public link visitors: a link's `maxBodyBytes` (`CreatePublicLink` with
    /// one, `SetPublicLinkBodies`), which an older node cannot decode, and a call entry whose
    /// body a visitor sent (`CallBody::visitor`, its uploader the link), which the API and the
    /// app's leader refuse until the logged cluster version brings it
    /// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
    VisitorBodies,
    /// `SetAppNames`: names the operator gives packages under the apps domain
    /// ([Named hosts](https://calimero-network.github.io/core/protocol/packages/#named-hosts)).
    AppNames,
    /// `RefreshRecord::opens` and `OpenAppSession`: an older node would drop the packages a
    /// session may open and skip the sessions it opens
    /// ([Sessions that open other apps](https://calimero-network.github.io/core/protocol/identities/#sessions-that-open-other-apps)).
    OpenApps,
    /// A ceiling on what each organization's instances spend with an operator's secret,
    /// whatever grant reached them (`limits.perOrg`).
    ///
    /// Spec: [The operator's ceiling](https://calimero-network.github.io/core/protocol/secrets/#the-operators-ceiling)
    SecretLimitsPerOrg,
    /// A call or tick entry with `event_budget`: the app keeps the number in its state and its
    /// event ring drops the oldest events past that many bytes. An older node would keep them.
    /// ([Events](https://calimero-network.github.io/core/protocol/reads/#events))
    EventByteBudget,
    /// The call units a leader puts on a run's usage (`RunUsage::call_units`), which apply adds
    /// to the app's usage book: an older node would keep a book without them
    /// ([The usage book](https://calimero-network.github.io/core/protocol/execution/#the-usage-book)).
    CallUnits,
    /// Removing a node the fleet already removed succeeds and changes nothing.
    RepeatedRemovals,
    /// A replica move's steps and its id in the app's record (`MoveStep`, `AppRecord::moving`): an
    /// older node would let a move end that a newer one took the place of.
    ReplicaMoveSteps,
    /// An organization's tenant group is backed up by the node that leads it; below it the system
    /// group's leader backs up every one it holds. Nothing is refused for it: it keeps an old and
    /// a new node from both backing a group up, or neither.
    TenantLeaderBackups,
    /// The actor's standing carried by `SetBackupKey`, `BindPublisher`, `HandOverPackage` and the
    /// commands that add and remove an origin, and every node applies them by it.
    /// With it, a failure noted for an app its run moved already changes nothing.
    CarriedStandings,
    /// A move to another organization waits in the target until the source let the app go
    /// (`MoveApp::waits`, `ReleaseApp::judged`, `KeepApp`, `LandApp`): an older node would put
    /// the app in the target at once.
    WaitingMoves,
    /// An upgrade recorded a second time keeps the app's restore point, an update on its own that
    /// changes only the compute component needs a restore point with a file, and an undo of a unit
    /// takes back the members in its instance's organization that a later run moved to the
    /// instance's release. An upgrade's record names the group it ran on (`UpgradeApp`'s `group`).
    WholeUndos,
    /// A restore and an undo may choose the backup's secret values (`use_backup_secrets`), and
    /// one logged with no present values kept for it waits, where below it takes the backup's
    /// ([A restore keeps the present values](https://calimero-network.github.io/core/protocol/secrets/#a-restore-keeps-the-present-values)).
    PresentSecrets,
    /// Pages of a release's frontend other websites may frame: an `InstallPackage` whose
    /// release records them (`PackageVersion::frontend_embed`), which an older node drops,
    /// an upgrade carrying `Reason::EmbedAdded`, which it cannot decode, and an
    /// `ImportHolder` whose slice carries either (a release, an app's last upgrade, an
    /// organization's pending approval)
    /// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
    EmbedPages,
    /// The websites that may frame an instance's marked pages: `SetEmbedSites`, a command an
    /// older node does not know, a `SetOrgSettings` carrying `allowEmbedding`, a field it
    /// refuses to decode, and an `ImportHolder` whose slice carries an instance's websites or
    /// an organization's switch off, which it drops
    /// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
    EmbedSites,
    /// `MoveSession`: a session only root holds after a founding from backups moves into its
    /// session group whole, once. Below it the refresh that would move it answers `503`.
    SessionMoves,
    /// The entry that switches an app's group to other code names the restore point taken for it,
    /// and the group keeps it (`ComponentHead::switched`): an older node would drop it.
    NamedRestorePoints,
    /// Differences between an app's replicas (`ReportDifference`, `NoteAgreement`,
    /// `DecideDifference`): an older node would not keep them.
    /// And the id each founding draws (`SystemState::founding_id`): an older node would not name its logs by it.
    ProvenHistory,
    /// The node that backs an app up writes its log entries every minute and a full copy about once
    /// a week, which an older node does not read. Nothing is refused for it. Only together with the
    /// clean-up of uploaded packs: a program that copies them away stops at too many files.
    BackupPieces,
    /// A live refresh token is forgotten a day after its expiry (`Sessions::forget_expired`). An
    /// apply rule, judged by the version the session's own group logged; nothing is refused.
    ExpiredSignIns,
    /// A [package key](https://calimero-network.github.io/core/protocol/identities/#package-keys):
    /// an older node would drop its limit and read it as its account's, held to nothing.
    PackageKeys,
    /// The system group's backup is a compressed full copy, which an older node does not read.
    /// Nothing is refused for it.
    CompressedSystemBackups,
    /// A node drained while apps still keep replicas on it (`DrainNode::before_moves`), so a
    /// cluster can go below 3 nodes: an older node would refuse the entry.
    DrainBeforeMoves,
    /// An app restored to another release of its package names that release in its record
    /// (`RestoreApp`), where an older node leaves it to be told from the bundle. An apply rule.
    RestoredReleases,
    /// What an operator's statement must say: when it expires, for a change of an app its
    /// organization ([`SystemState::statement_org`]), and for a restore the group the app leaves, its
    /// replicas and its code ([`SystemState::restore_args`]). And a new app's id has the form a node
    /// gives one. Apply rules, judged at the entry's position; no command is refused for it
    /// ([Operator statements](https://calimero-network.github.io/core/protocol/operator/#operator-statements)).
    OperatorStatements,
    /// The operator restores an app of an organization a joint account owns while a founding left
    /// it without its data ([Under a joint owner](https://calimero-network.github.io/core/protocol/identities/#under-a-joint-owner)).
    /// And no restore ends before it began, for any app that waits for its backup. Apply rules,
    /// judged at the entry's position; below it such a restore is refused.
    JointRestores,
    /// A feature of a later release, for the gate's own tests.
    #[cfg(test)]
    Later,
}

/// Every feature, oldest first.
pub const FEATURES: &[Feature] = &[
    Feature::ClusterVersion,
    Feature::FoundingUntilVoters,
    Feature::OperatorSecretLimits,
    Feature::ManagedPackages,
    Feature::DeploymentGrants,
    Feature::CallEgressRows,
    Feature::PageKeyRetention,
    Feature::PackageHandover,
    Feature::LineageMove,
    Feature::DeclaredXcalls,
    Feature::DeploymentQuotaPayer,
    Feature::DeploymentGates,
    Feature::InstanceCaps,
    Feature::ChangeWaits,
    Feature::DeploymentSignUp,
    Feature::UnitJoin,
    Feature::RingReplayEvents,
    Feature::JointAccounts,
    Feature::VisitorPresence,
    Feature::VisitorEvents,
    Feature::VisitorBodies,
    Feature::AppNames,
    Feature::OpenApps,
    Feature::SecretLimitsPerOrg,
    Feature::EmbedPages,
    Feature::EmbedSites,
    Feature::EventByteBudget,
    Feature::CallUnits,
    Feature::RepeatedRemovals,
    Feature::ReplicaMoveSteps,
    Feature::TenantLeaderBackups,
    Feature::CarriedStandings,
    Feature::WaitingMoves,
    Feature::WholeUndos,
    Feature::PresentSecrets,
    Feature::SessionMoves,
    Feature::NamedRestorePoints,
    Feature::ProvenHistory,
    Feature::BackupPieces,
    Feature::ExpiredSignIns,
    Feature::PackageKeys,
    Feature::CompressedSystemBackups,
    Feature::DrainBeforeMoves,
    Feature::RestoredReleases,
    Feature::OperatorStatements,
    Feature::JointRestores,
];

/// The cluster version genesis logs ([`Feature::ClusterVersion`]'s release):
/// every node of a 1.0 cluster supports it, so a proposal is judged on a
/// logged version from the first entry on. A constant, not the founding
/// node's build, so a genesis replays the same on every release.
pub const GENESIS_CLUSTER_VERSION: &str = Feature::ClusterVersion.since();

impl Feature {
    /// The name a refusal gives it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ClusterVersion => "clusterVersion",
            Self::FoundingUntilVoters => "foundingUntilVoters",
            Self::OperatorSecretLimits => "operatorSecretLimits",
            Self::ManagedPackages => "managedPackages",
            Self::DeploymentGrants => "deploymentGrants",
            Self::CallEgressRows => "callEgressRows",
            Self::PageKeyRetention => "pageKeyRetention",
            Self::PackageHandover => "packageHandover",
            Self::LineageMove => "lineageMove",
            Self::DeclaredXcalls => "declaredXcalls",
            Self::DeploymentQuotaPayer => "deploymentQuotaPayer",
            Self::DeploymentGates => "deploymentGates",
            Self::InstanceCaps => "instanceCaps",
            Self::ChangeWaits => "changeWaits",
            Self::DeploymentSignUp => "deploymentSignUp",
            Self::UnitJoin => "unitJoin",
            Self::RingReplayEvents => "ringReplayEvents",
            Self::JointAccounts => "jointAccounts",
            Self::VisitorPresence => "visitorPresence",
            Self::VisitorEvents => "visitorEvents",
            Self::VisitorBodies => "visitorBodies",
            Self::AppNames => "appNames",
            Self::OpenApps => "openApps",
            Self::SecretLimitsPerOrg => "secretLimitsPerOrg",
            Self::EventByteBudget => "eventByteBudget",
            Self::CallUnits => "callUnits",
            Self::RepeatedRemovals => "repeatedRemovals",
            Self::ReplicaMoveSteps => "replicaMoveSteps",
            Self::TenantLeaderBackups => "tenantLeaderBackups",
            Self::CarriedStandings => "carriedStandings",
            Self::WaitingMoves => "waitingMoves",
            Self::WholeUndos => "wholeUndos",
            Self::PresentSecrets => "presentSecrets",
            Self::EmbedPages => "embedPages",
            Self::EmbedSites => "embedSites",
            Self::SessionMoves => "sessionMoves",
            Self::NamedRestorePoints => "namedRestorePoints",
            Self::ProvenHistory => "provenHistory",
            Self::BackupPieces => "backupPieces",
            Self::ExpiredSignIns => "expiredSignIns",
            Self::PackageKeys => "packageKeys",
            Self::CompressedSystemBackups => "compressedSystemBackups",
            Self::DrainBeforeMoves => "drainBeforeMoves",
            Self::RestoredReleases => "restoredReleases",
            Self::OperatorStatements => "operatorStatements",
            Self::JointRestores => "jointRestores",
            #[cfg(test)]
            Self::Later => "later",
        }
    }

    /// The first core release that applies it. The features of a release
    /// still being made name that coming release.
    #[must_use]
    pub const fn since(self) -> &'static str {
        match self {
            Self::ClusterVersion
            | Self::FoundingUntilVoters
            | Self::OperatorSecretLimits
            | Self::ManagedPackages
            | Self::DeploymentGrants => "1.0.0",
            // Above 1.0.0, which every build before them advertises (`supported`).
            Self::CallEgressRows | Self::PageKeyRetention => "1.0.1",
            // Above 1.0.1, which rc.45 and rc.46 already advertise.
            Self::PackageHandover | Self::LineageMove => "1.0.2",
            Self::DeclaredXcalls => "1.0.2",
            Self::DeploymentQuotaPayer => "1.0.2",
            Self::DeploymentGates => "1.0.2",
            Self::InstanceCaps => "1.0.2",
            // Above 1.0.1, the newest release shipped.
            Self::ChangeWaits => "1.0.2",
            Self::DeploymentSignUp => "1.0.2",
            Self::UnitJoin => "1.0.2",
            // Above 1.0.2, which rc.47 already advertises.
            Self::RingReplayEvents
            | Self::JointAccounts
            | Self::VisitorPresence
            | Self::VisitorEvents
            | Self::VisitorBodies
            | Self::AppNames
            | Self::OpenApps
            | Self::SecretLimitsPerOrg => "1.0.3",
            Self::EmbedPages | Self::EmbedSites => "1.0.13",
            // Above 1.0.13, which rc.48 already advertises.
            Self::EventByteBudget
            | Self::CallUnits
            | Self::RepeatedRemovals
            | Self::ReplicaMoveSteps
            | Self::TenantLeaderBackups
            | Self::CarriedStandings
            | Self::WaitingMoves
            | Self::WholeUndos
            | Self::PresentSecrets
            | Self::SessionMoves => "1.0.14",
            // Above 1.0.14, which builds without `NamedRestorePoints` advertise.
            Self::NamedRestorePoints => "1.0.15",
            // Above 1.0.15, which builds without `ProvenHistory` advertise.
            Self::ProvenHistory => "1.0.16",
            // Above 1.0.16, which builds without the writer of pieces advertise.
            Self::BackupPieces => "1.0.17",
            // Above 1.0.17, the newest version a feature built beside it already takes.
            Self::ExpiredSignIns => "1.0.18",
            // Above 1.0.18, which rc.49 already advertises.
            Self::PackageKeys => "1.0.19",
            Self::CompressedSystemBackups => "1.0.20",
            Self::DrainBeforeMoves => "1.0.21",
            Self::RestoredReleases => "1.0.22",
            Self::OperatorStatements => "1.0.23",
            Self::JointRestores => "1.0.24",
            #[cfg(test)]
            Self::Later => "1.1.0",
        }
    }
}

/// The newest cluster version this build supports: its release, or the
/// newest feature it knows if that is newer (a build between releases).
/// What `/health` advertises as `clusterVersion`.
#[must_use]
pub fn supported() -> &'static str {
    FEATURES
        .iter()
        .map(|f| f.since())
        .chain([crate::RELEASE_VERSION])
        .max_by(|a, b| compare_versions(a, b))
        .unwrap_or(crate::RELEASE_VERSION)
}

/// A refusal: `feature` needs cluster version `needs`, and the cluster is on
/// `active` (`None`: not every node said which it supports).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotActive {
    pub feature: Feature,
    pub needs: &'static str,
    pub active: Option<String>,
}

impl NotActive {
    /// The refusal's message, naming the feature and the version it needs.
    #[must_use]
    pub fn message(&self) -> String {
        let on = self.active.as_deref().map_or_else(
            || "not every node has said which version it supports".to_owned(),
            |v| format!("the cluster is on {v}"),
        );
        format!(
            "{} needs cluster version {}, and {on}: every node must run {} or newer first",
            self.feature.name(),
            self.needs,
            self.needs
        )
    }

    /// The refusal's details: `{ feature, needs, active }`.
    #[must_use]
    pub fn details(&self) -> Value {
        json!({ "feature": self.feature.name(), "needs": self.needs, "active": self.active })
    }
}

/// Whether every feature in `features` is active at `active`.
///
/// # Errors
/// The first that is not.
pub fn check(active: Option<&str>, features: &[Feature]) -> Result<(), NotActive> {
    for f in features {
        let on = active.is_some_and(|a| compare_versions(a, f.since()) != Ordering::Less);
        if !on {
            return Err(NotActive {
                feature: *f,
                needs: f.since(),
                active: active.map(str::to_owned),
            });
        }
    }
    Ok(())
}

/// [`check`] on the `logged` version alone; the refusal names the newer of it and what every node
/// supports (`floor`), where that falls short too.
///
/// # Errors
/// The first feature the logged version does not bring.
pub fn check_logged(
    logged: Option<&str>,
    floor: Option<&str>,
    features: &[Feature],
) -> Result<(), NotActive> {
    check(logged, features).map_err(|refused| {
        check(effective(logged, floor).as_deref(), features)
            .err()
            .unwrap_or(refused)
    })
}

/// What the gate ([`admit`]) decides for a proposal.
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    /// The logged version brings every feature: propose it.
    Admitted,
    /// Every node supports the features now, but the logged version is below
    /// them: log this version first (`SetClusterVersion`), then judge again on
    /// the logged one. Proposed before it, an entry would be in the log while
    /// the version that keeps older nodes out (`may_join`) is not.
    LogFirst(String),
    /// Not every node supports them.
    Refused(NotActive),
}

/// The gate every proposal goes through (`Node::require_features`): on the
/// logged version, or, when every node supports the features already
/// ([`floor`]), on that version once it is logged. Only `SetClusterVersion`
/// itself (the entry that logs the floor) is admitted on the floor alone.
#[must_use]
pub fn admit(logged: Option<&str>, floor: Option<&str>, features: &[Feature]) -> Admission {
    if check(logged, features).is_ok() {
        return Admission::Admitted;
    }
    let active = effective(logged, floor);
    if let Err(refused) = check(active.as_deref(), features) {
        return Admission::Refused(refused);
    }
    match active {
        Some(v) if features.iter().any(|f| *f != Feature::ClusterVersion) => Admission::LogFirst(v),
        _ => Admission::Admitted,
    }
}

/// The newest version every node supports: the oldest of what each
/// advertises, or `None` when one could not say (or there are none).
#[must_use]
pub fn floor<'a>(advertised: impl IntoIterator<Item = Option<&'a str>>) -> Option<String> {
    let mut low: Option<&str> = None;
    for v in advertised {
        let v = v?;
        if low.is_none_or(|l| compare_versions(v, l) == Ordering::Less) {
            low = Some(v);
        }
    }
    low.map(str::to_owned)
}

/// The version a proposing node judges by: the logged one, or what every
/// node advertises now if that is newer (the leader logs it next).
#[must_use]
pub fn effective(logged: Option<&str>, floor: Option<&str>) -> Option<String> {
    match (logged, floor) {
        (Some(l), Some(f)) if compare_versions(f, l) == Ordering::Greater => Some(f.to_owned()),
        (Some(l), _) => Some(l.to_owned()),
        (None, f) => f.map(str::to_owned),
    }
}

/// What a node advertises in `/health`: `clusterVersion`, or, from a release
/// before it, the core `release` (both are core releases).
#[must_use]
pub fn advertised(health: &Value) -> Option<String> {
    health["clusterVersion"]
        .as_str()
        .or_else(|| health["release"].as_str())
        .filter(|v| v.len() <= MAX_RELEASE_VERSION_BYTES)
        .map(str::to_owned)
}

/// `SetClusterVersion.nodes` on the wire: `[[id, version], ...]`, ids in
/// order (a map with `u64` keys does not read back inside the tagged
/// `SystemCmd`).
pub(super) mod node_versions {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(
        nodes: &BTreeMap<u64, String>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        nodes.iter().collect::<Vec<_>>().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<u64, String>, D::Error> {
        let pairs = Vec::<(u64, String)>::deserialize(d)?;
        let len = pairs.len();
        let nodes: BTreeMap<u64, String> = pairs.into_iter().collect();
        if nodes.len() != len {
            return Err(serde::de::Error::custom("a node is named twice"));
        }
        Ok(nodes)
    }
}

/// Refusals of [`SystemCmd::SetClusterVersion`].
pub const NOT_FORWARD: &str = "the cluster version only moves forward";
pub const NOT_EVERY_NODE: &str =
    "a cluster version names what every registered node supports, and only those nodes";
pub const ABOVE_A_NODE: &str = "the cluster version is above what a node supports";
pub const BAD_VERSION: &str = "a cluster version is a semver release";

/// Apply `SetClusterVersion`: `nodes` is what each registered node (and no
/// other) advertised, and `version` is at most the oldest of them and newer
/// than the active version. Judged from the entry and the state alone, so
/// every replica decides the same.
pub(super) fn apply(
    state: &mut SystemState,
    version: String,
    nodes: &BTreeMap<u64, String>,
) -> Result<Value, crate::system::Rejection> {
    if version.len() > MAX_RELEASE_VERSION_BYTES
        || semver::Version::parse(&version).is_err()
        || nodes
            .values()
            .any(|advertised| advertised.len() > MAX_RELEASE_VERSION_BYTES)
    {
        return Err(BAD_VERSION.into());
    }
    let registered: Vec<u64> = state
        .replica_nodes()
        .map(|node| node.id)
        .filter(|id| !state.fleet.removed_nodes.contains(id))
        .collect();
    if registered.is_empty() || !nodes.keys().copied().eq(registered.iter().copied()) {
        return Err(NOT_EVERY_NODE.into());
    }
    if nodes
        .values()
        .any(|advertised| compare_versions(advertised, &version) == Ordering::Less)
    {
        return Err(ABOVE_A_NODE.into());
    }
    if state
        .cluster_version
        .as_deref()
        .is_some_and(|logged| compare_versions(&version, logged) != Ordering::Greater)
    {
        return Err(NOT_FORWARD.into());
    }
    *state.cluster_version = Some(version.clone());
    Ok(json!({ "clusterVersion": version }))
}

impl SystemCmd {
    /// The features this entry uses: none for a shape every 1.0 release
    /// applies alike.
    #[must_use]
    pub fn features(&self) -> Vec<Feature> {
        match self {
            Self::SetClusterVersion { .. } => vec![Feature::ClusterVersion],
            Self::SetOperatorSecret { limits, .. } if !limits.is_empty() => {
                [Feature::OperatorSecretLimits]
                    .into_iter()
                    .chain((!limits.per_org.is_empty()).then_some(Feature::SecretLimitsPerOrg))
                    .collect()
            }
            Self::NoteOperatorSecretUse { .. } => vec![Feature::OperatorSecretLimits],
            Self::SetManagedPackage { .. } => vec![Feature::ManagedPackages],
            Self::HandOverPackage {
                standing: Some(_), ..
            } => vec![Feature::PackageHandover, Feature::CarriedStandings],
            Self::HandOverPackage { .. } => vec![Feature::PackageHandover],
            Self::ImportHolder { slice, .. } => {
                let mut out = Vec::new();
                if slice
                    .packages
                    .values()
                    .any(PackageRecord::has_handover_state)
                {
                    out.push(Feature::PackageHandover);
                }
                if frames_pages(slice) {
                    out.push(Feature::EmbedPages);
                }
                if names_sites(slice) {
                    out.push(Feature::EmbedSites);
                }
                out
            }
            Self::SetReplicas { step: Some(_), .. } => vec![Feature::ReplicaMoveSteps],
            Self::ReportDifference { .. }
            | Self::NoteAgreement { .. }
            | Self::DecideDifference { .. } => vec![Feature::ProvenHistory],
            Self::MoveApp { waits: true, .. }
            | Self::ReleaseApp {
                judged: Some(_), ..
            }
            | Self::KeepApp { .. }
            | Self::LandApp { .. } => vec![Feature::WaitingMoves],
            Self::SeedTenant { moved_in, .. } if !moved_in.is_empty() => {
                vec![Feature::WaitingMoves]
            }
            Self::UpgradeApp { class, group, .. } => (class.iter().flat_map(class_features))
                .chain(group.map(|_| Feature::WholeUndos))
                .collect(),
            Self::ApproveUpgrade { class, .. } => class_features(class),
            Self::GrantOperatorSecret {
                grantee: super::Grantee::Deployment(_),
                ..
            }
            | Self::RevokeOperatorSecret {
                grantee: super::Grantee::Deployment(_),
                ..
            } => vec![Feature::DeploymentGrants],
            Self::InstallPackage { release, .. } => {
                let mut out = Vec::new();
                if release.uses.values().any(|u| u.methods.is_some()) {
                    out.push(Feature::DeclaredXcalls);
                }
                if !release.frontend_embed.is_empty() {
                    out.push(Feature::EmbedPages);
                }
                out
            }
            Self::SetDeploymentGate { .. } => vec![Feature::DeploymentGates],
            Self::SetInstanceCap { .. }
            | Self::ReserveInstance { .. }
            | Self::ReleaseInstance { .. } => {
                vec![Feature::InstanceCaps]
            }
            Self::CancelAccountChange { .. } | Self::FinishAccountChange { .. } => {
                vec![Feature::ChangeWaits]
            }
            Self::SetSignUp {
                policy: calimero_primitives::governance::SignUp::Deployments,
                ..
            }
            | Self::SetDeploymentSignUp { .. } => vec![Feature::DeploymentSignUp],
            Self::CreateAccount {
                account, refresh, ..
            } => {
                let through = account.deployment.is_some();
                let opens = refresh
                    .as_ref()
                    .is_some_and(|grant| !grant.record.opens.is_empty());
                through
                    .then_some(Feature::DeploymentSignUp)
                    .into_iter()
                    .chain(opens.then_some(Feature::OpenApps))
                    .collect()
            }
            Self::CreateRefresh { record, .. }
            | Self::UseRefresh { record, .. }
            | Self::PutSession { record, .. }
            | Self::NoteSignIn { record }
                if !record.opens.is_empty() =>
            {
                vec![Feature::OpenApps]
            }
            Self::OpenAppSession { .. } => vec![Feature::OpenApps],
            Self::MoveSession { .. } => vec![Feature::SessionMoves],
            Self::CreateApp { join: Some(_), .. } => vec![Feature::UnitJoin],
            Self::BindPublisher {
                standing: Some(_), ..
            }
            | Self::SetBackupKey {
                standing: Some(_), ..
            }
            | Self::AddPackageOrigin {
                standing: Some(_), ..
            }
            | Self::RemovePackageOrigin {
                standing: Some(_), ..
            }
            | Self::AddAppOrigin {
                standing: Some(_), ..
            }
            | Self::RemoveAppOrigin {
                standing: Some(_), ..
            } => vec![Feature::CarriedStandings],
            Self::RestoreApp {
                use_backup_secrets,
                left,
                ..
            } if *use_backup_secrets || left.is_some() => vec![Feature::PresentSecrets],
            Self::UndoUpgrade {
                use_backup_secrets,
                left,
                ..
            } if *use_backup_secrets || !left.is_empty() => vec![Feature::PresentSecrets],
            Self::FinishRestore {
                secrets_confirmed: true,
                ..
            } => vec![Feature::PresentSecrets],
            Self::RemoveNode {
                fleet_version: Some(_),
                ..
            } => vec![Feature::RepeatedRemovals],
            Self::DrainNode {
                before_moves: true, ..
            } => vec![Feature::DrainBeforeMoves],
            Self::CreatePublicLink { link, .. } if link.max_body_bytes > 0 => {
                vec![Feature::VisitorBodies]
            }
            Self::SetPublicLinkBodies { .. } => vec![Feature::VisitorBodies],
            Self::SetEmbedSites { .. } => vec![Feature::EmbedSites],
            Self::SetOrgSettings { settings, .. } if settings.allow_embedding.is_some() => {
                vec![Feature::EmbedSites]
            }
            Self::CreateJointAccount { .. }
            | Self::AcceptJointAccount { .. }
            | Self::ApproveJointAction { .. }
            | Self::WithdrawJointApproval { .. }
            | Self::SpendJointExport { .. }
            | Self::SetJointAccounts { .. } => vec![Feature::JointAccounts],
            Self::SetAppNames { .. } => vec![Feature::AppNames],
            Self::CreateApiKey { record, .. } if record.package.is_some() => {
                vec![Feature::PackageKeys]
            }
            _ => Vec::new(),
        }
    }
}

/// What `class`'s reasons need of a node to be decoded.
fn class_features(class: &crate::types::UpgradeClass) -> Vec<Feature> {
    use calimero_bundle::update::Reason;
    let has = |f: fn(&Reason) -> bool| class.reasons.iter().any(f);
    let moves = has(|r| matches!(r, Reason::MovesLineage { .. })).then_some(Feature::LineageMove);
    let frames = has(|r| matches!(r, Reason::EmbedAdded { .. })).then_some(Feature::EmbedPages);
    moves.into_iter().chain(frames).collect()
}

/// Whether an imported `slice` carries what [`Feature::EmbedPages`] brings: a release that
/// records pages other websites may frame, or an app's last upgrade or an organization's
/// pending approval whose class says `embedAdded`. An older node drops the first and cannot
/// decode the others.
fn frames_pages(slice: &super::HolderSlice) -> bool {
    use calimero_bundle::update::Reason;
    let added = |reasons: &[Reason]| {
        reasons
            .iter()
            .any(|r| matches!(r, Reason::EmbedAdded { .. }))
    };
    slice
        .packages
        .values()
        .flat_map(|p| p.versions.values())
        .any(|v| !v.frontend_embed.is_empty())
        || slice
            .apps
            .values()
            .filter_map(|a| a.last_upgrade.as_ref())
            .any(|u| added(&u.reasons))
        || slice
            .org
            .iter()
            .flat_map(|o| o.pending_upgrades.values())
            .any(|p| added(&p.class.reasons))
}

/// Whether an imported `slice` carries what [`Feature::EmbedSites`] brings: an app whose
/// owner named websites that may frame its pages, or an organization that switched
/// embedding off. An older node drops both.
fn names_sites(slice: &super::HolderSlice) -> bool {
    slice.apps.values().any(|a| !a.embed_sites.is_empty())
        || slice.org.as_ref().is_some_and(|o| !o.allow_embedding)
}

/// Whether a node advertising `advertised` may join the system group at the
/// logged cluster version: one below it (or that does not say) would skip
/// entries every other node applies. Before any version is logged, every
/// node may.
#[must_use]
pub fn may_join(logged: Option<&str>, advertised: Option<&str>) -> bool {
    logged.is_none_or(|l| advertised.is_some_and(|a| compare_versions(a, l) != Ordering::Less))
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::{
        admit, advertised, check, check_logged, effective, floor, may_join, supported, Admission,
        Feature, ABOVE_A_NODE, FEATURES, GENESIS_CLUSTER_VERSION, NOT_EVERY_NODE, NOT_FORWARD,
    };
    use crate::system::{compare_versions, SystemCmd, SystemMachine};

    const V1_0: &str = "1.0.0";
    const V1_1: &str = "1.1.0";
    const V1_2: &str = "1.2.0";
    const NEWEST_RELEASE: &str = "1.0.0-rc.50";
    const NEWEST_SHIPPED: &str = "1.0.24"; // what it advertises as `clusterVersion`
    const BEFORE_1_0_2: &str = "1.0.1"; // refuses the features 1.0.2 brings
    const BEFORE_1_0_13: &str = "1.0.12"; // refuses the features 1.0.13 brings
    const BEFORE_1_0_14: &str = "1.0.13"; // refuses the features 1.0.14 brings

    /// `cmd` uses exactly `feature`: refused `409 FEATURE_NOT_ACTIVE` naming it at the
    /// cluster version before 1.0.2, and let through at the one this build supports.
    fn assert_gated(cmd: &SystemCmd, feature: Feature) {
        assert_eq!(cmd.features(), vec![feature], "{cmd:?}");
        let refused = check(Some(BEFORE_1_0_2), &cmd.features()).unwrap_err();
        assert_eq!(refused.details()["feature"], feature.name());
        assert!(check(Some(supported()), &cmd.features()).is_ok());
    }

    /// A machine with nodes 1..=`nodes` registered.
    fn registered(nodes: u64) -> SystemMachine {
        let mut m = SystemMachine::default();
        for id in 1..=nodes {
            let _ok = m
                .run_authorized(SystemCmd::RegisterNode {
                    node: serde_json::from_value(
                        json!({ "id": id, "addr": format!("http://n{id}"), "role": "replica" }),
                    )
                    .unwrap(),
                    proof: Value::Null,
                })
                .unwrap();
        }
        m
    }

    fn set(version: &str, nodes: &[(u64, &str)]) -> SystemCmd {
        SystemCmd::SetClusterVersion {
            version: version.into(),
            nodes: nodes.iter().map(|(id, v)| (*id, (*v).to_owned())).collect(),
        }
    }

    /// A system entry this node cannot decode (a later release's command) fails
    /// the group's batch, which stops its Raft core on that entry: skipped, the
    /// node would serve a state the others no longer have (a revoked API key
    /// still working there).
    #[test]
    fn an_entry_this_node_cannot_decode_stops_the_system_group() {
        let mut m = SystemMachine::default();
        let before = serde_json::to_value(&m.state).unwrap();
        let mut tx = crate::system::rows::MemGroup::new(1).tx();
        let later = br#"{"op":"revokeApiKeyOfALaterRelease", "args": { "keyId":"k" }}"#;
        let _answer = m.apply_entry(7, later, &mut tx, || 1);
        assert!(
            tx.failed(),
            "the batch goes on: the node skipped the entry and goes on"
        );
        assert_eq!(serde_json::to_value(&m.state).unwrap(), before);
    }

    /// Every entry of 1.0 applies alike on every 1.0 node: only the entry that
    /// logs the version names a feature.
    #[test]
    fn only_set_cluster_version_names_a_feature() {
        assert_eq!(set(V1_0, &[]).features(), vec![Feature::ClusterVersion]);
        let remove = SystemCmd::RemoveNode {
            id: 1,
            fleet_version: None,
            proof: Value::Null,
        };
        assert!(remove.features().is_empty());
    }

    /// A deployment's sign-up gate is a command an older node does not know: refused `409
    /// FEATURE_NOT_ACTIVE` below the version that brings it.
    #[test]
    fn a_deployment_gate_needs_its_cluster_version() {
        let gate = |gate: Option<Value>| SystemCmd::SetDeploymentGate {
            deployment: "d".into(),
            gate: gate.map(|g| serde_json::from_value(g).unwrap()),
            actor: "alice".into(),
            at: 1,
            consent: Value::Null,
            standings: Vec::new(),
        };
        let named = json!({ "url": "https://gate.example/", "key": "k" });
        for cmd in [gate(Some(named)), gate(None)] {
            assert_eq!(cmd.features(), vec![Feature::DeploymentGates], "{cmd:?}");
            let refused = check(Some(BEFORE_1_0_2), &cmd.features()).unwrap_err();
            assert_eq!(refused.details()["feature"], "deploymentGates");
            assert!(check(Some(supported()), &cmd.features()).is_ok());
        }
    }

    /// A release that keeps the methods it calls as the person is an entry an older node
    /// applies without them: it is refused below the version that brings them.
    #[test]
    fn installing_a_release_with_methods_needs_declared_xcalls() {
        let install = |uses: Value| {
            let release = serde_json::from_value(json!({
                "version": "1.0.0", "mpk": "", "mpkSize": 0, "source": "upload",
                "services": {}, "installedBy": "alice", "installedAt": 0, "uses": uses,
            }))
            .unwrap();
            SystemCmd::InstallPackage {
                package: "p".into(),
                signer_id: String::new(),
                release,
            }
        };
        let with = json!({ "cal": { "package": "q", "range": "^1", "methods": ["send"] } });
        let without = json!({ "cal": { "package": "q", "range": "^1" } });
        assert_eq!(install(with).features(), vec![Feature::DeclaredXcalls]);
        assert!(install(without).features().is_empty());
        assert!(install(json!({})).features().is_empty());
    }

    /// A release that marks pages other websites may frame is an entry an older node applies
    /// without them, and an approval adding one carries a reason it cannot decode: both are
    /// refused below the version that brings `embedPages`; a release marking none needs nothing.
    #[test]
    fn framed_pages_need_embed_pages() {
        let install = |embed: Value| {
            let release = serde_json::from_value(json!({
                "version": "1.0.0", "mpk": "", "mpkSize": 0, "source": "upload",
                "services": {}, "installedBy": "alice", "installedAt": 0, "frontendEmbed": embed,
            }))
            .unwrap();
            SystemCmd::InstallPackage {
                package: "p".into(),
                signer_id: String::new(),
                release,
            }
        };
        let approval = |reasons: Value| SystemCmd::ApproveUpgrade {
            app_id: "kv".into(),
            package: "p".into(),
            version: "1.1.0".into(),
            targets: std::collections::BTreeMap::new(),
            class: serde_json::from_value(json!({ "class": "red", "reasons": reasons })).unwrap(),
            actor: "alice".into(),
            at: 0,
            consent: Value::Null,
            standing: None,
        };
        let added = json!([{ "code": "embedAdded", "member": null, "package": "p", "patterns": ["widget/*"] }]);
        for cmd in [install(json!(["widget/*"])), approval(added)] {
            assert_gated(&cmd, Feature::EmbedPages);
            let refused = check(Some(BEFORE_1_0_13), &cmd.features()).unwrap_err();
            assert_eq!(refused.details()["needs"], "1.0.13");
        }
        assert!(install(json!([])).features().is_empty());
        let pinned = json!([{ "code": "pinsLineage", "member": null, "package": "p" }]);
        assert!(approval(pinned).features().is_empty());
    }

    /// An older node drops a package key's package, and would read it as held to nothing.
    #[test]
    fn a_package_key_is_made_only_from_its_cluster_version_on() {
        let create = |record| SystemCmd::CreateApiKey {
            hash: "h".into(),
            record: serde_json::from_value(record).unwrap(),
            consent: Value::Null,
            then: Vec::new(),
        };
        let plain = json!({ "keyId": "k", "account": "alice", "label": "", "expiresAt": 1 });
        assert!(create(plain.clone()).features().is_empty());
        let mut package_key = plain;
        package_key["package"] = json!("chat");
        assert_gated(&create(package_key), Feature::PackageKeys);
    }

    /// An older node cannot decode a session's move.
    #[test]
    fn a_session_moves_only_from_its_cluster_version_on() {
        let cmd = SystemCmd::MoveSession {
            session: "s".into(),
            tokens: Vec::new(),
        };
        assert_gated(&cmd, Feature::SessionMoves);
        assert!(check(Some(Feature::EmbedPages.since()), &cmd.features()).is_err());
    }

    /// An instance's embed sites (`SetEmbedSites`, a command an older node does not know)
    /// and an organization's `allowEmbedding` (a field its `OrgSettings` refuses to decode)
    /// are refused below the version that brings `embedSites`; the organization's other
    /// settings need nothing.
    #[test]
    fn embed_sites_and_the_organizations_switch_need_embed_sites() {
        let settings = |embedding: Option<bool>| SystemCmd::SetOrgSettings {
            org: "o".into(),
            settings: crate::system::OrgSettings {
                allow_guests: Some(false),
                allow_public_links: None,
                allow_embedding: embedding,
            },
            actor: "alice".into(),
            consent: Value::Null,
        };
        let sites = SystemCmd::SetEmbedSites {
            app_id: "kv".into(),
            sites: vec!["https://shop.example.com".into()],
            actor: "alice".into(),
            consent: Value::Null,
        };
        for cmd in [sites, settings(Some(true)), settings(Some(false))] {
            assert_gated(&cmd, Feature::EmbedSites);
            let refused = check(Some(BEFORE_1_0_13), &cmd.features()).unwrap_err();
            assert_eq!(refused.details()["needs"], "1.0.13");
        }
        assert!(settings(None).features().is_empty());
    }

    /// A deployment's instance cap and the place an install holds under it are refused
    /// `409 FEATURE_NOT_ACTIVE` below the version that brings them.
    #[test]
    fn an_instance_cap_and_a_reservation_need_their_cluster_version() {
        let reserve = SystemCmd::ReserveInstance {
            deployment: "d".into(),
            app: "a".into(),
            at: 0,
        };
        let cap = SystemCmd::SetInstanceCap {
            deployment: "d".into(),
            cap: crate::system::InstanceCap::default(),
            proof: Value::Null,
        };
        let release = SystemCmd::ReleaseInstance {
            deployment: "d".into(),
            app: "a".into(),
        };
        for cmd in [reserve, release, cap] {
            assert_gated(&cmd, Feature::InstanceCaps);
            assert!(matches!(
                admit(Some(BEFORE_1_0_2), Some(BEFORE_1_0_2), &cmd.features()),
                Admission::Refused(_)
            ));
        }
    }

    /// Each sign-up-through-a-deployment entry is refused `409 FEATURE_NOT_ACTIVE` below its version;
    /// a sign-up through no deployment, or another policy, needs nothing.
    #[test]
    fn sign_up_through_a_deployment_needs_its_cluster_version() {
        use calimero_primitives::governance::SignUp;
        let account = |deployment: Option<&str>| SystemCmd::CreateAccount {
            account: serde_json::from_value(json!({
                "accountId": "a", "name": "a", "createdAt": 0, "passkeys": [],
                "deployment": deployment,
            }))
            .unwrap(),
            invite: None,
            refresh: None,
            consent: Value::Null,
            at: 0,
        };
        let policy = |policy| SystemCmd::SetSignUp {
            policy,
            actor: "operator".into(),
            proof: None,
            consent: None,
        };
        let setting = SystemCmd::SetDeploymentSignUp {
            deployment: "d".into(),
            sign_up: crate::system::DeploymentSignUp::default(),
            actor: "alice".into(),
            consent: Value::Null,
            standings: Vec::new(),
        };
        let gated = [account(Some("d")), policy(SignUp::Deployments), setting];
        for cmd in &gated {
            assert_gated(cmd, Feature::DeploymentSignUp);
            assert!(matches!(
                admit(Some(BEFORE_1_0_2), Some(BEFORE_1_0_2), &cmd.features()),
                Admission::Refused(_)
            ));
        }
        assert!(account(None).features().is_empty());
        assert!(policy(SignUp::Invite).features().is_empty());
        assert!(policy(SignUp::Open).features().is_empty());
    }

    /// A public link that takes visitors' bodies, made so or set later, is a shape an older
    /// node cannot decode: refused below the version that brings `visitorBodies`; a link
    /// without them needs nothing.
    #[test]
    fn a_link_that_takes_visitors_bodies_needs_visitor_bodies() {
        let create = |max_body_bytes: u64| SystemCmd::CreatePublicLink {
            link_key: "k".into(),
            link: crate::types::PublicLink {
                app: "a".into(),
                label: None,
                expires_at: None,
                rate_per_minute: 60,
                max_body_bytes,
                created_by: String::new(),
                created_at: 0,
            },
            actor: "alice".into(),
            consent: Value::Null,
        };
        let set = SystemCmd::SetPublicLinkBodies {
            app_id: "a".into(),
            link_key: "k".into(),
            max_body_bytes: 0,
            actor: "alice".into(),
            consent: Value::Null,
        };
        for cmd in [create(1 << 20), set] {
            assert_gated(&cmd, Feature::VisitorBodies);
            let refused = check(Some(BEFORE_1_0_2), &cmd.features()).unwrap_err();
            assert_eq!(refused.details()["needs"], "1.0.3");
        }
        assert!(create(0).features().is_empty());
        let without = serde_json::to_value(create(0)).unwrap();
        assert!(
            without["args"]["link"].get("maxBodyBytes").is_none(),
            "a link without bodies is written as before: {without}"
        );
    }

    /// A member an upgrade adds links into its instance as it is created: an older node
    /// would create it unlinked, so it is refused below the version that brings it.
    #[test]
    fn creating_an_app_that_joins_a_unit_needs_unit_join() {
        let create = |join: Option<crate::types::UnitJoin>| SystemCmd::CreateApp {
            app: Box::new(
                serde_json::from_value(json!({
                    "appId": "m", "name": "m", "group": 0, "bundle": "b", "owner": "alice",
                    "org": "o", "replicas": [1], "createdAt": 0
                }))
                .unwrap(),
            ),
            org: None,
            unit_offer: None,
            join,
        };
        let join = crate::types::UnitJoin {
            app: "ws".into(),
            name: "docs".into(),
        };
        assert_eq!(create(Some(join)).features(), vec![Feature::UnitJoin]);
        assert!(create(None).features().is_empty());
    }

    /// An entry carries a standing only from the version that brings it, and one without is as it
    /// was.
    #[test]
    fn a_carried_standing_needs_carried_standings() {
        let org =
            json!({ "orgId": "o", "name": "o", "members": { "alice": "admin" }, "teams": {} });
        let holder = json!({ "kind": "org", "id": "o" });
        let proof = json!({ "publicKey": "k", "signature": "s" });
        for (op, fields) in [
            (
                "setBackupKey",
                json!({ "holder": holder, "public_key": "k", "proof": null }),
            ),
            (
                "addPackageOrigin",
                json!({ "package": "p", "origin": "x", "rp_id": "x", "registration": "r" }),
            ),
            (
                "removePackageOrigin",
                json!({ "package": "p", "origin": "x" }),
            ),
            (
                "addAppOrigin",
                json!({ "app_id": "a", "origin": "x", "rp_id": "x", "registration": "r" }),
            ),
            ("removeAppOrigin", json!({ "app_id": "a", "origin": "x" })),
            (
                "bindPublisher",
                json!({ "signer_id": "k", "org": "o", "cluster": "c", "proof": proof }),
            ),
        ] {
            let mut entry = json!({ "op": op, "args": fields });
            entry["args"]["actor"] = json!("alice");
            entry["args"]["at"] = json!(0);
            let bare: SystemCmd = serde_json::from_value(entry.clone()).unwrap();
            assert!(bare.features().is_empty(), "{op}");
            let written = serde_json::to_value(&bare).unwrap();
            assert!(written["args"].get("standing").is_none(), "{written}");
            entry["args"]["standing"] = org.clone();
            let carrying: SystemCmd = serde_json::from_value(entry).unwrap();
            assert_eq!(carrying.features(), vec![Feature::CarriedStandings], "{op}");
        }
    }

    /// An older node would put a moved app in the target at once, so each command of a move that
    /// waits is refused below its version; a move that does not wait is not.
    #[test]
    fn a_move_that_waits_needs_its_cluster_version() {
        let app = json!({
            "appId": "a", "name": "a", "group": 5, "bundle": "b", "owner": "alice", "org": "o",
            "replicas": [1], "createdAt": 0
        });
        let judged = json!({ "app": app, "reached": [], "ownerReached": true, "nonce": "n" });
        for (op, field, value) in [
            ("moveApp", "waits", json!(true)),
            ("releaseApp", "judged", judged),
        ] {
            let mut entry = json!({
                "op": op, "args": { "app_id": "a", "to_org": "p", "actor": "alice" }
            });
            let bare: SystemCmd = serde_json::from_value(entry.clone()).unwrap();
            assert!(bare.features().is_empty(), "{op}");
            let written = serde_json::to_value(&bare).unwrap();
            assert!(written["args"].get(field).is_none(), "{written}");
            entry["args"][field] = value;
            assert_gated(
                &serde_json::from_value(entry).unwrap(),
                Feature::WaitingMoves,
            );
        }
        let (org, app_id, nonce) = ("o".to_owned(), "a".to_owned(), "n".to_owned());
        let keep = SystemCmd::KeepApp { org, app_id, nonce };
        assert_gated(&keep, Feature::WaitingMoves);
        let (org, app_id, nonce) = ("p".to_owned(), "a".to_owned(), "n".to_owned());
        let land = SystemCmd::LandApp {
            org,
            app_id,
            nonce,
            released: true,
        };
        assert_gated(&land, Feature::WaitingMoves);
        let seed = |more: serde_json::Value| -> SystemCmd {
            let org = json!({ "orgId": "o", "name": "o", "members": {}, "teams": {} });
            let mut args = json!({ "org": org, "members": [] });
            args.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            serde_json::from_value(json!({ "op": "seedTenant", "args": args })).unwrap()
        };
        assert!(seed(json!({})).features().is_empty());
        assert_gated(
            &seed(json!({ "moved_in": { "a": "n" } })),
            Feature::WaitingMoves,
        );
    }

    /// An older node would end a move without asking whether it is still the app's, so each step is
    /// refused below its version; a move that names none is not.
    #[test]
    fn a_replica_moves_step_needs_its_cluster_version() {
        let moved = |step| SystemCmd::SetReplicas {
            app_id: "a".into(),
            replicas: vec![1],
            step,
            proof: Value::Null,
        };
        for step in [
            crate::system::MoveStep::Begin {
                org: "o".into(),
                epoch: 0,
            },
            crate::system::MoveStep::Finish,
        ] {
            assert_gated(&moved(Some(step)), Feature::ReplicaMoveSteps);
        }
        assert!(moved(None).features().is_empty());
    }

    /// A restore and an undo that choose the backup's secret values are refused just below the
    /// version that brings the choice and admitted at it; without the choice they need nothing.
    #[test]
    fn choosing_the_backups_secrets_needs_present_secrets() {
        let source = json!({ "name": "n", "sha256": "ab", "index": 1 });
        let restore = json!({ "app_id": "a", "replicas": [1], "bundle": "b", "source": source });
        let undo = json!({ "app_id": "a", "apps": { "a": [1] }, "actor": "alice", "at": 1 });
        let (left, yes) = (json!({ "group": 3 }), json!(true));
        for (op, args, field, value) in [
            ("restoreApp", &restore, "use_backup_secrets", yes.clone()),
            ("restoreApp", &restore, "left", left.clone()),
            ("undoUpgrade", &undo, "use_backup_secrets", yes.clone()),
            ("undoUpgrade", &undo, "left", json!({ "a": left })),
            (
                "finishRestore",
                &json!({ "app_id": "a", "group": 3 }),
                "secrets_confirmed",
                yes,
            ),
        ] {
            let mut entry = json!({ "op": op, "args": args });
            let plain: SystemCmd = serde_json::from_value(entry.clone()).unwrap();
            assert!(plain.features().is_empty(), "{op}");
            entry["args"][field] = value;
            let chosen: SystemCmd = serde_json::from_value(entry).unwrap();
            let at = |version| admit(Some(version), Some(version), &chosen.features());
            let Admission::Refused(refused) = at(BEFORE_1_0_14) else {
                panic!("{op} is let through below its version");
            };
            assert_eq!(refused.feature, Feature::PresentSecrets, "{op}");
            let since = Feature::PresentSecrets.since();
            assert_eq!(at(since), Admission::Admitted, "{op}");
        }
    }

    /// An older node stops at an entry it cannot decode, so these are refused below their version.
    #[test]
    fn the_commands_of_a_difference_need_their_cluster_version() {
        let decide = SystemCmd::DecideDifference {
            app_id: "a".into(),
            group: 2,
            index: Some(9),
            seen: String::new(),
            right: None,
            record: None,
            at: 0,
            proof: Value::Null,
        };
        let report = SystemCmd::ReportDifference {
            app_id: "a".into(),
            group: 2,
            index: 9,
            version: 1,
            digests: Default::default(),
            more: false,
            founding: None,
            agreed: Default::default(),
            confirmed: None,
            by: 1,
            at: 0,
        };
        let agreement = SystemCmd::NoteAgreement {
            group: 2,
            index: 9,
            nodes: Default::default(),
            by: 1,
        };
        for cmd in [decide, report, agreement] {
            assert_gated(&cmd, Feature::ProvenHistory);
        }
    }

    /// A later feature's entry is proposed only after the version that brings it
    /// is logged: once every node supports it the gate asks to log that version
    /// first, so a node below it, registered meanwhile, is no longer admitted
    /// (`may_join`) by the time the entry is in the log.
    #[test]
    fn a_feature_is_proposed_only_once_the_version_that_keeps_older_nodes_out_is_logged() {
        let later = [Feature::Later];
        assert_eq!(
            admit(Some(V1_0), Some(V1_1), &later),
            Admission::LogFirst(V1_1.into())
        );
        assert_eq!(admit(Some(V1_1), Some(V1_0), &later), Admission::Admitted);
        assert!(!may_join(Some(V1_1), Some(V1_0)));
        assert!(matches!(
            admit(Some(V1_0), Some(V1_0), &later),
            Admission::Refused(_)
        ));
        assert!(matches!(
            admit(Some(V1_0), None, &later),
            Admission::Refused(_)
        ));
        let refused = check(Some(V1_0), &later).unwrap_err();
        assert_eq!(refused.feature, Feature::Later);
        assert_eq!(refused.needs, V1_1);
        assert!(refused
            .message()
            .contains("later needs cluster version 1.1.0"));
    }

    /// The logged version decides, and a refusal names what every node supports where that is newer.
    #[test]
    fn a_refusal_names_the_version_every_node_supports() {
        let later = [Feature::Later];
        let named = |logged, floor| check_logged(logged, floor, &later).unwrap_err().active;
        assert_eq!(named(None, Some(V1_0)).as_deref(), Some(V1_0));
        assert_eq!(named(Some("0.9.0"), Some(V1_0)).as_deref(), Some(V1_0));
        assert_eq!(named(Some(V1_0), None).as_deref(), Some(V1_0));
        assert_eq!(named(None, None), None);
        assert_eq!(named(Some(V1_0), Some(V1_1)).as_deref(), Some(V1_0));
        assert!(check_logged(Some(V1_1), Some(V1_0), &later).is_ok());
    }

    /// `SetClusterVersion` is admitted on what the nodes advertise alone: it is
    /// what logs it.
    #[test]
    fn the_cluster_version_itself_is_admitted_on_the_floor() {
        let raise = [Feature::ClusterVersion];
        assert_eq!(admit(Some(V1_0), Some(V1_1), &raise), Admission::Admitted);
        assert_eq!(admit(None, Some(V1_0), &raise), Admission::Admitted);
        assert!(matches!(
            admit(None, Some("1.0.0-rc.41"), &raise),
            Admission::Refused(_)
        ));
        assert_eq!(admit(Some(V1_0), Some(V1_0), &[]), Admission::Admitted);
    }

    /// Genesis logs the version every rule of 1.0 is on from, so the gate judges
    /// on a logged version from the first entry, and a release candidate's node
    /// never joins.
    #[test]
    fn genesis_logs_the_cluster_version() {
        assert_eq!(GENESIS_CLUSTER_VERSION, V1_0);
        let mut m = SystemMachine::default();
        let _ok = m
            .run_authorized(SystemCmd::Genesis {
                governance: calimero_primitives::governance::Governance::default(),
                release: None,
                operator_key: None,
                nodes: Vec::new(),
            })
            .unwrap();
        assert_eq!(m.state.cluster_version.as_deref(), Some(V1_0));
        assert!(!may_join(
            m.state.cluster_version.as_deref(),
            Some("1.0.0-rc.41")
        ));
    }

    #[test]
    fn the_logged_version_moves_forward_only_and_names_every_node() {
        let mut m = registered(3);
        // Every registered node, and only those.
        let two = [(1, V1_1), (2, V1_1)];
        assert_eq!(
            m.run_authorized(set(V1_1, &two)),
            Err(NOT_EVERY_NODE.into())
        );
        let four = [(1, V1_1), (2, V1_1), (3, V1_1), (4, V1_1)];
        assert_eq!(
            m.run_authorized(set(V1_1, &four)),
            Err(NOT_EVERY_NODE.into())
        );
        // Never above what a node supports.
        let behind = [(1, V1_1), (2, V1_1), (3, V1_0)];
        assert_eq!(
            m.run_authorized(set(V1_1, &behind)),
            Err(ABOVE_A_NODE.into())
        );
        assert!(m.run_authorized(set("not a version", &behind)).is_err());
        let _ok = m.run_authorized(set(V1_0, &behind)).unwrap();
        assert_eq!(m.state.cluster_version.as_deref(), Some(V1_0));
        let all = [(1, V1_1), (2, V1_1), (3, V1_1)];
        let _ok = m.run_authorized(set(V1_1, &all)).unwrap();
        // Never back, never the same again.
        assert_eq!(m.run_authorized(set(V1_1, &all)), Err(NOT_FORWARD.into()));
        assert_eq!(m.run_authorized(set(V1_0, &all)), Err(NOT_FORWARD.into()));
        assert_eq!(m.state.cluster_version.as_deref(), Some(V1_1));
        // A removed node is not named.
        let _ok = m
            .run_authorized(SystemCmd::RemoveNode {
                id: 3,
                fleet_version: Some(m.state.fleet.version()),
                proof: Value::Null,
            })
            .unwrap();
        let _ok = m
            .run_authorized(set(V1_2, &[(1, V1_2), (2, V1_2)]))
            .unwrap();
    }

    /// Reproduction: `SetClusterVersion` was logged as `{"1": ...}` and every
    /// node refused it ("invalid type: string \"1\", expected u64"), since
    /// the tagged `SystemCmd` reads map keys back as strings. It must read
    /// back as the command it was.
    #[test]
    fn set_cluster_version_reads_back_from_the_log() {
        let cmd = set(V1_1, &[(1, V1_1), (2, V1_2)]);
        let bytes = crate::system::encode_cmd(&cmd).unwrap();
        let back = crate::system::decode_cmd(&bytes).unwrap();
        let (
            SystemCmd::SetClusterVersion { version, nodes },
            SystemCmd::SetClusterVersion {
                version: v2,
                nodes: n2,
            },
        ) = (&cmd, &back)
        else {
            panic!("{back:?}");
        };
        assert_eq!((version, nodes), (v2, n2));
        let twice = json!({ "op": "setClusterVersion", "args": { "version": V1_1, "nodes": [[1, V1_1], [1, V1_1]] } });
        assert!(serde_json::from_value::<SystemCmd>(twice).is_err());
    }

    #[test]
    fn state_without_a_cluster_version_reads_and_writes_as_before() {
        let m = SystemMachine::default();
        let v = serde_json::to_value(&m.state).unwrap();
        assert!(v.get("clusterVersion").is_none());
        let back: crate::system::SystemState = serde_json::from_value(v).unwrap();
        assert!(back.cluster_version.is_none());
    }

    #[test]
    fn the_floor_waits_for_every_node() {
        assert_eq!(
            floor([Some(V1_1), Some(V1_0), Some(V1_1)]),
            Some(V1_0.into())
        );
        assert_eq!(
            floor([Some(V1_1), None]),
            None,
            "a node that did not answer"
        );
        assert_eq!(floor(std::iter::empty()), None);
        // 1.0.10 is newer than 1.0.9 (numeric order).
        assert_eq!(floor([Some("1.0.10"), Some("1.0.9")]), Some("1.0.9".into()));
        assert_eq!(effective(Some(V1_1), Some(V1_0)), Some(V1_1.into()));
        assert_eq!(effective(Some(V1_0), Some(V1_1)), Some(V1_1.into()));
        assert_eq!(effective(None, Some(V1_0)), Some(V1_0.into()));
        assert_eq!(effective(None, None), None);
        assert!(check(None, &[Feature::ClusterVersion]).is_err());
        assert!(check(None, &[]).is_ok());
    }

    #[test]
    fn a_node_below_the_logged_version_does_not_join() {
        assert!(may_join(None, None));
        assert!(may_join(Some(V1_0), Some(V1_1)));
        assert!(may_join(Some(V1_1), Some(V1_1)));
        assert!(!may_join(Some(V1_1), Some(V1_0)));
        assert!(!may_join(Some(V1_1), None));
    }

    /// A node advertises `clusterVersion`; one that does not, only its core
    /// `release`, which the gate reads in its place.
    #[test]
    fn what_a_node_advertises() {
        assert_eq!(
            advertised(&json!({ "release": V1_0, "clusterVersion": V1_1 })),
            Some(V1_1.into())
        );
        assert_eq!(advertised(&json!({ "release": V1_0 })), Some(V1_0.into()));
        assert_eq!(advertised(&json!({ "waiting": "key" })), None);
        assert_eq!(advertised(&json!({ "release": "x".repeat(65) })), None);
    }

    /// A build before them advertises 1.0.0 (`supported`): the features after it are above that,
    /// so such a node holds them back, and a build that has them does not.
    #[test]
    fn the_features_after_the_last_release_candidate_need_more_than_it_advertises() {
        for f in [Feature::CallEgressRows, Feature::PageKeyRetention] {
            assert!(check(Some(V1_0), &[f]).is_err(), "{f:?}");
            assert!(check(Some(supported()), &[f]).is_ok(), "{f:?}");
            assert!(matches!(
                admit(Some(V1_0), Some(V1_0), &[f]),
                Admission::Refused(_)
            ));
        }
        assert_eq!(
            compare_versions(supported(), V1_0),
            std::cmp::Ordering::Greater
        );
    }

    /// A feature the newest published release lacks (`git show <tag>:` this file) needs more than
    /// that release advertises: else its nodes pass the gate, and stop on the entry or apply it
    /// otherwise.
    #[test]
    fn features_outside_the_shipped_list_need_more_than_it_advertises() {
        const SHIPPED: [&str; 46] = [
            "clusterVersion",
            "foundingUntilVoters",
            "operatorSecretLimits",
            "managedPackages",
            "deploymentGrants",
            "callEgressRows",
            "pageKeyRetention",
            "packageHandover",
            "lineageMove",
            "declaredXcalls",
            "deploymentQuotaPayer",
            "deploymentGates",
            "instanceCaps",
            "changeWaits",
            "deploymentSignUp",
            "unitJoin",
            "ringReplayEvents",
            "jointAccounts",
            "visitorPresence",
            "visitorEvents",
            "visitorBodies",
            "appNames",
            "openApps",
            "secretLimitsPerOrg",
            "embedPages",
            "embedSites",
            "eventByteBudget",
            "callUnits",
            "repeatedRemovals",
            "replicaMoveSteps",
            "tenantLeaderBackups",
            "carriedStandings",
            "waitingMoves",
            "wholeUndos",
            "presentSecrets",
            "sessionMoves",
            "namedRestorePoints",
            "provenHistory",
            "backupPieces",
            "expiredSignIns",
            "packageKeys",
            "compressedSystemBackups",
            "drainBeforeMoves",
            "restoredReleases",
            "operatorStatements",
            "jointRestores",
        ];
        for &f in FEATURES {
            let above = check(Some(NEWEST_SHIPPED), &[f]).is_err();
            assert_eq!(
                above,
                !SHIPPED.contains(&f.name()),
                "{f:?} needs {} and a node of {NEWEST_RELEASE} advertises {NEWEST_SHIPPED}",
                f.since()
            );
        }
    }

    /// The release pin moves with each cut: the shipped list above moves with it.
    #[test]
    fn the_shipped_list_is_the_pinned_releases() {
        let pin = include_str!("../../../../.github/upgrade-from");
        let pinned = pin.lines().find(|l| !l.is_empty() && !l.starts_with('#'));
        assert!(
            pinned.is_some_and(|p| p == NEWEST_RELEASE || p.starts_with("hard-cutover:")),
            "{pinned:?} is pinned: set NEWEST_RELEASE, NEWEST_SHIPPED and SHIPPED to that release's"
        );
    }

    /// This build supports every feature it knows and its own release.
    #[test]
    fn this_build_supports_its_features() {
        for &f in FEATURES {
            assert!(check(Some(supported()), &[f]).is_ok(), "{f:?}");
            assert!(semver::Version::parse(f.since()).is_ok(), "{f:?}");
        }
        assert_ne!(
            compare_versions(supported(), crate::RELEASE_VERSION),
            std::cmp::Ordering::Less
        );
        assert_ne!(
            compare_versions(supported(), GENESIS_CLUSTER_VERSION),
            std::cmp::Ordering::Less
        );
        let names: std::collections::BTreeSet<&str> = FEATURES.iter().map(|f| f.name()).collect();
        assert_eq!(names.len(), FEATURES.len());
    }

    /// Logging the version that brings `DeploymentQuotaPayer` counts a deployment
    /// instance's files and runs against the developer from then on, on every
    /// replica alike (five nodes, so a replica quorum exists).
    #[test]
    fn logging_the_version_moves_an_instances_usage_to_the_developer() {
        let mut m = registered(5);
        *m.state.cluster_version = Some(V1_0.into());
        for (id, org) in [("inst", "cust"), ("own", "cust")] {
            let app = serde_json::from_value(json!({
                "appId": id, "name": id, "group": 2, "bundle": "b", "owner": "alice",
                "org": org, "replicas": [1], "createdAt": 0
            }))
            .unwrap();
            let _prev = m.state.apps.records.insert(id.into(), app);
        }
        m.state.apps.records.get_mut("inst").unwrap().deployment = Some("d".into());
        let _prev = m.state.deployments.records.insert(
            "d".into(),
            serde_json::from_value(json!({
                "id": "d", "name": "labs", "owner": { "org": "dev" }, "apps": {},
                "createdBy": "alice", "createdAt": 0
            }))
            .unwrap(),
        );
        for app in ["inst", "own"] {
            let _ok = m
                .run_unproven(SystemCmd::ChargeFileBytes {
                    app_id: app.into(),
                    delta: 10,
                })
                .unwrap();
        }
        assert_eq!(m.state.file_bytes("cust"), 20);

        let all: Vec<(u64, &str)> = (1..=5).map(|id| (id, "1.0.2")).collect();
        let _ok = m.run_authorized(set("1.0.2", &all)).unwrap();
        assert_eq!(m.state.file_bytes("dev"), 10);
        assert_eq!(m.state.file_bytes("cust"), 10);
    }

    /// A developer's pool at the crossing is the sum of its customers' limits (an override of a
    /// customer counted), once per customer organization however many instances it has, plus its
    /// own limit when it keeps apps of its own. A developer with no customers keeps its limits.
    #[test]
    fn the_crossing_gives_a_developer_the_sum_of_its_customers_limits() {
        use crate::system::OrgQuotas;
        let mut m = registered(5);
        *m.state.cluster_version = Some(V1_0.into());
        m.state.fleet.quotas.max_file_bytes_per_org = 100;
        m.state.fleet.quotas.max_concurrent_runs_per_org = 4;
        m.state.fleet.quotas.compute_fuel_per_org = 1_000;
        let mut app = |id: &str, org: &str, deployment: Option<&str>| {
            let app = serde_json::from_value(json!({
                "appId": id, "name": id, "group": 2, "bundle": "b", "owner": "alice",
                "org": org, "replicas": [1], "createdAt": 0, "deployment": deployment,
            }))
            .unwrap();
            let _prev = m.state.apps.records.insert(id.into(), app);
        };
        // dev has customers c1 (two instances), c2 (an override) and c3, and an app of its own;
        // solo has a deployment and no instance.
        for (id, org, d) in [
            ("i1", "c1", Some("d")),
            ("i2", "c1", Some("d")),
            ("i3", "c2", Some("d")),
            ("i4", "c3", Some("d")),
            ("own", "dev", None),
        ] {
            app(id, org, d);
        }
        for (id, owner) in [("d", "dev"), ("e", "solo")] {
            let _prev = m.state.deployments.records.insert(
                id.into(),
                serde_json::from_value(json!({
                    "id": id, "name": id, "owner": { "org": owner }, "apps": {},
                    "createdBy": "alice", "createdAt": 0
                }))
                .unwrap(),
            );
        }
        let c2 = OrgQuotas {
            max_concurrent_runs: Some(1),
            compute_fuel: Some(5),
            max_file_bytes: Some(10),
            max_orgs: None,
            uncompressed_backups: None,
        };
        let _prev = m.state.fleet.org_quotas.insert("c2".into(), c2);
        let dev_own = OrgQuotas {
            max_file_bytes: Some(30),
            ..OrgQuotas::default()
        };
        let _prev = m.state.fleet.org_quotas.insert("dev".into(), dev_own);

        let all: Vec<(u64, &str)> = (1..=5).map(|id| (id, "1.0.2")).collect();
        let _ok = m.run_authorized(set("1.0.2", &all)).unwrap();
        // runs 4 + 1 + 4 + 4 and fuel 1000 + 5 + 1000 + 1000; its override of 30 file bytes stays.
        assert_eq!(m.state.payer_quotas("dev"), (13, 3_005, 30));
        assert_eq!(m.state.payer_quotas("solo"), (4, 1_000, 100));
        assert_eq!(
            m.state.payer_quotas("c2"),
            (1, 5, 10),
            "a customer's own are kept"
        );
        // One payer's pool, read alone, is what the pass over every payer reads.
        let pools = m.state.developer_pools();
        for payer in ["dev", "solo", "c1", "c2", "nobody"] {
            assert_eq!(
                m.state.payer_quotas(payer),
                m.state.quotas_in(&pools, payer),
                "{payer}"
            );
        }
    }

    /// A machine on 1.0.0 whose payers may hold 4 runs, 1000 fuel and 100 file bytes each, with
    /// deployments `d` (owned by `dev`) and `e` (owned by `c1`).
    fn developers() -> SystemMachine {
        let mut m = registered(5);
        *m.state.cluster_version = Some(V1_0.into());
        m.state.fleet.quotas.max_file_bytes_per_org = 100;
        m.state.fleet.quotas.max_concurrent_runs_per_org = 4;
        m.state.fleet.quotas.compute_fuel_per_org = 1_000;
        for (id, owner) in [("d", "dev"), ("e", "c1")] {
            let _prev = m.state.deployments.records.insert(
                id.into(),
                serde_json::from_value(json!({
                    "id": id, "name": id, "owner": { "org": owner }, "apps": {},
                    "createdBy": "alice", "createdAt": 0
                }))
                .unwrap(),
            );
        }
        m
    }

    /// Instance `id` of `deployment` in organization `org`.
    fn instance(m: &mut SystemMachine, id: &str, org: &str, deployment: &str) {
        let app = serde_json::from_value(json!({
            "appId": id, "name": id, "group": 2, "bundle": "b", "owner": "alice",
            "org": org, "replicas": [1], "createdAt": 0, "deployment": deployment,
        }))
        .unwrap();
        let _prev = m.state.apps.records.insert(id.into(), app);
    }

    fn charge(m: &mut SystemMachine, app: &str, delta: i64) -> Result<Value, String> {
        m.run_unproven(SystemCmd::ChargeFileBytes {
            app_id: app.into(),
            delta,
        })
        .map_err(|e| e.to_string())
    }

    fn cross(m: &mut SystemMachine) {
        let all: Vec<(u64, &str)> = (1..=5).map(|id| (id, "1.0.2")).collect();
        let _ok = m.run_authorized(set("1.0.2", &all)).unwrap();
    }

    /// After the crossing a developer's pool follows its customers: one that arrives adds its share, and
    /// one whose last instance goes takes it back.
    #[test]
    fn a_developers_pool_follows_its_customers_after_the_crossing() {
        let mut m = developers();
        instance(&mut m, "i1", "c1", "d");
        instance(&mut m, "i2", "c2", "d");
        assert_eq!(
            m.state.payer_quotas("dev"),
            (4, 1_000, 100),
            "before, its own"
        );
        cross(&mut m);
        assert_eq!(m.state.payer_quotas("dev"), (8, 2_000, 200));
        for app in ["i1", "i2"] {
            let _ok = charge(&mut m, app, 100).unwrap();
        }

        // A new customer's instance, and a second instance of one it has already.
        instance(&mut m, "i3", "c3", "d");
        instance(&mut m, "i4", "c1", "d");
        assert_eq!(m.state.payer_quotas("dev"), (12, 3_000, 300));
        let _ok = charge(&mut m, "i3", 100).unwrap();
        assert_eq!(m.state.file_bytes("dev"), 300);

        // c3 leaves: its share goes, and what c1 and c2 hold stays.
        m.state.remove_app("i3");
        assert_eq!(m.state.payer_quotas("dev"), (8, 2_000, 200));
        assert_eq!(m.state.file_bytes("dev"), 200);
        assert!(charge(&mut m, "i2", 1).is_err(), "the pool is full");
    }

    /// The operator's override for a developer caps its pool however many customers come; a
    /// limit it leaves unset still follows them.
    #[test]
    fn an_override_for_a_developer_caps_its_pool() {
        let mut m = developers();
        instance(&mut m, "i1", "c1", "d");
        cross(&mut m);
        let cap = crate::system::OrgQuotas {
            max_file_bytes: Some(150),
            ..crate::system::OrgQuotas::default()
        };
        let _prev = m.state.fleet.org_quotas.insert("dev".into(), cap);
        for (id, org) in [("i2", "c2"), ("i3", "c3")] {
            instance(&mut m, id, org, "d");
        }
        assert_eq!(m.state.payer_quotas("dev"), (12, 3_000, 150));
        let _ok = charge(&mut m, "i1", 100).unwrap();
        let _ok = charge(&mut m, "i2", 50).unwrap();
        assert!(charge(&mut m, "i3", 1).is_err(), "the override is the pool");
    }

    /// A developer's explicit override is the same before the crossing, at it and after it: the
    /// crossing raises none of its set limits, and an unset one follows the customers.
    #[test]
    fn the_crossing_keeps_a_developers_override() {
        let mut m = developers();
        instance(&mut m, "i1", "c1", "d");
        instance(&mut m, "i2", "c2", "d");
        let cap = crate::system::OrgQuotas {
            max_file_bytes: Some(150),
            ..crate::system::OrgQuotas::default()
        };
        let _prev = m.state.fleet.org_quotas.insert("dev".into(), cap.clone());
        assert_eq!(m.state.payer_quotas("dev"), (4, 1_000, 150), "before");
        cross(&mut m);
        assert_eq!(m.state.payer_quotas("dev"), (8, 2_000, 150), "after");
        assert_eq!(m.state.fleet.org_quotas.get("dev"), Some(&cap));
    }

    /// An override already below what its customers hold at the crossing stays: nothing is removed,
    /// new bytes are refused `429 QUOTA_EXCEEDED`, and raising it lets them in.
    #[test]
    fn an_override_below_its_customers_usage_refuses_new_bytes_until_raised() {
        let mut m = developers();
        instance(&mut m, "i1", "c1", "d");
        instance(&mut m, "i2", "c2", "d");
        instance(&mut m, "i3", "c3", "d");
        for app in ["i1", "i2"] {
            let _ok = charge(&mut m, app, 100).unwrap();
        }
        let set_cap = |m: &mut SystemMachine, bytes| {
            let quotas = crate::system::OrgQuotas {
                max_file_bytes: Some(bytes),
                ..crate::system::OrgQuotas::default()
            };
            m.run_authorized(SystemCmd::SetOrgQuotas {
                payer: "dev".into(),
                quotas,
                proof: Value::Null,
            })
            .unwrap()
        };
        let _ok = set_cap(&mut m, 150);
        cross(&mut m);
        assert_eq!(m.state.payer_quotas("dev").2, 150, "the override is kept");
        assert_eq!(m.state.file_bytes("dev"), 200, "nothing is removed");
        assert!(m.state.apps.records.contains_key("i1") && m.state.apps.records.contains_key("i2"));

        let refused = m
            .run_unproven(SystemCmd::ChargeFileBytes {
                app_id: "i3".into(),
                delta: 1,
            })
            .unwrap_err();
        let api = crate::system::output(&crate::system::err(&refused))
            .unwrap_err()
            .answered();
        assert_eq!((api.status, api.code), (429, "QUOTA_EXCEEDED".to_owned()));

        let _ok = set_cap(&mut m, 300);
        let _ok = charge(&mut m, "i3", 1).unwrap();
        assert_eq!(m.state.file_bytes("dev"), 201);
    }

    /// A customer that is a developer itself is capped at its own limit inside another's pool,
    /// not at its own pool.
    #[test]
    fn a_customer_with_customers_of_its_own_is_capped_at_its_own_limit() {
        let mut m = developers();
        instance(&mut m, "i1", "c1", "d");
        for (id, org) in [("x1", "x1"), ("x2", "x2")] {
            instance(&mut m, id, org, "e");
        }
        cross(&mut m);
        assert_eq!(m.state.payer_quotas("c1"), (8, 2_000, 200), "c1's own pool");
        let i1 = m.state.apps.records.get("i1").cloned().unwrap();
        assert_eq!(m.state.file_room(&i1).2, 100, "its share of dev's pool");
        let _ok = charge(&mut m, "i1", 100).unwrap();
        assert!(charge(&mut m, "i1", 1).is_err());
    }
}
