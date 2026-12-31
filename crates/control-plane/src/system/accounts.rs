//! System commands for accounts, passkeys and API keys; sessions are `sessions.rs`'s.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either
//! is one call to a function of its own, in the order of the arms, and each
//! refusal of this area's own rules is a named [`Rejection`] below.
//! The `SystemState` queries only this area calls are in its `impl SystemState` block.
//!
//! This area owns its tables ([`Accounts`]): the accounts, their activity, their passkeys'
//! credentials and the API keys.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::*;
use crate::system::cluster_version::Feature;
use crate::types::{
    AccountChange, Activity, ActivityEntry, PendingChange, ACCOUNT_CHANGE_DELAY_SECS,
};

/// The accounts area's tables. [`SystemState`] holds them flattened (`accounts`), so the
/// state's rows and its JSON are what they were when these were its own fields: each keeps its
/// row name (`accounts`, `activity`, `credentials`, `api_keys`).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Accounts {
    /// Account id -> account. Stored as the state's `accounts` field was.
    #[serde(rename = "accounts")]
    pub records: Rows<AccountRows>,
    /// What each account's passkeys did, oldest first: each sign-in and each
    /// change one approved, the last [`crate::types::SECURITY_KEPT`] security entries and [`crate::types::ROUTINE_KEPT`] others. Shown
    /// to the account holder alone (`GET /auth/activity`). Written at apply
    /// from entries that carry their time; an earlier release's entries carry
    /// none and add nothing. Kept beside the accounts, not in them, so the
    /// account a sign-up's passkey signs (`account_args`) is unchanged; left
    /// out when empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "Rows::is_empty")]
    pub activity: Rows<ActivityRows>,
    /// credential id -> account
    pub credentials: Rows<CredentialRows>,
    /// API key hash -> record
    pub api_keys: TrackedMap<String, ApiKeyRecord>,
    /// Each account's changes under way, left out when none
    /// ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
    #[serde(
        rename = "accountChanges",
        default,
        skip_serializing_if = "rows::skip::empty_map"
    )]
    pub changes: TrackedMap<AccountId, Vec<crate::types::PendingChange>>,
    /// Each joint account's creator and the actions its members are approving, left out when
    /// none ([Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)).
    #[serde(
        rename = "jointAccounts",
        default,
        skip_serializing_if = "rows::skip::empty_map"
    )]
    pub joint: TrackedMap<AccountId, crate::types::JointBook>,
}

/// [`Accounts::records`]'s table.
pub struct AccountRows;
impl rows::Collection for AccountRows {
    const NAME: &'static str = "accounts";
    type Key = AccountId;
    type Value = Account;
    const TRACKS_CHANGES: bool = true;
    /// Every authenticated request reads its account.
    const CACHED: usize = 1024;
    const FAMILY: Option<shard::Family> = Some(shard::Family::Accounts);
}

/// [`Accounts::activity`]'s table.
pub struct ActivityRows;
impl rows::Collection for ActivityRows {
    const NAME: &'static str = "activity";
    type Key = AccountId;
    type Value = VecDeque<crate::types::ActivityEntry>;
    const FAMILY: Option<shard::Family> = Some(shard::Family::Accounts);
}

/// [`Accounts::credentials`]'s table: credential id -> account, indexed by account. A record is
/// led by its credential id's hash, the key a sign-in reads it by; the index by its account's
/// ([`rows::owned`]).
pub struct CredentialRows;
impl rows::Collection for CredentialRows {
    const NAME: &'static str = "credentials";
    type Key = String;
    type Value = AccountId;
    const INDEXES: &'static [calimero_collections::table::FieldSet] =
        &[("account", &["account#", "account"])];
    const FAMILY: Option<shard::Family> = Some(shard::Family::Accounts);
    fn field(value: &AccountId, field: &str) -> KeyPart {
        if field == "account#" {
            rows::lead(shard::Family::Accounts, value)
        } else {
            KeyPart::Str(value.clone())
        }
    }
}

impl Accounts {
    /// Read `store`: the API keys as it holds them, the tables from it as they are asked for
    /// ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.api_keys = TrackedMap::load(store, "api_keys");
        self.changes = TrackedMap::load(store, "account_changes");
        self.joint = TrackedMap::load(store, "joint_accounts");
        self.records.attach(store.clone());
        self.activity.attach(store.clone());
        self.credentials.attach(store.clone());
    }

    /// Hand the changed API keys to `store` ([`SystemState::flush`]); the tables wrote theirs
    /// as they changed.
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.api_keys.flush("api_keys", store);
        self.changes.flush("account_changes", store);
        self.joint.flush("joint_accounts", store);
    }

    /// Every row of these tables, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.api_keys.write_all("api_keys", out);
        self.changes.write_all("account_changes", out);
        self.joint.write_all("joint_accounts", out);
        self.records.copy_rows(out);
        self.activity.copy_rows(out);
        self.credentials.copy_rows(out);
    }
}

// This area's refusals. Each is `400 REJECTED`, the kind the bare message it
// names was answered with; the message is what a client reads.

/// A counter for a passkey the cluster does not hold.
const UNKNOWN_CREDENTIAL: Rejection = Rejection::new(RejectionKind::Rejected, "unknown credential");
/// A counter that carries no assertion.
const NO_ASSERTION: Rejection =
    Rejection::new(RejectionKind::Rejected, "the counter carries no assertion");
/// A counter whose assertion does not verify.
const ASSERTION_FAILS: Rejection =
    Rejection::new(RejectionKind::Rejected, "the assertion does not verify");
/// A counter other than the one its assertion carries.
const OTHER_COUNTER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the assertion carries another counter",
);
/// A sign-up before genesis.
const CLUSTER_STARTING: Rejection =
    Rejection::new(RejectionKind::Rejected, "the cluster is starting");
/// A sign-up for an account id that exists already.
pub(super) const ACCOUNT_EXISTS: Rejection =
    Rejection::new(RejectionKind::Rejected, "account exists");
/// A passkey past an account's ten.
const TOO_MANY_PASSKEYS: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an account holds at most 10 passkeys",
);
/// Removing an account's only passkey.
pub(super) const LAST_PASSKEY: Rejection =
    Rejection::new(RejectionKind::Rejected, "cannot remove the last passkey");
/// A passkey the account does not hold.
const NO_SUCH_PASSKEY: Rejection = Rejection::new(RejectionKind::Rejected, "no such passkey");
/// A counter that does not move forward.
const STALE_COUNTER: Rejection = Rejection::new(RejectionKind::Rejected, "stale signature counter");
/// A revocation of an API key the account does not hold.
const NO_SUCH_KEY: Rejection = Rejection::new(RejectionKind::Rejected, "no such key");
/// A passkey label past [`MAX_LABEL_CHARS`].
const LABEL_TOO_LONG: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a passkey label is at most 64 characters",
);

/// Cancelling a passkey's removal with that passkey.
pub(super) const CANCELS_OWN_REMOVAL: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a passkey cannot cancel its own removal: use another passkey",
);

/// Most passkeys an account holds.
const MAX_PASSKEYS: usize = 10;

/// Judge the proof a command of this area carries ([`super::authorize`]).
///
/// Credentials carry the account's own passkey consent; a new passkey is
/// approved by one the account already has (`consent_of` reads the passkeys
/// as they stand, without the new one).
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        SystemCmd::AddPasskey {
            account,
            credential,
            consent,
            ..
        } => account_consent(
            proofs,
            account,
            consent,
            "__add_passkey",
            &json!({
                "credentialId": credential.id,
                "publicKey": credential.public_key,
            }),
        ),
        SystemCmd::RemovePasskey {
            account,
            credential_id,
            consent,
            ..
        } => account_consent(
            proofs,
            account,
            consent,
            "__remove_passkey",
            &json!({ "credentialId": credential_id }),
        ),
        SystemCmd::CancelAccountChange {
            account,
            change,
            consent,
            ..
        } => account_consent(
            proofs,
            account,
            consent,
            "__cancel_change",
            &json!({ "change": change }),
        ),
        SystemCmd::CreateApiKey {
            hash,
            record,
            consent,
            then,
            ..
        } => account_consent(
            proofs,
            &record.account,
            consent,
            "__create_api_key",
            &api_key_args(hash, record, then),
        ),
        SystemCmd::RevokeApiKey {
            key_id,
            actor,
            consent,
        } => account_consent(
            proofs,
            actor,
            consent,
            "__revoke_api_key",
            &json!({ "keyId": key_id }),
        ),
        SystemCmd::CreateAccount {
            account,
            invite,
            refresh,
            consent,
            ..
        } => authorize_sign_up(proofs, account, invite.as_ref(), refresh.as_ref(), consent),
        SystemCmd::SetSignCount {
            credential_id,
            count,
            assertion,
        } => authorize_counter(proofs, credential_id, *count, assertion),
        SystemCmd::CreateJointAccount { .. }
        | SystemCmd::AcceptJointAccount { .. }
        | SystemCmd::ApproveJointAction { .. }
        | SystemCmd::WithdrawJointApproval { .. } => joint::authorize(proofs, cmd),
        _ => Ok(None),
    }
}

/// `account`'s passkey consent, not used before, stating `method` on the
/// account (`account:<account>`) with exactly the arguments `stated`.
fn account_consent(
    proofs: &Proofs<'_>,
    account: &str,
    consent: &Value,
    method: &str,
    stated: &Value,
) -> Result<Option<String>, Rejection> {
    let (statement, used) = proofs.fresh(proofs.consent_of(account, consent)?)?;
    proofs.states(&statement, &format!("account:{account}"), method, &|args| {
        args == stated
    })?;
    Ok(Some(used))
}

/// A sign-up: the new passkey's assertion over the whole account and the
/// session it opens, so a node that saw someone's new credential cannot
/// register it first under an account and a release of its own.
fn authorize_sign_up(
    proofs: &Proofs<'_>,
    account: &Account,
    invite: Option<&SignUpRedemption>,
    refresh: Option<&RefreshGrant>,
    consent: &Value,
) -> Result<Option<String>, Rejection> {
    let (statement, used) =
        proofs.fresh(crate::proof::verify_sign_in(consent, &account.passkeys)?)?;
    if let Some(redemption) = invite {
        check_sign_up_invite(proofs.s, account, redemption)?;
    }
    if refresh.is_some_and(|grant| grant.record.account != account.account_id) {
        return Err(CONSENT_FOR_ANOTHER_CHANGE);
    }
    let stated = account_args(account, refresh);
    proofs.states(
        &statement,
        &format!("account:{}", account.account_id),
        "__create_account",
        &|args| *args == stated,
    )?;
    Ok(Some(used))
}

/// An invite at sign-up: the token's key signs it, as a redemption of the new
/// account, so only the node the person gave it to can. Its mark is spent
/// where the account applies (`run_authorized`).
fn check_sign_up_invite(
    state: &SystemState,
    account: &Account,
    redemption: &SignUpRedemption,
) -> Result<(), Rejection> {
    // An organization invite on its tenant group is named by root's routing directory,
    // and admits the account only once the tenant spent a use of it for this account.
    if !state.orgs.invites.contains_key(&redemption.invite_key)
        && !state.sign_up.invites.contains_key(&redemption.invite_key)
    {
        let _org = reserved_org(state, &redemption.invite_key, &account.account_id)?;
    }
    let redeemed = crate::proof::verify_invite_redeem(
        &redemption.invite_key,
        &account.account_id,
        redemption.now,
        &redemption.signature,
    )?;
    if state.used_proofs.contains_key(&redeemed) {
        return Err(REDEMPTION_USED);
    }
    Ok(())
}

/// A counter: an assertion of that passkey carrying it. Only the
/// authenticator signs a counter, so none is set past what it reached.
fn authorize_counter(
    proofs: &Proofs<'_>,
    credential_id: &str,
    count: u32,
    assertion: &Value,
) -> Result<Option<String>, Rejection> {
    let (_, credential) = proofs
        .s
        .account_of_credential(credential_id)
        .ok_or(UNKNOWN_CREDENTIAL)?;
    let assertion: calimero_identity::Assertion =
        serde_json::from_value(assertion.clone()).map_err(|_| NO_ASSERTION)?;
    let carried = calimero_identity::assertion_counter(&credential, &assertion)
        .map_err(|_| ASSERTION_FAILS)?;
    if carried != count {
        return Err(OTHER_COUNTER);
    }
    Ok(None)
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let state = &mut *m.state;
    match cmd {
        SystemCmd::CreateAccount {
            account,
            invite,
            refresh,
            at,
            ..
        } => create_account(state, account, invite, refresh, at),
        SystemCmd::AddPasskey {
            account,
            credential,
            at,
            consent,
        } => add_passkey(state, account, credential, at, &consent),
        SystemCmd::RemovePasskey {
            account,
            credential_id,
            now,
            consent,
        } => remove_passkey(state, &account, &credential_id, now, &consent),
        SystemCmd::CancelAccountChange {
            account,
            change,
            consent,
            at,
        } => cancel_account_change(state, &account, &change, &consent, at),
        SystemCmd::FinishAccountChange {
            account,
            change,
            at,
        } => finish_account_change(state, &account, &change, at),
        SystemCmd::NoteSignIn { record } => {
            note_sign_in(state, &record);
            Ok(Value::Null)
        }
        SystemCmd::SetSignCount {
            credential_id,
            count,
            ..
        } => set_sign_count(state, &credential_id, count),
        SystemCmd::CreateApiKey { hash, record, .. } => create_api_key(state, hash, record),
        SystemCmd::RevokeApiKey { key_id, actor, .. } => {
            let before = state.accounts.api_keys.len();
            state
                .accounts
                .api_keys
                .retain(|_, key| !(key.key_id == key_id && key.account == actor));
            if state.accounts.api_keys.len() == before {
                return Err(NO_SUCH_KEY);
            }
            Ok(Value::Null)
        }
        SystemCmd::SetPasskeyLabel {
            account,
            credential,
            label,
        } => set_passkey_label(state, &account, credential, label),
        cmd @ (SystemCmd::CreateJointAccount { .. }
        | SystemCmd::AcceptJointAccount { .. }
        | SystemCmd::ApproveJointAction { .. }
        | SystemCmd::WithdrawJointApproval { .. }) => joint::apply(state, cmd),
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached accounts::apply"),
    }
}

/// Create an account: the rules it must meet, judged before anything
/// changes, then its passkeys, first session, personal organization and
/// invite redemption.
fn create_account(
    state: &mut SystemState,
    mut account: Account,
    invite: Option<SignUpRedemption>,
    mut refresh: Option<RefreshGrant>,
    at: u64,
) -> Result<Value, Rejection> {
    // The first account waits for genesis: the rules it joins under are
    // fixed before anyone relies on them.
    if state.governance.is_none() && state.accounts.records.is_empty() {
        return Err(CLUSTER_STARTING);
    }
    if state.accounts.records.contains_key(&account.account_id) {
        return Err(ACCOUNT_EXISTS);
    }
    // Only its members make a joint account (`CreateJointAccount`).
    if account.joint.is_some() {
        return Err(CONSENT_FOR_ANOTHER_CHANGE);
    }
    // Judged before anything changes: a refusal leaves no trace.
    let through = account.deployment.clone();
    let admission = state.admits(invite.as_ref(), through.as_deref())?;
    // The deployment offers the app of the site the new passkey is held to, judged on the
    // invite's path too: the account records the deployment either way. A passkey of the
    // cluster's own (no site) was judged by the API alone.
    for site in account.passkey_sites.values() {
        state.deployment_offered_to(through.as_deref(), Some(site))?;
    }
    state.admits_through(through.as_deref(), admission, at)?;
    if state.accounts.records.len() >= state.fleet.quotas.max_accounts as usize {
        return Err(Rejection::quota("accounts"));
    }
    check_new_sign_up(state, &account, refresh.as_ref())?;
    for credential in &account.passkeys {
        let _prev = state
            .accounts
            .credentials
            .insert(credential.id.clone(), account.account_id.clone());
    }
    let waits = state.cluster_brings(Feature::ChangeWaits);
    let added = if waits && account.created_at > 0 {
        account.created_at
    } else {
        at
    };
    stamp_sign_up_times(&mut account, refresh.as_mut(), at, added);
    // The session lives in its session group, where the node puts it
    // (`PutSession`); root records only the sign-in it made.
    let signed_in = refresh.as_ref().and_then(|grant| sign_in_of(&grant.record));
    let id = account.account_id.clone();
    let _prev = state.accounts.records.insert(id.clone(), account);
    state.count_sign_up(through.as_deref(), admission, at);
    state.orgs.account_made(&id);
    if let Some(r) = &invite {
        state.orgs.account_made_by_invite(&r.invite_key);
    }
    if let Some(entry) = signed_in {
        state.record_activity(&id, entry);
    }
    let org = redeem_sign_up_invite(state, &id, admission, invite)?;
    Ok(match org {
        Some(org) => json!({ "accountId": id, "org": org }),
        None => json!({ "accountId": id }),
    })
}

/// What a sign-up adds is new: its passkeys and its first refresh token.
fn check_new_sign_up(
    state: &SystemState,
    account: &Account,
    refresh: Option<&RefreshGrant>,
) -> Result<(), Rejection> {
    for credential in &account.passkeys {
        if state.accounts.credentials.contains_key(&credential.id) {
            return Err(CREDENTIAL_REGISTERED);
        }
    }
    if refresh.is_some_and(|grant| state.sessions.known(&grant.hash)) {
        return Err(REFRESH_ISSUED);
    }
    Ok(())
}

/// The sign-up adds its passkey (`added`) and signs in with it at `at`, the time the entry
/// carries (none: an earlier release's).
fn stamp_sign_up_times(
    account: &mut Account,
    refresh: Option<&mut RefreshGrant>,
    at: u64,
    added: u64,
) {
    account.passkey_times = BTreeMap::new();
    if at == 0 {
        return;
    }
    let signs_in = refresh.is_some();
    for credential in &account.passkeys {
        let mut times = crate::types::PasskeyTimes {
            added_at: Some(added),
            last_sign_in_at: None,
        };
        if signs_in {
            times.signed_in(at);
        }
        let _prev = account.passkey_times.insert(credential.id.clone(), times);
    }
    if let Some(grant) = refresh {
        grant.record.opened_at = at;
    }
}

/// The organization whose tenant-held invite `invite_key` admits sign-up `account_id`: the
/// tenant spent a use of it for this account before the account was created (the
/// redemption registers it a member, and root's mirror of the organization holds it so), so
/// one use admits one account however many sign-ups present the token at once. Root's
/// routing directory (`invite_org`) only names the organization; it admits no one.
///
/// # Errors
/// The invite names no organization root knows, or no use of it was spent for this account.
fn reserved_org(
    state: &SystemState,
    invite_key: &str,
    account_id: &str,
) -> Result<OrgId, Rejection> {
    let org =
        state.orgs.invite_org.get(invite_key).ok_or_else(|| {
            Rejection::sign_up("this invite was used up, revoked or never existed")
        })?;
    if !state
        .orgs
        .records
        .get(org)
        .is_some_and(|o| o.members.contains_key(account_id))
    {
        return Err(Rejection::sign_up(
            "the invite was not redeemed for this account: it was used up, revoked or never existed",
        ));
    }
    Ok(org.clone())
}

/// Spend the invite a sign-up presented: its proof, then an organization's
/// invite (answering the organization) or a sign-up invite.
fn redeem_sign_up_invite(
    state: &mut SystemState,
    account_id: &str,
    admission: Admission,
    invite: Option<SignUpRedemption>,
) -> Result<Option<OrgId>, Rejection> {
    if let Some(redemption) = &invite {
        let _new = state.used_proofs.insert(
            crate::proof::invite_redeem_used(&redemption.invite_key, account_id, redemption.now),
            None,
        );
    }
    match (admission, invite) {
        // A new account is never a member yet: every use is spent, as before
        // the free redemption existed.
        // An invite root holds only in its routing directory lives on its
        // organization's tenant group, which redeems it for the new account.
        (Admission::OrgInvite, Some(redemption))
            if !state.orgs.invites.contains_key(&redemption.invite_key) =>
        {
            Ok(Some(reserved_org(
                state,
                &redemption.invite_key,
                account_id,
            )?))
        }
        (Admission::OrgInvite, Some(redemption)) => Ok(Some(state.redeem_org_invite(
            &redemption.invite_key,
            account_id,
            redemption.now,
        )?)),
        (Admission::SignUpInvite, Some(redemption)) => {
            state.spend_sign_up_invite(&redemption.invite_key);
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Add a passkey not registered anywhere, within the account's ten.
fn add_passkey(
    state: &mut SystemState,
    account: AccountId,
    credential: Credential,
    at: u64,
    consent: &Value,
) -> Result<Value, Rejection> {
    if state.accounts.credentials.contains_key(&credential.id) {
        return Err(CREDENTIAL_REGISTERED);
    }
    let mut record = state
        .accounts
        .records
        .get_mut(&account)
        .ok_or(UNKNOWN_ACCOUNT)?;
    if record.passkeys.len() >= MAX_PASSKEYS {
        return Err(TOO_MANY_PASSKEYS);
    }
    if at > 0 {
        let _prev = record.passkey_times.insert(
            credential.id.clone(),
            crate::types::PasskeyTimes {
                added_at: Some(at),
                last_sign_in_at: None,
            },
        );
    }
    record.passkeys.push(credential.clone());
    drop(record);
    let added = Activity::PasskeyAdded {
        credential_id: credential.id.clone(),
    };
    let _prev = state
        .accounts
        .credentials
        .insert(credential.id, account.clone());
    state.record_change(&account, at, approving_passkey(consent), added);
    Ok(Value::Null)
}

/// Remove a passkey (never the last) with its sessions; with `ChangeWaits` it waits, unless an
/// older passkey removes a new one ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
fn remove_passkey(
    state: &mut SystemState,
    account: &str,
    credential_id: &str,
    now: u64,
    consent: &Value,
) -> Result<Value, Rejection> {
    let by = approving_passkey(consent);
    if !state.cluster_brings(Feature::ChangeWaits)
        || state.outranks_new(account, &by, credential_id, now)
    {
        return drop_passkey(state, account, credential_id, now, by);
    }
    let change = AccountChange::RemovePasskey {
        credential_id: credential_id.to_owned(),
    };
    if state.pending_change(account, &change).is_some() {
        return Err(CHANGE_PENDING);
    }
    let removals = state.passkey_removals_pending(account);
    let record = state.accounts.records.get(account).ok_or(UNKNOWN_ACCOUNT)?;
    if !record
        .passkeys
        .iter()
        .any(|credential| credential.id == credential_id)
    {
        return Err(NO_SUCH_PASSKEY);
    }
    // The passkeys left once every removal under way finishes: never none.
    if record.passkeys.len() <= removals + 1 {
        return Err(LAST_PASSKEY);
    }
    let pending = state.start_change(account, change, by.clone(), now, None);
    let started = Activity::ChangeStarted {
        change: pending.change.clone(),
        ready_at: pending.ready_at,
    };
    state.record_change(account, now, by, started);
    Ok(json!({ "pending": pending }))
}

/// Take a passkey off the account at once (never the last), with every session it opened.
fn drop_passkey(
    state: &mut SystemState,
    account: &str,
    credential_id: &str,
    now: u64,
    by: String,
) -> Result<Value, Rejection> {
    let mut record = state
        .accounts
        .records
        .get_mut(account)
        .ok_or(UNKNOWN_ACCOUNT)?;
    if record.passkeys.len() <= 1 {
        return Err(LAST_PASSKEY);
    }
    if !record
        .passkeys
        .iter()
        .any(|credential| credential.id == credential_id)
    {
        return Err(NO_SUCH_PASSKEY);
    }
    record
        .passkeys
        .retain(|credential| credential.id != credential_id);
    let _gone = record.passkey_times.remove(credential_id);
    let _gone = record.passkey_sites.remove(credential_id);
    drop(record);
    let _prev = state.accounts.credentials.remove(credential_id);
    let sessions: BTreeSet<String> = state
        .sessions
        .refresh
        .values()
        .filter(|token| token.account == account && token.passkey.as_deref() == Some(credential_id))
        .map(|token| token.session)
        .collect();
    for session in sessions {
        state.sessions.revoke(&session, now);
    }
    // A removal under way for it ends with it, and so does every change it approved.
    state.forget_changes(account, |c| {
        c.by == credential_id
            || matches!(&c.change, AccountChange::RemovePasskey { credential_id: id } if id == credential_id)
    });
    let applied = Activity::ChangeApplied {
        change: AccountChange::RemovePasskey {
            credential_id: credential_id.to_owned(),
        },
    };
    state.record_change(account, now, by, applied);
    Ok(Value::Null)
}

/// Cancel a change under way with a passkey not too new for it ([Older passkeys outrank newer ones](https://calimero-network.github.io/core/protocol/identities/#older-passkeys-outrank-newer-ones)).
fn cancel_account_change(
    state: &mut SystemState,
    account: &str,
    change: &AccountChange,
    consent: &Value,
    at: u64,
) -> Result<Value, Rejection> {
    let by = approving_passkey(consent);
    let started_at = state
        .pending_change(account, change)
        .ok_or(NO_CHANGE_PENDING)?
        .started_at;
    if matches!(change, AccountChange::RemovePasskey { credential_id } if *credential_id == by) {
        return Err(CANCELS_OWN_REMOVAL);
    }
    if state.too_new_to_cancel(account, &by, started_at, at) {
        return Err(PASSKEY_TOO_NEW);
    }
    state.forget_changes(account, |c| c.change == *change);
    let cancelled = Activity::ChangeCancelled {
        change: change.clone(),
    };
    state.record_change(account, at, by, cancelled);
    Ok(Value::Null)
}

/// Finish a change under way once its wait passed, judged at `at`: the passkey goes, or the
/// code is replaced or removed.
fn finish_account_change(
    state: &mut SystemState,
    account: &str,
    change: &AccountChange,
    at: u64,
) -> Result<Value, Rejection> {
    let pending = state
        .pending_change(account, change)
        .ok_or(NO_CHANGE_PENDING)?;
    if at < pending.ready_at {
        return Err(CHANGE_NOT_READY);
    }
    match change {
        AccountChange::RemovePasskey { credential_id } => {
            drop_passkey(state, account, credential_id, at, pending.by)
        }
        AccountChange::RecoveryCode => {
            super::recovery::finish_code_change(state, account, pending, at)
        }
    }
}

/// Record a passkey's signature counter. Counters only move forward,
/// whatever order logins committed in; a passkey that does not count (0) has
/// nothing to record.
fn set_sign_count(
    state: &mut SystemState,
    credential_id: &str,
    count: u32,
) -> Result<Value, Rejection> {
    let account = state
        .accounts
        .credentials
        .get(credential_id)
        .ok_or(UNKNOWN_CREDENTIAL)?;
    let mut record = state
        .accounts
        .records
        .get_mut(&account)
        .ok_or(UNKNOWN_ACCOUNT)?;
    let credential = record
        .passkeys
        .iter_mut()
        .find(|credential| credential.id == credential_id)
        .ok_or(UNKNOWN_CREDENTIAL)?;
    if count <= credential.sign_count {
        return Err(STALE_COUNTER);
    }
    credential.sign_count = count;
    Ok(Value::Null)
}

/// Create an API key within the account's room; an upgrade key also fits
/// the upgrade rules ([`SystemState::upgrade_key_fits`]).
fn create_api_key(
    state: &mut SystemState,
    hash: String,
    record: ApiKeyRecord,
) -> Result<Value, Rejection> {
    state.api_key_room(&record.account)?;
    record.app_limits_fit()?;
    if let Some(scope) = &record.upgrades {
        state.upgrade_key_fits(&record, scope)?;
    }
    let id = record.key_id.clone();
    let _prev = state.accounts.api_keys.insert(hash, record);
    Ok(json!({ "keyId": id }))
}

/// A sign-in's mark on its account: the passkey's last sign-in and the
/// activity entry. Where sessions shard, `CreateRefresh` applies on the
/// session's group and root takes this half from a node-written `NoteSignIn`.
pub(super) fn note_sign_in(state: &mut SystemState, record: &RefreshRecord) {
    let mut signed_in = false;
    if let (Some(passkey), Some(mut account), true) = (
        &record.passkey,
        state.accounts.records.get_mut(&record.account),
        record.opened_at > 0,
    ) {
        if account
            .passkeys
            .iter()
            .any(|credential| &credential.id == passkey)
        {
            account
                .passkey_times
                .entry(passkey.clone())
                .or_default()
                .signed_in(record.opened_at);
            signed_in = true;
        }
    }
    if let Some(entry) = sign_in_of(record).filter(|_| signed_in) {
        state.record_activity(&record.account, entry);
    }
}

/// Set (or, empty, clear) a passkey's label, within [`MAX_LABEL_CHARS`].
fn set_passkey_label(
    state: &mut SystemState,
    account: &str,
    credential: String,
    label: String,
) -> Result<Value, Rejection> {
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(LABEL_TOO_LONG);
    }
    let mut record = state
        .accounts
        .records
        .get_mut(account)
        .ok_or(UNKNOWN_ACCOUNT)?;
    if !record.passkeys.iter().any(|known| known.id == credential) {
        return Err(NO_SUCH_PASSKEY);
    }
    if label.is_empty() {
        let _gone = record.passkey_labels.remove(&credential);
    } else {
        let _prev = record.passkey_labels.insert(credential, label);
    }
    Ok(Value::Null)
}

/// The passkey whose consent `consent` is: `authorize` verified it against the account's
/// passkeys before the entry applies. Empty for an entry with no consent (a test's).
pub(super) fn approving_passkey(consent: &Value) -> String {
    serde_json::from_value::<crate::proof::Consent>(consent.clone())
        .map(|c| c.assertion.credential_id)
        .unwrap_or_default()
}

impl SystemState {
    /// When `account`'s passkey `credential` was added (Unix seconds); 0 when unknown (one
    /// added before the node kept the time), which ranks it oldest.
    #[must_use]
    pub fn passkey_added_at(&self, account: &str, credential: &str) -> u64 {
        self.accounts
            .records
            .get(account)
            .and_then(|a| a.passkey_times.get(credential).and_then(|t| t.added_at))
            .unwrap_or(0)
    }

    /// Whether the passkey was added within [`ACCOUNT_CHANGE_DELAY_SECS`] before `at`, the one
    /// the account was created with never ([Older passkeys outrank newer ones](https://calimero-network.github.io/core/protocol/identities/#older-passkeys-outrank-newer-ones)).
    #[must_use]
    pub fn newly_added(&self, account: &str, credential: &str, at: u64) -> bool {
        let added = self.passkey_added_at(account, credential);
        let Some(record) = self.accounts.records.get(account) else {
            return false;
        };
        let created_with = added == record.created_at
            && record.passkeys.first().is_some_and(|c| c.id == credential);
        !created_with && at < added.saturating_add(ACCOUNT_CHANGE_DELAY_SECS)
    }

    /// A passkey's rank, lower being older: when it was added, then its place in the list;
    /// `None` for one the account does not hold.
    fn passkey_rank(&self, account: &str, credential: &str) -> Option<(u64, usize)> {
        let record = self.accounts.records.get(account)?;
        let index = record.passkeys.iter().position(|c| c.id == credential)?;
        Some((self.passkey_added_at(account, credential), index))
    }

    /// Whether `approver` removes `target` at once: `target` was added within the wait, after
    /// `approver`.
    fn outranks_new(&self, account: &str, approver: &str, target: &str, at: u64) -> bool {
        self.newly_added(account, target, at)
            && match (
                self.passkey_rank(account, approver),
                self.passkey_rank(account, target),
            ) {
                (Some(a), Some(t)) => a < t,
                _ => false,
            }
    }

    /// Whether passkey `by` is too new to cancel what started at `started_at`, judged at `at`:
    /// added within the wait, or after it started.
    fn too_new_to_cancel(&self, account: &str, by: &str, started_at: u64, at: u64) -> bool {
        self.newly_added(account, by, at) || self.passkey_added_at(account, by) > started_at
    }

    /// `account`'s `change` under way.
    #[must_use]
    pub fn pending_change(&self, account: &str, change: &AccountChange) -> Option<PendingChange> {
        let all = self.accounts.changes.get(account)?;
        all.iter().find(|c| c.change == *change).cloned()
    }

    /// How many passkey removals `account` has under way.
    fn passkey_removals_pending(&self, account: &str) -> usize {
        let removal = |c: &&PendingChange| matches!(c.change, AccountChange::RemovePasskey { .. });
        self.accounts
            .changes
            .get(account)
            .map_or(0, |all| all.iter().filter(removal).count())
    }

    /// Record `change` of `account` as under way from `at`, approved by passkey `by`; a code
    /// replacement names its new key.
    pub(super) fn start_change(
        &mut self,
        account: &str,
        change: AccountChange,
        by: String,
        at: u64,
        recovery_key: Option<String>,
    ) -> PendingChange {
        let pending = PendingChange {
            change,
            by,
            started_at: at,
            ready_at: at.saturating_add(ACCOUNT_CHANGE_DELAY_SECS),
            recovery_key,
        };
        self.accounts
            .changes
            .entry(account.to_owned())
            .or_default()
            .push(pending.clone());
        pending
    }

    /// Drop the changes of `account` under way that `gone` names, and the account's row once
    /// none is left.
    pub(super) fn forget_changes(&mut self, account: &str, gone: impl Fn(&PendingChange) -> bool) {
        let Some(all) = self.accounts.changes.get_mut(account) else {
            return;
        };
        all.retain(|c| !gone(c));
        if all.is_empty() {
            let _gone = self.accounts.changes.remove(account);
        }
    }

    /// Records `what` in `account`'s activity at `at`, done by passkey `by`, where
    /// `ChangeWaits` is active.
    pub(super) fn record_change(&mut self, account: &str, at: u64, by: String, what: Activity) {
        if self.cluster_brings(Feature::ChangeWaits) {
            let entry = ActivityEntry {
                at,
                passkey: by,
                what,
            };
            self.record_activity(account, entry);
        }
    }

    /// Whether the cluster's sign-up policy lets an account in with `invite`
    /// (none, an organization invite or a cluster sign-up invite), and how.
    /// `open` takes anyone, `deployments` a sign-up through a deployment
    /// (whose own setting judges it, [`Self::admits_through`]) or an invite,
    /// `invite` an invite of either kind, `closed` a
    /// cluster sign-up invite only. An invite presented is checked whatever
    /// the policy: unknown, expired or used up is a refusal, never an account
    /// created without it.
    ///
    /// # Errors
    /// The refusal ([`RejectionKind::SignUpRefused`]).
    pub fn admits(
        &self,
        invite: Option<&SignUpRedemption>,
        deployment: Option<&str>,
    ) -> Result<Admission, Rejection> {
        self.admits_key(invite.map(|r| (r.invite_key.as_str(), r.now)), deployment)
    }

    /// Spend one use of a cluster sign-up invite; the last use removes it.
    fn spend_sign_up_invite(&mut self, invite_key: &str) {
        let Some(i) = self.sign_up.invites.get_mut(invite_key) else {
            return;
        };
        i.uses_left = i.uses_left.saturating_sub(1);
        if i.uses_left == 0 {
            let _gone = self.sign_up.invites.remove(invite_key);
        }
    }
}
