//! The consent page: how an app asks its user to approve something only the
//! account holder may approve, without the app's own page ever driving the
//! approval.
//!
//! # Why the app cannot approve by itself
//!
//! A passkey assertion is blind: the authenticator shows the person a site
//! name, never what the challenge commits to. Whatever page asks for the
//! assertion decides what the person believes they are approving. An app's
//! frontend is the publisher's code, served from the bundle and possibly
//! closed source, so if it could run the ceremony it could show "approve
//! v1.2" and have the passkey sign an upgrade to anything. That is why a
//! session opened on an app's origin (`SessionClaims::app`) is refused every
//! approval route (`api::Principal::unbound`), and still is.
//!
//! # The flow
//!
//! 1. **Request.** The app, with any session of the account (a package-bound
//!    one included), asks `POST /consent/requests { kind, scope, subject,
//!    returnTo }` inside the sealed channel. The node resolves the subject at
//!    once, from its own state and the signed manifests (never from the
//!    request beyond the names in it), freezes what it will show as the
//!    request's *model*, and answers `{ requestId, url, expiresAt, code }`
//!    (`code`: [`confirmation_code`], which the app shows too). The
//!    request is held in this node's memory, bound to the account, for
//!    [`CONSENT_REQUEST_TTL`]; `returnTo` must be the requesting package's
//!    own frontend origin or one its signed manifest names, or for an unbound
//!    session one of the cluster's configured origins (no open redirect).
//! 2. **Page.** The app sends the person to `url`: `GET /consent/{id}` on
//!    this node's own origin, a static page compiled into the node binary
//!    under a strict content security policy (inline script and style
//!    allowed by hash only, `connect-src 'self'`, `frame-ancestors 'none'`).
//!    No app code runs there. The page reads the model
//!    (`GET /consent/{id}/model`) and renders it: what is approved, for
//!    whom, what changes and what stays as it is until the person approves.
//! 3. **Passkey.** The page posts `POST /consent/{id}/approve` before the
//!    click, so *Approve* asks the authenticator inside it.
//!    The node runs the same route code a signed-in client would
//!    (`api::set_release_approval`, `api::upgrade_app`,
//!    `api::set_outbound_approval`) with the arguments frozen in the
//!    request, so the `412 CONFIRM_REQUIRED` challenge commits to exactly
//!    what the page showed. The page asks the authenticator for a
//!    user-verified assertion over it and posts again with `confirm`; the
//!    node checks the passkey belongs to the request's account, writes the
//!    approval with the assertion logged as consent, and marks the request
//!    decided (it is single-use).
//! 4. **Back to the app.** The page navigates to
//!    `returnTo?request_id=…&result=approved|declined`. An app that lost the
//!    redirect asks `GET /consent/{id}/result` (sealed, same account).
//!
//! # What the consent binds
//!
//! - **Release**: `{ version, policyDigest }`, the digest of the release's
//!   Sigstore-verified `published-mrtds.json` (`release_digest`), so a
//!   re-published release with other measurements under the same tag is not
//!   the one approved. A node that cannot fetch them refuses the approval
//!   (`503`); on mock attestation, where no node checks measurements, the
//!   digest is over none. A withdrawal (`subject.withdraw`) binds
//!   `{ version }` alone and fetches nothing: revoking a release never waits
//!   on the network.
//! - **Upgrade**: `{ bundle, migrate, manifest }`: the target WASM's hash and
//!   the target release's signed-manifest hash
//!   (`VerifiedBundle::manifest_hash`; `null` only for a raw development
//!   bundle, which has no manifest). A bundle re-installed under the same
//!   version with any other manifest (other outbound prefixes, frontend
//!   origins, artifacts) is another `.mpk`: the page refuses it as stale.
//! - **Outbound**: `{ package, prefixes, replace }`, with the prefixes the
//!   page listed, never `"manifest"` (which would read whatever the latest
//!   release declares when the approval is applied).
//!
//! Before each step the page checks the facts it showed still hold (the
//! app's current bundle, the target's `.mpk`, the latest release's `.mpk`)
//! and answers `409 CONSENT_STALE` otherwise: the app asks again and the
//! person sees the new facts.
//!
//! # What the page does not protect
//!
//! A browser cannot open the sealed channel without a client library, so the
//! page and its model travel in the clear over whatever TLS the deployment
//! terminates. Whoever terminates TLS can read what is being approved and
//! could serve another page; it cannot change *what* is approved (the
//! arguments are the request's, fixed inside the sealed channel, and the
//! passkey signs a challenge over them) nor approve without the person's
//! passkey. The page's origin must be one the passkey's relying party ID
//! covers (`--rp-id` a registrable suffix of the node's host).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use calimero_identity::{b64url, random, RelyingParty};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

use crate::api::{
    boxed, consent, create_invite, create_org, owner_holds, person, redeem_invite,
    set_outbound_approval, set_release_approval, signed_in, upgrade_app, ConfirmBody, InviteBody,
    OutboundApprovalBody, Principal, ReleaseApprovalBody, UpgradeBody,
};
use crate::error::ApiError;
use crate::node::Node;
use crate::packages::Via;
use crate::system::{PackageRef, PackageVersion, ReleaseScope};
use crate::types::{now_secs, Caller, OrgRole};

mod bytes_egress;
mod diff;
mod orgs;
mod public_links;
mod updates;

pub use orgs::{
    AddAppsSubject, EgressSubject, MemberSubject, OrgSubject, RemoveMemberTeamsSubject,
    RenameOrgSubject, RevokeInviteSubject, SetAllAppsSubject, SetCapabilitiesSubject,
    SetMemberRoleSubject, SetMemberTeamsSubject, MAX_ADD_APPS, MAX_SUBJECT_ID_BYTES,
};

pub use diff::{capability_sheet, Side};
pub use updates::{
    policy_words, reason_words, update_summary, InstallSubject, NewOrgSubject, UpdatePolicySubject,
    UpdatesSubject, MAX_UPDATES_PAGE_APPS,
};

/// How long a request waits for its decision.
pub const CONSENT_REQUEST_TTL: u64 = 10 * 60;
/// How long a decided request's result stays readable (`/result`).
pub const CONSENT_RESULT_TTL: u64 = 10 * 60;
/// The most requests one node holds, decided or not.
pub const MAX_CONSENT_REQUESTS: usize = 1_000;
/// The longest `returnTo` accepted.
pub const MAX_RETURN_TO_BYTES: usize = 2_048;
/// The most outbound prefixes one request may name.
pub const MAX_REQUESTED_PREFIXES: usize = 64;
/// The largest body the request and page routes read.
pub const MAX_CONSENT_BODY_BYTES: usize = 64 * 1024;
/// The longest invite token an `acceptInvite` request may name (a token is
/// `inv_` and 32 base64url characters).
pub(crate) const MAX_INVITE_TOKEN_BYTES: usize = 128;
/// The most teams a `createInvite` request may name.
const MAX_INVITE_TEAMS: usize = 64;
/// How long an invite lives when a `createInvite` request names no
/// `ttlSecs`, as `POST /orgs/{org}/invites`.
const DEFAULT_INVITE_TTL: u64 = 7 * 24 * 3600;
/// The longest life an organization invite may ask for, here and at
/// `POST /orgs/{org}/invites`.
pub(crate) const MAX_INVITE_TTL: u64 = 90 * 24 * 3600;
/// The longest mero-tee version a release request may name.
const MAX_VERSION_BYTES: usize = 64;
/// How many releases' manifest facts a node keeps.
const CACHED_RELEASE_FACTS: usize = 64;
/// How long the page waits for a release's signed measurements.
const POLICY_FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Where mero-tee publishes its releases.
const MERO_TEE_RELEASES: &str = "https://github.com/calimero-network/mero-tee/releases/tag";

const PAGE_HTML: &str = include_str!("consent_page/page.html");
pub(crate) const PAGE_CSS: &str = include_str!("consent_page/page.css");
const PAGE_JS: &str = include_str!("consent_page/page.js");

const COMMON_JS: &str = include_str!("consent_page/common.js");

/// The page and its policy.
static PAGE: LazyLock<(String, String)> =
    LazyLock::new(|| inline_page(PAGE_HTML, PAGE_CSS, &page_script(PAGE_JS)));

/// `js` after the script the node's pages share.
pub(crate) fn page_script(js: &str) -> String {
    format!("{COMMON_JS}\n{js}")
}

/// `html` with `style` and `script` inlined, and the policy that allows exactly those two by
/// hash and nothing else.
pub(crate) fn inline_page(html: &str, style: &str, script: &str) -> (String, String) {
    let hash = |s: &str| {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(calimero_identity::sha256(s.as_bytes()))
    };
    let html = html
        .replace("/*STYLE*/", style)
        .replace("/*SCRIPT*/", script);
    let csp = format!(
        "default-src 'none'; script-src 'sha256-{}'; style-src 'sha256-{}'; connect-src 'self'; \
         img-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        hash(script),
        hash(style)
    );
    (html, csp)
}

// ---------------------------------------------------------------- requests

/// `POST /consent/requests`: what an app asks its user to approve.
#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum CreateBody {
    /// Let nodes on a mero-tee release hold the scope's apps' data.
    Release {
        scope: ScopeBody,
        subject: ReleaseSubject,
        return_to: String,
    },
    /// Upgrade an app to another release of its own package.
    Upgrade {
        subject: UpgradeSubject,
        return_to: String,
    },
    /// Upgrade an app and the apps its release created with it, in one approval.
    UpgradeUnit {
        subject: UpgradeSubject,
        return_to: String,
    },
    /// Let an app call another as the person, for the methods its release lists.
    Delegate {
        subject: DelegateSubject,
        return_to: String,
    },
    /// Let a package's apps in the scope call out to URL prefixes.
    Outbound {
        scope: ScopeBody,
        subject: OutboundSubject,
        return_to: String,
    },
    /// Create an organization the account owns.
    CreateOrg {
        subject: CreateOrgSubject,
        return_to: String,
    },
    /// Mint an invite to an organization; the app gets its token.
    CreateInvite {
        subject: CreateInviteSubject,
        return_to: String,
    },
    /// Join an organization with an invite's token.
    AcceptInvite {
        subject: AcceptInviteSubject,
        return_to: String,
    },
    /// Leave an organization.
    LeaveOrg {
        subject: OrgSubject,
        return_to: String,
    },
    /// Remove a member from an organization.
    RemoveMember {
        subject: MemberSubject,
        return_to: String,
    },
    /// Change a member's role.
    SetMemberRole {
        subject: SetMemberRoleSubject,
        return_to: String,
    },
    /// Set a member's rows in several teams.
    SetMemberTeams {
        subject: SetMemberTeamsSubject,
        return_to: String,
    },
    /// Take a member out of several teams.
    RemoveMemberTeams {
        subject: RemoveMemberTeamsSubject,
        return_to: String,
    },
    /// Withdraw an organization invite.
    RevokeInvite {
        subject: RevokeInviteSubject,
        return_to: String,
    },
    /// Rename an organization.
    RenameOrg {
        subject: RenameOrgSubject,
        return_to: String,
    },
    /// Delete an organization, with its teams, invites and apps.
    DeleteOrg {
        subject: OrgSubject,
        return_to: String,
    },
    /// Add apps to an organization, the asking app's own or others: each gets its app team.
    AddApps {
        subject: AddAppsSubject,
        return_to: String,
    },
    /// A member's capabilities, or a default.
    SetCapabilities {
        subject: SetCapabilitiesSubject,
        return_to: String,
    },
    /// Give a member every app added later, or stop it.
    SetAllApps {
        subject: SetAllAppsSubject,
        return_to: String,
    },
    /// Turn an organization's egress switch, or one instance's, off or back on: on again
    /// is made only here (`POST /orgs/{org}/egress` refuses it elsewhere).
    SetEgress {
        subject: EgressSubject,
        return_to: String,
    },
    /// Create an instance from a deployment's offer or a release: the install sheet.
    Install {
        subject: Box<InstallSubject>,
        return_to: String,
    },
    /// Set or drop an organization's or an app's update policy.
    UpdatePolicy {
        subject: UpdatePolicySubject,
        return_to: String,
    },
    /// The node's updates page, for the apps whose updates the person approves.
    Updates {
        #[serde(default)]
        subject: UpdatesSubject,
        return_to: String,
    },
    /// Make a public link of an instance; the app gets its token.
    CreatePublicLink {
        subject: public_links::CreatePublicLinkSubject,
        return_to: String,
    },
    /// Revoke one of an instance's public links.
    RevokePublicLink {
        subject: public_links::RevokePublicLinkSubject,
        return_to: String,
    },
    /// Turn an instance's public file links on or off.
    SetBytesEgress {
        subject: bytes_egress::SetBytesEgressSubject,
        return_to: String,
    },
}

impl CreateBody {
    /// Whether this asks about one instance alone, all a session opened on an
    /// instance's own origin may ask ([`crate::api::Principal::within`] judges which).
    fn about_one_app(&self) -> bool {
        match self {
            Self::Upgrade { .. }
            | Self::UpgradeUnit { .. }
            | Self::Delegate { .. }
            | Self::AcceptInvite { .. }
            | Self::CreatePublicLink { .. }
            | Self::RevokePublicLink { .. }
            | Self::SetBytesEgress { .. } => true,
            Self::UpdatePolicy { subject, .. } => subject.names_app(),
            _ => false,
        }
    }

    /// The organization request this is, with its `returnTo`; the body itself
    /// for every other kind.
    fn into_org_ask(self) -> Result<(orgs::OrgAsk, String), Self> {
        use orgs::OrgAsk as A;
        Ok(match self {
            Self::LeaveOrg { subject, return_to } => (A::Leave(subject), return_to),
            Self::RemoveMember { subject, return_to } => (A::RemoveMember(subject), return_to),
            Self::SetMemberRole { subject, return_to } => (A::SetMemberRole(subject), return_to),
            Self::SetMemberTeams { subject, return_to } => (A::SetMemberTeams(subject), return_to),
            Self::RemoveMemberTeams { subject, return_to } => {
                (A::RemoveMemberTeams(subject), return_to)
            }
            Self::RevokeInvite { subject, return_to } => (A::RevokeInvite(subject), return_to),
            Self::RenameOrg { subject, return_to } => (A::Rename(subject), return_to),
            Self::DeleteOrg { subject, return_to } => (A::Delete(subject), return_to),
            Self::AddApps { subject, return_to } => (A::AddApps(subject), return_to),
            Self::SetCapabilities { subject, return_to } => {
                (A::SetCapabilities(subject), return_to)
            }
            Self::SetAllApps { subject, return_to } => (A::SetAllApps(subject), return_to),
            Self::SetEgress { subject, return_to } => (A::SetEgress(subject), return_to),
            other => return Err(other),
        })
    }
}

/// Whose approval: an organization's, or (`account`) the caller's own apps,
/// which are its personal organization's.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum ScopeBody {
    Account,
    Org(String),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleaseSubject {
    version: String,
    /// `true` asks to withdraw the release's approval instead.
    #[serde(default)]
    withdraw: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpgradeSubject {
    app: String,
    /// The release to move to. An instance from a deployment moves only to the one its
    /// deployment offers, which is what leaving it out means; any other instance names it.
    #[serde(default)]
    to_version: Option<String>,
    /// Another package to move a pinned instance to (its owner's move off a lineage whose key
    /// is lost): the page is red and names both signers. Absent: the app's own package.
    #[serde(default)]
    to_package: Option<String>,
}

/// The version an upgrade request moves `app` (running `package`, service `service`) to
/// and that release's bundle. For an instance from a deployment: the release its deployment
/// offers for the package ([`crate::api::apps::offered_bundle`]), which `to_version` may
/// name and nothing else may (`409 OUTSIDE_DEPLOYMENT`), resolved without the person
/// seeing the release, as creating from the offer is; a unit's member (`member_of_unit`)
/// moves to the target its instance's plan gave it, judged on the deployment by the run.
/// For any other instance: `to_version`, which it names (`400 VERSION_REQUIRED`), as the
/// person may see it.
async fn requested_release(
    node: &Node,
    p: &Principal,
    account: &str,
    app: &crate::types::AppRecord,
    (package, service): (&str, Option<&str>),
    to_version: Option<&str>,
    member_of_unit: bool,
) -> Result<(String, String), ApiError> {
    match (&app.deployment, to_version) {
        (Some(d), _) if !member_of_unit => {
            let (bundle, _compute, release) =
                crate::api::apps::offered_bundle(node, d, package, to_version, service)
                    .await
                    .map_err(|e| {
                        if e.code == "NOT_OFFERED" {
                            crate::node::outside_deployment()
                        } else {
                            e
                        }
                    })?;
            Ok((release.version, bundle))
        }
        (Some(_), Some(version)) => {
            let bundle = node
                .sys(|s| {
                    let v = s.packages.records.get(package)?.versions.get(version)?;
                    v.app_parts().get(service.unwrap_or_default()).cloned()
                })
                .ok_or_else(|| ApiError::not_found("no such release"))?;
            Ok((version.to_owned(), bundle))
        }
        (_, None) => Err(ApiError::bad_request(
            "VERSION_REQUIRED",
            "name the version to upgrade to (toVersion)",
        )),
        (None, Some(version)) => {
            let bundle = node
                .resolve_release(
                    package,
                    Some(version),
                    service,
                    (account, Some(&app.org)),
                    if p.bound_app() == Some(package) {
                        Via::Frontend
                    } else {
                        Via::Account
                    },
                )
                .await?;
            Ok((version.to_owned(), bundle))
        }
    }
}

/// A `delegate` request: `app` (the asking frontend's own) may call `target` as the person.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DelegateSubject {
    app: String,
    target: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OutboundSubject {
    /// The package; a package-bound session's own when absent.
    #[serde(default)]
    package: Option<String>,
    /// The prefixes to approve; every one the latest release declares when
    /// absent.
    #[serde(default)]
    prefixes: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateOrgSubject {
    name: String,
    /// What its members can do unless set for them (capability bits); a new
    /// organization's default when absent.
    #[serde(default)]
    capabilities: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateInviteSubject {
    org: String,
    role: OrgRole,
    #[serde(default)]
    teams: Vec<String>,
    /// How long it lives; 7 days when absent.
    #[serde(default)]
    ttl_secs: Option<u64>,
    /// How many people may join with it; 1 when absent.
    #[serde(default)]
    uses: Option<u32>,
    /// Whoever joins also gets every app added later (an admin's).
    #[serde(default)]
    all_apps: bool,
    /// The capability bits whoever joins gets (no more than the person
    /// holds); the organization's default when absent.
    #[serde(default)]
    capabilities: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcceptInviteSubject {
    token: String,
}

/// An invite's token: whoever holds it joins, so it never shows in a log
/// line or a `Debug` print.
#[derive(Clone)]
struct InviteToken(String);

impl std::fmt::Debug for InviteToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InviteToken(<redacted>)")
    }
}

/// The terms of an invite a `createInvite` request asks for.
#[derive(Clone, Debug)]
struct InviteTerms {
    org: String,
    role: OrgRole,
    teams: Vec<String>,
    ttl_secs: u64,
    uses: u32,
    all_apps: bool,
    capabilities: Option<u32>,
}

/// What approving a request does, with the facts it was shown frozen.
#[derive(Clone, Debug)]
enum Action {
    Release {
        scope: ReleaseScope,
        version: String,
        change: ReleaseChange,
    },
    /// A unit's upgrade: the instance to `version`, each member to its target.
    UpgradeUnit {
        app: String,
        version: String,
        targets: BTreeMap<String, crate::types::RunTarget>,
        /// The members the upgrade creates (`UnitPlan::adds`), by name: package and release.
        adds: BTreeMap<String, (String, String)>,
        /// Each app's bundle when the page was made, the instance's included.
        from: BTreeMap<String, String>,
    },
    /// A grant: `source` calls `methods` of `target` as the person.
    Delegate {
        source: String,
        target: String,
        methods: Vec<String>,
        /// The release `source` ran when the page was made, whose `uses` listed `methods`.
        source_release: Option<crate::system::PackageRef>,
    },
    Upgrade {
        app: String,
        /// The bundle the app ran when the page was made.
        from_bundle: String,
        package: String,
        version: String,
        service: Option<String>,
        /// The target release's `.mpk` (its manifest included).
        mpk: String,
        /// The owner's move of a pinned instance to `package`, another one than it runs.
        move_lineage: bool,
        /// The members the upgrade creates first (`api::adds_to`), by name: package and release.
        adds: BTreeMap<String, (String, String)>,
    },
    Outbound {
        scope: ReleaseScope,
        package: String,
        prefixes: Vec<String>,
        /// The `.mpk` of the release whose declarations the page listed.
        latest_mpk: String,
    },
    CreateOrg {
        name: String,
        /// The package whose app team the organization starts with: the
        /// asking session's own (an app's frontend).
        app_team: Option<String>,
        /// The member default capabilities it starts with, as shown.
        capabilities: Option<u32>,
    },
    CreateInvite {
        terms: InviteTerms,
    },
    AcceptInvite {
        token: InviteToken,
    },
    /// A membership change or a setting of an organization (`orgs`).
    Org(orgs::OrgAction),
    /// A public link of an instance made or revoked (`public_links`).
    PublicLink(public_links::LinkAction),
    /// An instance's bytes egress switched (`bytes_egress`).
    BytesEgress {
        app: String,
        on: bool,
        /// The organization the sheet named.
        org: String,
    },
    /// The first of two approvals of a red update (`secondApprover`): `app` to `version`,
    /// with `unit` its members too.
    ApproveFirst {
        app: String,
        /// The package of the release: another than the app runs where a pinned instance is moved.
        package: Option<String>,
        version: String,
        unit: bool,
        /// Each app's bundle when the page was made.
        from: BTreeMap<String, String>,
    },
    /// An instance made as `POST /apps` makes it, of the release whose `.mpk` the sheet read.
    Install {
        install: crate::api::apps::Install,
        mpk: String,
    },
    /// An update policy set (`policy`) or dropped at one scope; `own` is the one set there
    /// when the page was made.
    UpdatePolicy {
        org: String,
        app: Option<String>,
        policy: Option<crate::types::UpgradePolicy>,
        own: Value,
    },
    /// The updates page: approves nothing; the passkey unlocks the list.
    Updates {
        org: Option<String>,
    },
}

impl Action {
    /// The organization whose own state the action's checks read, if any.
    fn org_read(&self) -> Option<&str> {
        match self {
            Self::Org(a) => Some(a.org()),
            Self::UpdatePolicy { org, .. } => Some(org),
            Self::Updates { org } => org.as_deref(),
            Self::Release {
                scope: ReleaseScope::Org { org },
                ..
            }
            | Self::Outbound {
                scope: ReleaseScope::Org { org },
                ..
            } => Some(org),
            _ => None,
        }
    }
}

/// What a release request changes.
#[derive(Clone, Debug)]
enum ReleaseChange {
    /// Approve it, bound to the digest of the measurements the page showed.
    Approve { policy_digest: String },
    /// Withdraw its approval, bound to the version alone.
    Withdraw,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Decision {
    Pending,
    /// The page is running the approval now.
    Deciding,
    Approved {
        at: u64,
    },
    Declined {
        at: u64,
    },
}

impl Decision {
    const fn label(&self) -> &'static str {
        match self {
            Self::Pending | Self::Deciding => "pending",
            Self::Approved { .. } => "approved",
            Self::Declined { .. } => "declined",
        }
    }

    const fn at(&self) -> Option<u64> {
        match self {
            Self::Approved { at } | Self::Declined { at } => Some(*at),
            Self::Pending | Self::Deciding => None,
        }
    }
}

#[derive(Clone, Debug)]
struct ConsentRequest {
    account: String,
    /// The package whose frontend asked (a package-bound session's).
    package: Option<String>,
    action: Action,
    /// What the page shows, frozen when the request was made.
    model: Value,
    return_to: Url,
    expires_at: u64,
    decision: Decision,
    /// What the approval made, for the app that asked (`/result`): the new
    /// organization's id, an invite's token, the organization joined.
    outcome: Option<Outcome>,
}

impl ConsentRequest {
    /// The updates page, which approves nothing itself.
    const fn is_hub(&self) -> bool {
        matches!(self.action, Action::Updates { .. })
    }
}

/// What an approval made. It may hold an invite's token, so it never shows
/// in a `Debug` print.
#[derive(Clone)]
struct Outcome(Value);

impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Outcome(<redacted>)")
    }
}

/// A release's signed manifest, read once per `.mpk`.
struct ReleaseFacts {
    manifest: calimero_bundle::BundleManifest,
    manifest_hash: String,
    signer: String,
    /// The `calimero:abi` each service's component embeds (`""` for a
    /// single-service bundle).
    abi: BTreeMap<String, Option<diff::Abi>>,
}

/// The consent requests this node issued, and the release facts their pages
/// read.
#[derive(Default)]
pub struct ConsentRequests {
    open: Mutex<HashMap<String, ConsentRequest>>,
    facts: Mutex<HashMap<String, Arc<ReleaseFacts>>>,
}

impl ConsentRequests {
    fn open(&self) -> std::sync::MutexGuard<'_, HashMap<String, ConsentRequest>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep `req` under a new id, within the node's bound. It replaces the
    /// account's undecided request on this node, if any: an account has one
    /// at a time, so a page can only ever be approving the request its app
    /// asked for last. A page swapped for another app's request (a forged page
    /// on the node's host, with a malicious app's request behind it) then has
    /// nothing to swap in: the other app's request is gone, and an app whose
    /// own request was replaced finds it gone at `/result` (`404`). The updates page
    /// (`updates`) is apart: it approves nothing, so a newer one replaces only the
    /// account's previous one, and the requests it opens leave it in place.
    fn insert(&self, node_id: u64, req: ConsentRequest, now: u64) -> Result<String, ApiError> {
        let mut open = self.open();
        let hub = req.is_hub();
        open.retain(|_, r| {
            r.expires_at > now
                && !(r.account == req.account
                    && r.is_hub() == hub
                    && (hub || r.decision == Decision::Pending))
        });
        if open.len() >= MAX_CONSENT_REQUESTS {
            return Err(ApiError::new(
                429,
                "RATE_LIMITED",
                "too many consent requests on this node; try again shortly",
            ));
        }
        let id = new_request_id(node_id);
        let _prev = open.insert(id.clone(), req);
        Ok(id)
    }

    /// The request `id`, unless it expired.
    fn get(&self, id: &str, now: u64) -> Result<ConsentRequest, ApiError> {
        let mut open = self.open();
        open.retain(|_, r| r.expires_at > now);
        open.get(id).cloned().ok_or_else(unknown_request)
    }

    /// Move `id` from `from` to `to`; refused when it is no longer `from`
    /// (decided already, or another approval under way).
    fn transition(
        &self,
        id: &str,
        from: &Decision,
        to: Decision,
        now: u64,
    ) -> Result<ConsentRequest, ApiError> {
        self.decide(id, from, to, None, now)
    }

    /// [`Self::transition`], keeping what the approval made with the
    /// decision, under the one lock: `/result` never reads one without the
    /// other.
    fn decide(
        &self,
        id: &str,
        from: &Decision,
        to: Decision,
        outcome: Option<Value>,
        now: u64,
    ) -> Result<ConsentRequest, ApiError> {
        let mut open = self.open();
        open.retain(|_, r| r.expires_at > now);
        let r = open.get_mut(id).ok_or_else(unknown_request)?;
        if &r.decision != from {
            return Err(ApiError::new(
                409,
                "ALREADY_DECIDED",
                &format!("this request is {} already", r.decision.label()),
            ));
        }
        if to.at().is_some() {
            r.expires_at = r.expires_at.max(now + CONSENT_RESULT_TTL);
        }
        r.decision = to;
        if outcome.is_some() {
            r.outcome = outcome.map(Outcome);
        }
        Ok(r.clone())
    }

    fn cached(&self, mpk: &str) -> Option<Arc<ReleaseFacts>> {
        self.facts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(mpk)
            .cloned()
    }

    fn cache(&self, mpk: &str, f: Arc<ReleaseFacts>) {
        let mut facts = self.facts.lock().unwrap_or_else(PoisonError::into_inner);
        if facts.len() >= CACHED_RELEASE_FACTS {
            facts.clear();
        }
        let _prev = facts.insert(mpk.to_owned(), f);
    }
}

fn unknown_request() -> ApiError {
    ApiError::not_found("unknown or expired consent request; ask the app to start again")
}

/// A fresh request id, shaped as [`is_request_id`] reads it.
pub(crate) fn new_request_id(node_id: u64) -> String {
    format!("{node_id}.{}", b64url(&random::<16>()))
}

/// Whether `id` is shaped like a request id this cluster issues
/// (`{node}.{22 base64url characters}`), checked before any lookup.
pub(crate) fn is_request_id(id: &str) -> bool {
    id.split_once('.').is_some_and(|(n, r)| {
        !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
            && r.len() == 22
            && r.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

pub(crate) fn stale(what: &str) -> ApiError {
    ApiError::new(
        409,
        "CONSENT_STALE",
        &format!("{what} changed since this page was made; ask the app to start again"),
    )
}

// ---------------------------------------------------------------- facts

/// A release's manifest facts, from its verified `.mpk` (cached by hash), with the pages
/// other websites may frame as the log records them (`PackageVersion::frontend_embed`): the
/// pages the node frames, and what apply judges an update by. A release an older node
/// installed is recorded without them, so it reads as marking none here too, and the API
/// classifies an update from it as apply does
/// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
async fn release_facts(
    node: &Node,
    package: &str,
    v: &PackageVersion,
) -> Result<Arc<ReleaseFacts>, ApiError> {
    let facts = match node.consent.cached(&v.mpk) {
        Some(f) => f,
        None => {
            let mpk = node.release_mpk(package, v).await?;
            let (bundle, wasm, _recipes) = crate::packages::verify(mpk).await?;
            remember(node, &v.mpk, &bundle, &wasm)
        }
    };
    Ok(as_recorded(facts, v))
}

/// `facts` with the frontend's `embed` as release `v`'s record keeps it.
fn as_recorded(facts: Arc<ReleaseFacts>, v: &PackageVersion) -> Arc<ReleaseFacts> {
    let Some(frontend) = &facts.manifest.frontend else {
        return facts;
    };
    if frontend.embed == v.frontend_embed {
        return facts;
    }
    let mut manifest = facts.manifest.clone();
    if let Some(f) = manifest.frontend.as_mut() {
        f.embed.clone_from(&v.frontend_embed);
    }
    Arc::new(ReleaseFacts {
        manifest,
        manifest_hash: facts.manifest_hash.clone(),
        signer: facts.signer.clone(),
        abi: facts.abi.clone(),
    })
}

/// Keeps what a verified release's manifest and components say under its `.mpk` hash, so
/// the consent page, the capability card and an instance's create read them without
/// fetching the `.mpk` again. The node that installs a release calls it with the copy it
/// just verified.
pub(crate) fn remember_release_facts(
    node: &Node,
    mpk_hash: &str,
    bundle: &calimero_bundle::VerifiedBundle,
    wasm: &[crate::packages::Service],
) {
    let _facts = remember(node, mpk_hash, bundle, wasm);
}

fn remember(
    node: &Node,
    mpk_hash: &str,
    bundle: &calimero_bundle::VerifiedBundle,
    wasm: &[crate::packages::Service],
) -> Arc<ReleaseFacts> {
    let facts = Arc::new(ReleaseFacts {
        manifest: bundle.manifest().clone(),
        manifest_hash: hex::encode(bundle.manifest_hash()),
        signer: bundle.signer_id().to_owned(),
        abi: wasm
            .iter()
            .map(|s| {
                let abi = s
                    .wasm
                    .as_deref()
                    .or(s.compute.as_deref())
                    .and_then(crate::component::embedded_abi);
                (s.name.clone(), abi)
            })
            .collect(),
    });
    node.consent.cache(mpk_hash, Arc::clone(&facts));
    facts
}

/// The `minRuntimeVersion` release `v` of `package` declares, from its
/// verified `.mpk` (cached with its other facts): for a release recorded
/// without it (`PackageVersion::min_runtime_version`).
pub(crate) async fn declared_min_runtime(
    node: &Node,
    package: &str,
    v: &PackageVersion,
) -> Result<String, ApiError> {
    Ok(release_facts(node, package, v)
        .await?
        .manifest
        .min_runtime_version
        .clone())
}

/// What release `v` of `package` lets visitors use beyond its public methods (`visitors` in
/// its verified manifest, cached with its other facts; absent is nothing).
pub(crate) async fn declared_visitors(
    node: &Node,
    package: &str,
    v: &PackageVersion,
) -> Result<Option<calimero_bundle::BundleVisitors>, ApiError> {
    Ok(release_facts(node, package, v).await?.manifest.visitors)
}

/// The instance mode release `v` of `package` declares in its verified manifest
/// (`instanceOrg`; absent is `either`), for a release recorded before the node kept it.
pub(crate) async fn declared_instance_org(
    node: &Node,
    package: &str,
    v: &PackageVersion,
) -> Result<calimero_bundle::InstanceOrg, ApiError> {
    Ok(release_facts(node, package, v)
        .await?
        .manifest
        .instance_org
        .unwrap_or_default())
}

/// The capability card of release `v` of `package` for `service` (its sole
/// one when `None`), before any app of it exists.
pub(crate) async fn release_capabilities(
    node: &Node,
    package: &str,
    v: &PackageVersion,
    service: Option<&str>,
) -> Result<Value, ApiError> {
    let (service, bundle) = pick_service(package, v, service)?;
    let facts = release_facts(node, package, v).await?;
    Ok(diff::capability_card(&diff::Side {
        package,
        version: &v.version,
        service: (!service.is_empty()).then_some(service),
        bundle,
        mpk: &v.mpk,
        manifest_hash: &facts.manifest_hash,
        signer: &facts.signer,
        manifest: &facts.manifest,
        abi: facts.abi.get(service).and_then(Option::as_ref),
    }))
}

/// What the update classifier (`calimero_bundle::update`) reads of release `v` of
/// `package`: its signed manifest, signer, and the ABI of `service`'s component (of its
/// only one when `None`; none when that names no single service).
pub(crate) async fn classifier_release(
    node: &Node,
    package: &str,
    v: &PackageVersion,
    service: Option<&str>,
) -> Result<calimero_bundle::update::Release, ApiError> {
    let facts = release_facts(node, package, v).await?;
    let abi = match service {
        Some(name) => facts.abi.get(name),
        None if facts.abi.len() == 1 => facts.abi.values().next(),
        None => facts.abi.get(""),
    }
    .and_then(Option::as_ref);
    Ok(calimero_bundle::update::Release::new(
        &facts.manifest,
        &facts.signer,
        abi,
    ))
}

/// The (name, bundle hash) of the service `service` names, or of the only one.
fn pick_service<'a>(
    package: &str,
    v: &'a PackageVersion,
    service: Option<&str>,
) -> Result<(&'a str, &'a str), ApiError> {
    let parts = v.app_parts();
    let mut all = parts.iter();
    let found = match (service, all.next(), all.next()) {
        (Some(name), _, _) => parts.get_key_value(name),
        (None, Some(only), None) => Some(only),
        _ => None,
    };
    found
        .map(|(name, bundle)| (name.as_str(), bundle.as_str()))
        .ok_or_else(|| {
            crate::packages::no_such_service(
                package,
                &v.version,
                service.unwrap_or_default(),
                parts,
            )
        })
}

/// The signed-manifest hash of the release an upgrade targets: `release`
/// (package, version) when the request named one, else the release `bundle`
/// came out of; `None` for a raw development bundle, which has no manifest.
pub(crate) async fn target_manifest_hash(
    node: &Node,
    release: Option<(&str, &str)>,
    bundle: &str,
) -> Result<Option<String>, ApiError> {
    let found = match release {
        Some((p, v)) => node
            .sys(|s| s.packages.records.get(p)?.versions.get(v).cloned())
            .map(|ver| (p.to_owned(), ver)),
        None => node.release_of(bundle).map(|r| (r.at.package, r.version)),
    };
    let Some((package, version)) = found else {
        return Ok(None);
    };
    Ok(Some(
        release_facts(node, &package, &version)
            .await?
            .manifest_hash
            .clone(),
    ))
}

/// A mero-tee release's signed measurements, Sigstore-verified. On mock
/// attestation, where no node checks measurements, none; an error when this
/// node cannot fetch them now.
async fn release_policy(
    node: &Node,
    version: &str,
) -> Result<Arc<calimero_tee_release::NodeRelease>, ApiError> {
    if node.config.attestation == crate::attest::Mode::Mock {
        return Ok(Arc::new(calimero_tee_release::NodeRelease {
            version: version.to_owned(),
            profiles: BTreeMap::new(),
        }));
    }
    fetch_release_policy(version).await.ok_or_else(|| {
        ApiError::unavailable(
            "this node cannot read the release's signed measurements now; try again",
        )
    })
}

/// The release's measurements from its Sigstore-verified `published-mrtds.json`
/// (cached by `calimero_tee_release`); `None` when they cannot be fetched now.
async fn fetch_release_policy(version: &str) -> Option<Arc<calimero_tee_release::NodeRelease>> {
    // The verifier's future is not `Send`: a thread and a runtime of its own,
    // as the client's attestation check does.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let version = version.to_owned();
    let _thread = std::thread::Builder::new()
        .name("consent-release-fetch".into())
        .spawn(move || {
            let out = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|rt| {
                    rt.block_on(calimero_tee_release::fetch_node_release(&version))
                        .ok()
                });
            let _sent = tx.send(out);
        })
        .ok()?;
    tokio::time::timeout(POLICY_FETCH_TIMEOUT, rx)
        .await
        .ok()?
        .ok()
        .flatten()
}

/// The digest an approval of release `r` binds: SHA-256 of its measurements
/// as JSON with sorted keys, hex.
#[must_use]
pub fn policy_digest(r: &calimero_tee_release::NodeRelease) -> String {
    hex::encode(calimero_identity::sha256(
        policy_json(r).to_string().as_bytes(),
    ))
}

fn policy_json(r: &calimero_tee_release::NodeRelease) -> Value {
    let profiles: BTreeMap<&String, Value> = r
        .profiles
        .iter()
        .map(|(name, m)| {
            // Keys inserted in sorted order, with `firmware` (only when
            // published, so a release without pairs keeps its digest) first.
            let mut profile = serde_json::Map::new();
            if !m.allowed_firmware.is_empty() {
                let _prev = profile.insert("firmware".to_owned(), json!(m.allowed_firmware));
            }
            for (key, list) in [
                ("mrtd", &m.allowed_mrtd),
                ("rtmr0", &m.allowed_rtmr0),
                ("rtmr1", &m.allowed_rtmr1),
                ("rtmr2", &m.allowed_rtmr2),
                ("rtmr3", &m.allowed_rtmr3),
            ] {
                let _prev = profile.insert(key.to_owned(), json!(list));
            }
            let profile = Value::Object(profile);
            (name, profile)
        })
        .collect();
    // Keys in sorted order, so the bytes do not depend on whether
    // `serde_json`'s `preserve_order` is enabled in this build.
    json!({ "profiles": profiles, "version": r.version })
}

/// The digest an approval of mero-tee `version` binds: [`policy_digest`] of
/// its signed measurements as this node reads them now.
pub(crate) async fn release_digest(node: &Node, version: &str) -> Result<String, ApiError> {
    Ok(policy_digest(&*release_policy(node, version).await?))
}

// ---------------------------------------------------------------- return_to

/// The origin (`scheme://host[:port]`) of `u`.
fn origin_of(u: &Url) -> String {
    u.origin().ascii_serialization()
}

fn local_host(u: &Url) -> bool {
    matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
        || u.host_str().is_some_and(|h| h.ends_with(".localhost"))
}

/// `raw`, if the app may be sent back there: a package-bound session to its
/// package's served frontend origin, or an origin the newest signed manifest `account`
/// reads names (`links.frontend`, `frontendAliases`); an unbound session to one of
/// the cluster's configured origins. Anything else would make the node an
/// open redirect, a phishing aid that names a trusted page.
async fn allowed_return_to(
    node: &Node,
    account: &str,
    package: Option<&str>,
    raw: &str,
) -> Result<Url, ApiError> {
    let u = return_to_url(raw)?;
    let origin = origin_of(&u);
    let allowed = match package {
        None => node
            .config
            .origins
            .iter()
            .any(|o| o.trim_end_matches('/') == origin),
        Some(p) => package_answers_at(node, account, p, &origin).await?,
    };
    if allowed {
        Ok(u)
    } else {
        Err(return_to_refused(
            "must be the requesting app's own frontend origin (served, registered, or one its signed manifest names), \
             or the cluster's own origin",
        ))
    }
}

/// `raw`, if the cluster serves `package` there or it is registered for it (a manifest's named
/// origin is not enough): the only pages that may collect the account page's session.
pub(crate) async fn package_return_to(
    node: &Node,
    package: &str,
    raw: &str,
) -> Result<(Url, crate::api::AppOrigin), ApiError> {
    let u = return_to_url(raw)?;
    let origin = origin_of(&u);
    let ours = |node: &Node| crate::api::app_origin(node, &origin).filter(|a| a.package == package);
    let found = match ours(node) {
        Some(a) => Some(a),
        None => {
            // Installed or registered through another node a moment ago, perhaps.
            crate::node::require_caught_up(node.sys_fresh().await)?;
            ours(node)
        }
    };
    found.map(|a| (u, a)).ok_or_else(|| {
        return_to_refused("must be an origin the cluster serves the app on or registered for it")
    })
}

fn return_to_refused(why: &str) -> ApiError {
    ApiError::bad_request("RETURN_TO_NOT_ALLOWED", &format!("returnTo {why}"))
}

/// `raw` as a URL a page may send the person back to: absolute, bounded, `https` (`http` for
/// localhost), with no credentials or fragment.
fn return_to_url(raw: &str) -> Result<Url, ApiError> {
    if raw.len() > MAX_RETURN_TO_BYTES {
        return Err(return_to_refused(&format!(
            "is longer than {MAX_RETURN_TO_BYTES} bytes"
        )));
    }
    let u = Url::parse(raw).map_err(|_| return_to_refused("is not an absolute URL"))?;
    let secure = u.scheme() == "https" || (u.scheme() == "http" && local_host(&u));
    if !secure || !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() {
        return Err(return_to_refused(
            "must be https (http only for localhost), without credentials or a fragment",
        ));
    }
    Ok(u)
}

/// Whether `origin` is one of `package`'s frontend origins: served or registered for it, or
/// named by the newest release of it `reader` reads.
async fn package_answers_at(
    node: &Node,
    reader: &str,
    package: &str,
    origin: &str,
) -> Result<bool, ApiError> {
    Ok(
        crate::api::app_origin(node, origin).is_some_and(|a| a.package == package)
            || manifest_origins(node, reader, package)
                .await?
                .contains(origin),
    )
}

/// The frontend origins the newest release of `package` that `reader` reads signs for.
async fn manifest_origins(
    node: &Node,
    reader: &str,
    package: &str,
) -> Result<BTreeSet<String>, ApiError> {
    let Some(latest) = newest_for(node, Some(reader), package) else {
        return Ok(BTreeSet::new());
    };
    let facts = release_facts(node, package, &latest).await?;
    let m = &facts.manifest;
    Ok(m.links
        .as_ref()
        .and_then(|l| l.frontend.as_deref())
        .into_iter()
        .chain(m.frontend_aliases.iter().map(String::as_str))
        .filter_map(|s| Url::parse(s).ok())
        .map(|u| origin_of(&u))
        .filter(|o| o != "null")
        .collect())
}

/// The name the newest release of `package` open to anyone gives it, as the system state holds it.
pub(crate) fn public_name(node: &Node, package: &str) -> Option<String> {
    newest_for(node, None, package)?.metadata["name"]
        .as_str()
        .map(str::to_owned)
}

/// The newest release of `package` that `reader` reads; with none, the newest open to anyone.
fn newest_for(node: &Node, reader: Option<&str>, package: &str) -> Option<PackageVersion> {
    node.sys(|s| match reader {
        Some(account) => s.newest_read(package, account, false).cloned(),
        None => s
            .packages
            .records
            .get(package)?
            .latest_where(|v| {
                v.installed_by_any(crate::system::OPERATOR)
                    || v.visibility != Some(crate::system::Visibility::Private)
            })
            .cloned(),
    })
}

// ---------------------------------------------------------------- creating

/// `POST /consent/requests`: hold a consent request for the signed-in
/// account and answer where its page is. A request about an organization this node holds no
/// copy of, or one of its apps, is made on a node that holds it (`api/relay.rs`): that node
/// judges it, holds it (its id names that node) and serves its page at its own URL.
pub async fn create(
    State(node): State<Arc<Node>>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() <= MAX_CONSENT_BODY_BYTES {
        if let Ok(raw) = serde_json::from_slice::<Value>(&body) {
            let (org, app) = about(&node, &raw);
            if let Some(relayed) = crate::api::relay::for_subject(
                &node,
                org.as_deref(),
                app.as_deref(),
                &method,
                &uri,
                &headers,
                body.clone(),
                false,
            )
            .await
            {
                return relayed;
            }
        }
    }
    create_here(&node, &headers, body).await.into_response()
}

/// The organization, or else the app, a consent request's body is about: its scope's
/// organization, its subject's `org` or `app`, or an invite's organization. `(None, None)` for
/// a new organization, the updates page (several organizations) and an install into an
/// organization not named yet, which this node judges itself.
fn about(node: &Node, raw: &Value) -> (Option<String>, Option<String>) {
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let subject = &raw["subject"];
    if let Some(org) = text(&raw["scope"]["org"]) {
        return (Some(org), None);
    }
    match raw["kind"].as_str() {
        Some("createOrg" | "updates") => (None, None),
        Some("acceptInvite") => {
            let Some(token) = subject["token"].as_str() else {
                return (None, None);
            };
            let key = crate::proof::invite_key(token);
            node.sys(|s| {
                s.orgs.invite_org.get(&key).cloned().map_or_else(
                    || (None, s.apps.app_invites.get(&key).map(|i| i.app.clone())),
                    |org| (Some(org), None),
                )
            })
        }
        _ => match text(&subject["org"]) {
            Some(org) => (Some(org), None),
            None => (None, text(&subject["app"])),
        },
    }
}

/// [`create`] on this node.
async fn create_here(
    node: &Arc<Node>,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Json<ConsentRequestMade>, ApiError> {
    let node = Arc::clone(node);
    let headers = headers.clone();
    if body.len() > MAX_CONSENT_BODY_BYTES {
        return Err(ApiError::new(413, "TOO_LARGE", "consent request too large"));
    }
    let p = person(&node, &headers).await?;
    let body: CreateBody = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let account = p.account()?;
    let package = p.bound_app().map(str::to_owned);
    // `person` made this request's round (`Node::sys_fresh_from`).
    let _caught_up = node.sys_fresh_from(p.sys_index).await;
    if !body.about_one_app() && !node.sys(|s| p.origin_admits(s, None)) {
        return Err(instance_site_only());
    }
    let allowed = |return_to: String| {
        let (node, account, package) = (&node, &account, package.as_deref());
        Box::pin(async move { allowed_return_to(node, account, package, &return_to).await })
    };
    let body = match body.into_org_ask() {
        Ok((ask, return_to)) => {
            let to = allowed(return_to).await?;
            let (action, model) = boxed(|| orgs::request(&node, &account, ask)).await?;
            return boxed(|| hold(&node, account, package, Action::Org(action), model, to)).await;
        }
        Err(body) => body,
    };
    let (action, model, return_to) = match body {
        CreateBody::Release {
            scope,
            subject,
            return_to,
        } => {
            let to = allowed(return_to).await?;
            let (action, model) =
                boxed(|| release_request(&node, &account, &scope, subject)).await?;
            (action, model, to)
        }
        CreateBody::Upgrade { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) =
                boxed(|| upgrade_request(&node, &p, &account, subject, Part::Alone)).await?;
            (action, model, to)
        }
        CreateBody::UpgradeUnit { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) =
                boxed(|| unit_upgrade_request(&node, &p, &account, subject)).await?;
            (action, model, to)
        }
        CreateBody::Delegate { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) = boxed(|| delegate_request(&node, &p, &account, subject)).await?;
            (action, model, to)
        }
        CreateBody::Outbound {
            scope,
            subject,
            return_to,
        } => {
            let to = allowed(return_to).await?;
            let (action, model) =
                boxed(|| outbound_request(&node, &account, package.as_deref(), &scope, subject))
                    .await?;
            (action, model, to)
        }
        CreateBody::CreateOrg { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) =
                boxed(|| create_org_request(&node, &account, subject, package.as_deref())).await?;
            (action, model, to)
        }
        CreateBody::CreateInvite { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) = boxed(|| create_invite_request(&node, &account, subject)).await?;
            (action, model, to)
        }
        CreateBody::AcceptInvite { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) = accept_invite_request(&node, &p, &account, subject)?;
            (action, model, to)
        }
        CreateBody::CreatePublicLink { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) =
                boxed(|| public_links::create_request(&node, &p, &account, subject)).await?;
            (Action::PublicLink(action), model, to)
        }
        CreateBody::RevokePublicLink { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) =
                boxed(|| public_links::revoke_request(&node, &p, &account, subject)).await?;
            (Action::PublicLink(action), model, to)
        }
        CreateBody::SetBytesEgress { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) = boxed(|| bytes_egress::request(&node, &p, subject)).await?;
            (action, model, to)
        }
        CreateBody::Install { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) =
                boxed(|| updates::install_request(&node, &p, &account, *subject)).await?;
            (action, model, to)
        }
        CreateBody::UpdatePolicy { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) =
                boxed(|| updates::policy_request(&node, &p, &account, subject)).await?;
            (action, model, to)
        }
        CreateBody::Updates { subject, return_to } => {
            let to = allowed(return_to).await?;
            let (action, model) = updates::updates_request(&node, &account, subject)?;
            (action, model, to)
        }
        // `into_org_ask` took these.
        CreateBody::LeaveOrg { .. }
        | CreateBody::RemoveMember { .. }
        | CreateBody::SetMemberRole { .. }
        | CreateBody::SetMemberTeams { .. }
        | CreateBody::RemoveMemberTeams { .. }
        | CreateBody::RevokeInvite { .. }
        | CreateBody::RenameOrg { .. }
        | CreateBody::DeleteOrg { .. }
        | CreateBody::AddApps { .. }
        | CreateBody::SetCapabilities { .. }
        | CreateBody::SetAllApps { .. }
        | CreateBody::SetEgress { .. } => {
            return Err(ApiError::internal("an organization request went astray"));
        }
    };
    boxed(|| hold(&node, account, package, action, model, return_to)).await
}

fn instance_site_only() -> ApiError {
    ApiError::forbidden("a session opened on an instance's own site asks only about that instance")
}

/// Hold a request whose model is frozen, and answer where its page is.
async fn hold(
    node: &Node,
    account: String,
    package: Option<String>,
    action: Action,
    model: Value,
    return_to: Url,
) -> Result<Json<ConsentRequestMade>, ApiError> {
    let now = now_secs();
    let expires_at = now + CONSENT_REQUEST_TTL;
    let (asker_name, asker_publisher) = match package.as_deref() {
        Some(p) => package_names(node, Some(&account), p).await,
        None => (None, None),
    };
    let mut model = model;
    if let Some(o) = model.as_object_mut() {
        let _prev = o.insert("approver".into(), json!({ "account": account }));
        let _prev = o.insert(
            "requestedBy".into(),
            json!({
                "package": package,
                "name": asker_name,
                "publisher": asker_publisher,
                "returnOrigin": origin_of(&return_to),
            }),
        );
        let _prev = o.insert("expiresAt".into(), json!(expires_at));
    }
    // The updates page lives at `/updates/{id}`; every other request at `/consent/{id}`.
    let at = if matches!(action, Action::Updates { .. }) {
        "updates"
    } else {
        "consent"
    };
    let id = node.consent.insert(
        node.config.node_id,
        ConsentRequest {
            account,
            package,
            action,
            model,
            return_to,
            expires_at,
            decision: Decision::Pending,
            outcome: None,
        },
        now,
    )?;
    let code = confirmation_code(&id);
    let base = Url::parse(&node.config.public_url)
        .map_err(|e| ApiError::internal(&format!("this node's public URL: {e}")))?;
    let url = base
        .join(&format!("{at}/{id}"))
        .map_err(|e| ApiError::internal(&e.to_string()))?;
    Ok(Json(ConsentRequestMade {
        request_id: id,
        url: url.as_str().to_owned(),
        expires_at,
        code,
    }))
}

/// `POST /consent/requests`: the request, the page to send the person to, when it lapses and
/// the code the page shows.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsentRequestMade {
    request_id: String,
    url: String,
    expires_at: u64,
    code: String,
}

/// `GET /consent/{request}/result`: the request's decision (`decidedAt` `null` while it is
/// pending) and, once approved, what the approval made.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsentResult {
    request_id: String,
    kind: Value,
    status: String,
    decided_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<Value>,
}

/// The confirmation code of request `request_id`: the page shows it, and so
/// does the app or console that sent the person there, so they can tell the
/// page is the one their own request opened. The first 30 bits of
/// `SHA-256(request_id)` (big-endian), as six Crockford base32 characters
/// (`0-9A-Z` without `I L O U`), written `XXX-XXX`. Not a secret: it only ties
/// two screens to one request id.
#[must_use]
pub fn confirmation_code(request_id: &str) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let h = calimero_identity::sha256(request_id.as_bytes());
    let bits = u32::from_be_bytes([h[0], h[1], h[2], h[3]]);
    let mut out = String::with_capacity(7);
    for i in 0..6_u32 {
        if i == 3 {
            out.push('-');
        }
        let index = (bits >> (27 - 5 * i)) & 31;
        out.push(char::from(ALPHABET[index as usize]));
    }
    out
}

/// A package's display name and author, from the signed manifest of its newest release
/// `reader` reads (none: its newest one open to anyone); `None` for what it does not name, cannot be
/// read now, or with none.
pub(crate) async fn package_names(
    node: &Node,
    reader: Option<&str>,
    package: &str,
) -> (Option<String>, Option<String>) {
    let Some(latest) = newest_for(node, reader, package) else {
        return (None, None);
    };
    match release_facts(node, package, &latest).await {
        Ok(f) => {
            let meta = f.manifest.metadata.as_ref();
            (
                meta.map(|m| m.name.clone()),
                meta.and_then(|m| m.author.clone()),
            )
        }
        Err(_) => (None, None),
    }
}

/// `scope` for `account`, refused as missing when the account is not in the
/// organization it names.
fn scope_of(
    node: &Node,
    account: &str,
    scope: &ScopeBody,
) -> Result<(ReleaseScope, Value), ApiError> {
    match scope {
        // The account's own apps: its only organization's.
        ScopeBody::Account => {
            let mine: Vec<String> = node.sys(|s| s.orgs_of(account).into_iter().cloned().collect());
            match mine.as_slice() {
                [org] => Ok((
                    ReleaseScope::Org { org: org.clone() },
                    json!({ "kind": "org", "org": org }),
                )),
                [] => Err(ApiError::new(
                    409,
                    crate::api::apps::NO_ORGANIZATION,
                    "you are in no organization",
                )),
                _ => Err(ApiError::bad_request(
                    crate::api::apps::ORG_REQUIRED,
                    "you are in several organizations: name one",
                )),
            }
        }
        ScopeBody::Org(org) => {
            let name = node
                .sys(|s| {
                    let o = s.orgs.records.get(org)?;
                    o.role(account)?;
                    Some(o.name.clone())
                })
                .ok_or_else(|| ApiError::not_found("no such organization"))?;
            let shown = json!({ "kind": "org", "org": org, "name": name });
            Ok((ReleaseScope::Org { org: org.clone() }, shown))
        }
    }
}

/// How the scope reads in a sentence: "the organization Acme", "your apps".
fn scope_words(scope: &Value) -> String {
    match scope["name"].as_str() {
        Some(name) if scope["personal"] != json!(true) => format!("the organization {name}"),
        _ => "your own apps".to_owned(),
    }
}

/// A date as a person reads it, in UTC: `Nov 15, 2026`.
fn plain_date(secs: u64) -> String {
    i64::try_from(secs)
        .ok()
        .and_then(|s| time::OffsetDateTime::from_unix_timestamp(s).ok())
        .and_then(|t| {
            t.format(time::macros::format_description!(
                "[month repr:short] [day padding:none], [year] (UTC)"
            ))
            .ok()
        })
        .unwrap_or_else(|| crate::system::rfc3339(secs))
}

#[cfg(test)]
mod plain_date_tests {
    /// As chrono wrote it (`%b %-d, %Y (UTC)`): an unpadded day.
    #[test]
    fn a_date_reads_as_it_did() {
        assert_eq!(super::plain_date(1_763_164_800), "Nov 15, 2025 (UTC)");
        assert_eq!(super::plain_date(1_762_300_800), "Nov 5, 2025 (UTC)");
    }
}

/// Whose data, as a person reads it: "Acme's", "your".
fn possessive(scope: &Value) -> String {
    match scope["name"].as_str() {
        Some(name) => format!("{name}'s"),
        None => "your".to_owned(),
    }
}

/// The host an outbound prefix reaches (`https://api.example/v1/` ->
/// `api.example`); the prefix itself when it is not a URL.
fn host_of(prefix: &str) -> String {
    Url::parse(prefix)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| prefix.to_owned())
}

/// The hosts `prefixes` reach, each once, in order.
fn hosts<'a>(prefixes: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for h in prefixes.into_iter().map(host_of) {
        if !out.contains(&h) {
            out.push(h);
        }
    }
    out
}

/// `a`, `a and b`, `a, b and c`, `a, b, c and 2 more`.
fn phrase(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] if items.len() <= 3 => format!("{} and {last}", init.join(", ")),
        _ => format!("{} and {} more", items[..3].join(", "), items.len() - 3),
    }
}

/// A sentence naming in full what `who` can do with `bits`.
fn capabilities_point(who: &str, bits: u32) -> String {
    match orgs::cap_list(bits) {
        Some(list) => format!("{who} can {list}."),
        None => format!("{who} can do nothing beyond belonging to it."),
    }
}

/// One thing the person should not miss: a `flag` a client can key on, the
/// sentence, and the items it names (hosts, origins, methods).
fn attention(flag: &str, text: String, items: Vec<String>) -> Value {
    json!({ "flag": flag, "text": text, "items": items })
}

/// The organization that governs `package` signed by `signer` on this cluster (the key's
/// `BindPublisher`, or the one a handover kept), as `{ id, name }`; `null` while none does.
fn publisher_org(node: &Node, package: &str, signer: &str) -> Value {
    node.sys(|s| {
        let org = s.publisher_for_package(package, signer)?;
        Some(json!({ "id": org, "name": s.orgs.records.get(org)?.name }))
    })
    .unwrap_or(Value::Null)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The apps attached to `app` (`AppRecord::attached`) that the release `to` takes in another
/// range: `{ name, app, package, version, range }` each. An attached app lives on its own, so
/// an upgrade never moves it; the page warns instead.
fn attached_outside(
    node: &Node,
    app: &crate::types::AppRecord,
    to: &calimero_bundle::BundleManifest,
) -> Vec<Value> {
    let Some(uses) = to.uses.as_ref() else {
        return Vec::new();
    };
    app.attached
        .iter()
        .filter_map(|(name, id)| {
            let u = uses.get(name)?;
            let linked = node.sys(|s| s.apps.records.get(id).cloned())?;
            let runs = node.release_of_app(&linked)?.at;
            (!crate::api::apps::in_range(u, &runs)).then(|| {
                json!({
                    "name": name, "app": id, "package": runs.package,
                    "version": runs.version, "range": u.range,
                })
            })
        })
        .collect()
}

/// What an upgrade's capability `sheet` lets in that the person should see
/// before anything else, in plain words: new outbound hosts, new sign-in
/// origins, methods that newly delete data, a migration, removed methods, a
/// refused plan, another publisher key. Empty: no new permissions.
fn upgrade_attention(sheet: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let added = strings(&sheet["outbound"]["added"]);
    if !added.is_empty() {
        out.push(attention(
            "sendsData",
            "Can send data to new addresses (each still needs your separate approval):".to_owned(),
            hosts(added.iter().map(String::as_str)),
        ));
    }
    if sheet["bytesEgress"]["added"] == json!(true) {
        out.push(attention(
            "egressesBytes",
            "Lets the app stream your bytes to people outside the app's access once you turn that on.".to_owned(),
            vec![],
        ));
    }
    let secrets = strings(&sheet["secrets"]["words"]);
    if !secrets.is_empty() {
        out.push(attention(
            "secrets",
            "Asks for a new secret, or has one sent elsewhere or another way:".to_owned(),
            secrets,
        ));
    }
    let added: Vec<String> = strings(&sheet["uses"]["added"]);
    let changed: Vec<String> = sheet["uses"]["changed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["name"].as_str().map(str::to_owned))
        .collect();
    if !added.is_empty() || !changed.is_empty() {
        out.push(attention(
            "usesApps",
            "Calls other apps it did not call before, or calls them differently:".to_owned(),
            added.into_iter().chain(changed).collect(),
        ));
    }
    let outside: Vec<String> = sheet["attachedOutOfRange"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| {
            Some(format!(
                "{} runs {} {}, outside {}",
                o["name"].as_str()?,
                o["package"].as_str()?,
                o["version"].as_str()?,
                o["range"].as_str()?
            ))
        })
        .collect();
    if !outside.is_empty() {
        out.push(attention(
            "attachedOutOfRange",
            "Expects other versions of apps you attached to it, which this approval does not upgrade:"
                .to_owned(),
            outside,
        ));
    }
    let origins = strings(&sheet["frontend"]["newLoginOrigins"]);
    if !origins.is_empty() {
        out.push(attention(
            "newSignIn",
            "Adds a new sign-in address. Pages there could act in this app as you:".to_owned(),
            origins,
        ));
    }
    let methods = &sheet["methods"];
    let mut public: Vec<String> = methods["added"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["public"] == json!(true))
        .filter_map(|m| m["name"].as_str().map(str::to_owned))
        .collect();
    public.extend(
        methods["changed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["to"]["public"] == json!(true) && m["from"]["public"] != json!(true))
            .filter_map(|m| m["name"].as_str().map(str::to_owned)),
    );
    if !public.is_empty() {
        public.sort();
        out.push(attention(
            "newPublic",
            "Anyone can now use these without signing in:".to_owned(),
            public,
        ));
    }
    let state = &sheet["migration"];
    if let (Some(was), Some(will)) = (
        state["fromStateVersion"].as_u64(),
        state["toStateVersion"].as_u64(),
    ) {
        if was != will {
            let (old, new) = (&sheet["from"]["version"], &sheet["to"]["version"]);
            out.push(attention(
                "stateVersion",
                format!(
                    "Declares its stored data at version {will} (now {was}), but an update runs no \
                     migration: {} reads the data {} left as it is.",
                    new.as_str().unwrap_or("the new version"),
                    old.as_str().unwrap_or("the current version"),
                ),
                vec![],
            ));
        }
    }
    let removed = strings(&methods["removed"]);
    if !removed.is_empty() {
        out.push(attention(
            "removesFeatures",
            "Removes features:".to_owned(),
            removed,
        ));
    }
    if sheet["publisher"]["changed"] == json!(true) {
        out.push(attention(
            "newPublisherKey",
            "Signed by a different publisher key than the version running now.".to_owned(),
            vec![],
        ));
    }
    out
}

/// The plain sentence a page says of where the unit's data can go after the update
/// (`calimero_bundle::update`): the destinations it adds, else that the data stays in
/// Calimero, else where it can go. Only destinations: an external endpoint, a TEE
/// included, is named like any other, never vouched for. The apps it created are named
/// only when it has some (`members`).
fn destinations_point(c: &calimero_bundle::update::Classification, members: bool) -> String {
    let point = if crate::egress::unclassified(c) {
        "Where data can go could not be checked: a release it runs is no longer installed."
            .to_owned()
    } else if !c.egress.added.is_empty() {
        format!(
            "This update can send data to a new place: {}.",
            phrase(&hosts(c.egress.added.iter().map(String::as_str)))
        )
    } else if c.egress.after.is_empty() {
        "Your data stays in Calimero.".to_owned()
    } else {
        format!(
            "This app can send data to: {}.",
            phrase(&hosts(c.egress.after.iter().map(String::as_str)))
        )
    };
    if members {
        format!("{point} That includes the apps it created.")
    } else {
        point
    }
}

/// What the unit's classification adds to the page's attention: destinations the members
/// add (`newDestinations`; the app's own are `sendsData` already).
fn unit_attention(c: &calimero_bundle::update::Classification, sheet: &Value) -> Vec<Value> {
    let own = strings(&sheet["outbound"]["added"]);
    let others: Vec<&str> = c
        .egress
        .added
        .iter()
        .filter(|d| !own.contains(d))
        .map(String::as_str)
        .collect();
    if others.is_empty() {
        return Vec::new();
    }
    vec![attention(
        "newDestinations",
        "The apps it created can send data to new places:".to_owned(),
        hosts(others),
    )]
}

async fn release_request(
    node: &Node,
    account: &str,
    scope: &ScopeBody,
    subject: ReleaseSubject,
) -> Result<(Action, Value), ApiError> {
    owner_holds(node, |g| g.releases, "release approvals")?;
    let version = subject.version;
    if version.is_empty()
        || version.len() > MAX_VERSION_BYTES
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
    {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "subject.version is not a release version",
        ));
    }
    let (scope, scope_json) = scope_of(node, account, scope)?;
    // The route's rule, asked before anything is shown: an organization's
    // releases are approved (and withdrawn) by `APPROVE_RELEASES` holders.
    if let ReleaseScope::Org { org } = &scope {
        if !node.sys(|s| s.approves_releases(org, account)) {
            return Err(ApiError::forbidden(
                "approving releases needs APPROVE_RELEASES in the organization",
            ));
        }
    }
    let deadline = node.sys(|s| s.approvals.release_deadlines.get(&version).copied());
    let approved: Vec<String> = node.sys(|s| {
        let set = match &scope {
            ReleaseScope::Org { org } => {
                s.orgs.records.get(org).map(|o| o.approved_releases.clone())
            }
            ReleaseScope::Cluster => None,
        };
        set.unwrap_or_default().into_iter().collect()
    });
    let ids: Vec<u64> = node.sys(|s| s.fleet.nodes.keys().copied().collect());
    let mut on_it = Vec::new();
    for id in ids {
        if node.release_of_node(id).await.as_deref() == Some(version.as_str()) {
            on_it.push(id);
        }
    }
    let profile = (node.own_release() == version)
        .then(|| node.config.tee_profile.clone())
        .flatten();
    if subject.withdraw {
        let model = withdrawal_model(&version, scope_json, approved, &on_it, profile);
        return Ok((
            Action::Release {
                scope,
                version,
                change: ReleaseChange::Withdraw,
            },
            model,
        ));
    }
    let policy = release_policy(node, &version).await?;
    let digest = policy_digest(&policy);
    let mock = node.config.attestation == crate::attest::Mode::Mock;
    let tag = calimero_tee_release::normalize_release_version(
        &version,
        calimero_tee_release::NODE_RELEASE_TAG_PREFIX,
    )
    .map_or_else(
        |_| version.clone(),
        |v| format!("{}{v}", calimero_tee_release::NODE_RELEASE_TAG_PREFIX),
    );
    let whose = scope_words(&scope_json);
    let poss = possessive(&scope_json);
    let already = approved.contains(&version);
    let mut points = Vec::new();
    if already {
        points.push(format!(
            "Version {version} is already approved, so approving again changes nothing."
        ));
    }
    points.push(format!(
        "Cluster servers running version {version} will be allowed to receive, store and run {poss} apps."
    ));
    if !approved.is_empty() {
        points.push(format!(
            "Servers on the versions approved now ({}) keep working as before.",
            approved.join(", ")
        ));
    }
    points.push("Nothing changes until you approve.".to_owned());
    if let (Some(after), false) = (deadline, already) {
        let when = plain_date(after);
        points.push(if after <= now_secs() {
            format!(
                "Since {when}, new apps, installs and updates for {poss} apps are paused until \
                 this version (or a newer one) is approved. Apps already running keep running."
            )
        } else {
            format!(
                "After {when}, new apps, installs and updates for {poss} apps pause until this \
                 version (or a newer one) is approved. Apps already running keep running."
            )
        });
    }
    points.push(
        "You can withdraw this approval later, as long as another version stays approved."
            .to_owned(),
    );
    let model = json!({
        "kind": "release",
        "scope": scope_json,
        "headline": format!("Let nodes running mero-tee {version} hold the data of {whose}"),
        "title": format!("Allow a new secure server version ({version}) to hold {poss} data"),
        "points": points,
        "attention": [],
        "before": format!(
            "Until you approve, nodes running mero-tee {version} receive none of the data of {whose}: \
             the nodes that hold it refuse to send them any."
        ),
        "after": format!(
            "Once you approve, nodes running {version} may receive, hold and run the apps of {whose}, \
             next to the releases already approved. You can withdraw it later, unless it is the last one approved."
        ),
        "notes": if already {
            json!([format!("{version} is already approved for {whose}; approving again changes nothing.")])
        } else {
            json!([])
        },
        "release": {
            "version": version,
            "change": "approve",
            "alreadyApproved": already,
            "approved": approved,
            "nodes": on_it,
            "profile": profile,
            "measurements": {
                "policyDigest": digest,
                "profiles": policy_json(&policy)["profiles"].clone(),
                "mock": mock.then_some(
                    "this cluster runs mock attestation: no node checks measurements, and there are none to show"
                ),
            },
            "links": {
                "release": format!("{MERO_TEE_RELEASES}/{tag}"),
                "measurements": format!(
                    "{}/{tag}/{}",
                    calimero_tee_release::MERO_TEE_RELEASE_BASE,
                    calimero_tee_release::PUBLISHED_MRTDS_ASSET
                ),
            },
            "verify": "published-mrtds.json is signed with Sigstore by the mero-tee release workflow; \
                       verify it with cosign, then compare its registers with the ones shown here",
            "deadline": deadline.map(|after| json!({
                "after": crate::system::rfc3339(after),
                "afterSecs": after,
                "passed": after <= now_secs(),
            })),
        },
    });
    Ok((
        Action::Release {
            scope,
            version,
            change: ReleaseChange::Approve {
                policy_digest: digest,
            },
        },
        model,
    ))
}

/// What the page shows for withdrawing `version`'s approval: what the nodes
/// that hold the data do once it is withdrawn (`Node::may_send`,
/// `Node::place`, the replica-move check), what they leave as it is, and the
/// rule `apply` holds it to. No measurements: a withdrawal lets nothing in.
fn withdrawal_model(
    version: &str,
    scope: Value,
    approved: Vec<String>,
    on_it: &[u64],
    profile: Option<String>,
) -> Value {
    let whose = scope_words(&scope);
    let poss = possessive(&scope);
    let current = approved.iter().any(|v| v == version);
    let last = current && approved.len() == 1;
    let mut points = Vec::new();
    if !current {
        points.push(format!(
            "Version {version} is not approved now, so this changes nothing."
        ));
    }
    points.push(format!(
        "Cluster servers running version {version} get no more of {poss} data, and no app is placed or moved onto them."
    ));
    points.push(
        "Nothing is deleted: data already on those servers stays until the operator moves it, \
         and an app one of them leads keeps running there until leadership moves."
            .to_owned(),
    );
    points.push(format!("You can approve version {version} again later."));
    let attention_list = if last {
        vec![attention(
            "lastApproved",
            format!(
                "Version {version} is the only approved version, and your cluster refuses to \
                 withdraw the last one. Approve another version first."
            ),
            vec![],
        )]
    } else {
        vec![]
    };
    let mut notes = Vec::new();
    if !current {
        notes.push(format!(
            "{version} is not approved for {whose}; withdrawing it changes nothing."
        ));
    }
    if last {
        notes.push(format!(
            "{version} is the only release approved for {whose}, and the node refuses to \
             withdraw the last approved release: approve another release first."
        ));
    }
    json!({
        "kind": "release",
        "scope": scope,
        "headline": format!("Stop nodes running mero-tee {version} from receiving the data of {whose}"),
        "title": format!("Stop server version {version} from receiving {poss} data"),
        "points": points,
        "attention": attention_list,
        "before": format!(
            "Until you withdraw it, nodes running mero-tee {version} may receive, hold and run \
             the apps of {whose}."
        ),
        "after": format!(
            "Once you withdraw it, the nodes that hold the data of {whose} send nodes running \
             {version} no more of it (no Raft entries, no snapshots), and no app of {whose} is \
             placed or moved onto them. Nothing is deleted or moved: a replica already on such a \
             node keeps the data it holds until the operator moves it elsewhere, and one that \
             leads an app keeps leading it, receiving its writes, until leadership moves. You can \
             approve {version} again later."
        ),
        "notes": notes,
        "release": {
            "version": version,
            "change": "withdraw",
            "currentlyApproved": current,
            "lastApproved": last,
            "approved": approved,
            "nodes": on_it,
            "profile": profile,
        },
    })
}

/// Which part of an upgrade a sheet shows: an app upgraded alone, a unit's instance or one
/// of its members (both judged as one unit by [`unit_upgrade_request`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Alone,
    Instance,
    Member,
}

/// The sheet's fact naming the deployment an instance comes from
/// ([`crate::system::SystemState::deployment_shown`]): its name and owner, then its id.
fn offered_by(d: &Value) -> Value {
    json!({
        "title": format!(
            "Offered by {}, run by {}.",
            d["name"].as_str().unwrap_or_default(),
            party(&d["owner"])
        ),
        "detail": format!("Deployment {}", d["id"].as_str().unwrap_or_default()),
    })
}

/// The sheet's warning that a customer's deployment changed hands since they last
/// approved anything for the instance.
fn taken_over(d: &Value) -> Value {
    json!({
        "title": format!("{} has a new owner", d["name"].as_str().unwrap_or_default()),
        "detail": format!(
            "Now run by {}, who took it over from {}. They choose this app's updates from now on.",
            party(&d["owner"]),
            party(&d["transferred"]["from"])
        ),
    })
}

/// An owner as `deployment_shown` names it (`{ kind, name }`), in words.
fn party(who: &Value) -> String {
    let kind = if who["kind"] == "org" {
        "organization"
    } else {
        "account"
    };
    who["name"].as_str().map_or_else(
        || format!("an {kind} no longer on this cluster"),
        |n| format!("the {kind} {n}"),
    )
}

async fn upgrade_request(
    node: &Node,
    p: &Principal,
    account: &str,
    subject: UpgradeSubject,
    part: Part,
) -> Result<(Action, Value), ApiError> {
    let member_of_unit = part == Part::Member;
    owner_holds(node, |g| g.app_upgrades, "app upgrades")?;
    let app_id = node.canonical_app_id(&subject.app);
    let app = node.app(&app_id).await?;
    // A unit's member is another package's app; the frontend that asks reaches the
    // instance it created (checked for it), and the person approves on the node's page.
    if !member_of_unit {
        p.within(node, &app)?;
    }
    // The route's own authority rules, asked before anything is shown: only an
    // owner or admin of the app's organization approves its upgrade.
    if let Some(e) = crate::api::upgrade_refusal(node, &app, account) {
        return Err(e);
    }
    let current = node.release_of_app(&app).ok_or_else(|| {
        ApiError::bad_request(
            "NOT_A_RELEASE",
            "this app runs a development bundle, not a signed release; upgrade it directly",
        )
    })?;
    let from_package = current.at.package.clone();
    let package = subject
        .to_package
        .clone()
        .unwrap_or_else(|| from_package.clone());
    let moves = package != from_package;
    if moves && (app.lineage.is_none() || member_of_unit) {
        return Err(ApiError::bad_request(
            "NOT_PINNED",
            "only a pinned instance moves to another package; name a version of its own",
        ));
    }
    let service = current.at.service.clone();
    let (to_version, bundle) = requested_release(
        node,
        p,
        account,
        &app,
        (&package, service.as_deref()),
        subject.to_version.as_deref(),
        member_of_unit,
    )
    .await?;
    let to_release = PackageRef {
        package: package.clone(),
        version: to_version.clone(),
        service: service.clone(),
        compute: false,
    };
    if !node.sys(|s| s.upgrade_keeps_authority(s.governing_release(&app), Some(&to_release))) {
        return Err(ApiError::forbidden(
            "an app whose owner upgrades it is not moved to a release its publisher upgrades",
        ));
    }
    crate::api::refuse_stalled(node, &app, &bundle, Some(&to_release), now_secs())?;
    // Where the approval stands under the app's policy: a red update whose policy asks for
    // a second approver is approved first here ("Approve (1 of 2)") unless another owner's
    // or admin's first approval waits, which this one then applies; the person's own first
    // approval waiting is refused before a page exists. A unit's page is judged on the
    // whole unit instead (`unit_upgrade_request`).
    let step = if part == Part::Alone {
        let class = crate::api::move_class(node, &app_id, Some(&to_release)).await;
        let green = class
            .as_ref()
            .is_some_and(crate::types::UpgradeClass::is_green);
        updates::approval_step(node, &app, &to_release, &BTreeMap::new(), green, account)?
    } else {
        updates::ApprovalStep::Only
    };
    node.require_runtime(
        &app.replicas,
        Some(&to_release),
        &bundle,
        &crate::api::release_label(Some(&to_release), &bundle),
    )
    .await?;
    let target = node
        .sys(|s| {
            s.packages
                .records
                .get(&package)?
                .versions
                .get(&to_version)
                .cloned()
        })
        .ok_or_else(|| ApiError::not_found("no such release"))?;
    let from = release_facts(node, &from_package, &current.version).await?;
    let to = release_facts(node, &package, &target).await?;
    let key = service.clone().unwrap_or_default();
    let (from_abi, to_abi) = (
        from.abi.get(&key).cloned().flatten(),
        to.abi.get(&key).cloned().flatten(),
    );
    let sheet = capability_sheet(
        &Side {
            package: &from_package,
            version: &current.version.version,
            service: service.as_deref(),
            bundle: &app.bundle,
            mpk: &current.version.mpk,
            manifest_hash: &from.manifest_hash,
            signer: &from.signer,
            manifest: &from.manifest,
            abi: from_abi.as_ref(),
        },
        &Side {
            package: &package,
            version: &target.version,
            service: service.as_deref(),
            bundle: &bundle,
            mpk: &target.mpk,
            manifest_hash: &to.manifest_hash,
            signer: &to.signer,
            manifest: &to.manifest,
            abi: to_abi.as_ref(),
        },
    );
    let mut sheet = sheet;
    let outside = attached_outside(node, &app, &to.manifest);
    if !outside.is_empty() {
        sheet["attachedOutOfRange"] = json!(outside);
    }
    let name = to
        .manifest
        .metadata
        .as_ref()
        .map_or_else(|| package.clone(), |m| m.name.clone());
    let (old, new) = (&current.version.version, &target.version);
    let mut notes = Vec::new();
    if moves {
        notes.push(format!(
            "This moves the app off {from_package}, signed by {}, to {package}, signed by {}. It stays pinned to {package} and never moves back.",
            from.signer, to.signer
        ));
    }
    let origins = sheet["frontend"]["newLoginOrigins"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !origins.is_empty() {
        notes.push(format!(
            "{new} names {} new web address(es) its sign-in may return to: {}. Pages there could act in this app as you.",
            origins.len(),
            join(&origins)
        ));
    }
    let added = sheet["outbound"]["added"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !added.is_empty() {
        notes.push(format!(
            "{new} declares {} new address(es) it would send data to: {}. It cannot reach them until they are approved too.",
            added.len(),
            join(&added)
        ));
    }
    if sheet["publisher"]["changed"] == json!(true) {
        notes.push("The release is signed by a different key than the one running now.".to_owned());
    }
    let author = to.manifest.metadata.as_ref().and_then(|m| m.author.clone());
    // Where data can go across the app and its members, before and after: a member's page
    // in a unit's sheet leaves it to the instance's.
    let unit = if member_of_unit {
        None
    } else {
        crate::egress::judged_update(node, &app, (&package, &target.version), (false, true)).await?
    };
    let mut points = vec![
        json!(if moves {
            format!(
                "{} moves from {from_package} {old} to {package} {new}, for everyone who uses it.",
                app.name
            )
        } else {
            format!(
                "{} moves from version {old} to {new}, for everyone who uses it.",
                app.name
            )
        }),
        json!(format!(
            "Until you approve, nothing changes: it keeps running {old}."
        )),
    ];
    let shown = app
        .deployment
        .as_ref()
        .and_then(|d| node.sys(|s| s.deployment_shown(d)));
    let mut attention = upgrade_attention(&sheet);
    if let Some(c) = &unit {
        points.push(json!(destinations_point(c, !app.links.is_empty())));
        attention.extend(unit_attention(c, &sheet));
    }
    let adds = if part == Part::Alone {
        crate::api::adds_to(node, &app, Some(&to_release)).await?
    } else {
        BTreeMap::new()
    };
    let created = crate::api::judge_adds(node, &app, &to_release, &adds).await?;
    points.splice(1..1, creates_points(&app.name, &created));
    let members_move = node.sys(|s| s.moves_members(&app, &to_release));
    let update = (!member_of_unit).then(|| {
        updates::update_section(
            node,
            &app,
            unit.as_ref(),
            &step,
            (old, new),
            Vec::new(),
            members_move,
        )
    });
    let mut model = json!({
        "kind": "upgrade",
        "update": update,
        "scope": {
            "kind": "app",
            "app": app_id,
            "name": app.name,
            "org": app.org,
        },
        "headline": if moves {
            format!("Move {name} from {from_package} {old} to {package} {new}")
        } else {
            format!("Upgrade {name} from {old} to {new}")
        },
        "title": format!("Update {} to version {new}", app.name),
        "points": points,
        "attention": attention,
        "unit": unit.as_ref().map(crate::egress::verdict_json),
        "app": { "name": name, "package": package },
        "deployment": shown,
        "offeredBy": shown.as_ref().map(offered_by),
        "publisher": {
            "name": author,
            "signer": to.signer,
            "keyChanged": from.signer != to.signer,
            "org": publisher_org(node, &package, &to.signer),
        },
        "before": format!(
            "Until you approve, the app keeps running {old}: only that code reads and changes its data."
        ),
        "after": format!(
            "Once you approve, {new}, signed by {}, runs on the app's existing data for everyone who uses it.",
            to.signer
        ),
        "notes": notes,
        "upgrade": sheet,
    });
    if let (true, Some(d)) = (node.sys(|s| s.handed_over_unseen(&app)), &shown) {
        model["takenOver"] = taken_over(d);
    }
    let action = if step == updates::ApprovalStep::First {
        Action::ApproveFirst {
            from: BTreeMap::from([(app_id.clone(), app.bundle.clone())]),
            app: app_id,
            package: Some(package.clone()),
            version: target.version.clone(),
            unit: false,
        }
    } else {
        Action::Upgrade {
            app: app_id,
            from_bundle: app.bundle,
            package,
            version: target.version.clone(),
            service,
            mpk: target.mpk.clone(),
            move_lineage: moves,
            adds,
        }
    };
    Ok((action, model))
}

/// A point for each member an upgrade of `instance` creates first.
fn creates_points<'a>(
    instance: &'a str,
    created: &'a BTreeMap<String, PackageRef>,
) -> impl Iterator<Item = Value> + 'a {
    created.iter().map(move |(member, at)| {
        json!(format!(
            "Creates {member} ({} {}) for {instance} first, which it then uses.",
            at.package, at.version
        ))
    })
}

/// An `upgradeUnit` request: the plan the route would carry out (`api::unit_plan`), and
/// one page with the instance's capability sheet and each moving member's, each built and
/// judged as a single upgrade's page is (`upgrade_request`).
async fn unit_upgrade_request(
    node: &Node,
    p: &Principal,
    account: &str,
    subject: UpgradeSubject,
) -> Result<(Action, Value), ApiError> {
    let app_id = node.canonical_app_id(&subject.app);
    // The instance's own target, as its single upgrade's page resolves it (a
    // deployment's offer when it names none).
    let (_, root) = upgrade_request(
        node,
        p,
        account,
        UpgradeSubject {
            app: app_id.clone(),
            to_version: subject.to_version.clone(),
            to_package: None,
        },
        Part::Instance,
    )
    .await?;
    let version = root["upgrade"]["to"]["version"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ApiError::internal("an upgrade sheet without its target"))?;
    let plan = crate::api::unit_plan(node, account, &app_id, &version).await?;
    let created = crate::api::judge_adds(node, &plan.app, &plan.target, &plan.adds).await?;
    let mut from = BTreeMap::from([(app_id.clone(), plan.app.bundle.clone())]);
    let mut pages = vec![root.clone()];
    for member in &plan.members {
        let Some(t) = plan.targets.get(&member.app_id) else {
            continue;
        };
        let (_, page) = upgrade_request(
            node,
            p,
            account,
            UpgradeSubject {
                app: member.app_id.clone(),
                to_version: Some(t.version.clone()),
                to_package: None,
            },
            Part::Member,
        )
        .await?;
        let _prev = from.insert(member.app_id.clone(), member.bundle.clone());
        pages.push(page);
    }
    let name = plan.app.name.clone();
    let others = pages.len() - 1;
    let mut points: Vec<Value> = pages.iter().map(|m| m["points"][0].clone()).collect();
    points.extend(creates_points(&plan.app.name, &created));
    points.push(json!(
        "Until you approve, nothing changes: every one of them keeps running its current version."
    ));
    let attention: Vec<Value> = pages
        .iter()
        .flat_map(|m| {
            let who = m["scope"]["name"].as_str().unwrap_or_default().to_owned();
            m["attention"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(move |mut a| {
                    if let Some(t) = a["text"].as_str() {
                        a["text"] = json!(format!("{who}: {t}"));
                    }
                    a
                })
        })
        .collect();
    let notes: Vec<Value> = pages
        .iter()
        .flat_map(|m| m["notes"].as_array().cloned().unwrap_or_default())
        .collect();
    // The whole unit moves: its egress after is the members' targets', classified once.
    let unit = crate::egress::judged_update(
        node,
        &plan.app,
        (&plan.target.package, &version),
        (true, true),
    )
    .await?;
    if let Some(c) = &unit {
        points.insert(points.len() - 1, json!(destinations_point(c, true)));
    }
    let mut attention = attention;
    if let Some(c) = &unit {
        attention.retain(|a| a["flag"] != "newDestinations");
        attention.extend(unit_attention(c, &root["upgrade"]));
    }
    // The approval of the whole unit's move, judged on its class over the members.
    let green = unit
        .as_ref()
        .is_some_and(|c| c.class == calimero_bundle::update::Class::Green);
    let running = node
        .release_of_app(&plan.app)
        .ok_or_else(|| ApiError::internal("a unit without its release"))?
        .at;
    let to_release = PackageRef {
        package: running.package.clone(),
        version: version.clone(),
        service: running.service.clone(),
        compute: false,
    };
    // The approval of the whole unit's move, of exactly its targets (as `upgrade-unit` and
    // apply judge it), so a unit red only through a member is approved first here too.
    let step = updates::approval_step(node, &plan.app, &to_release, &plan.targets, green, account)?;
    let moves: Vec<String> = pages
        .iter()
        .skip(1)
        .filter_map(|m| {
            Some(format!(
                "{} {} to {}",
                m["scope"]["name"].as_str()?,
                m["upgrade"]["from"]["version"].as_str()?,
                m["upgrade"]["to"]["version"].as_str()?
            ))
        })
        .collect();
    let update = updates::update_section(
        node,
        &plan.app,
        unit.as_ref(),
        &step,
        (&running.version, &version),
        moves,
        node.sys(|s| s.moves_members(&plan.app, &to_release)),
    );
    let mut model = root.clone();
    if let Some(o) = model.as_object_mut() {
        let _prev = o.insert("kind".into(), json!("upgradeUnit"));
        let _prev = o.insert(
            "unit".into(),
            json!(unit.as_ref().map(crate::egress::verdict_json)),
        );
        let _prev = o.insert("update".into(), update);
        let _prev = o.insert(
            "headline".into(),
            json!(match (others, created.len()) {
                (others, 0) => {
                    format!("Upgrade {name} and the {others} app(s) it created, in one approval")
                }
                (0, adds) => {
                    format!("Upgrade {name} and create the {adds} app(s) it now uses, in one approval")
                }
                (others, adds) => format!(
                    "Upgrade {name} and the {others} app(s) it created, and create {adds} more it now uses, in one approval"
                ),
            }),
        );
        let _prev = o.insert(
            "title".into(),
            json!(format!("Update {name} and the apps it uses")),
        );
        let _prev = o.insert("points".into(), json!(points));
        let _prev = o.insert("attention".into(), json!(attention));
        let _prev = o.insert("notes".into(), json!(notes));
        let _prev = o.insert(
            "apps".into(),
            json!(pages
                .iter()
                .map(|m| json!({ "scope": m["scope"], "headline": m["headline"], "upgrade": m["upgrade"] }))
                .collect::<Vec<_>>()),
        );
    }
    let action = if step == updates::ApprovalStep::First {
        Action::ApproveFirst {
            app: app_id,
            package: None,
            version,
            unit: true,
            from,
        }
    } else {
        Action::UpgradeUnit {
            app: app_id,
            version,
            targets: plan.targets,
            adds: plan.adds,
            from,
        }
    };
    Ok((action, model))
}

fn join(items: &[Value]) -> String {
    items
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A `delegate` request: the grant the route would make (`api::apps::delegation_plan`),
/// asked by the source app's own frontend (or an unbound session), on one page naming both
/// apps and every method the source would call as the person.
async fn delegate_request(
    node: &Node,
    p: &Principal,
    account: &str,
    subject: DelegateSubject,
) -> Result<(Action, Value), ApiError> {
    let source_id = node.canonical_app_id(&subject.app);
    let target_id = node.canonical_app_id(&subject.target);
    let (source, target, methods) =
        crate::api::apps::delegation_plan(node, account, &source_id, &target_id).await?;
    p.within(node, &source)?;
    let name = |a: &crate::types::AppRecord| {
        if a.name.is_empty() {
            a.app_id.clone()
        } else {
            a.name.clone()
        }
    };
    let (from, to) = (name(&source), name(&target));
    let granted: Vec<String> = node.sys(|s| {
        s.apps
            .delegations
            .get(account)
            .and_then(|g| g.get(&source_id))
            .and_then(|t| t.get(&target_id))
            .cloned()
            .unwrap_or_default()
    });
    let source_package = node.release_of_app(&source).map(|r| r.at.package);
    let target_package = node.release_of_app(&target).map(|r| r.at.package);
    let model = json!({
        "kind": "delegate",
        "scope": { "kind": "app", "app": source_id, "name": from, "org": source.org },
        "headline": format!("Let {from} use {to} as you"),
        "title": format!("Allow {from} to act as you in {to}"),
        "points": [
            format!(
                "When you use {from}, it may call {} of {to} as you: {to} sees you, not {from}, and applies your own permissions there.",
                if methods.len() == 1 { "one method".to_owned() } else { format!("{} methods", methods.len()) }
            ),
            format!("{to} still knows the call came through {from}, and decides for itself what to allow."),
            "It never confirms anything for you: a step that needs your passkey there still asks you.".to_owned(),
            "Until you approve, it calls only as itself. You can take this back at any time.".to_owned(),
        ],
        "attention": [],
        "app": { "name": from, "package": source_package },
        "before": format!("Until you approve, {from} calls {to} as itself, without your name."),
        "after": format!(
            "Once you approve, {from} may call these methods of {to} as you, when it acts for you. Taking it back needs no passkey."
        ),
        "notes": [],
        "delegate": {
            "source": { "app": source_id, "name": from, "package": source_package },
            "target": { "app": target_id, "name": to, "package": target_package },
            "methods": methods,
            "alreadyGranted": granted,
        },
    });
    Ok((
        Action::Delegate {
            source: source_id,
            target: target_id,
            methods,
            source_release: source.release.clone(),
        },
        model,
    ))
}

async fn outbound_request(
    node: &Node,
    account: &str,
    bound: Option<&str>,
    scope: &ScopeBody,
    subject: OutboundSubject,
) -> Result<(Action, Value), ApiError> {
    owner_holds(node, |g| g.outbound, "outbound approvals")?;
    let package = match (subject.package, bound) {
        (Some(p), Some(b)) if p != b => {
            return Err(ApiError::forbidden(
                "an app's frontend may ask only about its own package",
            ))
        }
        (Some(p), _) => p,
        (None, Some(b)) => b.to_owned(),
        (None, None) => {
            return Err(ApiError::bad_request(
                "BAD_REQUEST",
                "subject.package is required",
            ))
        }
    };
    let latest = crate::api::outbound_release_fresh(node, &package, account)
        .ok_or_else(|| ApiError::not_found("no such package"))?;
    crate::api::refuse_operator_managed(node, &package)?;
    let (scope, scope_json) = scope_of(node, account, scope)?;
    if let ReleaseScope::Org { org } = &scope {
        crate::api::refuse_egress_off(node, org)?;
    }
    let facts = release_facts(node, &package, &latest).await?;
    let declared: Vec<String> = latest.outbound.clone();
    let requested = match subject.prefixes {
        None => declared.clone(),
        Some(p) => p,
    };
    if requested.is_empty() || requested.len() > MAX_REQUESTED_PREFIXES {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("name between 1 and {MAX_REQUESTED_PREFIXES} prefixes"),
        ));
    }
    if let Some(p) = requested.iter().find(|p| !declared.contains(p)) {
        return Err(ApiError::bad_request(
            "NOT_DECLARED",
            &format!("{p} is not a prefix the package's latest release declares"),
        ));
    }
    let approved: Vec<String> = node.sys(|s| {
        let approvals = match &scope {
            ReleaseScope::Org { org } => s.orgs.records.get(org).map(|o| &o.outbound_approvals),
            ReleaseScope::Cluster => None,
        };
        approvals
            .and_then(|a| a.get(&facts.signer))
            .map(|a| a.prefixes.clone())
            .unwrap_or_default()
    });
    let new: Vec<&String> = requested.iter().filter(|p| !approved.contains(p)).collect();
    let whose = scope_words(&scope_json);
    let meta = facts.manifest.metadata.as_ref();
    let display = meta.map_or_else(|| package.clone(), |m| m.name.clone());
    let requested_hosts = hosts(requested.iter().map(String::as_str));
    let mut points = vec![format!(
        "{display} may send requests, with whatever data it puts in them, to {}. \
         Data sent there leaves your Calimero cluster.",
        phrase(&requested_hosts)
    )];
    let kept = hosts(
        requested
            .iter()
            .filter(|p| approved.contains(p))
            .map(String::as_str),
    );
    if !kept.is_empty() {
        points.push(format!("Already allowed: {}.", phrase(&kept)));
    }
    points.push(match scope_json["name"].as_str() {
        Some(org) => format!("This applies to every {display} app in the organization {org}."),
        None => format!("This applies to your own {display} apps."),
    });
    points.push(
        "Until you approve, it cannot reach these addresses. You can take this back later."
            .to_owned(),
    );
    let model = json!({
        "kind": "outbound",
        "scope": scope_json,
        "headline": format!("Let {package} send data to {} address(es)", requested.len()),
        "title": format!("Allow {display} to send data to {}", phrase(&requested_hosts)),
        "points": points,
        "attention": [],
        "app": { "name": display, "package": package },
        "publisher": {
            "name": meta.and_then(|m| m.author.clone()),
            "signer": facts.signer,
            "keyChanged": false,
            "org": publisher_org(node, &package, &facts.signer),
        },
        "before": format!(
            "Until you approve, apps of {package} in {whose} cannot send anything to these addresses."
        ),
        "after": format!(
            "Once you approve, the code of {package} (signed by {}) may send requests, and whatever data it puts in them, \
             to these addresses from the apps of {whose}. You can revoke this later.",
            facts.signer
        ),
        "notes": [],
        "outbound": {
            "package": package,
            "publisher": facts.signer,
            "release": latest.version,
            "requested": requested,
            "new": new,
            "alreadyApproved": approved,
            "declared": declared,
        },
    });
    Ok((
        Action::Outbound {
            scope,
            package,
            prefixes: requested,
            latest_mpk: latest.mpk.clone(),
        },
        model,
    ))
}

/// An organization's role as a person reads it.
const fn role_words(role: OrgRole) -> &'static str {
    match role {
        OrgRole::Guest => "a guest",
        OrgRole::Member => "a member",
        OrgRole::Admin => "an admin",
        OrgRole::Owner => "an owner",
    }
}

/// The names of `teams` in `org`, as the account may see them; an id where
/// the team is not one it sees.
fn team_names(node: &Node, org: &str, account: Option<&str>, teams: &[String]) -> Vec<String> {
    node.sys(|s| {
        let o = s.orgs.records.get(org);
        teams
            .iter()
            .map(|t| {
                o.and_then(|o| {
                    let seen = account.is_none_or(|a| o.sees_team(a, t));
                    seen.then(|| o.teams.get(t).map(|team| team.name.clone()))
                        .flatten()
                })
                .unwrap_or_else(|| t.clone())
            })
            .collect()
    })
}

/// The app team a `createOrg` asked from `package`'s frontend starts with:
/// that package and the display name of the newest release `account` may use (else its
/// id), when it has such a release and every node applies `CreateOrg { app_team }` alike;
/// `None` (a bare organization) else.
async fn org_app_team(
    node: &Node,
    account: &str,
    package: Option<&str>,
) -> Option<(String, String)> {
    let package = package?;
    let name = node.sys(|s| {
        let newest = s.newest_used(package, account)?;
        Some(
            newest
                .metadata
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(package)
                .to_owned(),
        )
    })?;
    Some((package.to_owned(), name))
}

async fn create_org_request(
    node: &Node,
    account: &str,
    subject: CreateOrgSubject,
    package: Option<&str>,
) -> Result<(Action, Value), ApiError> {
    let name = subject.name;
    crate::system::org_name_fits(&name).map_err(|why| ApiError::bad_request("BAD_REQUEST", why))?;
    let capabilities = subject.capabilities;
    if capabilities.is_some_and(|c| !crate::types::Org::defined_caps(c)) {
        return Err(crate::node::unknown_capabilities());
    }
    let team = org_app_team(node, account, package).await;
    let mut points = vec![json!(format!(
        "A new organization named {name} is created, and you are its owner."
    ))];
    if let Some((_, app)) = &team {
        points.push(json!(format!(
            "{app} is set up in it: its own team, open to everyone you add to the \
             organization, with you as its lead."
        )));
    }
    if let Some(bits) = capabilities {
        points.push(json!(match orgs::cap_list(bits) {
            Some(list) => format!("Members can {list}."),
            None =>
                "Members can do nothing beyond belonging to it until you say otherwise.".to_owned(),
        }));
    }
    points.push(json!(
        "The app that sent you here can then make its apps in it and use them. \
         Adding people, teams or invites still asks you here first."
    ));
    points.push(json!("Nothing is created until you approve."));
    let mut model = json!({
        "kind": "createOrg",
        "headline": format!("Create the organization {name}"),
        "title": format!("Create the organization {name}"),
        "points": points,
        "attention": [],
        "org": { "name": name },
        "appTeam": team.as_ref().map(|(package, app)| json!({ "package": package, "name": app })),
        "before": "Until you approve, no organization is created.",
        "after": format!(
            "Once you approve, the organization {name} exists with you as its owner. You can \
             rename or delete it later."
        ),
        "notes": [],
    });
    if let Some(bits) = capabilities {
        model["capabilities"] = json!({ "bits": bits, "names": orgs::cap_words(bits) });
    }
    Ok((
        Action::CreateOrg {
            name,
            app_team: team.map(|(package, _)| package),
            capabilities,
        },
        model,
    ))
}

async fn create_invite_request(
    node: &Node,
    account: &str,
    subject: CreateInviteSubject,
) -> Result<(Action, Value), ApiError> {
    let ttl_secs = subject.ttl_secs.unwrap_or(DEFAULT_INVITE_TTL);
    if ttl_secs == 0 || ttl_secs > MAX_INVITE_TTL {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("subject.ttlSecs is 1 to {MAX_INVITE_TTL}"),
        ));
    }
    if subject.teams.len() > MAX_INVITE_TEAMS {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("name at most {MAX_INVITE_TEAMS} teams"),
        ));
    }
    if subject
        .capabilities
        .is_some_and(|c| !crate::types::Org::defined_caps(c))
    {
        return Err(crate::node::unknown_capabilities());
    }
    let uses = subject.uses.unwrap_or(1).max(1);
    let org = subject.org;
    let (org_name, role, may_grant) = node
        .sys(|s| {
            let o = s.orgs.records.get(&org)?;
            let may = subject.capabilities.is_none_or(|c| o.may_grant(account, c));
            Some((o.name.clone(), o.role(account)?, may))
        })
        .ok_or_else(|| ApiError::not_found("no such organization"))?;
    // The rules `CreateInvite` applies, asked before anything is shown, so
    // nobody approves an invite the log would refuse.
    if subject.role > role || subject.role == OrgRole::Owner {
        return Err(ApiError::forbidden("cannot invite above your own role"));
    }
    if subject.all_apps && role < OrgRole::Admin {
        return Err(ApiError::forbidden(crate::system::ONLY_ADMINS_ALL_APPS));
    }
    if !may_grant {
        return Err(crate::node::cannot_grant_unheld());
    }
    let teams = team_names(node, &org, Some(account), &subject.teams);
    let role_text = role_words(subject.role);
    let joins = if teams.is_empty() {
        format!("{org_name} as {role_text}")
    } else {
        format!("{org_name} as {role_text}, in {}", phrase(&teams))
    };
    let expires = plain_date(now_secs() + ttl_secs);
    let mut points = vec![
        format!("Anyone who has this invite's link can join {joins}."),
        if uses == 1 {
            format!("One person can join with it, until {expires}.")
        } else {
            format!("Up to {uses} people can join with it, until {expires}.")
        },
        "The app that sent you here receives the link, to share it.".to_owned(),
    ];
    if subject.all_apps {
        points.push(format!(
            "Whoever joins also gets every app added to {org_name} later."
        ));
    }
    if let Some(bits) = subject.capabilities {
        points.push(capabilities_point("Whoever joins", bits));
        points.push("That replaces the organization's default for them.".to_owned());
    }
    points.push("You can revoke the invite before it is used.".to_owned());
    let model = json!({
        "kind": "createInvite",
        "scope": { "kind": "org", "org": org, "name": org_name },
        "headline": format!("Invite people to {joins}"),
        "title": format!("Invite people to {org_name}"),
        "points": points,
        "attention": [],
        "before": "Until you approve, no invite exists and nobody can join with one.",
        "after": format!("Once you approve, anyone with the link can join {joins}."),
        "notes": [],
        "invite": {
            "org": org,
            "role": subject.role,
            "teams": subject.teams,
            "teamNames": teams,
            "uses": uses,
            "ttlSecs": ttl_secs,
            "allApps": subject.all_apps,
            "capabilities": subject.capabilities,
        },
    });
    Ok((
        Action::CreateInvite {
            terms: InviteTerms {
                org,
                role: subject.role,
                teams: subject.teams,
                ttl_secs,
                uses,
                all_apps: subject.all_apps,
                capabilities: subject.capabilities,
            },
        },
        model,
    ))
}

fn accept_invite_request(
    node: &Node,
    p: &Principal,
    account: &str,
    subject: AcceptInviteSubject,
) -> Result<(Action, Value), ApiError> {
    let token = subject.token;
    if token.is_empty() || token.len() > MAX_INVITE_TOKEN_BYTES {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "subject.token is not an invite token",
        ));
    }
    let key = crate::proof::invite_key(&token);
    // A session on an instance's own site accepts an invite to that instance
    // alone: no organization's, no other instance's.
    let admitted = node.sys(|s| {
        let app = s.apps.app_invites.get(&key).map(|i| i.app.as_str());
        p.origin_admits(s, app)
    });
    if !admitted {
        return Err(instance_site_only());
    }
    let now = now_secs();
    if let Some(found) = app_invite_model(node, account, &key, now) {
        let model = found?;
        return Ok((
            Action::AcceptInvite {
                token: InviteToken(token),
            },
            model,
        ));
    }
    // The invite lives on its organization's tenant group once the control
    // plane is sharded: found there through root's routing directory.
    let invite_org = node.sys(|s| s.orgs.invite_org.get(&key).cloned());
    let read = |s: &crate::system::SystemState| {
        let inv = s.orgs.invites.get(&key)?;
        let o = s.orgs.records.get(&inv.org)?;
        Some((inv.clone(), o.name.clone(), o.role(account)))
    };
    let (invite, org_name, current) = match &invite_org {
        Some(org) => node.sys_org(org, read),
        None => node.sys(read),
    }
    .filter(|(inv, _, _)| inv.expires_at > now && inv.uses_left > 0)
    .ok_or_else(|| ApiError::not_found("no such invite, or it expired or was used up"))?;
    let teams = team_names(node, &invite.org, None, &invite.teams);
    let role_text = role_words(invite.role);
    let joins = if teams.is_empty() {
        format!("{org_name} as {role_text}")
    } else {
        format!("{org_name} as {role_text}, in {}", phrase(&teams))
    };
    let mut points = vec![format!("You join {joins}.")];
    if let Some(r) = current {
        points.push(format!(
            "You are {} of {org_name} already; you keep the higher of the two roles.",
            role_words(r)
        ));
    }
    points.push(format!(
        "{org_name}'s admins see you among its members, and you see its apps your role reaches."
    ));
    if invite.all_apps {
        points.push(format!("You also get every app added to {org_name} later."));
    }
    if let Some(bits) = invite.capabilities {
        points.push(capabilities_point("You", bits));
        points.push("That replaces the organization's default for you.".to_owned());
    }
    points.push("You can leave the organization later.".to_owned());
    let model = json!({
        "kind": "acceptInvite",
        "scope": { "kind": "org", "org": invite.org, "name": org_name },
        "headline": format!("Join {joins}"),
        "title": format!("Join {org_name}"),
        "points": points,
        "attention": [],
        "before": format!("Until you approve, you do not join {org_name}."),
        "after": format!("Once you approve, you are {role_text} of {org_name}."),
        "notes": [],
        "invite": {
            "org": invite.org,
            "role": invite.role,
            "teams": invite.teams,
            "teamNames": teams,
            "expiresAt": invite.expires_at,
            "allApps": invite.all_apps,
            "capabilities": invite.capabilities,
        },
    });
    Ok((
        Action::AcceptInvite {
            token: InviteToken(token),
        },
        model,
    ))
}

/// The page of an instance invite under `key`, if it is one: what is joined (the app, the
/// package it runs, its organization), as a guest. `None` for a key no instance invite has.
fn app_invite_model(
    node: &Node,
    account: &str,
    key: &str,
    now: u64,
) -> Option<Result<Value, ApiError>> {
    let org = node
        .sys(|s| {
            s.apps
                .app_invites
                .get(key)
                .and_then(|inv| s.apps.records.get(&inv.app))
                .map(|a| a.org.clone())
        })
        .and_then(|o| node.org_of(&o));
    let found = node.sys(|s| {
        let inv = s.apps.app_invites.get(key)?.clone();
        let app = s.apps.records.get(&inv.app)?;
        let o = org.as_ref();
        let org_name = o.map(|o| o.name.clone());
        let member = o.and_then(|o| o.role(account)).is_some();
        let allowed = member || s.guests_allowed(app, o);
        Some((inv, app.clone(), org_name, allowed, member))
    })?;
    let (inv, app, org_name, allowed, member) = found;
    if inv.expires_at <= now || inv.uses_left == 0 {
        return Some(Err(ApiError::not_found(
            "no such invite, or it expired or was used up",
        )));
    }
    if !allowed {
        return Some(Err(crate::node::rejected(
            crate::system::GUESTS_NOT_ALLOWED,
        )));
    }
    let package = app.release.as_ref().map(|r| r.package.clone());
    let org = org_name.unwrap_or_else(|| "an organization".to_owned());
    let of = package
        .as_deref()
        .map_or_else(String::new, |p| format!(" (an instance of {p})"));
    let joins = format!("{}{of} in {org}", app.name);
    // A member of the organization is named on the app as a member; anyone else is a guest.
    let points = if member {
        vec![
            format!("You are named on {joins}, as the member of {org} you are."),
            "Nothing else of yours changes: your role and teams stay as they are.".to_owned(),
        ]
    } else {
        vec![
            format!("You join {joins} as a guest: this app only, not the organization."),
            format!("You do not see {org}'s members, teams or other apps, and its admins can take you off this app."),
            "You can be removed from it at any time; nothing else of yours changes.".to_owned(),
        ]
    };
    let (headline, after) = if member {
        (
            format!("Join {joins}"),
            format!("Once you approve, you reach {}.", app.name),
        )
    } else {
        (
            format!("Join {joins} as a guest"),
            format!("Once you approve, you reach {} as a guest.", app.name),
        )
    };
    Some(Ok(json!({
        "kind": "acceptInvite",
        "scope": { "kind": "org", "org": app.org, "name": org },
        "headline": headline,
        "title": format!("Join {}", app.name),
        "points": points,
        "attention": [],
        "before": format!("Until you approve, you do not reach {}.", app.name),
        "after": after,
        "notes": [],
        "invite": {
            "app": app.app_id,
            "appName": app.name,
            "package": package,
            "org": app.org,
            "orgName": org,
            "guest": !member,
            "scope": inv.scope,
            "expiresAt": inv.expires_at,
        },
    })))
}

// ---------------------------------------------------------------- results

/// What `/result` answers for a request.
fn result_json(id: &str, r: &ConsentRequest) -> Value {
    json!(ConsentResult {
        request_id: id.to_owned(),
        kind: r.model["kind"].clone(),
        status: r.decision.label().to_owned(),
        decided_at: r.decision.at(),
        outcome: r.outcome.as_ref().map(|Outcome(made)| made.clone()),
    })
}

/// `GET /consent/{id}/result`: the decision, for the account that asked.
pub async fn result(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let p = signed_in(&node, &headers).await?;
    let account = p.account()?;
    if !is_request_id(&id) {
        return Err(unknown_request());
    }
    let ask = json!({ "id": id, "account": account, "package": p.only_package() });
    let path = "internal/consent/result";
    match crate::api::ask_holder(&node, &id, path, &ask, unknown_request).await? {
        None => Ok(Json(local_result(&node, &ask)?)),
        Some(v) => Ok(Json(v)),
    }
}

fn local_result(node: &Node, ask: &Value) -> Result<Value, ApiError> {
    let id = ask["id"].as_str().unwrap_or_default();
    let r = node.consent.get(id, now_secs())?;
    // Another account's request does not exist for this one, nor another
    // app's for a package-bound session or a package key.
    let package = ask["package"].as_str();
    if Some(r.account.as_str()) != ask["account"].as_str()
        || package.is_some_and(|p| r.package.as_deref() != Some(p))
    {
        return Err(unknown_request());
    }
    Ok(result_json(id, &r))
}

/// A peer asks for a request this node holds, on behalf of `account`.
/// The caller is an identified peer (`api::request_peer`), as on every other internal route: the
/// cluster secret alone, which an operator who ever held it keeps, reads no person's request.
pub async fn internal_result(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<axum::Extension<calimero_sealed::PeerKey>>,
    Json(ask): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let _peer = crate::api::request_peer(&node, &headers, key).await?;
    Ok(Json(local_result(&node, &ask)?))
}

// ---------------------------------------------------------------- the page

/// The relying party a consent page's step-up is checked against: the
/// cluster's own origins, and this cluster's nodes' own origins, which serve
/// the page. Never an app's.
pub(crate) fn relying_party(node: &Node) -> RelyingParty {
    let mut rp = crate::api::rp_step_up(node);
    for o in node.api_origins() {
        if !rp.origins.contains(&o) {
            rp.origins.push(o);
        }
    }
    rp
}

enum PageRoute {
    Page,
    Model,
    Approve,
    Decline,
    Open,
}

/// Outside the sealed channel and CORS: `GET /consent/{id}`, `GET
/// /consent/{id}/model`, `POST /consent/{id}/approve` and `POST
/// /consent/{id}/decline`. Everything else goes on to the node's routes.
pub async fn layer(State(node): State<Arc<Node>>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    // The updates page is a request too, at its own address.
    if let Some(id) = path.strip_prefix("/updates/") {
        let get = req.method() == Method::GET || req.method() == Method::HEAD;
        if get && is_request_id(id) {
            return page(&node, id);
        }
        return next.run(req).await;
    }
    let Some(rest) = path.strip_prefix("/consent/") else {
        return next.run(req).await;
    };
    let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let (get, post) = (
        req.method() == Method::GET || req.method() == Method::HEAD,
        req.method() == Method::POST,
    );
    let route = match tail {
        "" if get => PageRoute::Page,
        "model" if get => PageRoute::Model,
        "approve" if post => PageRoute::Approve,
        "decline" if post => PageRoute::Decline,
        "open" if post => PageRoute::Open,
        _ => return next.run(req).await,
    };
    if !is_request_id(id) {
        return next.run(req).await;
    }
    let id = id.to_owned();
    let answer = match route {
        PageRoute::Page => return page(&node, &id),
        PageRoute::Model => boxed(|| page_model(&node, &id)).await,
        PageRoute::Approve | PageRoute::Decline | PageRoute::Open => {
            match page_post(&node, req, MAX_CONSENT_BODY_BYTES).await {
                Err(e) => Err(e),
                Ok(body) if matches!(route, PageRoute::Approve) => {
                    boxed(|| approve(&node, &id, &body)).await
                }
                Ok(body) if matches!(route, PageRoute::Open) => {
                    boxed(|| open(&node, &id, &body)).await
                }
                Ok(_) => decline(&node, &id),
            }
        }
    };
    answered(answer)
}

/// The body of a POST from a page: refused unless it comes from the node's own origins, `413`
/// past `max` bytes.
pub(crate) async fn page_post(node: &Node, req: Request, max: usize) -> Result<Bytes, ApiError> {
    same_origin(node, req.headers())?;
    to_bytes(req.into_body(), max)
        .await
        .map_err(|_| ApiError::new(413, "TOO_LARGE", "body too large"))
}

/// A page route's answer as JSON, under the page headers.
pub(crate) fn answered(answer: Result<Value, ApiError>) -> Response {
    guarded(match answer {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    })
}

/// A POST from a page must come from the node's own origins: no other site
/// posts a decision. Only the page's own script posts here, and a browser
/// names the origin of a `fetch` POST; one that names none passes only as the
/// browser's own same-origin request (`Sec-Fetch-Site: same-origin`).
pub(crate) fn same_origin(node: &Node, headers: &HeaderMap) -> Result<(), ApiError> {
    let refused = || ApiError::forbidden("not from this node's own page");
    let Some(origin) = headers.get(header::ORIGIN) else {
        let fetch_site = headers.get("sec-fetch-site").map(HeaderValue::as_bytes);
        return if fetch_site == Some(b"same-origin".as_slice()) {
            Ok(())
        } else {
            Err(refused())
        };
    };
    let origin = origin.to_str().unwrap_or_default();
    if relying_party(node)
        .origins
        .iter()
        .any(|o| o.trim_end_matches('/') == origin)
    {
        Ok(())
    } else {
        Err(refused())
    }
}

/// The headers every page answer carries.
pub(crate) fn guarded(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    for (k, v) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_FRAME_OPTIONS, "DENY"),
        // Never over plain HTTP again once seen over TLS: a downgrade would
        // hand the page, and what it shows, to the network (browsers ignore
        // it on an `http` answer, so a development node is unaffected).
        (header::STRICT_TRANSPORT_SECURITY, "max-age=31536000"),
    ] {
        let _prev = h.insert(k, HeaderValue::from_static(v));
    }
    if !h.contains_key(header::CONTENT_SECURITY_POLICY) {
        let _prev = h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
        );
    }
    resp
}

/// The page itself: static, the same bytes for every request; it reads the
/// model with a script. A 404 for an unknown or expired request.
fn page(node: &Node, id: &str) -> Response {
    serve_page(node.consent.get(id, now_secs()).is_ok(), &PAGE)
}

/// A page's static bytes under its policy: `404` when the request it is for is not `found`.
pub(crate) fn serve_page(found: bool, (html, csp): &(String, String)) -> Response {
    let status = if found {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    };
    let mut resp = Response::new(Body::from(html.clone()));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    let _prev = h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(csp) {
        let _prev = h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    guarded(resp)
}

/// What the page renders: the model frozen at creation, the request's
/// decision, and the relying party the passkey is asked for.
fn model(node: &Node, id: &str) -> Result<Value, ApiError> {
    let r = node.consent.get(id, now_secs())?;
    let mut m = r.model.clone();
    if let Some(o) = m.as_object_mut() {
        let _prev = o.insert("requestId".into(), json!(id));
        let _prev = o.insert("status".into(), json!(r.decision.label()));
        let _prev = o.insert("decidedAt".into(), json!(r.decision.at()));
        let _prev = o.insert("rpId".into(), json!(node.config.rp_id));
        let _prev = o.insert("code".into(), json!(confirmation_code(id)));
        let verifier = node.config.attestation_verifier_url.as_deref().map(|base| {
            verifier_link(
                base,
                &node.config.public_url,
                &node.own_release(),
                node.config.attestation == crate::attest::Mode::Mock,
            )
        });
        let _prev = o.insert("verifier".into(), verifier.unwrap_or(Value::Null));
    }
    Ok(m)
}

/// [`model`], and for the unlocked updates page what it lists, read now
/// ([`updates::hub_model`]).
async fn page_model(node: &Node, id: &str) -> Result<Value, ApiError> {
    let mut m = model(node, id)?;
    let r = node.consent.get(id, now_secs())?;
    if let (Action::Updates { org }, Decision::Approved { .. }) = (&r.action, &r.decision) {
        let _caught_up = node.sys_fresh().await;
        m["locked"] = json!(false);
        m["updates"] = updates::hub_model(node, &r.account, org.as_deref()).await;
    }
    Ok(m)
}

/// The organizations the unlocked updates page lists for `account` on `node`.
#[cfg(feature = "testing")]
pub(crate) async fn updates_page_orgs(node: &Node, account: &str) -> Vec<String> {
    let model = updates::hub_model(node, account, None).await;
    let orgs = model["orgs"].as_array().into_iter().flatten();
    orgs.filter_map(|o| o["org"].as_str().map(str::to_owned))
        .collect()
}

/// `POST /consent/{id}/open { kind, subject }`: from the unlocked updates page `id`, an
/// update sheet (`upgrade`, `upgradeUnit`) or a policy change (`updatePolicy`) for its
/// account, returning to the updates page; answers where that page is.
async fn open(node: &Arc<Node>, id: &str, body: &[u8]) -> Result<Value, ApiError> {
    let r = node.consent.get(id, now_secs())?;
    if !r.is_hub() {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "only the updates page opens other requests",
        ));
    }
    if !matches!(r.decision, Decision::Approved { .. }) {
        return Err(ApiError::new(
            409,
            "LOCKED",
            "confirm it is you on the updates page first",
        ));
    }
    let body: updates::OpenBody = serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let base = Url::parse(&node.config.public_url)
        .map_err(|e| ApiError::internal(&format!("this node's public URL: {e}")))?;
    let back = base
        .join(&format!("updates/{id}"))
        .map_err(|e| ApiError::internal(&e.to_string()))?;
    updates::open(node, &r.account, back, body).await
}

// ---------------------------------------------------------------- verifier

/// The longest `--attestation-verifier-url` taken.
pub const MAX_VERIFIER_URL_BYTES: usize = 512;

/// The verifier's base URL as the node keeps it (`--attestation-verifier-url`):
/// `https` (`http` only for localhost), a host, no credentials, query or
/// fragment, at most [`MAX_VERIFIER_URL_BYTES`]; answered without a trailing
/// slash. `merod` refuses to start on anything else.
pub fn verifier_base(raw: &str) -> Result<String, String> {
    if raw.len() > MAX_VERIFIER_URL_BYTES {
        return Err(format!("is longer than {MAX_VERIFIER_URL_BYTES} bytes"));
    }
    let u = Url::parse(raw).map_err(|e| format!("is not an absolute URL: {e}"))?;
    let secure = u.scheme() == "https" || (u.scheme() == "http" && local_host(&u));
    if !secure {
        return Err("must be https (http only for localhost)".to_owned());
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err("has no host".to_owned());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("must not carry credentials".to_owned());
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err("must not have a query or a fragment".to_owned());
    }
    Ok(u.as_str().trim_end_matches('/').to_owned())
}

/// The page's link to the independent verifier for this node: mdma's shape,
/// `{base}/mero-tee?node_url=<public URL without trailing slash>&release_tag=mero-tee-v<release>`,
/// with the verifier's host to show beside it. `mock`: there is nothing to
/// verify, and the page says so instead of linking.
fn verifier_link(base: &str, public_url: &str, release: &str, mock: bool) -> Value {
    let mut url = match Url::parse(&format!("{base}/mero-tee")) {
        Ok(u) => u,
        // `base` passed `verifier_base`, so appending a path segment parses.
        Err(_) => return Value::Null,
    };
    let _pairs = url
        .query_pairs_mut()
        .append_pair("node_url", public_url.trim_end_matches('/'))
        .append_pair("release_tag", &format!("mero-tee-v{release}"));
    let host = match (url.host_str(), url.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_owned(),
        (None, _) => String::new(),
    };
    json!({ "url": url.as_str(), "host": host, "release": release, "mock": mock })
}

/// Where the page sends the person back: `returnTo` with the request and
/// its outcome.
fn redirect(r: &ConsentRequest, id: &str, result: &str) -> String {
    let mut u = r.return_to.clone();
    let _pairs = u
        .query_pairs_mut()
        .append_pair("request_id", id)
        .append_pair("result", result);
    u.into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApproveBody {
    #[serde(default)]
    confirm: Option<ConfirmBody>,
    /// The organization chosen on an install sheet that offered a choice (`chooseOrg`).
    #[serde(default)]
    org: Option<String>,
}

/// `req` with the organization chosen on its install sheet: one the account is a member of,
/// asked for exactly when the sheet offered a choice, so the passkey signs it as `org`.
fn with_chosen_org(
    node: &Node,
    mut req: ConsentRequest,
    org: Option<String>,
) -> Result<ConsentRequest, ApiError> {
    let offered = req.model["install"]["chooseOrg"].is_array();
    let account = req.account.clone();
    match (&mut req.action, org) {
        (Action::Install { install, .. }, Some(org)) if offered => {
            if !node.sys(|s| s.member_of(&org, &account)) {
                return Err(ApiError::not_found("no such organization"));
            }
            install.org = Some(org);
        }
        (Action::Install { .. }, None) if offered => {
            return Err(ApiError::bad_request(
                crate::api::apps::ORG_REQUIRED,
                "choose the organization this is for",
            ));
        }
        (_, Some(_)) => {
            return Err(ApiError::bad_request(
                "BAD_REQUEST",
                "this request has no organization to choose",
            ));
        }
        _ => {}
    }
    Ok(req)
}

/// The facts the page showed, checked again before the passkey is asked and
/// before the approval is written.
fn still_current(node: &Node, req: &ConsentRequest) -> Result<(), ApiError> {
    match &req.action {
        // The routes judge these on fresh state when they run.
        Action::Release { .. }
        | Action::CreateOrg { .. }
        | Action::CreateInvite { .. }
        | Action::AcceptInvite { .. }
        | Action::PublicLink(_) => Ok(()),
        Action::BytesEgress { app, org, .. } => {
            // Root's mirror can lag a move; the tenant's record cannot.
            let now = node.authoritative_app(app).map(|a| a.org);
            if now.as_ref() != Some(org) {
                return Err(stale("the app's organization"));
            }
            Ok(())
        }
        Action::Org(a) => orgs::still_current(node, a),
        Action::Updates { .. } => Ok(()),
        Action::Install { install, mpk } => {
            let now = node.sys(|s| {
                s.packages
                    .records
                    .get(&install.package)?
                    .versions
                    .get(install.version.as_deref()?)
                    .map(|v| v.mpk.clone())
            });
            if now.as_ref() != Some(mpk) {
                return Err(stale(&format!(
                    "{} {}",
                    install.package,
                    install.version.as_deref().unwrap_or_default()
                )));
            }
            Ok(())
        }
        Action::UpdatePolicy { org, app, own, .. } => {
            if node.sys(|s| s.policy_json(org, app.as_deref()))["own"] != *own {
                return Err(stale("the update policy"));
            }
            Ok(())
        }
        Action::ApproveFirst { from, .. } => {
            let moved = node.sys(|s| {
                from.iter()
                    .any(|(app, bundle)| s.apps.records.get(app).map(|a| &a.bundle) != Some(bundle))
            });
            if moved {
                return Err(stale("the release the app runs"));
            }
            Ok(())
        }
        Action::Delegate {
            source,
            source_release,
            ..
        } => {
            let now = node.sys(|s| s.apps.records.get(source).map(|a| a.release.clone()));
            if now.as_ref() != Some(source_release) {
                return Err(stale("the release the app runs"));
            }
            Ok(())
        }
        Action::UpgradeUnit { from, .. } => {
            let moved = node.sys(|s| {
                from.iter()
                    .any(|(app, bundle)| s.apps.records.get(app).map(|a| &a.bundle) != Some(bundle))
            });
            if moved {
                return Err(stale("an app of the unit's running release"));
            }
            Ok(())
        }
        Action::Upgrade {
            app,
            from_bundle,
            package,
            version,
            mpk,
            ..
        } => {
            let (bundle, target) = node.sys(|s| {
                (
                    s.apps.records.get(app).map(|a| a.bundle.clone()),
                    s.packages
                        .records
                        .get(package)
                        .and_then(|p| p.versions.get(version))
                        .map(|v| v.mpk.clone()),
                )
            });
            if bundle.as_ref() != Some(from_bundle) {
                return Err(stale("the app's running release"));
            }
            if target.as_ref() != Some(mpk) {
                return Err(stale(&format!("{package}@{version}")));
            }
            Ok(())
        }
        Action::Outbound {
            package,
            latest_mpk,
            ..
        } => {
            let latest =
                crate::api::outbound_release_fresh(node, package, &req.account).map(|v| v.mpk);
            if latest.as_ref() == Some(latest_mpk) {
                Ok(())
            } else {
                Err(stale(&format!("the latest release of {package}")))
            }
        }
    }
}

/// `POST /consent/{id}/approve`: without `confirm`, the route's own `412
/// CONFIRM_REQUIRED` over the request's frozen arguments; with it, the
/// approval, written as the request's account, and where to go next.
async fn approve(node: &Arc<Node>, id: &str, body: &[u8]) -> Result<Value, ApiError> {
    let body: ApproveBody = if body.is_empty() {
        ApproveBody {
            confirm: None,
            org: None,
        }
    } else {
        serde_json::from_slice(body)
            .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?
    };
    let now = now_secs();
    let req = node.consent.get(id, now)?;
    if req.decision != Decision::Pending {
        return Err(ApiError::new(
            409,
            "ALREADY_DECIDED",
            &format!("this request is {} already", req.decision.label()),
        ));
    }
    let (sys_index, _caught_up) = node.sys_fresh_index().await;
    // The facts the page counted live in the organization's own group: a stale page is
    // judged on it as of now, not on a replica that has not applied the latest change.
    node.require_fresh(req.action.org_read()).await?;
    still_current(node, &req)?;
    let req = with_chosen_org(node, req, body.org)?;
    let confirmed = body.confirm.is_some();
    // One approval at a time: the passkey's answer is taken once.
    if confirmed {
        let _r = node
            .consent
            .transition(id, &Decision::Pending, Decision::Deciding, now)?;
    }
    // An upgrade goes to its own function, not through `act`: `act`'s poll frame holds every
    // action's locals, and an upgrade that creates apps nests their creates below it, deeper
    // than a worker thread's stack in a debug build.
    let out = match &req.action {
        Action::Upgrade { .. } | Action::UpgradeUnit { .. } => {
            boxed(|| act_upgrade(node, &req, body.confirm, sys_index)).await
        }
        _ => act(node, &req, body.confirm, sys_index).await,
    };
    match out {
        Ok(Acted { shown, outcome }) => {
            let r = node.consent.decide(
                id,
                &Decision::Deciding,
                Decision::Approved { at: now_secs() },
                outcome,
                now_secs(),
            )?;
            Ok(json!({
                "status": "approved",
                "redirect": redirect(&r, id, "approved"),
                "result": shown,
            }))
        }
        Err(e) => {
            if confirmed {
                let _r =
                    node.consent
                        .transition(id, &Decision::Deciding, Decision::Pending, now_secs());
            }
            Err(e)
        }
    }
}

/// What an approval answers: what the page shows, and what the app that
/// asked reads from `/result` (`None`: nothing beyond the decision).
struct Acted {
    shown: Value,
    outcome: Option<Value>,
}

impl Acted {
    const fn shown(shown: Value) -> Self {
        Self {
            shown,
            outcome: None,
        }
    }
}

/// Run the request's route as its account, through the consent page.
/// `sys_index` is the index the approval's round named: the route's own
/// checks wait for it rather than run another round (`Node::sys_fresh_from`).
/// The principal the page acts as for `account`: this node vouches for the account, as for
/// a session it signed.
pub(crate) fn page_principal(node: &Node, account: &str, sys_index: Option<u64>) -> Principal {
    Principal {
        caller: Caller::Account {
            account: account.to_owned(),
        },
        session: None,
        api_key: None,
        issuer_release: Some(node.own_release()),
        consent_page: true,
        sys_index,
        joint_member: None,
    }
}

async fn act(
    node: &Arc<Node>,
    req: &ConsentRequest,
    confirm: Option<ConfirmBody>,
    sys_index: Option<u64>,
) -> Result<Acted, ApiError> {
    let p = page_principal(node, &req.account, sys_index);
    let account_subject = format!("account:{}", req.account);
    let Json(v) = match &req.action {
        Action::Org(a) => return boxed(|| orgs::act(node, &p, a, confirm)).await,
        Action::PublicLink(a) => return boxed(|| public_links::act(node, &p, a, confirm)).await,
        Action::BytesEgress { app, on, .. } => {
            return boxed(|| bytes_egress::act(node, &p, app, *on, confirm)).await
        }
        Action::Updates { org } => {
            // Nothing is logged: the passkey shows the list to the person on this page,
            // never to the app that holds its address.
            let args = json!({ "org": org });
            let _consent =
                boxed(|| consent(node, &p, &account_subject, "__view_updates", &args, confirm))
                    .await?;
            return Ok(Acted::shown(json!({ "unlocked": true })));
        }
        Action::Install { install, .. } => {
            // `POST /apps` takes no passkey; the page does, so the person (not the app that
            // sent them) creates it. Nothing is logged beyond what `POST /apps` logs.
            let args = json!({
                "name": install.name,
                "package": install.package,
                "version": install.version,
                "deployment": install.deployment,
                "org": install.org,
            });
            let _consent = boxed(|| {
                consent(
                    node,
                    &p,
                    &account_subject,
                    "__create_instance",
                    &args,
                    confirm,
                )
            })
            .await?;
            let v = boxed(|| {
                crate::api::apps::create_installed(node, &p, req.account.clone(), install.clone())
            })
            .await?;
            let outcome = json!({ "appId": v["appId"], "links": v["links"] });
            return Ok(Acted {
                shown: outcome.clone(),
                outcome: Some(outcome),
            });
        }
        Action::UpdatePolicy {
            org, app, policy, ..
        } => {
            boxed(|| {
                crate::api::set_upgrade_policy(node, &p, org, app.as_deref(), *policy, confirm)
            })
            .await?
        }
        Action::ApproveFirst {
            app,
            package,
            version,
            unit,
            ..
        } => {
            let record = node.app(app).await?;
            let package = package.as_deref();
            boxed(|| {
                crate::api::approve_upgrade(node, &p, &record, (package, version), *unit, confirm)
            })
            .await?
        }
        Action::CreateOrg {
            name,
            app_team,
            capabilities,
        } => {
            // `POST /orgs` takes no passkey; the page does, so the person
            // (not the app that sent them) creates it. Nothing is logged
            // beyond what `POST /orgs` logs, and with an app team the same
            // `CreateOrg` carries it: one approval, one entry.
            let mut args = json!({ "name": name });
            if let Some(package) = app_team {
                args["appTeam"] = json!(package);
            }
            if let Some(bits) = capabilities {
                args["capabilities"] = json!(bits);
            }
            let _consent =
                boxed(|| consent(node, &p, &account_subject, "__create_org", &args, confirm))
                    .await?;
            let Json(v) = boxed(|| {
                create_org(
                    node,
                    None,
                    req.account.clone(),
                    name.clone(),
                    None,
                    app_team.clone(),
                    *capabilities,
                )
            })
            .await?;
            return Ok(Acted {
                shown: v.clone(),
                outcome: Some(v),
            });
        }
        Action::CreateInvite { terms } => {
            let Json(v) = boxed(|| {
                create_invite(
                    node,
                    &p,
                    terms.org.clone(),
                    InviteBody {
                        role: terms.role,
                        teams: terms.teams.clone(),
                        ttl_secs: Some(terms.ttl_secs),
                        uses: Some(terms.uses),
                        all_apps: terms.all_apps,
                        capabilities: terms.capabilities,
                        confirm,
                    },
                )
            })
            .await?;
            // The token goes to the app that asked, over the sealed
            // `/result`, never in the page's answer, which travels in the
            // clear.
            return Ok(Acted {
                shown: json!({ "org": terms.org }),
                outcome: Some(v),
            });
        }
        Action::AcceptInvite { token } => {
            // `POST /invites/{token}/redeem` takes no passkey; the page does.
            let args = json!({ "inviteKey": crate::proof::invite_key(&token.0) });
            let _consent = boxed(|| {
                consent(
                    node,
                    &p,
                    &account_subject,
                    "__accept_invite",
                    &args,
                    confirm,
                )
            })
            .await?;
            let Json(v) = boxed(|| redeem_invite(node, req.account.clone(), &token.0)).await?;
            return Ok(Acted {
                shown: v.clone(),
                outcome: Some(v),
            });
        }
        Action::Release {
            scope,
            version,
            change,
        } => {
            let (approved, shown) = match change {
                ReleaseChange::Approve { policy_digest } => (true, Some(policy_digest.as_str())),
                ReleaseChange::Withdraw => (false, None),
            };
            boxed(|| {
                set_release_approval(
                    node,
                    &p,
                    scope.clone(),
                    ReleaseApprovalBody {
                        version: version.clone(),
                        approved,
                        confirm,
                    },
                    shown,
                )
            })
            .await?
        }
        Action::Delegate {
            source,
            target,
            methods,
            ..
        } => {
            // What the page listed is what is granted: the same methods, judged again now.
            let (_, _, now) =
                boxed(|| crate::api::apps::delegation_plan(node, &req.account, source, target))
                    .await?;
            if &now != methods {
                return Err(stale("the methods the app's release lists"));
            }
            boxed(|| crate::api::apps::delegate(node, &p, source, target, confirm)).await?
        }
        Action::Upgrade { .. } | Action::UpgradeUnit { .. } => {
            return boxed(|| act_upgrade(node, req, confirm, sys_index)).await
        }
        Action::Outbound {
            scope,
            package,
            prefixes,
            ..
        } => {
            boxed(|| {
                set_outbound_approval(
                    node,
                    &p,
                    scope.clone(),
                    OutboundApprovalBody {
                        package: package.clone(),
                        prefixes: calimero_primitives::outbound::OutboundSelection::Prefixes(
                            prefixes.clone(),
                        ),
                        replace: false,
                        confirm,
                    },
                )
            })
            .await?
        }
    };
    Ok(Acted::shown(v))
}

/// [`act`] for an upgrade of an app or a unit, which `approve` calls directly so that `act`'s
/// frame is not on the stack below an upgrade's nested creates.
async fn act_upgrade(
    node: &Arc<Node>,
    req: &ConsentRequest,
    confirm: Option<ConfirmBody>,
    sys_index: Option<u64>,
) -> Result<Acted, ApiError> {
    let p = page_principal(node, &req.account, sys_index);
    let Json(v) = match &req.action {
        Action::UpgradeUnit {
            app,
            version,
            targets,
            adds,
            ..
        } => {
            // What the page showed is what is approved: the same members to the same
            // releases, and the same apps created, judged again now.
            let plan = boxed(|| crate::api::unit_plan(node, &req.account, app, version)).await?;
            if &plan.targets != targets {
                return Err(stale("the releases the unit's apps would move to"));
            }
            if &plan.adds != adds {
                return Err(stale("the apps the upgrade would create"));
            }
            boxed(|| crate::api::upgrade_unit(node, &p, app, version, false, confirm)).await?
        }
        Action::Upgrade {
            app,
            package,
            version,
            service,
            move_lineage,
            adds,
            ..
        } => {
            // The apps the page said the upgrade creates are the ones it creates.
            let record = node.app_caught_up(app, p.sys_index).await?;
            let to = crate::system::PackageRef {
                package: package.clone(),
                version: version.clone(),
                service: service.clone(),
                compute: false,
            };
            if &boxed(|| crate::api::adds_to(node, &record, Some(&to))).await? != adds {
                return Err(stale("the apps the upgrade would create"));
            }
            boxed(|| {
                upgrade_app(
                    node,
                    &p,
                    app.clone(),
                    UpgradeBody {
                        package: Some(package.clone()),
                        version: Some(version.clone()),
                        service: service.clone(),
                        move_lineage: *move_lineage,
                        confirm,
                        ..UpgradeBody::default()
                    },
                    None,
                )
            })
            .await?
        }
        _ => unreachable!("act_upgrade is called for an upgrade only"),
    };
    Ok(Acted::shown(v))
}

/// `POST /consent/{id}/decline`: nothing is approved; the app learns so.
fn decline(node: &Node, id: &str) -> Result<Value, ApiError> {
    let now = now_secs();
    let r = node
        .consent
        .transition(id, &Decision::Pending, Decision::Declined { at: now }, now)?;
    Ok(json!({ "status": "declined", "redirect": redirect(&r, id, "declined") }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deployment_is_named_with_its_id_and_its_owner() {
        let shown = |owner: Value| json!({ "id": "d1", "name": "acme", "owner": owner });
        assert_eq!(
            offered_by(&shown(json!({ "kind": "org", "name": "Acme Labs" }))),
            json!({
                "title": "Offered by acme, run by the organization Acme Labs.",
                "detail": "Deployment d1",
            })
        );
        assert_eq!(
            offered_by(&shown(json!({ "kind": "account", "name": null })))["title"],
            "Offered by acme, run by an account no longer on this cluster."
        );
        let mut d = shown(json!({ "kind": "org", "name": "Globex" }));
        d["transferred"] = json!({ "from": { "kind": "account", "name": "dev" }, "at": "x" });
        assert_eq!(
            taken_over(&d),
            json!({
                "title": "acme has a new owner",
                "detail": "Now run by the organization Globex, who took it over from the account dev. They choose this app's updates from now on.",
            })
        );
    }

    fn request(account: &str, expires_at: u64) -> ConsentRequest {
        ConsentRequest {
            account: account.to_owned(),
            package: None,
            action: Action::Release {
                scope: ReleaseScope::Org { org: "o".into() },
                version: "1.0.0".into(),
                change: ReleaseChange::Approve {
                    policy_digest: "digest".into(),
                },
            },
            model: json!({ "kind": "release" }),
            return_to: Url::parse("https://app.example/back?x=1").unwrap(),
            expires_at,
            decision: Decision::Pending,
            outcome: None,
        }
    }

    fn release_with(services: Value) -> PackageVersion {
        serde_json::from_value(json!({
            "version": "1.0.0", "mpk": "m", "mpkSize": 1, "source": "upload",
            "services": services, "installedBy": "alice", "installedAt": 1
        }))
        .unwrap()
    }

    fn state_of(package: &str, releases: Value) -> crate::system::SystemState {
        let mut s = crate::system::SystemState::default();
        let record = serde_json::from_value(json!({
            "name": package, "signerId": "did:key:z", "owner": "alice", "versions": releases
        }))
        .unwrap();
        let _prev = s.packages.records.insert(package.to_owned(), record);
        s
    }

    #[test]
    fn the_outbound_page_picks_the_release_the_approval_applies_to() {
        // v1 is public; v2 predates `visibility` and Bob shares no organization with its installer.
        let s = state_of(
            "p",
            json!({
                "1.0.0": { "version": "1.0.0", "mpk": "a", "mpkSize": 1, "source": "registry",
                    "services": { "": "b1" }, "installedBy": "alice", "installedAt": 1,
                    "visibility": "public" },
                "2.0.0": { "version": "2.0.0", "mpk": "b", "mpkSize": 1, "source": "upload",
                    "services": { "": "b2" }, "installedBy": "alice", "installedAt": 2 },
            }),
        );
        let shown = s.newest_read("p", "bob", false).map(|v| v.version.clone());
        assert_eq!(shown.as_deref(), Some("1.0.0"));
    }

    #[test]
    fn a_card_is_of_the_service_named_or_the_only_one() {
        let one = release_with(json!({ "svc": "b1" }));
        assert_eq!(pick_service("p", &one, None).unwrap(), ("svc", "b1"));
        assert_eq!(pick_service("p", &one, Some("svc")).unwrap(), ("svc", "b1"));
        let unnamed = release_with(json!({ "": "b1" }));
        assert_eq!(pick_service("p", &unnamed, None).unwrap(), ("", "b1"));
        let two = release_with(json!({ "a": "b1", "b": "b2" }));
        assert_eq!(pick_service("p", &two, Some("b")).unwrap(), ("b", "b2"));
        let e = pick_service("p", &two, None).unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (400, "NO_SUCH_SERVICE"));
        assert!(
            e.message.contains("name one of [\"a\", \"b\"]"),
            "{}",
            e.message
        );
        let e = pick_service("p", &two, Some("c")).unwrap_err();
        assert!(e.message.contains("has no service c"), "{}", e.message);
    }

    #[test]
    fn an_accounts_new_request_replaces_its_undecided_one_and_each_decides_once() {
        let store = ConsentRequests::default();
        let now = 1_000;
        // One undecided request per account: a new one replaces it.
        let first = store.insert(7, request("alice", now + 10), now).unwrap();
        let id = store.insert(7, request("alice", now + 10), now).unwrap();
        assert!(is_request_id(&id), "{id}");
        assert!(id.starts_with("7."));
        assert_eq!(store.get(&first, now).unwrap_err().status, 404);
        // Not across accounts.
        let bobs = store.insert(7, request("bob", now + 10), now).unwrap();
        assert!(store.get(&id, now).is_ok());
        assert!(store.get(&bobs, now).is_ok());
        // Decided once: approve, then neither approve nor decline again.
        let r = store
            .transition(&id, &Decision::Pending, Decision::Deciding, now)
            .unwrap();
        assert_eq!(r.decision, Decision::Deciding);
        let e = store
            .transition(&id, &Decision::Pending, Decision::Declined { at: now }, now)
            .unwrap_err();
        assert_eq!(e.code, "ALREADY_DECIDED");
        let r = store
            .transition(
                &id,
                &Decision::Deciding,
                Decision::Approved { at: now },
                now,
            )
            .unwrap();
        assert_eq!(r.decision.label(), "approved");
        assert_eq!(
            redirect(&r, &id, "approved"),
            format!("https://app.example/back?x=1&request_id={id}&result=approved")
        );
        // The result outlives the request's own expiry, then goes.
        assert!(store.get(&id, now + 11).is_ok());
        let e = store.get(&id, now + CONSENT_RESULT_TTL + 1).unwrap_err();
        assert_eq!(e.status, 404);
        // An undecided request expires, and frees its account's slots.
        assert!(store
            .insert(7, request("alice", now + 20), now + 11)
            .is_ok());
    }

    #[test]
    fn the_node_holds_at_most_its_bound() {
        let store = ConsentRequests::default();
        for i in 0..MAX_CONSENT_REQUESTS {
            let _ = store.insert(1, request(&format!("a{i}"), 100), 0).unwrap();
        }
        let e = store.insert(1, request("late", 100), 0).unwrap_err();
        assert_eq!(e.status, 429);
    }

    /// The consent page's verifier link has the shape mdma's verifier reads, on a base checked by
    /// `verifier_base`.
    #[test]
    fn the_verifier_link_is_mdmas_shape_on_a_checked_base() {
        let base = verifier_base("https://verify.calimero.network/").unwrap();
        assert_eq!(base, "https://verify.calimero.network");
        assert_eq!(
            verifier_link(&base, "https://node-1.example:2528/", "2.3.131", false),
            json!({
                "url": "https://verify.calimero.network/mero-tee?node_url=https%3A%2F%2Fnode-1.example%3A2528&release_tag=mero-tee-v2.3.131",
                "host": "verify.calimero.network",
                "release": "2.3.131",
                "mock": false,
            })
        );
        // A base with a path keeps it; a local verifier names its port.
        let local = verifier_base("http://localhost:8080/v/").unwrap();
        assert_eq!(local, "http://localhost:8080/v");
        let link = verifier_link(&local, "http://127.0.0.1:2501", "1.0.0", true);
        assert_eq!(
            link["url"],
            "http://localhost:8080/v/mero-tee?node_url=http%3A%2F%2F127.0.0.1%3A2501&release_tag=mero-tee-v1.0.0"
        );
        assert_eq!(link["host"], "localhost:8080");
        assert_eq!(link["mock"], true);
        for bad in [
            "",
            "verify.calimero.network",
            "http://verify.calimero.network",
            "ftp://verify.calimero.network",
            "https://verify.calimero.network/?x=1",
            "https://verify.calimero.network/?",
            "https://verify.calimero.network/#top",
            "https://user:pw@verify.calimero.network",
            "javascript:alert(1)",
            "data:text/html,hi",
        ] {
            assert!(verifier_base(bad).is_err(), "{bad:?}");
        }
        let long = format!("https://v.example/{}", "a".repeat(MAX_VERIFIER_URL_BYTES));
        assert!(verifier_base(&long).is_err());
    }

    #[test]
    fn request_ids_are_checked_before_any_lookup() {
        assert!(is_request_id("1.AAAAAAAAAAAAAAAAAAAAAA"));
        assert!(!is_request_id("requests"));
        assert!(!is_request_id("1.short"));
        assert!(!is_request_id("x.AAAAAAAAAAAAAAAAAAAAAA"));
        assert!(!is_request_id("1.AAAAAAAAAAAAAAAAAAAA/A"));
    }

    #[test]
    fn the_page_allows_exactly_its_own_script_and_style() {
        let (html, csp) = &*PAGE;
        assert!(html.contains(PAGE_JS) && html.contains(PAGE_CSS));
        assert!(!html.contains("/*SCRIPT*/") && !html.contains("/*STYLE*/"));
        assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
        assert!(csp.contains("default-src 'none'"), "{csp}");
        assert!(!csp.contains("unsafe-inline"), "{csp}");
        assert!(csp.contains("connect-src 'self'"), "{csp}");
    }

    #[test]
    fn the_page_keeps_its_security_cues_in_the_main_view() {
        let main = PAGE_HTML
            .split("<details")
            .next()
            .expect("the page has a main view");
        for cue in [
            "Check your address bar shows <strong class=\"host\">",
            "id=\"code\"",
            "id=\"approve\"",
            "id=\"decline\"",
            "id=\"attention\"",
            "id=\"expires\"",
        ] {
            assert!(main.contains(cue), "{cue} is in the main view");
        }
        assert!(PAGE_HTML.contains("<summary>Details</summary>"));
        assert!(!PAGE_HTML.contains("https://"), "no external resource");
    }

    #[test]
    fn a_release_request_withdraws_only_when_it_says_so() {
        let parse = |subject: Value| {
            serde_json::from_value::<CreateBody>(json!({
                "kind": "release",
                "scope": "account",
                "subject": subject,
                "returnTo": "https://app.example/",
            }))
        };
        let withdraw = |subject: Value| match parse(subject).unwrap() {
            CreateBody::Release { subject, .. } => subject.withdraw,
            _ => unreachable!("parsed as a release request"),
        };
        assert!(
            !withdraw(json!({ "version": "1.0.0" })),
            "approval by default"
        );
        assert!(!withdraw(json!({ "version": "1.0.0", "withdraw": false })));
        assert!(withdraw(json!({ "version": "1.0.0", "withdraw": true })));
        assert!(parse(json!({ "version": "1.0.0", "withdraw": "yes" })).is_err());
        assert!(
            parse(json!({ "version": "1.0.0", "approved": false })).is_err(),
            "unknown fields are still refused"
        );
    }

    #[test]
    fn the_confirmation_code_is_the_documented_derivation() {
        // Vectors in docs/src/content/docs/protocol/consent-page.mdx.
        assert_eq!(confirmation_code("1.AAAAAAAAAAAAAAAAAAAAAA"), "R02-9P2");
        assert_eq!(confirmation_code("2.q7Xb3kR0fLzM8nW1yVt5cA"), "54E-429");
        let code = confirmation_code("7.abcdefghijklmnopqrstuv");
        assert_eq!(code.len(), 7);
        assert!(code.bytes().enumerate().all(|(i, b)| if i == 3 {
            b == b'-'
        } else {
            b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b)
        }));
    }

    #[test]
    fn plain_words_name_hosts_and_whose_data() {
        assert_eq!(
            host_of("https://api.openai.com/v1/embeddings"),
            "api.openai.com"
        );
        assert_eq!(host_of("not a url"), "not a url");
        assert_eq!(
            hosts([
                "https://a.example/x",
                "https://a.example/y",
                "https://b.example/"
            ]),
            ["a.example", "b.example"]
        );
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert_eq!(phrase(&s(&["a"])), "a");
        assert_eq!(phrase(&s(&["a", "b"])), "a and b");
        assert_eq!(phrase(&s(&["a", "b", "c"])), "a, b and c");
        assert_eq!(phrase(&s(&["a", "b", "c", "d", "e"])), "a, b, c and 2 more");
        assert_eq!(
            possessive(&json!({ "kind": "org", "name": "Acme" })),
            "Acme's"
        );
        assert_eq!(possessive(&json!({ "kind": "account" })), "your");
    }

    #[test]
    fn an_upgrade_flags_only_what_it_lets_in() {
        let quiet = json!({
            "from": { "version": "1.0.0" },
            "to": { "version": "1.1.0" },
            "migration": { "fromStateVersion": 1, "toStateVersion": 1 },
            "outbound": { "added": [] },
            "frontend": { "newLoginOrigins": [] },
            "methods": { "added": [{ "name": "get", "public": false }], "removed": [], "changed": [] },
            "publisher": { "changed": false },
        });
        assert!(upgrade_attention(&quiet).is_empty(), "no new permissions");
        let loud = json!({
            "from": { "version": "1.0.0" },
            "to": { "version": "2.0.0" },
            "migration": { "fromStateVersion": 1, "toStateVersion": 2 },
            "outbound": { "added": ["https://api.openai.com/v1/", "https://api.openai.com/v2/"] },
            "frontend": { "newLoginOrigins": ["https://beta.example"] },
            "methods": {
                "added": [{ "name": "stats", "public": true }],
                "removed": ["export_all"],
                "changed": [
                    { "name": "count", "from": { "public": false }, "to": { "public": true } },
                    { "name": "list", "from": { "public": true }, "to": { "public": true, "confirm": true } },
                ],
            },
            "publisher": { "changed": true },
        });
        let flags = upgrade_attention(&loud);
        let names: Vec<&str> = flags.iter().filter_map(|f| f["flag"].as_str()).collect();
        assert_eq!(
            names,
            [
                "sendsData",
                "newSignIn",
                "newPublic",
                "stateVersion",
                "removesFeatures",
                "newPublisherKey"
            ]
        );
        assert_eq!(flags[0]["items"], json!(["api.openai.com"]), "hosts only");
        assert_eq!(
            flags[2]["items"],
            json!(["count", "stats"]),
            "newly public only"
        );
        assert_eq!(
            flags[3]["text"],
            "Declares its stored data at version 2 (now 1), but an update runs no migration: \
             2.0.0 reads the data 1.0.0 left as it is."
        );
    }

    #[test]
    fn a_policy_digest_is_stable_and_covers_every_register() {
        let mut profiles = BTreeMap::new();
        let _prev = profiles.insert(
            "gcp-small".to_owned(),
            calimero_tee_release::ProfileMeasurements {
                allowed_mrtd: vec!["aa".into()],
                allowed_rtmr0: vec![],
                allowed_firmware: vec![],
                allowed_rtmr1: vec!["bb".into()],
                allowed_rtmr2: vec!["cc".into()],
                allowed_rtmr3: vec!["dd".into()],
                allowed_tcb_statuses: vec![],
            },
        );
        let r = calimero_tee_release::NodeRelease {
            version: "1.2.3".into(),
            profiles,
        };
        let a = policy_digest(&r);
        assert_eq!(a, policy_digest(&r.clone()));
        let mut other = r;
        if let Some(p) = other.profiles.get_mut("gcp-small") {
            p.allowed_rtmr3 = vec!["ee".into()];
        }
        assert_ne!(a, policy_digest(&other));
    }

    /// A one-profile release with the given pairs.
    fn pinned_release(pairs: Vec<(String, String)>) -> calimero_tee_release::NodeRelease {
        let mut profiles = BTreeMap::new();
        let _prev = profiles.insert(
            "gcp-small".to_owned(),
            calimero_tee_release::ProfileMeasurements {
                allowed_mrtd: vec!["aa".into()],
                allowed_rtmr0: vec!["a0".into()],
                allowed_firmware: pairs,
                allowed_rtmr1: vec!["bb".into()],
                allowed_rtmr2: vec!["cc".into()],
                allowed_rtmr3: vec!["dd".into()],
                allowed_tcb_statuses: vec![],
            },
        );
        calimero_tee_release::NodeRelease {
            version: "1.2.3".into(),
            profiles,
        }
    }

    #[test]
    fn a_release_without_pairs_keeps_its_pinned_digest() {
        assert_eq!(
            policy_digest(&pinned_release(vec![])),
            "7b1631331bd9ea1eac32661aea094a6bab580090b692c767a7799cd96c95722c"
        );
    }

    #[test]
    fn a_release_with_pairs_has_a_pinned_digest() {
        assert_eq!(
            policy_digest(&pinned_release(vec![("aa".into(), "a0".into())])),
            "f1f8ddf423e51fd0d6f0cb3c080933a45c6d3915599e04efaab2fafe81b724ce"
        );
    }

    #[test]
    fn a_policy_digest_covers_firmware_pairs_not_just_their_values() {
        let release = |pairs: Vec<(String, String)>| {
            let mut profiles = BTreeMap::new();
            let _prev = profiles.insert(
                "gcp-small".to_owned(),
                calimero_tee_release::ProfileMeasurements {
                    allowed_mrtd: vec!["m1".into(), "m2".into()],
                    allowed_rtmr0: vec!["r1".into(), "r2".into()],
                    allowed_firmware: pairs,
                    allowed_rtmr1: vec!["bb".into()],
                    allowed_rtmr2: vec!["cc".into()],
                    allowed_rtmr3: vec!["dd".into()],
                    allowed_tcb_statuses: vec![],
                },
            );
            calimero_tee_release::NodeRelease {
                version: "1.2.3".into(),
                profiles,
            }
        };
        let pair = |m: &str, r: &str| (m.to_owned(), r.to_owned());
        let straight = release(vec![pair("m1", "r1"), pair("m2", "r2")]);
        let crossed = release(vec![pair("m1", "r2"), pair("m2", "r1")]);
        assert_ne!(policy_digest(&straight), policy_digest(&crossed));
        assert_ne!(policy_digest(&straight), policy_digest(&release(vec![])));
    }
}
