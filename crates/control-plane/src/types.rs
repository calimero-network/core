//! Types shared by the node's state machines and its API.

use std::collections::BTreeMap;

use calimero_identity::Credential;
use serde::{Deserialize, Serialize};

/// An account id: 32 random bytes, base64url.
pub type AccountId = String;
/// An app instance id: 16 random bytes, base64url.
pub type AppId = String;
/// An organization id: 16 random bytes, base64url.
pub type OrgId = String;
/// A team id: 16 random bytes, base64url.
pub type TeamId = String;

/// How long a passkey removal or code change waits, and a passkey counts as new (24 hours).
pub const ACCOUNT_CHANGE_DELAY_SECS: u64 = 24 * 60 * 60;

/// Who made a call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Caller {
    /// A person, signed in with a passkey.
    Account { account: AccountId },
    /// A machine, with an API key of `account`.
    ApiKey { key: String, account: AccountId },
    /// A caller without an account (no access grant admits one).
    Public,
    /// The app itself: an `xcall` from app `app` (then the caller is the calling
    /// app). Never from a client: the API builds callers from credentials.
    App { app: AppId },
    /// The platform itself: a component's timer ticks, which reach only
    /// methods whose ABI says `allowSystem`. Never from a client.
    System,
    /// An anonymous visitor through one of the instance's public links
    /// (a [`Grant::Link`] of the instance): the link's key and the visitor's Ed25519 public key
    /// (hex), which it proved it holds. It reaches only `#[app::public]` methods of that
    /// instance.
    Visitor { link: String, key: String },
}

impl Caller {
    #[must_use]
    pub fn account(&self) -> Option<&str> {
        match self {
            Self::Account { account } | Self::ApiKey { account, .. } => Some(account),
            Self::Public | Self::App { .. } | Self::System | Self::Visitor { .. } => None,
        }
    }

    /// The caller as 32 bytes: an account's id, an app's context id.
    #[must_use]
    pub fn account_bytes(&self) -> [u8; 32] {
        // An app calls as its context id (`SHA-256(app_id)`, the id SDK 0.12 apps saw).
        if let Self::App { app } = self {
            return calimero_identity::sha256(app.as_bytes());
        }
        let mut out = [0; 32];
        if let Some(a) = self.account() {
            if let Ok(b) = calimero_identity::from_b64url(a) {
                let n = b.len().min(32);
                out[..n].copy_from_slice(&b[..n]);
            }
        }
        out
    }

    /// Whether the caller is a person: a signed-in account, or an API key acting for one.
    #[must_use]
    pub const fn is_person(&self) -> bool {
        matches!(self, Self::Account { .. } | Self::ApiKey { .. })
    }
}

/// Who may reach an app at all: the instance's grants, each a way in
/// ([`crate::system::SystemState::may_reach`]). None: the owner alone. Finer rules are the
/// app's own code. Serialized as the list itself (an app record's `grants`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Access(pub Vec<Grant>);

/// One way into an instance ([`Access`]).
///
/// Member grants (the whole organization, or teams of it) admit its members; an account grant
/// names one person, a member (a named member) or not (a guest, admitted only while the
/// instance's release and organization allow guests,
/// [`crate::system::SystemState::guests_allowed`]); [`Self::Anyone`] admits every signed-in
/// account. Nobody without an account is admitted by a grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Grant {
    /// Every member of the instance's organization (an `app_only` guest of the
    /// organization only through its teams). Not beside a team grant.
    Org,
    /// Members of a team of the instance's organization: its direct members, and, for an
    /// open team, everyone who reaches its parent.
    Team { team: TeamId },
    /// One account: a member of the organization (a named member) or a guest.
    Account {
        account: AccountId,
        /// What the app lets this person do inside it, in the app's own terms (for a chat:
        /// `{"channel":"partners"}`): opaque JSON of at most [`MAX_GRANT_SCOPE_BYTES`], which
        /// the platform carries and never reads. Absent: the app's whole.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<serde_json::Value>,
    },
    /// Any signed-in account, a member of the organization or not. Never a caller without an
    /// account: those come in only through a public link, which admits the holders of its
    /// token and only to public methods.
    Anyone,
    /// The sessions opened under one of the instance's own origin registrations
    /// while it holds: a property of the session, not the account,
    /// so it admits no account ([`crate::system::SystemState::may_reach`]); judged by
    /// [`crate::system::SystemState::site_reaches`].
    Site,
    /// A public link: the holders of its token call the instance's
    /// `#[app::public]` methods as anonymous visitors (`Caller::Visitor`), nothing else. It
    /// admits no account ([`crate::system::SystemState::may_reach`]); visitors are judged by
    /// [`Access::admitting_link`]. Made and revoked only with their
    /// own consent (`CreatePublicLink`, `RevokePublicLink`), never by `SetAccess`, which keeps
    /// the instance's links as they are.
    Link(LinkGrant),
}

/// A public link of an instance, as its grant list keeps it ([`Grant::Link`]): under the
/// token's Ed25519 public key ([`crate::proof::public_link_key`]), so a node that only saw the
/// log cannot use it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkGrant {
    /// The token's public key, hex.
    pub link: String,
    /// A name its managers know it by (at most `MAX_PUBLIC_LINK_LABEL_CHARS`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// When it stops admitting visitors (Unix seconds); none: until revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Calls one visitor may make through it a minute, counted on each node
    /// (`api::VisitorLimits`).
    pub rate_per_minute: u32,
    /// The largest byte body one visitor's call may carry through it; 0 (absent): none
    /// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
    /// Set only once the cluster version brings `visitorBodies`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_body_bytes: u64,
    /// Who made it.
    #[serde(default)]
    pub created_by: AccountId,
    /// When it was made (Unix seconds, the creating node's clock).
    #[serde(default)]
    pub created_at: u64,
}

impl LinkGrant {
    /// The grant `link`, made under `key`, is kept as on its instance.
    #[must_use]
    pub fn of(key: &str, link: PublicLink) -> Self {
        Self {
            link: key.to_owned(),
            label: link.label,
            expires_at: link.expires_at,
            rate_per_minute: link.rate_per_minute,
            max_body_bytes: link.max_body_bytes,
            created_by: link.created_by,
            created_at: link.created_at,
        }
    }
}

/// The largest scope a grant or an instance invite carries ([`Grant::Account`]), as compact
/// JSON.
pub const MAX_GRANT_SCOPE_BYTES: usize = 256;
/// Team grants one instance holds at most.
pub const MAX_TEAM_GRANTS: usize = 16;
/// Account grants one instance holds at most (members and guests together).
pub const MAX_ACCOUNT_GRANTS: usize = 1_000;
/// Grants one instance holds at most: its teams, its names, the organization and anyone.
pub const MAX_GRANTS: usize = MAX_TEAM_GRANTS + MAX_ACCOUNT_GRANTS + 2;

/// Whether `scope` is within [`MAX_GRANT_SCOPE_BYTES`].
#[must_use]
pub fn scope_fits(scope: &serde_json::Value) -> bool {
    serde_json::to_vec(scope).is_ok_and(|b| b.len() <= MAX_GRANT_SCOPE_BYTES)
}

impl Access {
    /// Access through these grants.
    #[must_use]
    pub const fn new(grants: Vec<Grant>) -> Self {
        Self(grants)
    }

    /// The whole organization: what an instance gets when its creator names no grants.
    #[must_use]
    pub fn org() -> Self {
        Self(vec![Grant::Org])
    }

    /// One team: what giving an instance an app team does.
    #[must_use]
    pub fn team(team: TeamId) -> Self {
        Self(vec![Grant::Team { team }])
    }

    /// Its grants.
    #[must_use]
    pub fn grants(&self) -> &[Grant] {
        &self.0
    }

    /// The teams it admits.
    #[must_use]
    pub fn teams(&self) -> Vec<&TeamId> {
        self.0
            .iter()
            .filter_map(|g| match g {
                Grant::Team { team } => Some(team),
                _ => None,
            })
            .collect()
    }

    /// The one team it admits, when it admits exactly one: the team whose leads manage it.
    #[must_use]
    pub fn the_team(&self) -> Option<&TeamId> {
        match self.teams().as_slice() {
            [team] => Some(team),
            _ => None,
        }
    }

    /// Whether it admits the whole organization.
    #[must_use]
    pub fn org_wide(&self) -> bool {
        self.0.contains(&Grant::Org)
    }

    /// Whether it admits any signed-in account.
    #[must_use]
    pub fn anyone(&self) -> bool {
        self.0.contains(&Grant::Anyone)
    }

    /// Whether it admits its own site's sessions ([`Grant::Site`]).
    #[must_use]
    pub fn site(&self) -> bool {
        self.0.contains(&Grant::Site)
    }

    /// Whether it names `account`.
    #[must_use]
    pub fn names(&self, account: &str) -> bool {
        self.0
            .iter()
            .any(|g| matches!(g, Grant::Account { account: a, .. } if a == account))
    }

    /// How many accounts it names.
    #[must_use]
    pub fn named_count(&self) -> usize {
        self.0
            .iter()
            .filter(|g| matches!(g, Grant::Account { .. }))
            .count()
    }

    /// Whether it admits named people only, with no member grant (as a private list or a
    /// direct message does).
    #[must_use]
    pub fn named_only(&self) -> bool {
        self.named_count() > 0 && !self.org_wide() && self.teams().is_empty()
    }

    /// The scope of `account`'s grant, if it names them with one.
    #[must_use]
    pub fn scope_of(&self, account: &str) -> Option<&serde_json::Value> {
        self.0.iter().find_map(|g| match g {
            Grant::Account {
                account: a,
                scope: Some(scope),
            } if a == account => Some(scope),
            _ => None,
        })
    }

    /// This access with `account` named (with `scope`). Already named: as it is.
    #[must_use]
    pub fn naming(&self, account: &str, scope: Option<serde_json::Value>) -> Self {
        if self.names(account) {
            return self.clone();
        }
        let mut grants = self.0.clone();
        grants.push(Grant::Account {
            account: account.to_owned(),
            scope,
        });
        Self(grants)
    }

    /// This access without its member grants (the organization, teams), `head` first: what
    /// giving an instance a team, or the organization in place of its teams, does.
    fn members_replaced_by(&self, head: Grant) -> Self {
        let mut grants = vec![head];
        grants.extend(
            self.0
                .iter()
                .filter(|g| !matches!(g, Grant::Org | Grant::Team { .. }))
                .cloned(),
        );
        Self(grants)
    }

    /// This access with its member grants (the organization, teams) replaced by `team`:
    /// what giving an instance an app team does. Its people and `anyone` stay.
    #[must_use]
    pub fn onto_team(&self, team: TeamId) -> Self {
        self.members_replaced_by(Grant::Team { team })
    }

    /// This access with its team grants replaced by the organization: what an instance on a
    /// team keeps where that team means nothing (another organization). Without team grants:
    /// as it is.
    #[must_use]
    pub fn teams_to_org(&self) -> Self {
        if self.teams().is_empty() {
            return self.clone();
        }
        self.members_replaced_by(Grant::Org)
    }

    /// This access without the team grants in `gone` (teams deleted).
    #[must_use]
    pub fn without_teams(&self, gone: &[TeamId]) -> Self {
        Self(
            self.0
                .iter()
                .filter(|g| !matches!(g, Grant::Team { team } if gone.contains(team)))
                .cloned()
                .collect(),
        )
    }

    /// Its public links ([`Grant::Link`]).
    #[must_use]
    pub fn links(&self) -> Vec<&LinkGrant> {
        self.0
            .iter()
            .filter_map(|g| match g {
                Grant::Link(l) => Some(l),
                _ => None,
            })
            .collect()
    }

    /// Its public link under `key`.
    #[must_use]
    pub fn link(&self, key: &str) -> Option<&LinkGrant> {
        self.links().into_iter().find(|l| l.link == key)
    }

    /// Its public link under `key` while it admits visitors at `now`: it has not expired, and the
    /// instance's organization `org` allows them ([`Org::allow_public_links`]).
    #[must_use]
    pub fn admitting_link(&self, key: &str, org: Option<&Org>, now: u64) -> Option<&LinkGrant> {
        self.link(key)
            .filter(|l| l.expires_at.is_none_or(|at| now < at))
            .filter(|_| org.is_some_and(|o| o.allow_public_links))
    }

    /// This access with `link` added.
    #[must_use]
    pub fn with_link(&self, link: LinkGrant) -> Self {
        let mut grants = self.0.clone();
        grants.push(Grant::Link(link));
        Self(grants)
    }

    /// This access with the public link under `link.link` replaced by `link`, in its place.
    #[must_use]
    pub fn replacing_link(&self, link: LinkGrant) -> Self {
        Self(
            self.0
                .iter()
                .map(|g| match g {
                    Grant::Link(l) if l.link == link.link => Grant::Link(link.clone()),
                    other => other.clone(),
                })
                .collect(),
        )
    }

    /// This access without the public link under `key`.
    #[must_use]
    pub fn without_link(&self, key: &str) -> Self {
        Self(
            self.0
                .iter()
                .filter(|g| !matches!(g, Grant::Link(l) if l.link == key))
                .cloned()
                .collect(),
        )
    }

    /// `to`, the access a `SetAccess` names, with this access's public links kept. `None` when
    /// `to` names a link this access does not hold (links are made only with their own
    /// consent).
    #[must_use]
    pub fn keeping_links(&self, to: Self) -> Option<Self> {
        let kept = self.links();
        if to.links().iter().any(|l| !kept.contains(l)) {
            return None;
        }
        let mut grants: Vec<Grant> =
            to.0.into_iter()
                .filter(|g| !matches!(g, Grant::Link(_)))
                .collect();
        grants.extend(kept.into_iter().cloned().map(Grant::Link));
        Some(Self(grants))
    }

    /// This access without its public links: what anyone but its managers sees.
    #[must_use]
    pub fn without_links(&self) -> Self {
        Self(
            self.0
                .iter()
                .filter(|g| !matches!(g, Grant::Link(_)))
                .cloned()
                .collect(),
        )
    }

    /// Only `account`'s own grant, as a guest sees the instance's access: none of the
    /// organization's people.
    #[must_use]
    pub fn only(&self, account: &str) -> Self {
        Self(
            self.0
                .iter()
                .filter(|g| matches!(g, Grant::Account { account: a, .. } if a == account))
                .cloned()
                .collect(),
        )
    }
}

/// What a registered node is for: a replica holds apps and the cluster key, a
/// job node only runs compute for them and never holds either.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NodeRole {
    #[default]
    Replica,
    Job,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeRecord {
    pub id: u64,
    pub addr: String,
    #[serde(default)]
    pub zone: String,
    #[serde(default)]
    pub role: NodeRole,
    /// The compute pool a job node serves; empty is [`crate::system::DEFAULT_POOL`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pool: String,
    /// The runs a job node takes at once, as its attestation reported them to the leader; 0
    /// until it is admitted.
    #[serde(default, skip_serializing_if = "no_slots")]
    pub slots: u32,
}

fn no_slots(n: &u32) -> bool {
    *n == 0
}

/// Which components a release, and the app made from it, has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Components {
    /// An app component, with a compute component when the release ships one.
    #[default]
    App,
    /// A compute component only: nothing to call, view, initialise or tick.
    ComputeOnly,
}

impl Components {
    #[must_use]
    pub fn is_app(&self) -> bool {
        *self == Self::App
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppRecord {
    pub app_id: AppId,
    pub name: String,
    pub group: u64,
    pub bundle: String,
    pub owner: AccountId,
    /// The organization the app belongs to. Every app has one: an app made
    /// without naming one is in its owner's personal organization
    /// ([`Org::personal`]). Apps outside any organization were removed in a
    /// hard cutover (1.0.0-rc.20).
    pub org: OrgId,
    /// Who reaches it ([`Access`]), as `grants`.
    #[serde(default, rename = "grants")]
    pub access: Access,
    /// Methods that needed a fresh passkey assertion (`#[app::confirm]`), as an
    /// SDK 0.12 app's record names them; read by nothing now (a component's come
    /// from its ABI), kept so a record writes as it read.
    #[serde(default)]
    pub confirm_methods: Vec<String>,
    /// The executor its bundle runs on, decided once from the bundle's WASM when
    /// the app is created: a component. Absent (a record written before components
    /// existed): wasmer, an SDK 0.12 app this node no longer runs.
    #[serde(default, skip_serializing_if = "Executor::is_wasmer")]
    pub executor: Executor,
    pub replicas: Vec<u64>,
    pub created_at: u64,
    /// The arguments `init` ran with (JSON; `null` for none, then left out as it is written,
    /// as the API leaves it out for a member who does not manage the app).
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub init_args: serde_json::Value,
    /// The compute component of the release `bundle` came from, set with `bundle` at create
    /// and upgrade; `None` when that release ships none (or `bundle` is a raw upload).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_bundle: Option<String>,
    /// The components it runs; `bundle` and `compute_bundle` both name the compute
    /// component when it has no app component.
    #[serde(default, skip_serializing_if = "Components::is_app")]
    pub components: Components,
    /// The app instance's metadata: a title, an icon.
    /// Set by its owner or an admin of its organization.
    #[serde(default)]
    pub metadata: serde_json::Value,
    /// The last upgrade tried on this app, done or failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_upgrade: Option<UpgradeRecord>,
    /// When a person's own upgrade of it last applied after its deployment changed hands
    /// (`SystemState::handed_over_unseen`); set only once a deployment has. Left out when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_seen_at: Option<u64>,
    /// The deployment it was created from (`system::Deployment`), at a
    /// release that deployment offered then. Absent (a record from before,
    /// or an instance made from a release directly): none, and it is left
    /// out, so such a record writes as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployment: Option<String>,
    /// Counts what ends the owner's bytes egress switch: a move, an undeclared release taking
    /// over, an undo, a restore. The switch holds only under the count it was set under.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub egress_epoch: u64,
    /// The package release this instance runs, set at create (the release
    /// named, or the one its deployment offered) and at every upgrade, one
    /// to a release with the same WASM included: releases may share a WASM
    /// and differ in their frontend, which works with its own release only,
    /// so `bundle` alone does not say which one it runs. Absent (a record
    /// from before, or a raw upload): the release is inferred from `bundle`
    /// (`report::release_of_bundle`), and it is left out, so such a record
    /// writes as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<crate::system::PackageRef>,
    /// A restore from a backup under way (`SystemCmd::RestoreApp`): the app's
    /// new group is being seeded, and calls wait for it. Left out when `None`,
    /// so a record writes as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<PendingRestore>,
    /// The apps this instance's release creates with it (`uses` with `mode: create`) by name, made
    /// just before it or by a later upgrade (`CreateApp::join`); left out when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<String, AppId>,
    /// The apps its owner attached for the release's `attach` references (`uses` with
    /// `mode: attach`), by name: apps of the same organization that live on their own
    /// (`SystemCmd::LinkApp`). Never a unit member, so a unit's upgrade and range leave them
    /// alone. Left out when empty, so a record writes as it did.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attached: BTreeMap<String, AppId>,
    /// The restore point of its last upgrade, which its owner or an admin may undo
    /// for [`UNDO_WINDOW_SECS`] ([`RestorePoint`]). Left out when `None`, so a record
    /// writes as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_point: Option<RestorePoint>,
    /// The unit `restore_point`'s upgrade was for, where a unit's run moved this member: set and
    /// dropped with it ([`Self::set_restore_point`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_with: Option<UnitMove>,
    /// The restore under way began while the app waited for its backup after a founding, so it
    /// has not run since and nothing living is replaced ([`Self::lacks_its_data`]). Set only once
    /// the cluster version brings `JointRestores`, and left out when unset.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unrestored: bool,
    /// The instance's own egress switch, off: no outbound request leaves the cluster for
    /// it, whatever its release declares and whatever its organization approved
    /// (`SystemCmd::SetEgress` naming the app; [`Org::egress_off`] turns off every app of
    /// the organization). It stays with the instance when it moves. Left out when `false`
    /// (egress on, the default), so a record writes as it did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub egress_off: bool,
    /// The package and signer it is pinned to, set once it runs a release declaring
    /// `lineage: pinned` and never cleared (`SystemState::within_lineage`). Left out when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<AppLineage>,
    /// The move under way ([`crate::system::MoveStep`]): the hash of the operator's signature
    /// over it. Only that move may end; left out when none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving: Option<String>,
    /// Counts the accepted writes of replica moves, the restores and the moves to another
    /// organization, once the cluster has [`crate::system::MoveStep`]: a move begins only on the
    /// record its writer read. Left out at zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub replicas_epoch: u64,
    /// The first restore or undo that could not confirm the app's secret values once it was logged
    /// took them as of then (Unix seconds): one changed since may have its older value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets_as_of: Option<u64>,
    /// The websites its owner or an admin named that may frame the pages its release marks
    /// (`PackageVersion::frontend_embed`), on the instance's own route, while its
    /// organization allows embedding ([`Org::allow_embedding`]); each an origin as
    /// `frontend.connect` writes one (`SystemCmd::SetEmbedSites`). Left out when empty
    /// (nothing frames it), so a record from before reads as none and writes as it did
    /// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embed_sites: Vec<String>,
}

impl AppRecord {
    /// Whether a founding left the app without its data, and no restore of it is done since.
    #[must_use]
    pub fn lacks_its_data(&self) -> bool {
        (self.restore.as_ref()).is_some_and(|r| r.awaits_backup() || self.unrestored)
    }

    /// Replace the app's one undo and, with it, the unit its upgrade was for.
    pub fn set_restore_point(&mut self, point: Option<RestorePoint>, unit: Option<UnitMove>) {
        self.moved_with = unit.filter(|_| point.is_some());
        self.restore_point = point;
    }
}

/// The unit a run moved a member for ([`AppRecord::moved_with`]): its instance and the release
/// the run moves that to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitMove {
    pub instance: AppId,
    pub package: String,
    pub version: String,
}

/// What a pinned instance stays on ([`AppRecord::lineage`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppLineage {
    pub package: String,
    pub signer_id: String,
    /// The newest release version it has been judged at, raised by every move that applies and
    /// never lowered: nothing older is reachable again, whatever is installed. Empty in a record
    /// written before it, which an import raises to the release it runs.
    #[serde(default)]
    pub floor: String,
}

impl AppLineage {
    /// Whether `version` is no older than the floor and than `runs`, the release the instance
    /// runs, all read as semver. An empty floor is none beyond `runs`; with neither, or a
    /// version that does not parse, nothing is.
    #[must_use]
    pub fn at_least(&self, version: &str, runs: Option<&str>) -> bool {
        let parse = |v: &str| semver::Version::parse(v).ok();
        let Some(to) = parse(version) else {
            return false;
        };
        let floor = (!self.floor.is_empty()).then(|| parse(&self.floor));
        let runs = runs.map(parse);
        (floor.is_some() || runs.is_some())
            && floor.is_none_or(|f| f.is_some_and(|f| to >= f))
            && runs.is_none_or(|r| r.is_some_and(|r| to >= r))
    }

    /// Raise the floor to `version` when it is newer, or set it where there is none (or none
    /// that parses); a `version` that does not parse is never written.
    pub fn raise_floor(&mut self, version: &str) {
        if semver::Version::parse(version).is_err() {
            return;
        }
        let unreadable = semver::Version::parse(&self.floor).is_err();
        if unreadable || self.at_least(version, None) && version != self.floor {
            self.floor = version.to_owned();
        }
    }
}

/// The backup a restore takes an app's state from (`calimero_node::backup`): the
/// snapshot file's name, its SHA-256 and the app log's index it was taken at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestoreSource {
    pub name: String,
    pub sha256: String,
    pub index: u64,
}

/// What the snapshot id of a state that nothing proves ends with, so that its name says it to
/// whoever signs a restore of it.
pub const UNPROVEN: &str = "-unproven";

impl RestoreSource {
    /// Whether it is a state built from backups that nothing proves, as its name says.
    #[must_use]
    pub fn is_unproven(&self) -> bool {
        let id = self.name.strip_suffix(".snap");
        id.is_some_and(|id| id.ends_with(UNPROVEN))
    }
}

/// A restore under way: `seed` (the first of the app's replicas) holds the
/// backup and seeds the app's new group from it, then adds the other replicas.
/// Without a seed, the app waits for one: the cluster was founded again from
/// its system backup (`node::restore`), and no node hosts the app until the
/// operator restores it from its own backup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingRestore {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<RestoreSource>,
    /// The seed uses the backup's secret values, not the ones the app had.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_backup_secrets: bool,
    /// [`LeftGroup::secrets_as_of`], for [`AppRecord::secrets_as_of`] unless the seed confirms them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets_as_of: Option<u64>,
}

/// The group a restore or an undo takes an app out of, as its seed read it before.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LeftGroup {
    pub group: u64,
    /// When the app's present secret values were read there (Unix seconds); absent where the
    /// backup's are used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets_as_of: Option<u64>,
}

impl PendingRestore {
    /// What an app of a cluster founded again from its system backup waits in.
    pub const AWAITING_BACKUP: Self = Self {
        seed: None,
        source: None,
        use_backup_secrets: false,
        secrets_as_of: None,
    };

    /// Whether the app waits for a backup: no node hosts it meanwhile.
    #[must_use]
    pub const fn awaits_backup(&self) -> bool {
        self.seed.is_none()
    }
}

/// Which executor runs an app's code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Executor {
    /// An SDK 0.12 core module, which ran on wasmer. This node has no wasmer: such
    /// an app is listed and can be deleted, and every call, view and upgrade of it
    /// is `410 UNSUPPORTED_ENGINE` (`calimero_node::error::ApiError::unsupported_engine`).
    /// The default, as a record from before components names it by omission.
    #[default]
    Wasmer,
    /// A `calimero:app` component (the v2 SDK), on wasmtime through the host
    /// core (`calimero-app-host`).
    Component,
}

impl Executor {
    #[must_use]
    pub fn is_wasmer(&self) -> bool {
        *self == Self::Wasmer
    }
}

/// One upgrade of one app, as the directory remembers it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeRecord {
    pub from: String,
    pub to: String,
    /// Unix seconds.
    pub at: u64,
    /// The account that upgraded it, or `operator`.
    pub by: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub error: serde_json::Value,
    /// The organization-wide run it was part of, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// The upgrade key (its id) that made it, in place of a passkey.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// The release the app ran before (`AppRecord::release`), and the one it
    /// was moved to: `from` and `to` alone do not tell apart releases that
    /// share a WASM. Absent on a record from before, or for a raw upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_release: Option<crate::system::PackageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_release: Option<crate::system::PackageRef>,
    /// The class the update applied as (`UpgradeApp::class`), judged against the log where
    /// it applied. Absent on a record from before, for a raw upload or a failed upgrade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<calimero_bundle::update::Class>,
    /// Why it was red; empty when green or unclassified.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<calimero_bundle::update::Reason>,
    /// The owner or admin whose first approval ([`PendingApproval`]) let this red update
    /// through, where the app's policy asks for a second approver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<AccountId>,
    /// It applied on its own under the app's update policy (`UpgradeApp::auto`), `by`
    /// naming no person ([`crate::system::AUTO_UPDATE`]). Left out when `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    /// It undid the upgrade before it (`SystemCmd::UndoUpgrade`): `from_release` is the
    /// release undone, `to_release` the one restored. Left out when `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undo: bool,
    /// That undo took the restore point's secret values, as its actor chose.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_backup_secrets: bool,
    /// On a failed upgrade, the undo the app's record named before it. Only from
    /// `Feature::WholeUndos` on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_undo: Option<UndoneUpgrade>,
}

/// An undo as an app's later failed upgrade goes on naming it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoneUpgrade {
    /// Unix seconds.
    pub at: u64,
    /// The release it undid; absent for a raw upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<crate::system::PackageRef>,
}

impl UpgradeRecord {
    /// The undo no upgrade of the app went through since: this record's own, or the one a
    /// failed upgrade came after.
    #[must_use]
    pub fn last_undo(&self) -> Option<UndoneUpgrade> {
        if self.undo {
            return Some(UndoneUpgrade {
                at: self.at,
                release: self.from_release.clone(),
            });
        }
        self.after_undo.clone()
    }
}

/// How long after an upgrade its owner or an admin may undo it
/// (`SystemCmd::UndoUpgrade`), judged on the logged times of the upgrade and the undo: a
/// week. Past it, the restore point is spent.
pub const UNDO_WINDOW_SECS: u64 = 7 * 24 * 3600;

/// A restore point's file, kept by the replica that took it in its
/// `<data>/restore-points/<app>/` (`calimero_node::node::restore_points`): the app group's sealed
/// snapshot as `calimero_node::backup` writes one, taken just before the upgrade it undoes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestorePointFile {
    /// The node that holds it, and seeds the app's group from it on an undo.
    pub node: u64,
    /// The app's group the snapshot was taken of.
    pub group: u64,
    /// The file's name, its SHA-256 and the group's log index it holds.
    pub source: RestoreSource,
}

/// The restore point an upgrade took before it ran (`UpgradeApp::restore_point`): the
/// app group's snapshot (`file`), or none for a move that runs nothing on the group (a
/// release with the app's own code, a compute-only app), which an undo reverts in the
/// directory alone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TakenRestorePoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<RestorePointFile>,
}

/// The one undo an app keeps (`AppRecord::restore_point`): its last upgrade, which
/// `SystemCmd::UndoUpgrade` reverts within [`UNDO_WINDOW_SECS`] to the release and the
/// state it ran before (the one move to an older release). Replaced by every upgrade,
/// dropped by an undo once its group holds the restored state, and by an upgrade that
/// took none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestorePoint {
    /// What the app ran before the upgrade, which an undo restores.
    pub from_bundle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_compute: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_release: Option<crate::system::PackageRef>,
    /// What the upgrade moved it to: an undo is refused once the app runs anything else.
    pub to_bundle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_release: Option<crate::system::PackageRef>,
    /// The upgrade's logged time: the undo window starts here.
    pub at: u64,
    /// Who upgraded it (an account, or [`crate::system::AUTO_UPDATE`]).
    pub by: String,
    /// The run it was part of: a unit's members undo with their instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// The app group's snapshot; `None` when the upgrade ran nothing on the group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<RestorePointFile>,
    /// When an undo of it was logged: the app is being restored from `file` (a retry may
    /// seed it again until the restore finishes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undone_at: Option<u64>,
}

impl RestorePoint {
    /// Whether an undo logged at `at` is within [`UNDO_WINDOW_SECS`] of the upgrade.
    #[must_use]
    pub const fn open_at(&self, at: u64) -> bool {
        at <= self.at.saturating_add(UNDO_WINDOW_SECS)
    }
}

/// An upgrade of many apps at once, with cascade: every
/// app of the organization (or of a team, and with `cascade` the teams below
/// it) that runs `package`, to `version`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeRun {
    pub run_id: String,
    pub package: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<TeamId>,
    #[serde(default)]
    pub cascade: bool,
    /// The account that started it, or `operator`.
    pub by: String,
    pub started_at: u64,
    pub apps: Vec<AppId>,
    pub done: Vec<AppId>,
    /// App -> why its upgrade failed.
    pub failed: std::collections::BTreeMap<AppId, serde_json::Value>,
    pub finished: bool,
    /// A unit's run (`__upgrade_unit`): each member's own target, a release of its own
    /// package (`package` and `version` above are the instance's). An app without one is
    /// moved to `package`@`version`, as every other run does. Left out when empty, so a run
    /// writes as it did.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub targets: std::collections::BTreeMap<AppId, RunTarget>,
}

/// The instance a new app joins as a unit member (`SystemCmd::CreateApp::join`): its
/// `links` gain the app under `name`, in the entry that creates it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UnitJoin {
    pub app: AppId,
    pub name: String,
}

/// A unit member's release in a unit's run (`UpgradeRun::targets`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunTarget {
    pub package: String,
    pub version: String,
}

impl UpgradeRun {
    /// The package and version run `self` moves `app` to: its own target in a unit's run,
    /// else the run's.
    #[must_use]
    pub fn target_of(&self, app: &str) -> (&str, &str) {
        self.targets
            .get(app)
            .map_or((self.package.as_str(), self.version.as_str()), |t| {
                (t.package.as_str(), t.version.as_str())
            })
    }
}

/// How many upgrade runs an organization remembers.
pub const UPGRADE_RUNS_KEPT: usize = 20;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub account_id: AccountId,
    pub name: String,
    pub created_at: u64,
    pub passkeys: Vec<Credential>,
    /// A name for each of the account's passkeys (its devices), by credential
    /// id: a device label.
    #[serde(default)]
    pub passkey_labels: std::collections::BTreeMap<String, String>,
    /// The account's own names for apps (aliases): alias -> app id.
    #[serde(default)]
    pub aliases: std::collections::BTreeMap<String, AppId>,
    /// When each passkey was added and last signed in, by credential id,
    /// shown to the account holder alone (`/auth/me`). Written at apply from
    /// the times the log entries carry; a passkey with no entry, or a time
    /// absent, was added or signed in before this was kept and reads as
    /// unknown. Left out when empty, so accounts from before, and the
    /// account a sign-up's passkey signs (`system::account_args`), read and
    /// write as they did.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub passkey_times: std::collections::BTreeMap<String, PasskeyTimes>,
    /// The site each passkey made on a package's frontend was registered on, by credential id
    /// `origin:..`, `deployment:..` or `package:..` (`api::AppOrigin`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub passkey_sites: std::collections::BTreeMap<String, String>,
    /// The deployment the account signed up through (`register/* { deployment }`), whose
    /// sign-up setting admitted it. The new passkey signs it with the account
    /// (`system::account_args`), so no node names another. Absent for an account that
    /// named none, and for every account made before it was kept: it works everywhere alike.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployment: Option<String>,
    /// Who holds a joint account together ([`JointRule`]); absent for a person's. Such an
    /// account has no passkey, API key or recovery code of its own, so nobody signs in to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joint: Option<JointRule>,
}

/// The members of a joint account and how many of them must approve what it does
/// ([Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JointRule {
    /// Each member, and whether they accepted; fixed for the account's life.
    pub members: BTreeMap<AccountId, bool>,
    pub threshold: u32,
    /// 32 random bytes (base64url), so the same people may hold several.
    pub salt: String,
}

impl JointRule {
    /// The id of the account with this rule. It commits to the members and the threshold, so an
    /// owner who signs a handover to it signs those too, whatever rule a copy of it carries.
    #[must_use]
    pub fn id(&self) -> AccountId {
        let members: Vec<_> = self.members.keys().collect();
        let rule = serde_json::json!([members, self.threshold, self.salt]).to_string();
        let mut buf = b"calimero.joint-account.v1".to_vec();
        buf.extend_from_slice(rule.as_bytes());
        calimero_identity::b64url(&calimero_identity::sha256(&buf))
    }

    /// Whether it has 2 to 10 members, at least two of whom must approve, and a salt.
    #[must_use]
    pub fn well_formed(&self) -> bool {
        use crate::system::joint::MEMBERS;
        let salted = calimero_identity::from_b64url(&self.salt).is_ok_and(|raw| raw.len() == 32);
        let threshold = usize::try_from(self.threshold).unwrap_or(usize::MAX);
        let most = self.members.len();
        salted && MEMBERS.contains(&most) && (*MEMBERS.start()..=most).contains(&threshold)
    }

    /// Whether every member accepted: before that the account holds and does nothing.
    #[must_use]
    pub fn accepted(&self) -> bool {
        self.members.values().all(|accepted| *accepted)
    }
}

/// What root keeps beside a joint account.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JointBook {
    pub created_by: AccountId,
    /// The actions its members are approving, expired ones dropped at the next approval.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<JointAction>,
}

/// An action of a joint account, and the consent of each member who approved it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JointAction {
    /// What the account does, as its command's consent states it.
    pub statement: crate::proof::Statement,
    /// When the approvals stop counting (Unix seconds); every member signs it.
    pub expires_at: u64,
    /// The member who asked first, whose share of the list it takes; read in root's list only.
    pub proposed_by: AccountId,
    /// Once enough members approved it: the list keeps no place for it, whatever is taken back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settled: bool,
    pub approvals: BTreeMap<AccountId, crate::proof::Consent>,
}

impl JointAction {
    /// Whether it does what `other` does, whatever the nonce.
    #[must_use]
    pub fn is_for(&self, other: &crate::proof::Statement) -> bool {
        self.statement.subject == other.subject
            && self.statement.method == other.method
            && self.statement.args == other.args
    }

    /// What marks it done (`SystemState::used_proofs`).
    ///
    /// # Errors
    /// When the nonce is not base64url.
    pub fn used(&self) -> Result<String, &'static str> {
        crate::proof::joint_used(&self.statement)
    }
}

/// What a command of a joint account carries as its consent.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JointConsent {
    pub joint: JointAction,
    /// When the command was made (Unix seconds, the proposing node's clock, logged with it),
    /// where its expiry is judged.
    pub at: u64,
}

impl Account {
    /// Whether the rule it carries is one `CreateJointAccount` takes and the one its id commits
    /// to ([`JointRule::id`]); a person's account carries none.
    #[must_use]
    pub fn rule_fits(&self) -> bool {
        (self.joint.as_ref()).is_none_or(|rule| rule.well_formed() && rule.id() == self.account_id)
    }

    /// What a tenant group keeps of a member's account: what its rules read (the passkeys,
    /// which judge a member's consent, the name and when it was made) and what its backup
    /// carries (`passkey_sites`), and who holds a joint account (`joint`), without what only
    /// root serves the account holder (passkey labels and times, aliases) or judges (the deployment it signed up through). Every account a tenant holds is this view, so its replica
    /// of root's directory is smaller and a change to those fields costs it no sync
    /// ([`tenant_sync::root_diff`](crate::system::tenant_sync::root_diff)).
    /// Design: [Cross-family flows are recorded, and fewer](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#4-cross-family-flows-are-recorded-and-fewer).
    #[must_use]
    pub fn tenant_view(&self) -> Self {
        Self {
            account_id: self.account_id.clone(),
            name: self.name.clone(),
            created_at: self.created_at,
            passkeys: self.passkeys.clone(),
            passkey_labels: std::collections::BTreeMap::new(),
            aliases: std::collections::BTreeMap::new(),
            passkey_times: std::collections::BTreeMap::new(),
            passkey_sites: self.passkey_sites.clone(),
            deployment: None,
            joint: self.joint.clone(),
        }
    }

    /// A joint account made at `at`.
    #[must_use]
    pub fn joint(account_id: AccountId, name: String, at: u64, rule: JointRule) -> Self {
        Self {
            account_id,
            name,
            created_at: at,
            passkeys: Vec::new(),
            passkey_labels: BTreeMap::new(),
            aliases: BTreeMap::new(),
            passkey_times: BTreeMap::new(),
            passkey_sites: BTreeMap::new(),
            deployment: None,
            joint: Some(rule),
        }
    }
}

/// How many security entries (`system::Accounts::activity`) an account keeps: the oldest goes first.
pub const SECURITY_KEPT: usize = 100;
/// How many sign-ins and approvals an account keeps, apart from the security entries.
pub const ROUTINE_KEPT: usize = 100;

/// The longest method or subject an [`Activity::Approval`] keeps, in
/// characters (they are names the node makes: ids and `__` methods).
pub const ACTIVITY_TEXT_CHARS: usize = 160;

/// One thing a passkey did, at `at` (Unix seconds, as the node that took
/// the ceremony read its clock).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityEntry {
    pub at: u64,
    /// The credential id of the passkey that did it.
    pub passkey: String,
    #[serde(flatten)]
    pub what: Activity,
}

/// What an [`ActivityEntry`] records.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Activity {
    /// A sign-in (a sign-up's, a recovery's finish): the package whose
    /// frontend opened the session and the registered origin, if bound.
    #[serde(rename_all = "camelCase")]
    SignIn {
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        origin: Option<String>,
    },
    /// A change the passkey approved (a step-up): the method and subject
    /// its consent states (`proof::Statement`), never its arguments.
    #[serde(rename_all = "camelCase")]
    Approval { method: String, subject: String },
    /// A passkey added to the account.
    #[serde(rename_all = "camelCase")]
    PasskeyAdded { credential_id: String },
    /// A change that waits started and may finish from `ready_at` (`ChangeWaits`).
    #[serde(rename_all = "camelCase")]
    ChangeStarted {
        change: AccountChange,
        ready_at: u64,
    },
    /// A change under way was cancelled.
    ChangeCancelled { change: AccountChange },
    /// A change took effect, after its wait or at once for a newly added passkey's removal.
    ChangeApplied { change: AccountChange },
    /// An account recovery started with the code, adding `passkey` from `ready_at`.
    #[serde(rename_all = "camelCase")]
    RecoveryStarted { ready_at: u64 },
}

/// Whether `entry` is a sign-in or an approval, not a change to the account's security.
fn is_routine(entry: &ActivityEntry) -> bool {
    matches!(
        entry.what,
        Activity::SignIn { .. } | Activity::Approval { .. }
    )
}

/// Records `entry` in an account's activity `log`, which keeps at most [`SECURITY_KEPT`]
/// security entries and [`ROUTINE_KEPT`] others: past its bound a kind drops its own oldest, so
/// sign-ins never push out a change to the account's security nor the reverse. A sign-in that
/// repeats the newest entry's passkey, app and origin only moves its time, so signing in again
/// to one app keeps the rest. An entry with no time (0) records nothing.
pub fn record_activity(log: &mut std::collections::VecDeque<ActivityEntry>, entry: ActivityEntry) {
    if entry.at == 0 {
        return;
    }
    if let Some(last) = log.back_mut() {
        if matches!(last.what, Activity::SignIn { .. })
            && last.what == entry.what
            && last.passkey == entry.passkey
        {
            last.at = last.at.max(entry.at);
            return;
        }
    }
    let routine = is_routine(&entry);
    let (kept, count) = if routine {
        (
            ROUTINE_KEPT,
            log.iter().filter(|e| is_routine(e)).count() + 1,
        )
    } else {
        (
            SECURITY_KEPT,
            log.iter().filter(|e| !is_routine(e)).count() + 1,
        )
    };
    if count > kept {
        if let Some(oldest) = log.iter().position(|e| is_routine(e) == routine) {
            let _dropped = log.remove(oldest);
        }
    }
    log.push_back(entry);
}

/// When one passkey was added and last signed in (Unix seconds, as the node
/// that took the ceremony read its clock). `None`: not known, because it
/// happened before the node kept it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasskeyTimes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_at: Option<u64>,
    /// The last sign-in with it (a sign-up, a sign-in or a recovery's
    /// finish): the log entry each already writes. Refreshes do not move it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sign_in_at: Option<u64>,
}

impl PasskeyTimes {
    /// Records a sign-in at `at` (0: unknown, nothing changes); the latest
    /// wins, whatever order sign-ins committed in.
    pub fn signed_in(&mut self, at: u64) {
        if at > 0 {
            self.last_sign_in_at = Some(self.last_sign_in_at.map_or(at, |t| t.max(at)));
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeyRecord {
    pub key_id: String,
    pub account: AccountId,
    pub label: String,
    /// `None` = every app the account can reach, within [`Self::package`] and [`Self::org`].
    #[serde(default)]
    pub apps: Option<Vec<AppId>>,
    /// A package key: every instance of this package the account reaches, those made later
    /// included, and the making of more of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// A package key's organization: only the package's instances in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<OrgId>,
    /// `None` = every method, or no method on a key with [`Self::legacy_pipelines`].
    #[serde(default)]
    pub methods: Option<Vec<String>>,
    /// The `pipelines` scope a key made on 1.0.0-rc.45 or earlier is stored with. The node
    /// runs no pipelines, so it grants nothing and stays a restriction: the key calls only its
    /// `methods` and no other route
    /// ([What is deprecated or cut over now](https://calimero-network.github.io/core/operate/compatibility/#what-is-deprecated-or-cut-over-now)).
    /// No key is made with it; it is written back wherever it is set.
    #[serde(default, rename = "pipelines", skip_serializing_if = "Option::is_none")]
    pub legacy_pipelines: Option<Vec<String>>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub allow_confirm: bool,
    pub expires_at: u64,
    /// A key that upgrades one app and does nothing else: no passkey on each
    /// upgrade, only to signed releases of one package by its pinned signer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrades: Option<UpgradeScope>,
}

impl ApiKeyRecord {
    /// Whether the key may call `method`; `*` in its methods is any.
    #[must_use]
    pub fn calls(&self, method: &str) -> bool {
        self.methods.as_ref().map_or(!self.pipeline_scoped(), |m| {
            m.iter().any(|x| x == method || x == "*")
        })
    }

    /// Whether the key's app limits go together: an organization only narrows a package, and
    /// a package is not mixed with a list of apps or an upgrade scope.
    ///
    /// # Errors
    /// They do not, so one of them would be ignored.
    pub const fn app_limits_fit(&self) -> Result<(), &'static str> {
        app_limits_fit(
            self.package.is_some(),
            self.org.is_some(),
            self.apps.is_some() || self.upgrades.is_some(),
        )
    }

    /// Whether the key carries a pipeline scope ([`Self::legacy_pipelines`]): it reaches
    /// an app's calls of its `methods` and nothing else.
    #[must_use]
    pub const fn pipeline_scoped(&self) -> bool {
        self.legacy_pipelines.is_some()
    }

    /// Whether the key is held to some methods, by `methods` or a pipeline scope: it
    /// changes no settings and installs nothing.
    #[must_use]
    pub const fn method_scoped(&self) -> bool {
        self.methods.is_some() || self.pipeline_scoped()
    }
}

/// [`ApiKeyRecord::app_limits_fit`], of the limits a key would have: whether it names a
/// `package`, an `org`, and `apps` or `upgrades`.
///
/// # Errors
/// The limits do not go together, so one of them would be ignored.
pub const fn app_limits_fit(
    package: bool,
    org: bool,
    apps_or_upgrades: bool,
) -> Result<(), &'static str> {
    match (package, org) {
        (false, true) => Err("an API key held to an organization names its app's `package`"),
        (true, _) if apps_or_upgrades => {
            Err("an API key held to a `package` takes neither `apps` nor `upgrades`")
        }
        _ => Ok(()),
    }
}

/// A confirm call approved with the passkey consent that makes an API key
/// (`POST /auth/apikeys { then }`), run before the key exists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyFollowUp {
    pub app: AppId,
    pub method: String,
    #[serde(default)]
    pub args: serde_json::Value,
}

impl KeyFollowUp {
    /// The follow-up as the key's consent and the system log state it, its
    /// arguments hashed under `salt` so a guess at them cannot be checked.
    #[must_use]
    pub fn signed(&self, salt: &[u8]) -> SignedFollowUp {
        let mut bytes = salt.to_vec();
        bytes.extend_from_slice(self.args_bytes().as_bytes());
        SignedFollowUp {
            app: self.app.clone(),
            method: self.method.clone(),
            args_hash: hex::encode(calimero_identity::sha256(&bytes)),
        }
    }

    /// The arguments with every object's keys sorted by UTF-8 bytes, in compact
    /// `serde_json` output (numbers as parsed, not as sent): one
    /// form for equal arguments, another for any two that differ.
    fn args_bytes(&self) -> String {
        fn sorted(v: &serde_json::Value) -> serde_json::Value {
            match v {
                serde_json::Value::Object(fields) => {
                    let mut keys: Vec<&String> = fields.keys().collect();
                    keys.sort();
                    serde_json::Value::Object(
                        keys.into_iter()
                            .map(|k| (k.clone(), sorted(&fields[k])))
                            .collect(),
                    )
                }
                serde_json::Value::Array(items) => {
                    serde_json::Value::Array(items.iter().map(sorted).collect())
                }
                other => other.clone(),
            }
        }
        sorted(&self.args).to_string()
    }
}

/// A follow-up with its arguments only by a salted hash (hex SHA-256 of the
/// salt, then `KeyFollowUp::args_bytes`): the system log reaches nodes
/// the app's organization never approved, so it holds none of an app's data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignedFollowUp {
    pub app: AppId,
    pub method: String,
    pub args_hash: String,
}

/// A step-up a sign-in's passkey approves with it (`then` in `session / __sign_in`), logged
/// as its own command carrying the sign-in's consent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SignInFollowUp {
    /// `SetOutboundApproval` of exactly `prefixes` on `org`; `new_org` names the organization
    /// the sign-in creates under that id.
    #[serde(rename_all = "camelCase")]
    ApproveOutbound {
        #[serde(default)]
        org: OrgId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_org: Option<String>,
        package: String,
        prefixes: Vec<String>,
        #[serde(default)]
        replace: bool,
    },
}

/// What an upgrade key ([`ApiKeyRecord::upgrades`]) may do: upgrade `app`
/// to a release of `package` signed by `signer`, proving each upgrade with
/// the Ed25519 key its secret stands for (`proof::api_key_public`), so a
/// node that saw only the log cannot forge one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpgradeScope {
    pub app: AppId,
    pub package: String,
    /// The package's pinned signer (`did:key`) when the key was made.
    pub signer: String,
    /// The key's public half, hex.
    pub proof_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshRecord {
    pub account: AccountId,
    pub session: String,
    pub expires_at: u64,
    /// The passkey the session was opened with.
    #[serde(default)]
    pub passkey: Option<String>,
    /// The package whose frontend opened the session, which binds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// The registered origin that opened it (`SessionClaims::origin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// That origin's registration (`SessionClaims::registration`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub registration: String,
    /// The token's public key (`proof::refresh_key`, hex), which signs its
    /// exchange (`UseRefresh`). Empty in records from before: those are not
    /// exchanged, and their holders sign in again.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// When the session was opened (Unix seconds), carried by every exchange
    /// of its token (`UseRefresh`). 0: opened before this was kept, unknown.
    /// Left out when 0, so the records from before, and the record a
    /// sign-up's passkey signs (`system::account_args`), read and write as
    /// they did.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub opened_at: u64,
    /// The holder key the session is bound to (base64url, an uncompressed P-256 point,
    /// [`crate::proof::check_holder_key`]): its private half is a browser's non-extractable
    /// WebCrypto key, and every use of the token carries its signature
    /// ([`crate::proof::verify_refresh_holder`]), so the token alone, copied off the device,
    /// refreshes nothing. Stated in the sign-in's challenge, so the passkey signs the
    /// binding, and carried unchanged by every exchange. Such a token lives
    /// [`HOLDER_REFRESH_TTL_SECS`] rather than [`REFRESH_TTL_SECS`]. Left out when `None`, so
    /// records without one read, write and are signed as they were.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    /// The packages this session may open in the same browser without asking the passkey again
    /// (`OpenAppSession`), as the passkey that opened it approved them. An exchange may drop
    /// some, never add one; a session opened this way has none. Left out when empty, so records
    /// without any read, write and are signed as they were.
    /// Spec: [Sessions that open other apps](https://calimero-network.github.io/core/protocol/identities/#sessions-that-open-other-apps)
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub opens: std::collections::BTreeSet<String>,
}

/// A holder's proof that it uses a refresh token: `signature` (base64url, the 64-byte `r ‖ s`
/// of ECDSA P-256 with SHA-256) by the session's holder key ([`RefreshRecord::holder`]) over
/// [`crate::proof::refresh_holder_message`] of the token's hash and `at` (Unix seconds). A
/// refresh carries it, and so does the `RefreshReused` a reused token logs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HolderProof {
    pub at: u64,
    pub signature: String,
}

/// How long a refresh token lives (seconds) when no holder key binds it: 30 days.
pub const REFRESH_TTL_SECS: u64 = 30 * 24 * 60 * 60;

/// How long a refresh token bound to a holder key lives (seconds): 7 days. Only a browser
/// binds one, so this is a browser session's lifetime: a device that stays away a week
/// signs in again.
pub const HOLDER_REFRESH_TTL_SECS: u64 = 7 * 24 * 60 * 60;

impl RefreshRecord {
    /// How long a token of this record lives: [`HOLDER_REFRESH_TTL_SECS`] when a holder key
    /// binds it, else [`REFRESH_TTL_SECS`].
    #[must_use]
    pub const fn ttl(&self) -> u64 {
        refresh_ttl(self.holder.is_some())
    }

    /// When the token was issued: its expiry less its lifetime.
    #[must_use]
    pub const fn issued_at(&self) -> u64 {
        self.expires_at.saturating_sub(self.ttl())
    }
}

/// A refresh token's lifetime, by whether a holder key binds it ([`RefreshRecord::ttl`]).
#[must_use]
pub const fn refresh_ttl(held: bool) -> u64 {
    if held {
        HOLDER_REFRESH_TTL_SECS
    } else {
        REFRESH_TTL_SECS
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrgRole {
    Guest,
    Member,
    Admin,
    Owner,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TeamJoin {
    /// Open: everyone who reaches the parent team (or,
    /// at the top, the organization) is a member too, unless an admin denied
    /// them `caps::JOIN_OPEN_TEAMS`.
    Everyone,
    /// Restricted: explicit members only.
    Invite,
}

/// What a member may do beyond their role: v1's `MemberCapabilities` bits, at
/// the same values. A team's lead and an organization admin hold them all.
pub mod caps {
    pub const CREATE_APP: u32 = 1 << 0;
    pub const INVITE_MEMBERS: u32 = 1 << 1;
    /// Inherited into open teams; denying it keeps a member out of them.
    pub const JOIN_OPEN_TEAMS: u32 = 1 << 2;
    pub const MANAGE_MEMBERS: u32 = 1 << 3;
    pub const MANAGE_PACKAGE: u32 = 1 << 4;
    /// The capability's name before the glossary's: the same bit.
    #[deprecated(note = "renamed MANAGE_PACKAGE")]
    pub const MANAGE_APPLICATION: u32 = MANAGE_PACKAGE;
    /// Create a top-level team without being an admin.
    pub const CREATE_TEAM: u32 = 1 << 5;
    /// Delete a team (and what it holds) without being an admin.
    pub const DELETE_TEAM: u32 = 1 << 6;
    pub const MANAGE_VISIBILITY: u32 = 1 << 7;
    pub const MANAGE_METADATA: u32 = 1 << 8;
    /// Approve (or withdraw) the mero-tee releases that may hold the
    /// organization's apps, held organization-wide only. Bit 10, not 9: v1's
    /// `MemberCapabilities` spends 9 on `CAN_AUTHOR_ON_BEHALF`, so a client
    /// that sends v1's `ALL` does not hand out release approvals with it.
    pub const APPROVE_RELEASES: u32 = 1 << 10;
    /// Create a restricted team below a team one writes (a private channel
    /// under an app's team) without leading it; the creator leads the new
    /// team. On by default in an app team (its default capabilities).
    pub const CREATE_CHILD_TEAM: u32 = 1 << 11;
    /// Every capability there is (bit 9 is v1's, never handed out).
    pub const DEFINED: u32 = ((1 << 9) - 1) | APPROVE_RELEASES | CREATE_CHILD_TEAM;
    /// What a member holds unless an admin says otherwise.
    pub const DEFAULT: u32 = JOIN_OPEN_TEAMS;
}

const _: () = assert!(caps::MANAGE_PACKAGE == 1 << 4);

/// A member's standing in one team (a direct row).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TeamRole {
    /// Manages the team and the teams below it.
    Lead,
    Member,
    /// Reads, never writes, the team's apps.
    ReadOnly,
}

fn default_caps() -> u32 {
    caps::DEFAULT
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Team {
    pub team_id: TeamId,
    pub name: String,
    #[serde(default)]
    pub parent: Option<TeamId>,
    pub join: TeamJoin,
    /// account -> is lead
    #[serde(default)]
    pub members: std::collections::BTreeMap<AccountId, bool>,
    /// Members whose row is read-only: they write none
    /// of the team's apps. Only a direct row counts.
    #[serde(default)]
    pub read_only: std::collections::BTreeSet<AccountId>,
    /// Capabilities per direct row ([`caps`]).
    #[serde(default)]
    pub capabilities: std::collections::BTreeMap<AccountId, u32>,
    /// What the app stores about the team (a folder's name and colour).
    #[serde(default)]
    pub metadata: serde_json::Value,
    /// Members a manager removed: they do not come back by inheritance, only
    /// when someone adds them again.
    #[serde(default)]
    pub removed: std::collections::BTreeSet<AccountId>,
    /// Capabilities ([`caps`]) everyone in the team holds there on top of
    /// their organization-wide ones, unless their row sets its own: "members
    /// may invite others to this app". Absent in teams from before, and left
    /// out when unset, so such a team reads and writes as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_capabilities: Option<u32>,
}

impl Team {
    /// The package this team is the app team of: `metadata.app.package` on a
    /// top-level team ([`Org::app_team`]). One per package per organization.
    #[must_use]
    pub fn app_package(&self) -> Option<&str> {
        if self.parent.is_some() {
            return None;
        }
        self.metadata
            .get("app")
            .and_then(|a| a.get("package"))
            .and_then(serde_json::Value::as_str)
    }

    /// Cut every roster to the accounts in `keep`.
    fn keep_only(&mut self, keep: &std::collections::BTreeSet<&str>) {
        self.members.retain(|a, _| keep.contains(a.as_str()));
        self.read_only.retain(|a| keep.contains(a.as_str()));
        self.capabilities.retain(|a, _| keep.contains(a.as_str()));
        self.removed.retain(|a| keep.contains(a.as_str()));
    }
}

/// How an organization holds its apps, derived from its app teams
/// ([`Team::app_package`]), never stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrgMode {
    /// No app team: its apps use organization access, as every organization
    /// made before app teams does. Behaves as standalone.
    Legacy,
    /// Every app team is open: everyone in the organization has its apps.
    Standalone,
    /// Some app team is closed: each app lists who is in it, and members see
    /// only the people of the apps they are in.
    Shared,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Org {
    pub org_id: OrgId,
    pub name: String,
    pub members: std::collections::BTreeMap<AccountId, OrgRole>,
    pub teams: std::collections::BTreeMap<TeamId, Team>,
    /// Capabilities a member holds unless set for them.
    #[serde(default = "default_caps")]
    pub default_capabilities: u32,
    #[serde(default)]
    pub capabilities: std::collections::BTreeMap<AccountId, u32>,
    /// mero-tee releases the owner approved to hold this organization's apps
    /// (the release the org was created on, then each one the owner approves).
    /// A node on any other release is sent none of their data.
    #[serde(default)]
    pub approved_releases: std::collections::BTreeSet<String>,
    /// Outbound URL prefixes the owner approved, by package signer (`did:key`):
    /// an app's run reaches only a prefix its manifest declares and this holds.
    #[serde(default)]
    pub outbound_approvals: std::collections::BTreeMap<String, OutboundApproval>,
    /// The organization's own metadata, for its apps
    /// and frontends to read: a name's display form, a logo, settings.
    #[serde(default)]
    pub metadata: serde_json::Value,
    /// Per-member metadata: a display name, a role
    /// title. Set by the member, or by an admin.
    #[serde(default)]
    pub member_metadata: std::collections::BTreeMap<AccountId, serde_json::Value>,
    /// Organization-wide upgrade runs, the newest [`UPGRADE_RUNS_KEPT`].
    #[serde(default)]
    pub upgrade_runs: std::collections::BTreeMap<String, UpgradeRun>,
    /// The organization's recovery key and any recovery under way
    /// ([Organization recovery](https://calimero-network.github.io/core/protocol/organizations/#recovery)); absent for an organization that never
    /// set one, as every organization written before this field was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<OrgRecovery>,
    /// Members who get every app added to the organization from now on: each
    /// app team made after (`ScopeApps`, `MoveApp`, a team marked as one)
    /// gives them a plain row, whoever else it names. Set by an admin's
    /// invite ([`Invite::all_apps`]) or later by an admin
    /// (`SystemCmd::SetAllApps`); gone with their membership. Left out when
    /// empty, so an organization from before writes as it did.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub all_apps: std::collections::BTreeSet<AccountId>,
    /// Made for one account to hold its instances (`CreateOrg { personal }`):
    /// an instance created without naming an organization goes to its
    /// owner's personal organization, made the first time. An account owns
    /// at most one, and it does not count against `maxOrgsPerAccount`. It is
    /// an organization like any other otherwise (its owner may invite
    /// people). Left out when false, so an organization from before writes
    /// as it did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub personal: bool,
    /// Whether its instances may take guests ([`crate::system::SystemState::guest_reaches`]):
    /// the organization's switch, beside each release's (`PackageVersion::guests`); the
    /// stricter wins. Set by its owner or an admin (`SystemCmd::SetOrgSettings`). Left out
    /// when `true` (the default), so an organization from before writes as it did.
    #[serde(default = "allowed", skip_serializing_if = "is_allowed")]
    pub allow_guests: bool,
    /// Whether its instances' public links admit visitors
    /// ([`Access::admitting_link`]); off, creating one is refused
    /// and existing ones admit nobody. Set like [`Self::allow_guests`]; left out when
    /// `true` (the default).
    #[serde(default = "allowed", skip_serializing_if = "is_allowed")]
    pub allow_public_links: bool,
    /// Whether other websites may frame its instances' pages: the organization's switch,
    /// beside each release's marked pages and each instance's named websites
    /// ([`AppRecord::embed_sites`]); off, every page is served with
    /// `frame-ancestors 'self'` from the next request. Set like [`Self::allow_guests`];
    /// left out when `true` (the default), so an organization from before reads as on
    /// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
    #[serde(default = "allowed", skip_serializing_if = "is_allowed")]
    pub allow_embedding: bool,
    /// Egress off for every app of it: no outbound request leaves the cluster for any of
    /// them, whatever their releases declare, and over every outbound approval, which it
    /// also refuses to add (`SystemCmd::SetEgress`; `calimero_outbound::EGRESS_OFF`). The
    /// owner's hard guarantee that the apps' code cannot send its data out. Set by its
    /// owner or an admin; on again only through the consent page. Left out
    /// when `false` (egress on, the default), so an organization from before writes as it
    /// did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub egress_off: bool,
    /// The update policy of every app of it that sets none of its own
    /// (`SystemCmd::SetUpgradePolicy` without an app); absent, [`UpgradePolicy::default`]:
    /// nothing updates on its own and one owner's or admin's approval applies an update.
    /// Left out when absent, so an organization from before writes as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_policy: Option<UpgradePolicy>,
    /// An app's own update policy, by app, over [`Self::upgrade_policy`]
    /// (`SystemCmd::SetUpgradePolicy` naming the app). Kept by the organization, so an app
    /// moved out leaves it behind (`MoveApp` drops it): the new organization's owner and
    /// admins decide. Left out when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub app_upgrade_policies: BTreeMap<AppId, UpgradePolicy>,
    /// First approvals of red updates whose policy asks for a second approver
    /// (`SystemCmd::ApproveUpgrade`), by the app approved: one each, replaced by a newer
    /// one, and dead once its apps run their targets or it is older than
    /// [`MAX_APPROVAL_AGE_SECS`]. Left out when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_upgrades: BTreeMap<AppId, PendingApproval>,
    /// In root's mirror alone: the moves that wait in the organization, by id, and their apps
    /// ([`crate::system::WaitingMove`]). Root deletes neither side of a move it names.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub arriving: BTreeMap<String, AppId>,
}

/// The shortest hold an update policy names ([`UpgradePolicy::hold_hours`]): Calimero's
/// minimum, so a bad release can be pulled before it applies anywhere on its own.
pub const MIN_HOLD_HOURS: u32 = 24;
/// The longest hold an update policy names: a week.
pub const MAX_HOLD_HOURS: u32 = 168;
/// How long a first approval ([`PendingApproval`]) waits for its second, judged at the
/// time the upgrade it would let through carries: a week.
pub const MAX_APPROVAL_AGE_SECS: u64 = 7 * 24 * 3600;
/// The most reasons an update's class lists ([`UpgradeClass::reasons`]).
pub const MAX_CLASS_REASONS: usize = 64;

/// How an organization's owner and admins let an app's updates apply
/// (`SystemCmd::SetUpgradePolicy`), for one app or every app of the organization. Every
/// field may be left out (its default); an unknown one is refused.
///
/// `second_approver` asks for a second owner's or admin's approval of a red update;
/// `auto_apply` and `hold_hours` let a green one apply on its own after its hold, with a
/// restore point (`node::auto_updates`, `SystemState::auto_update_gate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpgradePolicy {
    /// Which updates apply on their own after the hold ([`AutoApply`]): none by default.
    #[serde(default)]
    pub auto_apply: AutoApply,
    /// How long a green update waits before it applies on its own, in hours:
    /// [`MIN_HOLD_HOURS`] to [`MAX_HOLD_HOURS`], 24 by default.
    #[serde(default = "default_hold_hours")]
    pub hold_hours: u32,
    /// A red update (or one no class was recorded for) needs two distinct owners or admins:
    /// the first logs a [`PendingApproval`], the second applies it. Off by default.
    #[serde(default)]
    pub second_approver: bool,
}

/// Which updates an update policy lets apply on their own, after its hold
/// ([`UpgradePolicy::auto_apply`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AutoApply {
    /// None: every update waits for an owner's or admin's approval. The default: nothing
    /// updates by default.
    #[default]
    Never,
    /// A green update (the same signer and state version, no new destination, no new way to
    /// act as the person) of an app whose unit has no destinations before or after it (no
    /// `outbound` prefix or secret host, members counted: no data leaves Calimero).
    NoDestinations,
}

const fn default_hold_hours() -> u32 {
    MIN_HOLD_HOURS
}

impl Default for UpgradePolicy {
    fn default() -> Self {
        Self {
            auto_apply: AutoApply::Never,
            hold_hours: default_hold_hours(),
            second_approver: false,
        }
    }
}

impl UpgradePolicy {
    /// `Err` with the apply error when `hold_hours` is outside
    /// [`MIN_HOLD_HOURS`]..=[`MAX_HOLD_HOURS`].
    pub fn check(&self) -> Result<(), crate::system::Rejection> {
        if (MIN_HOLD_HOURS..=MAX_HOLD_HOURS).contains(&self.hold_hours) {
            Ok(())
        } else {
            Err(crate::system::BAD_UPGRADE_POLICY)
        }
    }
}

/// What the classifier (`calimero_bundle::update::classify`) said of an update, as the
/// log keeps it: green, or red with every reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpgradeClass {
    pub class: calimero_bundle::update::Class,
    /// Every rule that makes it red; empty when green. At most [`MAX_CLASS_REASONS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<calimero_bundle::update::Reason>,
}

impl UpgradeClass {
    /// Whether it is green.
    #[must_use]
    pub fn is_green(&self) -> bool {
        self.class == calimero_bundle::update::Class::Green
    }
}

/// The first of the two approvals a red update needs where its policy asks for a second
/// approver (`SystemCmd::ApproveUpgrade`): the app to `package`@`version`, and for a unit
/// each member to its own target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingApproval {
    pub package: String,
    pub version: String,
    /// A unit's upgrade: each member it moves, by app, to its own release. Empty for the
    /// app alone.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub targets: BTreeMap<AppId, RunTarget>,
    /// The owner or admin who approved first.
    pub by: AccountId,
    /// When (Unix seconds, the approving node's clock, logged with it).
    pub at: u64,
    /// The class the approver was shown.
    pub class: UpgradeClass,
}

impl PendingApproval {
    /// Whether it lets `app` move to `package`@`version`: the approved app itself, or a
    /// member of its unit to the member's own target.
    #[must_use]
    pub fn covers(&self, approved: &str, app: &str, package: &str, version: &str) -> bool {
        if approved == app {
            return self.package == package && self.version == version;
        }
        self.targets
            .get(app)
            .is_some_and(|t| t.package == package && t.version == version)
    }

    /// Whether it may still let an upgrade logged at `at` through.
    #[must_use]
    pub const fn fresh_at(&self, at: u64) -> bool {
        at <= self.at.saturating_add(MAX_APPROVAL_AGE_SECS)
    }
}

/// [`Org::allow_guests`]' default.
const fn allowed() -> bool {
    true
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
const fn is_allowed(b: &bool) -> bool {
    *b
}

/// A public link a `CreatePublicLink` makes ([`crate::system::SystemCmd::CreatePublicLink`]):
/// its instance and terms. Applied, it is a [`LinkGrant`] in the instance's grant list:
/// whoever holds its token calls the instance's `#[app::public]` methods as an anonymous
/// visitor (`Caller::Visitor`), whatever its other grants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublicLink {
    pub app: AppId,
    /// A name its managers know it by (at most `MAX_PUBLIC_LINK_LABEL_CHARS`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// When it stops admitting visitors (Unix seconds); none: until revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Calls one visitor may make through it a minute, counted on each node
    /// (`api::VisitorLimits`).
    pub rate_per_minute: u32,
    /// The largest byte body one visitor's call may carry through it; 0 (absent): none
    /// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
    /// A link that sets it uses `visitorBodies`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_body_bytes: u64,
    /// Who made it: the command's actor, set where it applies.
    #[serde(default)]
    pub created_by: AccountId,
    /// When it was made (Unix seconds, the creating node's clock).
    #[serde(default)]
    pub created_at: u64,
}

/// An instance invite ([`crate::system::SystemCmd::CreateAppInvite`]): whoever redeems it
/// is named on the instance (a [`Grant::Account`]: a guest, or a named member when they are
/// a member of its organization), never added to its organization. Kept under the token's
/// Ed25519 public key, as an organization invite.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppInvite {
    pub app: AppId,
    pub expires_at: u64,
    pub uses_left: u32,
    /// Who made it: the command's actor, set where it applies.
    #[serde(default)]
    pub created_by: AccountId,
    /// When it was made (Unix seconds, the creating node's clock).
    #[serde(default)]
    pub created_at: u64,
    /// The scope the grant it makes carries ([`Grant::Account`]'s `scope`): opaque to the
    /// platform, at most [`MAX_GRANT_SCOPE_BYTES`]. Left out when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<serde_json::Value>,
}

/// An organization's recovery key: whoever holds its seed can hand the
/// organization to an account, [`RECOVERY_DELAY_SECS`] after starting, unless
/// the owner cancels first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgRecovery {
    /// The key's Ed25519 public half, base64url
    /// ([`calimero_identity::recovery`]).
    pub public_key: String,
    /// When the owner set it (the setting command's time, Unix seconds).
    pub set_at: u64,
    /// A recovery under way.
    #[serde(default)]
    pub pending: Option<PendingRecovery>,
}

/// A recovery started with the seed, not finished or cancelled yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRecovery {
    /// The account the organization goes to.
    pub account: AccountId,
    /// When it started (Unix seconds).
    pub started_at: u64,
    /// The earliest time it may finish.
    pub ready_at: u64,
}

/// How long a started recovery, an organization's or an account's, waits
/// before it may finish: the owner's time to notice and cancel (72 hours).
pub const RECOVERY_DELAY_SECS: u64 = 72 * 60 * 60;

/// An account recovery started with the account's recovery code, not
/// finished or cancelled yet ([Account recovery](https://calimero-network.github.io/core/protocol/identities/#account-recovery)): the passkey
/// it adds, [`RECOVERY_DELAY_SECS`] after the start (the same delay as an
/// organization's), unless one of the account's passkeys cancels first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAccountRecovery {
    /// The new passkey, registered at the start.
    pub credential: Credential,
    /// When it started (the start command's time, Unix seconds).
    pub started_at: u64,
    /// The earliest time it may finish.
    pub ready_at: u64,
}

impl PendingAccountRecovery {
    /// What the start answers and `/auth/me` shows: never the credential's public key.
    #[must_use]
    pub fn view(&self, account: &str) -> AccountRecoveryPending {
        AccountRecoveryPending {
            account_id: account.to_owned(),
            credential_id: self.credential.id.clone(),
            started_at: self.started_at,
            ready_at: self.ready_at,
        }
    }
}

/// An account recovery under way: the passkey it would add, when it started and when it may
/// finish (Unix seconds).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRecoveryPending {
    pub account_id: AccountId,
    pub credential_id: String,
    pub started_at: u64,
    pub ready_at: u64,
}

/// A change to an account that waits ([`ACCOUNT_CHANGE_DELAY_SECS`]): what a cancel or a finish
/// names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum AccountChange {
    /// Removing one passkey.
    #[serde(rename_all = "camelCase")]
    RemovePasskey { credential_id: String },
    /// Replacing or removing the recovery code.
    RecoveryCode,
}

/// A change of an account under way, as `/auth/me` answers it, with the times its entries carry
/// ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingChange {
    pub change: AccountChange,
    /// The credential id of the passkey whose consent started it.
    pub by: String,
    pub started_at: u64,
    pub ready_at: u64,
    /// A code replacement's public key; none for a removal and for a passkey's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_key: Option<String>,
}

/// The most bytes of JSON one metadata value holds (org, member, team, app).
pub const MAX_METADATA_BYTES: usize = 16 * 1024;

/// What an owner approved for one publisher's apps to call out to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundApproval {
    /// The approved URL prefixes.
    pub prefixes: Vec<String>,
    /// Every prefix the owner was shown, approved or not: one declared later
    /// reads as awaiting approval, one left out as not approved.
    pub reviewed: Vec<String>,
}

impl Org {
    /// A digest of the organization's member ids: SHA-256 over each id, length-prefixed, in
    /// order, hex. Two copies with the same members have the same digest, so root can tell
    /// its mirror holds every member a tenant does without either sending them
    /// (`Node::unbind_if_spent`).
    #[must_use]
    pub fn members_digest(&self) -> String {
        let mut input = Vec::new();
        for id in self.members.keys() {
            input.extend_from_slice(&(id.len() as u64).to_be_bytes());
            input.extend_from_slice(id.as_bytes());
        }
        hex::encode(calimero_identity::sha256(&input))
    }

    /// The part of this organization that judges `accounts`' standing in it:
    /// their roles and organization-wide capabilities ([`Self::role`],
    /// [`Self::org_caps`]), the default capabilities, and nothing else — no
    /// teams, metadata, approvals or policies. A governance command that
    /// applies on the root group carries this, read at propose from the
    /// organization's tenant group (where its membership lives once the control
    /// plane is sharded), so `apply` judges the actor against it rather than
    /// root's copy; projecting only the accounts judged keeps the entry small
    /// whatever the organization's size
    /// ([design note](https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md)).
    #[must_use]
    pub fn standing_of<'a>(&self, accounts: impl IntoIterator<Item = &'a str>) -> Self {
        let accounts: std::collections::BTreeSet<&str> = accounts.into_iter().collect();
        Self {
            org_id: self.org_id.clone(),
            name: String::new(),
            members: self
                .members
                .iter()
                .filter(|(a, _)| accounts.contains(a.as_str()))
                .map(|(a, r)| (a.clone(), *r))
                .collect(),
            teams: BTreeMap::new(),
            default_capabilities: self.default_capabilities,
            capabilities: self
                .capabilities
                .iter()
                .filter(|(a, _)| accounts.contains(a.as_str()))
                .map(|(a, c)| (a.clone(), *c))
                .collect(),
            approved_releases: std::collections::BTreeSet::new(),
            outbound_approvals: BTreeMap::new(),
            metadata: serde_json::Value::Null,
            member_metadata: BTreeMap::new(),
            upgrade_runs: BTreeMap::new(),
            recovery: None,
            all_apps: std::collections::BTreeSet::new(),
            personal: self.personal,
            allow_guests: self.allow_guests,
            allow_public_links: self.allow_public_links,
            allow_embedding: self.allow_embedding,
            egress_off: false,
            upgrade_policy: None,
            app_upgrade_policies: BTreeMap::new(),
            pending_upgrades: BTreeMap::new(),
            arriving: BTreeMap::new(),
        }
    }

    /// This organization as `accounts` see it: every field as it stands, but each roster
    /// (members, capabilities, member metadata, the all-apps list, and each team's members,
    /// read-only rows, capabilities and removals) cut to those accounts. Every check that
    /// judges one of them (a role, a team, an app team, the organization's mode) answers on
    /// this as on the whole record, and the answer of `internal/org-read` stays the size of
    /// the accounts asked about, not of the organization
    /// ([design](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
    #[must_use]
    pub fn as_seen_by<'a>(&self, accounts: impl IntoIterator<Item = &'a str>) -> Self {
        let keep: std::collections::BTreeSet<&str> = accounts.into_iter().collect();
        let mut seen = self.clone();
        seen.members.retain(|a, _| keep.contains(a.as_str()));
        seen.capabilities.retain(|a, _| keep.contains(a.as_str()));
        seen.member_metadata
            .retain(|a, _| keep.contains(a.as_str()));
        seen.all_apps.retain(|a| keep.contains(a.as_str()));
        for t in seen.teams.values_mut() {
            t.keep_only(&keep);
        }
        seen
    }

    /// [`Self::standing_of`] `account`, with `teams` and the teams above them as it sees them:
    /// what judges whether an app's owner is still in the app's team ([`Self::in_team`]).
    #[must_use]
    pub fn standing_on<'a>(&self, account: &str, teams: impl IntoIterator<Item = &'a str>) -> Self {
        let mut seen = self.standing_of([account]);
        let keep = std::collections::BTreeSet::from([account]);
        for team in teams {
            let mut at = Some(team);
            while let Some((id, t)) = at.and_then(|id| self.teams.get_key_value(id)) {
                let mut cut = t.clone();
                cut.keep_only(&keep);
                if seen.teams.insert(id.clone(), cut).is_some() {
                    break;
                }
                at = t.parent.as_deref();
            }
        }
        seen
    }

    #[must_use]
    pub fn role(&self, account: &str) -> Option<OrgRole> {
        self.members.get(account).copied()
    }

    /// Whether `account` is a member of `team`: a direct row, or, for an
    /// open team, a member of its parent (the organization at the top) who
    /// holds [`caps::JOIN_OPEN_TEAMS`] there.
    #[must_use]
    pub fn in_team(&self, account: &str, team: &str) -> bool {
        self.in_team_at(account, team, 0)
    }

    fn in_team_at(&self, account: &str, team: &str, depth: usize) -> bool {
        if self.role(account).is_none() || depth > 32 {
            return false;
        }
        let Some(t) = self.teams.get(team) else {
            return false;
        };
        if t.members.contains_key(account) {
            return true;
        }
        if t.join != TeamJoin::Everyone || t.removed.contains(account) {
            return false;
        }
        match &t.parent {
            Some(p) => {
                // The team's default counts only for those in it, which the
                // recursion below requires anyway.
                let parent_caps = self.teams.get(p).map_or_else(
                    || self.org_caps(account),
                    |pt| self.row_caps(pt, account, true),
                );
                parent_caps & caps::JOIN_OPEN_TEAMS != 0 && self.in_team_at(account, p, depth + 1)
            }
            // Where apps have app teams a guest has only the apps of the
            // teams they are in: open teams are not theirs by inheritance.
            None => !self.app_only(account) && self.org_caps(account) & caps::JOIN_OPEN_TEAMS != 0,
        }
    }

    /// What `account` holds in `t`: their row's own capabilities, else their
    /// organization-wide ones with the team's default on top when they are in
    /// it (`in_team`).
    fn row_caps(&self, t: &Team, account: &str, in_team: bool) -> u32 {
        if let Some(c) = t.capabilities.get(account) {
            return *c;
        }
        let default = if in_team {
            t.default_capabilities.unwrap_or(0)
        } else {
            0
        };
        self.org_caps(account) | default
    }

    /// The capabilities `account`'s row in `team` holds, or would hold
    /// without one ([`Self::may`] below a lead).
    #[must_use]
    pub fn team_caps(&self, account: &str, team: &str) -> u32 {
        self.teams.get(team).map_or_else(
            || self.org_caps(account),
            |t| self.row_caps(t, account, self.in_team(account, team)),
        )
    }

    /// `account`'s direct row in `team`, if any.
    #[must_use]
    pub fn team_role(&self, account: &str, team: &str) -> Option<TeamRole> {
        let t = self.teams.get(team)?;
        let lead = *t.members.get(account)?;
        Some(if lead {
            TeamRole::Lead
        } else if t.read_only.contains(account) {
            TeamRole::ReadOnly
        } else {
            TeamRole::Member
        })
    }

    /// Whether `account` may write `team`'s apps: a member whose direct row
    /// there is not read-only.
    #[must_use]
    pub fn writes_team(&self, account: &str, team: &str) -> bool {
        self.in_team(account, team) && self.team_role(account, team) != Some(TeamRole::ReadOnly)
    }

    /// Whether `account`, who reaches this organization's `app`, may not write it: they come only
    /// through teams they do not write. A name, or the whole organization, writes.
    #[must_use]
    pub fn only_reads(&self, account: &str, app: &AppRecord) -> bool {
        let teams = app.access.teams();
        !(teams.is_empty()
            || account == app.owner
            || app.access.org_wide()
            || app.access.names(account))
            && teams.iter().all(|t| !self.writes_team(account, t))
    }

    /// Whether `account` sees `team` at all (its name, members, metadata): a
    /// member, or someone who manages it. A restricted team is invisible to
    /// everyone else, and so is everything under it they do not reach.
    #[must_use]
    pub fn sees_team(&self, account: &str, team: &str) -> bool {
        self.in_team(account, team) || self.manages_team(account, team)
    }

    /// The organization-wide capabilities of `account` ([`caps`]).
    #[must_use]
    pub fn org_caps(&self, account: &str) -> u32 {
        if self.role(account).is_some_and(|r| r >= OrgRole::Admin) {
            return u32::MAX;
        }
        self.capabilities
            .get(account)
            .copied()
            .unwrap_or(self.default_capabilities)
    }

    /// Whether `bits` name only defined capabilities ([`caps::DEFINED`]).
    #[must_use]
    pub const fn defined_caps(bits: u32) -> bool {
        bits & !caps::DEFINED == 0
    }

    /// Whether `account` may hand out `bits`: admins any, others only bits
    /// they hold organization-wide.
    #[must_use]
    pub fn may_grant(&self, account: &str, bits: u32) -> bool {
        bits & !self.org_caps(account) == 0
    }

    /// Whether `account` holds `cap` for `team` (a team they manage, or their
    /// row's capabilities there, else the team's default while they are in it
    /// on top of their organization-wide ones), or organization-wide when
    /// `team` is `None`.
    #[must_use]
    pub fn may(&self, account: &str, team: Option<&str>, cap: u32) -> bool {
        match team {
            Some(t) if self.manages_team(account, t) => true,
            Some(t) => self.team_caps(account, t) & cap != 0,
            None => self.org_caps(account) & cap != 0,
        }
    }

    /// Whether `account` is a guest of an organization whose apps have app
    /// teams: they reach only the apps of the teams they have a row in (no
    /// organization-access app, no open top-level team). In a legacy
    /// organization, the organization is its one app, and a guest reaches its
    /// organization-access apps as before.
    #[must_use]
    pub fn app_only(&self, account: &str) -> bool {
        self.role(account) == Some(OrgRole::Guest) && self.mode() != OrgMode::Legacy
    }

    /// The members who get every app added from now on ([`Org::all_apps`]),
    /// as long as they are members.
    #[must_use]
    pub fn all_apps_members(&self) -> Vec<AccountId> {
        self.all_apps
            .iter()
            .filter(|a| self.members.contains_key(*a))
            .cloned()
            .collect()
    }

    /// The app team of `package` here, if it has one.
    #[must_use]
    pub fn app_team(&self, package: &str) -> Option<&Team> {
        self.teams
            .values()
            .find(|t| t.app_package() == Some(package))
    }

    /// The package whose app team `team` is or sits below (the
    /// [`Team::app_package`] of its top-level ancestor), and whether `team`
    /// is that app team itself; `None` for an unknown team or one under a
    /// top-level team that is no app team.
    #[must_use]
    pub fn package_of_team<'a>(&'a self, team: &'a str) -> Option<(&'a str, bool)> {
        let mut id = team;
        // Parents never form a cycle; the bound only keeps a broken state
        // from looping.
        for _ in 0..=self.teams.len() {
            let t = self.teams.get(id)?;
            match t.parent.as_deref() {
                Some(parent) => id = parent,
                None => return t.app_package().map(|p| (p, id == team)),
            }
        }
        None
    }

    /// The organization's mode, from its app teams.
    #[must_use]
    pub fn mode(&self) -> OrgMode {
        let mut apps = self.teams.values().filter(|t| t.app_package().is_some());
        let Some(first) = apps.next() else {
            return OrgMode::Legacy;
        };
        if std::iter::once(first)
            .chain(apps)
            .any(|t| t.join == TeamJoin::Invite)
        {
            OrgMode::Shared
        } else {
            OrgMode::Standalone
        }
    }

    /// Whether `viewer` sees `other` in the organization's member directory
    /// (`GET /orgs/{org}`): admins and the owner see everyone; a member sees
    /// everyone unless the organization is shared, and then the people of the
    /// teams they are in and its admins; a guest, who has only the apps of
    /// their teams, sees only the people of those teams. Everyone sees
    /// themselves.
    #[must_use]
    pub fn sees_member(&self, viewer: &str, other: &str) -> bool {
        let Some(role) = self.role(viewer) else {
            return false;
        };
        if viewer == other || role >= OrgRole::Admin {
            return true;
        }
        if role >= OrgRole::Member {
            if self.mode() != OrgMode::Shared {
                return true;
            }
            if self.role(other).is_some_and(|r| r >= OrgRole::Admin) {
                return true;
            }
        }
        self.teams
            .keys()
            .any(|t| self.in_team(viewer, t) && self.in_team(other, t))
    }

    /// `team` and every team below it.
    #[must_use]
    pub fn subtree(&self, team: &str) -> Vec<TeamId> {
        let mut out = vec![team.to_owned()];
        let mut i = 0;
        while i < out.len() && out.len() <= self.teams.len() {
            let cur = out[i].clone();
            out.extend(
                self.teams
                    .values()
                    .filter(|t| t.parent.as_deref() == Some(cur.as_str()))
                    .map(|t| t.team_id.clone()),
            );
            i += 1;
        }
        out
    }

    /// Take `accounts`' direct rows in every team below `team` (not `team`
    /// itself): who lost a team leaves the restricted teams under it (its
    /// private channels), where a row would keep them in.
    pub fn drop_rows_below(&mut self, team: &str, accounts: &[AccountId]) {
        if accounts.is_empty() {
            return;
        }
        for id in self.subtree(team).into_iter().skip(1) {
            if let Some(t) = self.teams.get_mut(&id) {
                for a in accounts {
                    let _prev = t.members.remove(a);
                    let _was = t.read_only.remove(a);
                    let _caps = t.capabilities.remove(a);
                }
            }
        }
    }

    /// Whether `account` may manage `team`: an org admin, the team's lead, or
    /// the lead of an ancestor team.
    #[must_use]
    pub fn manages_team(&self, account: &str, team: &str) -> bool {
        if self.role(account).is_some_and(|r| r >= OrgRole::Admin) {
            return true;
        }
        let mut cur = Some(team.to_owned());
        let mut hops = 0;
        while let Some(t) = cur {
            let Some(rec) = self.teams.get(&t) else { break };
            if rec.members.get(account) == Some(&true) {
                return true;
            }
            cur = rec.parent.clone();
            hops += 1;
            if hops > 32 {
                break;
            }
        }
        false
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Invite {
    pub org: OrgId,
    pub role: OrgRole,
    #[serde(default)]
    pub teams: Vec<TeamId>,
    pub expires_at: u64,
    pub uses_left: u32,
    /// Who made it: `CreateInvite`'s actor, set where it applies. Empty in
    /// invites from before, and left out then, so they write as they did.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub created_by: AccountId,
    /// When it was made (Unix seconds, the creating node's clock); 0 and left
    /// out in invites from before.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub created_at: u64,
    /// Whoever redeems it also gets every app added to the organization
    /// later ([`Org::all_apps`]): an admin's to mint. Left out when false, so
    /// an invite from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_apps: bool,
    /// The capability bits a new member gets as their own setting
    /// ([`Org::capabilities`]) when they redeem it, never more than its
    /// creator holds. Left out when none: the organization's default applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<u32>,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Who receives an event. Resolved when the event is sent to a
/// subscriber, against the system state of that moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Audience {
    /// Everyone who reaches the app.
    All,
    /// The account that made the call.
    Caller,
    Accounts {
        accounts: Vec<AccountId>,
    },
    /// The members of a team of the app's organization.
    Team {
        team: TeamId,
    },
    /// Members, admins and the owner of the organization.
    OrgMembers {
        org: OrgId,
    },
    /// Admins and the owner of the organization.
    OrgAdmins {
        org: OrgId,
    },
    /// These public link visitors, by key; no account hears it. Logged only once the cluster
    /// version brings `visitorEvents`
    /// ([Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors)).
    Visitors {
        keys: Vec<String>,
    },
}

/// One event committed with a call.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventRecord {
    pub index: u64,
    pub seq: u32,
    pub kind: String,
    pub data: serde_json::Value,
    /// A component's event: who receives it, checked when it is sent.
    /// `None` for an event that goes to everyone who reaches the app (one an SDK
    /// 0.12 app recorded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<Audience>,
    /// The calling account, for [`Audience::Caller`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<AccountId>,
    /// The calling visitor's key, for [`Audience::Caller`] when a public link visitor ran the
    /// call; set only once the cluster version brings `visitorEvents`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visitor: Option<String>,
}

/// For an `Option<Option<T>>` field: absent is `None`, `null` is `Some(None)`
/// ("clear it"), a value is `Some(Some(v))`. Plain serde reads `null` as
/// absent, which silently dropped "move this team to the top".
pub fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}
