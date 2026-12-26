//! Joint accounts: making one, accepting it, and acting as one
//! ([Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)).
//!
//! A route a joint account may act on takes `jointAccount`, and its handler goes on as that
//! account ([`as_joint`]). Each member makes the same request: it is judged each time as if the
//! account made it, [`approvals`] records the member's own passkey approval of exactly that
//! request, and the request of the member who completes them goes through. A member may instead
//! approve an action that waits ([`joint_approve`]).

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers read `api.rs`'s items, as every area's do"
)]
use super::*;
use crate::proof::Statement;
use crate::system::cluster_version::Feature;
use crate::system::joint::{
    accept_args, approve_args, create_args, withdraw_args, JOINT_ACTION_TTL_SECS,
    NOTHING_TO_WITHDRAW,
};
use crate::types::{JointAction, JointConsent, JointRule, OrgRole};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct JointAccountBody {
    name: String,
    /// Every member, the caller among them.
    members: BTreeSet<String>,
    /// How many of them approve an action; all when absent.
    #[serde(default)]
    threshold: Option<u32>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct JointApproveBody {
    /// The waiting action's `id` ([`JointActionView`]).
    action: String,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// How far an action's approvals are.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct JointApprovals {
    approved_by: BTreeSet<String>,
    needed: usize,
    expires_at: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct JointWithdrawBody {
    /// The waiting action's `id` ([`JointActionView`]).
    action: String,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct JointAccountMade {
    account_id: String,
}

#[derive(Serialize, Deserialize)]
pub(super) struct JointAccounts {
    items: Vec<JointAccountView>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct JointAccountView {
    account_id: String,
    name: String,
    threshold: u32,
    members: Vec<JointMember>,
    actions: Vec<JointActionView>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct JointMember {
    account_id: String,
    name: String,
    accepted: bool,
}

/// An action members are approving: what the account would do, and who approved it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct JointActionView {
    /// Names it in `POST /joint-accounts/{account}/approve` and `/withdraw`.
    id: String,
    subject: String,
    method: String,
    args: Value,
    /// The release an upgrade moves the app to, which its members approve by name.
    release: Option<crate::system::PackageRef>,
    expires_at: u64,
    approved_by: BTreeSet<String>,
}

fn no_such_joint() -> ApiError {
    ApiError::not_found("no such joint account")
}

/// Make a joint account: one of its members, with their passkey (412 first).
async fn joint_create(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<JointAccountBody>,
) -> ApiResult<Json<JointAccountMade>> {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    node.require_features(&[Feature::JointAccounts]).await?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    // Before the passkey is asked for; `CreateJointAccount` is refused too.
    if !node.sys(SystemState::joint_accounts_allowed) {
        return Err(crate::node::rejected(crate::system::JOINT_ACCOUNTS_OFF));
    }
    let count = u32::try_from(body.members.len()).unwrap_or(u32::MAX);
    let threshold = body.threshold.unwrap_or(count);
    let args = |salt: &str| create_args(salt, &body.name, &body.members, threshold);
    let rule = |salt: String| JointRule {
        members: body.members.iter().map(|m| (m.clone(), false)).collect(),
        threshold,
        salt,
    };
    // An id that starts with `-` reads as a flag on a command line, as `typed_id` says.
    let salt = || loop {
        let salt = b64url(&random::<32>());
        if !rule(salt.clone()).id().starts_with('-') {
            return salt;
        }
    };
    let c = consent_minted(
        &node,
        &p,
        &format!("account:{actor}"),
        "__create_joint_account",
        &args(&salt()),
        None,
        body.confirm,
    )
    .await?;
    let salt = c.args["salt"]
        .as_str()
        .filter(|salt| args(salt) == c.args)
        .ok_or_else(another_call)?
        .to_owned();
    let account = rule(salt.clone()).id();
    let _ok = node
        .sys_write(&SystemCmd::CreateJointAccount {
            account: account.clone(),
            salt,
            name: body.name,
            members: body.members,
            threshold,
            actor,
            at: command_time(&node),
            consent: c.consent,
        })
        .await?;
    Ok(Json(JointAccountMade {
        account_id: account,
    }))
}

/// Accept a joint account the caller is a member of, with their passkey (412 first).
async fn joint_accept(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(account): Path<String>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let confirm = body.and_then(|Json(b)| b.confirm);
    accept_joint_as(&node, &p, account, confirm).await.map(Json)
}

/// [`joint_accept`] by `p`: the route's caller, or the account page's.
pub(crate) async fn accept_joint_as(
    node: &Node,
    p: &Principal,
    account: String,
    confirm: Option<ConfirmBody>,
) -> Result<Value, ApiError> {
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let args = node
        .sys(|s| {
            let record = s.accounts.records.get(&account)?;
            let rule = record.joint.filter(|r| r.members.contains_key(&actor))?;
            Some(accept_args(&record.name, &rule))
        })
        .ok_or_else(no_such_joint)?;
    let consent = consent(
        node,
        p,
        &format!("account:{account}"),
        "__accept_joint_account",
        &args,
        confirm,
    )
    .await?;
    let _ok = node
        .sys_write(&SystemCmd::AcceptJointAccount {
            account,
            actor,
            consent,
        })
        .await?;
    Ok(json!({}))
}

/// Approve an action that waits, as a member of its joint account. It is carried out by the
/// request that proposed it, sent once more.
async fn joint_approve(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(account): Path<String>,
    Json(body): Json<JointApproveBody>,
) -> ApiResult<Json<JointApprovals>> {
    let p = holder(&node, &headers).await?;
    approve_as(&node, p, &account, body).await.map(Json)
}

/// [`joint_approve`] by `p`: the route's caller, or the account page's.
pub(super) async fn approve_as(
    node: &Node,
    p: Principal,
    account: &str,
    body: JointApproveBody,
) -> ApiResult<JointApprovals> {
    let p = as_joint(node, p, Some(account))?;
    let member = p.joint_member.clone().ok_or_else(no_such_joint)?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let rule = rule_for(node, account, &member).ok_or_else(no_such_joint)?;
    let gone = || ApiError::not_found("no such action waits: it was done, or it expired");
    let asked = node
        .sys(|s| {
            let book = s.accounts.joint.get(account)?;
            let named = |a: &&JointAction| a.used().is_ok_and(|id| id == body.action);
            let action = book.actions.iter().find(named)?;
            Some(action.statement.clone())
        })
        .ok_or_else(gone)?;
    let before = waiting(node, account, &rule, &asked).ok_or_else(gone)?;
    let counts =
        before.approved_by.len() >= rule.threshold as usize || before.approved_by.contains(&member);
    if !counts {
        record(node, &p, &member, &asked, Some(before), body.confirm).await?;
    }
    let now = waiting(node, account, &rule, &asked).ok_or_else(gone)?;
    Ok(JointApprovals {
        needed: more(rule.threshold, &now.approved_by),
        approved_by: now.approved_by,
        expires_at: now.action.expires_at,
    })
}

/// Take back the caller's own approval of an action, with their passkey (412 first).
async fn joint_withdraw(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(account): Path<String>,
    Json(body): Json<JointWithdrawBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let _rule = rule_for(&node, &account, &actor).ok_or_else(no_such_joint)?;
    let action = node
        .sys(|s| {
            let book = s.accounts.joint.get(&account)?;
            let named = |a: &&JointAction| a.used().is_ok_and(|id| id == body.action);
            let action = book.actions.iter().find(named)?;
            Some(action.statement.clone())
        })
        .ok_or_else(|| crate::node::rejected(NOTHING_TO_WITHDRAW))?;
    let consent = consent(
        &node,
        &p,
        &format!("account:{account}"),
        "__withdraw_joint_approval",
        &withdraw_args(&action),
        body.confirm,
    )
    .await?;
    let _ok = node
        .sys_write(&SystemCmd::WithdrawJointApproval {
            account,
            action,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

/// The joint accounts the caller is a member of, with the actions waiting on their members.
async fn joint_list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
) -> ApiResult<Json<JointAccounts>> {
    let p = holder(&node, &headers).await?;
    let me = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    Ok(Json(JointAccounts {
        items: listed(&node, &me),
    }))
}

/// The joint accounts `me` is a member of, with the actions that wait. Done ones stay on root's
/// list until the next approval, and are left out.
pub(super) fn listed(node: &Node, me: &str) -> Vec<JointAccountView> {
    let now = command_time(node);
    let waiting: BTreeSet<String> = node
        .sys(|s| {
            let mine = |id: &String| {
                let rule = s.accounts.records.get(id).and_then(|a| a.joint);
                rule.is_some_and(|r| r.members.contains_key(me))
            };
            let books = s.accounts.joint.iter().filter(|(id, _)| mine(id));
            let actions = books.flat_map(|(_, book)| &book.actions);
            let live = actions.filter(|a| a.expires_at > now).cloned();
            live.collect::<Vec<_>>()
        })
        .into_iter()
        .filter_map(|a| Some((a.used().ok()?, a.statement.subject)))
        .filter(|(used, app)| !done(node, app, used))
        .map(|(used, _)| used)
        .collect();
    node.sys(|s| {
        s.accounts
            .joint
            .iter()
            .filter_map(|(id, book)| {
                let record = s.accounts.records.get(id)?;
                let rule = record.joint.filter(|r| r.members.contains_key(me))?;
                let actions = book
                    .actions
                    .iter()
                    .filter(|a| a.used().is_ok_and(|used| waiting.contains(&used)))
                    .map(|a| JointActionView {
                        // A hash of the whole action: an id never comes to mean another one.
                        id: a.used().unwrap_or_default(),
                        release: a
                            .statement
                            .args()
                            .get("release")
                            .and_then(|r| serde_json::from_value(r.clone()).ok())
                            .unwrap_or_default(),
                        subject: a.statement.subject.clone(),
                        method: a.statement.method.clone(),
                        args: a.statement.args(),
                        expires_at: a.expires_at,
                        approved_by: s.joint_approvers(id, &rule, a),
                    })
                    .collect();
                Some(JointAccountView {
                    account_id: id.clone(),
                    name: record.name,
                    threshold: rule.threshold,
                    members: rule
                        .members
                        .iter()
                        .map(|(m, accepted)| JointMember {
                            account_id: m.clone(),
                            name: s
                                .accounts
                                .records
                                .get(m)
                                .map(|a| a.name)
                                .unwrap_or_default(),
                            accepted: *accepted,
                        })
                        .collect(),
                    actions,
                })
            })
            .collect()
    })
}

/// Whether the action on `app` that `used` marks was carried out: its organization's group marks
/// it, root's list does not.
fn done(node: &Node, app: &str, used: &str) -> bool {
    let org = node.sys(|s| s.apps.records.get(app).map(|a| a.org.clone()));
    org.and_then(|o| node.hosted_tenant_copy(&o)).map_or_else(
        || node.sys(|s| s.used_proofs.contains_key(used)),
        |g| g.read_local(|m, _| m.state.used_proofs.contains_key(used)),
    )
}

/// `p` acting for joint account `account`, which it is a member of; `p` itself when none is
/// named. Only the handlers of what a joint account may do call this: anywhere else the
/// principal would act as the account with no member's approval.
pub(super) fn as_joint(
    node: &Node,
    p: Principal,
    account: Option<&str>,
) -> Result<Principal, ApiError> {
    let Some(account) = account else {
        return Ok(p);
    };
    // A key would carry out, unattended, what its holder approved with a passkey.
    if p.api_key.is_some() {
        return Err(ApiError::forbidden(
            "a member acts for a joint account signed in with a passkey",
        ));
    }
    let member = p.account()?;
    let _rule = rule_for(node, account, &member).ok_or_else(no_such_joint)?;
    Ok(Principal {
        caller: Caller::Account {
            account: account.to_owned(),
        },
        joint_member: Some(member),
        ..p
    })
}

fn rule_for(node: &Node, account: &str, member: &str) -> Option<JointRule> {
    node.sys(|s| s.accounts.records.get(account)?.joint)
        .filter(|r| r.members.contains_key(member))
}

fn another_call() -> ApiError {
    ApiError::bad_request("WRONG_CHALLENGE", "the approval was for a different call")
}

/// An action that waits, and who approved it with a passkey they still hold.
struct Waiting {
    action: JointAction,
    approved_by: BTreeSet<String>,
}

impl Waiting {
    fn needs(&self, rule: &JointRule) -> ApiError {
        needed(rule.threshold, &self.approved_by, self.action.expires_at)
    }
}

/// The consent joint account `p` does `method` on app `app` with: its members' approvals, once
/// there are enough. Before that, `member`'s own approval is asked for (412) and recorded, and
/// the answer is `409 JOINT_APPROVALS_NEEDED`.
pub(super) async fn approvals(
    node: &Node,
    p: &Principal,
    member: &str,
    (app, method, args): (&str, &str, &Value),
    confirm: Option<ConfirmBody>,
) -> Result<Value, ApiError> {
    let account = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let rule = rule_for(node, &account, member).ok_or_else(no_such_joint)?;
    if !rule.accepted() {
        return Err(crate::node::rejected(
            crate::system::joint::JOINT_NOT_ACCEPTED,
        ));
    }
    let asked = Statement::new(app, method, args);
    let waiting = waiting(node, &account, &rule, &asked);
    if let Some(w) = waiting.as_ref().filter(|_| confirm.is_none()) {
        if w.approved_by.len() >= rule.threshold as usize {
            return ready(node, w.action.clone());
        }
        if w.approved_by.contains(member) {
            return Err(w.needs(&rule));
        }
    }
    record(node, p, member, &asked, waiting, confirm).await?;
    match self::waiting(node, &account, &rule, &asked) {
        Some(w) if w.approved_by.len() >= rule.threshold as usize => ready(node, w.action),
        Some(w) => Err(w.needs(&rule)),
        None => Err(ApiError::unavailable(
            "the approval was recorded: ask again to go on",
        )),
    }
}

/// Record `member`'s approval, for joint account `p`, of what `asked` does: of the action that
/// is `waiting`, else of a new one.
async fn record(
    node: &Node,
    p: &Principal,
    member: &str,
    asked: &Statement,
    waiting: Option<Waiting>,
    confirm: Option<ConfirmBody>,
) -> Result<(), ApiError> {
    let account = p.account()?;
    let (action, expires_at) = waiting.map_or_else(
        || (asked.clone(), command_time(node) + JOINT_ACTION_TTL_SECS),
        |w| (w.action.statement, w.action.expires_at),
    );
    // The member's own passkey approves, not the account's, which has none.
    let own = Principal {
        caller: Caller::Account {
            account: member.to_owned(),
        },
        joint_member: None,
        ..p.clone()
    };
    let c = consent_minted(
        node,
        &own,
        &format!("account:{account}"),
        "__approve_joint_action",
        &approve_args(&action, expires_at),
        None,
        confirm,
    )
    .await?;
    let signed: Statement =
        serde_json::from_value(c.args["action"].clone()).map_err(|_| another_call())?;
    let same = signed.subject == asked.subject
        && signed.method == asked.method
        && signed.args == asked.args;
    let expires_at = c.args["expiresAt"]
        .as_u64()
        .filter(|_| same)
        .ok_or_else(another_call)?;
    let _ok = node
        .sys_write(&SystemCmd::ApproveJointAction {
            account,
            action: signed,
            expires_at,
            actor: member.to_owned(),
            at: command_time(node),
            consent: c.consent,
        })
        .await?;
    Ok(())
}

/// Whether `account` is a member of a joint account that manages `app`: they may read what was
/// exported, as its one owner would.
pub(super) fn shares_management(
    node: &Node,
    app: &crate::types::AppRecord,
    account: Option<&str>,
) -> bool {
    let org = node.org_of(&app.org);
    account.is_some_and(|me| {
        node.sys(|s| {
            // A joint account is in an organization only as its owner.
            let owners = org.iter().flat_map(|o| &o.members);
            let owners = owners.filter(|(_, role)| **role == OrgRole::Owner);
            let owners = owners.map(|(id, _)| id);
            owners.chain([&app.owner]).any(|owner| {
                let rule = s.accounts.records.get(owner).and_then(|a| a.joint);
                rule.is_some_and(|r| r.accepted() && r.members.contains_key(me))
                    && s.manages_app(app, owner, org.as_ref())
            })
        })
    })
}

/// Who receives an export joint account `p` makes: `to`, else the member asking; `None` for a
/// person's own export, which names nobody.
pub(super) fn receiver(
    node: &Node,
    p: &Principal,
    to: Option<String>,
) -> Result<Option<String>, ApiError> {
    let Some(member) = &p.joint_member else {
        return match to {
            None => Ok(None),
            Some(_) => Err(ApiError::bad_request(
                "BAD_REQUEST",
                "`to` names a member of `jointAccount`",
            )),
        };
    };
    let to = to.unwrap_or_else(|| member.clone());
    let account = p.account()?;
    let rule = rule_for(node, &account, member).ok_or_else(no_such_joint)?;
    if !rule.members.contains_key(&to) {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "`to` is not a member of the joint account",
        ));
    }
    Ok(Some(to))
}

/// Approved, but for another member to receive: they send the request.
pub(super) fn for_another(consent: &Value) -> ApiError {
    let joint = &consent["joint"];
    let approved_by = joint["approvals"]
        .as_object()
        .map(|a| a.keys().cloned().collect())
        .unwrap_or_default();
    let expires_at = joint["expiresAt"].as_u64().unwrap_or_default();
    let mut e = needed(0, &approved_by, expires_at);
    "enough members approved; the member the export is for sends this same request to receive it"
        .clone_into(&mut e.message);
    e
}

fn more(threshold: u32, approved_by: &BTreeSet<String>) -> usize {
    (threshold as usize).saturating_sub(approved_by.len())
}

/// The consent the command carries.
fn ready(node: &Node, joint: JointAction) -> Result<Value, ApiError> {
    let at = command_time(node);
    serde_json::to_value(JointConsent { joint, at }).map_err(|e| ApiError::internal(&e.to_string()))
}

/// `409 JOINT_APPROVALS_NEEDED`: the caller approved, others have not yet.
pub(super) fn needed(threshold: u32, approved_by: &BTreeSet<String>, expires_at: u64) -> ApiError {
    ApiError::new(
        409,
        "JOINT_APPROVALS_NEEDED",
        "your approval is recorded; other members make this same request to approve it too",
    )
    .with_details(json!({
        "approvedBy": approved_by,
        "needed": more(threshold, approved_by),
        "expiresAt": expires_at,
    }))
}

/// The action `account`'s members are approving that does what `asked` does, unless it expired
/// or was done already. One with enough approvals may wait beside a new one: it goes first.
fn waiting(node: &Node, account: &str, rule: &JointRule, asked: &Statement) -> Option<Waiting> {
    let now = command_time(node);
    let live = |a: &&JointAction| a.expires_at > now && a.is_for(asked);
    let found: Vec<Waiting> = node.sys(|s| {
        let book = s.accounts.joint.get(account);
        let actions = book.iter().flat_map(|b| &b.actions).filter(live);
        let found = actions.map(|action| Waiting {
            approved_by: s.joint_approvers(account, rule, action),
            action: action.clone(),
        });
        found.collect()
    });
    let waits = |w: &Waiting| {
        let used = w.action.used();
        used.is_ok_and(|used| !done(node, &asked.subject, &used))
    };
    let waiting = found.into_iter().filter(waits);
    waiting.max_by_key(|w| w.approved_by.len())
}

/// [`joint_approve`] of `action` for the account page's principal `p`.
pub(crate) async fn approve_joint_as(
    node: &Node,
    p: Principal,
    (account, action): (&str, &str),
    confirm: Option<ConfirmBody>,
) -> Result<Value, ApiError> {
    let body = JointApproveBody {
        action: action.to_owned(),
        confirm,
    };
    let done = approve_as(node, p, account, body).await?;
    serde_json::to_value(done).map_err(|e| ApiError::internal(&e.to_string()))
}

/// [`joint_list`]'s items, for the account page.
pub(crate) fn joint_accounts_of(node: &Node, me: &str) -> Result<Value, ApiError> {
    serde_json::to_value(listed(node, me)).map_err(|e| ApiError::internal(&e.to_string()))
}

pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/joint-accounts", get(joint_list).post(joint_create))
        .route("/joint-accounts/{account}/accept", post(joint_accept))
        .route("/joint-accounts/{account}/approve", post(joint_approve))
        .route("/joint-accounts/{account}/withdraw", post(joint_withdraw))
}
