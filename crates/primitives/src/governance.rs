//! Who decides over a cluster's apps, as its replicas attest it and its system state records
//! it at genesis ([`Governance`]), and who holds the key that opens an app's recovery-disk
//! backups ([`BackupHolder`]). The client checks them in a quote; the node's control plane
//! judges commands by them.
//!
//! Spec: [Governance](https://calimero-network.github.io/core/protocol/governance/).

use serde::{Deserialize, Serialize};

/// Who holds one decision over a cluster's apps. Chosen when the cluster is
/// deployed, recorded in its system state at genesis, and never changed. The
/// same on every cluster, shared or dedicated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Authority {
    /// The parties around each app, with a passkey assertion; the operator
    /// cannot. Which party depends on the decision ([`Governance`]'s fields).
    /// The attested value keeps the name `owner`.
    #[default]
    Owner,
    /// The operator, for every app (the Ops API). Owners cannot. For a
    /// managed deployment whose users trust its operator with this decision.
    Operator,
}

/// The rules a cluster was deployed with, as its replicas attest them: who
/// decides each thing that lets new code, or a new destination, reach an
/// app's data.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Governance {
    /// Which mero-tee releases (node images) may hold the apps' data. `owner`:
    /// each app's **publisher**, the organization its package's signing key
    /// is bound to by the key's own signature (its `APPROVE_RELEASES`
    /// holders), for every instance of the key's packages; for an unbound
    /// package or a raw bundle, the app's own organization or owner account. `operator`: the operator.
    pub releases: Authority,
    /// Who upgrades an app to another bundle. `owner`: per app, as its
    /// package's signed manifest declares (`upgrades`): the instance's owner
    /// or its organization's `MANAGE_PACKAGE` holders (`owner`, the
    /// default), or the publisher's `MANAGE_PACKAGE` holders
    /// (`publisher`; nobody while its key is unbound); a package only ever
    /// loosens toward owners. `operator`:
    /// the operator.
    pub app_upgrades: Authority,
    /// Who approves the URL prefixes an app may call out to: the app's owner
    /// (organization `MANAGE_PACKAGE` holders), per publisher key, or the
    /// operator.
    pub outbound: Authority,
    /// Who may install apps (signed packages, raw bundles). `open`: any
    /// account. `granted`: only an account holding a live deployer grant, or
    /// a `MANAGE_PACKAGE` holder of an organization holding one. Anyone
    /// else creates instances only from a deployment's offer or of a release
    /// the operator installed ([Deployers](https://calimero-network.github.io/core/protocol/governance/#deployers)).
    /// Left out of the JSON when `open`, so a cluster with the defaults
    /// attests the bytes it did before this field.
    #[serde(default, skip_serializing_if = "Deployments::is_default")]
    pub deployments: Deployments,
    /// Who grants deployers where deployments are `granted`. `operator`: the
    /// operator's key. `owner`: the cluster's owner (an account, or an
    /// organization's `MANAGE_PACKAGE` holders) with a passkey, once the
    /// operator names it; the operator until then. Left out when `operator`.
    #[serde(default, skip_serializing_if = "Deployers::is_default")]
    pub deployers: Deployers,
    /// Who may create an account. `open`: anyone who reaches the cluster
    /// (bounded by the account quota). `deployments`: someone signing up
    /// through a deployment whose sign-up setting admits them, or holding an
    /// invite as under `invite`. `invite`: only someone holding a
    /// valid invite, an organization's or a cluster sign-up invite. `closed`:
    /// only someone the cluster's operator (or owner) pre-authorized with a
    /// sign-up invite. Changed after genesis only by the operator's
    /// signature, or the cluster owner's passkey once one is named. Left out
    /// of the JSON when `open`.
    #[serde(default, skip_serializing_if = "SignUp::is_default")]
    pub sign_up: SignUp,
}

/// Who may create an account on a cluster ([`Governance::sign_up`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignUp {
    /// Anyone who reaches the cluster.
    #[default]
    Open,
    /// Someone holding an organization invite or a cluster sign-up invite.
    Invite,
    /// Someone holding a cluster sign-up invite (a pre-authorization) only.
    Closed,
    /// Someone signing up through a deployment whose own sign-up setting lets them in, or
    /// holding an invite as under [`Self::Invite`]: a sign-up that names no deployment needs
    /// an invite. Each deployment's setting bounds what comes through it, so one app's
    /// sign-ups cannot use up the cluster's account ceiling. Set only once the cluster
    /// version brings it.
    Deployments,
}

impl SignUp {
    /// Whether this is the default (`open`), which the JSON leaves out.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::Open
    }
}

/// Who may install apps on a cluster ([`Governance::deployments`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Deployments {
    /// Any account.
    #[default]
    Open,
    /// Only deployers someone granted. The operator may move a cluster from
    /// `open` to `granted` once; never back.
    Granted,
}

impl Deployments {
    /// Whether this is the default (`open`), which the JSON leaves out.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::Open
    }
}

/// Who grants deployers on a cluster ([`Governance::deployers`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Deployers {
    /// The operator, with its key.
    #[default]
    Operator,
    /// The cluster's owner, once the operator names it (a dedicated cluster
    /// handed to its customer).
    Owner,
}

impl Deployers {
    /// Whether this is the default (`operator`), which the JSON leaves out.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::Operator
    }
}

impl Governance {
    /// The bytes a quote binds: the JSON, fields in declaration order
    /// (`{"releases":"owner","appUpgrades":"owner","outbound":"owner"}`, what
    /// `JSON.stringify` writes for the same object too). `deployments`,
    /// `deployers` and `signUp` follow only when not the default, so a client
    /// that recomputes the binding keeps them, in this order, when present.
    #[must_use]
    pub fn canonical(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// Who holds the key that opens an app's recovery-disk backups: the party
/// that upgrades it (the node's `SystemState::backup_holder`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "camelCase")]
pub enum BackupHolder {
    /// The operator, where governance gives it app upgrades: every app and
    /// the whole system group.
    Operator,
    /// An organization: its apps and its slice of the system state, the key
    /// set by its org-wide `MANAGE_PACKAGE` holders.
    Org(String),
    /// An account: its personal apps.
    Account(String),
}

impl BackupHolder {
    /// Its key in the node's `backup_keys`, and the subject its consent
    /// names: `operator`, `org:<id>`, `account:<id>`.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Operator => "operator".to_owned(),
            Self::Org(org) => format!("org:{org}"),
            Self::Account(account) => format!("account:{account}"),
        }
    }
}
