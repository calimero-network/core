//! System commands for release approvals, release deadlines, outbound approvals and the
//! egress switch.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either
//! is one call to a function of its own, in the order of the arms, and each
//! refusal of this area's own rules is a named [`Rejection`] below.
//!
//! This area owns its tables ([`Approvals`]): the operator's outbound approvals, the packages
//! it manages, release deadlines and approved releases.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::*;

/// The approvals area's tables. [`SystemState`] holds them flattened (`approvals`), so the state's rows
/// and its JSON are what they were when these were its own fields: each keeps its row name.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approvals {
    /// When the operator holds outbound approvals ([`Governance::outbound`]):
    /// what it approved, by package signer, for every app.
    #[serde(default)]
    pub operator_outbound: TrackedMap<String, crate::types::OutboundApproval>,
    /// The operator's end-of-new-work deadlines (`SetReleaseDeadline`): mero-tee
    /// release -> Unix seconds. From a release's deadline on, an organization
    /// or account whose newest approved release is older creates, installs
    /// and upgrades nothing until it approves that release or a newer one
    /// ([`SystemState::stalled`]); its apps keep running, and no data moves.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub release_deadlines: TrackedMap<String, u64>,
    /// When the operator holds release approvals ([`Governance::releases`]):
    /// the mero-tee releases it approved to hold every app's data.
    #[serde(default)]
    pub operator_releases: Tracked<BTreeSet<String>>,
    /// The packages the operator manages (`SetManagedPackage`): package -> the signer it
    /// manages it as. While a package's pinned signer is that one, only the operator's
    /// approval ([`Self::operator_outbound`]) lets its apps call out, in every organization
    /// and whatever [`Governance::outbound`] says, and no organization approves it.
    ///
    /// Spec: [Packages the operator manages](https://calimero-network.github.io/core/protocol/governance/#packages-the-operator-manages)
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub managed_packages: TrackedMap<String, String>,
}

impl Approvals {
    /// Read `store`: each field as it holds it ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.operator_outbound = TrackedMap::load(store, "operator_outbound");
        self.release_deadlines = TrackedMap::load(store, "release_deadlines");
        self.operator_releases = Tracked::load(store, "operator_releases");
        self.managed_packages = TrackedMap::load(store, "managed_packages");
    }

    /// Hand what changed to `store` ([`SystemState::flush`]).
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.operator_outbound.flush("operator_outbound", store);
        self.release_deadlines.flush("release_deadlines", store);
        self.operator_releases.flush("operator_releases", store);
        self.managed_packages.flush("managed_packages", store);
    }

    /// Every row of these fields, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.operator_outbound.write_all("operator_outbound", out);
        self.release_deadlines.write_all("release_deadlines", out);
        self.operator_releases.write("operator_releases", out);
        self.managed_packages.write_all("managed_packages", out);
    }
}

/// What `SetEgress` answers: the switch as set, the organization's own, and the instance when
/// one was named.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressSet {
    pub org: OrgId,
    pub egress: bool,
    pub org_egress_off: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<AppId>,
}

/// What a release approval answers (`#ApprovedReleases`): the releases the scope approves now.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedReleases {
    pub approved_releases: BTreeSet<String>,
}

/// What `SetReleaseDeadline` answers (`#Deadlines`): every deadline after the change.
#[derive(Debug, Serialize, Deserialize)]
pub struct Deadlines {
    pub deadlines: Vec<VersionDeadline>,
}

/// One release deadline: `after` RFC 3339, `afterSecs` Unix seconds.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionDeadline {
    pub version: String,
    pub after: String,
    pub after_secs: u64,
}

/// What `SetManagedPackage` answers, and `GET /ops/managed-packages`: every package the
/// operator manages after the change, by name, with the signer it manages it as.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedPackages {
    pub managed_packages: BTreeMap<String, String>,
}

/// What an outbound approval answers (`#OutboundApproved`): the approval the scope holds now
/// for the package's publisher.
#[derive(Debug, Serialize, Deserialize)]
pub struct OutboundApproved {
    pub signer: String,
    pub approval: crate::types::OutboundApproval,
}

// This area's refusals. Each is `400 REJECTED`, the kind the bare message it
// names was answered with; the message is what a client reads.

/// The operator's release approval on a cluster whose owners approve releases.
const RELEASES_BY_OWNERS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this cluster's releases are approved by each app's owner",
);
/// An owner's release approval on a cluster whose operator approves releases.
const RELEASES_BY_OPERATOR: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this cluster's releases are approved by its operator",
);
/// Withdrawing the only approved release, which would leave the apps unrestricted.
const LAST_RELEASE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the last approved release cannot be withdrawn",
);
/// A deadline for something other than a semver release of at most
/// [`MAX_RELEASE_VERSION_BYTES`].
const BAD_DEADLINE_VERSION: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a deadline names a semver release of at most 64 bytes",
);
/// A new deadline past [`MAX_RELEASE_DEADLINES`].
const TOO_MANY_DEADLINES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "too many release deadlines; lift an old one first",
);
/// A release approval of the cluster's scope, which is `SetOperatorRelease`'s.
const OPERATOR_USES_ITS_OWN: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the operator uses SetOperatorRelease",
);
/// A release approval by someone without `APPROVE_RELEASES` in the organization.
const NEEDS_APPROVE_RELEASES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "approving releases needs APPROVE_RELEASES in the organization",
);
/// An owner's outbound approval on a cluster whose operator approves outbound hosts.
const OUTBOUND_BY_OPERATOR: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this cluster's outbound hosts are approved by its operator",
);
/// The operator's outbound approval on a cluster whose owners approve outbound hosts.
const OUTBOUND_BY_OWNERS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this cluster's outbound hosts are approved by each app's owner",
);
/// A package managed as a signer that is not its pinned one.
const NOT_ITS_SIGNER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the package's releases are signed by another signer",
);
/// A new managed package past [`MAX_MANAGED_PACKAGES`].
const TOO_MANY_MANAGED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "too many managed packages; stop managing one first",
);
/// An outbound approval by someone without org-wide `MANAGE_APPLICATION`.
const NEEDS_MANAGE_APPLICATION: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "approving outbound hosts needs MANAGE_APPLICATION in the organization",
);
/// Approved prefixes that are not https URL prefixes, or too many.
const BAD_PREFIXES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an approved prefix is not an https URL prefix, or too many",
);
/// The egress switch turned by someone neither the organization's owner nor an admin.
const ONLY_ADMINS_SWITCH_EGRESS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the organization's owner or an admin turns its egress off or on",
);
/// An instance's egress switch for an app that is not in the organization.
const NO_SUCH_APP_IN_ORG: Rejection =
    Rejection::new(RejectionKind::Rejected, "no such app in the organization");

/// Judge the proof a command of this area carries ([`super::authorize`]).
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        SystemCmd::SetReleaseApproval {
            scope,
            version,
            approved,
            actor,
            consent,
            ..
        } => {
            let proven = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            release_stated(
                proofs,
                proven,
                &scope_subject(scope, actor),
                version,
                *approved,
            )
        }
        SystemCmd::SetOperatorRelease {
            version,
            approved,
            proof,
        } => {
            let proven = proofs.fresh(proofs.operator(proof)?)?;
            release_stated(proofs, proven, "cluster", version, *approved)
        }
        SystemCmd::SetOutboundApproval {
            scope,
            package,
            selection,
            replace,
            actor,
            consent,
            at_sign_in: None,
            ..
        } => authorize_outbound(proofs, scope, package, selection, *replace, actor, consent),
        SystemCmd::SetOutboundApproval {
            scope: ReleaseScope::Org { org },
            package,
            selection,
            replace,
            actor,
            consent,
            at_sign_in: Some(at),
            ..
        } => {
            let stated = |follow_up: &crate::types::SignInFollowUp| match follow_up {
                crate::types::SignInFollowUp::ApproveOutbound {
                    org: o,
                    package: p,
                    prefixes,
                    replace: r,
                    ..
                } => {
                    o == org
                        && p == package
                        && r == replace
                        && *selection
                            == calimero_primitives::outbound::OutboundSelection::Prefixes(
                                prefixes.clone(),
                            )
                }
            };
            authorize_at_sign_in(proofs, actor, consent, *at, &stated)
        }
        // The operator signs its own approvals; a sign-in is an account's.
        SystemCmd::SetOutboundApproval { .. } => Err(CONSENT_FOR_ANOTHER_CHANGE),
        SystemCmd::SetManagedPackage {
            package,
            signer,
            managed,
            proof,
        } => proofs.operator_signed(proof, "__manage_package", &|args| {
            *args == managed_package_args(package, signer, *managed)
        }),
        SystemCmd::SetEgress {
            org,
            app,
            egress,
            actor,
            consent,
            ..
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            proofs.states(&statement, &format!("org:{org}"), "__set_egress", &|args| {
                *args == egress_args(app.as_deref(), *egress)
            })?;
            Ok(Some(used))
        }
        SystemCmd::SetReleaseDeadline {
            version,
            after,
            proof,
        } => {
            let (statement, used) = proofs.fresh(proofs.operator(proof)?)?;
            proofs.states(&statement, "cluster", "__release_deadline", &|args| {
                args["version"] == json!(version) && args["after"] == json!(after)
            })?;
            Ok(Some(used))
        }
        _ => Ok(None),
    }
}

/// A proven statement approves (or withdraws) `version` on `subject`.
fn release_stated(
    proofs: &Proofs<'_>,
    (statement, used): (crate::proof::Statement, String),
    subject: &str,
    version: &str,
    approved: bool,
) -> Result<Option<String>, Rejection> {
    let method = if approved {
        "__approve_release"
    } else {
        "__withdraw_release"
    };
    proofs.states(&statement, subject, method, &|args| {
        args["version"] == json!(version)
    })?;
    Ok(Some(used))
}

/// A `SetOutboundApproval`: the operator's signature for the cluster's scope,
/// else the actor's consent, over the package, the prefixes and whether they
/// replace the approval.
fn authorize_outbound(
    proofs: &Proofs<'_>,
    scope: &ReleaseScope,
    package: &str,
    selection: &calimero_primitives::outbound::OutboundSelection,
    replace: bool,
    actor: &str,
    consent: &Value,
) -> Result<Option<String>, Rejection> {
    let (statement, used) = if *scope == ReleaseScope::Cluster {
        proofs.fresh(proofs.operator(consent)?)?
    } else {
        proofs.fresh(proofs.consent_of(actor, consent)?)?
    };
    proofs.states(
        &statement,
        &scope_subject(scope, actor),
        "__approve_outbound",
        &|args| {
            args["package"] == json!(package)
                && args["prefixes"] == json!(selection)
                && args["replace"].as_bool().unwrap_or(false) == replace
        },
    )?;
    Ok(Some(used))
}

/// A command a sign-in's passkey approved with it: the actor's consent, by a verified user,
/// over `session / __sign_in` whose `then[at]` is what `stated` accepts. Marked used apart
/// from the sign-in's own mark, so the session and each follow-up apply once each.
fn authorize_at_sign_in(
    proofs: &Proofs<'_>,
    actor: &str,
    consent: &Value,
    at: usize,
    stated: &dyn Fn(&crate::types::SignInFollowUp) -> bool,
) -> Result<Option<String>, Rejection> {
    let (statement, signed_in) = proofs.consent_of(actor, consent)?;
    let mark = format!("sign-in-then\0{signed_in}\0{at}");
    let used = hex::encode(calimero_identity::sha256(mark.as_bytes()));
    let (statement, used) = proofs.fresh((statement, used))?;
    proofs.states(&statement, "session", "__sign_in", &|args| {
        args["then"]
            .get(at)
            .and_then(|f| serde_json::from_value(f.clone()).ok())
            .is_some_and(|f| stated(&f))
    })?;
    Ok(Some(used))
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let state = &mut *m.state;
    match cmd {
        SystemCmd::SetOperatorRelease {
            version, approved, ..
        } => set_operator_release(state, version, approved),
        SystemCmd::SetReleaseDeadline { version, after, .. } => {
            set_release_deadline(state, version, after)
        }
        SystemCmd::SetReleaseApproval {
            scope,
            version,
            approved,
            actor,
            standing,
            ..
        } => set_release_approval(
            state,
            &scope,
            version,
            approved,
            (&actor, standing.as_deref()),
        ),
        SystemCmd::SetOutboundApproval {
            scope,
            package,
            selection,
            replace,
            actor,
            standings,
            reads_version,
            ..
        } => set_outbound_approval(
            state,
            &scope,
            (&package, reads_version.as_deref()),
            &selection,
            replace,
            (&actor, &SystemState::judged_orgs(standings)),
        ),
        SystemCmd::SetManagedPackage {
            package,
            signer,
            managed,
            ..
        } => set_managed_package(state, package, signer, managed),
        SystemCmd::SetEgress {
            org,
            app,
            egress,
            actor,
            standing,
            ..
        } => set_egress(state, org, app, egress, (&actor, standing.as_deref())),
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached approvals::apply"),
    }
}

/// The operator approves (or withdraws) a release, where it approves them.
fn set_operator_release(
    state: &mut SystemState,
    version: String,
    approved: bool,
) -> Result<Value, Rejection> {
    if state.governance().releases != Authority::Operator {
        return Err(RELEASES_BY_OWNERS);
    }
    let releases = &mut state.approvals.operator_releases;
    approve_or_withdraw(releases, version, approved)?;
    Ok(json!(ApprovedReleases {
        approved_releases: releases.clone()
    }))
}

/// Add `version` to an approved set, or take it out; never the last one, as
/// an empty set would leave the apps unrestricted.
fn approve_or_withdraw(
    releases: &mut BTreeSet<String>,
    version: String,
    approved: bool,
) -> Result<(), Rejection> {
    if approved {
        let _new = releases.insert(version);
        return Ok(());
    }
    if releases.len() == 1 && releases.contains(&version) {
        return Err(LAST_RELEASE);
    }
    let _gone = releases.remove(&version);
    Ok(())
}

/// Set (or, with no time, lift) a release's deadline. Closed input: a semver
/// release, so it orders against the approved ones; a bounded number of them.
fn set_release_deadline(
    state: &mut SystemState,
    version: String,
    after: Option<u64>,
) -> Result<Value, Rejection> {
    if version.len() > MAX_RELEASE_VERSION_BYTES || semver::Version::parse(&version).is_err() {
        return Err(BAD_DEADLINE_VERSION);
    }
    match after {
        Some(at) => {
            if !state.approvals.release_deadlines.contains_key(&version)
                && state.approvals.release_deadlines.len() >= MAX_RELEASE_DEADLINES
            {
                return Err(TOO_MANY_DEADLINES);
            }
            let _prev = state.approvals.release_deadlines.insert(version, at);
        }
        None => {
            let _gone = state.approvals.release_deadlines.remove(&version);
        }
    }
    Ok(json!(Deadlines {
        deadlines: state.deadlines_json()
    }))
}

/// An organization approves (or withdraws) a release, where owners approve
/// them: an `APPROVE_RELEASES` holder.
fn set_release_approval(
    state: &mut SystemState,
    scope: &ReleaseScope,
    version: String,
    approved: bool,
    (actor, standing): (&str, Option<&Org>),
) -> Result<Value, Rejection> {
    if state.governance().releases == Authority::Operator {
        return Err(RELEASES_BY_OPERATOR);
    }
    let releases = match scope {
        ReleaseScope::Cluster => return Err(OPERATOR_USES_ITS_OWN),
        ReleaseScope::Org { org } => {
            if !state.approves_releases_at(state.org_judged(org, standing), actor) {
                return Err(NEEDS_APPROVE_RELEASES);
            }
            let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
            &mut organization.approved_releases
        }
    };
    approve_or_withdraw(releases, version, approved)?;
    Ok(json!(ApprovedReleases {
        approved_releases: releases.clone()
    }))
}

/// Approve outbound prefixes for a package's signer, merged into the
/// approval the scope holds: the party governance names, an org-wide
/// `MANAGE_APPLICATION` holder for an organization whose egress is on. A package the operator
/// manages is the operator's alone, at the cluster's scope, whatever governance says.
fn set_outbound_approval(
    state: &mut SystemState,
    scope: &ReleaseScope,
    (package, reads_version): (&str, Option<&str>),
    selection: &calimero_primitives::outbound::OutboundSelection,
    replace: bool,
    (actor, judged): (&str, &BTreeMap<OrgId, Org>),
) -> Result<Value, Rejection> {
    let record = state.packages.records.get(package).ok_or(NO_SUCH_PACKAGE)?;
    let signer = record.signer_id.clone();
    let managed = state.operator_manages(package, &signer);
    if managed && *scope != ReleaseScope::Cluster {
        return Err(crate::system::OPERATOR_MANAGED);
    }
    // The newest release the actor reads (the operator, holding the cluster's approvals,
    // the newest of all).
    let gated = *scope != ReleaseScope::Cluster;
    // The release the actor reads comes with the entry,
    // as root's mirror of every organization found it.
    let newest = match reads_version {
        Some(version) if gated => record.versions.get(version),
        _ => record.latest_where(|version| {
            !gated || state.reads_release_with(package, version, actor, judged)
        }),
    };
    if gated && newest.is_none() {
        return Err(NO_SUCH_PACKAGE);
    }
    let declared = newest
        .map(|version| version.outbound.clone())
        .unwrap_or_default();
    let operator = state.governance().outbound == Authority::Operator;
    if !managed && operator != (*scope == ReleaseScope::Cluster) {
        return Err(if operator {
            OUTBOUND_BY_OPERATOR
        } else {
            OUTBOUND_BY_OWNERS
        });
    }
    let approvals = outbound_approvals_of(state, scope, (actor, judged))?;
    let existing = approvals
        .get(&signer)
        .map(|approval| calimero_bundle::Approval {
            prefixes: approval.prefixes.clone(),
            reviewed: approval.reviewed.clone(),
        });
    let merged = calimero_bundle::merge_approval(existing.as_ref(), &declared, selection, replace)
        .map_err(|_| BAD_PREFIXES)?;
    let approval = crate::types::OutboundApproval {
        prefixes: merged.prefixes,
        reviewed: merged.reviewed,
    };
    let _prev = approvals.insert(signer.clone(), approval.clone());
    Ok(json!(OutboundApproved { signer, approval }))
}

/// The outbound approvals `scope` holds, for an actor who may change them:
/// the operator's, or an organization's (egress on, an org-wide
/// `MANAGE_APPLICATION` holder, as one approval covers every app of it).
fn outbound_approvals_of<'s>(
    state: &'s mut SystemState,
    scope: &ReleaseScope,
    (actor, judged): (&str, &BTreeMap<OrgId, Org>),
) -> Result<&'s mut BTreeMap<String, crate::types::OutboundApproval>, Rejection> {
    match scope {
        ReleaseScope::Cluster => Ok(state.approvals.operator_outbound.all_mut()),
        ReleaseScope::Org { org } if state.orgs.records.get(org).is_some_and(|o| o.egress_off) => {
            Err(EGRESS_OFF)
        }
        ReleaseScope::Org { org } => {
            if !state.manages_apps(state.org_judged(org, judged.get(org)), actor, None) {
                return Err(NEEDS_MANAGE_APPLICATION);
            }
            let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
            Ok(&mut organization.outbound_approvals)
        }
    }
}

/// The operator manages `package` as signed by `signer`, or stops managing it: a package
/// whose pinned signer is `signer`, within [`MAX_MANAGED_PACKAGES`]. Stopping changes nothing
/// for a package it does not manage as that signer.
fn set_managed_package(
    state: &mut SystemState,
    package: String,
    signer: String,
    managed: bool,
) -> Result<Value, Rejection> {
    let managed_packages = &mut state.approvals.managed_packages;
    if managed {
        let record = state
            .packages
            .records
            .get(&package)
            .ok_or(NO_SUCH_PACKAGE)?;
        if record.signer_id != signer {
            return Err(NOT_ITS_SIGNER);
        }
        if !managed_packages.contains_key(&package)
            && managed_packages.len() >= MAX_MANAGED_PACKAGES
        {
            return Err(TOO_MANY_MANAGED);
        }
        let _prev = managed_packages.insert(package, signer);
    } else if managed_packages.get(&package) == Some(&signer) {
        let _gone = managed_packages.remove(&package);
    }
    Ok(json!(ManagedPackages {
        managed_packages: managed_packages.clone().into_inner(),
    }))
}

/// What a `SetManagedPackage` signature states (`cluster / __manage_package`).
#[must_use]
pub fn managed_package_args(package: &str, signer: &str, managed: bool) -> Value {
    json!({ "package": package, "signer": signer, "managed": managed })
}

/// Turn egress off or on for an organization, or for one instance of it: its
/// owner's or an admin's.
fn set_egress(
    state: &mut SystemState,
    org: OrgId,
    app: Option<AppId>,
    egress: bool,
    (actor, standing): (&str, Option<&Org>),
) -> Result<Value, Rejection> {
    if !state.is_org_admin(state.org_judged(&org, standing), actor) {
        return Err(ONLY_ADMINS_SWITCH_EGRESS);
    }
    match &app {
        None => {
            let organization = state.orgs.records.get_mut(&org).ok_or(NO_SUCH_ORG)?;
            organization.egress_off = !egress;
        }
        Some(app_id) => {
            let record = state
                .apps
                .records
                .get_mut(app_id)
                .filter(|record| record.org == org)
                .ok_or(NO_SUCH_APP_IN_ORG)?;
            record.egress_off = !egress;
        }
    }
    let org_off = state.orgs.records.get(&org).is_some_and(|o| o.egress_off);
    Ok(json!(EgressSet {
        org,
        egress,
        org_egress_off: org_off,
        app,
    }))
}

/// What a `SetEgress` consent states (`org:<org> / __set_egress`): the instance, or `null`
/// for the whole organization, and the switch.
#[must_use]
pub fn egress_args(app: Option<&str>, egress: bool) -> Value {
    json!({ "app": app, "egress": egress })
}
