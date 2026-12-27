//! System commands for bundles, package releases, publishers and package origins.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either
//! is one call to a function of its own, in the order of the arms, and each
//! refusal of this area's own rules is a named [`Rejection`] below.
//! The `SystemState` queries only this area calls are in its `impl SystemState` block.
//!
//! This area owns its tables ([`Packages`]): packages, bundles, publishers and package origins.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::cluster_version::Feature;
use super::*;

/// The packages area's tables. [`SystemState`] holds them flattened (`packages`), so the state's rows
/// and its JSON are what they were when these were its own fields: each keeps its row name.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Packages {
    /// Installed packages by name.
    #[serde(default)]
    #[serde(rename = "packages")]
    pub records: TrackedMap<String, PackageRecord>,
    pub bundles: TrackedMap<String, BundleRecord>,
    /// Publishers (`BindPublisher`): a package signing key (`did:key`) -> the
    /// organization it is bound to, and how many bindings it has had. Where
    /// owners hold release approvals, that organization's approved releases govern every instance
    /// of every package the key signs, whoever owns the instance
    /// ([`SystemState::approved_for_release`]); where a package declares
    /// `upgrades: publisher`, its `MANAGE_PACKAGE` holders upgrade them
    /// ([`SystemState::may_upgrade`]).
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub publishers: TrackedMap<String, PublisherBinding>,
    /// Package signing keys whose organization was deleted (`DeleteOrg`), and
    /// how many bindings each has had: the generation its next binding signs,
    /// so a signature that bound it once never binds it again. Left out when
    /// empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub unbound_publishers: TrackedMap<String, u64>,
    /// Web origins packages' managers registered for their frontends
    /// (`AddPackageOrigin`), by origin: a passkey ceremony there opens a
    /// session bound to the package ([`crate::origins`]). Left out when
    /// empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub package_origins: TrackedMap<String, crate::origins::PackageOrigin>,
    /// The handover count of a package removed after one, taken back by its reinstall; kept
    /// until then, as dropping it would let a spent statement be signed again.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub retired_handovers: TrackedMap<String, u64>,
    /// Names the operator gave packages under the apps domain (`SetAppNames`): name ->
    /// package, whose site `{name}.{apps_domain}` is. Left out when empty, so state from
    /// before reads and writes as it did.
    ///
    /// Spec: [Named hosts](https://calimero-network.github.io/core/protocol/packages/#named-hosts)
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub app_names: TrackedMap<String, String>,
}

impl Packages {
    /// Read `store`: each field as it holds it ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.records = TrackedMap::load(store, "packages");
        self.bundles = TrackedMap::load(store, "bundles");
        self.publishers = TrackedMap::load(store, "publishers");
        self.unbound_publishers = TrackedMap::load(store, "unbound_publishers");
        self.package_origins = TrackedMap::load(store, "package_origins");
        self.retired_handovers = TrackedMap::load(store, "retired_handovers");
        self.app_names = TrackedMap::load(store, "app_names");
    }

    /// Hand what changed to `store` ([`SystemState::flush`]).
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.records.flush("packages", store);
        self.bundles.flush("bundles", store);
        self.publishers.flush("publishers", store);
        self.unbound_publishers.flush("unbound_publishers", store);
        self.package_origins.flush("package_origins", store);
        self.retired_handovers.flush("retired_handovers", store);
        self.app_names.flush("app_names", store);
    }

    /// Every row of these fields, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.records.write_all("packages", out);
        self.bundles.write_all("bundles", out);
        self.publishers.write_all("publishers", out);
        self.unbound_publishers.write_all("unbound_publishers", out);
        self.package_origins.write_all("package_origins", out);
        self.retired_handovers.write_all("retired_handovers", out);
        self.app_names.write_all("app_names", out);
    }
}

/// The most names [`SystemCmd::SetAppNames`] sets.
pub const MAX_APP_NAMES: usize = 64;
/// The length of a generated host label (the node's `app_host::label` and its siblings):
/// no name is as long, so none can stand for another package's or a deployment's host.
pub const HOST_LABEL_CHARS: usize = 52;
/// The longest DNS label (RFC 1035).
const MAX_DNS_LABEL_CHARS: usize = 63;

/// The names the operator gave packages, by name: what `SetAppNames` answers, and
/// `GET /ops/app-names`.
#[derive(Debug, Serialize, Deserialize)]
pub struct AppNames {
    pub names: BTreeMap<String, String>,
}

/// More names than [`MAX_APP_NAMES`].
const TOO_MANY_APP_NAMES: Rejection =
    Rejection::new(RejectionKind::Rejected, "at most 64 app names");
/// A name that is no plain DNS label, or as long as a generated one.
const BAD_APP_NAME: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an app name is lowercase letters, digits and inner hyphens, at most 63 characters and not 52",
);
/// A name given to something no package is called.
const BAD_NAMED_PACKAGE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an app name is given to a package, by its name",
);

/// Whether every one of `names` can be served: each a plain DNS label for a package's name.
fn check_app_names(names: &BTreeMap<String, String>) -> Result<(), Rejection> {
    if names.len() > MAX_APP_NAMES {
        return Err(TOO_MANY_APP_NAMES);
    }
    let label = |name: &str| {
        !name.is_empty()
            && name.len() <= MAX_DNS_LABEL_CHARS
            && name.len() != HOST_LABEL_CHARS
            && !name.starts_with('-')
            && !name.ends_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if !names.keys().all(|name| label(name)) {
        return Err(BAD_APP_NAME);
    }
    let package = |p: &str| {
        !p.is_empty()
            && p.len() <= calimero_bundle::archive::MAX_PACKAGE_NAME_BYTES
            && !p.contains(char::is_whitespace)
    };
    if !names.values().all(|p| package(p)) {
        return Err(BAD_NAMED_PACKAGE);
    }
    Ok(())
}

/// Replace every app name: a package need not be installed yet (its name answers `404`
/// until it is), so a cluster's names can be set before its apps.
fn set_app_names(
    state: &mut SystemState,
    names: BTreeMap<String, String>,
) -> Result<Value, Rejection> {
    check_app_names(&names)?;
    let _old = state.packages.app_names.replace(names.clone());
    Ok(json!(AppNames { names }))
}

/// What `BindPublisher` answers: the key's binding generation now.
#[derive(Debug, Serialize, Deserialize)]
pub struct PublisherBound {
    pub generation: u64,
}

/// What `UninstallPackage` answers (`#Uninstalled`): the versions it removed.
#[derive(Debug, Serialize, Deserialize)]
pub struct Uninstalled {
    pub removed: Vec<String>,
}

/// The newest earlier keys a package keeps for its pinned instances to follow.
const MAX_PREVIOUS_SIGNERS: usize = 16;

// This area's refusals. Each is `400 REJECTED`, the kind the bare message it
// names was answered with; the message is what a client reads.

/// A release of a package signed by another key than the one pinned first.
pub(super) const OTHER_PUBLISHER_KEY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the package is published under another key",
);
/// A release whose version is installed with other bytes.
const OTHER_CONTENTS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "that version is installed with other contents",
);
/// A release that gives upgrades back to the publisher after a lower one gave
/// them to owners.
const UPGRADES_OUT_OF_ORDER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a release may not give its package's upgrades back to the publisher once a lower one gave them to owners",
);
/// A release pinning its instances (`lineage: pinned`) whose version is not semver: no
/// instance of it could ever move forward.
const PINNED_NOT_SEMVER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a release that pins its instances (lineage: pinned) names a semver version",
);
/// An uninstall by someone other than whoever installed the package.
const ONLY_INSTALLER_UNINSTALLS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only whoever installed the package (an account, or the operator) may uninstall it",
);
/// An uninstall of a version the package does not have.
const NO_SUCH_VERSION: Rejection = Rejection::new(RejectionKind::Rejected, "no such version");
/// An uninstall of a release a deployment offers.
const OFFERED_RELEASE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a deployment offers that release; it is uninstalled once no deployment offers it",
);
/// An uninstall of a release an app still runs.
const RELEASE_RUNS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an app still runs that release; delete or upgrade it first",
);
/// A binding whose signer id or cluster name passes [`MAX_BINDING_FIELD_BYTES`].
const BINDING_FIELD_TOO_LONG: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a signer id or cluster name is at most 128 bytes",
);
/// A binding signed for another cluster.
const OTHER_CLUSTER: Rejection =
    Rejection::new(RejectionKind::Rejected, "the binding names another cluster");
/// A handover naming a package this cluster does not hold.
const HANDOVER_NO_SUCH_PACKAGE: Rejection =
    Rejection::new(RejectionKind::Rejected, "no such package to hand over");
/// A handover whose `from` is not the key signing the package now.
const NOT_THE_CURRENT_KEY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the key that signs the package now may hand it over",
);
/// A handover to the key already signing the package.
const HANDOVER_TO_SAME_KEY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the package is already signed by that key",
);
/// A handover to something no release could be signed by: not an Ed25519 `did:key`, or the
/// public development key anyone signs with.
const BAD_HANDOVER_TARGET: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a package is handed to the did:key of an Ed25519 key, not the development key",
);
/// A handover, or an import that brings one, before the cluster version that brings it.
pub(super) const HANDOVER_NOT_ACTIVE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "package handovers are not active at this cluster version",
);
/// A handover of an organization-governed package carried by someone without `APPROVE_RELEASES` there.
pub const HANDOVER_NEEDS_APPROVE_RELEASES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "handing over an organization's package needs APPROVE_RELEASES in the organization",
);
/// A handover from the public development key, which anyone signs with.
pub(super) const HANDOVER_FROM_DEV: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a package signed with the development key is not handed over",
);
/// A handover whose proof is not the current key's signature over it.
const BAD_HANDOVER_PROOF: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the proof is not the current key's signature over this handover",
);
/// A binding, or a handover, that would move a package's governance to another organization.
const OTHER_ORG_GOVERNS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the organization the package was handed from governs it and binds its new key",
);
/// A binding of a key bound to an organization, to another one.
const KEY_BOUND_ELSEWHERE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a key bound to an organization stays bound to it; publish under a new key",
);
/// A binding by someone without `APPROVE_RELEASES` in the organization.
const NEEDS_APPROVE_RELEASES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "binding a publisher key needs APPROVE_RELEASES in the organization",
);
/// A binding whose proof is not the key's signature over it.
const BAD_BINDING_PROOF: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the proof is not that key's signature over this binding",
);

/// Judge the proof a command of this area carries ([`super::authorize`]).
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        SystemCmd::BindPublisher {
            signer_id,
            org,
            actor,
            consent,
            ..
        } => {
            // Over this key's binding as it stands when the command applies:
            // a consent for an earlier generation binds nothing again.
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let generation = proofs.s.binding_generation(signer_id);
            proofs.states(
                &statement,
                &format!("org:{org}"),
                "__bind_publisher",
                &|args| {
                    args["signerId"] == json!(signer_id) && args["generation"] == json!(generation)
                },
            )?;
            Ok(Some(used))
        }
        SystemCmd::AddPackageOrigin {
            package,
            origin,
            rp_id,
            served,
            actor,
            consent,
            ..
        } => package_consent(
            proofs,
            actor,
            consent,
            package,
            "__add_origin",
            &crate::origins::add_args(origin, rp_id, *served),
        ),
        SystemCmd::RemovePackageOrigin {
            package,
            origin,
            actor,
            consent,
            ..
        } => package_consent(
            proofs,
            actor,
            consent,
            package,
            "__remove_origin",
            &json!({ "origin": origin }),
        ),
        SystemCmd::AddAppOrigin {
            app_id,
            origin,
            rp_id,
            actor,
            consent,
            ..
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let args = crate::origins::add_args(origin, rp_id, false);
            proofs.states(&statement, app_id, "__add_origin", &|a| *a == args)?;
            Ok(Some(used))
        }
        SystemCmd::RemoveAppOrigin {
            app_id,
            origin,
            actor,
            consent,
            ..
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let args = json!({ "origin": origin });
            proofs.states(&statement, app_id, "__remove_origin", &|a| *a == args)?;
            Ok(Some(used))
        }
        SystemCmd::SetAppNames { names, proof } => {
            proofs.operator_signed(proof, "__app_names", &|a| *a == json!({ "names": names }))
        }
        _ => Ok(None),
    }
}

/// `actor`'s passkey consent, not used before, stating `method` on the
/// package (`package:<package>`) with exactly the arguments `stated`.
fn package_consent(
    proofs: &Proofs<'_>,
    actor: &str,
    consent: &Value,
    package: &str,
    method: &str,
    stated: &Value,
) -> Result<Option<String>, Rejection> {
    let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
    proofs.states(&statement, &format!("package:{package}"), method, &|args| {
        args == stated
    })?;
    Ok(Some(used))
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let here = m.cluster;
    let state = &mut *m.state;
    match cmd {
        SystemCmd::PutBundle {
            hash,
            size,
            actor,
            at,
        } => put_bundle(state, hash, size, actor, at),
        SystemCmd::InstallPackage {
            package,
            signer_id,
            release,
        } => install_package(state, package, signer_id, release),
        SystemCmd::UninstallPackage {
            package,
            version,
            actor,
        } => uninstall_package(state, &package, version.as_deref(), &actor),
        cmd @ SystemCmd::BindPublisher { .. } => bind_publisher(state, here, cmd),
        cmd @ SystemCmd::HandOverPackage { .. } => hand_over_package(state, here, cmd),
        SystemCmd::AddPackageOrigin {
            package,
            origin,
            rp_id,
            served,
            registration,
            actor,
            at,
            standing,
            ..
        } => {
            let by = (actor, standing.as_deref());
            state.add_package_origin(package, origin, &rp_id, served, registration, by, at)
        }
        SystemCmd::RemovePackageOrigin {
            package,
            origin,
            actor,
            standing,
            ..
        } => state.remove_package_origin(&package, &origin, (&actor, standing.as_deref())),
        SystemCmd::AddAppOrigin {
            app_id,
            origin,
            rp_id,
            registration,
            actor,
            at,
            standing,
            ..
        } => {
            let by = (actor, standing.as_deref());
            state.add_app_origin(app_id, origin, &rp_id, registration, by, at)
        }
        SystemCmd::RemoveAppOrigin {
            app_id,
            origin,
            actor,
            standing,
            ..
        } => state.remove_app_origin(&app_id, &origin, (&actor, standing.as_deref())),
        SystemCmd::SetAppNames { names, .. } => set_app_names(state, names),
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached packages::apply"),
    }
}

/// Record an uploaded bundle: a deployer's, within its account's bundle bytes
/// (a bundle already recorded counts nothing again).
fn put_bundle(
    state: &mut SystemState,
    hash: String,
    size: u64,
    actor: AccountId,
    at: u64,
) -> Result<Value, Rejection> {
    if !state.accounts.records.contains_key(&actor) {
        return Err(UNKNOWN_ACCOUNT);
    }
    if !state.may_deploy(&actor, at) {
        return Err(NOT_A_DEPLOYER);
    }
    if !state.packages.bundles.contains_key(&hash)
        && bundle_bytes_of(state, &actor) + size > state.fleet.quotas.max_bundle_bytes_per_account
    {
        return Err(Rejection::quota("bundle storage"));
    }
    let _prev = state
        .packages
        .bundles
        .entry(hash.clone())
        .or_insert(BundleRecord {
            hash: hash.clone(),
            size,
            uploaded_by: actor,
            package: None,
        });
    Ok(json!({ "hash": hash }))
}

/// The bundle bytes an account uploaded.
fn bundle_bytes_of(state: &SystemState, account: &str) -> u64 {
    state
        .packages
        .bundles
        .values()
        .filter(|bundle| bundle.uploaded_by == account)
        .map(|bundle| bundle.size)
        .sum()
}

/// Install a package release: a known account or the operator, a deployer,
/// the package's pinned key. A release
/// installed again changes only who installed it and what the record lacked.
fn install_package(
    state: &mut SystemState,
    package: String,
    signer_id: String,
    release: PackageVersion,
) -> Result<Value, Rejection> {
    let actor = release.installed_by.clone();
    let by_operator = actor == OPERATOR;
    if !by_operator && !state.accounts.records.contains_key(&actor) {
        return Err(UNKNOWN_ACCOUNT);
    }
    // Installing a release again is an install too: it makes the release the
    // installer's to use.
    if !state.may_deploy(&actor, release.installed_at) {
        return Err(NOT_A_DEPLOYER);
    }
    if release.orgs.iter().any(|org| !state.member_of(org, &actor)) {
        return Err(NOT_AN_ORG_MEMBER.into());
    }
    if let Some(record) = state.packages.records.get(&package) {
        if record.signer_id != signer_id {
            return Err(OTHER_PUBLISHER_KEY);
        }
        if record.versions.contains_key(&release.version) {
            return reinstall(state, package, actor, release);
        }
    }
    if state.ships_in_other_package(&package, &signer_id, &release) {
        return Err(SHIPS_IN_OTHER_PACKAGE.into());
    }
    if state
        .packages
        .records
        .get(&package)
        .is_some_and(|record| !record.upgrades_in_order(&release.version, release.upgrades))
    {
        return Err(UPGRADES_OUT_OF_ORDER);
    }
    if !release.lineage.is_free() && semver::Version::parse(&release.version).is_err() {
        return Err(PINNED_NOT_SEMVER);
    }
    // The operator's installs count against no account's quota.
    if !by_operator
        && bundle_bytes_of(state, &actor) + new_part_bytes(state, &package, &release)
            > state.fleet.quotas.max_bundle_bytes_per_account
    {
        return Err(Rejection::quota("bundle storage"));
    }
    for (hash, at) in release.parts(&package) {
        let bundle = state
            .packages
            .bundles
            .entry(hash.to_owned())
            .or_insert(BundleRecord {
                hash: hash.to_owned(),
                size: release.part_size(hash),
                uploaded_by: actor.clone(),
                package: None,
            });
        // A raw upload of the same WASM gains the release it ships in.
        if bundle.package.is_none() {
            bundle.package = Some(at);
        }
    }
    let version = release.version.clone();
    let retired = state.packages.retired_handovers.remove(&package);
    let _prev = state
        .packages
        .records
        .entry(package.clone())
        .or_insert_with(|| PackageRecord {
            name: package.clone(),
            signer_id,
            previous_signers: Vec::new(),
            governing_org: None,
            handovers: retired.unwrap_or(0),
            version_signers: BTreeMap::new(),
            owner: actor,
            versions: BTreeMap::new(),
        })
        .versions
        .insert(version.clone(), release);
    Ok(json!({ "package": package, "version": version }))
}

/// The bundle bytes a new release adds: each part not stored yet at its own
/// size (a release from before part sizes counts its whole `.mpk`).
fn new_part_bytes(state: &SystemState, package: &str, release: &PackageVersion) -> u64 {
    if release.part_sizes.is_empty() {
        return release.mpk_size;
    }
    release
        .parts(package)
        .filter(|(hash, _)| !state.packages.bundles.contains_key(*hash))
        .map(|(hash, _)| release.part_size(hash))
        .sum()
}

/// A release installed again: other bytes under its version are a different,
/// conflicting release. The same release again changes nothing but who
/// installed it (it is theirs too), and what the record had not kept yet:
/// its `uses` (and the methods each lists), its instance mode and whether it takes guests.
fn reinstall(
    state: &mut SystemState,
    package: String,
    actor: AccountId,
    release: PackageVersion,
) -> Result<Value, Rejection> {
    let Some(recorded) = state
        .packages
        .records
        .get_mut(&package)
        .and_then(|record| record.versions.get_mut(&release.version))
    else {
        // SAFETY: `install_package` sends only a release whose version the
        // package records here.
        unreachable!("reinstall of a release the package does not record")
    };
    if recorded.mpk != release.mpk {
        return Err(OTHER_CONTENTS);
    }
    if !recorded.installed_by_any(&actor) {
        let _new = recorded.installers.insert(actor);
    }
    for (name, u) in release.uses {
        let kept = recorded.uses.entry(name).or_insert_with(|| u.clone());
        if kept.methods.is_none() {
            kept.methods = u.methods;
        }
    }
    if recorded.instance_org.is_none() && release.instance_org.is_some() {
        recorded.instance_org = release.instance_org;
    }
    if recorded.guests.is_none() && release.guests.is_some() {
        recorded.guests = release.guests;
    }
    // The registry serving it to anyone makes it public; nothing makes it private again,
    // and a private install leaves a record from before as it is.
    if release.visibility == Some(Visibility::Public) {
        recorded.visibility = release.visibility;
    }
    recorded.orgs.extend(release.orgs);
    Ok(json!({ "package": package, "version": release.version }))
}

/// Uninstall a package's version, or every version: whoever installed it,
/// never a release a deployment offers or an app runs. A
/// part another release still ships stays, recorded under that release.
fn uninstall_package(
    state: &mut SystemState,
    package: &str,
    version: Option<&str>,
    actor: &str,
) -> Result<Value, Rejection> {
    let record = state.packages.records.get(package).ok_or(NO_SUCH_PACKAGE)?;
    // A release the actor may not use answers as a missing one.
    let usable = |release: &PackageVersion| state.sees_release(release, actor);
    if !record.versions.values().any(usable) {
        return Err(NO_SUCH_PACKAGE);
    }
    if record.owner != actor {
        return Err(ONLY_INSTALLER_UNINSTALLS);
    }
    let gone: Vec<String> = match version {
        Some(version) if !record.versions.get(version).is_some_and(usable) => {
            return Err(NO_SUCH_VERSION)
        }
        Some(version) => vec![version.to_owned()],
        None => record
            .versions
            .iter()
            .filter(|(_, release)| usable(release))
            .map(|(version, _)| version.clone())
            .collect(),
    };
    // An offered release is the deployments' to keep: whoever installed it
    // first does not take it from them.
    if gone.iter().any(|version| state.offered(package, version)) {
        return Err(OFFERED_RELEASE);
    }
    let hashes: BTreeSet<String> = gone
        .iter()
        .filter_map(|version| record.versions.get(version))
        .flat_map(|release| release.parts(package).map(|(hash, _)| hash.to_owned()))
        .collect();
    let mut keep = BTreeMap::new();
    for hash in &hashes {
        if let Some(provider) = other_provider(state, package, &gone, hash) {
            let _prev = keep.insert(hash.clone(), provider);
        }
    }
    let in_use = |hash: &String| hashes.contains(hash) && !keep.contains_key(hash);
    if state
        .apps
        .records
        .values()
        .any(|app| in_use(&app.bundle) || app.compute_bundle.as_ref().is_some_and(in_use))
    {
        return Err(RELEASE_RUNS);
    }
    for hash in &hashes {
        match keep.remove(hash) {
            Some(provider) => {
                if let Some(bundle) = state.packages.bundles.get_mut(hash) {
                    bundle.package = Some(provider);
                }
            }
            None => {
                let _prev = state.packages.bundles.remove(hash);
            }
        }
    }
    let record = state
        .packages
        .records
        .get_mut(package)
        .ok_or(NO_SUCH_PACKAGE)?;
    for version in &gone {
        let _prev = record.versions.remove(version);
    }
    record
        .version_signers
        .retain(|v, _| record.versions.contains_key(v));
    if record.versions.is_empty() {
        if record.handovers > 0 {
            let _prev = state
                .packages
                .retired_handovers
                .insert(package.to_owned(), record.handovers);
        }
        let _prev = state.packages.records.remove(package);
        state.forget_origins(package);
    }
    Ok(json!(Uninstalled { removed: gone }))
}

/// A release outside the ones being removed that ships `hash`: two releases
/// may ship the same WASM.
fn other_provider(
    state: &SystemState,
    package: &str,
    gone: &[String],
    hash: &str,
) -> Option<PackageRef> {
    state.packages.records.iter().find_map(|(name, record)| {
        record.versions.iter().find_map(|(version, release)| {
            let gone_here = *name == package && gone.contains(version);
            (!gone_here)
                .then(|| release.parts(name).find(|(part, _)| *part == hash))
                .flatten()
                .map(|(_, at)| at)
        })
    })
}

/// Bind a publisher key to an organization: fields within bounds, signed for
/// this cluster (`here`, never the command's own claim), by an
/// `APPROVE_RELEASES` holder, the key's signature over this generation.
fn bind_publisher(state: &mut SystemState, here: &str, cmd: SystemCmd) -> Result<Value, Rejection> {
    let SystemCmd::BindPublisher {
        signer_id,
        org,
        cluster,
        proof,
        actor,
        standing,
        ..
    } = cmd
    else {
        // SAFETY: `apply` sends only a `BindPublisher` here.
        unreachable!("bind_publisher applies a BindPublisher")
    };
    if signer_id.len() > MAX_BINDING_FIELD_BYTES || cluster.len() > MAX_BINDING_FIELD_BYTES {
        return Err(BINDING_FIELD_TOO_LONG);
    }
    // The signature is checked over this cluster's own name: one the key made
    // for another cluster binds nothing here.
    if cluster != here {
        return Err(OTHER_CLUSTER);
    }
    if state.outlived(&org, standing.as_deref()) {
        return Err(NO_SUCH_ORG);
    }
    let judged = state.org_judged(&org, standing.as_deref());
    if !state.holds_approve_releases_at(judged, &actor) {
        return Err(NEEDS_APPROVE_RELEASES);
    }
    // The refusals below bind only where handovers are active: older nodes replay the log
    // without them.
    let strict = state.cluster_brings(Feature::PackageHandover);
    if strict
        && state
            .packages
            .publishers
            .get(&signer_id)
            .is_some_and(|b| b.org != org)
    {
        return Err(KEY_BOUND_ELSEWHERE);
    }
    let governed_elsewhere = |p: &PackageRecord| {
        p.signer_id == signer_id && p.governing_org.as_ref().is_some_and(|g| *g != org)
    };
    if state.packages.records.values().any(governed_elsewhere) {
        return Err(OTHER_ORG_GOVERNS);
    }
    let generation = state.binding_generation(&signer_id);
    let message = publisher_binding_message(here, &org, &signer_id, generation);
    if !proof.proves(&signer_id, &message) {
        return Err(BAD_BINDING_PROOF);
    }
    for p in state.packages.records.values_mut() {
        if p.signer_id == signer_id {
            p.governing_org = None;
        }
    }
    let _was = state.packages.unbound_publishers.remove(&signer_id);
    let _prev = state.packages.publishers.insert(
        signer_id,
        PublisherBinding {
            org,
            generation: generation + 1,
        },
    );
    Ok(json!(PublisherBound {
        generation: generation + 1
    }))
}

/// Hand a package to a new signing key: its current key's signature over the terms, at the
/// package's next generation, on this cluster. Releases signed by the old key are refused from
/// then on; the pinned instances of the package follow ([`SystemState::on_lineage`]). A package an
/// organization governs is carried by one of its `APPROVE_RELEASES` holders.
fn hand_over_package(
    state: &mut SystemState,
    here: &str,
    cmd: SystemCmd,
) -> Result<Value, Rejection> {
    let SystemCmd::HandOverPackage {
        package,
        from,
        to,
        cluster,
        proof,
        to_proof,
        actor,
        standing,
    } = cmd
    else {
        // SAFETY: `apply` sends only a `HandOverPackage` here.
        unreachable!("hand_over_package applies a HandOverPackage")
    };
    if [
        &package,
        &from,
        &to,
        &cluster,
        &to_proof.public_key,
        &to_proof.signature,
    ]
    .iter()
    .any(|f| f.len() > MAX_BINDING_FIELD_BYTES)
    {
        return Err(BINDING_FIELD_TOO_LONG);
    }
    if cluster != here {
        return Err(OTHER_CLUSTER);
    }
    if !state.cluster_brings(Feature::PackageHandover) {
        return Err(HANDOVER_NOT_ACTIVE);
    }
    if !state.accounts.records.contains_key(&actor) {
        return Err(UNKNOWN_ACCOUNT);
    }
    let record = state
        .packages
        .records
        .get(&package)
        .ok_or(HANDOVER_NO_SUCH_PACKAGE)?;
    if record.signer_id != from {
        return Err(NOT_THE_CURRENT_KEY);
    }
    if from == calimero_bundle::DEV_SIGNER_ID {
        return Err(HANDOVER_FROM_DEV);
    }
    if to == from {
        return Err(HANDOVER_TO_SAME_KEY);
    }
    if !calimero_bundle::is_signer_id_did_key(&to) || to == calimero_bundle::DEV_SIGNER_ID {
        return Err(BAD_HANDOVER_TARGET);
    }
    if state.operator_manages(&package, &from) {
        return Err(crate::system::OPERATOR_MANAGED);
    }
    let governing = state.publisher_for_package(&package, &from).cloned();
    if governing
        .as_ref()
        .map(|org| state.org_judged(org, standing.as_deref()))
        .is_some_and(|org| !state.holds_approve_releases_at(org, &actor))
    {
        return Err(HANDOVER_NEEDS_APPROVE_RELEASES);
    }
    let taken = state.publisher_of_signer(&to).cloned();
    if taken.is_some() && taken != governing {
        return Err(OTHER_ORG_GOVERNS);
    }
    let generation = record.generation();
    let message = package_handover_message(here, &package, &from, &to, generation);
    if !proof.proves(&from, &message) || !to_proof.proves(&to, &message) {
        return Err(BAD_HANDOVER_PROOF);
    }
    let Some(record) = state.packages.records.get_mut(&package) else {
        // SAFETY: the record was read above and nothing removed it.
        unreachable!("a package checked above is still held")
    };
    for version in record.versions.keys() {
        let _kept = record
            .version_signers
            .entry(version.clone())
            .or_insert_with(|| from.clone());
    }
    record.previous_signers.push(from);
    if record.previous_signers.len() > MAX_PREVIOUS_SIGNERS {
        let _oldest = record.previous_signers.remove(0);
    }
    record.handovers = generation + 1;
    record.signer_id = to.clone();
    record.governing_org = governing.filter(|_| taken.is_none());
    Ok(json!({ "package": package, "signer": to, "generation": generation + 1 }))
}

impl SystemState {
    /// Whether a WASM of `release`, to be installed under `package` signed by
    /// `signer_id`, ships in a release of another package signed by another
    /// key: a WASM belongs to one signer, whose packages alone may name it.
    /// One signer may ship a WASM in several packages: each instance is
    /// judged by the release it runs ([`AppRecord::release`]).
    #[must_use]
    pub fn ships_in_other_package(
        &self,
        package: &str,
        signer_id: &str,
        release: &PackageVersion,
    ) -> bool {
        release.parts(package).any(|(hash, _)| {
            self.packages
                .records
                .iter()
                .filter(|(name, p)| name.as_str() != package && p.signer_id != signer_id)
                .any(|(name, p)| {
                    p.versions
                        .values()
                        .any(|v| v.parts(name).any(|(h, _)| h == hash))
                })
        })
    }

    /// Whether some deployment offers `package@version`.
    #[must_use]
    pub fn offered(&self, package: &str, version: &str) -> bool {
        self.deployments
            .records
            .values()
            .flat_map(|d| d.apps.values())
            .any(|o| o.package == package && o.version == version)
    }
}
