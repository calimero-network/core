//! System commands for organizations, members, teams and invites.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either
//! is one call to a function of its own, in the order of the arms, and each
//! refusal of this area's own rules is a named [`Rejection`] below.
//! The `SystemState` queries only this area calls are in its `impl SystemState` block.
//!
//! This area owns its tables ([`Orgs`]): the organizations, their invites, root's invite
//! directory and the organizations deleted lately.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::*;

use super::state_caps::MetadataSlot;

/// The orgs area's tables. [`SystemState`] holds them flattened (`orgs`), so the state's rows
/// and its JSON are what they were when these were its own fields: each keeps its row name
/// (`orgs`, `invites`, `invite_org`, `held_deleted_orgs`).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Orgs {
    /// Organization id -> organization, its members in rows of their own ([`OrgRows`]).
    /// Stored as the state's `orgs` field was.
    #[serde(rename = "orgs")]
    pub records: TrackedMap<OrgId, Org, OrgRows>,
    /// invite key (the token's Ed25519 public key, hex) -> invite
    pub invites: TrackedMap<String, Invite>,
    /// Root-held routing directory for organization invites: invite key -> the
    /// organization it belongs to. An invite token names no organization, so the
    /// redeem path reads this on root to find the invite's tenant group and
    /// route `RedeemInvite` there (the invite record itself lives on that tenant,
    /// written by `CreateInvite`). Routing metadata only — never the authority
    /// for a redemption, which the tenant re-checks against its own invite record
    /// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    /// Left out when empty, so a state from before sharding reads and writes as
    /// it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub invite_org: TrackedMap<String, OrgId>,
    /// Root-owned: organizations deleted within the last
    /// [`DELETED_ORG_HOLD_SECS`] (a `DeleteOrg` with its time), each with its
    /// owner, counted against that owner's `maxOrgsPerAccount` until every node
    /// has dropped its tenant group, so creating and deleting organizations in
    /// a loop keeps no more groups alive than the quota allows. Forgotten by
    /// the next `CreateOrg` or `DeleteOrg` past the hold. Stored as the state's
    /// `held_deleted_orgs` field was, and left out when empty, so state from before
    /// reads and writes as it did.
    #[serde(
        rename = "heldDeletedOrgs",
        default,
        skip_serializing_if = "rows::skip::empty_map"
    )]
    pub held_deleted: TrackedMap<OrgId, HeldDeletedOrg>,
    /// Root only: each organization's members root holds no account for, the sign-ups an
    /// invite admitted whose `CreateAccount` has not committed. Kept exact as root's records
    /// change (`SystemState::settle_waiting`) and as accounts are made
    /// (`Orgs::account_made`), so `Node::unbind_if_spent` reads one entry where it read
    /// every member's account. Left out when empty.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub waiting: TrackedMap<OrgId, BTreeSet<AccountId>>,
    /// Root only: the invited sign-ups whose account committed and whose invite may now leave
    /// the routing directory (invite key -> its organization), the recorded state of the
    /// sign-up flow's last step. `CreateAccount` with an organization invite writes it,
    /// `UnbindInvite` and `DeleteOrg` clear it, and root's leader drives each entry
    /// (`Node::settle_sign_ups`), so a crash between the account and the unbind, or the
    /// sign-up's node going away, still unbinds the spent invite
    /// ([design, section 4](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#4-cross-family-flows-are-recorded-and-fewer)).
    /// An invite with uses left stays here until it is spent or revoked. Left out when empty.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub unbinding: TrackedMap<String, OrgId>,
}

impl Orgs {
    /// Read `store`: each map as it holds it ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.records = TrackedMap::load(store, "orgs");
        self.invites = TrackedMap::load(store, "invites");
        self.invite_org = TrackedMap::load(store, "invite_org");
        self.held_deleted = TrackedMap::load(store, "held_deleted_orgs");
        self.waiting = TrackedMap::load(store, "org_waiting");
        self.unbinding = TrackedMap::load(store, "org_unbinding");
    }

    /// Hand the changed keys of each map to `store` ([`SystemState::flush`]).
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.records.flush("orgs", store);
        self.invites.flush("invites", store);
        self.invite_org.flush("invite_org", store);
        self.held_deleted.flush("held_deleted_orgs", store);
        self.waiting.flush("org_waiting", store);
        self.unbinding.flush("org_unbinding", store);
    }

    /// Every row of these maps, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.records.write_all("orgs", out);
        self.invites.write_all("invites", out);
        self.invite_org.write_all("invite_org", out);
        self.held_deleted.write_all("held_deleted_orgs", out);
        self.waiting.write_all("org_waiting", out);
        self.unbinding.write_all("org_unbinding", out);
    }

    /// Account `account` was made: no organization waits for it any more.
    pub(super) fn account_made(&mut self, account: &str) {
        let held: Vec<OrgId> = self
            .waiting
            .iter()
            .filter(|(_, w)| w.contains(account))
            .map(|(org, _)| org.clone())
            .collect();
        for org in held {
            let empty = self.waiting.get_mut(&org).is_some_and(|w| {
                let _gone = w.remove(account);
                w.is_empty()
            });
            if empty {
                let _gone = self.waiting.remove(&org);
            }
        }
    }

    /// An invited sign-up's account committed: record that its invite, bound to `org` in the
    /// routing directory, may leave it once spent ([`Orgs::unbinding`]).
    pub(super) fn account_made_by_invite(&mut self, invite_key: &str) {
        if let Some(org) = self.invite_org.get(invite_key).cloned() {
            let _prev = self.unbinding.insert(invite_key.to_owned(), org);
        }
    }

    /// Whether every member of `org` has an account on root (read on root).
    #[must_use]
    pub fn none_waiting(&self, org: &str) -> bool {
        self.waiting.get(org).is_none_or(BTreeSet::is_empty)
    }
}

impl SystemState {
    /// Bring [`Orgs::waiting`] to the organizations' records as this entry changed them: a
    /// member added without an account waits, one gone waits no more, and an organization
    /// gone has no entry. One account read per member added, none per member kept. Root's
    /// only: called before the records are flushed ([`SystemState::flush`]).
    pub(super) fn settle_waiting(&mut self) {
        let mut changed: Vec<(OrgId, Vec<AccountId>, Vec<AccountId>)> = Vec::new();
        for (org, old) in self.orgs.records.changes() {
            let new = self.orgs.records.get(org);
            let (old, new) = (old.map(|o| &o.members), new.map(|o| &o.members));
            if old == new {
                continue;
            }
            let empty = BTreeMap::new();
            let (old, new) = (old.unwrap_or(&empty), new.unwrap_or(&empty));
            let added = new
                .keys()
                .filter(|a| !old.contains_key(*a))
                .filter(|a| !self.accounts.records.contains_key(a.as_str()))
                .cloned()
                .collect();
            let gone = old
                .keys()
                .filter(|a| !new.contains_key(*a))
                .cloned()
                .collect();
            changed.push((org.clone(), added, gone));
        }
        for (org, added, gone) in changed {
            if !self.orgs.records.contains_key(&org) {
                let _gone = self.orgs.waiting.remove(&org);
                continue;
            }
            if added.is_empty() && !self.orgs.waiting.contains_key(&org) {
                continue;
            }
            let mut w = self.orgs.waiting.get(&org).cloned().unwrap_or_default();
            w.extend(added);
            for a in &gone {
                let _gone = w.remove(a);
            }
            if w.is_empty() {
                let _gone = self.orgs.waiting.remove(&org);
            } else {
                let _prev = self.orgs.waiting.insert(org, w);
            }
        }
    }
}

/// What `CreateOrg` answers: the new organization, and its app team when it is made with one
/// (the consent page's `createOrg` for a package).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgCreated {
    pub org_id: OrgId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<TeamId>,
}

/// What redeeming an invite answers: the organization joined; for an instance invite, the
/// instance and whether the account is a member of its organization (else a guest).
#[derive(Debug, Serialize, Deserialize)]
pub struct InviteRedeemed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<AppId>,
    pub org: OrgId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<bool>,
}

/// What `DeleteOrg` answers: the instances deleted with it.
#[derive(Debug, Serialize, Deserialize)]
pub struct OrgDeleted {
    pub apps: Vec<AppId>,
}

/// What `RenameOrg` answers.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgRenamed {
    pub org_id: OrgId,
    pub name: String,
}

/// What `CreateTeam` answers.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamCreated {
    pub team_id: TeamId,
}

/// What `DeleteTeam` answers: the teams deleted (the team and those below it), the instances
/// deleted with them, and with `keepApps` those kept instead (`apps` then empty).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamDeleted {
    pub teams: Vec<TeamId>,
    pub apps: Vec<AppId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_apps: Option<Vec<AppId>>,
}

/// What `SetOrgSettings` answers: the settings after the change.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgSettingsSet {
    pub org: OrgId,
    pub allow_guests: bool,
    pub allow_public_links: bool,
    pub allow_embedding: bool,
}

// This area's refusals. Each is `400 REJECTED`, the kind the bare message it
// names was answered with; the message is what a client reads.

/// The actor or the account named is not a member of the organization.
const NOT_A_MEMBER: Rejection = Rejection::new(RejectionKind::Rejected, "not a member");
/// An organization's delete by someone other than its owner.
const ONLY_OWNER_DELETES_ORG: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the organization's owner deletes it",
);
/// An organization's delete while it owns a deployment.
const OWNS_A_DEPLOYMENT: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the organization owns a deployment; delete it first",
);
/// An organization's delete while an app is moving into it or out of it.
pub const AN_APP_MOVES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an app is moving into or out of the organization; the move ends by itself within a minute, then delete it again. If it lasts, the cluster cannot reach the other organization of the move: try again once it can",
);
/// An organization's delete while it governs a package.
const GOVERNS_A_PACKAGE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the organization publishes or governs a package; uninstall the package first",
);
/// An organization's metadata set by someone neither an admin nor holding
/// `MANAGE_METADATA`.
const MAY_NOT_SET_ORG_METADATA: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "not allowed to change this organization's metadata",
);
/// A member's metadata set by someone neither that member nor an admin.
const MEMBER_METADATA_THEIRS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a member's metadata is theirs or an admin's to set",
);
/// A member's role, or the organization's capabilities, set by someone below admin.
const ONLY_ADMINS_MANAGE_MEMBERS: Rejection =
    Rejection::new(RejectionKind::Rejected, "only admins manage members");
/// An ownership change by someone other than the owner.
const ONLY_OWNER_CHANGES_OWNERSHIP: Rejection =
    Rejection::new(RejectionKind::Rejected, "only the owner changes ownership");
/// The owner removed while still the owner.
const TRANSFER_OWNERSHIP_FIRST: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "transfer ownership before removing the owner",
);
/// Another member removed by someone below admin.
const ONLY_ADMINS_REMOVE_MEMBERS: Rejection =
    Rejection::new(RejectionKind::Rejected, "only admins remove members");
/// A team of that id exists already.
const TEAM_EXISTS: Rejection = Rejection::new(RejectionKind::Rejected, "team exists");
/// A team created by someone who may not create it there.
const MAY_NOT_CREATE_TEAM: Rejection =
    Rejection::new(RejectionKind::Rejected, "not allowed to create this team");
/// A team renamed by someone who does not manage it.
const MAY_NOT_RENAME_TEAM: Rejection =
    Rejection::new(RejectionKind::Rejected, "not allowed to rename this team");
/// A team's visibility changed by someone without `MANAGE_VISIBILITY` there.
const MAY_NOT_SET_TEAM_VISIBILITY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "not allowed to change this team's visibility",
);
/// A team's metadata changed by someone without `MANAGE_METADATA` there.
const MAY_NOT_SET_TEAM_METADATA: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "not allowed to change this team's metadata",
);
/// A team moved by someone who does not manage it and where it goes.
const MAY_NOT_MOVE_TEAM: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "not allowed to move this team there",
);
/// A team moved under itself or a team below it.
const TEAM_UNDER_ITSELF: Rejection =
    Rejection::new(RejectionKind::Rejected, "a team cannot move under itself");
/// A team deleted by someone who neither manages it nor holds `DELETE_TEAM`.
const MAY_NOT_DELETE_TEAM: Rejection =
    Rejection::new(RejectionKind::Rejected, "not allowed to delete this team");
/// A team row's capabilities set for an account without a row in the team.
const NOT_IN_THIS_TEAM: Rejection =
    Rejection::new(RejectionKind::Rejected, "not a member of this team");
/// An invite below admin naming a team its inviter does not see.
const INVITE_TEAMS_UNSEEN: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an invite names only teams the inviter sees",
);
/// An invite below admin without `INVITE_MEMBERS` where it invites.
const NEEDS_INVITE_MEMBERS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "inviting here needs the INVITE_MEMBERS capability",
);
/// An invite to a role above the inviter's, or to ownership.
const INVITE_ABOVE_ROLE: Rejection =
    Rejection::new(RejectionKind::Rejected, "cannot invite above your own role");
/// An organization's settings changed by someone neither its owner nor an admin.
const ONLY_ADMINS_CHANGE_SETTINGS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the organization's owner or an admin changes its settings",
);
/// A settings change that changes no setting.
const NO_SETTING_TO_CHANGE: Rejection =
    Rejection::new(RejectionKind::Rejected, "no setting to change");
/// An organization invite revoked by someone who may not see it.
const ONLY_CREATOR_OR_MANAGERS_REVOKE_ORG_INVITE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "only the invite's creator, an admin, or whoever manages every team it names may revoke it",
);

/// Judge the proof a command of this area carries ([`super::authorize`]).
///
/// Memberships carry the actor's passkey consent over exactly this change
/// (a member leaving consents to that too); who may make it is the command's
/// own rule, judged at apply ([`SystemMachine::run_authorized`]).
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        SystemCmd::DeleteOrg {
            org,
            actor,
            consent,
            ..
        } => org_consent_where(proofs, actor, consent, org, "__delete_org", &|args| {
            args["org"] == json!(org)
        }),
        SystemCmd::RenameOrg {
            org,
            name,
            actor,
            consent,
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__rename_org",
            &json!({ "name": name }),
        ),
        SystemCmd::SetOrgRole {
            org,
            account,
            role,
            actor,
            consent,
            member,
        } => {
            // Its own tenant may not hold the account yet: `member` says what it is, and the
            // consent must say the same.
            let joint = match proofs.s.accounts.records.get(account) {
                Some(held) => held.joint.is_some(),
                None => member.as_ref().is_some_and(|m| m.joint.is_some()),
            };
            let stated = joint::role_args(account, *role, joint);
            org_consent(proofs, actor, consent, org, "__set_org_role", &stated)
        }
        SystemCmd::RemoveOrgMember {
            org,
            account,
            actor,
            consent,
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__remove_member",
            &json!({ "account": account }),
        ),
        SystemCmd::SetTeamMember {
            org,
            team,
            account,
            lead,
            role,
            capabilities,
            actor,
            consent,
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__set_team_member",
            &json!({
                "team": team, "account": account, "lead": lead,
                "role": role, "capabilities": capabilities,
            }),
        ),
        SystemCmd::SetTeamMembers {
            org,
            account,
            teams,
            actor,
            consent,
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__set_team_members",
            &team_members_args(account, teams),
        ),
        SystemCmd::RemoveTeamMembers {
            org,
            account,
            teams,
            actor,
            consent,
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__remove_team_members",
            &remove_team_members_args(account, teams),
        ),
        SystemCmd::DeleteTeam {
            org,
            team,
            actor,
            consent,
            keep_apps,
        } => authorize_team_delete(proofs, org, team, actor, consent, *keep_apps),
        SystemCmd::RemoveTeamMember {
            org,
            team,
            account,
            actor,
            consent,
            ..
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__remove_team_member",
            &json!({ "team": team, "account": account }),
        ),
        SystemCmd::SetCapabilities {
            org,
            team,
            account,
            capabilities,
            actor,
            consent,
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__set_capabilities",
            &json!({ "team": team, "account": account, "capabilities": capabilities }),
        ),
        SystemCmd::SetAllApps {
            org,
            account,
            all_apps,
            actor,
            consent,
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__set_all_apps",
            &all_apps_args(account, *all_apps),
        ),
        SystemCmd::SetDefaultCapabilities {
            org,
            team,
            capabilities,
            actor,
            consent,
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__set_default_capabilities",
            &default_capabilities_args(team.as_deref(), *capabilities),
        ),
        SystemCmd::CreateInvite {
            invite_key,
            invite,
            actor,
            consent,
            ..
        } => org_consent(
            proofs,
            actor,
            consent,
            &invite.org,
            "__create_invite",
            &invite_args(invite_key, invite),
        ),
        SystemCmd::SetOrgSettings {
            org,
            settings,
            actor,
            consent,
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__set_org_settings",
            &serde_json::to_value(settings).unwrap_or_default(),
        ),
        SystemCmd::RevokeInvite {
            org,
            invite_key,
            actor,
            consent,
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__revoke_invite",
            &json!({ "inviteKey": invite_key }),
        ),
        SystemCmd::ScopeApps {
            org,
            apps,
            shared,
            actor,
            consent,
            ..
        } => org_consent(
            proofs,
            actor,
            consent,
            org,
            "__scope_apps",
            &scope_apps_args(apps.as_deref(), *shared),
        ),
        SystemCmd::RedeemInvite {
            invite_key,
            account,
            now,
            signature,
            ..
        } => authorize_invite_redemption(proofs, invite_key, account, *now, signature),
        _ => Ok(None),
    }
}

/// `actor`'s passkey consent, not used before, stating `method` on the
/// organization (`org:<org>`) with exactly the arguments `stated`.
fn org_consent(
    proofs: &Proofs<'_>,
    actor: &str,
    consent: &Value,
    org: &str,
    method: &str,
    stated: &Value,
) -> Result<Option<String>, Rejection> {
    org_consent_where(proofs, actor, consent, org, method, &|args| args == stated)
}

/// `actor`'s passkey consent, not used before, stating `method` on the
/// organization (`org:<org>`) with arguments `accepts` takes.
fn org_consent_where(
    proofs: &Proofs<'_>,
    actor: &str,
    consent: &Value,
    org: &str,
    method: &str,
    accepts: &dyn Fn(&Value) -> bool,
) -> Result<Option<String>, Rejection> {
    let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
    proofs.states(&statement, &format!("org:{org}"), method, accepts)?;
    Ok(Some(used))
}

/// A `DeleteTeam` judged by the rule that its apps need consent: with apps
/// below the team, the actor's passkey over exactly those apps, so one added
/// since the approval is not taken silently.
fn authorize_team_delete(
    proofs: &Proofs<'_>,
    org: &str,
    team: &str,
    actor: &str,
    consent: &Value,
    keep_apps: bool,
) -> Result<Option<String>, Rejection> {
    let apps = proofs.s.team_apps(org, team);
    if apps.is_empty() {
        return Ok(None);
    }
    if consent.is_null() {
        return Err(DELETE_TEAM_NEEDS_CONSENT.into());
    }
    let stated = super::delete_team_args(team, &apps, keep_apps);
    org_consent(proofs, actor, consent, org, "__delete_team", &stated)
}

/// A `RedeemInvite`: the token's key signs the redemption, so only a node the
/// redeemer gave the token to can make it, never one that only saw the log.
fn authorize_invite_redemption(
    proofs: &Proofs<'_>,
    invite_key: &str,
    account: &str,
    now: u64,
    signature: &str,
) -> Result<Option<String>, Rejection> {
    let state = proofs.s;
    if !state.orgs.invites.contains_key(invite_key) {
        return Err(INVITE_GONE.into());
    }
    let used = crate::proof::verify_invite_redeem(invite_key, account, now, signature)?;
    if state.used_proofs.contains_key(&used) {
        return Err(REDEMPTION_USED);
    }
    Ok(Some(used))
}

/// A refusal to whoever is not a member of the organization: as for one that
/// does not exist (`GET /orgs/{org}` answers them so).
const ORG_NOT_FOUND: Rejection = Rejection::new(RejectionKind::NotFound, "no such organization");
/// A refusal to a member who does not see the team: as for one that does not
/// exist (`GET /orgs/{org}/teams/{team}` answers them so).
const TEAM_NOT_FOUND: Rejection = Rejection::new(RejectionKind::NotFound, "no such team");

/// What [`apply`] refuses of `cmd` for its actor's authority, judged read-only
/// before it is proposed ([`super::prejudge`]). A refusal names the
/// organization (or team) missing to an actor who cannot see it.
/// The organization and actor of a command only a role in that organization may make (the
/// commands [`prejudge`] judges): `None` for any other.
pub(super) fn role_bound(cmd: &SystemCmd) -> Option<(&str, &str)> {
    match cmd {
        SystemCmd::SetOrgMetadata { org, actor, .. }
        | SystemCmd::SetMemberMetadata { org, actor, .. }
        | SystemCmd::CreateTeam { org, actor, .. }
        | SystemCmd::UpdateTeam { org, actor, .. } => Some((org, actor)),
        _ => None,
    }
}

pub(super) fn prejudge(s: &SystemState, cmd: &SystemCmd) -> Result<(), Rejection> {
    let (org, team, actor, judged) = match cmd {
        SystemCmd::SetOrgMetadata {
            org,
            metadata,
            actor,
        } => (
            org,
            None,
            actor,
            check_org_metadata(s, org, metadata, actor),
        ),
        SystemCmd::SetMemberMetadata {
            org,
            account,
            metadata,
            actor,
        } => (
            org,
            None,
            actor,
            check_member_metadata(s, org, account, metadata, actor),
        ),
        SystemCmd::CreateTeam {
            org,
            team_id,
            parent,
            join,
            actor,
            ..
        } => (
            org,
            parent.as_deref(),
            actor,
            check_new_team(s, org, team_id, actor, parent.as_deref(), *join),
        ),
        SystemCmd::UpdateTeam {
            org,
            team,
            name,
            join,
            metadata,
            actor,
            ..
        } => {
            let judged = s.orgs.records.get(org).ok_or(NO_SUCH_ORG).and_then(|o| {
                if !o.teams.contains_key(team) {
                    return Err(NO_SUCH_TEAM);
                }
                check_team_changes(
                    o,
                    team,
                    actor,
                    name.is_some(),
                    join.is_some(),
                    metadata.as_ref(),
                )
            });
            (org, Some(team.as_str()), actor, judged)
        }
        _ => return Ok(()),
    };
    judged.map_err(|why| {
        let Some(o) = s.orgs.records.get(org).filter(|o| o.role(actor).is_some()) else {
            return ORG_NOT_FOUND;
        };
        match team {
            Some(t) if !o.teams.contains_key(t) || !o.sees_team(actor, t) => TEAM_NOT_FOUND,
            _ => why,
        }
    })
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
///
/// A command with more fields than a function takes arguments (`CreateOrg`,
/// `CreateTeam`, `SetTeamMember`, `UpdateTeam`) goes whole to its function,
/// which takes its fields by name.
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    match cmd {
        SystemCmd::SyncTenantMarks { .. } => return sync_tenant_marks(m, cmd),
        SystemCmd::MarkGroupsFormed { groups } => {
            if *m.role != crate::system::shard::ShardId::Root {
                return Err("formed groups are recorded only on root".into());
            }
            // From `FoundingUntilVoters` on, a formed group keeps its founding voters until
            // `NoteGroupVoters` records its voters (`note_group_voters`): in between they are
            // root's only record of where it votes, which placement counts
            // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-placement.md>).
            if !m
                .state
                .cluster_brings(super::cluster_version::Feature::FoundingUntilVoters)
            {
                for g in &groups {
                    let _done = m.state.founding.remove(g);
                }
            }
            m.state.formed_groups.extend(groups);
            return Ok(Value::Null);
        }
        SystemCmd::FoundGroup { group, voters } => {
            if *m.role != crate::system::shard::ShardId::Root {
                return Err("founding voters are recorded only on root".into());
            }
            // Only registered nodes found a group, and only one that is in use.
            let gone = |id: &u64| !m.state.fleet.nodes.contains_key(id);
            if m.state
                .cluster_brings(super::cluster_version::Feature::RepeatedRemovals)
                && (voters.iter().any(gone) || !m.state.is_family_group(group))
            {
                return Ok(Value::Null);
            }
            if !m.state.formed_groups.contains(&group) && !voters.is_empty() {
                let _first = m.state.founding.entry(group).or_insert(voters);
            }
            return Ok(Value::Null);
        }
        SystemCmd::NoteGroupVoters { group, voters } => {
            note_group_voters(m, group, voters)?;
            return Ok(Value::Null);
        }
        SystemCmd::SyncTenantRoot {
            base,
            through,
            records,
            ..
        } => {
            let own = match m.role.clone() {
                crate::system::shard::ShardId::Tenant(own) => own,
                // A session group holds no organization of its own.
                crate::system::shard::ShardId::Session(_) => String::new(),
                crate::system::shard::ShardId::Root => {
                    return Err("root's registries are synced only into a tenant group".into());
                }
            };
            super::tenant_sync::apply_sync(&mut *m.state, &own, base, through, records)?;
            return Ok(Value::Null);
        }
        SystemCmd::MirrorTenant {
            org,
            group,
            base,
            through,
            records,
        } => {
            if *m.role != crate::system::shard::ShardId::Root {
                return Err("a tenant's records are mirrored only on root".into());
            }
            super::tenant_sync::apply_mirror(&mut *m.state, &org, group, base, through, records)?;
            return Ok(Value::Null);
        }
        _ => {}
    }
    let state = &mut *m.state;
    match cmd {
        cmd @ SystemCmd::CreateOrg { .. } => create_org(state, cmd),
        SystemCmd::DeleteOrg { org, actor, at, .. } => delete_org(state, &org, &actor, at),
        SystemCmd::RestoreTenant {
            org,
            invites,
            used_proofs,
            operator_time,
        } => {
            if *m.role == crate::system::shard::ShardId::Root {
                return Err("a tenant's records are restored only on its tenant group".into());
            }
            // A founding writes it before the seed: none changes an organization that is there.
            if state.cluster_brings(super::cluster_version::Feature::OperatorStatements)
                && state.orgs.records.contains_key(&org)
            {
                return Err("a tenant's records are restored only before it is seeded".into());
            }
            for (key, invite) in invites.into_iter().filter(|(_, i)| i.org == org) {
                let _kept = state.orgs.invites.entry(key).or_insert(invite);
            }
            state
                .used_proofs
                .extend(used_proofs.into_iter().map(|p| (p, None)));
            *state.operator_time = operator_time.max(*state.operator_time);
            Ok(Value::Null)
        }
        SystemCmd::SeedTenant {
            org,
            members,
            app_groups_from,
            apps,
            moved_in,
        } => {
            // The tenant's app groups count up from its own block; a re-seed
            // never moves the counter back.
            *state.apps.next_group = state.apps.next_group.max(app_groups_from);
            if !state.orgs.records.contains_key(&org.org_id) {
                for app in apps.into_iter().filter(|a| a.org == org.org_id) {
                    if let Some(by) = moved_in.get(&app.app_id) {
                        let _by = (state.apps.moved_in).insert(app.app_id.clone(), by.clone());
                    }
                    let _kept = state.apps.records.entry(app.app_id.clone()).or_insert(app);
                }
            }
            seed_tenant(state, *org, members)
        }
        SystemCmd::BindInvite { invite_key, org } => {
            let _prev = state.orgs.invite_org.insert(invite_key, org);
            Ok(Value::Null)
        }
        SystemCmd::UnbindInvite { invite_key, org } => {
            if state.orgs.invite_org.get(&invite_key) == Some(&org) {
                let _gone = state.orgs.invite_org.remove(&invite_key);
            }
            if state.orgs.unbinding.get(&invite_key) == Some(&org) {
                let _settled = state.orgs.unbinding.remove(&invite_key);
            }
            Ok(Value::Null)
        }
        SystemCmd::RenameOrg {
            org, name, actor, ..
        } => rename_org(state, org, name, &actor),
        SystemCmd::SetOrgMetadata {
            org,
            metadata,
            actor,
        } => set_org_metadata(state, &org, metadata, &actor),
        SystemCmd::SetMemberMetadata {
            org,
            account,
            metadata,
            actor,
        } => set_member_metadata(state, &org, account, metadata, &actor),
        SystemCmd::SetOrgRole {
            org,
            account,
            role,
            actor,
            member,
            ..
        } => {
            // On a tenant group a new member's account is not yet in the shard:
            // the proposer carries it from the root directory (`member`);
            // register it, as `RedeemInvite` registers its redeemer, so the
            // account is known here and the member's later tenant commands
            // verify. Trusted at the seed's attestation boundary; the change
            // itself is authorized by the actor's consent
            // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
            if let Some(member) = member.filter(|m| m.account_id == account) {
                state.hold_account(member.tenant_view());
            }
            set_org_role(state, &org, account, role, &actor)
        }
        SystemCmd::RemoveOrgMember {
            org,
            account,
            actor,
            ..
        } => remove_org_member(state, &org, &account, &actor),
        cmd @ SystemCmd::CreateTeam { .. } => create_team(state, cmd),
        cmd @ SystemCmd::SetTeamMember { .. } => set_team_member(state, cmd),
        SystemCmd::SetTeamMembers {
            org,
            account,
            teams,
            actor,
            ..
        } => set_team_members(state, &org, &account, teams, &actor),
        cmd @ SystemCmd::UpdateTeam { .. } => update_team(state, cmd),
        SystemCmd::DeleteTeam {
            org,
            team,
            actor,
            keep_apps,
            ..
        } => delete_team(state, &org, &team, &actor, keep_apps),
        SystemCmd::SetCapabilities {
            org,
            team,
            account,
            capabilities,
            actor,
            ..
        } => set_capabilities(state, &org, team, account, capabilities, &actor),
        SystemCmd::SetAllApps {
            org,
            account,
            all_apps,
            actor,
            ..
        } => set_all_apps(state, &org, account, all_apps, &actor),
        SystemCmd::SetDefaultCapabilities {
            org,
            team,
            capabilities,
            actor,
            ..
        } => set_default_capabilities(state, &org, team, capabilities, &actor),
        SystemCmd::RemoveTeamMember {
            org,
            team,
            account,
            actor,
            ..
        } => {
            let organization = state.orgs.records.get_mut(&org).ok_or(NO_SUCH_ORG)?;
            remove_team_row(organization, &team, &account, &actor)?;
            Ok(Value::Null)
        }
        SystemCmd::RemoveTeamMembers {
            org,
            account,
            teams,
            actor,
            ..
        } => remove_team_members(state, &org, &account, &teams, &actor),
        SystemCmd::CreateInvite {
            invite_key,
            invite,
            actor,
            ..
        } => create_invite(state, invite_key, invite, actor),
        SystemCmd::RedeemInvite {
            invite_key,
            account,
            now,
            redeemer,
            ..
        } => {
            // On a tenant group the redeemer is, by definition, not yet a member,
            // so the shard does not hold their account. The proposer carries it
            // from the root directory (`redeemer`); register it here, as the
            // tenant seed registers an existing member, so `check_known_account`
            // passes and the new member's later tenant commands verify. Trusted
            // at the seed's attestation boundary; the redemption itself was
            // authorized against the tenant's own invite record
            // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
            if let Some(redeemer) = redeemer {
                if redeemer.account_id == account {
                    state.hold_account(redeemer.tenant_view());
                }
            }
            check_known_account(state, &account)?;
            let org = state.redeem_org_invite(&invite_key, &account, now)?;
            Ok(json!(InviteRedeemed {
                app: None,
                org,
                member: None,
            }))
        }
        SystemCmd::SetOrgSettings {
            org,
            settings,
            actor,
            ..
        } => set_org_settings(state, &org, &settings, &actor),
        SystemCmd::RevokeInvite {
            org,
            invite_key,
            actor,
            ..
        } => revoke_invite(state, &org, &invite_key, &actor),
        SystemCmd::ScopeApps {
            org,
            apps,
            shared,
            nonce,
            actor,
            ..
        } => state.scope_apps(&org, apps, shared, &nonce, &actor),
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached orgs::apply"),
    }
}

/// Create an organization: the rules it must meet, then its record and,
/// when it names a package, that package's app team.
fn create_org(state: &mut SystemState, cmd: SystemCmd) -> Result<Value, Rejection> {
    let SystemCmd::CreateOrg {
        org_id,
        name,
        actor,
        release,
        recovery_key,
        at,
        app_team,
        capabilities,
    } = cmd
    else {
        // SAFETY: `apply` sends only a `CreateOrg` here.
        unreachable!("create_org applies a CreateOrg")
    };
    check_known_account(state, &actor)?;
    if app_team
        .as_ref()
        .is_some_and(|package| !state.packages.records.contains_key(package))
    {
        return Err(NO_SUCH_PACKAGE);
    }
    org_name_fits(&name)?;
    check_defined_capabilities(capabilities)?;
    let recovery = recovery_key
        .map(|key| recovery_key_of(key, at))
        .transpose()?;
    if state.orgs.records.contains_key(&org_id) {
        return Err(ORG_EXISTS);
    }
    check_org_allowance(state, &actor, at)?;
    if at > 0 {
        forget_held_orgs(state, at);
    }
    let mut org = new_org(org_id.clone(), name, actor.clone(), release);
    org.recovery = recovery;
    // The default capabilities are set once the app team is made, so its rows
    // are made under a new organization's default; a refused team removes the org.
    let _prev = state.orgs.records.insert(org_id.clone(), org);
    let Some(package) = app_team else {
        bind_tenant_group(state, &org_id);
        set_new_orgs_default(state, &org_id, capabilities);
        return Ok(json!(OrgCreated {
            org_id,
            team_id: None
        }));
    };
    // `make_app_team` removes the org when it refuses the team, so bind the
    // tenant group only once it has succeeded — never leaving a binding for an
    // org that was rolled back.
    let created = make_app_team(state, &org_id, package, &actor, capabilities)?;
    bind_tenant_group(state, &org_id);
    Ok(created)
}

/// Allocate and record an organization's tenant group: the Raft group its own
/// control plane lives in once the system group is sharded by tenant. The id
/// comes from the dedicated tenant range ([`shard::TENANT_GROUP_BASE`]) through a
/// monotonic counter, so it never shifts an app group id and is never reused
/// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
/// Seed an organization's own record and a projection of its members' account
/// identity into its tenant group. Applied only on the organization's tenant
/// machine (the node writes it to that group alone), and idempotent: a member
/// or the org already present is left as it is, so a re-seed on a later node
/// reconcile changes nothing. The member projection carries each member's
/// passkeys so the tenant can verify that member's consent from the log alone
/// (`Proofs::consent_of`), the identity the root account directory holds
/// (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
/// Record the voters formed tenant or session group `group` has now (`NoteGroupVoters`), on
/// root only: sorted, each once, at most [`super::MAX_GROUP_VOTERS`]; its founding voters
/// (`founding`, kept from `FoundingUntilVoters` on) go. A group root does not
/// know as formed, or a tenant group whose organization is gone, is refused, so a note
/// computed before a deletion never puts the record back.
fn note_group_voters(
    m: &mut super::Apply<'_>,
    group: u64,
    mut voters: Vec<u64>,
) -> Result<(), Rejection> {
    use crate::system::shard;
    if *m.role != shard::ShardId::Root {
        return Err("group voters are recorded only on root".into());
    }
    voters.sort_unstable();
    voters.dedup();
    if voters.is_empty() || voters.len() > super::MAX_GROUP_VOTERS {
        return Err(format!("a group's voters number 1 to {}", super::MAX_GROUP_VOTERS).into());
    }
    let s = &mut *m.state;
    if !s.formed_groups.contains(&group) || !s.is_family_group(group) {
        return Err("no such formed tenant or session group".into());
    }
    if s.group_voters.get(&group) != Some(&voters) {
        let _prev = s.group_voters.insert(group, voters);
    }
    // Its founding voters, kept while they were root's only record of it, give way.
    let _founded = s.founding.remove(&group);
    Ok(())
}

fn seed_tenant(
    state: &mut SystemState,
    org: crate::types::Org,
    members: Vec<crate::types::Account>,
) -> Result<Value, Rejection> {
    let _kept = state.orgs.records.entry(org.org_id.clone()).or_insert(org);
    for account in members {
        state.hold_account(account.tenant_view());
    }
    Ok(Value::Null)
}

/// Raise a tenant machine's cluster version to the one `SyncTenantMarks`
/// carries ([`SystemCmd::SyncTenantMarks`]): it only ever rises.
fn sync_tenant_marks(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let SystemCmd::SyncTenantMarks {
        cluster_version, ..
    } = cmd
    else {
        // SAFETY: `apply` sends only a `SyncTenantMarks` here.
        unreachable!("sync_tenant_marks applies a SyncTenantMarks")
    };
    if *m.role == crate::system::shard::ShardId::Root {
        return Err("a tenant's marks are synced only on its tenant group".into());
    }
    let state = &mut *m.state;
    if let Some(v) = cluster_version {
        let newer = state
            .cluster_version
            .as_deref()
            .is_none_or(|held| compare_versions(held, &v) == std::cmp::Ordering::Less);
        if newer {
            *state.cluster_version = Some(v);
        }
    }
    Ok(Value::Null)
}

/// Whether a tenant state lags `root`'s cluster version
/// ([`SystemCmd::SyncTenantMarks`]), and the command that brings it level.
pub fn tenant_marks_lag(org: &str, tenant: &SystemState, root: &SystemState) -> Option<SystemCmd> {
    let version_behind = match (&*tenant.cluster_version, &*root.cluster_version) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(held), Some(v)) => compare_versions(held, v) == std::cmp::Ordering::Less,
    };
    version_behind.then(|| SystemCmd::SyncTenantMarks {
        session: None,
        org: org.to_owned(),
        cluster_version: root.cluster_version.clone(),
    })
}

pub(super) fn bind_tenant_group(state: &mut SystemState, org_id: &str) {
    use crate::system::shard;
    let gid = state.next_tenant_group.max(shard::TENANT_GROUP_BASE);
    *state.next_tenant_group = gid + 1;
    state.tenant_groups.insert(org_id.to_owned(), gid);
}

/// The account exists.
fn check_known_account(state: &SystemState, account: &str) -> Result<(), Rejection> {
    if !state.accounts.records.contains_key(account) {
        return Err(UNKNOWN_ACCOUNT);
    }
    Ok(())
}

/// Capability bits, when given, name only capabilities that exist.
fn check_defined_capabilities(capabilities: Option<u32>) -> Result<(), Rejection> {
    if capabilities.is_some_and(|bits| !crate::types::Org::defined_caps(bits)) {
        return Err(UNKNOWN_CAPABILITIES);
    }
    Ok(())
}

/// Forget the deleted organizations held past [`super::DELETED_ORG_HOLD_SECS`]
/// as of `at` (an entry's own time, so every replica forgets alike).
fn forget_held_orgs(state: &mut SystemState, at: u64) {
    state
        .orgs
        .held_deleted
        .retain(|_, held| held.at.saturating_add(super::DELETED_ORG_HOLD_SECS) > at);
}

/// The actor may own one more organization within its bound ([`SystemState::max_orgs_of`]).
fn check_org_allowance(state: &SystemState, actor: &str, at: u64) -> Result<(), Rejection> {
    let owned = state
        .orgs
        .records
        .values()
        .filter(|org| org.members.get(actor) == Some(&OrgRole::Owner))
        .count();
    // Its deleted organizations whose tenant groups may still be alive count
    // too, until the hold passes.
    let held = state
        .orgs
        .held_deleted
        .values()
        .filter(|held| {
            held.owner == actor && held.at.saturating_add(super::DELETED_ORG_HOLD_SECS) > at
        })
        .count();
    if owned + held >= state.max_orgs_of(actor) as usize {
        return Err(Rejection::quota("organizations"));
    }
    Ok(())
}

/// A new organization's default capabilities, when its creator named them.
fn set_new_orgs_default(state: &mut SystemState, org_id: &str, capabilities: Option<u32>) {
    if let (Some(bits), Some(org)) = (capabilities, state.orgs.records.get_mut(org_id)) {
        org.default_capabilities = bits;
    }
}

/// The package's app team, as `ScopeApps` makes one for a package with no
/// instances here yet: open (standalone), the creator its lead. Its id comes
/// from the org's, so every replica agrees. A refusal takes the organization
/// back with it: one entry, all or nothing.
fn make_app_team(
    state: &mut SystemState,
    org_id: &str,
    package: String,
    actor: &str,
    capabilities: Option<u32>,
) -> Result<Value, Rejection> {
    let scoped = state.scope_apps(
        org_id,
        Some(vec![ScopeApp {
            package,
            name: None,
            instances: Some(Vec::new()),
            join: None,
            keep: None,
            child_teams: None,
        }]),
        Some(false),
        &format!("{org_id}/app-team"),
        actor,
    );
    match scoped {
        Ok(scope) => {
            set_new_orgs_default(state, org_id, capabilities);
            Ok(json!(OrgCreated {
                org_id: org_id.to_owned(),
                team_id: scope["teams"][0]["teamId"].as_str().map(str::to_owned),
            }))
        }
        Err(why) => {
            let _gone = state.orgs.records.remove(org_id);
            Err(why)
        }
    }
}

/// Delete an organization (its owner's, owning no deployment) with its
/// invites, publisher bindings and apps.
fn delete_org(
    state: &mut SystemState,
    org: &str,
    actor: &str,
    at: u64,
) -> Result<Value, Rejection> {
    let organization = state.orgs.records.get(org).ok_or(NO_SUCH_ORG)?;
    if organization.role(actor) != Some(OrgRole::Owner) {
        return Err(ONLY_OWNER_DELETES_ORG);
    }
    let owner = Deployer::Org(org.to_owned());
    if state.deployments.records.values().any(|d| d.owner == owner) {
        return Err(OWNS_A_DEPLOYMENT);
    }
    // The app may be let go at any moment: it would belong to nobody.
    let ours = |app: &AppId| state.apps.records.get(app).is_some_and(|a| a.org == org);
    let others = state.orgs.records.values();
    let leaves = others.flat_map(|o| o.arriving.values()).any(ours);
    if leaves || !organization.arriving.is_empty() {
        return Err(AN_APP_MOVES);
    }
    let governs = |p: &PackageRecord| {
        p.governing_org.as_deref() == Some(org)
            || state
                .packages
                .publishers
                .get(&p.signer_id)
                .is_some_and(|b| b.org == org)
    };
    if state.cluster_brings(super::cluster_version::Feature::PackageHandover)
        && state.packages.records.values().any(governs)
    {
        return Err(GOVERNS_A_PACKAGE);
    }
    // Counted against its owner while its tenant group is being dropped, as
    // it was counted while it lived.
    let _gone = state.orgs.records.remove(org);
    if at > 0 {
        forget_held_orgs(state, at);
        let _prev = state.orgs.held_deleted.insert(
            org.to_owned(),
            super::HeldDeletedOrg {
                owner: actor.to_owned(),
                at,
            },
        );
    }
    // Drop the org's tenant-group binding; its id is never reused
    // (`next_tenant_group` stays monotonic), so no new group can alias it.
    // Root's record of where its group votes goes with the binding: a later
    // `NoteGroupVoters` for it is refused (`note_group_voters`).
    if let Some(group) = state.tenant_groups.remove(org) {
        let _gone = state.group_voters.remove(&group);
        // Its founding voters too, kept past forming from `FoundingUntilVoters` on: no
        // `NoteGroupVoters` ever drops them now.
        if state.cluster_brings(super::cluster_version::Feature::FoundingUntilVoters) {
            let _founded = state.founding.remove(&group);
        }
    }
    // Root's mirror of it ends with it: a mirror computed before the deletion
    // is refused for the binding gone (`tenant_sync::apply_mirror`).
    let _unmirrored = state.mirrored.remove(org);
    state.orgs.invites.retain(|_, invite| invite.org != org);
    // Its invites' routing entries go too: a token of a deleted organization
    // finds no tenant to redeem on.
    state.orgs.invite_org.retain(|_, o| o != org);
    state.orgs.unbinding.retain(|_, o| o != org);
    unbind_publishers(state, org);
    let apps: Vec<String> = state
        .apps
        .records
        .values()
        .filter(|app| app.org == org)
        .map(|app| app.app_id.clone())
        .collect();
    for app_id in &apps {
        state.remove_app(app_id);
        let _came = state.apps.moved_in.remove(app_id);
    }
    state.forget_operator_grants(&Grantee::Org(org.to_owned()));
    Ok(json!(OrgDeleted { apps }))
}

/// A deleted organization's publisher keys go with it, each keeping its
/// generation: an organization created later under this id is not their
/// publisher, and the signatures that bound them stay spent.
fn unbind_publishers(state: &mut SystemState, org: &str) {
    let unbound: Vec<(String, u64)> = state
        .packages
        .publishers
        .iter()
        .filter(|(_, binding)| binding.org == org)
        .map(|(signer, binding)| (signer.clone(), binding.generation))
        .collect();
    for (signer, generation) in unbound {
        let _gone = state.packages.publishers.remove(&signer);
        let _prev = state.packages.unbound_publishers.insert(signer, generation);
    }
}

/// Rename an organization: its owner's or an admin's.
fn rename_org(
    state: &mut SystemState,
    org: OrgId,
    name: String,
    actor: &str,
) -> Result<Value, Rejection> {
    let organization = state.orgs.records.get_mut(&org).ok_or(NO_SUCH_ORG)?;
    if organization.role(actor) < Some(OrgRole::Admin) {
        return Err(ONLY_ADMINS_RENAME.into());
    }
    org_name_fits(&name)?;
    organization.name.clone_from(&name);
    Ok(json!(OrgRenamed { org_id: org, name }))
}

/// Set an organization's metadata: an admin's, or a holder of `MANAGE_METADATA`.
fn set_org_metadata(
    state: &mut SystemState,
    org: &str,
    metadata: Value,
    actor: &str,
) -> Result<Value, Rejection> {
    check_org_metadata(state, org, &metadata, actor)?;
    state.check_metadata(org, MetadataSlot::Org, &metadata)?;
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    organization.metadata = metadata;
    Ok(Value::Null)
}

/// [`set_org_metadata`]'s rules, read-only.
fn check_org_metadata(
    state: &SystemState,
    org: &str,
    metadata: &Value,
    actor: &str,
) -> Result<(), Rejection> {
    metadata_fits(metadata)?;
    let organization = state.orgs.records.get(org).ok_or(NO_SUCH_ORG)?;
    // Someone outside it learns nothing of it: refused as an id nobody holds.
    if organization.role(actor).is_none() {
        return Err(NO_SUCH_ORG);
    }
    if organization.role(actor) < Some(OrgRole::Admin)
        && !organization.may(actor, None, crate::types::caps::MANAGE_METADATA)
    {
        return Err(MAY_NOT_SET_ORG_METADATA);
    }
    Ok(())
}

/// Set (or, with null, drop) a member's metadata: theirs or an admin's.
fn set_member_metadata(
    state: &mut SystemState,
    org: &str,
    account: AccountId,
    metadata: Value,
    actor: &str,
) -> Result<Value, Rejection> {
    check_member_metadata(state, org, &account, &metadata, actor)?;
    state.check_metadata(org, MetadataSlot::Member(&account), &metadata)?;
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if metadata.is_null() {
        let _gone = organization.member_metadata.remove(&account);
    } else {
        let _prev = organization.member_metadata.insert(account, metadata);
    }
    Ok(Value::Null)
}

/// [`set_member_metadata`]'s rules, read-only.
fn check_member_metadata(
    state: &SystemState,
    org: &str,
    account: &str,
    metadata: &Value,
    actor: &str,
) -> Result<(), Rejection> {
    metadata_fits(metadata)?;
    let organization = state.orgs.records.get(org).ok_or(NO_SUCH_ORG)?;
    if organization.role(account).is_none() {
        return Err(NOT_A_MEMBER);
    }
    if actor != account && organization.role(actor) < Some(OrgRole::Admin) {
        return Err(MEMBER_METADATA_THEIRS);
    }
    Ok(())
}

/// Set a member's role: an admin's, ownership the owner's, and the one owner
/// there is becomes an admin when another takes it.
fn set_org_role(
    state: &mut SystemState,
    org: &str,
    account: AccountId,
    role: OrgRole,
    actor: &str,
) -> Result<Value, Rejection> {
    let known = state.accounts.records.contains_key(&account);
    let organization = state.orgs.records.get(org).ok_or(NO_SUCH_ORG)?;
    let actor_role = organization.role(actor).ok_or(NOT_A_MEMBER)?;
    let current = organization.role(&account);
    if actor_role < OrgRole::Admin {
        return Err(ONLY_ADMINS_MANAGE_MEMBERS);
    }
    if (role == OrgRole::Owner || current == Some(OrgRole::Owner)) && actor_role != OrgRole::Owner {
        return Err(ONLY_OWNER_CHANGES_OWNERSHIP);
    }
    if !known {
        return Err(UNKNOWN_ACCOUNT);
    }
    joint::check_org_role(state, organization, (&account, role), actor)?;
    // An admin would upgrade alone what a joint owner upgrades together.
    let before = if state.is_joint(&account) {
        OrgRole::Member
    } else {
        OrgRole::Admin
    };
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if role == OrgRole::Owner {
        for member_role in organization.members.values_mut() {
            if *member_role == OrgRole::Owner {
                *member_role = before;
            }
        }
    }
    let _prev = organization.members.insert(account, role);
    super::recovery::forget_joint_backup_key(state, org);
    Ok(Value::Null)
}

/// Remove a member (an admin's, or the member leaving; never the owner) with
/// every row they hold in the organization and its teams.
fn remove_org_member(
    state: &mut SystemState,
    org: &str,
    account: &str,
    actor: &str,
) -> Result<Value, Rejection> {
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    let actor_role = organization.role(actor).ok_or(NOT_A_MEMBER)?;
    let target_role = organization.role(account).ok_or(NOT_A_MEMBER)?;
    let leaving = actor == account;
    if target_role == OrgRole::Owner {
        return Err(TRANSFER_OWNERSHIP_FIRST);
    }
    if !leaving && actor_role < OrgRole::Admin {
        return Err(ONLY_ADMINS_REMOVE_MEMBERS);
    }
    let _prev = organization.members.remove(account);
    let _caps = organization.capabilities.remove(account);
    let _meta = organization.member_metadata.remove(account);
    let _all = organization.all_apps.remove(account);
    for team in organization.teams.values_mut() {
        let _prev = team.members.remove(account);
        let _was = team.read_only.remove(account);
        let _caps = team.capabilities.remove(account);
    }
    Ok(Value::Null)
}

/// Create a team, led by its creator, where they may create one.
fn create_team(state: &mut SystemState, cmd: SystemCmd) -> Result<Value, Rejection> {
    let SystemCmd::CreateTeam {
        org,
        team_id,
        name,
        parent,
        join,
        actor,
        ..
    } = cmd
    else {
        // SAFETY: `apply` sends only a `CreateTeam` here.
        unreachable!("create_team applies a CreateTeam")
    };
    check_new_team(state, &org, &team_id, &actor, parent.as_deref(), join)?;
    state.check_new_team(&org)?;
    let organization = state.orgs.records.get_mut(&org).ok_or(NO_SUCH_ORG)?;
    let members = BTreeMap::from([(actor, true)]);
    let _prev = organization.teams.insert(
        team_id.clone(),
        Team {
            team_id: team_id.clone(),
            name,
            parent,
            join,
            members,
            read_only: Default::default(),
            capabilities: Default::default(),
            metadata: Value::Null,
            removed: Default::default(),
            default_capabilities: None,
        },
    );
    Ok(json!(TeamCreated { team_id }))
}

/// [`create_team`]'s rules, read-only.
fn check_new_team(
    state: &SystemState,
    org: &str,
    team_id: &str,
    actor: &str,
    parent: Option<&str>,
    join: TeamJoin,
) -> Result<(), Rejection> {
    let organization = state.orgs.records.get(org).ok_or(NO_SUCH_ORG)?;
    if organization.teams.contains_key(team_id) {
        return Err(TEAM_EXISTS);
    }
    if !may_create_team(organization, actor, parent, join) {
        return Err(MAY_NOT_CREATE_TEAM);
    }
    Ok(())
}

/// Who may create a team: an admin anywhere, a team's lead below it; a member
/// with `CREATE_TEAM` at the top; a member who writes a team and holds
/// `CREATE_CHILD_TEAM` there (an app team's default), a restricted team below
/// it (a private channel), which they lead.
fn may_create_team(organization: &Org, actor: &str, parent: Option<&str>, join: TeamJoin) -> bool {
    use crate::types::caps;

    let member_creates = |parent: &str| {
        join == TeamJoin::Invite
            && organization.writes_team(actor, parent)
            && organization.may(actor, Some(parent), caps::CREATE_CHILD_TEAM)
    };
    match parent {
        Some(parent) => {
            organization.teams.contains_key(parent)
                && (organization.manages_team(actor, parent) || member_creates(parent))
        }
        None => {
            organization
                .role(actor)
                .is_some_and(|r| r >= OrgRole::Member)
                && organization.may(actor, None, caps::CREATE_TEAM)
        }
    }
}

/// Set one account's row in a team (`set_team_row`'s rules).
fn set_team_member(state: &mut SystemState, cmd: SystemCmd) -> Result<Value, Rejection> {
    let SystemCmd::SetTeamMember {
        org,
        team,
        account,
        lead,
        role,
        capabilities,
        actor,
        ..
    } = cmd
    else {
        // SAFETY: `apply` sends only a `SetTeamMember` here.
        unreachable!("set_team_member applies a SetTeamMember")
    };
    let readers_stay = state.readers_stay();
    let organization = state.orgs.records.get_mut(&org).ok_or(NO_SUCH_ORG)?;
    let role = role.unwrap_or(if lead {
        TeamRole::Lead
    } else {
        TeamRole::Member
    });
    set_team_row(
        organization,
        &team,
        &account,
        role,
        capabilities,
        &actor,
        readers_stay,
    )?;
    Ok(Value::Null)
}

/// Set one account's rows in several teams, all or nothing: each row is
/// judged as its own `SetTeamMember` would be, in order, on a copy kept only
/// when every one holds.
fn set_team_members(
    state: &mut SystemState,
    org: &str,
    account: &str,
    teams: Vec<TeamRow>,
    actor: &str,
) -> Result<Value, Rejection> {
    check_team_batch(teams.iter().map(|row| row.team.as_str()))?;
    let readers_stay = state.readers_stay();
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    let mut next = organization.clone();
    for row in teams {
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
    *organization = next;
    Ok(Value::Null)
}

/// Update a team's name, visibility, parent or metadata, each by whoever may
/// change it; marking or unmarking an app team is installing an app.
fn update_team(state: &mut SystemState, cmd: SystemCmd) -> Result<Value, Rejection> {
    let SystemCmd::UpdateTeam {
        org,
        team,
        name,
        join,
        parent,
        metadata,
        actor,
    } = cmd
    else {
        // SAFETY: `apply` sends only an `UpdateTeam` here.
        unreachable!("update_team applies an UpdateTeam")
    };
    let organization = state.orgs.records.get(&org).ok_or(NO_SUCH_ORG)?;
    if !organization.teams.contains_key(&team) {
        return Err(NO_SUCH_TEAM);
    }
    check_team_changes(
        organization,
        &team,
        &actor,
        name.is_some(),
        join.is_some(),
        metadata.as_ref(),
    )?;
    if let Some(metadata) = metadata.as_ref() {
        state.check_metadata(&org, MetadataSlot::Team(&team), metadata)?;
    }
    let organization = state.orgs.records.get_mut(&org).ok_or(NO_SUCH_ORG)?;
    let current = organization.teams.get(&team).ok_or(NO_SUCH_TEAM)?;
    let parent_after = parent.clone().unwrap_or_else(|| current.parent.clone());
    let package_before = current.app_package().map(str::to_owned);
    let package_after = app_package_after(current, parent_after.as_ref(), metadata.as_ref());
    check_app_team_change(
        organization,
        &team,
        &actor,
        package_before.as_deref(),
        package_after.as_deref(),
    )?;
    if let Some(to) = &parent {
        check_team_move(organization, &team, &actor, to.as_deref())?;
    }
    // Marked as an app team now: an app added to the organization. Someone
    // removed from the team before keeps out of it.
    let all_apps = if package_before.is_none() && package_after.is_some() {
        organization.all_apps_members()
    } else {
        Vec::new()
    };
    // Who is in it before a close: those who lose it go from the teams below too.
    let closing = join == Some(TeamJoin::Invite);
    let inside: Vec<AccountId> = if closing {
        organization
            .members
            .keys()
            .filter(|member| organization.in_team(member, &team))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let record = organization.teams.get_mut(&team).ok_or(NO_SUCH_TEAM)?;
    for account in all_apps {
        if !record.removed.contains(&account) {
            let _row = record.members.entry(account).or_insert(false);
        }
    }
    if let Some(name) = name {
        record.name = name;
    }
    if let Some(join) = join {
        record.join = join;
    }
    if let Some(parent) = parent {
        record.parent = parent;
    }
    if let Some(metadata) = metadata {
        record.metadata = metadata;
    }
    let gone: Vec<AccountId> = inside
        .into_iter()
        .filter(|member| !organization.in_team(member, &team))
        .collect();
    organization.drop_rows_below(&team, &gone);
    Ok(Value::Null)
}

/// Each change a team update makes is the actor's to make: its name a
/// manager's, its visibility `MANAGE_VISIBILITY`'s, its metadata (which must
/// fit) `MANAGE_METADATA`'s.
fn check_team_changes(
    organization: &Org,
    team: &str,
    actor: &str,
    renames: bool,
    sets_visibility: bool,
    metadata: Option<&Value>,
) -> Result<(), Rejection> {
    use crate::types::caps;

    if renames && !organization.manages_team(actor, team) {
        return Err(MAY_NOT_RENAME_TEAM);
    }
    if sets_visibility && !organization.may(actor, Some(team), caps::MANAGE_VISIBILITY) {
        return Err(MAY_NOT_SET_TEAM_VISIBILITY);
    }
    if let Some(metadata) = metadata {
        metadata_fits(metadata)?;
    }
    if metadata.is_some() && !organization.may(actor, Some(team), caps::MANAGE_METADATA) {
        return Err(MAY_NOT_SET_TEAM_METADATA);
    }
    Ok(())
}

/// The package a team is the app team of after an update: only a team at the
/// top is one, by its (new or kept) `metadata.app.package`.
fn app_package_after(
    current: &Team,
    parent_after: Option<&TeamId>,
    metadata: Option<&Value>,
) -> Option<String> {
    if parent_after.is_some() {
        return None;
    }
    metadata
        .unwrap_or(&current.metadata)
        .get("app")
        .and_then(|app| app.get("package"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// An app team (`metadata.app.package` at the top) installs an app in the
/// organization: only an admin makes, changes or drops one, and a package has
/// one app team here.
fn check_app_team_change(
    organization: &Org,
    team: &str,
    actor: &str,
    package_before: Option<&str>,
    package_after: Option<&str>,
) -> Result<(), Rejection> {
    if package_before == package_after {
        return Ok(());
    }
    if !organization
        .role(actor)
        .is_some_and(|r| r >= OrgRole::Admin)
    {
        return Err(ONLY_ADMINS_INSTALL.into());
    }
    if let Some(package) = package_after {
        if organization
            .app_team(package)
            .is_some_and(|app_team| app_team.team_id != team)
        {
            return Err(APP_TEAM_EXISTS.into());
        }
    }
    Ok(())
}

/// A team moves (`to` a team, or to the top) only by whoever manages it and
/// where it goes (at the top: an admin or a holder of `CREATE_TEAM`), and
/// never under itself.
fn check_team_move(
    organization: &Org,
    team: &str,
    actor: &str,
    to: Option<&str>,
) -> Result<(), Rejection> {
    let may_move = organization.manages_team(actor, team)
        && match to {
            Some(parent) => {
                organization.teams.contains_key(parent) && organization.manages_team(actor, parent)
            }
            None => {
                organization
                    .role(actor)
                    .is_some_and(|r| r >= OrgRole::Admin)
                    || organization.may(actor, None, crate::types::caps::CREATE_TEAM)
            }
        };
    if !may_move {
        return Err(MAY_NOT_MOVE_TEAM);
    }
    if let Some(parent) = to {
        if organization
            .subtree(team)
            .iter()
            .any(|below| below == parent)
        {
            return Err(TEAM_UNDER_ITSELF);
        }
    }
    Ok(())
}

/// Delete a team and the teams below it: whoever manages it or holds
/// `DELETE_TEAM`. Its apps go with it unless kept; every app of the
/// organization loses those teams' grants.
fn delete_team(
    state: &mut SystemState,
    org: &str,
    team: &str,
    actor: &str,
    keep_apps: bool,
) -> Result<Value, Rejection> {
    let apps = state.team_apps(org, team);
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if !organization.teams.contains_key(team) {
        return Err(NO_SUCH_TEAM);
    }
    if !organization.manages_team(actor, team)
        && !organization.may(actor, None, crate::types::caps::DELETE_TEAM)
    {
        return Err(MAY_NOT_DELETE_TEAM);
    }
    let gone = organization.subtree(team);
    for team_id in &gone {
        let _removed = organization.teams.remove(team_id);
    }
    if !keep_apps {
        for app_id in &apps {
            state.remove_app(app_id);
        }
    }
    // An instance that keeps another way in, or is kept (`keep_apps`), loses only these
    // teams' grants: with none left, the owner alone reaches it.
    for app in state.apps.records.values_mut().filter(|app| app.org == org) {
        app.access = app.access.without_teams(&gone);
    }
    if keep_apps {
        return Ok(json!(TeamDeleted {
            teams: gone,
            apps: Vec::new(),
            kept_apps: Some(apps),
        }));
    }
    Ok(json!(TeamDeleted {
        teams: gone,
        apps,
        kept_apps: None,
    }))
}

/// Set a member's capabilities in a team (whoever manages it or holds
/// `MANAGE_MEMBERS` there, for a row of the team) or organization-wide (an admin).
fn set_capabilities(
    state: &mut SystemState,
    org: &str,
    team: Option<TeamId>,
    account: AccountId,
    capabilities: u32,
    actor: &str,
) -> Result<Value, Rejection> {
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if organization.role(&account).is_none() {
        return Err(NOT_A_MEMBER);
    }
    let Some(team) = team else {
        check_admin(organization, actor)?;
        let _prev = organization.capabilities.insert(account, capabilities);
        return Ok(Value::Null);
    };
    check_manages_members(organization, actor, &team)?;
    team_grant_refusal(organization, &team, actor, Some(capabilities))?;
    let record = organization.teams.get_mut(&team).ok_or(NO_SUCH_TEAM)?;
    if !record.members.contains_key(&account) {
        return Err(NOT_IN_THIS_TEAM);
    }
    let _prev = record.capabilities.insert(account, capabilities);
    Ok(Value::Null)
}

/// The actor is an admin (or the owner): only they manage members organization-wide.
fn check_admin(organization: &Org, actor: &str) -> Result<(), Rejection> {
    if !organization
        .role(actor)
        .is_some_and(|r| r >= OrgRole::Admin)
    {
        return Err(ONLY_ADMINS_MANAGE_MEMBERS);
    }
    Ok(())
}

/// The actor manages the team or holds `MANAGE_MEMBERS` there.
fn check_manages_members(organization: &Org, actor: &str, team: &str) -> Result<(), Rejection> {
    if !organization.manages_team(actor, team)
        && !organization.may(actor, Some(team), crate::types::caps::MANAGE_MEMBERS)
    {
        return Err(MAY_NOT_MANAGE_TEAM);
    }
    Ok(())
}

/// Give a member every app added later, or take it back: an admin's.
fn set_all_apps(
    state: &mut SystemState,
    org: &str,
    account: AccountId,
    all_apps: bool,
    actor: &str,
) -> Result<Value, Rejection> {
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if !organization
        .role(actor)
        .is_some_and(|r| r >= OrgRole::Admin)
    {
        return Err(ONLY_ADMINS_ALL_APPS.into());
    }
    if organization.role(&account).is_none() {
        return Err(NOT_A_MEMBER);
    }
    if all_apps {
        let _new = organization.all_apps.insert(account);
    } else {
        let _was = organization.all_apps.remove(&account);
    }
    Ok(Value::Null)
}

/// Set the capabilities new rows get: the organization's (an admin's) or a
/// team's (whoever may set its rows' capabilities).
fn set_default_capabilities(
    state: &mut SystemState,
    org: &str,
    team: Option<TeamId>,
    capabilities: u32,
    actor: &str,
) -> Result<Value, Rejection> {
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    let Some(team) = team else {
        check_admin(organization, actor)?;
        organization.default_capabilities = capabilities;
        return Ok(Value::Null);
    };
    check_manages_members(organization, actor, &team)?;
    team_grant_refusal(organization, &team, actor, Some(capabilities))?;
    let record = organization.teams.get_mut(&team).ok_or(NO_SUCH_TEAM)?;
    record.default_capabilities = Some(capabilities);
    Ok(Value::Null)
}

/// Remove one account's rows in several teams, all or nothing, each judged as
/// its own `RemoveTeamMember` (the rows below included) would be.
fn remove_team_members(
    state: &mut SystemState,
    org: &str,
    account: &str,
    teams: &[TeamId],
    actor: &str,
) -> Result<Value, Rejection> {
    check_team_batch(teams.iter().map(String::as_str))?;
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    let mut next = organization.clone();
    for team in teams {
        remove_team_row(&mut next, team, account, actor)?;
    }
    *organization = next;
    Ok(Value::Null)
}

/// Create an organization invite, made by the actor whatever the entry says:
/// the inviter may invite where it does, to that role, granting what it names.
fn create_invite(
    state: &mut SystemState,
    invite_key: String,
    invite: Invite,
    actor: AccountId,
) -> Result<Value, Rejection> {
    let organization = state.orgs.records.get(&invite.org).ok_or(NO_SUCH_ORG)?;
    let role = organization.role(&actor).ok_or(NOT_A_MEMBER)?;
    check_inviter_reach(organization, &invite, &actor, role)?;
    if invite.role > role || (invite.role == OrgRole::Owner) {
        return Err(INVITE_ABOVE_ROLE);
    }
    if invite.all_apps && role < OrgRole::Admin {
        return Err(ONLY_ADMINS_ALL_APPS.into());
    }
    check_defined_capabilities(invite.capabilities)?;
    if invite
        .capabilities
        .is_some_and(|bits| !organization.may_grant(&actor, bits))
    {
        return Err(CANNOT_GRANT_UNHELD);
    }
    if state.sign_up.invites.contains_key(&invite_key) {
        return Err(INVITE_EXISTS);
    }
    let invite = Invite {
        created_by: actor,
        ..invite
    };
    let _prev = state.orgs.invites.insert(invite_key, invite);
    Ok(Value::Null)
}

/// Below admin, an inviter names only teams they see (an org-wide
/// `INVITE_MEMBERS`, which `may` falls back to, does not open a restricted
/// team they are not in) and holds `INVITE_MEMBERS` for the organization (an
/// invite naming no team) or for each team named (a team's leads hold it there).
fn check_inviter_reach(
    organization: &Org,
    invite: &Invite,
    actor: &str,
    role: OrgRole,
) -> Result<(), Rejection> {
    use crate::types::caps;

    if role < OrgRole::Admin
        && !invite
            .teams
            .iter()
            .all(|team| organization.sees_team(actor, team))
    {
        return Err(INVITE_TEAMS_UNSEEN);
    }
    let may_invite = if invite.teams.is_empty() {
        organization.may(actor, None, caps::INVITE_MEMBERS)
    } else {
        invite
            .teams
            .iter()
            .all(|team| organization.may(actor, Some(team), caps::INVITE_MEMBERS))
    };
    if role < OrgRole::Admin && !may_invite {
        return Err(NEEDS_INVITE_MEMBERS);
    }
    Ok(())
}

/// Change an organization's settings: its owner's or an admin's, at least one.
fn set_org_settings(
    state: &mut SystemState,
    org: &str,
    settings: &OrgSettings,
    actor: &str,
) -> Result<Value, Rejection> {
    if !state.is_org_admin_self(org, actor) {
        return Err(ONLY_ADMINS_CHANGE_SETTINGS);
    }
    if settings.is_empty() {
        return Err(NO_SETTING_TO_CHANGE);
    }
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if let Some(allow) = settings.allow_guests {
        organization.allow_guests = allow;
    }
    if let Some(allow) = settings.allow_public_links {
        organization.allow_public_links = allow;
    }
    if let Some(allow) = settings.allow_embedding {
        organization.allow_embedding = allow;
    }
    Ok(json!(OrgSettingsSet {
        allow_guests: organization.allow_guests,
        allow_public_links: organization.allow_public_links,
        allow_embedding: organization.allow_embedding,
        org: org.to_owned(),
    }))
}

/// Revoke an organization's invite: whoever may see it (`SystemState::sees_invite`).
fn revoke_invite(
    state: &mut SystemState,
    org: &str,
    invite_key: &str,
    actor: &str,
) -> Result<Value, Rejection> {
    let invite = state.orgs.invites.get(invite_key).ok_or(INVITE_GONE)?;
    if invite.org != org {
        return Err(INVITE_GONE.into());
    }
    if !state.sees_invite_self(invite, actor) {
        return Err(ONLY_CREATOR_OR_MANAGERS_REVOKE_ORG_INVITE);
    }
    let _gone = state.orgs.invites.remove(invite_key);
    Ok(Value::Null)
}

/// A new organization owned by `owner` alone, approving `release` (the one it
/// was made through) to hold its apps.
pub(super) fn new_org(
    org_id: OrgId,
    name: String,
    owner: AccountId,
    release: Option<String>,
) -> Org {
    Org {
        org_id,
        name,
        members: BTreeMap::from([(owner, OrgRole::Owner)]),
        teams: BTreeMap::new(),
        default_capabilities: crate::types::caps::DEFAULT,
        capabilities: BTreeMap::new(),
        approved_releases: release.into_iter().collect(),
        outbound_approvals: BTreeMap::new(),
        metadata: Value::Null,
        member_metadata: BTreeMap::new(),
        upgrade_runs: BTreeMap::new(),
        recovery: None,
        all_apps: BTreeSet::new(),
        personal: false,
        allow_guests: true,
        allow_public_links: true,
        allow_embedding: true,
        egress_off: false,
        upgrade_policy: None,
        app_upgrade_policies: BTreeMap::new(),
        pending_upgrades: BTreeMap::new(),
        arriving: BTreeMap::new(),
    }
}

impl SystemState {
    /// The package `app` is an instance of, as a [`SystemCmd::ScopeApps`]
    /// judges it: the release the instance records (`AppRecord::release`),
    /// since two packages may ship one component and its bundle's record names
    /// only the first; for a record that names no release, [`Self::package_of`].
    fn instance_package<'a>(&'a self, app: &'a AppRecord) -> Option<&'a str> {
        match &app.release {
            Some(r) => Some(r.package.as_str()),
            None => self.package_of(app),
        }
    }

    /// [`SystemCmd::ScopeApps`], judged and applied as one step: everything
    /// is checked and every person who reaches an instance now is found
    /// before anything changes.
    fn scope_apps(
        &mut self,
        org: &str,
        apps: Option<Vec<ScopeApp>>,
        shared: Option<bool>,
        nonce: &str,
        actor: &str,
    ) -> Result<Value, Rejection> {
        use crate::types::caps;

        let o = self.orgs.records.get(org).ok_or("no such organization")?;
        if !o.role(actor).is_some_and(|r| r >= OrgRole::Admin) {
            return Err(ONLY_ADMINS_INSTALL.into());
        }
        let in_org = |a: &&AppRecord| a.org == org;
        // A package named outright with no release the actor may use answers as a missing
        // one.
        let named = apps.is_some();
        let specs = match apps {
            Some(specs) => specs,
            None => self
                .apps
                .records
                .values()
                .filter(in_org)
                .filter(|a| a.access.org_wide())
                .filter_map(|a| self.instance_package(a))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|package| ScopeApp {
                    package: package.to_owned(),
                    name: None,
                    instances: None,
                    join: None,
                    keep: None,
                    child_teams: None,
                })
                .collect(),
        };
        if specs.len() > MAX_SCOPE_PACKAGES {
            return Err("too many packages in one step".into());
        }
        // A package's own `join` (or `childTeams`) decides its team and no
        // other: `shared` then closes nothing more unless asked, and never
        // one opened here.
        let per_app = specs
            .iter()
            .any(|a| a.join.is_some() || a.child_teams.is_some());
        if shared == Some(true) && specs.iter().any(|a| a.join == Some(TeamJoin::Everyone)) {
            return Err("an app team cannot open while the step closes every app team".into());
        }
        // Each package: its team (found, or to make), name, instances, and
        // who reaches those instances now.
        struct Plan {
            package: String,
            team: Option<TeamId>,
            name: String,
            instances: Vec<AppId>,
            reach: BTreeSet<AccountId>,
            join: Option<TeamJoin>,
            keep: Option<BTreeSet<AccountId>>,
            child_teams: Option<bool>,
        }
        let mut plans: Vec<Plan> = Vec::with_capacity(specs.len());
        for spec in specs {
            if plans.iter().any(|p| p.package == spec.package) {
                return Err("a package is named twice".into());
            }
            let record = self
                .packages
                .records
                .get(&spec.package)
                .ok_or("no such package")?;
            let newest = record.latest_where(|v| self.sees_release(v, actor));
            if named && newest.is_none() {
                return Err("no such package".into());
            }
            let name = match spec.name {
                Some(n) => n,
                None => newest
                    .and_then(|v| v.metadata.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(spec.package.as_str())
                    .to_owned(),
            };
            if name.trim().is_empty()
                || name.chars().count() > MAX_APP_TEAM_NAME_CHARS
                || name.chars().any(super::hidden_char)
            {
                return Err("an app team's name is 1 to 64 characters".into());
            }
            let keep = match spec.keep {
                None => None,
                Some(_) if spec.join != Some(TeamJoin::Invite) => {
                    return Err("only closing an app team (join: invite) names who keeps it".into());
                }
                Some(list) => {
                    if list.len() > MAX_SCOPE_KEEP {
                        return Err("too many accounts kept in one step".into());
                    }
                    if list.iter().any(|a| o.role(a).is_none()) {
                        return Err("only members of the organization keep an app".into());
                    }
                    Some(list.into_iter().collect::<BTreeSet<_>>())
                }
            };
            let of_package =
                |a: &AppRecord| self.instance_package(a) == Some(spec.package.as_str());
            let instances: Vec<AppId> = match spec.instances {
                Some(ids) => {
                    if ids.len() > MAX_SCOPE_INSTANCES {
                        return Err("too many instances in one step".into());
                    }
                    let ids: BTreeSet<AppId> = ids.into_iter().collect();
                    for id in &ids {
                        let a = self.apps.records.get(id).ok_or("no such app")?;
                        if a.org != org || !of_package(a) {
                            return Err(
                                "an instance named is not of that package in this organization"
                                    .into(),
                            );
                        }
                    }
                    ids.into_iter().collect()
                }
                None => self
                    .apps
                    .records
                    .values()
                    .filter(in_org)
                    .filter(|a| a.access.org_wide() && of_package(a))
                    .map(|a| a.app_id.clone())
                    .collect(),
            };
            let reach = instances
                .iter()
                .filter_map(|id| self.apps.records.get(id))
                .flat_map(|a| {
                    o.members
                        .keys()
                        .filter(|m| {
                            self.may_reach(a, Some(m.as_str()), self.orgs.records.get(&a.org))
                        })
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .collect();
            plans.push(Plan {
                team: o.app_team(&spec.package).map(|t| t.team_id.clone()),
                package: spec.package,
                name,
                instances,
                reach,
                join: spec.join,
                keep,
                child_teams: spec.child_teams,
            });
        }
        let app_teams = o
            .teams
            .values()
            .filter(|t| t.app_package().is_some())
            .count()
            + plans.iter().filter(|p| p.team.is_none()).count();
        let shared = shared.unwrap_or(!per_app && app_teams >= 2);

        let o = self
            .orgs
            .records
            .get_mut(org)
            .ok_or("no such organization")?;
        let mut report = Vec::with_capacity(plans.len());
        for plan in plans {
            let created = plan.team.is_none();
            let team_id = match plan.team {
                Some(t) => t,
                None => {
                    let id = app_team_id(o, nonce, &plan.package);
                    let mut members = BTreeMap::new();
                    let _lead = members.insert(actor.to_owned(), true);
                    // Standalone, its members may invite others to it; shared,
                    // only its leads and the admins, until an admin says so.
                    // Either way they make private channels below it.
                    let invite = (!shared).then_some(caps::INVITE_MEMBERS);
                    let default_capabilities = Some(invite.unwrap_or(0) | caps::CREATE_CHILD_TEAM);
                    let _prev = o.teams.insert(
                        id.clone(),
                        Team {
                            team_id: id.clone(),
                            name: plan.name.clone(),
                            parent: None,
                            join: TeamJoin::Everyone,
                            members,
                            read_only: BTreeSet::new(),
                            capabilities: BTreeMap::new(),
                            metadata: json!({ "app": { "package": plan.package, "name": plan.name } }),
                            removed: BTreeSet::new(),
                            default_capabilities,
                        },
                    );
                    id
                }
            };
            // A new app team is an app added to the organization: whoever
            // gets every app added later is in it, and stays in on a close
            // with a list.
            let all_apps: BTreeSet<AccountId> = if created {
                o.all_apps_members().into_iter().collect()
            } else {
                BTreeSet::new()
            };
            // Closing with a list: the people the admin keeps, whoever
            // reaches the moved instances or not (the other rows go below).
            // Otherwise everyone who reaches them, and, closing, everyone in
            // the team now.
            let mut seed: BTreeSet<AccountId> = match (&plan.keep, plan.join) {
                (Some(keep), _) => keep.clone(),
                (None, Some(TeamJoin::Invite)) => {
                    let mut all = plan.reach.clone();
                    all.extend(o.members.keys().filter(|m| o.in_team(m, &team_id)).cloned());
                    all
                }
                (None, _) => plan.reach.clone(),
            };
            seed.extend(all_apps.iter().cloned());
            let t = o.teams.get_mut(&team_id).ok_or("no such team")?;
            // Its members make private channels below it, or no longer do,
            // as the admin says: its default, and every row that sets its
            // own capabilities (a row added one by one keeps what it got
            // then). How an app team made before the default held
            // `CREATE_CHILD_TEAM` gets it.
            if let Some(on) = plan.child_teams {
                let set = |c: u32| {
                    if on {
                        c | caps::CREATE_CHILD_TEAM
                    } else {
                        c & !caps::CREATE_CHILD_TEAM
                    }
                };
                t.default_capabilities = match t.default_capabilities {
                    None if !on => None,
                    c => Some(set(c.unwrap_or(0))),
                };
                for c in t.capabilities.values_mut() {
                    *c = set(*c);
                }
            }
            let mut added = 0usize;
            for a in &seed {
                let _back = t.removed.remove(a);
                if !t.members.contains_key(a) {
                    let _prev = t.members.insert(a.clone(), false);
                    added += 1;
                }
            }
            let mut dropped = 0usize;
            match plan.join {
                Some(TeamJoin::Invite) => {
                    let inside: Vec<AccountId> = o
                        .members
                        .keys()
                        .filter(|m| o.in_team(m, &team_id))
                        .cloned()
                        .collect();
                    let t = o.teams.get_mut(&team_id).ok_or("no such team")?;
                    // A list names everyone but the leads who keeps it: the
                    // other rows go (not barred: opening it again lets them
                    // back in, as it does everyone).
                    if let Some(keep) = &plan.keep {
                        let out: Vec<AccountId> = t
                            .members
                            .iter()
                            .filter(|(a, lead)| {
                                !**lead && !keep.contains(*a) && !all_apps.contains(*a)
                            })
                            .map(|(a, _)| a.clone())
                            .collect();
                        for a in &out {
                            let _prev = t.members.remove(a);
                            let _was = t.read_only.remove(a);
                            let _caps = t.capabilities.remove(a);
                        }
                    }
                    t.join = TeamJoin::Invite;
                    t.default_capabilities =
                        t.default_capabilities.map(|c| c & !caps::INVITE_MEMBERS);
                    // Who lost it leaves the teams below it too: a row there
                    // would keep them in its private channels.
                    let gone: Vec<AccountId> = inside
                        .into_iter()
                        .filter(|m| !o.in_team(m, &team_id))
                        .collect();
                    dropped = gone.len();
                    o.drop_rows_below(&team_id, &gone);
                }
                Some(TeamJoin::Everyone) => t.join = TeamJoin::Everyone,
                None => {}
            }
            let join = o.teams.get(&team_id).map(|t| t.join);
            report.push(ScopedTeam {
                package: plan.package.clone(),
                team_id: team_id.clone(),
                created,
                apps: plan.instances.clone(),
                added,
                join,
                dropped,
            });
            for id in &plan.instances {
                if let Some(a) = self.apps.records.get_mut(id) {
                    a.access = a.access.onto_team(team_id.clone());
                }
            }
        }
        if shared {
            // Close every app team, its people kept as rows of their own.
            let o = self.orgs.records.get(org).ok_or("no such organization")?;
            let open: Vec<(TeamId, Vec<AccountId>)> = o
                .teams
                .values()
                .filter(|t| t.app_package().is_some() && t.join == TeamJoin::Everyone)
                .map(|t| {
                    let inside = o
                        .members
                        .keys()
                        .filter(|m| o.in_team(m, &t.team_id))
                        .cloned()
                        .collect();
                    (t.team_id.clone(), inside)
                })
                .collect();
            let o = self
                .orgs
                .records
                .get_mut(org)
                .ok_or("no such organization")?;
            for (id, inside) in open {
                let Some(t) = o.teams.get_mut(&id) else {
                    continue;
                };
                for a in inside {
                    let _kept = t.members.entry(a).or_insert(false);
                }
                t.join = TeamJoin::Invite;
                t.default_capabilities = t.default_capabilities.map(|c| c & !caps::INVITE_MEMBERS);
            }
        }
        let mode = self
            .orgs
            .records
            .get(org)
            .map_or(crate::types::OrgMode::Legacy, Org::mode);
        Ok(json!(AppTeamsScoped {
            mode,
            teams: report
        }))
    }

    /// The apps deleting `team` takes with it: those of `org` on `team` or a
    /// team below it, in id order. None for a team `org` does not hold. With
    /// `DeleteTeam { keep_apps }` the same apps stay, without those teams' grants.
    #[must_use]
    pub fn team_apps(&self, org: &str, team: &str) -> Vec<AppId> {
        self.team_apps_at(self.orgs.records.get(org), team)
    }
}
