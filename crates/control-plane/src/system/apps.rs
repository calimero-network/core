//! System commands for the app directory: instances, upgrades, transfers, moves, replicas, restores.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either
//! is one call to a function of its own, in the order of the arms, and each
//! refusal of this area's own rules is a named [`Rejection`] below.
//! The `SystemState` queries only this area calls are in its `impl SystemState` block.
//!
//! This area owns its tables ([`Apps`]): apps, their invites and delegations, the apps moved out and the file bytes counted per app and payer.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::shard::{tenant_app_groups, TENANT_APP_GROUP_BLOCK};
use super::*;

/// The apps area's tables. [`SystemState`] holds them flattened (`apps`), so the state's rows
/// and its JSON are what they were when these were its own fields: each keeps its row name.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Apps {
    #[serde(rename = "apps")]
    pub records: TrackedMap<AppId, AppRecord>,
    pub next_group: Tracked<u64>,
    /// What each person lets an app do as them (`SetDelegation`): account -> source app ->
    /// target app -> the target's methods the source's runs for that person call as them.
    /// Left out when empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub delegations: TrackedMap<AccountId, BTreeMap<AppId, BTreeMap<AppId, Vec<String>>>>,
    /// Tenant-owned: apps this tenant let go to another organization
    /// (`ReleaseApp`), with that organization, so root's mirror re-homes them
    /// rather than deleting them (`tenant_sync`). Kept until the app is back.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub moved_out: TrackedMap<AppId, MovedOut>,
    /// Tenant-owned: the moves into this organization that did not land yet.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub waiting_moves: TrackedMap<AppId, WaitingMove>,
    /// By which move an app came: on root until its new organization first reports it, there since
    /// it landed. An app root was handed by a move its organization knows nothing of is not deleted.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub moved_in: TrackedMap<AppId, String>,
    /// Instance invites ([`crate::types::AppInvite`]), by the token's Ed25519 public key:
    /// whoever redeems one becomes a guest of its instance. Left out when empty, so a
    /// state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub app_invites: TrackedMap<String, crate::types::AppInvite>,
    /// Plaintext bytes of the files each app holds (`ChargeFileBytes`).
    #[serde(default)]
    pub app_file_bytes: TrackedMap<AppId, u64>,
    /// `app_file_bytes` summed per payer, kept in step by `set_app_file_bytes`.
    #[serde(default)]
    pub payer_file_bytes: TrackedMap<String, u64>,
    /// Root-owned: the differences between apps' replicas, by app group
    /// (`system/differences.rs`). Left out when empty, so a state from before reads and writes as
    /// it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub differences: TrackedMap<u64, DifferenceRecord>,
    /// Root-owned: the groups an app ran on before a restore or an undo, the latest
    /// `MAX_EARLIER_GROUPS`. Left out when empty, as `differences`.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub earlier_groups: TrackedMap<AppId, BTreeSet<u64>>,
}

impl Apps {
    /// App `app_id`, unless a move of it waits here: what an earlier move left of it is not in use.
    #[must_use]
    pub fn in_use(&self, app_id: &str) -> Option<&AppRecord> {
        (self.records.get(app_id)).filter(|_| !self.waiting_moves.contains_key(app_id))
    }

    /// Read `store`: each field as it holds it ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.records = TrackedMap::load(store, "apps");
        self.next_group = Tracked::load(store, "next_group");
        self.delegations = TrackedMap::load(store, "delegations");
        self.moved_out = TrackedMap::load(store, "moved_out");
        self.waiting_moves = TrackedMap::load(store, "waiting_moves");
        self.moved_in = TrackedMap::load(store, "moved_in");
        self.app_invites = TrackedMap::load(store, "app_invites");
        self.app_file_bytes = TrackedMap::load(store, "app_file_bytes");
        self.payer_file_bytes = TrackedMap::load(store, "payer_file_bytes");
        self.differences = TrackedMap::load(store, "differences");
        self.earlier_groups = TrackedMap::load(store, "earlier_groups");
    }

    /// Hand what changed to `store` ([`SystemState::flush`]).
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.records.flush("apps", store);
        self.next_group.flush("next_group", store);
        self.delegations.flush("delegations", store);
        self.moved_out.flush("moved_out", store);
        self.waiting_moves.flush("waiting_moves", store);
        self.moved_in.flush("moved_in", store);
        self.app_invites.flush("app_invites", store);
        self.app_file_bytes.flush("app_file_bytes", store);
        self.payer_file_bytes.flush("payer_file_bytes", store);
        self.differences.flush("differences", store);
        self.earlier_groups.flush("earlier_groups", store);
    }

    /// Every row of these fields, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.records.write_all("apps", out);
        self.next_group.write("next_group", out);
        self.delegations.write_all("delegations", out);
        self.moved_out.write_all("moved_out", out);
        self.waiting_moves.write_all("waiting_moves", out);
        self.moved_in.write_all("moved_in", out);
        self.app_invites.write_all("app_invites", out);
        self.app_file_bytes.write_all("app_file_bytes", out);
        self.payer_file_bytes.write_all("payer_file_bytes", out);
        self.differences.write_all("differences", out);
        self.earlier_groups.write_all("earlier_groups", out);
    }

    /// The highest group an app holds in the block of the tenant served by group `tenant_group`,
    /// or the block's start. An app keeps its group in another organization (`MoveApp`), so
    /// every app is looked at, whosever it is.
    #[must_use]
    pub fn highest_group_of(&self, tenant_group: u64) -> u64 {
        let start = tenant_app_groups(tenant_group);
        let block = start..start.saturating_add(TENANT_APP_GROUP_BLOCK);
        let held = self.records.values().map(|a| a.group);
        held.filter(|g| block.contains(g)).max().unwrap_or(start)
    }
}

// This area's refusals. Each is `400 REJECTED`, the kind the bare message it
// names was answered with; the message is what a client reads. Those another
// area answers too are `system.rs`'s (`NO_SUCH_APP`, `NO_SUCH_ORG` and the rest).

/// An upgrade key's consent names a key the actor no longer holds.
const NO_SUCH_API_KEY: Rejection =
    Rejection::new(RejectionKind::Rejected, "no such API key: it was revoked");
/// An upgrade names a run no organization keeps.
const NO_SUCH_UPGRADE_RUN: Rejection =
    Rejection::new(RejectionKind::Rejected, "no such upgrade run");
/// A replica set names one node twice.
const NODE_NAMED_TWICE: Rejection =
    Rejection::new(RejectionKind::Rejected, "a node is named twice");
/// A replica move without its step, on a cluster whose version brings them.
pub(super) const MOVE_NAMES_NO_STEP: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a replica move names its step from this cluster version on: send the move again",
);
/// A replica move's step where the log does not hold the cluster version that brings them.
pub(super) const MOVE_STEPS_TOO_EARLY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the cluster version does not bring a replica move's steps yet: send the move again",
);
/// The end of a replica move another move or a restore took the place of.
pub const MOVE_REPLACED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "another move or a restore of this app replaced this move",
);
/// A move to another organization in the form of another cluster version than the logged one.
const MOVE_OF_ANOTHER_VERSION: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the cluster version changed while the app moved: send the move again",
);
/// A move of an app into an organization where one of it waits.
pub const MOVE_WAITS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a move of this app into that organization is still under way and ends within a minute: look where the app is then",
);
/// The source does not hold what the target judged.
pub const CHANGED_WHILE_MOVING: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the app or who reaches it changed while it moved, so it stays where it is: send the move again",
);
/// A move the source did not let the app go for.
pub const MOVE_ENDED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the move did not complete and the app stays where it was: send the move again",
);
/// The command names a bundle the directory does not hold.
const UNKNOWN_BUNDLE: Rejection = Rejection::new(RejectionKind::Rejected, "unknown bundle");
/// An app of that id exists already.
pub(super) const APP_EXISTS: Rejection = Rejection::new(RejectionKind::Rejected, "app exists");
const BAD_APP_ID: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an app's id is base64url of 16 bytes and starts with no `-`",
);
/// An app from a deployment would run a release the deployment does not offer.
const NOT_OFFERED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the deployment does not offer the release this app would run",
);
/// A unit member's offer is named without the deployment that makes it.
const UNIT_OFFER_WITHOUT_DEPLOYMENT: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a unit's offer comes with the deployment that makes it",
);
/// An app's owner is not a member of its organization.
const OWNER_NOT_A_MEMBER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "owner is not a member of the organization",
);
/// An app's owner lacks `CREATE_APP` where the app goes.
const NEEDS_CREATE_APP: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "creating apps here needs the CREATE_APP capability",
);
/// An app's owner does not write a team the app admits.
const NOT_IN_TEAM: Rejection = Rejection::new(RejectionKind::Rejected, "not a member of that team");
/// An owner's upgrade would move the app to a release its publisher upgrades.
const KEEPS_UPGRADE_AUTHORITY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an app whose owner upgrades it is not moved to a release its publisher upgrades",
);
/// A run's move to a release the app's owner may not use.
pub(super) const RELEASE_NOT_USABLE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an app is not moved to a release its owner may not use",
);
/// An owner's upgrade on a cluster whose operator upgrades apps.
const UPGRADED_BY_OPERATOR: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this cluster's apps are upgraded by its operator",
);
/// The operator's upgrade on a cluster whose owners upgrade apps.
const UPGRADED_BY_OWNERS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this cluster's apps are upgraded by their owners",
);
/// An upgrade run of that id exists already.
const RUN_EXISTS: Rejection = Rejection::new(RejectionKind::Rejected, "that run exists");
/// The organization keeps no run of that id.
const NO_SUCH_RUN: Rejection = Rejection::new(RejectionKind::Rejected, "no such run");
/// An alias that does not fit (`alias_fits`).
const BAD_ALIAS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an alias is 1 to 64 ASCII letters, digits, `.`, `_` or `-`",
);
/// A new alias that starts with `.` ([`prejudge`]): `..` or `.x` reads as a relative
/// path to a client that builds `/auth/aliases/{alias}` without escaping it.
const DOT_ALIAS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an alias is 1 to 64 ASCII letters, digits, `.`, `_` or `-`, starting with a letter, digit, `_` or `-`",
);
/// A new alias past [`MAX_ALIASES`].
const TOO_MANY_ALIASES: Rejection = Rejection::new(RejectionKind::Rejected, "too many aliases");
/// A delete by someone neither the app's owner nor an admin of its organization.
pub(super) const ONLY_OWNER_OR_ADMIN_DELETES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the owner or an org admin may delete",
);
/// A unit's delete by someone who may not delete each of its apps.
const UNIT_DELETE_NEEDS_EACH: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "deleting a unit takes whoever may delete each of its apps",
);
/// A restore that names no replica.
const RESTORE_NAMES_REPLICAS: Rejection =
    Rejection::new(RejectionKind::Rejected, "a restore names its replicas");
/// A restore whose replicas repeat a node or name an unregistered one.
const RESTORE_REPLICAS_DISTINCT: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a restore's replicas are distinct registered nodes",
);
/// A restore's end for an app and group that have none under way.
pub(super) const NO_RESTORE_UNDER_WAY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "no restore of that app into that group is under way",
);
/// An access change by someone who may not change the app's access.
const ONLY_MANAGERS_SET_ACCESS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the app's owner, an organization admin, or whoever manages its team's apps (MANAGE_PACKAGE) may change its access",
);
/// An access change that would add or drop a public link.
const LINKS_KEEP_THEIR_CONSENT: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a public link is made with its own consent, not by setting the instance's access",
);
/// A delegation to an app that does not exist.
const NO_DELEGATION_TARGET: Rejection =
    Rejection::new(RejectionKind::Rejected, "no such app to delegate to");
/// A delegation from an app to itself.
const SELF_DELEGATION: Rejection =
    Rejection::new(RejectionKind::Rejected, "an app is not delegated to itself");
/// A delegation by someone who does not reach both apps.
const DELEGATION_NEEDS_REACH: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only who reaches both apps lets one act on the other as them",
);
/// A delegation whose methods are empty, too many, repeated or not methods.
const BAD_DELEGATED_METHODS: Rejection =
    Rejection::new(RejectionKind::Rejected, "not a list of methods to delegate");
/// An instance invite by someone who may not change the instance's access.
const ONLY_MANAGERS_INVITE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only whoever may change the instance's access invites its guests",
);
/// An instance invite whose scope does not fit.
const INVITE_SCOPE_TOO_LARGE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an invite's scope is at most 256 bytes of JSON",
);
/// An instance invite outside 1 to [`MAX_APP_INVITE_USES`] uses.
const BAD_INVITE_USES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an instance invite admits 1 to 1000 uses",
);
/// An instance invite that lasts past [`MAX_APP_INVITE_TTL_SECS`].
const INVITE_TOO_LONG: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an instance invite lasts at most 90 days",
);
/// A public link made by someone who may not change the instance's access.
const ONLY_MANAGERS_MAKE_LINKS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only whoever may change the instance's access makes its public links",
);
/// A public link's rate outside 1 to [`MAX_PUBLIC_LINK_RATE`].
const BAD_LINK_RATE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a public link admits 1 to 600 calls a minute per visitor",
);
const BAD_LINK_BODY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a public link takes visitors' bodies of at most 16 MiB",
);
const ONLY_MANAGERS_SET_LINK_BODIES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only whoever may change the instance's access sets what its public links take",
);
/// What `SetEmbedSites` answers to someone who does not manage the instance.
const ONLY_MANAGERS_SET_EMBED_SITES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the instance's owner or an admin of its organization names the websites that may frame its pages",
);
/// A public link's label that is too long or not one line.
const BAD_LINK_LABEL: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a public link's label is one line of at most 64 characters",
);
/// A public link of that key exists already.
const LINK_EXISTS: Rejection = Rejection::new(RejectionKind::Rejected, "public link exists");
/// A public link revoked by someone neither its creator nor a manager of the access.
const ONLY_CREATOR_OR_MANAGERS_REVOKE_LINK: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the link's creator or whoever may change the instance's access revokes it",
);
/// An instance invite revoked by someone neither its creator nor a manager of the guests.
const ONLY_CREATOR_OR_MANAGERS_REVOKE_INVITE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the invite's creator or whoever manages the instance's guests may revoke it",
);
/// An attachment under a name that is not a reference's.
pub(super) const NOT_A_REFERENCE_NAME: Rejection =
    Rejection::new(RejectionKind::Rejected, "not a reference's name");
/// An attachment under the name of a unit member's link.
const UNIT_MEMBER_LINKED: Rejection =
    Rejection::new(RejectionKind::Rejected, "a unit member's link stays");
/// A member joining an instance of another organization or owner.
pub(super) const JOIN_OTHER_OWNER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a unit member joins an instance of its own organization and owner",
);
/// A member joining under a name the instance links or attaches already.
pub(super) const JOIN_NAME_TAKEN: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the instance already links or attaches an app under this name",
);
/// A member joining a unit already nested as deep as a unit goes.
pub(super) const JOIN_TOO_DEEP: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "apps a release creates nest at most `MAX_UNIT_DEPTH` deep",
);
/// An attachment of an app that does not exist.
const NO_ATTACH_TARGET: Rejection =
    Rejection::new(RejectionKind::Rejected, "no such app to attach");
/// An attachment of the app itself or of another organization's app.
const ATTACH_SAME_ORG: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only another app of the same organization is attached",
);
/// A new attachment past [`MAX_ATTACHED`].
const TOO_MANY_ATTACHED: Rejection =
    Rejection::new(RejectionKind::Rejected, "too many attached apps");
/// An instance's metadata would gain or change `unit`, which only the node sets.
const UNIT_IS_THE_NODES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "`unit` in metadata is the node's: it marks the apps a release creates",
);
/// A metadata change by someone neither the app's owner nor an admin of its organization.
const ONLY_OWNER_OR_ADMIN_SETS_METADATA: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the owner or an org admin sets an app's metadata",
);

/// Judge the proof a command of this area carries ([`super::authorize`]).
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        // An update applying on its own carries no person's consent: the app's policy is
        // its authority, judged at apply (`SystemState::auto_update_gate`).
        SystemCmd::UpgradeApp {
            auto: true,
            by_operator: false,
            run: None,
            actor,
            ..
        } if actor == AUTO_UPDATE => Ok(None),
        SystemCmd::UpgradeApp { auto: true, .. } => Err(AUTO_UPDATE_REFUSED),
        SystemCmd::UpgradeApp {
            app_id,
            bundle,
            by_operator,
            actor,
            at,
            run: None,
            consent,
            release,
            compute_bundle,
            ..
        } => authorize_upgrade(
            proofs,
            (app_id, bundle, compute_bundle.as_deref(), release.as_ref()),
            *by_operator,
            actor,
            *at,
            consent,
        ),
        SystemCmd::UpgradeApp {
            app_id,
            bundle,
            by_operator,
            actor,
            run: Some(run),
            release: target,
            ..
        } => authorize_run_upgrade(
            proofs,
            app_id,
            bundle,
            *by_operator,
            actor,
            run,
            target.as_ref(),
        ),
        SystemCmd::StartUpgradeRun {
            org, run, consent, ..
        } => authorize_start_upgrade_run(proofs, org, run, consent),
        SystemCmd::TransferApp {
            app_id,
            to,
            actor,
            consent,
            ..
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            proofs.states(&statement, app_id, "__transfer", &|a| a["to"] == json!(to))?;
            Ok(Some(used))
        }
        SystemCmd::SpendJointExport { .. } => joint::authorize_export(proofs, cmd),
        SystemCmd::MoveApp {
            app_id,
            to_org,
            actor,
            consent,
            bring_members,
            ..
        }
        | SystemCmd::ReleaseApp {
            app_id,
            to_org,
            actor,
            consent,
            bring_members,
            ..
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let args = move_app_args(to_org, *bring_members);
            proofs.states(&statement, app_id, "__move", &|a| *a == args)?;
            Ok(Some(used))
        }
        SystemCmd::SetDelegation {
            account,
            source,
            target,
            methods: Some(methods),
            consent,
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(account, consent)?)?;
            let args = delegation_args(target, methods);
            proofs.states(&statement, source, "__delegate", &|a| *a == args)?;
            Ok(Some(used))
        }
        // Taking a grant back narrows what an app may do as the person: no consent.
        SystemCmd::SetDelegation { methods: None, .. } => Ok(None),
        SystemCmd::CreateAppInvite {
            invite_key,
            invite,
            actor,
            consent,
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let args = super::app_invite_args(invite_key, invite);
            proofs.states(&statement, &invite.app, "__create_app_invite", &|a| {
                *a == args
            })?;
            Ok(Some(used))
        }
        SystemCmd::CreatePublicLink {
            link_key,
            link,
            actor,
            consent,
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let args = super::public_link_args(link_key, link);
            proofs.states(&statement, &link.app, "__create_public_link", &|a| {
                *a == args
            })?;
            Ok(Some(used))
        }
        SystemCmd::RevokePublicLink {
            app_id,
            link_key,
            actor,
            consent,
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let args = json!({ "linkKey": link_key });
            proofs.states(&statement, app_id, "__revoke_public_link", &|a| *a == args)?;
            Ok(Some(used))
        }
        SystemCmd::SetPublicLinkBodies {
            app_id,
            link_key,
            max_body_bytes,
            actor,
            consent,
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let args = super::public_link_bodies_args(link_key, *max_body_bytes);
            proofs.states(&statement, app_id, "__set_public_link_bodies", &|a| {
                *a == args
            })?;
            Ok(Some(used))
        }
        SystemCmd::RevokeAppInvite {
            app_id,
            invite_key,
            actor,
            consent,
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let args = json!({ "inviteKey": invite_key });
            proofs.states(&statement, app_id, "__revoke_app_invite", &|a| *a == args)?;
            Ok(Some(used))
        }
        SystemCmd::RedeemAppInvite {
            invite_key,
            account,
            now,
            signature,
        } => authorize_invite_redemption(proofs, invite_key, account, *now, signature),
        SystemCmd::LinkApp {
            app_id,
            name,
            target,
            actor,
            consent,
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let args = link_app_args(name, target.as_deref());
            proofs.states(&statement, app_id, "__link", &|a| *a == args)?;
            Ok(Some(used))
        }
        SystemCmd::SetEmbedSites {
            app_id,
            sites,
            actor,
            consent,
        } => {
            let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
            let args = super::embed_sites_args(sites);
            proofs.states(&statement, app_id, "__set_embed_sites", &|a| *a == args)?;
            Ok(Some(used))
        }
        SystemCmd::SetReplicas {
            app_id,
            replicas,
            step,
            proof,
        } => authorize_replicas(proofs, app_id, replicas, step.as_ref(), proof),
        SystemCmd::DecideDifference {
            app_id,
            group,
            index,
            seen,
            right,
            proof,
            ..
        } => {
            let (statement, used) = proofs.fresh_operator(proof)?;
            let args = differences::difference_args(*group, *index, seen, right.as_deref());
            proofs.states(&statement, app_id, "__digest_difference", &|a| *a == args)?;
            Ok(Some(used))
        }
        SystemCmd::RestoreApp {
            app_id,
            source,
            proof,
            bundle,
            compute_bundle,
            use_backup_secrets,
            replicas,
            left,
        } => {
            let (statement, used) = proofs.fresh_operator(proof)?;
            let code = (bundle.as_str(), compute_bundle.as_deref());
            let now = proofs.s.apps.records.get(app_id).map(|a| a.group);
            let group = left.map(|l| l.group).or(now).ok_or(NO_SUCH_APP)?;
            let place = (group, replicas.as_slice());
            let args = proofs
                .s
                .restore_args(app_id, source, code, place, *use_backup_secrets);
            proofs.states(&statement, app_id, "__restore_app", &|a| *a == args)?;
            Ok(Some(used))
        }
        _ => Ok(None),
    }
}

/// An `UpgradeApp` outside a run: an upgrade key's signature, the operator's,
/// or the actor's consent, each over this bundle.
fn authorize_upgrade(
    proofs: &Proofs<'_>,
    (app_id, bundle, compute, release): (&str, &str, Option<&str>, Option<&PackageRef>),
    by_operator: bool,
    actor: &str,
    at: u64,
    consent: &Value,
) -> Result<Option<String>, Rejection> {
    let state = proofs.s;
    // A move off the instance's lineage is consented to as such: the statement names its target.
    let leaves = state
        .apps
        .records
        .get(app_id)
        .is_some_and(|app| state.leaves_lineage(app, release));
    let stated = release.and_then(|r| state.lineage_move_args(r));
    let says_move = |a: &Value| !leaves || stated.as_ref().is_some_and(|s| a["moveLineage"] == *s);
    // An upgrade key's signature, judged against the key as the log
    // holds it now: revoked or expired, it proves nothing.
    if let (false, Some(key_id)) = (by_operator, crate::proof::key_proof_id(consent)) {
        if state.is_joint(actor) {
            return Err(NO_SUCH_API_KEY);
        }
        let key = state
            .accounts
            .api_keys
            .values()
            .find(|k| k.key_id == key_id && k.account == actor)
            .ok_or(NO_SUCH_API_KEY)?;
        let scope = state.key_may_upgrade(key, app_id, bundle, at)?;
        let (_, statement, used) = crate::proof::verify_key_upgrade(consent, &scope.proof_key)?;
        let (statement, used) = proofs.fresh((statement, used))?;
        proofs.states(&statement, app_id, "__upgrade", &|a| {
            a["bundle"] == json!(bundle) && says_move(a)
        })?;
        return Ok(Some(used));
    }
    let (statement, used) = if by_operator {
        proofs.fresh_operator(consent)?
    } else {
        proofs.fresh(proofs.consent_of(actor, consent)?)?
    };
    // Its members approve the release and its compute component by name: another package may ship
    // the same bundle with other code beside it.
    let whole = by_operator || !state.is_joint(actor);
    if !whole && release.is_some_and(|r| !state.is_whole_release(r, bundle, compute)) {
        return Err(COMPUTE_NOT_SHIPPED.into());
    }
    let says_release =
        |a: &Value| whole || (a["release"] == json!(release) && a["compute"] == json!(compute));
    let org = by_operator.then(|| state.statement_org(app_id)).flatten();
    let says_org = |a: &Value| org.is_none_or(|org| a["org"] == org);
    proofs.states(&statement, app_id, "__upgrade", &|a| {
        a["bundle"] == json!(bundle) && says_org(a) && says_move(a) && says_release(a)
    })?;
    Ok(Some(used))
}

/// An `UpgradeApp` of a run: one the run's consent named, to the release it names.
fn authorize_run_upgrade(
    proofs: &Proofs<'_>,
    app_id: &str,
    bundle: &str,
    by_operator: bool,
    actor: &str,
    run: &str,
    target: Option<&PackageRef>,
) -> Result<Option<String>, Rejection> {
    // One consent covers the run (`StartUpgradeRun`); each app's
    // upgrade must be one the run named, to the release it names.
    // The run is kept by the organization that started it: the app's
    // own, or the publisher's for a publisher's run over every
    // instance of its package (as `note_run` finds it).
    let state = proofs.s;
    let upgrade_run = state
        .orgs
        .records
        .values()
        .find_map(|o| o.upgrade_runs.get(run))
        .ok_or(NO_SUCH_UPGRADE_RUN)?;
    // A run is one person's consent, never a joint account's members'.
    if state.is_joint(actor) {
        return Err(NOT_IN_RUN.into());
    }
    let by = if by_operator { OPERATOR } else { actor };
    let (package, version) = upgrade_run.target_of(app_id);
    let release = state
        .packages
        .records
        .get(package)
        .and_then(|p| p.versions.get(version));
    if upgrade_run.by != by
        || upgrade_run.finished
        || !upgrade_run.apps.iter().any(|id| id == app_id)
        || !release.is_some_and(|v| v.app_parts().values().any(|h| h == bundle))
        || target.is_some_and(|t| t.package != package || t.version != version)
    {
        return Err(NOT_IN_RUN.into());
    }
    Ok(None)
}

/// A `StartUpgradeRun`: the starter's (or the operator's) consent over the
/// run's terms, as the kind of run it is states them.
fn authorize_start_upgrade_run(
    proofs: &Proofs<'_>,
    org: &str,
    run: &crate::types::UpgradeRun,
    consent: &Value,
) -> Result<Option<String>, Rejection> {
    let state = proofs.s;
    let (statement, used) = if run.by == OPERATOR {
        proofs.fresh_operator(consent)?
    } else {
        proofs.fresh(proofs.consent_of(&run.by, consent)?)?
    };
    let subject = format!("org:{org}");
    let same = |a: &Value| {
        a["package"] == json!(run.package)
            && a["version"] == json!(run.version)
            && a["team"] == json!(run.team)
            && a["cascade"].as_bool().unwrap_or(false) == run.cascade
    };
    if statement.method == "__upgrade_unit" {
        // A unit's run: the instance, its version and each member's target, as
        // the consent states them; which members it covers is the state's.
        proofs.states(&statement, &subject, "__upgrade_unit", &|a| {
            a["package"] == json!(run.package)
                && a["version"] == json!(run.version)
                && a["targets"] == json!(run.targets)
        })?;
        if run.team.is_some() || run.cascade {
            return Err(CONSENT_FOR_ANOTHER_CHANGE);
        }
    } else if statement.method == "__upgrade_published" {
        // A publisher's run over every instance of its package: no
        // team; each app is still judged at apply (`may_upgrade`).
        proofs.states(&statement, &subject, "__upgrade_published", &|a| {
            a["package"] == json!(run.package) && a["version"] == json!(run.version)
        })?;
        if run.team.is_some() || run.cascade {
            return Err(CONSENT_FOR_ANOTHER_CHANGE);
        }
    } else if statement.method == "__upgrade_org_retry" {
        // A retry repeats a run of the same org under its terms.
        let previous = statement.args()["run"]
            .as_str()
            .and_then(|p| state.orgs.records.get(org)?.upgrade_runs.get(p))
            .ok_or(CONSENT_FOR_ANOTHER_CHANGE)?;
        let terms = json!({
            "package": previous.package, "version": previous.version,
            "team": previous.team, "cascade": previous.cascade,
        });
        proofs.states(&statement, &subject, "__upgrade_org_retry", &|_| {
            same(&terms)
        })?;
    } else {
        proofs.states(&statement, &subject, "__upgrade_org", &same)?;
    }
    Ok(Some(used))
}

/// A `RedeemAppInvite`: the token's key signs the redemption, so only a node
/// the redeemer gave the token to can make it, and only once.
fn authorize_invite_redemption(
    proofs: &Proofs<'_>,
    invite_key: &str,
    account: &str,
    now: u64,
    signature: &str,
) -> Result<Option<String>, Rejection> {
    let state = proofs.s;
    if !state.apps.app_invites.contains_key(invite_key) {
        return Err(super::APP_INVITE_GONE.into());
    }
    let used = crate::proof::verify_invite_redeem(invite_key, account, now, signature)?;
    if state.used_proofs.contains_key(&used) {
        return Err(REDEMPTION_USED);
    }
    Ok(Some(used))
}

/// A `SetReplicas`: the operator's signature over the move's target, for each of the move's
/// writes ([`MoveStep`]). Without a step the target spends it, and the union before leaves it.
fn authorize_replicas(
    proofs: &Proofs<'_>,
    app_id: &str,
    replicas: &[u64],
    step: Option<&MoveStep>,
    proof: &Value,
) -> Result<Option<String>, Rejection> {
    let state = proofs.s;
    let steps = state.cluster_brings(cluster_version::Feature::ReplicaMoveSteps);
    // So no write without a step applies after one with a step, in any log.
    if step.is_some() && !steps {
        return Err(MOVE_STEPS_TOO_EARLY);
    }
    let app = state.apps.records.get(app_id).ok_or(NO_SUCH_APP)?;
    if step.is_none() && (steps || app.moving.is_some()) {
        return Err(MOVE_NAMES_NO_STEP);
    }
    let (signed, id) = proofs.operator(proof)?;
    // The move under way goes on with the signature it spent; nothing else does.
    let under_way = step.is_some() && app.moving.as_ref() == Some(&id);
    if step == Some(&MoveStep::Finish) && !under_way {
        return Err(MOVE_REPLACED);
    }
    let (statement, used) = if under_way {
        (signed.statement, id)
    } else {
        proofs.fresh_operator(proof)?
    };
    if let Some(MoveStep::Begin { org, epoch }) = step {
        if !under_way && (app.org != *org || app.replicas_epoch != *epoch) {
            return Err(MOVE_REPLACED);
        }
    }
    let target: BTreeSet<u64> = serde_json::from_value(statement.args()["replicas"].clone())
        .map_err(|_| CONSENT_FOR_ANOTHER_CHANGE)?;
    let args = state.app_statement(app_id, json!({ "replicas": target }));
    // The move under way was judged as it began, maybe in another organization.
    proofs.states(&statement, app_id, "__set_replicas", &|a| {
        under_way || *a == args
    })?;
    let wanted: BTreeSet<u64> = replicas.iter().copied().collect();
    if wanted.len() != replicas.len() {
        return Err(NODE_NAMED_TWICE);
    }
    let union: BTreeSet<u64> = app.replicas.iter().chain(&target).copied().collect();
    match step {
        Some(MoveStep::Begin { .. }) if wanted == union => Ok(Some(used)),
        Some(MoveStep::Finish) | None if wanted == target => Ok(Some(used)),
        None if wanted == union => Ok(None),
        _ => Err(CONSENT_FOR_ANOTHER_CHANGE),
    }
}

/// Load what a `MoveApp` carries for the target's tenant group to judge it:
/// the app and its source organization where this state lacks them, and the
/// source's members' accounts. `None` for a move that carries nothing; else whether the app was loaded, and the source loaded.
fn moved_in(
    state: &mut SystemState,
    app_id: &str,
    app: Option<Box<AppRecord>>,
    source: Option<Box<Org>>,
    accounts: Vec<Account>,
) -> Option<(bool, Option<OrgId>)> {
    let (app, source) = (app?, source?);
    if app.app_id != app_id || app.org != source.org_id {
        return None;
    }
    let app_loaded = !state.apps.records.contains_key(app_id);
    if app_loaded {
        let _prev = state.apps.records.insert(app_id.to_owned(), *app);
    }
    let source_loaded = (!state.orgs.records.contains_key(&source.org_id)).then(|| {
        let id = source.org_id.clone();
        let _prev = state.orgs.records.insert(id.clone(), *source);
        id
    });
    for account in accounts {
        state.hold_account(account);
    }
    Some((app_loaded, source_loaded))
}

/// Apply a `LandApp`: answers where the app went, `null` where it stayed. One whose move does not
/// wait here any more answers as that move ended.
fn end_waiting_move(
    state: &mut SystemState,
    org: &str,
    app_id: &str,
    nonce: &str,
    released: bool,
) -> Result<Value, Rejection> {
    let waits = state.apps.waiting_moves.get(app_id);
    let Some(waiting) = waits.filter(|w| w.judged.nonce == nonce).cloned() else {
        return Ok(state.apps.records.get(app_id).map_or(
            Value::Null,
            |app| json!({ "org": app.org, "grants": app.access }),
        ));
    };
    if !state.orgs.records.contains_key(org) {
        return Err(NO_SUCH_ORG);
    }
    let _ended = state.apps.waiting_moves.remove(app_id);
    if !released {
        return Ok(Value::Null);
    }
    let _back = state.apps.moved_out.remove(app_id);
    let _by = (state.apps.moved_in).insert(app_id.to_owned(), nonce.to_owned());
    let WaitingMove { judged, actor, .. } = waiting;
    let _new = (state.apps.records).insert(app_id.to_owned(), judged.app.clone());
    state.land_app(&judged, org, &actor)
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
///
/// A command with more fields than a function takes arguments (`UpgradeApp`,
/// `UpgradeFailed`) goes whole to its function, which takes its fields by name.
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let state = &mut *m.state;
    match cmd {
        SystemCmd::CreateApp {
            app,
            org,
            unit_offer,
            join,
        } => create_app(state, *app, org.map(|o| *o), unit_offer, join),
        cmd @ SystemCmd::UpgradeApp { .. } => upgrade_app(state, cmd),
        cmd @ SystemCmd::UpgradeFailed { .. } => upgrade_failed(state, cmd),
        SystemCmd::StartUpgradeRun {
            org,
            run,
            consent,
            published,
        } => start_upgrade_run(state, org, *run, &consent, published.as_deref()),
        SystemCmd::NoteRunOutcome {
            org,
            run_id,
            app_id,
            error,
        } => {
            let ours = state
                .orgs
                .records
                .get(&org)
                .and_then(|o| o.upgrade_runs.get(&run_id))
                .is_some_and(|r| r.apps.contains(&app_id));
            if !ours {
                return Err(NO_SUCH_RUN);
            }
            if error.is_some() && state.run_did(&run_id, &app_id) {
                return Ok(json!({ "stale": true }));
            }
            state.note_run(Some(&run_id), &app_id, error);
            Ok(Value::Null)
        }
        SystemCmd::FinishUpgradeRun { org, run_id } => {
            let organization = state.orgs.records.get_mut(&org).ok_or(NO_SUCH_ORG)?;
            let upgrade_run = organization
                .upgrade_runs
                .get_mut(&run_id)
                .ok_or(NO_SUCH_RUN)?;
            upgrade_run.finished = true;
            Ok(serde_json::to_value(&*upgrade_run).unwrap_or_default())
        }
        SystemCmd::SetAlias {
            account,
            alias,
            app,
        } => set_alias(state, account, alias, app),
        SystemCmd::TransferApp {
            app_id,
            to,
            actor,
            org,
            ..
        } => transfer_app(state, app_id, to, actor, org.map(|o| *o)),
        SystemCmd::SpendJointExport {
            app_id, to, actor, ..
        } => joint::export(state, &app_id, &to, &actor),
        SystemCmd::MoveApp {
            app_id,
            to_org,
            actor,
            bring_members,
            nonce,
            app,
            source,
            accounts,
            payer,
            waits,
            ..
        } => {
            let whole = app.is_some() && source.is_some();
            if waits != state.cluster_brings(cluster_version::Feature::WaitingMoves)
                || (waits && !whole)
            {
                return Err(MOVE_OF_ANOTHER_VERSION);
            }
            if state.apps.waiting_moves.contains_key(&app_id) {
                return Err(MOVE_WAITS);
            }
            // A copy that a move of an earlier cluster version left here, the source holding the app
            // still: the move is judged without it, and the app lands in its place.
            let here = state.apps.records.get(&app_id).map(|a| &a.org);
            let comes = app.as_ref().is_some_and(|a| a.org != to_org);
            let left = (waits && comes && here == Some(&to_org))
                .then(|| state.apps.records.remove(&app_id))
                .flatten();
            // Root's accounting, loaded for the judgment and put back after.
            let held = payer.map(|p| {
                let p = *p;
                (
                    state.apps.app_file_bytes.replace(p.app_file_bytes),
                    state.apps.payer_file_bytes.replace(p.payer_file_bytes),
                    state.compute.runs.replace(p.compute),
                )
            });
            // On the target's tenant group, judged against the app and its source
            // as their own tenant held them at propose: loaded for the judgment,
            // the source dropped after (its own tenant lets the app go,
            // `ReleaseApp`), the app kept where the move put it.
            let scratch = moved_in(state, &app_id, app, source, accounts);
            let judged = state.judge_move(&app_id, &to_org, bring_members, &actor, nonce);
            let moved = if waits {
                judged.map(|judged| {
                    let answer = json!(judged);
                    let waiting = WaitingMove {
                        to: to_org.clone(),
                        judged,
                        actor,
                    };
                    let _none = state.apps.waiting_moves.insert(app_id.clone(), waiting);
                    answer
                })
            } else {
                judged.and_then(|judged| state.land_app(&judged, &to_org, &actor))
            };
            if let Some((app_loaded, source_loaded)) = scratch {
                if let Some(org) = source_loaded {
                    let _gone = state.orgs.records.remove(&org);
                }
                if app_loaded && (waits || moved.is_err()) {
                    let _gone = state.apps.records.remove(&app_id);
                }
            }
            if let Some(left) = left {
                let _back = state.apps.records.insert(app_id.clone(), left);
            }
            if let Some((files, payers, compute)) = held {
                let _loaded = state.apps.app_file_bytes.replace(files);
                let _loaded = state.apps.payer_file_bytes.replace(payers);
                let _loaded = state.compute.runs.replace(compute);
            }
            moved
        }
        SystemCmd::ReleaseApp {
            app_id,
            to_org,
            actor,
            bring_members,
            judged,
            ..
        } => {
            let to = match judged {
                Some(judged) => {
                    state.check_judged(&app_id, &judged, bring_members)?;
                    let nonce = judged.nonce;
                    MovedOut::By { to: to_org, nonce }
                }
                None => MovedOut::To(to_org),
            };
            state.release_moved_app(&app_id, to, &actor)
        }
        SystemCmd::KeepApp { app_id, nonce, .. } => {
            let kept = state.apps.records.get_mut(&app_id).map(|app| {
                app.replicas_epoch += 1;
            });
            let by = |m: &MovedOut| matches!(m, MovedOut::By { nonce: by, .. } if *by == nonce);
            let released = kept.is_none() && state.apps.moved_out.get(&app_id).is_some_and(by);
            Ok(json!({ "released": released }))
        }
        SystemCmd::LandApp {
            org,
            app_id,
            nonce,
            released,
        } => end_waiting_move(state, &org, &app_id, &nonce, released),
        SystemCmd::DeleteApp {
            app_id,
            actor,
            members,
        } => delete_app(state, app_id, actor, members),
        SystemCmd::SetReplicas {
            app_id,
            replicas,
            step,
            proof,
        } => set_replicas(state, app_id, replicas, step, &proof),
        SystemCmd::ReportDifference {
            app_id,
            group,
            index,
            version,
            digests,
            more,
            founding,
            agreed,
            confirmed,
            by,
            at,
        } => {
            let of = (app_id, group, founding.as_deref());
            let said = (by, at, confirmed);
            differences::report(state, of, (index, version), &digests, agreed, said, more)
        }
        SystemCmd::NoteAgreement {
            group,
            index,
            mut nodes,
            by,
        } => {
            let _new = nodes.insert(by);
            differences::note_agreement(state, group, index, &nodes)
        }
        SystemCmd::DecideDifference {
            app_id,
            group,
            index,
            seen,
            right,
            record,
            at,
            ..
        } => {
            let (right, record) = (right.as_deref(), record.map(|r| *r));
            differences::decide(state, (&app_id, group), index, &seen, right, record, at)
        }
        SystemCmd::RestoreApp {
            app_id,
            replicas,
            bundle,
            compute_bundle,
            source,
            use_backup_secrets,
            left,
            ..
        } => {
            state.leaves(&app_id, left)?;
            let restore = crate::types::PendingRestore {
                seed: replicas.first().copied(),
                source: Some(source),
                use_backup_secrets,
                secrets_as_of: left.and_then(|l| l.secrets_as_of),
            };
            restore_app(state, app_id, replicas, (bundle, compute_bundle), restore)
        }
        SystemCmd::FinishRestore {
            app_id,
            group,
            secrets_confirmed,
        } => finish_restore(state, app_id, (group, secrets_confirmed)),
        SystemCmd::SetAccess {
            app_id,
            access,
            actor,
            org,
        } => set_access(state, app_id, access, actor, org.map(|o| *o)),
        SystemCmd::SetDelegation {
            account,
            source,
            target,
            methods,
            ..
        } => set_delegation(state, account, source, target, methods),
        SystemCmd::CreateAppInvite {
            invite_key,
            invite,
            actor,
            ..
        } => create_app_invite(state, invite_key, invite, actor),
        SystemCmd::CreatePublicLink {
            link_key,
            link,
            actor,
            ..
        } => create_public_link(state, link_key, link, actor),
        SystemCmd::RevokePublicLink {
            app_id,
            link_key,
            actor,
            ..
        } => revoke_public_link(state, app_id, link_key, actor),
        SystemCmd::SetPublicLinkBodies {
            app_id,
            link_key,
            max_body_bytes,
            actor,
            ..
        } => set_public_link_bodies(state, &app_id, &link_key, max_body_bytes, &actor),
        SystemCmd::RevokeAppInvite {
            app_id,
            invite_key,
            actor,
            ..
        } => revoke_app_invite(state, app_id, invite_key, actor),
        SystemCmd::RedeemAppInvite {
            invite_key,
            account,
            now,
            ..
        } => redeem_app_invite(state, invite_key, account, now),
        SystemCmd::LinkApp {
            app_id,
            name,
            target,
            actor,
            ..
        } => link_app(state, app_id, name, target, actor),
        SystemCmd::SetEmbedSites {
            app_id,
            sites,
            actor,
            ..
        } => set_embed_sites(state, &app_id, sites, &actor),
        SystemCmd::SetAppMetadata {
            app_id,
            metadata,
            actor,
            org,
        } => set_app_metadata(state, app_id, metadata, actor, org.map(|o| *o)),
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached apps::apply"),
    }
}

/// Create an app: the rules it must meet, then its record in a group of its own.
fn create_app(
    state: &mut SystemState,
    mut app: AppRecord,
    org: Option<Org>,
    unit_offer: Option<PackageRef>,
    join: Option<crate::types::UnitJoin>,
) -> Result<Value, Rejection> {
    state.create_refusal(&app, org.as_ref(), unit_offer.as_ref(), join.as_ref())?;
    *state.apps.next_group = state.apps.next_group.max(1) + 1;
    app.group = *state.apps.next_group;
    app.restore = None;
    app.unrestored = false;
    app.moving = None;
    app.replicas_epoch = 0;
    app.lineage = state.lineage_of(app.release.as_ref(), &app.bundle, app.created_at);
    let out = json!({ "appId": app.app_id, "group": app.group, "replicas": app.replicas });
    // Made where root applies it: the instance counts itself against its deployment's cap
    // from here on, so the place its install held goes (`ReserveInstance`).
    let _held = state.deployments.instance_reservations.remove(&app.app_id);
    if let Some(join) = join {
        if let Some(instance) = state.apps.records.get_mut(&join.app) {
            let _was = instance.links.insert(join.name, app.app_id.clone());
        }
    }
    let _prev = state.apps.records.insert(app.app_id.clone(), app);
    Ok(out)
}

impl SystemState {
    /// The refusal `CreateApp` would answer for `app`, read-only: what apply judges and the
    /// node asks before a passkey (`org` as baked into the entry).
    pub fn create_refusal(
        &self,
        app: &AppRecord,
        org: Option<&Org>,
        unit_offer: Option<&PackageRef>,
        join: Option<&crate::types::UnitJoin>,
    ) -> Result<(), Rejection> {
        // The app's organization as its own shard (its tenant group) holds it, baked into
        // the entry at propose; apply cannot read another shard
        // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        // `None` reads the organization from this state.
        let org = self.org_carried(&app.org, org);
        check_bundle(
            self,
            &app.bundle,
            app.compute_bundle.as_deref(),
            app.components,
        )?;
        check_release_ships(self, app.release.as_ref(), &app.bundle)?;
        check_components_are_releases(self, app)?;
        check_quota(self, app)?;
        check_new_app_id(self, app)?;
        check_deployment_offer(self, app, unit_offer)?;
        check_outside_offers(self, app, unit_offer)?;
        check_org_membership(org, app)?;
        check_create_capability(org, app)?;
        check_new_package_installer(self, org, app)?;
        self.check_grants(&app.org, org, app.access.grants())?;
        check_team_writes(org, app)?;
        check_unit_owned(self, app)?;
        if let Some(join) = join {
            check_unit_join(self, app, join)?;
        }
        Ok(())
    }
}

/// A new app names only apps of its own organization and owner: a unit shares its guest list. Older
/// clusters took any, so what they logged still applies as it did.
fn check_unit_owned(state: &SystemState, app: &AppRecord) -> Result<(), Rejection> {
    let owned = |id: &AppId| {
        let named = state.apps.records.get(id);
        named.is_some_and(|m| m.org == app.org && m.owner == app.owner)
    };
    if state.cluster_brings(super::cluster_version::Feature::JointAccounts)
        && !app.links.values().chain(app.attached.values()).all(owned)
    {
        return Err(JOIN_OTHER_OWNER);
    }
    Ok(())
}

/// A member joins an instance of its own organization and owner, under a reference's name
/// none of the instance's links or attachments holds, no deeper than a unit nests.
fn check_unit_join(
    state: &SystemState,
    app: &AppRecord,
    join: &crate::types::UnitJoin,
) -> Result<(), Rejection> {
    let instance = state.apps.records.get(&join.app).ok_or(NO_SUCH_APP)?;
    if instance.org != app.org || instance.owner != app.owner {
        return Err(JOIN_OTHER_OWNER);
    }
    if !calimero_bundle::is_use_name(&join.name) {
        return Err(NOT_A_REFERENCE_NAME);
    }
    if instance.links.contains_key(&join.name) || instance.attached.contains_key(&join.name) {
        return Err(JOIN_NAME_TAKEN);
    }
    if state.unit_depth(&join.app) >= crate::limits::MAX_UNIT_DEPTH {
        return Err(JOIN_TOO_DEEP);
    }
    Ok(())
}

/// The bundle is known, is not a compute component where an app component is
/// due, and ships the compute component named beside it.
fn check_bundle(
    state: &SystemState,
    bundle: &str,
    compute_bundle: Option<&str>,
    components: Components,
) -> Result<(), Rejection> {
    if !state.packages.bundles.contains_key(bundle) {
        return Err(UNKNOWN_BUNDLE);
    }
    if components.is_app() && state.is_compute_bundle(bundle) {
        return Err(COMPUTE_NOT_AN_APP.into());
    }
    if !state.ships_compute(bundle, compute_bundle) {
        return Err(COMPUTE_NOT_SHIPPED.into());
    }
    Ok(())
}

/// A release named for the app ships its bundle.
fn check_release_ships(
    state: &SystemState,
    release: Option<&PackageRef>,
    bundle: &str,
) -> Result<(), Rejection> {
    if release.is_some_and(|r| !state.release_ships(r, bundle)) {
        return Err(RELEASE_NOT_SHIPPED.into());
    }
    Ok(())
}

/// The app has the components its release has.
fn check_components_are_releases(state: &SystemState, app: &AppRecord) -> Result<(), Rejection> {
    if state.components_of(app.release.as_ref()) != app.components {
        return Err(COMPONENTS_NOT_RELEASES.into());
    }
    Ok(())
}

/// The owner holds fewer apps than the per-account quota allows.
fn check_quota(state: &SystemState, app: &AppRecord) -> Result<(), Rejection> {
    let owned = state
        .apps
        .records
        .values()
        .filter(|a| a.owner == app.owner)
        .count();
    if owned >= state.fleet.quotas.max_apps_per_account as usize {
        return Err(Rejection::quota("apps"));
    }
    Ok(())
}

/// No app has the new app's id, and it has the form a node gives one.
pub(super) fn check_new_app_id(state: &SystemState, app: &AppRecord) -> Result<(), Rejection> {
    let given = || {
        let bytes = calimero_identity::from_b64url(&app.app_id);
        !app.app_id.starts_with('-')
            && !app.app_id.contains('=')
            && bytes.is_ok_and(|b| b.len() == 16)
    };
    if state.cluster_brings(cluster_version::Feature::OperatorStatements) && !given() {
        return Err(BAD_APP_ID);
    }
    if state.apps.records.contains_key(&app.app_id) {
        return Err(APP_EXISTS);
    }
    Ok(())
}

/// An app from a deployment runs a release the deployment offers (a unit's
/// member, one the offer of its instance's release covers).
fn check_deployment_offer(
    state: &SystemState,
    app: &AppRecord,
    unit_offer: Option<&PackageRef>,
) -> Result<(), Rejection> {
    let Some(id) = &app.deployment else {
        return Ok(());
    };
    let deployment = state
        .deployments
        .records
        .get(id)
        .ok_or(NO_SUCH_DEPLOYMENT)?;
    let offered = |r: &PackageRef| {
        deployment
            .apps
            .values()
            .any(|o| o.package == r.package && o.version == r.version)
    };
    let covered = match unit_offer {
        // A unit's member runs a release of its own: the deployment's offer of
        // its instance's release covers it.
        Some(offer) => app.release.is_some() && offered(offer),
        None => {
            state.offers_bundle(deployment, &app.bundle) && app.release.as_ref().is_none_or(offered)
        }
    };
    if !covered {
        return Err(NOT_OFFERED);
    }
    Ok(())
}

/// An app from no deployment names no unit offer, and where only offers
/// create, its owner may create outside them.
fn check_outside_offers(
    state: &SystemState,
    app: &AppRecord,
    unit_offer: Option<&PackageRef>,
) -> Result<(), Rejection> {
    if app.deployment.is_some() {
        return Ok(());
    }
    if unit_offer.is_some() {
        return Err(UNIT_OFFER_WITHOUT_DEPLOYMENT);
    }
    if !state.creates_outside_offers(&app.owner, app.release.as_ref(), app.created_at) {
        return Err(NOT_A_DEPLOYER);
    }
    Ok(())
}

/// The owner is a member (or above) of the app's organization. `org` is that
/// organization as its shard holds it (resolved by `create_app`).
fn check_org_membership(org: Option<&Org>, app: &AppRecord) -> Result<(), Rejection> {
    let role = org.and_then(|org| org.role(&app.owner));
    if !role.is_some_and(|r| r >= OrgRole::Member) {
        return Err(OWNER_NOT_A_MEMBER);
    }
    Ok(())
}

/// The owner holds `CREATE_APP` where the app goes: admins and the team's
/// leads do, a member only when granted (not by default).
fn check_create_capability(org: Option<&Org>, app: &AppRecord) -> Result<(), Rejection> {
    let team = app.access.the_team().map(String::as_str);
    if !org.is_some_and(|org| org.may(&app.owner, team, crate::types::caps::CREATE_APP)) {
        return Err(NEEDS_CREATE_APP);
    }
    Ok(())
}

/// In an organization whose apps have app teams, a package with none is a
/// new app there: only its owner or an admin installs it.
fn check_new_package_installer(
    state: &SystemState,
    org: Option<&Org>,
    app: &AppRecord,
) -> Result<(), Rejection> {
    if let (Some(org), Some(package)) = (org, state.package_of(app)) {
        if org.mode() != crate::types::OrgMode::Legacy
            && org.app_team(package).is_none()
            && !org.role(&app.owner).is_some_and(|r| r >= OrgRole::Admin)
        {
            return Err(ONLY_ADMINS_INSTALL.into());
        }
    }
    Ok(())
}

/// A team's app is created by someone who writes each team it admits.
fn check_team_writes(org: Option<&Org>, app: &AppRecord) -> Result<(), Rejection> {
    for team in app.access.teams() {
        if !org.is_some_and(|org| org.writes_team(&app.owner, team)) {
            return Err(NOT_IN_TEAM);
        }
    }
    Ok(())
}

/// Upgrade an app: the bundle and authority rules, the app's policy for an
/// update on its own, who may upgrade it, then its new release and record.
fn upgrade_app(state: &mut SystemState, cmd: SystemCmd) -> Result<Value, Rejection> {
    let SystemCmd::UpgradeApp {
        app_id,
        bundle,
        compute_bundle,
        by_operator,
        actor,
        at,
        run,
        consent,
        release,
        class,
        auto,
        restore_point,
        group,
    } = cmd
    else {
        // SAFETY: `apply` sends only an `UpgradeApp` here.
        unreachable!("upgrade_app applies an UpgradeApp")
    };
    let components = state.components_of(release.as_ref());
    check_bundle(state, &bundle, compute_bundle.as_deref(), components)?;
    check_release_ships(state, release.as_ref(), &bundle)?;
    if state
        .apps
        .records
        .get(&app_id)
        .is_some_and(|app| app.components != components)
    {
        return Err(COMPONENTS_CHANGED.into());
    }
    check_upgrade_authority(state, &app_id, release.as_ref(), &bundle, at, by_operator)?;
    // An update on its own is its app's policy's, judged from the log alone.
    if auto {
        let app = state.apps.records.get(&app_id).ok_or(NO_SUCH_APP)?;
        state.auto_update_gate(
            app,
            release.as_ref(),
            (&bundle, compute_bundle.as_deref()),
            class.as_ref(),
            at,
            restore_point.as_ref(),
        )?;
    }
    let allowed = if by_operator {
        state.apps.records.contains_key(&app_id)
    } else if auto {
        true
    } else {
        state
            .apps
            .records
            .get(&app_id)
            .is_some_and(|app| state.may_upgrade(app, &actor))
    };
    if !allowed {
        return Err(NOT_AN_UPGRADE_APPROVER.into());
    }
    if let (Some(ran_on), Some(app)) = (group, state.apps.records.get(&app_id)) {
        let taken_of = (restore_point.as_ref()).and_then(|p| Some(p.file.as_ref()?.group));
        if ran_on != app.group
            || app.restore.is_some()
            || taken_of.is_some_and(|of| of != app.group)
        {
            return Err(UPGRADED_GROUP_GONE);
        }
    }
    // Only a deployment's managers decide which release its instances
    // run: an owner, an organization's or publisher's run and a unit's
    // upgrade alike move one only to the release it offers.
    if let Some(app) = state.apps.records.get(&app_id) {
        state.within_deployment(app, release.as_ref(), run.as_deref())?;
    }
    // A pinned instance stays on its lineage, whoever moves it, but for its owner's explicit
    // move to another one.
    let by_person =
        !auto && !by_operator && run.is_none() && crate::proof::key_proof_id(&consent).is_none();
    let moved_to = match state.apps.records.get(&app_id) {
        Some(app) => state.lineage_after(app, release.as_ref(), by_person, class.as_ref())?,
        None => None,
    };
    // The move lands on a release its mover may use: one private to another organization is
    // not theirs to pin an instance to.
    if moved_to.is_some() {
        let owner = state.apps.records.get(&app_id).map(|a| a.owner.clone());
        let usable = release.as_ref().is_some_and(|to| {
            std::iter::once(&actor)
                .chain(owner.as_ref())
                .all(|who| state.release_used(&to.package, &to.version, who).is_some())
        });
        if !usable {
            return Err(RELEASE_NOT_USABLE);
        }
    }
    // An instance from no deployment enters another package only as its upgrader
    // could create one there.
    if !by_operator {
        if let Some(app) = state.apps.records.get(&app_id) {
            if !state.upgrades_outside_offers(app, &actor, release.as_ref(), &bundle, at) {
                return Err(NOT_A_DEPLOYER);
            }
        }
    }
    // A run moves each app it names once, along its package and
    // never back: its consent covers that, not whatever an entry
    // naming it says.
    if let Some(run_id) = &run {
        let upgrade_run = state
            .orgs
            .records
            .values()
            .find_map(|o| o.upgrade_runs.get(run_id))
            .ok_or(NO_SUCH_UPGRADE_RUN)?;
        let app = state.apps.records.get(&app_id).ok_or(NO_SUCH_APP)?;
        // The app's present group, checked above, runs this other code already: the record follows.
        let runs_there = group.is_some()
            && app.components.is_app()
            && (bundle != app.bundle || compute_bundle != app.compute_bundle);
        match state.run_may_move(upgrade_run, app) {
            Err(RUN_UNDONE) if runs_there => {}
            judged => judged?,
        }
    }
    // A run moves an app only to a release its owner may use.
    if run.is_some() {
        if let (Some(app), Some(to)) = (state.apps.records.get(&app_id), release.as_ref()) {
            let usable = state.release_offered_to(app, to, run.as_deref()).is_some()
                || state
                    .release_used(&to.package, &to.version, &app.owner)
                    .is_some()
                || (by_operator
                    && state
                        .release_used(&to.package, &to.version, OPERATOR)
                        .is_some());
            if !usable {
                return Err(RELEASE_NOT_USABLE);
            }
        }
    }
    // The class it carries is judged against the log (a red update is never
    // logged as green), and where the app's policy asks for a second approver, a
    // red or unclassified update needs another owner's or admin's first approval
    // (`SystemState::update_gate`); a unit's run is judged once, under its
    // instance's policy (`SystemState::run_update_gate`).
    let approved_by = match state.apps.records.get(&app_id) {
        Some(app) if !by_operator => state.run_update_gate(
            app,
            release.as_ref(),
            class.as_ref(),
            run.as_deref(),
            &actor,
            at,
        )?,
        _ => None,
    };
    let by = if by_operator {
        OPERATOR.to_owned()
    } else {
        actor
    };
    let org = state.apps.records.get(&app_id).map(|app| app.org.clone());
    let pins = state.lineage_of(release.as_ref(), &bundle, at);
    // A person who upgraded it themselves saw who runs its deployment now; an update
    // on its own, a key's, a run's or the operator's did not.
    let person_saw =
        !auto && !by_operator && run.is_none() && crate::proof::key_proof_id(&consent).is_none();
    let handed_over = state
        .apps
        .records
        .get(&app_id)
        .and_then(|app| state.transferred_at(app));
    let declares_egress = state.declares_bytes_egress(release.as_ref());
    let signer_now = release
        .as_ref()
        .and_then(|r| state.packages.records.get(&r.package))
        .map(|p| p.signer_id.clone());
    let keeps_point = state.cluster_brings(super::cluster_version::Feature::WholeUndos);
    let judges_file = state.cluster_brings(super::cluster_version::Feature::NamedRestorePoints);
    let unit = (state.unit_of_member(run.as_deref(), &app_id)).filter(|_| keeps_point);
    if let Some(app) = state.apps.records.get_mut(&app_id) {
        let recorded =
            app.bundle == bundle && app.compute_bundle == compute_bundle && app.release == release;
        if person_saw && handed_over.is_some() {
            app.owner_seen_at = Some(at);
        }
        app.last_upgrade = Some(crate::types::UpgradeRecord {
            from: app.bundle.clone(),
            to: bundle.clone(),
            at,
            by: by.clone(),
            ok: true,
            error: Value::Null,
            run: run.clone(),
            api_key: crate::proof::key_proof_id(&consent)
                .filter(|_| !by_operator)
                .map(str::to_owned),
            from_release: app.release.clone(),
            to_release: release.clone(),
            class: class.as_ref().map(|c| c.class),
            reasons: class.map(|c| c.reasons).unwrap_or_default(),
            approved_by,
            auto,
            undo: false,
            use_backup_secrets: false,
            after_undo: None,
        });
        // The restore point it took is the app's one undo, replacing any before;
        // without one, the app keeps none (an undo would skip this upgrade). Recorded a second
        // time, as through two nodes at once, the upgrade keeps the one it has.
        if !(keeps_point && recorded) {
            // A file of an app whose record names the code already is of the code before that.
            let same_code = app.bundle == bundle && app.compute_bundle == compute_bundle;
            let point = restore_point.map(|taken| crate::types::RestorePoint {
                from_bundle: app.bundle.clone(),
                from_compute: app.compute_bundle.clone(),
                from_release: app.release.clone(),
                to_bundle: bundle.clone(),
                to_release: release.clone(),
                at,
                by,
                run: run.clone(),
                file: taken.file.filter(|_| !(judges_file && same_code)),
                undone_at: None,
            });
            app.set_restore_point(point, unit);
        }
        if moved_to.is_some() {
            app.lineage = moved_to;
        } else if let (Some(l), Some(to)) = (app.lineage.as_mut(), release.as_ref()) {
            l.raise_floor(&to.version);
            // A move along a handed-over package pins its current signer from here on.
            if let Some(signer) = signer_now {
                l.signer_id = signer;
            }
        }
        app.bundle = bundle;
        app.compute_bundle = compute_bundle;
        app.release = release;
        app.egress_epoch += u64::from(!declares_egress);
        // Pinned once it runs a pinning release; nothing clears it.
        app.lineage = app.lineage.take().or(pins);
    }
    state.forget_moved_app_origins(&app_id);
    if let Some(org) = org {
        state.drop_spent_approvals(&org, at);
    }
    state.note_run(run.as_deref(), &app_id, None);
    Ok(Value::Null)
}

/// An owner's upgrade keeps an app its owner upgrades off a release its
/// publisher upgrades, and only the party governance names upgrades apps.
fn check_upgrade_authority(
    state: &SystemState,
    app_id: &str,
    release: Option<&PackageRef>,
    bundle: &str,
    at: u64,
    by_operator: bool,
) -> Result<(), Rejection> {
    let operator = state.governance().app_upgrades == Authority::Operator;
    let to = state.governing(release, bundle, at);
    let keeps = state
        .apps
        .records
        .get(app_id)
        .is_none_or(|app| state.upgrade_keeps_authority(state.governing_release(app), to));
    if !by_operator && !keeps {
        return Err(KEEPS_UPGRADE_AUTHORITY);
    }
    if by_operator != operator {
        return Err(if operator {
            UPGRADED_BY_OPERATOR
        } else {
            UPGRADED_BY_OWNERS
        });
    }
    Ok(())
}

/// Record an upgrade that failed, unless it was an update on its own that
/// another move of the app made stale. A run's failure on an app an undo took back is noted
/// on the run alone.
fn upgrade_failed(state: &mut SystemState, cmd: SystemCmd) -> Result<Value, Rejection> {
    let SystemCmd::UpgradeFailed {
        app_id,
        bundle,
        by,
        at,
        error,
        run,
        release,
        from_release,
    } = cmd
    else {
        // SAFETY: `apply` sends only an `UpgradeFailed` here.
        unreachable!("upgrade_failed applies an UpgradeFailed")
    };
    // An update on its own that lost to another move of the app (a pass on another
    // node after a failover, a person's upgrade) is not the release's failure: the
    // app runs the target already, or no longer runs what the update began from.
    // The release it runs is judged as the candidates and the gate judge it
    // (`SystemState::running`: its record's, else the one its bundle is governed
    // by), so an app without `release` is judged alike. An entry without
    // `from_release` (logged before the field) is judged on its target alone.
    if by == super::AUTO_UPDATE {
        let app = state.apps.records.get(&app_id).ok_or(NO_SUCH_APP)?;
        let runs = state.running(app);
        let done = app.bundle == bundle || (release.is_some() && runs == release.as_ref());
        let moved = from_release.as_ref().is_some_and(|f| runs != Some(f));
        if done || moved {
            return Ok(json!({ "stale": true }));
        }
    }
    if run.as_deref().is_some_and(|r| state.run_did(r, &app_id)) {
        return Ok(json!({ "stale": true }));
    }
    let app = state.apps.records.get(&app_id).ok_or(NO_SUCH_APP)?;
    let whole_undos = state.cluster_brings(super::cluster_version::Feature::WholeUndos);
    let last = app.last_upgrade.as_ref().filter(|_| whole_undos);
    let undone = last.is_some_and(|u| u.undo) || state.undone_since(run.as_deref(), app);
    if run.is_some() && undone {
        state.note_run(run.as_deref(), &app_id, Some(error));
        return Ok(Value::Null);
    }
    let after_undo = last.and_then(crate::types::UpgradeRecord::last_undo);
    let app = state.apps.records.get_mut(&app_id).ok_or(NO_SUCH_APP)?;
    app.last_upgrade = Some(crate::types::UpgradeRecord {
        from_release: app.release.clone(),
        to_release: release,
        from: app.bundle.clone(),
        to: bundle,
        at,
        by,
        ok: false,
        error: error.clone(),
        run: run.clone(),
        api_key: None,
        class: None,
        reasons: Vec::new(),
        approved_by: None,
        auto: false,
        undo: false,
        use_backup_secrets: false,
        after_undo,
    });
    state.note_run(run.as_deref(), &app_id, Some(error));
    Ok(Value::Null)
}

/// Start an organization's upgrade run: its starter's authority, then the
/// run as the state derives it, kept with the organization's latest runs.
fn start_upgrade_run(
    state: &mut SystemState,
    org: OrgId,
    mut run: crate::types::UpgradeRun,
    consent: &Value,
    published: Option<&[AppId]>,
) -> Result<Value, Rejection> {
    // Only an owner or admin of the organization starts a run there; a
    // publisher's run then covers the organizations the starter is one of.
    if run.by != OPERATOR && !state.approves_upgrades(&org, &run.by) {
        return Err(NOT_AN_UPGRADE_APPROVER.into());
    }
    // Member targets are a unit's, stated by its consent (`__upgrade_unit`, held to
    // them in `authorize`); any other run keeps none, whatever its entry lists, so
    // no app of it is moved off the run's version or judged as a unit's member
    // (`SystemState::run_update_gate`). No entry an honest node logged carries them
    // outside a unit's run, so every such entry replays as it applied.
    let unit_consent = serde_json::from_value::<crate::proof::Statement>(consent.clone())
        .is_ok_and(|statement| statement.method == "__upgrade_unit");
    if !unit_consent {
        run.targets.clear();
    }
    // What the run covers and how far it got are the state's, not the
    // proposer's: its consent names only the package, version and scope. Its
    // id names one run in the cluster, as `UpgradeApp { run }` finds it in any
    // organization.
    if !state.orgs.records.contains_key(&org) {
        return Err(NO_SUCH_ORG);
    }
    if state
        .orgs
        .records
        .values()
        .any(|o| o.upgrade_runs.contains_key(&run.run_id))
    {
        return Err(RUN_EXISTS);
    }
    run.apps = state.upgrade_run_apps_with(&org, &run, consent, published);
    run.done.clear();
    run.failed.clear();
    run.finished = false;
    let organization = state.orgs.records.get_mut(&org).ok_or(NO_SUCH_ORG)?;
    if organization.upgrade_runs.contains_key(&run.run_id) {
        return Err(RUN_EXISTS);
    }
    while organization.upgrade_runs.len() >= crate::types::UPGRADE_RUNS_KEPT {
        let oldest = organization
            .upgrade_runs
            .values()
            .min_by_key(|r| (r.started_at, r.run_id.clone()))
            .map(|r| r.run_id.clone());
        match oldest {
            Some(id) => {
                let _gone = organization.upgrade_runs.remove(&id);
            }
            None => break,
        }
    }
    let out = serde_json::to_value(&run).unwrap_or_default();
    let _prev = organization.upgrade_runs.insert(run.run_id.clone(), run);
    Ok(out)
}

/// An alias is a path segment (`/auth/aliases/{alias}`) a person types: 1 to
/// [`MAX_LABEL_CHARS`] ASCII letters, digits, `.`, `_` and `-`, so no two read alike.
pub(crate) fn alias_fits(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= MAX_LABEL_CHARS
        && alias
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Set or clear one of an account's aliases for an app.
fn set_alias(
    state: &mut SystemState,
    account: AccountId,
    alias: String,
    app: Option<AppId>,
) -> Result<Value, Rejection> {
    if !alias_fits(&alias) {
        return Err(BAD_ALIAS);
    }
    let mut record = state
        .accounts
        .records
        .get_mut(&account)
        .ok_or(UNKNOWN_ACCOUNT)?;
    match app {
        Some(app) => {
            if record.aliases.len() >= MAX_ALIASES && !record.aliases.contains_key(&alias) {
                return Err(TOO_MANY_ALIASES);
            }
            let _prev = record.aliases.insert(alias, app);
        }
        None => {
            let _gone = record.aliases.remove(&alias);
        }
    }
    Ok(Value::Null)
}

/// Transfer an app to a new owner, who keeps it in its organization.
fn transfer_app(
    state: &mut SystemState,
    app_id: AppId,
    to: AccountId,
    actor: AccountId,
    baked: Option<Org>,
) -> Result<Value, Rejection> {
    if !state.accounts.records.contains_key(&to) {
        return Err(UNKNOWN_ACCOUNT);
    }
    let org = state
        .apps
        .records
        .get(&app_id)
        .ok_or(NO_SUCH_APP)?
        .org
        .clone();
    // The app's organization comes from its own shard (its tenant group), baked
    // at propose; `apply` cannot read it from root once org membership moved off
    // root (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    let organization = state.org_carried(&org, baked.as_ref());
    // An org's app stays with a member of the org (as `CreateApp`).
    let role = organization.and_then(|o| o.role(&to));
    if !role.is_some_and(|r| r >= OrgRole::Member) {
        return Err(super::NEW_OWNER_NOT_A_MEMBER.into());
    }
    let app = state.apps.records.get(&app_id).ok_or(NO_SUCH_APP)?;
    joint::check_new_owner(state, organization, app, &to)?;
    if !state.manages_app(app, &actor, organization) {
        return Err(ONLY_MANAGERS_TRANSFER.into());
    }
    let joint = state.is_joint(&to);
    if let Some(app) = state.apps.records.get_mut(&app_id) {
        app.owner = to;
        // Public file links go off: a joint account has no way to switch them off later.
        app.egress_epoch += u64::from(joint);
    }
    state.forget_app_origins(&app_id);
    state.forget_operator_grants(&Grantee::App(app_id.clone()));
    state.repay_slots(&app_id);
    Ok(Value::Null)
}

/// Delete an app, or an instance with its whole unit, by whoever may delete each.
fn delete_app(
    state: &mut SystemState,
    app_id: AppId,
    actor: AccountId,
    members: Vec<AppId>,
) -> Result<Value, Rejection> {
    let unit = check_delete(state, &app_id, &actor, &members)?;
    let parent = state.unit_parent(&app_id).map(str::to_owned);
    for member in &unit {
        state.remove_app(member);
    }
    state.remove_app(&app_id);
    if let Some(instance) = parent.and_then(|p| state.apps.records.get_mut(&p)) {
        instance.links.retain(|_, m| *m != app_id);
    }
    Ok(Value::Null)
}

/// [`delete_app`]'s rules, read-only: the unit it deletes with the app.
fn check_delete(
    state: &SystemState,
    app_id: &str,
    actor: &str,
    named: &[AppId],
) -> Result<Vec<AppId>, Rejection> {
    let may_delete = |app: &AppRecord| {
        // The app's organization is read from the apply machine's own shard
        // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
        let org = state.orgs.records.get(&app.org);
        state.manages_app(app, actor, org)
    };
    let app = state.apps.records.get(app_id).ok_or(NO_SUCH_APP)?;
    if !may_delete(app) {
        return Err(ONLY_OWNER_OR_ADMIN_DELETES);
    }
    // A spare member goes alone from `unitJoin` on, which made members without their release.
    let spare = state.cluster_brings(super::cluster_version::Feature::UnitJoin)
        && state.spare_member(app_id);
    match state.unit_parent(app_id) {
        Some(_) if !spare => return Err(UNIT_MEMBER),
        // Its link goes too: the instance's, so whoever deletes it may delete that.
        Some(parent) if !state.apps.records.get(parent).is_some_and(may_delete) => {
            return Err(ONLY_OWNER_OR_ADMIN_DELETES);
        }
        _ => {}
    }
    let unit = state.unit_of(app_id);
    let named: BTreeSet<&AppId> = named.iter().collect();
    if named.len() != unit.len() || !unit.iter().all(|m| named.contains(m)) {
        return Err(UNIT_NOT_AS_NAMED.into());
    }
    if unit
        .iter()
        .filter_map(|m| state.apps.records.get(m))
        .any(|m| !may_delete(m))
    {
        return Err(UNIT_DELETE_NEEDS_EACH);
    }
    Ok(unit)
}

/// Record a step of an app's replica move; its beginning answers the move's id.
fn set_replicas(
    state: &mut SystemState,
    app_id: AppId,
    replicas: Vec<u64>,
    step: Option<MoveStep>,
    proof: &Value,
) -> Result<Value, Rejection> {
    let begins = match step {
        Some(MoveStep::Begin { .. }) => Some(Proofs::over(state).operator(proof)?.1),
        Some(MoveStep::Finish) | None => None,
    };
    let counts = state.cluster_brings(cluster_version::Feature::ReplicaMoveSteps);
    let app = state.apps.records.get_mut(&app_id).ok_or(NO_SUCH_APP)?;
    app.replicas_epoch += u64::from(counts);
    app.replicas = replicas;
    app.moving.clone_from(&begins);
    Ok(begins.map_or(Value::Null, |id| json!({ "move": id })))
}

/// The release of the package `app` runs that ships `bundle`: the one its last upgrade left, else the
/// one the bundle is recorded from. Never another package's, which would bring its publisher's rules.
pub(super) fn release_restored(
    state: &SystemState,
    app: &AppRecord,
    bundle: &str,
) -> Option<PackageRef> {
    let runs = state.running(app)?;
    let left = (app.last_upgrade.as_ref()).and_then(|u| u.from_release.as_ref());
    let recorded = (state.packages.bundles.get(bundle)).and_then(|b| b.package.as_ref());
    (left.into_iter().chain(recorded))
        .find(|r| r.package == runs.package && state.release_ships(r, bundle))
        .cloned()
}

/// Restore an app from a backup into a new group on the replicas named.
fn restore_app(
    state: &mut SystemState,
    app_id: AppId,
    replicas: Vec<u64>,
    (bundle, compute_bundle): (String, Option<String>),
    restore: crate::types::PendingRestore,
) -> Result<Value, Rejection> {
    if !state.packages.bundles.contains_key(&bundle) {
        return Err(RESTORE_BUNDLE_GONE.into());
    }
    if !state.ships_compute(&bundle, compute_bundle.as_deref()) {
        return Err(COMPUTE_NOT_SHIPPED.into());
    }
    let distinct: BTreeSet<u64> = replicas.iter().copied().collect();
    if replicas.is_empty() {
        return Err(RESTORE_NAMES_REPLICAS);
    }
    if distinct.len() != replicas.len()
        || replicas.iter().any(|id| state.replica_node(id).is_none())
    {
        return Err(RESTORE_REPLICAS_DISTINCT);
    }
    let app = state.apps.records.get(&app_id).ok_or(NO_SUCH_APP)?;
    state.operator_may_restore(app)?;
    let unproven = restore.source.as_ref().is_some_and(|s| s.is_unproven());
    if unproven && state.joint_owns(state.orgs.records.get(&app.org)) {
        return Err(joint::JOINT_NOT_PROVEN);
    }
    let brought = state.cluster_brings(cluster_version::Feature::JointRestores);
    let unrestored = brought && app.lacks_its_data();
    state.ships_on_lineage(app, &bundle, compute_bundle.as_deref())?;
    // A pinned store is not rolled back, whoever signs it: an undo is the owner's way back.
    if state.restores_older(app, &bundle, compute_bundle.as_deref()) {
        return Err(LINEAGE_OLDER_RELEASE);
    }
    let restored = app
        .lineage
        .as_ref()
        .and_then(|l| state.lineage_shipping(l, &bundle, compute_bundle.as_deref()));
    let named = (state.cluster_brings(cluster_version::Feature::RestoredReleases))
        .then(|| release_restored(state, app, &bundle))
        .flatten();
    let group = state.apps.next_group.max(1) + 1;
    *state.apps.next_group = group;
    let counts = state.cluster_brings(cluster_version::Feature::ReplicaMoveSteps);
    let app = state.apps.records.get_mut(&app_id).ok_or(NO_SUCH_APP)?;
    app.replicas_epoch += u64::from(counts);
    if let (Some(l), Some(r)) = (app.lineage.as_mut(), restored) {
        l.raise_floor(&r);
    }
    if app.bundle != bundle {
        // `None`: inferred from the bundle again (`report::release_of_bundle`).
        app.release = named;
    }
    app.egress_epoch += 1;
    app.bundle = bundle;
    app.compute_bundle = compute_bundle;
    app.group = group;
    app.replicas = replicas;
    app.moving = None;
    // The operator's restore replaces the state an undo would go back from.
    app.set_restore_point(None, None);
    app.restore = Some(restore);
    app.unrestored = unrestored;
    state.forget_moved_app_origins(&app_id);
    Ok(json!({ "group": group }))
}

/// End an app's restore into `group`, spending an undo's restore point. An app that waits for its
/// backup has none to end: it takes the operator's restore first.
fn finish_restore(
    state: &mut SystemState,
    app_id: AppId,
    (group, secrets_confirmed): (u64, bool),
) -> Result<Value, Rejection> {
    let waits_on = state.cluster_brings(cluster_version::Feature::JointRestores);
    let app = state.apps.records.get_mut(&app_id).ok_or(NO_SUCH_APP)?;
    let began = |r: &crate::types::PendingRestore| !(waits_on && r.awaits_backup());
    if app.group != group || !app.restore.as_ref().is_some_and(began) {
        return Err(NO_RESTORE_UNDER_WAY);
    }
    // An undo's restore is done: its restore point is spent. Only an app an
    // `UndoUpgrade` reverted has one marked undone, so earlier logs replay alike.
    let restore = app.restore.take();
    app.unrestored = false;
    if let Some(r) = &restore {
        let unsure = r.secrets_as_of.filter(|_| !secrets_confirmed);
        // One of an earlier restore stays, unless the backup's values took their place.
        let earlier = app.secrets_as_of.filter(|_| !r.use_backup_secrets);
        app.secrets_as_of = unsure.or(earlier);
    }
    let source = restore.and_then(|r| r.source);
    let spent = app.restore_point.as_ref().is_some_and(|p| {
        p.undone_at.is_some() && p.file.as_ref().map(|f| &f.source) == source.as_ref()
    });
    if spent {
        app.set_restore_point(None, None);
    }
    Ok(Value::Null)
}

/// Set an app's access grants, keeping its public links as they are.
fn set_access(
    state: &mut SystemState,
    app_id: AppId,
    access: Access,
    actor: AccountId,
    baked: Option<Org>,
) -> Result<Value, Rejection> {
    let access = check_access(state, &app_id, access, &actor, baked.as_ref())?;
    let app = state.apps.records.get_mut(&app_id).ok_or(NO_SUCH_APP)?;
    app.access = access;
    Ok(Value::Null)
}

/// [`set_access`]'s rules, read-only: the access the app then has. The app's
/// organization is the one baked at propose from its own shard (its tenant
/// group), else read from this machine's own state
/// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
fn check_access(
    state: &SystemState,
    app_id: &str,
    access: Access,
    actor: &str,
    baked: Option<&Org>,
) -> Result<Access, Rejection> {
    let app = state.apps.records.get(app_id).ok_or(NO_SUCH_APP)?;
    let org = state.org_carried(&app.org, baked);
    if !state.owner_acts(app, actor, org) && !state.may_set_access(app, &access, actor, org) {
        return Err(ONLY_MANAGERS_SET_ACCESS);
    }
    // The instance's public links stay as they are: made and revoked with their own
    // consent, never here.
    let access = app
        .access
        .keeping_links(access)
        .ok_or(LINKS_KEEP_THEIR_CONSENT)?;
    state.check_grants(&app.org, org, access.without_links().grants())?;
    Ok(access)
}

/// Let `source` call `target` as `account` for `methods`, or take that back.
fn set_delegation(
    state: &mut SystemState,
    account: AccountId,
    source: AppId,
    target: AppId,
    methods: Option<Vec<String>>,
) -> Result<Value, Rejection> {
    let Some(methods) = methods else {
        if let Some(sources) = state.apps.delegations.get_mut(&account) {
            if let Some(targets) = sources.get_mut(&source) {
                let _was = targets.remove(&target);
                if targets.is_empty() {
                    let _gone = sources.remove(&source);
                }
            }
            if sources.is_empty() {
                let _gone = state.apps.delegations.remove(&account);
            }
        }
        return Ok(Value::Null);
    };
    let from = state.apps.records.get(&source).ok_or(NO_SUCH_APP)?;
    let to = state
        .apps
        .records
        .get(&target)
        .ok_or(NO_DELEGATION_TARGET)?;
    if source == target {
        return Err(SELF_DELEGATION);
    }
    if !state.may_reach(from, Some(&account), state.orgs.records.get(&from.org))
        || !state.may_reach(to, Some(&account), state.orgs.records.get(&to.org))
    {
        return Err(DELEGATION_NEEDS_REACH);
    }
    let distinct: BTreeSet<&String> = methods.iter().collect();
    if methods.is_empty()
        || methods.len() > calimero_bundle::MAX_USE_METHODS
        || distinct.len() != methods.len()
        || !methods.iter().all(|m| calimero_bundle::is_use_method(m))
    {
        return Err(BAD_DELEGATED_METHODS);
    }
    let _was = state
        .apps
        .delegations
        .entry(account)
        .or_default()
        .entry(source)
        .or_default()
        .insert(target, methods);
    Ok(Value::Null)
}

/// Make an invite to an instance, within its bounds.
fn create_app_invite(
    state: &mut SystemState,
    invite_key: String,
    invite: crate::types::AppInvite,
    actor: AccountId,
) -> Result<Value, Rejection> {
    let app = state.apps.records.get(&invite.app).ok_or(NO_SUCH_APP)?;
    if !state.manages_grants_self(app, &actor) {
        return Err(ONLY_MANAGERS_INVITE);
    }
    // Whether guests are allowed is judged when someone redeems it (a member always
    // may): an invite is made whatever the switches say now.
    if invite
        .scope
        .as_ref()
        .is_some_and(|v| !crate::types::scope_fits(v))
    {
        return Err(INVITE_SCOPE_TOO_LARGE);
    }
    if invite.uses_left == 0 || invite.uses_left > super::MAX_APP_INVITE_USES {
        return Err(BAD_INVITE_USES);
    }
    if invite.expires_at
        > invite
            .created_at
            .saturating_add(super::MAX_APP_INVITE_TTL_SECS)
    {
        return Err(INVITE_TOO_LONG);
    }
    if state.apps.app_invites.contains_key(&invite_key)
        || state.orgs.invites.contains_key(&invite_key)
    {
        return Err(INVITE_EXISTS);
    }
    if state
        .apps
        .app_invites
        .values()
        .filter(|i| i.app == invite.app)
        .count()
        >= super::MAX_APP_INVITES_PER_APP
        || state.apps.app_invites.len() >= super::MAX_APP_INVITES
    {
        return Err(Rejection::quota("instance invites"));
    }
    let invite = crate::types::AppInvite {
        created_by: actor,
        ..invite
    };
    let _prev = state.apps.app_invites.insert(invite_key, invite);
    Ok(Value::Null)
}

/// Make a public link to an instance: one more grant of it, within its bounds.
fn create_public_link(
    state: &mut SystemState,
    link_key: String,
    link: crate::types::PublicLink,
    actor: AccountId,
) -> Result<Value, Rejection> {
    let app = state.apps.records.get(&link.app).ok_or(NO_SUCH_APP)?;
    if !state.manages_grants_self(app, &actor) {
        return Err(ONLY_MANAGERS_MAKE_LINKS);
    }
    if !state
        .orgs
        .records
        .get(&app.org)
        .is_some_and(|o| o.allow_public_links)
    {
        return Err(super::PUBLIC_LINKS_OFF.into());
    }
    if link.rate_per_minute == 0 || link.rate_per_minute > super::MAX_PUBLIC_LINK_RATE {
        return Err(BAD_LINK_RATE);
    }
    if link.max_body_bytes > super::MAX_PUBLIC_LINK_BODY_BYTES {
        return Err(BAD_LINK_BODY);
    }
    if link.label.as_ref().is_some_and(|l| {
        l.chars().count() > super::MAX_PUBLIC_LINK_LABEL_CHARS || l.chars().any(super::hidden_char)
    }) {
        return Err(BAD_LINK_LABEL);
    }
    if state.public_link(&link_key).is_some() {
        return Err(LINK_EXISTS);
    }
    if app.access.links().len() >= super::MAX_PUBLIC_LINKS_PER_APP
        || state.public_link_count() >= super::MAX_PUBLIC_LINKS
    {
        return Err(Rejection::quota("public links"));
    }
    // One more grant of the instance.
    let app_id = link.app.clone();
    let grant = crate::types::LinkGrant::of(
        &link_key,
        crate::types::PublicLink {
            created_by: actor,
            ..link
        },
    );
    if let Some(app) = state.apps.records.get_mut(&app_id) {
        app.access = app.access.with_link(grant);
    }
    Ok(Value::Null)
}

/// Revoke a public link, by its creator or whoever may change the access.
fn revoke_public_link(
    state: &mut SystemState,
    app_id: AppId,
    link_key: String,
    actor: AccountId,
) -> Result<Value, Rejection> {
    let app = state
        .apps
        .records
        .get(&app_id)
        .ok_or(super::PUBLIC_LINK_GONE)?;
    let link = app.access.link(&link_key).ok_or(super::PUBLIC_LINK_GONE)?;
    if link.created_by != actor && !state.manages_grants_self(app, &actor) {
        return Err(ONLY_CREATOR_OR_MANAGERS_REVOKE_LINK);
    }
    let access = app.access.without_link(&link_key);
    if let Some(app) = state.apps.records.get_mut(&app_id) {
        app.access = access;
    }
    Ok(Value::Null)
}

/// Set the largest byte body a public link's visitor may send, by whoever may change the
/// instance's access
/// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
fn set_public_link_bodies(
    state: &mut SystemState,
    app_id: &str,
    link_key: &str,
    max_body_bytes: u64,
    actor: &str,
) -> Result<Value, Rejection> {
    let app = state
        .apps
        .records
        .get(app_id)
        .ok_or(super::PUBLIC_LINK_GONE)?;
    let link = app.access.link(link_key).ok_or(super::PUBLIC_LINK_GONE)?;
    if !state.manages_grants_self(app, actor) {
        return Err(ONLY_MANAGERS_SET_LINK_BODIES);
    }
    if max_body_bytes > super::MAX_PUBLIC_LINK_BODY_BYTES {
        return Err(BAD_LINK_BODY);
    }
    let grant = crate::types::LinkGrant {
        max_body_bytes,
        ..link.clone()
    };
    let access = app.access.replacing_link(grant);
    if let Some(app) = state.apps.records.get_mut(app_id) {
        app.access = access;
    }
    Ok(Value::Null)
}

/// Revoke an instance invite, by its creator or whoever manages the guests.
fn revoke_app_invite(
    state: &mut SystemState,
    app_id: AppId,
    invite_key: String,
    actor: AccountId,
) -> Result<Value, Rejection> {
    let invite = state
        .apps
        .app_invites
        .get(&invite_key)
        .filter(|i| i.app == app_id)
        .ok_or(super::APP_INVITE_GONE)?;
    let app = state.apps.records.get(&app_id).ok_or(NO_SUCH_APP)?;
    if invite.created_by != actor && !state.manages_grants_self(app, &actor) {
        return Err(ONLY_CREATOR_OR_MANAGERS_REVOKE_INVITE);
    }
    let _gone = state.apps.app_invites.remove(&invite_key);
    Ok(Value::Null)
}

/// Redeem an instance invite: name the account on the instance, as a member
/// or, while the instance takes them, a guest, spending one use.
fn redeem_app_invite(
    state: &mut SystemState,
    invite_key: String,
    account: AccountId,
    now: u64,
) -> Result<Value, Rejection> {
    if !state.accounts.records.contains_key(&account) {
        return Err(UNKNOWN_ACCOUNT);
    }
    let invite = state
        .apps
        .app_invites
        .get(&invite_key)
        .ok_or(super::APP_INVITE_GONE)?;
    if invite.expires_at <= now || invite.uses_left == 0 {
        return Err(INVITE_EXPIRED.into());
    }
    let app = state
        .apps
        .records
        .get(&invite.app)
        .ok_or(super::APP_INVITE_GONE)?;
    // An instance invite gives only what its creator could still give, as an organization invite: one whose creator no longer manages the
    // instance's grants (removed, demoted, out of its team, or unknown) names nobody, so a
    // manager who lost the instance cannot hand it out through invites made before.
    if !state.manages_grants_self(app, &invite.created_by) {
        return Err(super::INVITE_CREATOR_LACKS);
    }
    // A member of its organization is named on it (a member grant); anyone else is a
    // guest, only while the instance takes guests.
    let member = state
        .orgs
        .records
        .get(&app.org)
        .and_then(|o| o.role(&account))
        .is_some();
    if !member && !state.guests_allowed(app, state.orgs.records.get(&app.org)) {
        return Err(super::GUESTS_NOT_ALLOWED);
    }
    let answer = json!(super::InviteRedeemed {
        app: Some(app.app_id.clone()),
        org: app.org.clone(),
        member: Some(member),
    });
    // Named already: nothing changes, and the use is left for someone else.
    if app.access.names(&account) {
        return Ok(answer);
    }
    if app.access.named_count() >= crate::types::MAX_ACCOUNT_GRANTS {
        return Err(Rejection::quota("an instance names at most 1000 accounts"));
    }
    let access = app.access.naming(&account, invite.scope.clone());
    let app_id = invite.app.clone();
    let invite = state
        .apps
        .app_invites
        .get_mut(&invite_key)
        .ok_or(super::APP_INVITE_GONE)?;
    invite.uses_left -= 1;
    if invite.uses_left == 0 {
        let _gone = state.apps.app_invites.remove(&invite_key);
    }
    if let Some(app) = state.apps.records.get_mut(&app_id) {
        app.access = access;
    }
    Ok(answer)
}

/// Attach another app of the same organization under a reference's name, or detach it.
fn link_app(
    state: &mut SystemState,
    app_id: AppId,
    name: String,
    target: Option<AppId>,
    actor: AccountId,
) -> Result<Value, Rejection> {
    let app = state.apps.records.get(&app_id).ok_or(NO_SUCH_APP)?;
    if !state.manages_app_self(app, &actor) {
        return Err(ONLY_MANAGERS_LINK.into());
    }
    if !calimero_bundle::is_use_name(&name) {
        return Err(NOT_A_REFERENCE_NAME);
    }
    if app.links.contains_key(&name) {
        return Err(UNIT_MEMBER_LINKED);
    }
    if let Some(target_id) = &target {
        let attached = state.apps.records.get(target_id).ok_or(NO_ATTACH_TARGET)?;
        if *target_id == app_id || attached.org != app.org {
            return Err(ATTACH_SAME_ORG);
        }
        if !state.manages_app_self(attached, &actor) {
            return Err(ONLY_MANAGERS_LINK.into());
        }
        if !app.attached.contains_key(&name) && app.attached.len() >= MAX_ATTACHED {
            return Err(TOO_MANY_ATTACHED);
        }
    }
    let app = state.apps.records.get_mut(&app_id).ok_or(NO_SUCH_APP)?;
    match target {
        Some(target_id) => {
            let _was = app.attached.insert(name, target_id);
        }
        None => {
            let _was = app.attached.remove(&name);
        }
    }
    Ok(Value::Null)
}

/// Name the websites that may frame the instance's marked pages, by its owner or an admin
/// of its organization: the whole list, replacing the one before.
fn set_embed_sites(
    state: &mut SystemState,
    app_id: &str,
    sites: Vec<String>,
    actor: &str,
) -> Result<Value, Rejection> {
    let app = state.apps.records.get(app_id).ok_or(NO_SUCH_APP)?;
    if !state.manages_app_self(app, actor) {
        return Err(ONLY_MANAGERS_SET_EMBED_SITES);
    }
    if let Some(refused) = super::embed_sites_refusal(&sites) {
        return Err(Rejection::with(RejectionKind::Rejected, refused.message()));
    }
    if let Some(app) = state.apps.records.get_mut(app_id) {
        app.embed_sites = sites;
    }
    Ok(Value::Null)
}

/// Set an app's metadata, by its owner or an admin of its organization.
fn set_app_metadata(
    state: &mut SystemState,
    app_id: AppId,
    metadata: Value,
    actor: AccountId,
    baked: Option<Org>,
) -> Result<Value, Rejection> {
    check_app_metadata(state, &app_id, &metadata, &actor, baked.as_ref())?;
    if let Some(app) = state.apps.records.get_mut(&app_id) {
        app.metadata = metadata;
    }
    Ok(Value::Null)
}

/// [`set_app_metadata`]'s rules, read-only. The organization is the one baked at
/// propose from the app's own shard (its tenant group), else this machine's own
/// state (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
fn check_app_metadata(
    state: &SystemState,
    app_id: &str,
    metadata: &Value,
    actor: &str,
    baked: Option<&Org>,
) -> Result<(), Rejection> {
    metadata_fits(metadata)?;
    let app = state.apps.records.get(app_id).ok_or(NO_SUCH_APP)?;
    let org = state.org_carried(&app.org, baked);
    let manages = state.manages_app(app, actor, org);
    // Someone it does not admit learns nothing of it: refused as an id nobody holds.
    if !manages && !state.may_reach(app, Some(actor), org) {
        return Err(NO_SUCH_APP);
    }
    if !manages {
        return Err(ONLY_OWNER_OR_ADMIN_SETS_METADATA);
    }
    // `unit` marks the apps a release creates, which a deployment's cap does not count: only the
    // node sets it, so no one adds or changes it on an instance from a deployment.
    if app.deployment.is_some()
        && metadata.get("unit").is_some()
        && metadata.get("unit") != app.metadata.get("unit")
        && state.cluster_brings(super::cluster_version::Feature::InstanceCaps)
    {
        return Err(UNIT_IS_THE_NODES);
    }
    Ok(())
}

/// A refusal to an account that does not reach the app: as for one that does
/// not exist (`GET /apps/{app}` answers them so).
const APP_NOT_FOUND: Rejection = Rejection::new(RejectionKind::NotFound, "no such app");

/// What [`apply`] refuses of `cmd` for its actor's authority, judged read-only
/// before it is proposed ([`super::prejudge`]). A refusal names the app
/// missing to an actor who does not reach it.
/// Whether `cmd` is a command [`prejudge`] judges whose actor cannot reach its instance on the
/// records of the instance's organization alone, whatever root's records say: the actor holds
/// no role in the organization, does not own the instance, and no grant names it, on the
/// instance or on the one a guest's reach is judged on (`SystemState::guest_holder`); and the
/// instance is not open to anyone. A guest, a personal organization's named account and an
/// owner all appear there, so none of them is caught. `false` for an instance this state does
/// not hold (one made a moment ago may not have applied here yet).
pub(super) fn named_nowhere(s: &SystemState, cmd: &SystemCmd) -> bool {
    let (app_id, actor) = match cmd {
        SystemCmd::SetAppMetadata { app_id, actor, .. }
        | SystemCmd::SetAccess { app_id, actor, .. }
        | SystemCmd::DeleteApp { app_id, actor, .. } => (app_id, actor),
        _ => return false,
    };
    let Some(app) = s.apps.records.get(app_id) else {
        return false;
    };
    s.orgs
        .records
        .get(&app.org)
        .is_some_and(|o| o.role(actor).is_none())
        && app.owner != *actor
        && !app.access.anyone()
        && !app.access.names(actor)
        && !s.guest_holder(app).access.names(actor)
}

pub(super) fn prejudge(s: &SystemState, cmd: &SystemCmd) -> Result<(), Rejection> {
    let (app_id, actor, judged) = match cmd {
        // Judged before it is proposed, not at apply, so an alias an entry logged before
        // still applies (and is removed) as it did.
        SystemCmd::SetAlias {
            alias,
            app: Some(_),
            ..
        } if alias.starts_with('.') => return Err(DOT_ALIAS),
        SystemCmd::SetAppMetadata {
            app_id,
            metadata,
            actor,
            org,
        } => (
            app_id,
            actor,
            check_app_metadata(s, app_id, metadata, actor, org.as_deref()),
        ),
        SystemCmd::SetAccess {
            app_id,
            access,
            actor,
            org,
        } => {
            let judged = check_access(s, app_id, access.clone(), actor, org.as_deref()).map(drop);
            (app_id, actor, judged)
        }
        SystemCmd::DeleteApp {
            app_id,
            actor,
            members,
        } => {
            let judged = check_delete(s, app_id, actor, members).map(drop);
            (app_id, actor, judged)
        }
        _ => return Ok(()),
    };
    judged.map_err(|why| match s.apps.records.get(app_id) {
        Some(app) if s.may_reach(app, Some(actor), s.orgs.records.get(&app.org)) => why,
        _ => APP_NOT_FOUND,
    })
}

impl SystemState {
    /// Whether a release ships `compute` (a compute bundle hash, or none) for the service
    /// whose app component is `bundle`. Releases may share an app component and differ in
    /// compute, so the caller names the compute hash and this checks the pair.
    #[must_use]
    pub fn ships_compute(&self, bundle: &str, compute: Option<&str>) -> bool {
        let Some(compute) = compute else {
            return true;
        };
        self.packages
            .records
            .values()
            .flat_map(|p| p.versions.values())
            .any(|v| {
                v.app_parts().iter().any(|(service, main)| {
                    main == bundle && v.compute.get(service).is_some_and(|c| c == compute)
                })
            })
    }

    /// Whether `run` moved `app` already, so that a failure of it noted later (the move's answer
    /// was lost) changes nothing.
    fn run_did(&self, run: &str, app: &str) -> bool {
        self.cluster_brings(super::cluster_version::Feature::CarriedStandings)
            && self.run_upgraded(run, app)
    }

    /// Whether `run` upgraded `app`, as this group's copy of the run has it.
    #[must_use]
    pub fn run_upgraded(&self, run: &str, app: &str) -> bool {
        (self.orgs.records.values())
            .filter_map(|o| o.upgrade_runs.get(run))
            .any(|r| r.done.iter().any(|a| a == app))
    }

    /// Whether `bundle` and `compute` are what the service release `to` names ships, a compute
    /// component it has not left out.
    fn is_whole_release(&self, to: &PackageRef, bundle: &str, compute: Option<&str>) -> bool {
        let package = self.packages.records.get(&to.package);
        let release = package.as_ref().and_then(|p| p.versions.get(&to.version));
        let service = to.service.as_deref().unwrap_or_default();
        self.release_ships(to, bundle)
            && release
                .and_then(|v| v.compute.get(service))
                .map(String::as_str)
                == compute
    }

    /// Note an app's upgrade on the organization-wide run it belongs to.
    fn note_run(&mut self, run: Option<&str>, app: &str, error: Option<Value>) {
        let Some(run) = run else {
            return;
        };
        // Found by reading, then changed: only that organization's row is written.
        let Some(org) = self
            .orgs
            .records
            .iter()
            .find(|(_, o)| o.upgrade_runs.contains_key(run))
            .map(|(id, _)| id.clone())
        else {
            return;
        };
        if let Some(o) = self.orgs.records.get_mut(&org) {
            if let Some(r) = o.upgrade_runs.get_mut(run) {
                r.failed.remove(app);
                r.done.retain(|a| a != app);
                match error {
                    Some(e) => {
                        let _prev = r.failed.insert(app.to_owned(), e);
                    }
                    None => r.done.push(app.to_owned()),
                }
            }
        }
    }

    /// Whether `d` offers a release that ships `bundle`: what an instance
    /// created from it must run.
    #[must_use]
    pub fn offers_bundle(&self, d: &Deployment, bundle: &str) -> bool {
        d.apps.values().any(|o| {
            self.offered_release(o)
                .is_some_and(|v| v.app_parts().values().any(|h| h == bundle))
        })
    }

    /// The package and signer an instance running `bundle` as `release` (else the release the
    /// bundle is recorded from, taken by `at`) is pinned to, where it declares `lineage: pinned`.
    #[must_use]
    pub fn lineage_of(
        &self,
        release: Option<&PackageRef>,
        bundle: &str,
        at: u64,
    ) -> Option<AppLineage> {
        let r = release.or_else(|| self.governing(None, bundle, at))?;
        let record = self.packages.records.get(&r.package)?;
        let _pinned = record
            .versions
            .get(&r.version)
            .filter(|v| !v.lineage.is_free())?;
        Some(AppLineage {
            package: r.package.clone(),
            signer_id: record.signer_id.clone(),
            floor: r.version.clone(),
        })
    }

    /// Public links the cluster holds ([`MAX_PUBLIC_LINKS`]).
    #[must_use]
    pub fn public_link_count(&self) -> usize {
        self.apps
            .records
            .values()
            .map(|a| a.access.links().len())
            .sum()
    }

    /// [`Self::manages_grants`] reading the app's org from this state.
    #[must_use]
    pub fn manages_grants_self(&self, app: &AppRecord, actor: &str) -> bool {
        self.manages_grants(app, actor, self.orgs.records.get(&app.org))
    }

    /// [`Self::manages_app`] reading the app's org from this state.
    #[must_use]
    pub fn manages_app_self(&self, app: &AppRecord, account: &str) -> bool {
        self.manages_app(app, account, self.orgs.records.get(&app.org))
    }

    /// The rules of [`SystemCmd::MoveApp`]: every one is checked, and everyone it brings is
    /// found, before anything changes ([`Self::land_app`]).
    ///
    /// - **Who:** the actor manages the app where it is now
    ///   ([`Self::manages_app`]: a personal app's owner, an organization's
    ///   app's owner while a member, or an admin there) and is an admin or the
    ///   owner of `to_org`.
    /// - **Grants:** an `org` or app-team grant becomes a `team` grant on
    ///   the target's app team of the app's package, made when missing: open,
    ///   unless every app team of the target is closed (shared), where it is
    ///   closed like the rest; an app team closed alone leaves it open. A legacy target (no app team) and a raw upload
    ///   (no package) get an `org` grant, so moving an app in never
    ///   changes how the target holds its other apps. Named people and
    ///   `anyone` stay as they are; an instance only named people reach whose
    ///   package has a closed app team in the target is reached there only through
    ///   that team ([`Self::may_reach`]), so its owner and who it brings get
    ///   a row on that team. Any other team is refused
    ///   ([`MOVE_NEEDS_APP_TEAM`]): its rows are grants of the source.
    /// - **Owner:** stays, and must be a member of the target once the move
    ///   is done ([`MOVE_OWNER_NOT_IN_TARGET`]); nobody's ownership changes
    ///   without its own consented transfer. An owner who reaches the app now
    ///   gets a row on the target's app team, so they keep reaching and
    ///   managing it there (an owner does so only while in its team).
    /// - **Members:** with `bring_members`, every member of the source who
    ///   reaches the app joins the target at their role there, capped at
    ///   member (a guest stays a guest, an admin comes in as a member: the
    ///   target's admins grant more themselves), and gets a row in the target
    ///   app team. Someone already in the target keeps their role.
    /// - **Payer:** its file bytes and compute runs go to the target, within
    ///   the target's quotas (`quota exceeded: ...` otherwise).
    /// - **Releases:** refused when the target approves none of the releases
    ///   that hold the app now ([`MOVE_RELEASES_DISJOINT`]).
    /// - **Invites:** the source's invites naming the team the app leaves are
    ///   revoked once no app of the source is on that team.
    fn judge_move(
        &self,
        app_id: &str,
        to_org: &str,
        bring_members: bool,
        actor: &str,
        nonce: String,
    ) -> Result<JudgedMove, Rejection> {
        let app = self.apps.records.get(app_id).ok_or("no such app")?;
        let from = app.org.clone();
        if from == to_org {
            return Err("the app is in that organization already".into());
        }
        if !self.manages_app_self(app, actor) {
            return Err(ONLY_MANAGERS_MOVE.into());
        }
        let target = self
            .orgs
            .records
            .get(to_org)
            .ok_or("no such organization")?;
        if !target.role(actor).is_some_and(|r| r >= OrgRole::Admin) {
            return Err(ONLY_ADMINS_MOVE_IN.into());
        }
        let source = self.orgs.records.get(&from);
        let package = self.package_of(app).map(str::to_owned);
        // A team grant moves only as the package's app team, which the target has its own of.
        match app.access.teams().as_slice() {
            [] => {}
            [team] => {
                let app_team = source
                    .and_then(|o| o.teams.get(*team))
                    .and_then(Team::app_package)
                    .is_some_and(|p| package.as_deref() == Some(p));
                if !app_team {
                    return Err(MOVE_NEEDS_APP_TEAM.into());
                }
            }
            _ => return Err(MOVE_NEEDS_APP_TEAM.into()),
        }

        let reached = if bring_members {
            self.brought_by_a_move(app)
        } else {
            Vec::new()
        };
        let owner_role = target.role(&app.owner).or_else(|| {
            let brought = reached.iter().find(|(m, _)| *m == app.owner);
            brought.map(|(_, r)| (*r).min(OrgRole::Member))
        });
        if !owner_role.is_some_and(|r| r >= OrgRole::Member) {
            return Err(MOVE_OWNER_NOT_IN_TARGET.into());
        }

        let release = self.governing_release(app);
        let before = self.approved_for_release(release, &from);
        let after = self.approved_for_release(release, to_org);
        if let (Some(b), Some(a)) = (before, after) {
            if b.is_disjoint(a) {
                return Err(MOVE_RELEASES_DISJOINT.into());
            }
        }

        // The target pays from here on: its quotas (its own override where it has one)
        // hold what the app holds, in each scope it enters: a new payer's pool, a new
        // customer's share of a developer's pool.
        let moved = AppRecord {
            org: to_org.to_owned(),
            ..app.clone()
        };
        let held = self.apps.app_file_bytes.get(app_id).copied().unwrap_or(0);
        let (from_payer, to_payer) = (self.quota_payer(app), self.quota_payer(&moved));
        let mut scopes = Vec::new();
        if from_payer != to_payer {
            scopes.push((to_payer.clone(), self.payer_quotas(&to_payer)));
        }
        if let Some(customer) = self.customer_of(&moved) {
            if self.customer_of(app).as_deref() != Some(customer.as_str()) {
                let key = crate::usage::share_key(&to_payer, &customer);
                scopes.push((key, self.own_quotas(&customer)));
            }
        }
        let granted = |slots: &mut dyn Iterator<Item = &RunSlot>| {
            slots
                .filter(|slot| slot.granted)
                .fold((0u32, 0u64), |(n, f), slot| {
                    (n.saturating_add(1), f.saturating_add(slot.fuel))
                })
        };
        let (runs, fuel) = self
            .compute
            .runs
            .get(app_id)
            .map_or((0, 0), |r| granted(&mut r.values()));
        for (key, (max_runs, max_fuel, max_bytes)) in scopes {
            if self.file_bytes(&key).saturating_add(held) > max_bytes {
                return Err(Rejection::quota("file bytes"));
            }
            let (target_runs, target_fuel) = granted(
                &mut self
                    .slots()
                    .filter(|(id, slot)| self.slot_keys(id, slot).contains(&key))
                    .map(|(_, slot)| slot),
            );
            if runs > 0
                && (target_runs.saturating_add(runs) > max_runs
                    || target_fuel.saturating_add(fuel) > max_fuel)
            {
                return Err(Rejection::quota("compute runs"));
            }
        }

        // Below this version every node lands a move as it always did.
        let read_only = if self.cluster_brings(cluster_version::Feature::WaitingMoves) {
            self.who_only_reads(app, &reached)
        } else {
            BTreeSet::new()
        };
        Ok(JudgedMove {
            app: app.clone(),
            read_only,
            reached,
            owner_reached: self.may_reach(app, Some(&app.owner), source),
            nonce,
        })
    }

    /// Who comes along when `app` moves with its people: its organization's members who reach it
    /// now, at their role there.
    fn brought_by_a_move(&self, app: &AppRecord) -> Vec<(AccountId, OrgRole)> {
        let source = self.orgs.records.get(&app.org);
        (source.into_iter().flat_map(|o| o.members.iter()))
            // A joint account joins an organization only as its owner.
            .filter(|(m, _)| !self.is_joint(m))
            .filter(|(m, _)| self.may_reach(app, Some(m.as_str()), source))
            .map(|(m, r)| (m.clone(), *r))
            .collect()
    }

    /// Who of `reached` may not write `app`.
    fn who_only_reads(
        &self,
        app: &AppRecord,
        reached: &[(AccountId, OrgRole)],
    ) -> BTreeSet<AccountId> {
        let source = self.orgs.records.get(&app.org);
        (reached.iter().map(|(m, _)| m))
            .filter(|m| source.is_some_and(|o| o.only_reads(m, app)))
            .cloned()
            .collect()
    }

    /// On root: whether the source of the move `nonce` of `app_id` from `from` to `to` may let the
    /// app go. Root names the move, so it deletes neither organization, and the source for the
    /// app, as the source has reported it since it came there: only then can root hand it on.
    #[must_use]
    pub fn may_let_go(&self, app_id: &str, from: &str, to: &str, nonce: &str) -> bool {
        let there = self.orgs.records.get(to);
        (self.apps.records.get(app_id)).is_some_and(|a| a.org == from)
            && !self.apps.moved_in.contains_key(app_id)
            && self.tenant_groups.contains_key(to)
            && there.is_some_and(|o| o.arriving.contains_key(nonce))
    }

    /// Per move that waits here and person it brings, what they hold in the target: whether they
    /// are a member, in the package's app team, not barred from it, and a member it is not closed
    /// to.
    pub(super) fn held_by_who_moves_in(&self) -> BTreeMap<(AppId, AccountId), [bool; 4]> {
        let mut held = BTreeMap::new();
        for (app_id, w) in self.apps.waiting_moves.iter() {
            let Some(org) = self.orgs.records.get(&w.to) else {
                continue;
            };
            let app = &w.judged.app;
            let team = self.package_of(app).and_then(|p| org.app_team(p));
            for account in (w.judged.reached.iter().map(|(m, _)| m)).chain([&app.owner]) {
                let member = org.role(account).is_some();
                let inside = team.is_some_and(|t| org.in_team(account, &t.team_id));
                let closed = team.is_some_and(|t| t.join == TeamJoin::Invite);
                let holds = [
                    member,
                    inside,
                    !team.is_some_and(|t| t.removed.contains(account)),
                    member && (inside || !closed),
                ];
                let _same = held.insert((app_id.clone(), account.clone()), holds);
            }
        }
        held
    }

    /// Whoever lost any of what they `held` before a command is not brought back by the move:
    /// every command is judged here, whatever it takes a role or a row away by.
    pub(super) fn leave_waiting_moves(&mut self, held: &BTreeMap<(AppId, AccountId), [bool; 4]>) {
        if held.is_empty() {
            return;
        }
        let now = self.held_by_who_moves_in();
        for ((app_id, account), before) in held {
            let holds = now.get(&(app_id.clone(), account.clone()));
            let lost = holds.is_some_and(|now| before.iter().zip(now).any(|(b, n)| *b && !n));
            let Some(waiting) = lost
                .then(|| self.apps.waiting_moves.get_mut(app_id))
                .flatten()
            else {
                continue;
            };
            let judged = &mut waiting.judged;
            judged.reached.retain(|(m, _)| m != account);
            judged.owner_reached &= judged.app.owner != *account;
        }
    }

    /// Whether this state, the source's, holds what the target `judged` of `app_id` still.
    fn check_judged(
        &self,
        app_id: &str,
        judged: &JudgedMove,
        bring_members: bool,
    ) -> Result<(), Rejection> {
        let app = self.apps.records.get(app_id).ok_or(NO_SUCH_APP)?;
        let reached = if bring_members {
            self.brought_by_a_move(app)
        } else {
            Vec::new()
        };
        let owner = Some(app.owner.as_str());
        let owner_reached = self.may_reach(app, owner, self.orgs.records.get(&app.org));
        let holds = tenant_sync::same(app, &judged.app)
            && self.who_only_reads(app, &reached) == judged.read_only
            && reached == judged.reached
            && owner_reached == judged.owner_reached;
        holds.then_some(()).ok_or(CHANGED_WHILE_MOVING)
    }

    /// Puts the app a move `judged` in `to_org`, with its people and its team there.
    fn land_app(
        &mut self,
        judged: &JudgedMove,
        to_org: &str,
        actor: &str,
    ) -> Result<Value, Rejection> {
        use crate::types::{caps, OrgMode};

        let JudgedMove {
            app,
            reached,
            read_only,
            nonce,
            ..
        } = judged;
        // While it waited, the target may have taken the role from who moves the app: it then
        // comes alone, and to the target's owner where its own is no member there.
        let leads = self.is_org_admin_self(to_org, actor);
        let app_id = app.app_id.as_str();
        let from = app.org.clone();
        let target = (self.orgs.records.get(to_org)).ok_or("no such organization")?;
        let package = self.package_of(app).map(str::to_owned);
        let source_team = app.access.teams().first().map(|t| (*t).clone());
        let to_app_team = (app.access.org_wide() || source_team.is_some())
            && package.is_some()
            && target.mode() != OrgMode::Legacy;
        // Without an app team there, whoever only reads the app would write it: they stay behind.
        let comes = |m: &AccountId| leads && (to_app_team || !read_only.contains(m));
        let reached: Vec<&(AccountId, OrgRole)> =
            reached.iter().filter(|(m, _)| comes(m)).collect();
        // An owner who reaches the app now keeps reaching it on the target's
        // app team (an owner reaches an app on a team only while in it), so
        // a move never takes their app away without their consent.
        let owner_keeps = (leads && judged.owner_reached).then(|| app.owner.clone());
        let stays = leads || target.role(&app.owner) >= Some(OrgRole::Member);
        let heads = |(m, r): (&AccountId, &OrgRole)| (*r == OrgRole::Owner).then(|| m.clone());
        let new_owner = (!stays).then(|| target.members.iter().find_map(heads));
        let owner = new_owner.flatten().unwrap_or_else(|| app.owner.clone());
        let joins: Vec<(AccountId, OrgRole)> = reached
            .iter()
            .filter(|(m, _)| target.role(m).is_none())
            .map(|(m, r)| (m.clone(), (*r).min(OrgRole::Member)))
            .collect();
        // Whoever is in the app team there already keeps what they may do in it.
        let team_there = package.as_deref().and_then(|p| target.app_team(p));
        let inside = |m: &AccountId| team_there.is_some_and(|t| target.in_team(m, &t.team_id));
        let new_readers: BTreeSet<AccountId> =
            read_only.iter().filter(|m| !inside(m)).cloned().collect();
        let held = self.apps.app_file_bytes.get(app_id).copied().unwrap_or(0);

        // The team whose invites lose their reason once the app leaves it.
        let leaves_team = source_team.or_else(|| {
            package
                .as_deref()
                .and_then(|p| self.orgs.records.get(&from)?.app_team(p))
                .map(|t| t.team_id.clone())
        });
        let team_name = package.as_deref().map(|p| {
            let name = self
                .packages
                .records
                .get(p)
                .and_then(|r| r.latest_where(|v| self.sees_release(v, actor)))
                .and_then(|v| v.metadata.get("name"))
                .and_then(Value::as_str)
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(p);
            name.chars()
                .take(MAX_APP_TEAM_NAME_CHARS)
                .collect::<String>()
        });
        // Closed like the rest only where every app team is closed: an app
        // team an admin closed alone (`ScopeApp::join`) leaves the others,
        // and so the one made here, open.
        let shared = target.mode() == OrgMode::Shared
            && target
                .teams
                .values()
                .filter(|t| t.app_package().is_some())
                .all(|t| t.join == TeamJoin::Invite);
        // An app team made here is an app added to the target: whoever
        // there gets every app added later has a row on it.
        let all_apps = target.all_apps_members();
        // An instance only named people reach (a DM, a private list) of a package whose
        // app team in the target is closed is reached there only by those in
        // that team: who comes along, and its owner, get a row on it, as
        // they would on the app team an `org` or `team` instance goes to.
        let accounts_team = match (app.access.named_only(), package.as_deref()) {
            (true, Some(p)) => target
                .app_team(p)
                .filter(|t| t.join == TeamJoin::Invite)
                .map(|t| t.team_id.clone()),
            _ => None,
        };
        // App-team access without an app team to go to: the organization's.
        let mut access = app.access.teams_to_org();

        let o = self
            .orgs
            .records
            .get_mut(to_org)
            .ok_or("no such organization")?;
        for (m, r) in &joins {
            let _prev = o.members.insert(m.clone(), *r);
        }
        let mut created = false;
        if let (true, Some(package), Some(name)) = (to_app_team, package, team_name) {
            let team_id = match o.app_team(&package) {
                Some(t) => t.team_id.clone(),
                None => {
                    let id = app_team_id(o, nonce, &package);
                    let members = leads
                        .then(|| (actor.to_owned(), true))
                        .into_iter()
                        .collect();
                    let _prev = o.teams.insert(
                        id.clone(),
                        Team {
                            team_id: id.clone(),
                            name: name.clone(),
                            parent: None,
                            join: if shared {
                                TeamJoin::Invite
                            } else {
                                TeamJoin::Everyone
                            },
                            members,
                            read_only: BTreeSet::new(),
                            capabilities: BTreeMap::new(),
                            metadata: json!({ "app": { "package": package, "name": name } }),
                            removed: BTreeSet::new(),
                            // As `ScopeApps` makes one: its members make
                            // private channels below it, and invite while
                            // it is open.
                            default_capabilities: Some(if shared {
                                caps::CREATE_CHILD_TEAM
                            } else {
                                caps::INVITE_MEMBERS | caps::CREATE_CHILD_TEAM
                            }),
                        },
                    );
                    created = true;
                    id
                }
            };
            let t = o.teams.get_mut(&team_id).ok_or("no such team")?;
            let new_team = if created { all_apps.as_slice() } else { &[] };
            for m in reached
                .iter()
                .map(|(m, _)| m)
                .chain(owner_keeps.iter())
                .chain(new_team)
            {
                let _back = t.removed.remove(m);
                if !t.members.contains_key(m) {
                    let _row = t.members.insert(m.clone(), false);
                    if new_readers.contains(m) {
                        let _reads = t.read_only.insert(m.clone());
                    }
                }
            }
            access = access.onto_team(team_id);
        }
        if let Some(team_id) = accounts_team {
            let t = o.teams.get_mut(&team_id).ok_or("no such team")?;
            for m in reached.iter().map(|(m, _)| m).chain(owner_keeps.iter()) {
                let _back = t.removed.remove(m);
                let _row = t.members.entry(m.clone()).or_insert(false);
            }
        }
        self.set_app_file_bytes(app_id, 0);
        let counts = self.cluster_brings(cluster_version::Feature::ReplicaMoveSteps);
        if let Some(a) = self.apps.records.get_mut(app_id) {
            a.replicas_epoch += u64::from(counts);
            a.org = to_org.to_owned();
            a.owner = owner;
            a.access = access.clone();
            a.egress_epoch += 1;
        }
        self.forget_app_origins(app_id);
        self.forget_operator_grants(&Grantee::App(app_id.to_owned()));
        // Its update policy and a first approval of its update were the source's owner's
        // and admins' decisions: the target's decide there.
        if let Some(o) = self.orgs.records.get_mut(&from) {
            let _policy = o.app_upgrade_policies.remove(app_id);
            let _approval = o.pending_upgrades.remove(app_id);
        }
        self.set_app_file_bytes(app_id, held);
        self.repay_slots(app_id);
        let mut revoked = 0usize;
        if let Some(team) = leaves_team.as_deref() {
            let from = from.as_str();
            let still = self
                .apps
                .records
                .values()
                .any(|a| a.org == from && a.access.teams().iter().any(|t| t.as_str() == team));
            if !still {
                let before = self.orgs.invites.len();
                self.orgs
                    .invites
                    .retain(|_, i| !(i.org == from && i.teams.iter().any(|t| t == team)));
                revoked = before - self.orgs.invites.len();
            }
        }
        Ok(json!(AppMoved {
            app_id: app_id.to_owned(),
            from,
            org: to_org.to_owned(),
            grants: access,
            created,
            added: joins.into_iter().map(|(m, _)| m).collect(),
            revoked_invites: revoked as u64,
        }))
    }

    /// [`SystemCmd::ReleaseApp`]: the source organization's tenant group lets
    /// app `app_id` go to `to_org` after the target applied the move — its
    /// manager's, as the move was; what the move dropped at the source goes
    /// (the app's update policy and first approval, its invites, the source's
    /// invites naming the team it left once no app of it is on that team), and
    /// root's mirror re-homes the app rather than deleting it (`moved_out`).
    pub fn release_moved_app(
        &mut self,
        app_id: &str,
        to: MovedOut,
        actor: &str,
    ) -> Result<Value, Rejection> {
        let to_org = to.to().clone();
        let app = self.apps.records.get(app_id).ok_or("no such app")?;
        if app.org == to_org {
            return Err("the app is in that organization already".into());
        }
        if !self.manages_app_self(app, actor) {
            return Err(ONLY_MANAGERS_MOVE.into());
        }
        let from = app.org.clone();
        let package = self.package_of(app).map(str::to_owned);
        let left_team = app
            .access
            .teams()
            .first()
            .map(|t| (*t).clone())
            .or_else(|| {
                package
                    .as_deref()
                    .and_then(|p| self.orgs.records.get(&from)?.app_team(p))
                    .map(|t| t.team_id.clone())
            });
        let _gone = self.apps.records.remove(app_id);
        let _came = self.apps.moved_in.remove(app_id);
        self.apps.app_invites.retain(|_, i| i.app != app_id);
        if let Some(o) = self.orgs.records.get_mut(&from) {
            let _policy = o.app_upgrade_policies.remove(app_id);
            let _approval = o.pending_upgrades.remove(app_id);
        }
        let before_invites = self.orgs.invites.len();
        if let Some(team) = left_team {
            let still = self
                .apps
                .records
                .values()
                .any(|a| a.org == from && a.access.teams().iter().any(|t| t.as_str() == team));
            if !still {
                self.orgs
                    .invites
                    .retain(|_, i| !(i.org == from && i.teams.contains(&team)));
            }
        }
        let revoked = before_invites - self.orgs.invites.len();
        // Where targets wait, the note is what lands the app: it stays until the app is back.
        let kept = self.cluster_brings(cluster_version::Feature::WaitingMoves);
        while !kept && self.apps.moved_out.len() >= 64 {
            let _oldest = self.apps.moved_out.pop_first();
        }
        let _prev = self.apps.moved_out.insert(app_id.to_owned(), to);
        Ok(
            json!({ "appId": app_id, "from": from, "org": to_org, "revokedInvites": revoked as u64 }),
        )
    }

    /// Refuses a grant list `org`'s instance cannot hold: a grant twice, the organization
    /// beside a team (it covers them), a team not of `org`, an account the cluster does not
    /// know (one name per account), a scope past [`crate::types::MAX_GRANT_SCOPE_BYTES`], or more than
    /// [`crate::types::MAX_TEAM_GRANTS`] teams or [`crate::types::MAX_ACCOUNT_GRANTS`] names.
    /// `baked` is the app's organization as its own shard (its tenant group)
    /// holds it, resolved at propose; `None` reads it from this (root) state.
    pub fn check_grants(
        &self,
        org: &str,
        baked: Option<&Org>,
        grants: &[Grant],
    ) -> Result<(), Rejection> {
        if grants.len() > crate::types::MAX_GRANTS {
            return Err(Rejection::quota("an instance holds at most 1018 grants"));
        }
        let o = baked
            .or_else(|| self.orgs.records.get(org))
            .ok_or("no such organization")?;
        let mut named: BTreeSet<&str> = BTreeSet::new();
        let mut teams: BTreeSet<&str> = BTreeSet::new();
        let (mut whole, mut anyone, mut site) = (false, false, false);
        for g in grants {
            let fresh = match g {
                Grant::Org => !std::mem::replace(&mut whole, true),
                Grant::Anyone => !std::mem::replace(&mut anyone, true),
                Grant::Site => !std::mem::replace(&mut site, true),
                Grant::Link(_) => {
                    return Err("a public link is made with its own consent, not as a grant".into());
                }
                Grant::Team { team } => {
                    if !o.teams.contains_key(team) {
                        return Err("no such team in the app's organization".into());
                    }
                    teams.insert(team)
                }
                Grant::Account { account, scope } => {
                    if !self.accounts.records.contains_key(account) {
                        return Err("unknown account".into());
                    }
                    if scope.as_ref().is_some_and(|v| !crate::types::scope_fits(v)) {
                        return Err("a grant's scope is at most 256 bytes of JSON".into());
                    }
                    named.insert(account)
                }
            };
            if !fresh {
                return Err("a grant is listed twice".into());
            }
        }
        if whole && !teams.is_empty() {
            return Err("a grant to the organization covers its teams: not both".into());
        }
        if teams.len() > crate::types::MAX_TEAM_GRANTS {
            return Err(Rejection::quota("an instance names at most 16 teams"));
        }
        if named.len() > crate::types::MAX_ACCOUNT_GRANTS {
            return Err(Rejection::quota("an instance names at most 1000 accounts"));
        }
        Ok(())
    }
}
