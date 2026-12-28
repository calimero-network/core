//! The consent page's organization kinds beyond creating, inviting and
//! joining (`createOrg`, `createInvite`, `acceptInvite`, in the parent): what
//! an app's frontend, refused every organization route, asks the
//! person to approve for a "server" (an organization) it manages.
//!
//! - Membership: `leaveOrg`, `removeMember`, `setMemberRole`,
//!   `setMemberTeams`, `removeMemberTeams`, `revokeInvite`.
//! - Apps: `addApps`, an app team for each package named, so one approval gives
//!   an organization several apps ([Organization kinds](https://calimero-network.github.io/core/protocol/consent-page/#moderation-and-settings)).
//!   The asking app may name others: it gains nothing in them.
//! - Settings: `renameOrg`, `deleteOrg`, `setCapabilities` (a member's or a
//!   default), `setAllApps`, `setEgress` (the organization's or one instance's
//!   egress switch; on again is a red change, shown as one, and this page is the
//!   only place it is made).
//!
//! Each is judged at request time with the predicates the log applies (the
//! role, `MANAGE_MEMBERS`, a team's lead, admin), so nobody approves what the
//! log would refuse; [`act`] runs the API's own route function
//! (`api::remove_member`, ...), which judges again on fresh state and logs
//! exactly the API's entry with the API's consent. No log command or field is
//! new, so no feature gate is: the kinds whose routes need one
//! (`RenameOrg`, `AllApps`, `TeamMembersBatch`) ask for it at request time
//! too.

use serde::Deserialize;
use serde_json::{json, Value};

use super::{attention, phrase, plain_date, role_words, stale, Acted};
use crate::api::{
    delete_org, remove_member, remove_member_teams, rename_org, revoke_invite, scope_apps,
    set_all_apps, set_capabilities, set_egress, set_member_role, set_member_teams,
    CapabilitiesBody, ConfirmBody, EgressBody, Principal,
};
use crate::error::ApiError;
use crate::node::Node;
use crate::system::{ScopeApp, SystemState, TeamRow};
use crate::types::{caps, Org, OrgMode, OrgRole, TeamRole};

/// The longest organization, account, team or invite id an organization
/// request may name (ids are base64url of 16 bytes, invite keys 64 hex).
pub const MAX_SUBJECT_ID_BYTES: usize = 128;

/// The most packages one `addApps` names: a page lists every one.
pub const MAX_ADD_APPS: usize = 32;

// ---------------------------------------------------------------- subjects

/// `leaveOrg` and `deleteOrg`: an organization.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrgSubject {
    org: String,
}

/// `removeMember`: a member of an organization.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemberSubject {
    org: String,
    account: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetMemberRoleSubject {
    org: String,
    account: String,
    role: OrgRole,
}

/// `setMemberTeams`: one member's rows in up to `MAX_TEAM_BATCH` teams, as
/// `POST /orgs/{org}/members/{account}/teams` takes them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetMemberTeamsSubject {
    org: String,
    account: String,
    teams: Vec<TeamRow>,
}

/// `removeMemberTeams`: one member out of up to `MAX_TEAM_BATCH` teams (and
/// the teams below them).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoveMemberTeamsSubject {
    org: String,
    account: String,
    teams: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevokeInviteSubject {
    org: String,
    /// The invite's key, as `GET /orgs/{org}/invites` lists it.
    invite_key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenameOrgSubject {
    org: String,
    name: String,
}

/// `addApps`: packages the organization's people get, as `POST /orgs/{org}/app-teams` adds them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AddAppsSubject {
    org: String,
    packages: Vec<String>,
}

/// `setCapabilities`, both of `POST /orgs/{org}/capabilities`'s shapes: a
/// member's (`account`; organization-wide, or in `team`), or without an
/// account a default (the organization's, or `team`'s).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetCapabilitiesSubject {
    org: String,
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    team: Option<String>,
    capabilities: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetAllAppsSubject {
    org: String,
    account: String,
    all_apps: bool,
}

/// `setEgress`: the organization's egress switch, or with `app` one instance's of it.
/// `egress: true` turns it back on (a red change), `false` off.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EgressSubject {
    org: String,
    #[serde(default)]
    app: Option<String>,
    egress: bool,
}

/// What an organization request asks, by kind.
pub(super) enum OrgAsk {
    Leave(OrgSubject),
    RemoveMember(MemberSubject),
    SetMemberRole(SetMemberRoleSubject),
    SetMemberTeams(SetMemberTeamsSubject),
    RemoveMemberTeams(RemoveMemberTeamsSubject),
    RevokeInvite(RevokeInviteSubject),
    Rename(RenameOrgSubject),
    Delete(OrgSubject),
    AddApps(AddAppsSubject),
    SetCapabilities(SetCapabilitiesSubject),
    SetAllApps(SetAllAppsSubject),
    SetEgress(EgressSubject),
}

/// What approving an organization request does, with the facts the page
/// showed that could change before it is approved.
#[derive(Clone, Debug)]
pub(super) enum OrgAction {
    Leave {
        org: String,
    },
    RemoveMember {
        org: String,
        account: String,
    },
    SetMemberRole {
        org: String,
        account: String,
        role: OrgRole,
        /// The role the page showed they hold now.
        from: OrgRole,
    },
    SetMemberTeams {
        org: String,
        account: String,
        teams: Vec<TeamRow>,
    },
    RemoveMemberTeams {
        org: String,
        account: String,
        teams: Vec<String>,
    },
    RevokeInvite {
        org: String,
        invite_key: String,
    },
    Rename {
        org: String,
        name: String,
        /// The name the page showed.
        from: String,
    },
    Delete {
        org: String,
        /// What the page said goes with it.
        holds: Holds,
    },
    AddApps {
        org: String,
        /// The packages to add, each with the team name the page showed.
        apps: Vec<ScopeApp>,
        /// Whether the page said each app is only its own people's.
        shared: bool,
    },
    SetCapabilities {
        org: String,
        account: Option<String>,
        team: Option<String>,
        capabilities: u32,
        /// What the page showed is held now (`None`: a team without a default).
        from: Option<u32>,
    },
    SetAllApps {
        org: String,
        account: String,
        all_apps: bool,
        /// Whether the page showed they have it now.
        from: bool,
    },
    SetEgress {
        org: String,
        app: Option<String>,
        egress: bool,
        /// Whether the page showed the switch off now.
        from_off: bool,
    },
}

impl OrgAction {
    /// The organization the action is about.
    pub(super) fn org(&self) -> &str {
        match self {
            Self::Leave { org }
            | Self::RemoveMember { org, .. }
            | Self::SetMemberRole { org, .. }
            | Self::SetMemberTeams { org, .. }
            | Self::RemoveMemberTeams { org, .. }
            | Self::RevokeInvite { org, .. }
            | Self::Rename { org, .. }
            | Self::Delete { org, .. }
            | Self::AddApps { org, .. }
            | Self::SetCapabilities { org, .. }
            | Self::SetAllApps { org, .. }
            | Self::SetEgress { org, .. } => org,
        }
    }
}

/// What deleting an organization takes with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Holds {
    members: usize,
    teams: usize,
    invites: usize,
    apps: usize,
}

// ---------------------------------------------------------------- shared

fn id_fits(field: &str, id: &str) -> Result<(), ApiError> {
    if id.is_empty() || id.len() > MAX_SUBJECT_ID_BYTES {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("subject.{field} is 1 to {MAX_SUBJECT_ID_BYTES} bytes"),
        ));
    }
    Ok(())
}

fn no_org() -> ApiError {
    ApiError::not_found("no such organization")
}

fn not_a_member() -> ApiError {
    ApiError::not_found("no such member")
}

/// `account`'s organization `org` and role there; `404` outside it.
fn org_for(s: &SystemState, org: &str, account: &str) -> Result<(Org, OrgRole), ApiError> {
    let o = s.orgs.records.get(org).ok_or_else(no_org)?;
    let role = o.role(account).ok_or_else(no_org)?;
    Ok((o.clone(), role))
}

/// `who` as `viewer` reads them in `o`: their self-set name there, else their
/// account's name, else their id, for a member `viewer` sees; "you" for the
/// viewer.
fn person(s: &SystemState, o: &Org, viewer: &str, who: &str) -> String {
    if viewer == who {
        return "you".to_owned();
    }
    let seen = o.sees_member(viewer, who) || o.role(who).is_none();
    let named = seen
        .then(|| {
            o.member_metadata
                .get(who)
                .and_then(|m| m.get("name"))
                .and_then(Value::as_str)
                .filter(|n| !n.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    s.accounts
                        .records
                        .get(who)
                        .map(|a| a.name.clone())
                        .filter(|n| !n.trim().is_empty())
                })
        })
        .flatten();
    named.unwrap_or_else(|| format!("account {who}"))
}

/// The teams of `o` `account` is in, as ids.
fn teams_of(o: &Org, account: &str) -> Vec<String> {
    o.teams
        .keys()
        .filter(|t| o.in_team(account, t))
        .cloned()
        .collect()
}

/// The names of the apps of `org` that `account` reaches only as a member
/// (any but a public one): what leaving or being removed takes.
fn member_apps(s: &SystemState, org: &str, account: &str) -> Vec<String> {
    s.apps
        .records
        .values()
        .filter(|a| a.org == org && !a.access.anyone())
        .filter(|a| s.may_reach(a, Some(account), s.orgs.records.get(&a.org)))
        .map(|a| a.name.clone())
        .collect()
}

/// How many apps `count` is, in words.
fn apps_words(count: usize) -> String {
    if count == 1 {
        "1 app".to_owned()
    } else {
        format!("{count} apps")
    }
}

/// The capabilities `bits` hold, as a person reads them.
pub(super) fn cap_words(bits: u32) -> Vec<String> {
    const NAMES: &[(u32, &str)] = &[
        (caps::CREATE_APP, "create apps"),
        (caps::INVITE_MEMBERS, "invite people"),
        (caps::JOIN_OPEN_TEAMS, "join open teams"),
        (caps::MANAGE_MEMBERS, "manage members"),
        (caps::MANAGE_PACKAGE, "upgrade and manage apps"),
        (caps::CREATE_TEAM, "create teams"),
        (caps::DELETE_TEAM, "delete teams"),
        (caps::MANAGE_VISIBILITY, "change who sees a team"),
        (caps::MANAGE_METADATA, "change settings"),
        (caps::APPROVE_RELEASES, "approve node releases"),
        (caps::CREATE_CHILD_TEAM, "create private channels"),
    ];
    let mut out: Vec<String> = NAMES
        .iter()
        .filter(|(bit, _)| bits & bit != 0)
        .map(|(_, name)| (*name).to_owned())
        .collect();
    let known = NAMES.iter().fold(0, |acc, (bit, _)| acc | bit);
    if bits & !known != 0 {
        out.push(format!("other capabilities ({:#x})", bits & !known));
    }
    out
}

/// Every capability `bits` hold, in full (what a person consents to is never
/// shortened to "and N more"); `None` when it holds none.
pub(super) fn cap_list(bits: u32) -> Option<String> {
    let words = cap_words(bits);
    let (last, init) = words.split_last()?;
    Some(if init.is_empty() {
        last.clone()
    } else {
        format!("{} and {last}", init.join(", "))
    })
}

/// What a set of capabilities can do, in a sentence's tail.
fn cap_phrase(bits: u32) -> String {
    let words = cap_words(bits);
    if words.is_empty() {
        "nothing beyond what a member does anyway".to_owned()
    } else {
        phrase(&words)
    }
}

/// What a team row's role means, as a person reads it.
const fn team_role_words(role: TeamRole) -> &'static str {
    match role {
        TeamRole::Lead => "lead",
        TeamRole::Member => "member",
        TeamRole::ReadOnly => "read-only member",
    }
}

/// The capabilities held now where `setCapabilities` would set them: the
/// member's row in `team`, the member's organization-wide ones, `team`'s
/// default (`None` when it has none), or the organization's default.
fn current_caps(
    o: &Org,
    account: Option<&str>,
    team: Option<&str>,
) -> Result<Option<u32>, ApiError> {
    match (account, team) {
        (Some(a), Some(t)) => {
            let rec = o
                .teams
                .get(t)
                .ok_or_else(|| ApiError::not_found("no such team"))?;
            if !rec.members.contains_key(a) {
                return Err(ApiError::not_found("not a member of this team"));
            }
            Ok(Some(o.team_caps(a, t)))
        }
        (Some(a), None) => Ok(Some(
            o.capabilities
                .get(a)
                .copied()
                .unwrap_or(o.default_capabilities),
        )),
        (None, Some(t)) => Ok(o
            .teams
            .get(t)
            .ok_or_else(|| ApiError::not_found("no such team"))?
            .default_capabilities),
        (None, None) => Ok(Some(o.default_capabilities)),
    }
}

fn holds(s: &SystemState, org: &str, o: &Org) -> Holds {
    Holds {
        members: o.members.len(),
        teams: o.teams.len(),
        invites: s.orgs.invites.values().filter(|i| i.org == org).count(),
        apps: s.apps.records.values().filter(|a| a.org == org).count(),
    }
}

/// `n thing(s)`.
fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

fn scope(org: &str, name: &str) -> Value {
    json!({ "kind": "org", "org": org, "name": name })
}

// ---------------------------------------------------------------- requests

/// Judge an organization request for `account` and freeze what the page shows.
pub(super) async fn request(
    node: &Node,
    account: &str,
    ask: OrgAsk,
) -> Result<(OrgAction, Value), ApiError> {
    // An organization's invites live on its tenant group:
    // a revocation is judged where they are.
    if let OrgAsk::RevokeInvite(sub) = ask {
        let org = sub.org.clone();
        return node.sys_org(&org, |s| {
            revoke(s, account, sub, crate::api::command_time(node))
        });
    }
    // What a deletion takes (its invites, its apps) is counted where they are.
    if let OrgAsk::Delete(sub) = ask {
        let org = sub.org.clone();
        return node.sys_org(&org, |s| delete(s, account, sub));
    }
    node.sys(|s| match ask {
        OrgAsk::Leave(sub) => leave(s, account, sub),
        OrgAsk::RemoveMember(sub) => remove(s, account, sub),
        OrgAsk::SetMemberRole(sub) => set_role(s, account, sub),
        OrgAsk::SetMemberTeams(sub) => set_teams(s, account, sub),
        OrgAsk::RemoveMemberTeams(sub) => remove_teams(s, account, sub),
        OrgAsk::RevokeInvite(sub) => revoke(s, account, sub, crate::api::command_time(node)),
        OrgAsk::Rename(sub) => rename(s, account, sub),
        OrgAsk::Delete(sub) => delete(s, account, sub),
        OrgAsk::AddApps(sub) => add_apps(s, account, sub),
        OrgAsk::SetCapabilities(sub) => capabilities(s, account, sub),
        OrgAsk::SetAllApps(sub) => all_apps(s, account, sub),
        OrgAsk::SetEgress(sub) => egress(s, account, sub),
    })
}

fn leave(s: &SystemState, account: &str, sub: OrgSubject) -> Result<(OrgAction, Value), ApiError> {
    let OrgSubject { org } = sub;
    id_fits("org", &org)?;
    let (o, role) = org_for(s, &org, account)?;
    // `RemoveOrgMember`: the owner is never removed, by anyone; there is one.
    if role == OrgRole::Owner {
        return Err(ApiError::conflict(
            "you own this organization: make someone else its owner before you leave",
        ));
    }
    let name = o.name.clone();
    let teams = teams_of(&o, account);
    let team_names = team_names_in(&o, &teams);
    let apps = member_apps(s, &org, account);
    let owned = s
        .apps
        .records
        .values()
        .filter(|a| a.org == org && a.owner == account)
        .count();
    let mut points = vec![format!(
        "You leave {name}: you are no longer {} of it.",
        role_words(role)
    )];
    if !team_names.is_empty() {
        points.push(format!("You leave its teams: {}.", phrase(&team_names)));
    }
    points.push(if apps.is_empty() {
        format!("You reach no app of {name} that only its members reach.")
    } else {
        format!(
            "You lose {} only its members reach: {}.",
            apps_words(apps.len()),
            phrase(&apps)
        )
    });
    if owned > 0 {
        points.push(format!(
            "The {} you created there stay in {name}; you stop managing them, and its admins \
             can hand them to someone else.",
            apps_words(owned)
        ));
    }
    points.push(format!(
        "To come back, someone in {name} has to invite you again."
    ));
    let attn = if apps.is_empty() {
        vec![]
    } else {
        vec![attention(
            "losesApps",
            format!("You lose access to {}.", apps_words(apps.len())),
            apps.clone(),
        )]
    };
    let model = json!({
        "kind": "leaveOrg",
        "scope": scope(&org, &name),
        "headline": format!("Leave {name}"),
        "title": format!("Leave {name}"),
        "points": points,
        "attention": attn,
        "before": format!("Until you approve, you stay {} of {name}.", role_words(role)),
        "after": format!("Once you approve, you are no longer in {name}."),
        "notes": [],
        "member": {
            "org": org,
            "account": account,
            "role": role,
            "teams": teams,
            "teamNames": team_names,
            "apps": apps,
        },
    });
    Ok((OrgAction::Leave { org }, model))
}

/// The names of `teams` of `o`, for someone in them.
fn team_names_in(o: &Org, teams: &[String]) -> Vec<String> {
    teams
        .iter()
        .map(|t| o.teams.get(t).map_or_else(|| t.clone(), |t| t.name.clone()))
        .collect()
}

fn remove(
    s: &SystemState,
    actor: &str,
    sub: MemberSubject,
) -> Result<(OrgAction, Value), ApiError> {
    let MemberSubject { org, account } = sub;
    id_fits("org", &org)?;
    id_fits("account", &account)?;
    let (o, role) = org_for(s, &org, actor)?;
    if account == actor {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "to leave the organization, ask for leaveOrg",
        ));
    }
    if role < OrgRole::Admin {
        return Err(ApiError::forbidden("only admins remove members"));
    }
    let target = o.role(&account).ok_or_else(not_a_member)?;
    if target == OrgRole::Owner {
        return Err(ApiError::forbidden(
            "the owner is never removed: ownership moves first",
        ));
    }
    let name = o.name.clone();
    let who = person(s, &o, actor, &account);
    let teams = teams_of(&o, &account);
    let team_names = seen_team_names(&o, actor, &teams);
    let apps = member_apps(s, &org, &account);
    let mut points = vec![format!(
        "{who} is removed from {name}, where they are {}.",
        role_words(target)
    )];
    if !team_names.is_empty() {
        points.push(format!("They leave its teams: {}.", phrase(&team_names)));
    }
    if !apps.is_empty() {
        points.push(format!(
            "They lose {} only its members reach.",
            apps_words(apps.len())
        ));
    }
    points.push("They can come back only with a new invite.".to_owned());
    let model = json!({
        "kind": "removeMember",
        "scope": scope(&org, &name),
        "headline": format!("Remove {who} from {name}"),
        "title": format!("Remove {who} from {name}"),
        "points": points,
        "attention": [],
        "before": format!("Until you approve, {who} stays {} of {name}.", role_words(target)),
        "after": format!("Once you approve, {who} is no longer in {name}."),
        "notes": [],
        "member": {
            "org": org,
            "account": account,
            "name": who,
            "role": target,
            "teams": teams,
            "teamNames": team_names,
        },
    });
    Ok((OrgAction::RemoveMember { org, account }, model))
}

/// The names of `teams` of `o` as `viewer` sees them (an id where they do not).
fn seen_team_names(o: &Org, viewer: &str, teams: &[String]) -> Vec<String> {
    teams
        .iter()
        .map(|t| {
            o.teams
                .get(t)
                .filter(|_| o.sees_team(viewer, t))
                .map_or_else(|| t.clone(), |team| team.name.clone())
        })
        .collect()
}

fn set_role(
    s: &SystemState,
    actor: &str,
    sub: SetMemberRoleSubject,
) -> Result<(OrgAction, Value), ApiError> {
    let SetMemberRoleSubject { org, account, role } = sub;
    id_fits("org", &org)?;
    id_fits("account", &account)?;
    let (o, actor_role) = org_for(s, &org, actor)?;
    // `SetOrgRole`'s rules.
    if actor_role < OrgRole::Admin {
        return Err(ApiError::forbidden("only admins manage members"));
    }
    // People join with an invite (`createInvite`); this changes a member's.
    let from = o.role(&account).ok_or_else(not_a_member)?;
    if (role == OrgRole::Owner || from == OrgRole::Owner) && actor_role != OrgRole::Owner {
        return Err(ApiError::forbidden("only the owner changes ownership"));
    }
    if from == role {
        return Err(ApiError::conflict(&format!(
            "they are {} already",
            role_words(role)
        )));
    }
    let name = o.name.clone();
    let who = person(s, &o, actor, &account);
    let mut points = vec![format!(
        "{who} becomes {} of {name}; they are {} now.",
        role_words(role),
        role_words(from)
    )];
    let mut attn = vec![];
    match role {
        OrgRole::Owner => {
            points.push(format!(
                "You hand {name} to {who}: you become an admin, and only they can delete it or \
                 change who owns it."
            ));
            attn.push(attention(
                "transfersOwnership",
                format!("You stop being the owner of {name}."),
                vec![],
            ));
        }
        OrgRole::Admin => points.push(format!(
            "As an admin they manage every member, team, invite and app of {name}, and can \
             rename it."
        )),
        OrgRole::Member => points.push(format!(
            "As a member they reach {name}'s apps their teams reach and manage nothing they were \
             not given."
        )),
        OrgRole::Guest => {
            points.push("As a guest they reach only the apps of the teams they are in.".to_owned());
        }
    }
    let model = json!({
        "kind": "setMemberRole",
        "scope": scope(&org, &name),
        "headline": format!("Make {who} {} of {name}", role_words(role)),
        "title": format!("Make {who} {} of {name}", role_words(role)),
        "points": points,
        "attention": attn,
        "before": format!("Until you approve, {who} stays {}.", role_words(from)),
        "after": format!("Once you approve, {who} is {} of {name}.", role_words(role)),
        "notes": [],
        "member": { "org": org, "account": account, "name": who, "from": from, "role": role },
    });
    Ok((
        OrgAction::SetMemberRole {
            org,
            account,
            role,
            from,
        },
        model,
    ))
}

fn set_teams(
    s: &SystemState,
    actor: &str,
    sub: SetMemberTeamsSubject,
) -> Result<(OrgAction, Value), ApiError> {
    let SetMemberTeamsSubject {
        org,
        account,
        teams,
    } = sub;
    id_fits("org", &org)?;
    id_fits("account", &account)?;
    for r in &teams {
        id_fits("teams[].team", &r.team)?;
    }
    let (o, _role) = org_for(s, &org, actor)?;
    o.role(&account).ok_or_else(not_a_member)?;
    let judged = crate::system::judge_team_rows(&o, &account, &teams, actor, s.readers_stay());
    judged.map_err(|e| match e.kind() {
        crate::system::RejectionKind::Rejected => refusal(e.message(), "BAD_TEAMS"),
        _ => crate::node::rejected(e),
    })?;
    let name = o.name.clone();
    let who = person(s, &o, actor, &account);
    let ids: Vec<String> = teams.iter().map(|r| r.team.clone()).collect();
    let names = seen_team_names(&o, actor, &ids);
    let mut points: Vec<String> = teams
        .iter()
        .zip(&names)
        .map(|(r, team)| {
            let role = team_role_words(r.role.unwrap_or(TeamRole::Member));
            match r.capabilities {
                Some(c) => format!("{team}: {role}, who can {}.", cap_phrase(c)),
                None => format!("{team}: {role}."),
            }
        })
        .collect();
    points.insert(
        0,
        format!("{who} is put in these teams of {name}, or their place there changes:"),
    );
    let model = json!({
        "kind": "setMemberTeams",
        "scope": scope(&org, &name),
        "headline": format!("Set {who}'s teams in {name}"),
        "title": format!("Put {who} in {}", phrase(&names)),
        "points": points,
        "attention": [],
        "before": format!("Until you approve, {who}'s teams stay as they are."),
        "after": format!("Once you approve, {who} is in {} as listed.", phrase(&names)),
        "notes": [],
        "member": { "org": org, "account": account, "name": who, "teams": teams, "teamNames": names },
    });
    Ok((
        OrgAction::SetMemberTeams {
            org,
            account,
            teams,
        },
        model,
    ))
}

/// A refusal the log would answer, before it is asked: a batch's shape is
/// `400 code`, anything else `403`.
fn refusal(e: &str, code: &str) -> ApiError {
    match e {
        "name at least one team" | "too many teams in one step" | "a team is named twice" => {
            ApiError::bad_request(code, e)
        }
        "no such team" => ApiError::not_found(e),
        _ => ApiError::forbidden(e),
    }
}

fn remove_teams(
    s: &SystemState,
    actor: &str,
    sub: RemoveMemberTeamsSubject,
) -> Result<(OrgAction, Value), ApiError> {
    let RemoveMemberTeamsSubject {
        org,
        account,
        teams,
    } = sub;
    id_fits("org", &org)?;
    id_fits("account", &account)?;
    for t in &teams {
        id_fits("teams[]", t)?;
    }
    let (o, _role) = org_for(s, &org, actor)?;
    o.role(&account).ok_or_else(not_a_member)?;
    crate::system::judge_remove_team_rows(&o, &account, &teams, actor)
        .map_err(|e| refusal(e, "BAD_TEAMS"))?;
    let name = o.name.clone();
    let who = person(s, &o, actor, &account);
    let names = seen_team_names(&o, actor, &teams);
    let below: Vec<String> = {
        let mut out = Vec::new();
        for t in &teams {
            for b in o.subtree(t).into_iter().skip(1) {
                let has_row = o
                    .teams
                    .get(&b)
                    .is_some_and(|x| x.members.contains_key(&account));
                if has_row && !teams.contains(&b) && !out.contains(&b) {
                    out.push(b);
                }
            }
        }
        out
    };
    let below_names = seen_team_names(&o, actor, &below);
    let leaving = actor == account;
    let (they, them) = if leaving {
        ("you", "you")
    } else {
        ("they", "them")
    };
    let mut points = vec![if leaving {
        format!("You leave {} in {name}.", phrase(&names))
    } else {
        format!("{who} is taken out of {} in {name}.", phrase(&names))
    }];
    if !below_names.is_empty() {
        points.push(format!(
            "Also of the teams below them {they} are in: {}.",
            phrase(&below_names)
        ));
    }
    points.push(format!(
        "To an open one, {they} come back only when a lead adds {them} or an invite names it."
    ));
    let title = if leaving {
        format!("Leave {}", phrase(&names))
    } else {
        format!("Take {who} out of {}", phrase(&names))
    };
    let model = json!({
        "kind": "removeMemberTeams",
        "scope": scope(&org, &name),
        "headline": title,
        "title": title,
        "points": points,
        "attention": [],
        "before": format!("Until you approve, {who}'s teams stay as they are."),
        "after": format!("Once you approve, {who} is no longer in {}.", phrase(&names)),
        "notes": [],
        "member": {
            "org": org,
            "account": account,
            "name": who,
            "teams": teams,
            "teamNames": names,
            "below": below,
            "belowNames": below_names,
        },
    });
    Ok((
        OrgAction::RemoveMemberTeams {
            org,
            account,
            teams,
        },
        model,
    ))
}

fn revoke(
    s: &SystemState,
    actor: &str,
    sub: RevokeInviteSubject,
    now: u64,
) -> Result<(OrgAction, Value), ApiError> {
    let RevokeInviteSubject { org, invite_key } = sub;
    id_fits("org", &org)?;
    id_fits("inviteKey", &invite_key)?;
    let (o, _role) = org_for(s, &org, actor)?;
    // `RevokeInvite`: whoever sees it (`SystemState::sees_invite`).
    let inv = s
        .orgs
        .invites
        .get(&invite_key)
        .filter(|i| i.org == org && s.sees_invite_self(i, actor))
        .ok_or_else(|| ApiError::not_found(crate::system::INVITE_GONE))?
        .clone();
    let name = o.name.clone();
    let teams = seen_team_names(&o, actor, &inv.teams);
    let role_text = role_words(inv.role);
    let joins = if teams.is_empty() {
        format!("{name} as {role_text}")
    } else {
        format!("{name} as {role_text}, in {}", phrase(&teams))
    };
    let by = (!inv.created_by.is_empty()).then(|| person(s, &o, actor, &inv.created_by));
    let mut points = vec![format!(
        "The invite to join {joins} stops working, for everyone who has its link."
    )];
    points.push(format!(
        "{} could still join with it, until {}.",
        count(
            usize::try_from(inv.uses_left).unwrap_or(usize::MAX),
            "more person",
            "more people"
        ),
        plain_date(inv.expires_at)
    ));
    if let Some(by) = &by {
        points.push(format!("It was made by {by}."));
    }
    points.push("Whoever joined with it already stays.".to_owned());
    let model = json!({
        "kind": "revokeInvite",
        "scope": scope(&org, &name),
        "headline": format!("Revoke an invite to {joins}"),
        "title": format!("Revoke an invite to {name}"),
        "points": points,
        "attention": [],
        "before": format!("Until you approve, anyone with the link can join {joins}."),
        "after": "Once you approve, nobody can join with it.",
        "notes": [],
        "invite": {
            "org": org,
            "inviteKey": invite_key,
            "role": inv.role,
            "teams": inv.teams,
            "teamNames": teams,
            "usesLeft": inv.uses_left,
            "expiresAt": inv.expires_at,
            "expired": inv.expires_at <= now,
            "createdBy": by,
        },
    });
    Ok((OrgAction::RevokeInvite { org, invite_key }, model))
}

fn rename(
    s: &SystemState,
    actor: &str,
    sub: RenameOrgSubject,
) -> Result<(OrgAction, Value), ApiError> {
    let RenameOrgSubject { org, name } = sub;
    id_fits("org", &org)?;
    let (o, role) = org_for(s, &org, actor)?;
    if role < OrgRole::Admin {
        return Err(ApiError::forbidden(crate::system::ONLY_ADMINS_RENAME));
    }
    crate::system::org_name_fits(&name).map_err(|why| ApiError::bad_request("BAD_REQUEST", why))?;
    let from = o.name.clone();
    let model = json!({
        "kind": "renameOrg",
        "scope": scope(&org, &from),
        "headline": format!("Rename {from} to {name}"),
        "title": format!("Rename {from} to {name}"),
        "points": [
            format!("{from} is called {name} from now on, for everyone in it."),
            "Its members, teams, invites and apps stay as they are.",
        ],
        "attention": [],
        "before": format!("Until you approve, it is called {from}."),
        "after": format!("Once you approve, it is called {name}."),
        "notes": [],
        "org": { "org": org, "from": from, "name": name },
    });
    Ok((OrgAction::Rename { org, name, from }, model))
}

fn delete(s: &SystemState, actor: &str, sub: OrgSubject) -> Result<(OrgAction, Value), ApiError> {
    let OrgSubject { org } = sub;
    id_fits("org", &org)?;
    let (o, role) = org_for(s, &org, actor)?;
    // `DeleteOrg`'s rules.
    if role != OrgRole::Owner {
        return Err(ApiError::forbidden(
            "only the organization's owner deletes it",
        ));
    }
    let owner = crate::system::Deployer::Org(org.clone());
    if s.deployments.records.values().any(|d| d.owner == owner) {
        return Err(ApiError::conflict(
            "the organization owns a deployment; delete it first",
        ));
    }
    let name = o.name.clone();
    let h = holds(s, &org, &o);
    let apps: Vec<String> = s
        .apps
        .records
        .values()
        .filter(|a| a.org == org)
        .map(|a| a.name.clone())
        .collect();
    let gone = format!(
        "its {}, {} and {}",
        count(h.teams, "team", "teams"),
        count(h.invites, "invite", "invites"),
        count(h.apps, "app", "apps")
    );
    let others = h.members.saturating_sub(1);
    let points = vec![
        format!("{name} is deleted, with {gone}."),
        format!(
            "The apps' data is deleted with them and cannot be brought back{}.",
            if apps.is_empty() {
                String::new()
            } else {
                format!(": {}", phrase(&apps))
            }
        ),
        format!(
            "{} lose it, and nobody can join with its invites.",
            if others == 0 {
                "You".to_owned()
            } else {
                format!("You and {}", count(others, "other member", "other members"))
            }
        ),
        "This cannot be undone.".to_owned(),
    ];
    let model = json!({
        "kind": "deleteOrg",
        "scope": scope(&org, &name),
        "headline": format!("Delete {name}"),
        "title": format!("Delete {name} and everything in it"),
        "points": points,
        "attention": [attention(
            "deletes",
            format!("Deleting {name} deletes {gone}, for good."),
            apps.clone(),
        )],
        "before": format!("Until you approve, {name} and everything in it stay."),
        "after": format!("Once you approve, {name}, {gone} are gone."),
        "notes": [],
        "delete": {
            "org": org,
            "members": h.members,
            "teams": h.teams,
            "invites": h.invites,
            "apps": h.apps,
            "appNames": apps,
        },
    });
    Ok((OrgAction::Delete { org, holds: h }, model))
}

/// `ScopeApps`' rules, for packages without an app team yet. Refused in an organization
/// with no app teams at all: the first one changes what its guests reach
/// (<https://calimero-network.github.io/core/protocol/organizations/>), which this page does not say.
fn add_apps(
    s: &SystemState,
    actor: &str,
    sub: AddAppsSubject,
) -> Result<(OrgAction, Value), ApiError> {
    let AddAppsSubject { org, packages } = sub;
    id_fits("org", &org)?;
    if packages.is_empty() || packages.len() > MAX_ADD_APPS {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("subject.packages names 1 to {MAX_ADD_APPS} packages"),
        ));
    }
    for (i, p) in packages.iter().enumerate() {
        id_fits("packages", p)?;
        if packages[..i].contains(p) {
            return Err(ApiError::bad_request(
                "BAD_REQUEST",
                "a package is named twice",
            ));
        }
    }
    let (o, role) = org_for(s, &org, actor)?;
    if role < OrgRole::Admin {
        return Err(ApiError::forbidden(crate::system::ONLY_ADMINS_INSTALL));
    }
    let shared = match o.mode() {
        OrgMode::Legacy => return Err(ApiError::conflict(
            "this organization does not keep a list of its apps yet; an admin sets that up first",
        )),
        OrgMode::Standalone => false,
        OrgMode::Shared => true,
    };
    let mut apps = Vec::new();
    for package in packages {
        let used = s
            .package_used(&package, actor, false)
            .ok_or_else(|| ApiError::not_found("no such package"))?;
        if o.app_team(&package).is_some() {
            continue;
        }
        let name = used
            .latest_where(|v| s.sees_release(v, actor))
            .and_then(|v| v.metadata.get("name"))
            .and_then(Value::as_str)
            .filter(|n| crate::system::org_name_fits(n).is_ok())
            .unwrap_or(&package)
            .to_owned();
        apps.push(ScopeApp {
            package,
            name: Some(name),
            instances: None,
            // Closed on its own (`keep` nobody: its lead and whoever gets every app are in it
            // anyway), so the step closes no other team.
            join: shared.then_some(crate::types::TeamJoin::Invite),
            keep: shared.then(Vec::new),
            child_teams: None,
        });
    }
    if apps.is_empty() {
        return Err(ApiError::new(
            409,
            "ALREADY_ADDED",
            "the organization has these apps already",
        ));
    }
    let name = o.name.clone();
    // Every package in full: what a person consents to is never shortened.
    let listed: Vec<String> = apps
        .iter()
        .map(|a| format!("{} ({})", a.name.as_deref().unwrap_or_default(), a.package))
        .collect();
    let what = count(apps.len(), "app", "apps");
    let title = match apps.as_slice() {
        [one] => format!("Add {} to {name}", one.name.as_deref().unwrap_or_default()),
        _ => format!("Add {what} to {name}"),
    };
    // The page's main view shows the first two points: every app, and who can use them.
    let mut points = vec![format!("{name} gets {}.", listed.join(", "))];
    points.push(if shared {
        "You can use each one, and so can whoever gets every app added later. You choose who else does.".to_owned()
    } else {
        format!("Everyone in {name} can use them, except its guests.")
    });
    points.push("The apps it has now stay as they are.".to_owned());
    let model = json!({
        "kind": "addApps",
        "scope": scope(&org, &name),
        "headline": title,
        "title": title,
        "points": points,
        "attention": [],
        "before": format!("Until you approve, {name} has the apps it has now."),
        "after": format!("Once you approve, {name} has {what} more."),
        "notes": [],
        "addApps": {
            "org": org,
            "packages": apps
                .iter()
                .map(|a| json!({ "package": a.package, "name": a.name }))
                .collect::<Vec<_>>(),
            "shared": shared,
        },
    });
    Ok((OrgAction::AddApps { org, apps, shared }, model))
}

fn capabilities(
    s: &SystemState,
    actor: &str,
    sub: SetCapabilitiesSubject,
) -> Result<(OrgAction, Value), ApiError> {
    let SetCapabilitiesSubject {
        org,
        account,
        team,
        capabilities,
    } = sub;
    id_fits("org", &org)?;
    if let Some(a) = &account {
        id_fits("account", a)?;
    }
    if let Some(t) = &team {
        id_fits("team", t)?;
    }
    let (o, role) = org_for(s, &org, actor)?;
    if let Some(a) = &account {
        o.role(a).ok_or_else(not_a_member)?;
    }
    if let Some(t) = &team {
        if !o.teams.contains_key(t) || !o.sees_team(actor, t) {
            return Err(ApiError::not_found("no such team"));
        }
    }
    // `SetCapabilities` and `SetDefaultCapabilities`: a team's are its
    // managers' or `MANAGE_MEMBERS` there; the organization's an admin's.
    let allowed = match &team {
        Some(t) => o.manages_team(actor, t) || o.may(actor, Some(t), caps::MANAGE_MEMBERS),
        None => role >= OrgRole::Admin,
    };
    if !allowed {
        return Err(ApiError::forbidden(match team {
            Some(_) => "not allowed to manage this team",
            None => "only admins manage members",
        }));
    }
    let from = current_caps(&o, account.as_deref(), team.as_deref())?;
    let name = o.name.clone();
    let team_name = team
        .as_ref()
        .map(|t| seen_team_names(&o, actor, std::slice::from_ref(t)).remove(0));
    let whose = match (&account, &team_name) {
        (Some(a), Some(t)) => format!("{} in {t}", person(s, &o, actor, a)),
        (Some(a), None) => format!("{} across {name}", person(s, &o, actor, a)),
        (None, Some(t)) => format!("everyone in {t}"),
        (None, None) => format!("every member of {name} without their own"),
    };
    let held = from.unwrap_or(0);
    let gains = capabilities & !held;
    let loses = held & !capabilities;
    let mut points = vec![format!("{whose} can {}.", cap_phrase(capabilities))];
    if gains != 0 {
        points.push(format!("New: {}.", phrase(&cap_words(gains))));
    }
    if loses != 0 {
        points.push(format!("No longer: {}.", phrase(&cap_words(loses))));
    }
    if gains == 0 && loses == 0 {
        points.push("Nothing changes from what is held now.".to_owned());
    }
    if account.is_none() {
        points.push(
            "A default counts for whoever has no capabilities of their own set there.".to_owned(),
        );
    }
    let strong = gains & (caps::MANAGE_MEMBERS | caps::MANAGE_PACKAGE | caps::APPROVE_RELEASES);
    let attn = if strong == 0 {
        vec![]
    } else {
        vec![attention(
            "grantsManagement",
            format!("{whose} can then manage what others use."),
            cap_words(strong),
        )]
    };
    let title = match &account {
        Some(_) => format!("Change what {whose} can do"),
        None => format!("Change what {whose} can do by default"),
    };
    let model = json!({
        "kind": "setCapabilities",
        "scope": scope(&org, &name),
        "headline": title,
        "title": title,
        "points": points,
        "attention": attn,
        "before": format!("Until you approve, {whose} can {}.", cap_phrase(held)),
        "after": format!("Once you approve, {whose} can {}.", cap_phrase(capabilities)),
        "notes": [],
        "capabilities": {
            "org": org,
            "account": account,
            "team": team,
            "teamName": team_name,
            "from": from,
            "capabilities": capabilities,
            "names": cap_words(capabilities),
        },
    });
    Ok((
        OrgAction::SetCapabilities {
            org,
            account,
            team,
            capabilities,
            from,
        },
        model,
    ))
}

fn all_apps(
    s: &SystemState,
    actor: &str,
    sub: SetAllAppsSubject,
) -> Result<(OrgAction, Value), ApiError> {
    let SetAllAppsSubject {
        org,
        account,
        all_apps,
    } = sub;
    id_fits("org", &org)?;
    id_fits("account", &account)?;
    let (o, role) = org_for(s, &org, actor)?;
    if role < OrgRole::Admin {
        return Err(ApiError::forbidden(crate::system::ONLY_ADMINS_ALL_APPS));
    }
    o.role(&account).ok_or_else(not_a_member)?;
    let from = o.all_apps.contains(&account);
    if from == all_apps {
        return Err(ApiError::conflict(if all_apps {
            "they get every app added later already"
        } else {
            "they do not get every app added later"
        }));
    }
    let name = o.name.clone();
    let who = person(s, &o, actor, &account);
    let (title, points, after) = if all_apps {
        (
            format!("Give {who} every app added to {name}"),
            vec![
                format!("{who} gets every app added to {name} from now on, as it is added."),
                "Apps already there stay as they are for them.".to_owned(),
            ],
            format!("Once you approve, {who} gets each new app of {name}."),
        )
    } else {
        (
            format!("Stop giving {who} every app added to {name}"),
            vec![
                format!("{who} no longer gets each app added to {name} from now on."),
                "Apps they have already stay theirs.".to_owned(),
            ],
            format!("Once you approve, new apps of {name} reach {who} only as anyone else."),
        )
    };
    let model = json!({
        "kind": "setAllApps",
        "scope": scope(&org, &name),
        "headline": title,
        "title": title,
        "points": points,
        "attention": [],
        "before": format!(
            "Until you approve, {who} {} every app added later.",
            if from { "gets" } else { "does not get" }
        ),
        "after": after,
        "notes": [],
        "member": { "org": org, "account": account, "name": who, "allApps": all_apps },
    });
    Ok((
        OrgAction::SetAllApps {
            org,
            account,
            all_apps,
            from,
        },
        model,
    ))
}

/// Whether the switch `app` names (the organization's without one) is off now.
fn egress_off_now(s: &SystemState, org: &Org, app: Option<&str>) -> bool {
    match app {
        None => org.egress_off,
        Some(id) => s.apps.records.get(id).is_some_and(|a| a.egress_off),
    }
}

fn egress(
    s: &SystemState,
    actor: &str,
    sub: EgressSubject,
) -> Result<(OrgAction, Value), ApiError> {
    let EgressSubject { org, app, egress } = sub;
    id_fits("org", &org)?;
    if let Some(id) = &app {
        id_fits("app", id)?;
    }
    let (o, role) = org_for(s, &org, actor)?;
    let target = match &app {
        None => None,
        Some(id) => Some(
            s.apps
                .records
                .get(id)
                .filter(|a| a.org == org)
                .ok_or_else(|| ApiError::not_found("no such app"))?,
        ),
    };
    if role < OrgRole::Admin {
        return Err(ApiError::forbidden(
            "only the organization's owner or an admin turns its egress off or on",
        ));
    }
    let from_off = egress_off_now(s, &o, app.as_deref());
    if from_off != egress {
        return Err(ApiError::conflict(if egress {
            "egress is on already"
        } else {
            "egress is off already"
        }));
    }
    let name = o.name.clone();
    let what = target.map_or_else(
        || format!("the apps of {name}"),
        |a| format!("the app {}", a.name),
    );
    // What on lets out: the hosts the organization approved (or the operator, where it
    // holds outbound approvals), and those the operator approved for the packages it
    // manages, each reached again by the apps' own code.
    let approved: Vec<String> = {
        let approvals: Vec<&crate::types::OutboundApproval> =
            if s.governance().outbound == crate::system::Authority::Operator {
                s.approvals.operator_outbound.values().collect()
            } else {
                let managed = s
                    .approvals
                    .managed_packages
                    .values()
                    .filter_map(|signer| s.approvals.operator_outbound.get(signer));
                o.outbound_approvals.values().chain(managed).collect()
            };
        let mut hosts: Vec<String> = approvals
            .into_iter()
            .flat_map(|a| a.prefixes.iter().map(|p| super::host_of(p)))
            .collect();
        hosts.sort();
        hosts.dedup();
        hosts
    };
    let still_off = egress && app.is_some() && o.egress_off;
    let (title, points, attention, after) = if egress {
        let mut points = vec![
            format!(
                "The code of {what} may send requests, with whatever data it reads, to the hosts \
                 approved for it. Data sent there leaves your Calimero cluster, and the \
                 cluster cannot see what the app does with it there."
            ),
            "Turned off again, it holds once the node that runs an app has the change.".to_owned(),
        ];
        if still_off {
            points.push(format!(
                "{name} keeps egress off for all its apps: nothing leaves until it is on there too."
            ));
        }
        (
            format!("Let {what} send data outside the cluster"),
            points,
            vec![super::attention(
                "egressOn",
                format!(
                    "This turns off the guarantee that {what} cannot send your data outside the cluster."
                ),
                approved.clone(),
            )],
            format!(
                "Once you approve, {what} may send data to approved hosts outside the cluster."
            ),
        )
    } else {
        (
            format!("Stop {what} from sending data outside the cluster"),
            vec![
                format!(
                    "No request leaves the cluster for {what}, whatever its code or its \
                     approvals say, once the node that runs it has the change."
                ),
                "Approvals stay recorded; nothing is approved while the organization's egress is off."
                    .to_owned(),
                "An app's page can still connect to the origins its release declares \
                 (`frontend.connect`), as each app's card lists them."
                    .to_owned(),
            ],
            Vec::new(),
            format!("Once you approve, {what} cannot send data outside the cluster."),
        )
    };
    let model = json!({
        "kind": "setEgress",
        "scope": scope(&org, &name),
        "headline": title,
        "title": title,
        "points": points,
        "attention": attention,
        "before": format!(
            "Until you approve, egress stays {} for {what}.",
            if from_off { "off" } else { "on" }
        ),
        "after": after,
        "notes": [],
        "egress": {
            "org": org,
            "app": app,
            "egress": egress,
            "class": if egress { "red" } else { "green" },
            "approvedHosts": approved,
        },
    });
    Ok((
        OrgAction::SetEgress {
            org,
            app,
            egress,
            from_off,
        },
        model,
    ))
}

// ---------------------------------------------------------------- approving

/// The facts the page showed that could change before the approval: a
/// role, a name, what a deletion takes, capabilities, the all-apps flag. The
/// routes judge authority again when they run.
pub(super) fn still_current(node: &Node, action: &OrgAction) -> Result<(), ApiError> {
    // A deletion's count is the organization's own shard's, as the page took it.
    if let OrgAction::Delete { org, holds: h } = action {
        return node.sys_org(org, |s| {
            if s.orgs
                .records
                .get(org)
                .is_some_and(|o| holds(s, org, o) == *h)
            {
                Ok(())
            } else {
                Err(stale("what the organization holds"))
            }
        });
    }
    node.sys(|s| match action {
        OrgAction::Leave { .. }
        | OrgAction::RemoveMember { .. }
        | OrgAction::SetMemberTeams { .. }
        | OrgAction::RemoveMemberTeams { .. }
        | OrgAction::RevokeInvite { .. } => Ok(()),
        OrgAction::SetMemberRole {
            org, account, from, ..
        } => {
            let now = s.orgs.records.get(org).and_then(|o| o.role(account));
            if now == Some(*from) {
                Ok(())
            } else {
                Err(stale("their role"))
            }
        }
        OrgAction::Rename { org, from, .. } => {
            if s.orgs.records.get(org).is_some_and(|o| &o.name == from) {
                Ok(())
            } else {
                Err(stale("the organization's name"))
            }
        }
        OrgAction::Delete { org, holds: h } => {
            if s.orgs
                .records
                .get(org)
                .is_some_and(|o| holds(s, org, o) == *h)
            {
                Ok(())
            } else {
                Err(stale("what the organization holds"))
            }
        }
        OrgAction::AddApps { org, apps, shared } => {
            let now = s.orgs.records.get(org);
            let same = now.is_some_and(|o| {
                (o.mode() == OrgMode::Shared) == *shared
                    && apps.iter().all(|a| o.app_team(&a.package).is_none())
            });
            if same {
                Ok(())
            } else {
                Err(stale("the organization's apps"))
            }
        }
        OrgAction::SetCapabilities {
            org,
            account,
            team,
            from,
            ..
        } => {
            let now = s
                .orgs
                .records
                .get(org)
                .and_then(|o| current_caps(o, account.as_deref(), team.as_deref()).ok());
            if now == Some(*from) {
                Ok(())
            } else {
                Err(stale("the capabilities held now"))
            }
        }
        OrgAction::SetAllApps {
            org, account, from, ..
        } => {
            let now = s
                .orgs
                .records
                .get(org)
                .map(|o| o.all_apps.contains(account));
            if now == Some(*from) {
                Ok(())
            } else {
                Err(stale("whether they get every app added later"))
            }
        }
        OrgAction::SetEgress {
            org, app, from_off, ..
        } => {
            let now = s
                .orgs
                .records
                .get(org)
                .map(|o| egress_off_now(s, o, app.as_deref()));
            if now == Some(*from_off) {
                Ok(())
            } else {
                Err(stale("the egress switch"))
            }
        }
    })
}

/// Run the request's route as `p` (the page's principal for the request's
/// account). What the route answers goes to the asking app as `outcome`,
/// unless it answers nothing (`{}`).
pub(super) async fn act(
    node: &Node,
    p: &Principal,
    action: &OrgAction,
    confirm: Option<ConfirmBody>,
) -> Result<Acted, ApiError> {
    let axum::Json(v) = match action.clone() {
        OrgAction::Leave { org } => remove_member(node, p, org, p.account()?, confirm).await?,
        OrgAction::RemoveMember { org, account } => {
            remove_member(node, p, org, account, confirm).await?
        }
        OrgAction::SetMemberRole {
            org, account, role, ..
        } => set_member_role(node, p, org, account, role, confirm).await?,
        OrgAction::SetMemberTeams {
            org,
            account,
            teams,
        } => set_member_teams(node, p, org, account, teams, confirm).await?,
        OrgAction::RemoveMemberTeams {
            org,
            account,
            teams,
        } => remove_member_teams(node, p, org, account, teams, confirm).await?,
        OrgAction::RevokeInvite { org, invite_key } => {
            revoke_invite(node, p, org, invite_key, confirm).await?
        }
        OrgAction::Rename { org, name, .. } => rename_org(node, p, org, name, confirm).await?,
        OrgAction::Delete { org, .. } => delete_org(node, p, org, confirm).await?,
        OrgAction::AddApps { org, apps, .. } => {
            scope_apps(node, p, org, Some(apps), Some(false), confirm).await?
        }
        OrgAction::SetCapabilities {
            org,
            account,
            team,
            capabilities,
            ..
        } => {
            set_capabilities(
                node,
                p,
                org,
                CapabilitiesBody {
                    account,
                    team,
                    capabilities,
                    confirm,
                },
            )
            .await?
        }
        OrgAction::SetAllApps {
            org,
            account,
            all_apps,
            ..
        } => set_all_apps(node, p, org, account, all_apps, confirm).await?,
        OrgAction::SetEgress {
            org, app, egress, ..
        } => set_egress(node, p, org, app, EgressBody { egress, confirm }).await?,
    };
    let outcome = v
        .as_object()
        .is_some_and(|o| !o.is_empty())
        .then(|| v.clone());
    Ok(Acted { shown: v, outcome })
}
