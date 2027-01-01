//! The API's routes for organizations, members, teams and invites.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;

/// The most passkeys `GET /orgs/{org}/members?detail=security` counts before
/// it answers `"3+"`: an admin learns whether a member has a backup, not how
/// many devices they own.
const PASSKEYS_COUNTED: usize = 3;

#[derive(Deserialize)]
pub(super) struct MembersQuery {
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

/// `GET /orgs/{org}/members?detail=security`: for the organization's owner
/// and admins, the lockout risk of each member they see (`Org::sees_member`,
/// everyone for them): their self-set name, role and teams, how many
/// passkeys they hold (`1`, `2`, or `"3+"`), whether a recovery code is set,
/// the UTC day they were last active and how many live sessions they hold.
/// Never a credential id, a passkey's label or times, a session, an origin,
/// a recovery under way or an activity entry: those are the account
/// holder's alone (`/auth/me`, `/auth/sessions`, `/auth/activity`). A member
/// below admin is refused (`403`); someone outside the organization is
/// answered as if it did not exist (`404`). The admin's own session on the
/// cluster's origin only: never an API key or a package-bound session.
async fn org_members(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Query(q): Query<MembersQuery>,
) -> ApiResult<Json<MemberSecurityList>> {
    let page = PageQuery {
        cursor: q.cursor.clone(),
        limit: q.limit.clone(),
    };
    let (limit, after) = (page.limit()?, page.after()?);
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    if q.detail.as_deref() != Some("security") {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "the member listing is `?detail=security`",
        ));
    }
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let now = now_secs();
    let org_rec = node.org_of(&org);
    let used = session_use(&node, now);
    node.sys(|s| {
        let o = org_rec
            .as_ref()
            .filter(|o| o.role(&account).is_some())
            .ok_or_else(|| ApiError::not_found("no such organization"))?;
        if !s.is_org_admin(org_rec.as_ref(), &account) {
            return Err(ApiError::forbidden(
                "only the organization's owner and admins see its members' security",
            ));
        }
        let seen = o.members.iter().filter(|(m, _)| o.sees_member(&account, m));
        let (page, next) =
            crate::report::page_of(seen, after.as_deref(), limit, |(m, _)| (*m).clone());
        let items = page
            .into_iter()
            .map(|(m, role)| {
                let acc = s.accounts.records.get(m);
                let passkeys = acc.map_or(0, |a| a.passkeys.len());
                MemberSecurity {
                    account: m.clone(),
                    name: o
                        .member_metadata
                        .get(m)
                        .and_then(|v| v.get("name"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    role: *role,
                    teams: o
                        .teams
                        .keys()
                        .filter(|t| o.in_team(m, t))
                        .cloned()
                        .collect(),
                    passkeys: if passkeys >= PASSKEYS_COUNTED {
                        PasskeyCount::AtLeast(format!("{PASSKEYS_COUNTED}+"))
                    } else {
                        PasskeyCount::Exactly(passkeys)
                    },
                    recovery_code: s.recovery.codes.values().any(|a| a == m),
                    last_active_day: last_active(s, m, &used).and_then(utc_day),
                    sessions: used.get(m.as_str()).map_or(0, |u| u.0),
                }
            })
            .collect();
        Ok(Json(MemberSecurityList {
            org_id: org.clone(),
            items,
            next,
        }))
    })
}

/// `GET /orgs/{org}/members?detail=security`: each member the caller sees, with what tells
/// whether their account is safe.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MemberSecurityList {
    org_id: String,
    items: Vec<MemberSecurity>,
    next: Option<String>,
}

/// One member of [`MemberSecurityList`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MemberSecurity {
    account: String,
    name: Option<String>,
    role: OrgRole,
    teams: Vec<String>,
    passkeys: PasskeyCount,
    recovery_code: bool,
    last_active_day: Option<String>,
    sessions: usize,
}

/// How many passkeys an account has: a number below [`PASSKEYS_COUNTED`], else `"3+"`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum PasskeyCount {
    Exactly(usize),
    AtLeast(String),
}

/// `GET /orgs/{org}/usage`: the apps billed to it, its developer usage today (decimal strings)
/// and the cluster's quotas.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OrgUsage {
    apps: usize,
    developer_fuel_today: String,
    developer_writes_today: String,
    #[serde(serialize_with = "crate::system::Quotas::serialize_api")]
    quotas: crate::system::Quotas,
}

/// `POST /orgs/{org}/invites`: the invite's token, answered once.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct InviteMade {
    token: String,
}

/// `GET /orgs/{org}/invites`.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct InviteList {
    items: Vec<InviteView>,
    next: Option<String>,
}

/// A pending invite as its list shows it, never its token.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InviteView {
    invite_key: String,
    role: OrgRole,
    teams: Vec<String>,
    uses_left: u32,
    expires_at: u64,
    expired: bool,
    created_by: Option<String>,
    created_at: Option<u64>,
    all_apps: bool,
}

/// `GET /orgs/{org}/app-teams`: the organization's mode and its app teams.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppTeamList {
    mode: crate::types::OrgMode,
    items: Vec<AppTeamRow>,
    next: Option<String>,
}

/// One app team of [`AppTeamList`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AppTeamRow {
    package: String,
    team_id: String,
    name: String,
    join: TeamJoin,
    member_count: usize,
    default_capabilities: Option<u32>,
    member: bool,
    manages: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct OrgBody {
    name: String,
    /// The organization's recovery key (base64url Ed25519 public key): the
    /// creator keeps the seed ([Organization recovery](https://calimero-network.github.io/core/protocol/organizations/#recovery)).
    #[serde(default)]
    recovery_key: Option<String>,
    /// What its members can do unless set for them (capability bits).
    #[serde(default)]
    capabilities: Option<u32>,
}

async fn org_create(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<OrgBody>,
) -> ApiResult {
    let account = holder(&node, &headers).await?.account()?;
    create_org(
        &node,
        None,
        account,
        body.name,
        body.recovery_key,
        None,
        body.capabilities,
    )
    .await
}

/// Create an organization `account` owns: `POST /orgs`, the consent page's `createOrg` once
/// the person approved it there, and a sign-in's `newOrg` under the id its passkey signed.
pub(crate) async fn create_org(
    node: &Node,
    org_id: Option<String>,
    account: String,
    name: String,
    recovery_key: Option<String>,
    app_team: Option<String>,
    capabilities: Option<u32>,
) -> ApiResult {
    crate::system::org_name_fits(&name).map_err(malformed)?;
    if let Some(bits) = capabilities {
        if !crate::types::Org::defined_caps(bits) {
            return Err(crate::node::unknown_capabilities());
        }
    }
    let org_id = org_id.unwrap_or_else(typed_id::<16>);
    let v = node
        .sys_write(&SystemCmd::CreateOrg {
            org_id,
            name,
            actor: account,
            release: Some(node.own_release()),
            recovery_key,
            at: command_time(node),
            app_team,
            capabilities,
        })
        .await?;
    Ok(Json(v))
}

/// Organization `o` as an answer starts from it: without root's note of the moves on their way
/// into it, which is for root's own use.
fn shown(o: &crate::types::Org) -> Value {
    let mut v = serde_json::to_value(o).unwrap_or_default();
    let _note = v.as_object_mut().and_then(|v| v.remove("arriving"));
    v
}

/// Keeps of an organization's answer `v` the upgrades and update policies of `package`'s apps.
fn keep_upgrades_of(node: &Node, v: &mut Value, package: &str) {
    for field in ["upgradeRuns", "pendingUpgrades"] {
        if let Some(of) = v.get_mut(field).and_then(Value::as_object_mut) {
            of.retain(|_, u| u["package"] == package);
        }
    }
    if let Some(of) = v
        .get_mut("appUpgradePolicies")
        .and_then(Value::as_object_mut)
    {
        node.sys(|s| {
            of.retain(|app, _| {
                let app = s.apps.records.get(app);
                app.is_some_and(|a| s.runs_package(a, package))
            });
        });
    }
}

async fn org_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let (limit, after) = (q.limit()?, q.after()?);
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    let account = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let o = node
        .org_of(&org)
        .ok_or_else(|| ApiError::not_found("no such organization"))?;
    if o.role(&account).is_none() || !node.sys(|s| p.reads_org(s, &o)) {
        return Err(ApiError::not_found("no such organization"));
    }
    // Teams a member does not see are left out, as if they did not exist,
    // and so are the people they do not see (`Org::sees_member`): in a shared
    // organization a member has the people of their apps, a guest always. A
    // package-bound session or a package key sees its package's teams only (`Principal::reads_team`).
    let mut v = shown(&o);
    if let Some(teams) = v.get_mut("teams").and_then(Value::as_object_mut) {
        teams.retain(|id, _| o.sees_team(&account, id) && p.reads_team(&o, id));
        for team in teams.values_mut() {
            for field in ["members", "capabilities"] {
                if let Some(m) = team.get_mut(field).and_then(Value::as_object_mut) {
                    m.retain(|a, _| o.sees_member(&account, a));
                }
            }
            for field in ["readOnly", "removed"] {
                if let Some(m) = team.get_mut(field).and_then(Value::as_array_mut) {
                    m.retain(|a| a.as_str().is_some_and(|a| o.sees_member(&account, a)));
                }
            }
        }
    }
    if let Some(package) = p.only_package() {
        keep_upgrades_of(&node, &mut v, package);
    }
    if let Some(m) = v.get_mut("allApps").and_then(Value::as_array_mut) {
        m.retain(|a| a.as_str().is_some_and(|a| o.sees_member(&account, a)));
    }
    let next = page_members(&mut v, &o, &account, after.as_deref(), limit);
    // Root's mirror holds a placeholder of the organization's metadata, never its value:
    // read from there (its tenant not hosted here in time), the metadata is left out.
    if !node.tenant_holds(&org) && node.sys(|s| s.tenant_groups.contains_key(&org)) {
        v["metadata"] = Value::Null;
    }
    // Its settings, whatever they are: the state leaves a default out.
    v["allowGuests"] = json!(o.allow_guests);
    v["allowPublicLinks"] = json!(o.allow_public_links);
    v["allowEmbedding"] = json!(o.allow_embedding);
    v["egressOff"] = json!(o.egress_off);
    for field in ["members", "capabilities", "memberMetadata"] {
        if let Some(m) = v.get_mut(field).and_then(Value::as_object_mut) {
            m.retain(|a, _| o.sees_member(&account, a));
        }
    }
    // Who may approve its releases, the keys it publishes, and whether a
    // passed deadline has stopped new work on its own set (`null`: it has
    // not).
    let (approvers, publishes, stall) = node.sys_with_org(&org, |s, o| {
        (
            s.release_approvers_at(o),
            s.packages
                .publishers
                .iter()
                .filter(|(_, b)| b.org == org)
                .map(|(k, _)| k.clone())
                .collect::<Vec<_>>(),
            s.stalled_for(&org, now_secs()),
        )
    });
    if let Some(obj) = v.as_object_mut() {
        let _prev = obj.insert("mode".into(), json!(o.mode()));
        let _prev = obj.insert("releaseApprovers".into(), json!(approvers));
        let _prev = obj.insert("publishes".into(), json!(publishes));
        let _prev = obj.insert("next".into(), json!(next));
        let _prev = obj.insert(
            "newWorkStopped".into(),
            stall.map_or(
                Value::Null,
                |st| json!({ "release": st.release, "after": crate::system::rfc3339(st.after) }),
            ),
        );
    }
    Ok(Json(v))
}

/// Keeps the page of the members `account` sees after `after`, at most `limit`, in `members`,
/// `capabilities`, `memberMetadata` and `allApps`, and `account`'s own rows on every page; the
/// cursor of the next page, if any.
fn page_members(
    v: &mut Value,
    o: &crate::types::Org,
    account: &str,
    after: Option<&str>,
    limit: usize,
) -> Option<String> {
    let seen = o.members.keys().filter(|m| o.sees_member(account, m));
    let (page, next) = crate::report::page_of(seen, after, limit, |m| (*m).clone());
    let mut kept: BTreeSet<&str> = page.iter().map(|m| m.as_str()).collect();
    if o.members.contains_key(account) {
        let _new = kept.insert(account);
    }
    for field in ["members", "capabilities", "memberMetadata"] {
        if let Some(m) = v.get_mut(field).and_then(Value::as_object_mut) {
            m.retain(|a, _| kept.contains(a.as_str()));
        }
    }
    if let Some(m) = v.get_mut("allApps").and_then(Value::as_array_mut) {
        m.retain(|a| a.as_str().is_some_and(|a| kept.contains(a)));
    }
    next
}

async fn org_delete(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    delete_org(&node, &p, org, body.and_then(|Json(b)| b.confirm)).await
}

/// Delete organization `org` as `p`: `DELETE /orgs/{org}`, and the consent
/// page's `deleteOrg`.
pub(crate) async fn delete_org(
    node: &Node,
    p: &Principal,
    org: String,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let actor = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let is_owner = node.sys_org(&org, |s| {
        s.orgs.records.get(&org).and_then(|o| o.role(&actor)) == Some(OrgRole::Owner)
    });
    if !is_owner {
        return Err(ApiError::forbidden(
            "only the organization's owner deletes it",
        ));
    }
    let consent = consent(
        node,
        p,
        &format!("org:{org}"),
        "__delete_org",
        &json!({ "org": org }),
        confirm,
    )
    .await?;
    Ok(Json(
        node.sys_write(&SystemCmd::DeleteOrg {
            org,
            actor,
            consent,
            // Held against the owner's quota.
            at: super::command_time(node),
        })
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RenameOrgBody {
    name: String,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Rename an organization: its owner's or an admin's, with a passkey
/// assertion over the new name (a 412 asks for it), to a name that fits as a
/// new organization's must. Judged on fresh state; `404` outside it.
async fn org_rename(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<RenameOrgBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    rename_org(&node, &p, org, body.name, body.confirm).await
}

/// Rename organization `org` as `p`: `POST /orgs/{org}/name`, and the
/// consent page's `renameOrg`.
pub(crate) async fn rename_org(
    node: &Node,
    p: &Principal,
    org: String,
    name: String,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let actor = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let role = node.sys_org(&org, |s| {
        s.orgs.records.get(&org).and_then(|o| o.role(&actor))
    });
    let Some(role) = role else {
        return Err(ApiError::not_found("no such organization"));
    };
    if role < OrgRole::Admin {
        return Err(ApiError::forbidden(crate::system::ONLY_ADMINS_RENAME));
    }
    crate::system::org_name_fits(&name).map_err(malformed)?;
    // Before the passkey step-up: a node that could not apply it refuses it anyway.
    let consent = consent(
        node,
        p,
        &format!("org:{org}"),
        "__rename_org",
        &json!({ "name": name }),
        confirm,
    )
    .await?;
    Ok(Json(
        node.sys_write(&SystemCmd::RenameOrg {
            org,
            name,
            actor,
            consent,
        })
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AllAppsBody {
    account: String,
    all_apps: bool,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Give a member every app added to the organization from now on, or stop
/// it (`SystemCmd::SetAllApps`): the owner's or an admin's, with a passkey
/// assertion over exactly that (a 412 asks for it). Judged on fresh state;
/// `404` outside the organization.
async fn org_all_apps(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<AllAppsBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    set_all_apps(&node, &p, org, body.account, body.all_apps, body.confirm).await
}

/// Give `account` every app added to `org` from now on, or stop it, as `p`:
/// `POST /orgs/{org}/all-apps`, and the consent page's `setAllApps`.
pub(crate) async fn set_all_apps(
    node: &Node,
    p: &Principal,
    org: String,
    account: String,
    all_apps: bool,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let actor = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let role = node.sys_org(&org, |s| {
        s.orgs.records.get(&org).and_then(|o| o.role(&actor))
    });
    let Some(role) = role else {
        return Err(ApiError::not_found("no such organization"));
    };
    if role < OrgRole::Admin {
        return Err(ApiError::forbidden(crate::system::ONLY_ADMINS_ALL_APPS));
    }
    // Before the passkey step-up: a node that could not apply it refuses it anyway.
    let args = crate::system::all_apps_args(&account, all_apps);
    let consent = consent(
        node,
        p,
        &format!("org:{org}"),
        "__set_all_apps",
        &args,
        confirm,
    )
    .await?;
    let _ok = node
        .sys_write(&SystemCmd::SetAllApps {
            org,
            account,
            all_apps,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

async fn org_metadata(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<MetadataBody>,
) -> ApiResult {
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    p.unscoped()?;
    let actor = p.account()?;
    let _ok = node
        .sys_write(&SystemCmd::SetOrgMetadata {
            org,
            metadata: body.metadata,
            actor,
        })
        .await?;
    Ok(Json(json!({})))
}

async fn member_metadata(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, account)): Path<(String, String)>,
    Json(body): Json<MetadataBody>,
) -> ApiResult {
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    p.unscoped()?;
    let actor = p.account()?;
    let _ok = node
        .sys_write(&SystemCmd::SetMemberMetadata {
            org,
            account,
            metadata: body.metadata,
            actor,
        })
        .await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
pub(super) struct MemberBody {
    account: String,
    role: OrgRole,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

async fn org_set_member(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<MemberBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    set_member_role(&node, &p, org, body.account, body.role, body.confirm).await
}

/// Set `account`'s role in `org` as `p`: `POST /orgs/{org}/members`, and the
/// consent page's `setMemberRole`.
pub(crate) async fn set_member_role(
    node: &Node,
    p: &Principal,
    org: String,
    account: String,
    role: OrgRole,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let actor = p.account()?;
    // The member's account, from the root directory, for the tenant to register.
    let member = node.sys(|s| s.accounts.records.get(&account).map(Box::new));
    let joint = member.as_ref().is_some_and(|m| m.joint.is_some());
    let args = crate::system::joint::role_args(&account, role, joint);
    let consent = org_consent(node, p, &org, "__set_org_role", &args, confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::SetOrgRole {
            org,
            account,
            role,
            actor,
            consent,
            member,
        })
        .await?;
    Ok(Json(json!({})))
}

/// Remove a member, or leave (`account` = oneself): either way with the
/// actor's passkey (412 first; the retry's JSON body carries `confirm`).
async fn org_remove_member(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, account)): Path<(String, String)>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    remove_member(&node, &p, org, account, body.and_then(|Json(b)| b.confirm)).await
}

/// Remove `account` from `org` as `p`, or leave it (`account` = `p`'s own):
/// `DELETE /orgs/{org}/members/{account}`, and the consent page's
/// `removeMember` and `leaveOrg`.
pub(crate) async fn remove_member(
    node: &Node,
    p: &Principal,
    org: String,
    account: String,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let actor = p.account()?;
    let args = json!({ "account": account });
    let consent = org_consent(node, p, &org, "__remove_member", &args, confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::RemoveOrgMember {
            org,
            account,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
pub(super) struct TeamBody {
    name: String,
    #[serde(default)]
    parent: Option<String>,
    join: TeamJoin,
}

async fn team_create(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<TeamBody>,
) -> ApiResult {
    let p = person(&node, &headers).await?;
    // A package-bound session makes channels under its package's app team.
    match body.parent.as_deref() {
        Some(parent) => {
            p.within_team(&node, &org, parent, OwnTeam::AppTeamOrBelow)
                .await?
        }
        None => p.unbound()?,
    }
    let actor = p.account()?;
    let v = node
        .sys_write(&SystemCmd::CreateTeam {
            org,
            team_id: typed_id::<16>(),
            name: body.name,
            parent: body.parent,
            join: body.join,
            actor,
        })
        .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub(super) struct TeamMemberBody {
    account: String,
    #[serde(default)]
    lead: bool,
    #[serde(default)]
    role: Option<crate::types::TeamRole>,
    #[serde(default)]
    capabilities: Option<u32>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

async fn team_set_member(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, team)): Path<(String, String)>,
    Json(body): Json<TeamMemberBody>,
) -> ApiResult {
    let p = person(&node, &headers).await?;
    p.within_team(&node, &org, &team, OwnTeam::AppTeamOrBelow)
        .await?;
    let actor = p.account()?;
    let args = json!({
        "team": team, "account": body.account, "lead": body.lead,
        "role": body.role, "capabilities": body.capabilities,
    });
    let consent = org_consent(&node, &p, &org, "__set_team_member", &args, body.confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::SetTeamMember {
            org,
            team,
            account: body.account,
            lead: body.lead,
            role: body.role,
            capabilities: body.capabilities,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TeamRowsBody {
    teams: Vec<crate::system::TeamRow>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TeamIdsBody {
    teams: Vec<String>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// A batch of teams the API refuses before asking for a passkey (as
/// `SetTeamMembers` and `RemoveTeamMembers` judge it again where they apply).
fn team_batch<'a>(teams: impl ExactSizeIterator<Item = &'a str>) -> Result<(), ApiError> {
    crate::system::check_team_batch(teams).map_err(|e| ApiError::bad_request("BAD_TEAMS", e))
}

/// `account`'s rows in several teams of `org` at once (`SystemCmd::SetTeamMembers`),
/// with one passkey (412 first): each team judged as `POST
/// /orgs/{org}/teams/{team}/members` would judge it, and none set unless
/// every one may be.
async fn member_set_teams(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, account)): Path<(String, String)>,
    Json(body): Json<TeamRowsBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    set_member_teams(&node, &p, org, account, body.teams, body.confirm).await
}

/// `account`'s rows in several teams of `org` as `p`: `POST
/// /orgs/{org}/members/{account}/teams`, and the consent page's
/// `setMemberTeams`.
pub(crate) async fn set_member_teams(
    node: &Node,
    p: &Principal,
    org: String,
    account: String,
    teams: Vec<crate::system::TeamRow>,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let actor = p.account()?;
    team_batch(teams.iter().map(|r| r.team.as_str()))?;
    let args = crate::system::team_members_args(&account, &teams);
    // Before the passkey step-up: a node that could not apply it refuses it anyway.
    let consent = org_consent(node, p, &org, "__set_team_members", &args, confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::SetTeamMembers {
            org,
            account,
            teams,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

/// Take `account` out of several teams of `org` at once, or leave them
/// (`account` = oneself; `SystemCmd::RemoveTeamMembers`), with one passkey
/// (412 first): each judged as `DELETE /orgs/{org}/teams/{team}/members/{account}`
/// would judge it, the rows below included, and none taken unless every one
/// may be.
async fn member_remove_teams(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, account)): Path<(String, String)>,
    Json(body): Json<TeamIdsBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    remove_member_teams(&node, &p, org, account, body.teams, body.confirm).await
}

/// Take `account` out of several teams of `org` as `p`: `DELETE
/// /orgs/{org}/members/{account}/teams`, and the consent page's
/// `removeMemberTeams`.
pub(crate) async fn remove_member_teams(
    node: &Node,
    p: &Principal,
    org: String,
    account: String,
    teams: Vec<String>,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let actor = p.account()?;
    team_batch(teams.iter().map(String::as_str))?;
    let args = crate::system::remove_team_members_args(&account, &teams);
    let method = "__remove_team_members";
    // Before the passkey step-up: a node that could not apply it refuses it anyway.
    let consent = org_consent(node, p, &org, method, &args, confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::RemoveTeamMembers {
            org,
            account,
            teams,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

/// A team as `account` may see it: its record, its members with their roles,
/// the teams below it they see, and its apps. `None` when they may not see it
/// (a restricted team they are not in looks like no team at all).
pub(super) fn team_view(
    s: &crate::system::SystemState,
    o: &crate::types::Org,
    team: &str,
    account: &str,
) -> Option<TeamView> {
    if !o.sees_team(account, team) {
        return None;
    }
    let t = o.teams.get(team)?;
    // Each member's row: `team_role` answers for every account in `members`.
    let members = t
        .members
        .keys()
        .filter_map(|a| {
            Some(TeamMemberView {
                account: a.clone(),
                role: o.team_role(a, team)?,
                capabilities: o.team_caps(a, team),
            })
        })
        .collect();
    let children = o
        .teams
        .values()
        .filter(|c| c.parent.as_deref() == Some(team) && o.sees_team(account, &c.team_id))
        .map(|c| c.team_id.clone())
        .collect();
    let apps = s
        .apps
        .records
        .values()
        .filter(|a| a.org == o.org_id && a.access.teams().iter().any(|t| t.as_str() == team))
        .map(|a| TeamAppView {
            app_id: a.app_id.clone(),
            name: a.name.clone(),
        })
        .collect();
    Some(TeamView {
        team_id: t.team_id.clone(),
        name: t.name.clone(),
        parent: t.parent.clone(),
        join: t.join,
        metadata: t.metadata.clone(),
        package: t.app_package().map(str::to_owned),
        default_capabilities: t.default_capabilities,
        members,
        children,
        apps,
        my_role: o.team_role(account, team),
        member: o.in_team(account, team),
    })
}

/// A team as `GET /orgs/{org}/teams/{team}` answers it (`#TeamView`).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TeamView {
    team_id: String,
    name: String,
    parent: Option<String>,
    join: TeamJoin,
    metadata: Value,
    package: Option<String>,
    default_capabilities: Option<u32>,
    members: Vec<TeamMemberView>,
    children: Vec<String>,
    apps: Vec<TeamAppView>,
    my_role: Option<crate::types::TeamRole>,
    member: bool,
}

/// A member's row in a [`TeamView`].
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct TeamMemberView {
    account: String,
    role: crate::types::TeamRole,
    capabilities: u32,
}

/// An app on the team, in a [`TeamView`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TeamAppView {
    app_id: String,
    name: String,
}

async fn team_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, team)): Path<(String, String)>,
) -> ApiResult<Json<TeamView>> {
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    let account = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let v = node
        .sys_with_org(&org, |s, o| {
            let o = o?;
            o.role(&account)?;
            // A package-bound session reads its package's teams only.
            if !p.reads_team(o, &team) {
                return None;
            }
            team_view(s, o, &team, &account)
        })
        .ok_or_else(|| ApiError::not_found("no such team"))?;
    Ok(Json(v))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TeamUpdateBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    join: Option<TeamJoin>,
    /// Present (even `null`) to move the team; `null` moves it to the top.
    #[serde(default, deserialize_with = "crate::types::present")]
    parent: Option<Option<String>>,
    #[serde(default)]
    metadata: Option<Value>,
}

async fn team_update(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, team)): Path<(String, String)>,
    Json(body): Json<TeamUpdateBody>,
) -> ApiResult {
    let p = person(&node, &headers).await?;
    // A package-bound session changes its package's channels, never its app
    // team (name, mark, openness) and never moves one out of its package.
    p.within_team(&node, &org, &team, OwnTeam::Below).await?;
    match body.parent.as_ref() {
        Some(Some(parent)) => {
            p.within_team(&node, &org, parent, OwnTeam::AppTeamOrBelow)
                .await?
        }
        Some(None) => p.unbound()?,
        None => {}
    }
    let actor = p.account()?;
    // An update that names nothing changes nothing: answered without a log entry, `404` to
    // whoever does not see the team, as a read is.
    if body.name.is_none()
        && body.join.is_none()
        && body.parent.is_none()
        && body.metadata.is_none()
    {
        crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
        let sees = node.sys(|s| {
            s.orgs
                .records
                .get(&org)
                .filter(|o| o.role(&actor).is_some() && o.teams.contains_key(&team))
                .is_some_and(|o| o.sees_team(&actor, &team))
        });
        if !sees {
            return Err(ApiError::not_found("no such team"));
        }
        return Ok(Json(json!({})));
    }
    let _ok = node
        .sys_write(&SystemCmd::UpdateTeam {
            org,
            team,
            name: body.name,
            join: body.join,
            parent: body.parent,
            metadata: body.metadata,
            actor,
        })
        .await?;
    Ok(Json(json!({})))
}

/// `DELETE /orgs/{org}/teams/{team}`'s body: whether the instances only the team admits
/// stay, and the passkey confirmation after the `412`.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TeamDeleteBody {
    /// Keep the instances only the team (and the teams below it) admit, without its grants:
    /// they keep their other grants (named members, guests, `anyone`, public links), or with
    /// none left only their owner reaches them. Absent or `false`: they are deleted with the
    /// team. Needs cluster version 1.0.0-rc.33 (`409 FEATURE_NOT_ACTIVE`).
    #[serde(default)]
    keep_apps: bool,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Delete a team with the teams below it and their apps (or, with `keepApps`, keeping those
/// apps without its grants). When there are apps, with the actor's passkey over them and what
/// happens to them (412 first, its details listing the `apps` and `keepApps`; the retry's
/// JSON body carries `confirm` and the same `keepApps`).
async fn team_delete(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, team)): Path<(String, String)>,
    body: Option<Json<TeamDeleteBody>>,
) -> ApiResult {
    let Json(body) = body.unwrap_or_default();
    let p = person(&node, &headers).await?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    p.within_team(&node, &org, &team, OwnTeam::BelowHoldingOwnApps)
        .await?;
    let actor = p.account()?;
    // Only someone who may delete it learns which apps go (as `DeleteTeam`
    // judges it again where it applies).
    let (sees, may_delete) = node.sys_with_org(&org, |_, o| {
        o.filter(|o| o.teams.contains_key(&team))
            .map_or((false, false), |o| {
                let may = o.manages_team(&actor, &team)
                    || o.may(&actor, None, crate::types::caps::DELETE_TEAM);
                (may || o.sees_team(&actor, &team), may)
            })
    });
    if !sees {
        return Err(ApiError::not_found("no such team"));
    }
    if !may_delete {
        return Err(ApiError::forbidden("not allowed to delete this team"));
    }
    let apps = node.sys_with_org(&org, |s, o| s.team_apps_at(o, &team));
    let keep_apps = body.keep_apps;
    let consent = if apps.is_empty() {
        Value::Null
    } else {
        let args = crate::system::delete_team_args(&team, &apps, keep_apps);
        org_consent(&node, &p, &org, "__delete_team", &args, body.confirm)
            .await
            .map_err(|e| match e.code.as_str() {
                "CONFIRM_REQUIRED" => with_detail(
                    with_detail(e, "apps", json!(apps)),
                    "keepApps",
                    json!(keep_apps),
                ),
                _ => e,
            })?
    };
    let v = node
        .sys_write(&SystemCmd::DeleteTeam {
            org,
            team,
            actor,
            consent,
            keep_apps,
        })
        .await?;
    Ok(Json(v))
}

/// `e` with `key` added to its details (an object, or made one).
pub(super) fn with_detail(mut e: ApiError, key: &str, value: Value) -> ApiError {
    if !e.details.is_object() {
        *e.details = json!({});
    }
    if let Some(d) = e.details.as_object_mut() {
        let _prev = d.insert(key.to_owned(), value);
    }
    e
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CapabilitiesBody {
    #[serde(default)]
    pub(crate) account: Option<String>,
    #[serde(default)]
    pub(crate) team: Option<String>,
    pub(crate) capabilities: u32,
    #[serde(default)]
    pub(crate) confirm: Option<ConfirmBody>,
}

/// A member's capabilities (`account`, organization-wide or in `team`), or,
/// without an account, the default: the organization's, or with `team` what
/// everyone in that team holds there on top of their own; approved with
/// the actor's passkey (412 first).
async fn org_capabilities(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<CapabilitiesBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    set_capabilities(&node, &p, org, body).await
}

/// A member's capabilities, or a default, in `org` as `p`: `POST
/// /orgs/{org}/capabilities`, and the consent page's `setCapabilities`.
pub(crate) async fn set_capabilities(
    node: &Node,
    p: &Principal,
    org: String,
    body: CapabilitiesBody,
) -> ApiResult {
    let actor = p.account()?;
    let cmd = match body.account {
        Some(account) => {
            let args = json!({
                "team": body.team, "account": account, "capabilities": body.capabilities,
            });
            let consent =
                org_consent(node, p, &org, "__set_capabilities", &args, body.confirm).await?;
            SystemCmd::SetCapabilities {
                org,
                team: body.team,
                account,
                capabilities: body.capabilities,
                actor,
                consent,
            }
        }
        None => {
            let args =
                crate::system::default_capabilities_args(body.team.as_deref(), body.capabilities);
            let method = "__set_default_capabilities";
            let consent = org_consent(node, p, &org, method, &args, body.confirm).await?;
            SystemCmd::SetDefaultCapabilities {
                org,
                team: body.team,
                capabilities: body.capabilities,
                actor,
                consent,
            }
        }
    };
    let _ok = node.sys_write(&cmd).await?;
    Ok(Json(json!({})))
}

/// Remove a team member, or leave a team; with the actor's passkey (412
/// first; the retry's JSON body carries `confirm`).
async fn team_remove_member(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, team, account)): Path<(String, String, String)>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = person(&node, &headers).await?;
    p.within_team(&node, &org, &team, OwnTeam::AppTeamOrBelow)
        .await?;
    let actor = p.account()?;
    let args = json!({ "team": team, "account": account });
    let confirm = body.and_then(|Json(b)| b.confirm);
    let consent = org_consent(&node, &p, &org, "__remove_team_member", &args, confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::RemoveTeamMember {
            org,
            team,
            account,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InviteBody {
    pub(crate) role: OrgRole,
    #[serde(default)]
    pub(crate) teams: Vec<String>,
    #[serde(default)]
    pub(crate) ttl_secs: Option<u64>,
    #[serde(default)]
    pub(crate) uses: Option<u32>,
    /// Whoever redeems it also gets every app added later (an admin's).
    #[serde(default)]
    pub(crate) all_apps: bool,
    /// The capability bits whoever joins gets as their own setting; the
    /// organization's default applies when absent. No more than the
    /// creator holds (an admin's: any).
    #[serde(default)]
    pub(crate) capabilities: Option<u32>,
    #[serde(default)]
    pub(crate) confirm: Option<ConfirmBody>,
}

/// Mint an invite: the actor's, approved with their passkey over the
/// invite's key and terms (412 first). The first request makes the token and
/// keeps it with the challenge; the log records only the token's public key
/// (`proof::invite_key`), so redeeming needs the token itself.
async fn invite_create(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<InviteBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    create_invite(&node, &p, org, body).await
}

/// Mint an invite as `p`: `POST /orgs/{org}/invites`, and the consent page's
/// `createInvite`, whose principal is the page's for the request's account.
pub(crate) async fn create_invite(
    node: &Node,
    p: &Principal,
    org: String,
    body: InviteBody,
) -> ApiResult {
    let actor = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let org_rec = node.org_of(&org);
    if body.all_apps && !node.sys(|s| s.is_org_admin(org_rec.as_ref(), &actor)) {
        return Err(ApiError::forbidden(crate::system::ONLY_ADMINS_ALL_APPS));
    }
    if let Some(bits) = body.capabilities {
        if !crate::types::Org::defined_caps(bits) {
            return Err(crate::node::unknown_capabilities());
        }
        let may = node.sys_org(&org, |s| {
            s.orgs
                .records
                .get(&org)
                .is_none_or(|o| o.may_grant(&actor, bits))
        });
        if !may {
            return Err(crate::node::cannot_grant_unheld());
        }
    }
    // An invite's life is bounded as the consent page bounds it: one that never
    // expires outlives every change to who may hand it out (security review).
    let ttl = body.ttl_secs.unwrap_or(7 * 24 * 3600);
    if ttl == 0 || ttl > crate::consent_page::MAX_INVITE_TTL {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("ttlSecs is 1 to {}", crate::consent_page::MAX_INVITE_TTL),
        ));
    }
    let token = format!("inv_{}", b64url(&random::<24>()));
    let now = command_time(node);
    let invite = Invite {
        org: org.clone(),
        role: body.role,
        teams: body.teams,
        expires_at: now + ttl,
        uses_left: body.uses.unwrap_or(1).max(1),
        created_by: actor.clone(),
        created_at: now,
        all_apps: body.all_apps,
        capabilities: body.capabilities,
    };
    let args = crate::system::invite_args(&crate::proof::invite_key(&token), &invite);
    let c = consent_minted(
        node,
        p,
        &format!("org:{org}"),
        "__create_invite",
        &args,
        Some(json!(token)),
        body.confirm,
    )
    .await?;
    // The retry records the invite the approval names, minted by the first
    // request; its terms must be the ones this request asks for.
    let token = c
        .carry
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ApiError::bad_request("WRONG_CHALLENGE", "not an invite approval"))?;
    let invite_key = crate::proof::invite_key(&token);
    let invite = Invite {
        expires_at: c
            .args
            .get("expiresAt")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
        ..invite
    };
    if crate::system::invite_args(&invite_key, &invite) != c.args {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "the approval was for a different call",
        ));
    }
    // Under the cutover the invite lives in its organization's tenant group
    // (`CreateInvite` routes there by scope). Record the invite_key -> org entry
    // in the root routing directory first, so the redeem path can find the
    // invite's tenant from the token alone; the directory carries no authority
    // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    let _ok = node
        .sys_write(&SystemCmd::BindInvite {
            invite_key: invite_key.clone(),
            org: org.clone(),
        })
        .await?;
    let _ok = node
        .sys_write(&SystemCmd::CreateInvite {
            invite_key,
            invite,
            actor,
            consent: c.consent,
        })
        .await?;
    Ok(Json(json!(InviteMade { token })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct OrgSettingsBody {
    #[serde(flatten)]
    settings: crate::system::OrgSettings,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Change the organization's settings (`allowGuests`, `allowPublicLinks`, `allowEmbedding`): its
/// owner or an admin, with a passkey over `org:<org> / __set_org_settings / settings` (`412`
/// first). `404` to anyone outside it, `403` to a member below admin, `400` for no setting,
/// `409 FEATURE_NOT_ACTIVE` for `allowEmbedding` below the cluster version that brings it.
async fn org_settings(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<OrgSettingsBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let org_rec = node.org_of(&org);
    let (member, admin) = node.sys(|s| {
        (
            org_rec.as_ref().and_then(|o| o.role(&actor)).is_some(),
            s.is_org_admin(org_rec.as_ref(), &actor),
        )
    });
    if !member {
        return Err(ApiError::not_found("no such organization"));
    }
    if !admin {
        return Err(ApiError::forbidden(
            "only the organization's owner or an admin changes its settings",
        ));
    }
    if body.settings.is_empty() {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "name a setting to change",
        ));
    }
    // Before the passkey step-up: `allowEmbedding` is a field an older node cannot decode.
    let cmd_features = SystemCmd::SetOrgSettings {
        org: org.clone(),
        settings: body.settings.clone(),
        actor: actor.clone(),
        consent: Value::Null,
    }
    .features();
    node.require_features(&cmd_features).await?;
    let args = serde_json::to_value(&body.settings).unwrap_or_default();
    let consent = org_consent(&node, &p, &org, "__set_org_settings", &args, body.confirm).await?;
    Ok(Json(
        node.sys_write(&SystemCmd::SetOrgSettings {
            org,
            settings: body.settings,
            actor,
            consent,
        })
        .await?,
    ))
}

/// Redeem an invite for the signed-in account. This node, holding the token,
/// signs the redemption with the token's key; no passkey prompt. One that
/// changes nothing for the account (already a member, at the invite's role or
/// above, in every team it names) spends no use.
async fn invite_redeem(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> ApiResult {
    let account = holder(&node, &headers).await?.account()?;
    redeem_invite(&node, account, &token).await
}

/// Redeem invite `token` for `account`: `POST /invites/{token}/redeem`, and
/// the consent page's `acceptInvite` once the person approved it there.
pub(crate) async fn redeem_invite(node: &Node, account: String, token: &str) -> ApiResult {
    let now = command_time(node);
    // An instance invite makes the account a guest of that instance, never a member.
    let key = crate::proof::invite_key(token);
    if node.sys(|s| s.apps.app_invites.contains_key(&key)) {
        let v = node
            .sys_write(&SystemCmd::RedeemAppInvite {
                signature: crate::proof::sign_invite_redeem(token, &account, now),
                invite_key: key,
                account,
                now,
            })
            .await?;
        return Ok(Json(v));
    }
    let invite_key = crate::proof::invite_key(token);
    // Under the cutover the invite and the membership both live in the
    // organization's tenant group. Resolve the org from the root routing
    // directory so the command routes there, and carry the redeemer's account
    // identity from the root account directory so the tenant can register the
    // new member from the entry alone (they are not yet a seeded member). The
    // redemption stays authorized by the bearer token, re-checked on the tenant
    // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    // The invite's `BindInvite` may have committed through another node: read
    // the directory at a read index, or the redemption finds no org and routes
    // to root, where the invite is not.
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let (org, redeemer) = node.sys(|s| {
        (
            s.orgs.invite_org.get(&invite_key).cloned(),
            s.accounts.records.get(&account).map(Box::new),
        )
    });
    let bound = org.clone().map(|o| (invite_key.clone(), o));
    let v = node
        .sys_write(&SystemCmd::RedeemInvite {
            invite_key,
            signature: crate::proof::sign_invite_redeem(token, &account, now),
            account,
            now,
            org,
            redeemer,
        })
        .await?;
    if let Some((key, org)) = bound {
        node.unbind_after_request(&key, &org).await;
    }
    Ok(Json(v))
}

/// An organization invite as its list shows it: its key and terms, never a
/// token (the log never had one).
fn invite_json(key: &str, inv: &Invite, now: u64) -> InviteView {
    InviteView {
        invite_key: key.to_owned(),
        role: inv.role,
        teams: inv.teams.clone(),
        uses_left: inv.uses_left,
        expires_at: inv.expires_at,
        expired: inv.expires_at <= now,
        created_by: (!inv.created_by.is_empty()).then(|| inv.created_by.clone()),
        created_at: (inv.created_at != 0).then_some(inv.created_at),
        all_apps: inv.all_apps,
    }
}

/// The organization's pending invites the caller may see and revoke
/// (`SystemState::sees_invite`): every one for an admin, those naming only
/// teams they manage for a team's manager, and their own; `404` to anyone
/// outside the organization.
async fn invite_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<InviteList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    let account = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let now = command_time(&node);
    let org_rec = node.org_of(&org);
    // A package-bound session or a package key reads an organization of its package
    // only, and there only the invites naming its package's teams alone.
    let reads = node.sys(|s| org_rec.as_ref().is_some_and(|o| p.reads_org(s, o)));
    let names_own_teams = |o: &crate::types::Org, i: &Invite| {
        p.only_package().is_none()
            || (!i.teams.is_empty() && i.teams.iter().all(|t| p.reads_team(o, t)))
    };
    // The invite records live in the organization's tenant group (written there
    // by `CreateInvite`), so list them from that shard; the membership check uses
    // the org record read from the same shard
    // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    let v = node
        .sys_org(&org, |s| {
            let o = org_rec.as_ref().filter(|_| reads)?;
            o.role(&account)?;
            let invites = s
                .orgs
                .invites
                .iter()
                .filter(|(_, i)| {
                    i.org == org && s.sees_invite(i, &account, Some(o)) && names_own_teams(o, i)
                })
                .map(|(k, i)| invite_json(k, i, now));
            let (items, next) =
                crate::report::page_of(invites, after.as_deref(), limit, |i| i.invite_key.clone());
            Some(InviteList { items, next })
        })
        .ok_or_else(|| ApiError::not_found("no such organization"))?;
    Ok(Json(v))
}

/// Withdraw an invite (its key, from [`invite_list`]): whoever may see it,
/// with their passkey (412 first; the retry's JSON body carries `confirm`).
async fn invite_revoke(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((org, key)): Path<(String, String)>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    revoke_invite(&node, &p, org, key, body.and_then(|Json(b)| b.confirm)).await
}

/// Withdraw invite `key` of `org` as `p`: `DELETE /orgs/{org}/invites/{key}`,
/// and the consent page's `revokeInvite`.
pub(crate) async fn revoke_invite(
    node: &Node,
    p: &Principal,
    org: String,
    key: String,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let actor = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let org_rec = node.org_of(&org);
    let visible = node.sys_org(&org, |s| {
        s.orgs
            .invites
            .get(&key)
            .is_some_and(|i| i.org == org && s.sees_invite(i, &actor, org_rec.as_ref()))
    });
    if !visible {
        return Err(ApiError::not_found(crate::system::INVITE_GONE));
    }
    let args = json!({ "inviteKey": key });
    let consent = org_consent(node, p, &org, "__revoke_invite", &args, confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::RevokeInvite {
            org: org.clone(),
            invite_key: key.clone(),
            actor,
            consent,
        })
        .await?;
    node.unbind_after_request(&key, &org).await;
    Ok(Json(json!({})))
}

/// The organization's app teams (one per package) and its mode, for any
/// member: each team's package, id, name, whether it is open, how many people
/// are in it, and whether the caller is in it or manages it. A guest sees
/// only the app teams they are in. Names only: a team's people are read
/// where the caller sees them (`GET /orgs/{org}/teams/{team}`).
async fn app_team_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<AppTeamList>> {
    let (limit, after) = (q.limit()?, q.after()?);
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    let account = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let v = node
        .sys(|s| {
            let o = s.orgs.records.get(&org)?;
            let role = o.role(&account)?;
            // A package-bound session or a package key reads its own package's app team only.
            if !p.reads_org(s, o) {
                return None;
            }
            let teams = o
                .teams
                .values()
                .filter_map(|t| Some((t.app_package()?, t)))
                .filter(|(package, _)| p.only_package().is_none_or(|b| b == *package))
                .filter(|(_, t)| role >= OrgRole::Member || o.in_team(&account, &t.team_id));
            let (page, next) =
                crate::report::page_of(teams, after.as_deref(), limit, |(_, t)| t.team_id.clone());
            let items = page
                .into_iter()
                .map(|(package, t)| {
                    let count = o
                        .members
                        .keys()
                        .filter(|m| o.in_team(m, &t.team_id))
                        .count();
                    AppTeamRow {
                        package: package.to_owned(),
                        team_id: t.team_id.clone(),
                        name: t.name.clone(),
                        join: t.join,
                        member_count: count,
                        default_capabilities: t.default_capabilities,
                        member: o.in_team(&account, &t.team_id),
                        manages: o.manages_team(&account, &t.team_id),
                    }
                })
                .collect();
            Some(AppTeamList {
                mode: o.mode(),
                items,
                next,
            })
        })
        .ok_or_else(|| ApiError::not_found("no such organization"))?;
    Ok(Json(v))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ScopeAppsBody {
    /// The packages to give app teams (absent: every package with an
    /// organization-access instance here).
    #[serde(default)]
    apps: Option<Vec<crate::system::ScopeApp>>,
    /// Close every app team (absent: when the organization then holds two
    /// or more).
    #[serde(default)]
    shared: Option<bool>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Give apps their own access lists in one step (`SystemCmd::ScopeApps`):
/// an admin's, with their passkey (412 first). Answers each package's team,
/// whether it was made, the instances moved and the rows added, and the
/// organization's mode after.
async fn app_teams_scope(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<ScopeAppsBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    scope_apps(&node, &p, org, body.apps, body.shared, body.confirm).await
}

/// Give `apps` their app teams in `org` as `p`: `POST /orgs/{org}/app-teams`, and the
/// consent page's `addApps`.
pub(crate) async fn scope_apps(
    node: &Node,
    p: &Principal,
    org: String,
    apps: Option<Vec<crate::system::ScopeApp>>,
    shared: Option<bool>,
    confirm: Option<ConfirmBody>,
) -> ApiResult {
    let actor = p.account()?;
    if apps
        .as_ref()
        .is_some_and(|a| a.len() > crate::system::MAX_SCOPE_PACKAGES)
    {
        return Err(ApiError::bad_request(
            "TOO_MANY_PACKAGES",
            "too many packages in one step",
        ));
    }
    // Before the passkey, as apply answers it: a package the actor may not use is missing.
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let unusable = node.sys(|s| {
        apps.iter()
            .flatten()
            .any(|a| s.package_used(&a.package, &actor, false).is_none())
    });
    if unusable {
        return Err(crate::node::rejected("no such package"));
    }
    let args = crate::system::scope_apps_args(apps.as_deref(), shared);
    let consent = org_consent(node, p, &org, "__scope_apps", &args, confirm).await?;
    Ok(Json(
        node.sys_write(&SystemCmd::ScopeApps {
            org,
            apps,
            shared,
            nonce: b64url(&random::<16>()),
            actor,
            consent,
        })
        .await?,
    ))
}

/// What today's runs of the apps an organization is the developer of used: fuel and
/// writes, summed over the component apps billed to it as their
/// developer (`usage::developer`: instances of its deployments, and its own apps made
/// from a release), on the UTC day of the node's app time, with the quotas; for its
/// admins and owner only, judged on fresh system state like `GET /orgs/{org}`. One
/// who is not a member learns nothing of it (404); a member below admin gets 403.
async fn org_usage(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult<Json<OrgUsage>> {
    let p = signed_in(&node, &headers).await?;
    p.beyond_instance(&node)?;
    let account = p.account()?;
    crate::node::require_caught_up(node.org_fresh_from(None, &org).await)?;
    let (role, apps, quotas) = node.sys_with_org(&org, |s, o| {
        (
            o.filter(|o| p.reads_org(s, o))
                .and_then(|o| o.role(&account)),
            s.apps
                .records
                .values()
                .filter(|a| crate::usage::Billed::of(s, a).developer == org)
                .count(),
            s.fleet.quotas.clone(),
        )
    });
    match role {
        None => return Err(ApiError::not_found("no such organization")),
        Some(r) if r < OrgRole::Admin => {
            return Err(ApiError::forbidden(
                "only the organization's admins read its usage",
            ))
        }
        Some(_) => {}
    }
    let today = node.developer_usage_today(&org).await;
    Ok(Json(OrgUsage {
        apps,
        developer_fuel_today: today.fuel.to_string(),
        developer_writes_today: today.writes.to_string(),
        quotas,
    }))
}

/// An organization's apps, what they run and who upgraded them, the
/// releases it approved and those the cluster's nodes run: for any of its
/// members; `404` to anyone else, as `GET /orgs/{org}`.
async fn org_apps(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let p = signed_in(&node, &headers).await?;
    p.beyond_methods()?;
    p.within_org(&org)?;
    let account = p.account()?;
    let (limit, after) = (q.limit()?, q.after()?);
    crate::node::require_caught_up(node.org_fresh_from(p.sys_index, &org).await)?;
    let member = node.sys_org(&org, |s| {
        s.orgs
            .records
            .get(&org)
            .is_some_and(|o| o.role(&account).is_some())
    });
    if !member {
        return Err(ApiError::not_found("no such organization"));
    }
    Ok(Json(json!(
        scope_report(&node, &p, &account, Some(&org), after.as_deref(), limit).await
    )))
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/orgs", post(org_create))
        .route("/orgs/{org}", get(org_get).delete(org_delete))
        .route("/orgs/{org}/name", post(org_rename))
        .route("/orgs/{org}/metadata", post(org_metadata))
        .route("/orgs/{org}/usage", get(org_usage))
        .route(
            "/orgs/{org}/members/{account}/metadata",
            post(member_metadata),
        )
        .route("/orgs/{org}/members", get(org_members).post(org_set_member))
        .route("/orgs/{org}/members/{account}", delete(org_remove_member))
        .route(
            "/orgs/{org}/members/{account}/teams",
            post(member_set_teams).delete(member_remove_teams),
        )
        .route("/orgs/{org}/teams", post(team_create))
        .route(
            "/orgs/{org}/teams/{team}",
            get(team_get).post(team_update).delete(team_delete),
        )
        .route("/orgs/{org}/capabilities", post(org_capabilities))
        .route("/orgs/{org}/all-apps", post(org_all_apps))
        .route("/orgs/{org}/apps", get(org_apps))
        .route("/orgs/{org}/teams/{team}/members", post(team_set_member))
        .route(
            "/orgs/{org}/teams/{team}/members/{account}",
            delete(team_remove_member),
        )
        .route("/orgs/{org}/invites", post(invite_create).get(invite_list))
        .route("/orgs/{org}/invites/{key}", delete(invite_revoke))
        .route(
            "/orgs/{org}/app-teams",
            get(app_team_list).post(app_teams_scope),
        )
        .route("/invites/{token}/redeem", post(invite_redeem))
        .route("/orgs/{org}/settings", post(org_settings))
}

/// The typed answers write the bytes the `json!` they replaced wrote: each
/// test keeps the replaced expression and compares the serialized text, key order included.
#[cfg(test)]
mod answer_tests {
    use serde::Serialize;
    use serde_json::{json, Value};

    use super::*;

    fn same<T: Serialize>(typed: &T, before: &Value) {
        assert_eq!(
            serde_json::to_string(typed).expect("serializes"),
            serde_json::to_string(before).expect("serializes")
        );
    }

    #[test]
    fn an_invite_answers_as_before() {
        let with: Invite = serde_json::from_value(json!({
            "org": "o1", "role": "member", "teams": ["t1"], "expiresAt": 100, "usesLeft": 2,
            "createdBy": "alice", "createdAt": 7, "allApps": true
        }))
        .expect("an invite");
        let without: Invite = serde_json::from_value(json!({
            "org": "o1", "role": "admin", "teams": [], "expiresAt": 5, "usesLeft": 1
        }))
        .expect("an invite");
        for (inv, now) in [(&with, 99), (&without, 10)] {
            let key = "k";
            let before = json!({
                "inviteKey": key,
                "role": inv.role,
                "teams": inv.teams,
                "usesLeft": inv.uses_left,
                "expiresAt": inv.expires_at,
                "expired": inv.expires_at <= now,
                "createdBy": (!inv.created_by.is_empty()).then_some(&inv.created_by),
                "createdAt": (inv.created_at != 0).then_some(inv.created_at),
                "allApps": inv.all_apps,
            });
            same(&invite_json(key, inv, now), &before);
            same(
                &InviteList {
                    items: vec![invite_json(key, inv, now)],
                    next: None,
                },
                &json!({ "items": [before], "next": null }),
            );
        }
        same(
            &InviteMade {
                token: "inv_t".to_owned(),
            },
            &json!({ "token": "inv_t" }),
        );
    }

    #[test]
    fn members_usage_and_app_teams_answer_as_before() {
        for (passkeys, shown, name, day) in [
            (2_usize, json!(2), Some("Al"), Some("2026-11-24")),
            (5, json!("3+"), None, None),
        ] {
            let typed = MemberSecurityList {
                org_id: "o1".to_owned(),
                items: vec![MemberSecurity {
                    account: "alice".to_owned(),
                    name: name.map(str::to_owned),
                    role: OrgRole::Admin,
                    teams: vec!["t1".to_owned()],
                    passkeys: if passkeys >= PASSKEYS_COUNTED {
                        PasskeyCount::AtLeast(format!("{PASSKEYS_COUNTED}+"))
                    } else {
                        PasskeyCount::Exactly(passkeys)
                    },
                    recovery_code: true,
                    last_active_day: day.map(str::to_owned),
                    sessions: 3,
                }],
                next: None,
            };
            let member = json!({
                "account": "alice",
                "name": name,
                "role": OrgRole::Admin,
                "teams": ["t1"],
                "passkeys": shown,
                "recoveryCode": true,
                "lastActiveDay": day,
                "sessions": 3,
            });
            same(
                &typed,
                &json!({ "orgId": "o1", "items": [member], "next": null }),
            );
        }
        let quotas = crate::system::Quotas::default();
        same(
            &OrgUsage {
                apps: 4,
                developer_fuel_today: 18_446_744_073_709_551_615_u64.to_string(),
                developer_writes_today: 0_u64.to_string(),
                quotas: quotas.clone(),
            },
            &json!({
                "apps": 4,
                "developerFuelToday": 18_446_744_073_709_551_615_u64.to_string(),
                "developerWritesToday": 0_u64.to_string(),
                "quotas": quotas.to_api_json(),
            }),
        );
        for caps in [Some(3), None] {
            same(
                &AppTeamList {
                    mode: crate::types::OrgMode::Shared,
                    items: vec![AppTeamRow {
                        package: "p1".to_owned(),
                        team_id: "t1".to_owned(),
                        name: "P1".to_owned(),
                        join: TeamJoin::Invite,
                        member_count: 2,
                        default_capabilities: caps,
                        member: true,
                        manages: false,
                    }],
                    next: None,
                },
                &json!({ "mode": crate::types::OrgMode::Shared, "items": [json!({
                    "package": "p1",
                    "teamId": "t1",
                    "name": "P1",
                    "join": TeamJoin::Invite,
                    "memberCount": 2,
                    "defaultCapabilities": caps,
                    "member": true,
                    "manages": false,
                })], "next": null }),
            );
        }
    }
}

#[cfg(test)]
mod page_tests {
    use serde_json::json;

    use super::*;

    /// Also where the organization was seeded from root's copy, note included.
    #[test]
    fn an_org_is_shown_without_the_moves_on_their_way() {
        let o: crate::types::Org = serde_json::from_value(json!({
            "orgId": "o", "name": "Acme", "members": {}, "teams": {}, "arriving": { "n": "app" },
        }))
        .unwrap();
        assert_eq!(o.arriving.len(), 1);
        assert_eq!(shown(&o).get("arriving"), None);
        assert_eq!(shown(&o)["name"], "Acme");
    }

    #[test]
    fn every_page_of_an_org_keeps_the_callers_own_row_and_walks_the_others_once() {
        let mut members = serde_json::Map::new();
        let mut capabilities = serde_json::Map::new();
        for i in 0..250 {
            let _a = members.insert(format!("m{i:03}"), json!("member"));
        }
        let _a = members.insert("zz-admin".into(), json!("admin"));
        let _a = capabilities.insert("zz-admin".into(), json!(7));
        let _a = capabilities.insert("m000".into(), json!(1));
        let o: crate::types::Org = serde_json::from_value(json!({
            "orgId": "o", "name": "Acme", "members": members, "teams": {},
            "capabilities": capabilities,
        }))
        .unwrap();
        let (mut seen, mut after) = (Vec::new(), None);
        loop {
            let mut v = serde_json::to_value(&o).unwrap();
            let next = page_members(&mut v, &o, "zz-admin", after.as_deref(), 100);
            assert_eq!(v["members"]["zz-admin"], "admin", "its own role: {after:?}");
            assert_eq!(v["capabilities"]["zz-admin"], 7, "its own capabilities");
            seen.extend(
                v["members"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .filter(|m| *m != "zz-admin")
                    .cloned(),
            );
            match next {
                Some(c) => after = Some(crate::report::key_of(&c).unwrap()),
                None => break,
            }
        }
        let mut want: Vec<String> = (0..250).map(|i| format!("m{i:03}")).collect();
        want.sort();
        seen.sort();
        assert_eq!(seen, want, "each other member once");
    }
}
