//! Joint accounts: an account several accounts hold together, which acts only when enough of
//! them signed the same action, each with their own passkey or the signing key they registered.
//!
//! Its three commands belong to the accounts area (`super::accounts` sends them here). What a
//! joint account does is a command (`UpgradeApp`, `TransferApp`, `SpendJointExport`) with it
//! as the actor and, as its consent, a [`JointConsent`]: the action and every member's own
//! consent to it. `Proofs::consent_of` sends it to `verify`, which judges it from the
//! members' accounts alone, so an organization's tenant group needs no other record.
//!
//! Spec: [Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)

#[allow(clippy::wildcard_imports, reason = "judges with `system.rs`'s items")]
use super::*;
use crate::proof::Statement;
use crate::types::{JointAction, JointBook, JointConsent, JointRule, NewJointKey};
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
/// Most actions of one joint account waiting at once.
const MAX_ACTIONS: usize = 20;
/// Most joint accounts one account creates.
const MAX_CREATED: usize = 10;
/// Longest arguments of an action, in bytes.
const MAX_ACTION_ARGS: usize = 16 * 1024;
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
const OWNS_ORG_ONLY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a joint account joins an organization only as its owner",
);
const OWNS_ALONE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an organization a joint account owns has no other way in: first remove its other admins, \
     its recovery key, its invites for admins, and every MANAGE_PACKAGE its members, teams or \
     invites hold for the organization",
);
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
        // SAFETY: `accounts::authorize` sends only the three commands above.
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
        // SAFETY: `accounts::apply` sends only the three commands above.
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
    let consent: crate::types::JointApproval =
        serde_json::from_value(consent.clone()).map_err(|_| BAD_ACTION)?;
    let mut actions = state
        .accounts
        .joint
        .get(account)
        .map(|b| b.actions.clone())
        .unwrap_or_default();
    actions.retain(|a| a.expires_at > at);
    // One whose members all signed is done or about to be: the same action may be asked again.
    actions.retain(|a| {
        a.statement == action
            || !a.is_for(&action)
            || state.joint_approvers(account, &rule, a).len() < rule.threshold as usize
    });
    if let Some(waiting) = actions.iter_mut().find(|a| a.is_for(&action)) {
        if waiting.statement != action || waiting.expires_at != expires_at {
            return Err(SAME_ACTION_PENDING);
        }
        let _prev = waiting.approvals.insert(actor, consent);
    } else {
        if actions.len() >= MAX_ACTIONS {
            return Err(Rejection::quota("actions waiting on a joint account"));
        }
        actions.push(JointAction {
            statement: action,
            expires_at,
            approvals: BTreeMap::from([(actor, consent)]),
        });
    }
    if let Some(book) = state.accounts.joint.get_mut(account) {
        book.actions = actions;
    }
    Ok(Value::Null)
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
        _ => None,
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
/// accepted, and only when nobody else can then act as the owner would. `actor`, the owner
/// handing it over, becomes a plain member.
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
    let manages = |bits: u32| bits & crate::types::caps::MANAGE_PACKAGE != 0;
    let admins = org
        .members
        .iter()
        .any(|(who, r)| *r >= OrgRole::Admin && who != actor && who != account);
    // A plain member acts org-wide by these bits alone; a team's reach only its own apps' access.
    let managers =
        manages(org.default_capabilities) || org.capabilities.values().any(|bits| manages(*bits));
    let invites = state.orgs.invites.values().any(|i| {
        i.org == org.org_id && (i.role >= OrgRole::Admin || i.capabilities.is_some_and(manages))
    });
    if admins || managers || invites || org.recovery.is_some() {
        return Err(OWNS_ALONE);
    }
    Ok(())
}

/// Whether an app of `org` may go to `to`: a joint account takes one only in an organization it
/// owns, where no admin could upgrade it alone.
pub(super) fn check_new_owner(
    s: &SystemState,
    org: Option<&Org>,
    to: &str,
) -> Result<(), Rejection> {
    if s.is_joint(to) && org.and_then(|o| o.role(to)) != Some(OrgRole::Owner) {
        return Err(TRANSFER_NEEDS_OWN_ORG);
    }
    Ok(())
}

impl SystemState {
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
