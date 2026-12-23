//! Joint accounts: an account several accounts hold together, which acts only when enough of
//! them signed the same action, each with their own passkey or the signing key they registered.
//!
//! Its commands belong to the accounts area (`super::accounts` sends them here). What a
//! joint account does is a command (`UpgradeApp`, `TransferApp`, `SpendJointExport`) with it
//! as the actor and, as its consent, a [`JointConsent`]: the action and every member's own
//! consent to it. `Proofs::consent_of` sends it to `verify`, which judges it from the
//! members' accounts alone, so an organization's tenant group needs no other record.
//!
//! Spec: [Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)

#[allow(clippy::wildcard_imports, reason = "judges with `system.rs`'s items")]
use super::*;
use crate::proof::Statement;
use crate::types::{caps, JointAction, JointBook, JointConsent, JointRule, NewJointKey};
use calimero_identity::joint_key;

/// The methods a joint account may act with; any other consent of one is refused.
pub const JOINT_METHODS: &[&str] = &["__upgrade", "__transfer", EXPORT_APP, EXPORT_FILE];
/// Exporting an app whole, to one member.
pub const EXPORT_APP: &str = "__export";
/// Exporting one file of an app, to one member.
pub const EXPORT_FILE: &str = "__export_ref";
/// The methods of [`JOINT_METHODS`] that need `Feature::JointExports`.
pub(super) const JOINT_EXPORTS: &[&str] = &[EXPORT_APP, EXPORT_FILE];
/// Fewest and most members of a joint account; the fewest is also the lowest threshold.
const MEMBERS: std::ops::RangeInclusive<usize> = 2..=10;
/// How long members have to approve an action, from the first approval.
pub const JOINT_ACTION_TTL_SECS: u64 = 7 * 24 * 3600;
/// Most actions of one joint account listed at once; its members have equal shares of them.
const MAX_ACTIONS: usize = 20;
/// Most joint accounts one account creates.
const MAX_CREATED: usize = 10;
/// Longest arguments of an action, in bytes.
const MAX_ACTION_ARGS: usize = 16 * 1024;
/// Longest approval of an action, in bytes: the arguments, their quotes escaped once more in
/// the statement the member signs, and the passkey's assertion.
const MAX_APPROVAL: usize = 5 * MAX_ACTION_ARGS;
/// Longest nonce of an action, as base64url.
const MAX_ACTION_NONCE: usize = 64;
const MAX_NAME_CHARS: usize = 100;

const NOT_JOINT: Rejection = Rejection::new(RejectionKind::NotFound, "no such joint account");
const OPERATOR_UPGRADES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the operator upgrades this cluster's apps, so a joint account would hold nothing back",
);
const BAD_JOINT_ID: Rejection =
    Rejection::new(RejectionKind::Rejected, "malformed joint account id");
const BAD_JOINT_NAME: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a joint account's name is 1 to 100 characters",
);
const BAD_JOINT_MEMBERS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a joint account has 2 to 10 members, its creator among them",
);
const BAD_JOINT_THRESHOLD: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a joint account's threshold is at least 2 and at most its number of members",
);
const JOINT_IN_JOINT: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a joint account cannot be a member of another",
);
/// A refusal: a member has not accepted yet, so the joint account can hold or do nothing.
pub const JOINT_NOT_ACCEPTED: &str = "every member must accept the joint account first";
const NOT_A_JOINT_METHOD: &str =
    "a joint account upgrades, transfers and exports apps, nothing else";
const BAD_ACTION: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a malformed joint action, or one that expires too late",
);
/// A refusal: members were asked to approve the same action under another nonce.
const SAME_ACTION_PENDING: Rejection = Rejection::new(
    RejectionKind::ApprovalPending,
    "the members are approving this action already: ask again to approve it too",
);
const OPEN_TO_STRANGERS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an app a joint account owns is not open to strangers: first revoke its public links and its grant to anyone",
);
const IN_ANOTHERS_UNIT: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the guests of this app are those of the app it is part of: transfer that one to the joint account first",
);
const APPROVAL_TOO_LARGE: Rejection =
    Rejection::new(RejectionKind::Rejected, "the approval is too large");
const NOT_ITS_APP: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a joint account acts only on its own apps and those of an organization it owns",
);
/// A refusal: the member asks to take back an approval they did not give, or that is gone.
pub const NOTHING_TO_WITHDRAW: Rejection = Rejection::new(
    RejectionKind::NotFound,
    "you have no approval of that action to withdraw",
);
const OWNS_ORG_ONLY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a joint account joins an organization only as its owner",
);
/// The capabilities ([`crate::types::caps`]) with which one member changes who reaches an
/// organization's apps, or comes to lead a team and changes it then.
const REACH_CAPS: &[(u32, &str)] = &[
    (caps::MANAGE_PACKAGE, "MANAGE_PACKAGE"),
    (caps::MANAGE_MEMBERS, "MANAGE_MEMBERS"),
    (caps::INVITE_MEMBERS, "INVITE_MEMBERS"),
    (caps::MANAGE_VISIBILITY, "MANAGE_VISIBILITY"),
    (caps::CREATE_TEAM, "CREATE_TEAM"),
    (caps::CREATE_CHILD_TEAM, "CREATE_CHILD_TEAM"),
    (caps::DELETE_TEAM, "DELETE_TEAM"),
];
const TRANSFER_NEEDS_OWN_ORG: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a joint account owns apps only in an organization it owns",
);
/// A refusal: the operator restoring an app of an organization a joint account owns.
pub(super) const JOINT_NOT_RESTORED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the operator does not restore the apps of an organization a joint account owns",
);

const BAD_JOINT_KEY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "not a P-256 or Ed25519 public key with its own signature naming this member",
);
const JOINT_KEY_FIXED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a member registers a signing key when accepting, and does not change it",
);
const EXPORTS_ITS_OWN: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a joint account exports only the apps it owns or whose organization it owns",
);
const EXPORTS_TO_A_MEMBER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a joint account exports only to one of its members",
);

/// `args` naming the signing key a member registers with them, if any.
fn with_key(mut args: Value, key: Option<&str>) -> Value {
    if let Some(key) = key {
        args["key"] = json!(key);
    }
    args
}

/// What the creator signs (`account:<creator> / __create_joint_account`).
#[must_use]
pub fn create_args(
    id: &str,
    name: &str,
    members: &BTreeSet<AccountId>,
    threshold: u32,
    key: Option<&str>,
) -> Value {
    let args = json!({ "accountId": id, "name": name, "members": members, "threshold": threshold });
    with_key(args, key)
}

/// What each other member signs (`account:<joint> / __accept_joint_account`): all of it, so a
/// member accepts these members and this threshold.
#[must_use]
pub fn accept_args(name: &str, rule: &JointRule, key: Option<&str>) -> Value {
    let members: Vec<_> = rule.members.keys().collect();
    let args = json!({ "name": name, "members": members, "threshold": rule.threshold });
    with_key(args, key)
}

/// What members approve for an export (`<app> / __export` or `__export_ref`): who receives it,
/// and the file (hex id) unless it is the whole app.
#[must_use]
pub fn export_args(to: &str, reference: Option<&str>) -> Value {
    match reference {
        Some(file) => json!({ "to": to, "ref": file }),
        None => json!({ "to": to }),
    }
}

/// What a member signs to approve an action (`account:<joint> / __approve_joint_action`): never
/// the action's own statement, so it is no consent of the member's to act for themselves.
#[must_use]
pub fn approve_args(action: &Statement, expires_at: u64) -> Value {
    json!({ "action": action, "expiresAt": expires_at })
}

/// What a member signs to take back their approval of `action` (`account:<joint> /
/// __withdraw_joint_approval`).
#[must_use]
pub fn withdraw_args(action: &Statement) -> Value {
    json!({ "action": action })
}

/// Judge the proof of a joint account's own commands.
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    let signed = |actor: &str, consent: &Value, subject: &str, method: &str, stated: Value| {
        let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
        proofs.states(&statement, &format!("account:{subject}"), method, &|a| {
            *a == stated
        })?;
        Ok(Some(used))
    };
    match cmd {
        SystemCmd::CreateJointAccount {
            account,
            name,
            members,
            threshold,
            actor,
            consent,
            key,
            ..
        } => {
            let stated = create_args(account, name, members, *threshold, public(key.as_ref()));
            signed(actor, consent, actor, "__create_joint_account", stated)
        }
        SystemCmd::AcceptJointAccount {
            account,
            actor,
            consent,
            key,
        } => {
            let (name, rule) = joint_of(proofs.s, account)?;
            let stated = accept_args(&name, &rule, public(key.as_ref()));
            signed(actor, consent, account, "__accept_joint_account", stated)
        }
        SystemCmd::ApproveJointAction {
            account,
            action,
            expires_at,
            actor,
            consent,
            ..
        } => {
            let stated = approve_args(action, *expires_at);
            let (_, rule) = joint_of(proofs.s, account)?;
            let (statement, used) =
                proofs.fresh(proofs.s.joint_approval(&rule, actor, consent)?)?;
            let subject = format!("account:{account}");
            proofs.states(&statement, &subject, "__approve_joint_action", &|a| {
                *a == stated
            })?;
            Ok(Some(used))
        }
        SystemCmd::WithdrawJointApproval {
            account,
            action,
            actor,
            consent,
        } => {
            let stated = withdraw_args(action);
            signed(actor, consent, account, "__withdraw_joint_approval", stated)
        }
        // SAFETY: `accounts::authorize` sends only the commands above.
        _ => unreachable!("not a joint account's command"),
    }
}

/// Judge an export's approvals, as `apps::authorize` does the other commands of an app.
pub(super) fn authorize_export(
    proofs: &Proofs<'_>,
    cmd: &SystemCmd,
) -> Result<Option<String>, Rejection> {
    let SystemCmd::SpendJointExport {
        app_id,
        to,
        reference,
        actor,
        consent,
    } = cmd
    else {
        // SAFETY: `apps::authorize` sends only this command.
        unreachable!("not an export")
    };
    if !proofs.s.is_joint(actor) {
        return Err(NOT_JOINT);
    }
    let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
    let method = reference.as_ref().map_or(EXPORT_APP, |_| EXPORT_FILE);
    let stated = export_args(to, reference.as_deref());
    proofs.states(&statement, app_id, method, &|a| *a == stated)?;
    Ok(Some(used))
}

/// Let `actor`, which owns `app_id`'s organization, export to its member `to`.
pub(super) fn export(
    state: &SystemState,
    app_id: &str,
    to: &str,
    actor: &str,
) -> Result<Value, Rejection> {
    let (_, rule) = joint_of(state, actor)?;
    if !rule.members.contains_key(to) {
        return Err(EXPORTS_TO_A_MEMBER);
    }
    let app = state.apps.records.get(app_id).ok_or(NO_SUCH_APP)?;
    if !state.manages_app(app, actor, state.orgs.records.get(&app.org)) {
        return Err(EXPORTS_ITS_OWN);
    }
    Ok(Value::Null)
}

fn public(key: Option<&NewJointKey>) -> Option<&str> {
    key.map(|k| k.public_key.as_str())
}

/// The public key `actor` registers, once it showed that it signs.
fn registered(key: NewJointKey, actor: &str) -> Result<String, Rejection> {
    let NewJointKey { public_key, proof } = key;
    if joint_key::canonical(&public_key).as_ref() != Ok(&public_key)
        || joint_key::verify(&public_key, &joint_key::proof_message(actor), &proof).is_err()
    {
        return Err(BAD_JOINT_KEY);
    }
    Ok(public_key)
}

/// Apply a joint account's own command, its proof already judged.
pub(super) fn apply(state: &mut SystemState, cmd: SystemCmd) -> Result<Value, Rejection> {
    match cmd {
        SystemCmd::CreateJointAccount {
            account,
            name,
            members,
            threshold,
            actor,
            at,
            key,
            ..
        } => {
            let key = key.map(|k| registered(k, &actor)).transpose()?;
            create(
                state,
                account,
                name,
                (&members, threshold, key),
                (actor, at),
            )
        }
        SystemCmd::AcceptJointAccount {
            account,
            actor,
            key,
            ..
        } => {
            let key = key.map(|k| registered(k, &actor)).transpose()?;
            accept(state, &account, &actor, key)
        }
        SystemCmd::ApproveJointAction {
            account,
            action,
            expires_at,
            actor,
            at,
            consent,
        } => approve(state, &account, (action, expires_at), (actor, at), &consent),
        SystemCmd::WithdrawJointApproval {
            account,
            action,
            actor,
            ..
        } => withdraw(state, &account, &action, &actor),
        // SAFETY: `accounts::apply` sends only the commands above.
        _ => unreachable!("not a joint account's command"),
    }
}

/// The name and rule of joint account `account`.
fn joint_of(state: &SystemState, account: &str) -> Result<(String, JointRule), Rejection> {
    let record = state.accounts.records.get(account).ok_or(NOT_JOINT)?;
    let rule = record.joint.ok_or(NOT_JOINT)?;
    Ok((record.name, rule))
}

fn create(
    state: &mut SystemState,
    id: AccountId,
    name: String,
    (members, threshold, key): (&BTreeSet<AccountId>, u32, Option<String>),
    (actor, at): (AccountId, u64),
) -> Result<Value, Rejection> {
    if state.governance().app_upgrades == Authority::Operator {
        return Err(OPERATOR_UPGRADES);
    }
    // Making one only: those already made are accepted and act whatever the operator says now.
    if !state.joint_accounts_allowed() {
        return Err(super::JOINT_ACCOUNTS_OFF);
    }
    if calimero_identity::from_b64url(&id).map_or(true, |raw| raw.len() != 32) {
        return Err(BAD_JOINT_ID);
    }
    if state.accounts.records.contains_key(&id) {
        return Err(super::accounts::ACCOUNT_EXISTS);
    }
    if name.trim().is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(BAD_JOINT_NAME);
    }
    if !MEMBERS.contains(&members.len()) || !members.contains(&actor) {
        return Err(BAD_JOINT_MEMBERS);
    }
    let threshold_fits =
        usize::try_from(threshold).is_ok_and(|t| (*MEMBERS.start()..=members.len()).contains(&t));
    if !threshold_fits {
        return Err(BAD_JOINT_THRESHOLD);
    }
    for member in members {
        let record = state.accounts.records.get(member).ok_or(UNKNOWN_ACCOUNT)?;
        if record.joint.is_some() {
            return Err(JOINT_IN_JOINT);
        }
    }
    if state.accounts.records.len() >= state.fleet.quotas.max_accounts as usize {
        return Err(Rejection::quota("accounts"));
    }
    let books = &state.accounts.joint;
    if books.values().filter(|b| b.created_by == actor).count() >= MAX_CREATED {
        return Err(Rejection::quota("joint accounts"));
    }
    let rule = JointRule {
        members: members.iter().map(|m| (m.clone(), *m == actor)).collect(),
        threshold,
        keys: key.map(|k| (actor.clone(), k)).into_iter().collect(),
    };
    let record = Account::joint(id.clone(), name, at, rule);
    let _prev = state.accounts.records.insert(id.clone(), record);
    let book = JointBook {
        created_by: actor,
        actions: Vec::new(),
    };
    let _prev = state.accounts.joint.insert(id.clone(), book);
    state.orgs.account_made(&id);
    Ok(json!({ "accountId": id }))
}

fn accept(
    state: &mut SystemState,
    account: &str,
    actor: &str,
    key: Option<String>,
) -> Result<Value, Rejection> {
    let mut record = state.accounts.records.get_mut(account).ok_or(NOT_JOINT)?;
    let rule = record.joint.as_mut().ok_or(NOT_JOINT)?;
    // A stranger learns nothing of it.
    let accepted = rule.members.get_mut(actor).ok_or(NOT_JOINT)?;
    // Else a passkey could replace the key that stands in its place.
    if *accepted && key.is_some() && rule.keys.get(actor) != key.as_ref() {
        return Err(JOINT_KEY_FIXED);
    }
    *accepted = true;
    if let Some(key) = key {
        let _prev = rule.keys.insert(actor.to_owned(), key);
    }
    Ok(Value::Null)
}

/// A member's approval of an action: the first one proposes it, and each member's newest
/// replaces their earlier one.
fn approve(
    state: &mut SystemState,
    account: &str,
    (action, expires_at): (Statement, u64),
    (actor, at): (AccountId, u64),
    consent: &Value,
) -> Result<Value, Rejection> {
    let (_, rule) = joint_of(state, account)?;
    if !rule.members.contains_key(&actor) {
        return Err(NOT_JOINT);
    }
    if !rule.accepted() {
        return Err(JOINT_NOT_ACCEPTED.into());
    }
    if !JOINT_METHODS.contains(&action.method.as_str()) {
        return Err(NOT_A_JOINT_METHOD.into());
    }
    if action.args.len() > MAX_ACTION_ARGS
        || action.subject.len() > crate::types::ACTIVITY_TEXT_CHARS
        || action.nonce.len() > MAX_ACTION_NONCE
        || action.challenge().is_err()
        || expires_at <= at
        || expires_at > at.saturating_add(JOINT_ACTION_TTL_SECS)
    {
        return Err(BAD_ACTION);
    }
    // `Value`'s `Display` is its compact JSON, as it is stored.
    if consent.to_string().len() > MAX_APPROVAL {
        return Err(APPROVAL_TOO_LARGE);
    }
    let consent: crate::types::JointApproval =
        serde_json::from_value(consent.clone()).map_err(|_| BAD_ACTION)?;
    let mut actions = state
        .accounts
        .joint
        .get(account)
        .map(|b| b.actions.clone())
        .unwrap_or_default();
    actions.retain(|a| a.expires_at > at);
    // One enough members signed is done or about to be: the same action may be asked again.
    actions.retain(|a| a.statement == action || !a.is_for(&action) || !a.settled);
    if let Some(waiting) = actions.iter_mut().find(|a| a.is_for(&action)) {
        if waiting.statement != action || waiting.expires_at != expires_at {
            return Err(SAME_ACTION_PENDING);
        }
        let _prev = waiting.approvals.insert(actor, consent);
    } else {
        let manages =
            state.apps.records.get(&action.subject).is_some_and(|app| {
                state.manages_app(app, account, state.orgs.records.get(&app.org))
            });
        if !manages {
            return Err(NOT_ITS_APP);
        }
        make_room(&rule, &mut actions, &actor)?;
        actions.push(JointAction {
            statement: action.clone(),
            expires_at,
            proposed_by: actor.clone(),
            settled: false,
            approvals: BTreeMap::from([(actor, consent)]),
        });
    }
    if let Some(a) = actions.iter_mut().find(|a| a.statement == action) {
        a.settled |= state.joint_approvers(account, &rule, a).len() >= rule.threshold as usize;
    }
    if let Some(book) = state.accounts.joint.get_mut(account) {
        book.actions = actions;
    }
    Ok(Value::Null)
}

/// Room in `actions` for one more that `actor` proposes, within their share. A full list drops
/// the oldest action enough members approved, which at worst asks them again; else one its own
/// proposer took back, or one of a member past their share.
fn make_room(
    rule: &JointRule,
    actions: &mut Vec<JointAction>,
    actor: &str,
) -> Result<(), Rejection> {
    let asks = |a: &JointAction| a.approvals.contains_key(&a.proposed_by);
    let share = MAX_ACTIONS / rule.members.len().max(1);
    let waiting_of = |who: &str| {
        let waiting = actions.iter().filter(|a| !a.settled && asks(a));
        waiting.filter(|a| a.proposed_by == who).count()
    };
    if waiting_of(actor) >= share {
        return Err(Rejection::quota(
            "waiting actions you proposed for this joint account",
        ));
    }
    if actions.len() < MAX_ACTIONS {
        return Ok(());
    }
    // The members' shares together are no more than the list, so there is always one to drop.
    let drop = actions
        .iter()
        .position(|a| a.settled)
        .or_else(|| actions.iter().position(|a| !asks(a)))
        .or_else(|| {
            actions
                .iter()
                .position(|a| waiting_of(&a.proposed_by) > share)
        });
    if let Some(i) = drop {
        let _dropped = actions.remove(i);
    }
    Ok(())
}

/// A member takes back their own approval of `action`, which goes with its last one.
fn withdraw(
    state: &mut SystemState,
    account: &str,
    action: &Statement,
    actor: &str,
) -> Result<Value, Rejection> {
    let (_, rule) = joint_of(state, account)?;
    if !rule.members.contains_key(actor) {
        return Err(NOT_JOINT);
    }
    let book = state.accounts.joint.get_mut(account).ok_or(NOT_JOINT)?;
    let listed = book.actions.iter_mut().find(|a| a.statement == *action);
    let _taken = listed
        .and_then(|a| a.approvals.remove(actor))
        .ok_or(NOTHING_TO_WITHDRAW)?;
    book.actions.retain(|a| !a.approvals.is_empty());
    Ok(Value::Null)
}

/// The arguments of an owner's or admin's `__set_org_role`. One that names a joint account says
/// so, so no entry can pass it off as an ordinary account and skip [`check_org_role`].
#[must_use]
pub fn role_args(account: &str, role: OrgRole, joint: bool) -> Value {
    let mut args = json!({ "account": account, "role": role });
    if joint {
        args["joint"] = json!(true);
    }
    args
}

/// Judge what a joint account `actor` carries as its consent: at least the threshold of its
/// members approved exactly this action, each under a passkey they hold now or their signing
/// key, before it expired.
/// Answers the action's statement, as `verify_consent` answers a person's.
pub(super) fn verify(
    s: &SystemState,
    actor: &str,
    rule: &JointRule,
    consent: &Value,
) -> Result<(Statement, String), &'static str> {
    let JointConsent { joint, at } = serde_json::from_value(consent.clone())
        .map_err(|_| "a joint account acts only with its members' approvals")?;
    if !rule.accepted() {
        return Err(JOINT_NOT_ACCEPTED);
    }
    if !JOINT_METHODS.contains(&joint.statement.method.as_str()) {
        return Err(NOT_A_JOINT_METHOD);
    }
    if at >= joint.expires_at {
        return Err("the members' approvals have expired");
    }
    if s.joint_approvers(actor, rule, &joint).len() < rule.threshold as usize {
        return Err("too few members of the joint account approved this");
    }
    let used = joint.used()?;
    Ok((joint.statement, used))
}

/// The account a command with no consent acts as, or gives a way in: no joint account is ever
/// one, as nothing shows its members agreed. A command that carries a consent is judged by it
/// ([`verify`]).
fn unsigned_actor(cmd: &SystemCmd) -> Option<&str> {
    match cmd {
        SystemCmd::CreateApp { app, .. } => Some(&app.owner),
        SystemCmd::InstallPackage { release, .. } => Some(&release.installed_by),
        SystemCmd::PutSession { record, .. } | SystemCmd::NoteSignIn { record } => {
            Some(&record.account)
        }
        SystemCmd::PutBundle { actor, .. }
        | SystemCmd::UninstallPackage { actor, .. }
        | SystemCmd::DeleteApp { actor, .. }
        | SystemCmd::SetAccess { actor, .. }
        | SystemCmd::SetAppMetadata { actor, .. }
        // Its consent is asked for only where the team holds apps.
        | SystemCmd::DeleteTeam { actor, .. }
        | SystemCmd::HandOverPackage { actor, .. }
        | SystemCmd::CreateOrg { actor, .. }
        | SystemCmd::SetOrgMetadata { actor, .. }
        | SystemCmd::SetMemberMetadata { actor, .. }
        | SystemCmd::CreateTeam { actor, .. }
        | SystemCmd::UpdateTeam { actor, .. } => Some(actor),
        SystemCmd::StartAccountRecovery { account, .. }
        | SystemCmd::StartRecovery { account, .. }
        | SystemCmd::RedeemInvite { account, .. }
        | SystemCmd::RedeemAppInvite { account, .. }
        | SystemCmd::SetAlias { account, .. }
        | SystemCmd::SetPasskeyLabel { account, .. } => Some(account),
        // Listed, not `_`: the compiler asks of each new command whether a joint account could
        // be named in it with no consent.
        SystemCmd::RegisterNode { .. }
        | SystemCmd::RemoveNode { .. }
        | SystemCmd::DrainNode { .. }
        | SystemCmd::SetJobNodeSlots { .. }
        | SystemCmd::UpgradeApp { .. }
        | SystemCmd::SetUpgradePolicy { .. }
        | SystemCmd::ApproveUpgrade { .. }
        | SystemCmd::UndoUpgrade { .. }
        | SystemCmd::TransferApp { .. }
        | SystemCmd::MoveApp { .. }
        | SystemCmd::ReleaseApp { .. }
        | SystemCmd::ChargeFileBytes { .. }
        | SystemCmd::AcquireRun { .. }
        | SystemCmd::ReleaseRun { .. }
        | SystemCmd::SetReplicas { .. }
        | SystemCmd::RestoreApp { .. }
        | SystemCmd::FinishRestore { .. }
        | SystemCmd::CreateAccount { .. }
        | SystemCmd::AddPasskey { .. }
        | SystemCmd::RemovePasskey { .. }
        | SystemCmd::RevokeAllSessions { .. }
        | SystemCmd::RefreshReused { .. }
        | SystemCmd::RevokeShardSessions { .. }
        | SystemCmd::SetSignCount { .. }
        | SystemCmd::CreateApiKey { .. }
        | SystemCmd::RevokeApiKey { .. }
        | SystemCmd::SetAccountRecoveryKey { .. }
        | SystemCmd::RemoveAccountRecoveryKey { .. }
        | SystemCmd::CancelAccountRecovery { .. }
        | SystemCmd::CancelAccountChange { .. }
        | SystemCmd::FinishAccountChange { .. }
        | SystemCmd::CreateJointAccount { .. }
        | SystemCmd::AcceptJointAccount { .. }
        | SystemCmd::ApproveJointAction { .. }
        | SystemCmd::SpendJointExport { .. }
        | SystemCmd::WithdrawJointApproval { .. }
        | SystemCmd::FinishAccountRecovery { .. }
        | SystemCmd::ImportHolder { .. }
        | SystemCmd::SetBackupKey { .. }
        | SystemCmd::CreateRefresh { .. }
        | SystemCmd::UseRefresh { .. }
        | SystemCmd::RevokeSession { .. }
        | SystemCmd::SetQuotas { .. }
        | SystemCmd::SetOrgQuotas { .. }
        | SystemCmd::SetInstanceCap { .. }
        | SystemCmd::ReserveInstance { .. }
        | SystemCmd::ReleaseInstance { .. }
        | SystemCmd::SetPools { .. }
        | SystemCmd::SetPriceTable { .. }
        | SystemCmd::SetJointAccounts { .. }
        | SystemCmd::RenameOrg { .. }
        | SystemCmd::Genesis { .. }
        | SystemCmd::SetClusterVersion { .. }
        | SystemCmd::SetOperatorRelease { .. }
        | SystemCmd::SetReleaseApproval { .. }
        | SystemCmd::BindPublisher { .. }
        | SystemCmd::SetReleaseDeadline { .. }
        | SystemCmd::GrantDeployer { .. }
        | SystemCmd::RevokeDeployer { .. }
        | SystemCmd::SetDeploymentsGranted { .. }
        | SystemCmd::SetSignUp { .. }
        | SystemCmd::CreateSignUpInvite { .. }
        | SystemCmd::RevokeSignUpInvite { .. }
        | SystemCmd::SetClusterOwner { .. }
        | SystemCmd::CreateDeployment { .. }
        | SystemCmd::OfferApp { .. }
        | SystemCmd::WithdrawApp { .. }
        | SystemCmd::AddPackageOrigin { .. }
        | SystemCmd::RemovePackageOrigin { .. }
        | SystemCmd::AddAppOrigin { .. }
        | SystemCmd::RemoveAppOrigin { .. }
        | SystemCmd::OfferDeployment { .. }
        | SystemCmd::AcceptDeployment { .. }
        | SystemCmd::CancelDeploymentTransfer { .. }
        | SystemCmd::DeleteDeployment { .. }
        | SystemCmd::SetDeploymentSecret { .. }
        | SystemCmd::ClearDeploymentSecret { .. }
        | SystemCmd::SetDeploymentGate { .. }
        | SystemCmd::SetDeploymentSignUp { .. }
        | SystemCmd::SetOperatorSecret { .. }
        | SystemCmd::NoteOperatorSecretUse { .. }
        | SystemCmd::ClearOperatorSecret { .. }
        | SystemCmd::GrantOperatorSecret { .. }
        | SystemCmd::RevokeOperatorSecret { .. }
        | SystemCmd::SetOutboundApproval { .. }
        | SystemCmd::SetManagedPackage { .. }
        | SystemCmd::SetEgress { .. }
        | SystemCmd::DeleteOrg { .. }
        | SystemCmd::SeedTenant { .. }
        | SystemCmd::RestoreTenant { .. }
        | SystemCmd::SyncTenantMarks { .. }
        | SystemCmd::SyncTenantRoot { .. }
        | SystemCmd::MirrorTenant { .. }
        | SystemCmd::MarkGroupsFormed { .. }
        | SystemCmd::FoundGroup { .. }
        | SystemCmd::NoteGroupVoters { .. }
        | SystemCmd::BindInvite { .. }
        | SystemCmd::UnbindInvite { .. }
        | SystemCmd::SetDelegation { .. }
        | SystemCmd::LinkApp { .. }
        | SystemCmd::UpgradeFailed { .. }
        | SystemCmd::StartUpgradeRun { .. }
        | SystemCmd::FinishUpgradeRun { .. }
        | SystemCmd::NoteRunOutcome { .. }
        | SystemCmd::SetOrgRole { .. }
        | SystemCmd::RemoveOrgMember { .. }
        | SystemCmd::SetTeamMember { .. }
        | SystemCmd::SetTeamMembers { .. }
        | SystemCmd::SetCapabilities { .. }
        | SystemCmd::SetAllApps { .. }
        | SystemCmd::SetDefaultCapabilities { .. }
        | SystemCmd::RemoveTeamMember { .. }
        | SystemCmd::RemoveTeamMembers { .. }
        | SystemCmd::CreateInvite { .. }
        | SystemCmd::RevokeInvite { .. }
        | SystemCmd::SetOrgSettings { .. }
        | SystemCmd::CreateAppInvite { .. }
        | SystemCmd::RevokeAppInvite { .. }
        | SystemCmd::CreatePublicLink { .. }
        | SystemCmd::RevokePublicLink { .. }
        | SystemCmd::ScopeApps { .. }
        | SystemCmd::SetRecoveryKey { .. }
        | SystemCmd::CancelRecovery { .. }
        | SystemCmd::FinishRecovery { .. } => None,
    }
}

/// Refuse a command that acts as a joint account without its members' approvals.
pub(super) fn refuse_unsigned(s: &SystemState, cmd: &SystemCmd) -> Result<(), Rejection> {
    match unsigned_actor(cmd) {
        Some(who) if s.is_joint(who) => Err(NOT_A_JOINT_METHOD.into()),
        _ => Ok(()),
    }
}

/// Whether a joint account may take `role` in `org`: only its ownership, once every member
/// accepted, and only when nobody else can then act as the owner would or change who reaches its
/// apps. `actor`, the owner handing it over, becomes a plain member.
pub(super) fn check_org_role(
    state: &SystemState,
    org: &Org,
    (account, role): (&str, OrgRole),
    actor: &str,
) -> Result<(), Rejection> {
    let Ok((_, rule)) = joint_of(state, account) else {
        return Ok(());
    };
    if role != OrgRole::Owner {
        return Err(OWNS_ORG_ONLY);
    }
    if !rule.accepted() {
        return Err(JOINT_NOT_ACCEPTED.into());
    }
    let others = ways_in(state, org, account, actor);
    if others.is_empty() {
        return Ok(());
    }
    Err(format!(
        "an organization a joint account owns has no other way in: first remove {}",
        others.join(", ")
    )
    .into())
}

/// Every way one person could still act as `org`'s owner, or change who reaches its apps, once
/// `account` owns it and `actor` is a plain member: what the owner removes first.
fn ways_in(state: &SystemState, org: &Org, account: &str, actor: &str) -> Vec<String> {
    let mut found = Vec::new();
    let admins = org
        .members
        .iter()
        .any(|(who, r)| *r >= OrgRole::Admin && who != actor && who != account);
    if admins {
        found.push("its other admins".to_owned());
    }
    if org.recovery.is_some() {
        found.push("its recovery key".to_owned());
    }
    // An invite made by an admin adds people whoever its creator is by then.
    if state.orgs.invites.values().any(|i| i.org == org.org_id) {
        found.push("its pending invites".to_owned());
    }
    let led = |t: &&crate::types::Team| t.members.values().any(|lead| *lead);
    if let Some(t) = org.teams.values().find(led) {
        found.push(format!("the leads of its teams (team {})", t.team_id));
    }
    // Joining an open team writes one's own row, which would end its read-only role.
    let open = |t: &&crate::types::Team| t.join == TeamJoin::Everyone && !t.read_only.is_empty();
    if let Some(t) = org.teams.values().find(open) {
        found.push(format!(
            "the read-only members of its open teams, or close those (team {})",
            t.team_id
        ));
    }
    let members = org.capabilities.values().copied();
    let teams = org.teams.values().flat_map(|t| {
        let rows = t.capabilities.values().copied();
        rows.chain(t.default_capabilities)
    });
    let held = members
        .chain([org.default_capabilities])
        .chain(teams)
        .fold(0, |all, bits| all | bits);
    let held: Vec<&str> = REACH_CAPS
        .iter()
        .filter(|(bit, _)| held & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if !held.is_empty() {
        found.push(format!(
            "{} from its members, its teams and the defaults of both",
            held.join(", ")
        ));
    }
    found
}

/// Whether `app` of `org` may go to `to`: a joint account takes one only in an organization it
/// owns, where no admin could upgrade it alone, and only with a list of who reaches it that
/// nobody else keeps: no public link its holder passes on, nor every account that signs up, nor
/// the guests of a unit someone else owns.
pub(super) fn check_new_owner(
    s: &SystemState,
    org: Option<&Org>,
    app: &crate::types::AppRecord,
    to: &str,
) -> Result<(), Rejection> {
    if !s.is_joint(to) {
        return Ok(());
    }
    if org.and_then(|o| o.role(to)) != Some(OrgRole::Owner) {
        return Err(TRANSFER_NEEDS_OWN_ORG);
    }
    if app.access.anyone() || !app.access.links().is_empty() {
        return Err(OPEN_TO_STRANGERS);
    }
    let holder = s.guest_holder(app);
    if holder.app_id != app.app_id && holder.owner != to {
        return Err(IN_ANOTHERS_UNIT);
    }
    Ok(())
}

impl SystemState {
    /// Whether the operator turned the making of joint accounts on.
    #[must_use]
    pub fn joint_accounts_allowed(&self) -> bool {
        *self.fleet.joint_accounts_allowed == Some(true)
    }

    /// Whether `account` is a joint account.
    #[must_use]
    pub fn is_joint(&self, account: &str) -> bool {
        self.accounts
            .records
            .get(account)
            .is_some_and(|a| a.joint.is_some())
    }

    /// Whether a joint account owns `org`.
    #[must_use]
    pub fn joint_owns(&self, org: Option<&Org>) -> bool {
        org.and_then(|o| o.members.iter().find(|(_, r)| **r == OrgRole::Owner))
            .is_some_and(|(owner, _)| self.is_joint(owner))
    }

    /// Check `consent` is `member`'s own under `rule`: by the signing key they registered, else
    /// by a passkey they hold. Answers its statement and what marks it used.
    fn joint_approval(
        &self,
        rule: &JointRule,
        member: &str,
        consent: &Value,
    ) -> Result<(Statement, String), &'static str> {
        if let Some(key) = rule.keys.get(member) {
            return crate::proof::verify_key_consent(consent, key);
        }
        let record = self.accounts.records.get(member).ok_or("unknown account")?;
        crate::proof::verify_consent(consent, &record.passkeys)
    }

    /// The members of joint account `account` whose approval of `action` counts now: signed by
    /// a passkey they still hold or their signing key, over exactly this action and expiry.
    #[must_use]
    pub fn joint_approvers(
        &self,
        account: &str,
        rule: &JointRule,
        action: &JointAction,
    ) -> BTreeSet<AccountId> {
        let subject = format!("account:{account}");
        let stated = approve_args(&action.statement, action.expires_at);
        let approved = |member: &str, consent: &crate::types::JointApproval| {
            let Ok(consent) = serde_json::to_value(consent) else {
                return false;
            };
            self.joint_approval(rule, member, &consent)
                .is_ok_and(|(st, _)| {
                    st.subject == subject
                        && st.method == "__approve_joint_action"
                        && st.args() == stated
                })
        };
        action
            .approvals
            .iter()
            .filter(|(member, consent)| {
                rule.members.contains_key(*member) && approved(member, consent)
            })
            .map(|(member, _)| member.clone())
            .collect()
    }
}
