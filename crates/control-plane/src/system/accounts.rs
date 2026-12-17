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
use crate::types::SecurityEvent;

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
    /// change one approved, the last [`crate::types::ACTIVITY_KEPT`]. Shown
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
    /// Each account's changes under way: passkey removals and a code change that finish once
    /// their wait passed (`ChangeWaits`,
    /// [Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
    /// Left out when empty, so state from before reads and writes as it did.
    #[serde(
        rename = "accountChanges",
        default,
        skip_serializing_if = "rows::skip::empty_map"
    )]
    pub changes: TrackedMap<AccountId, crate::types::PendingChanges>,
    /// Each account's security alerts, oldest first, the last [`crate::types::ALERTS_KEPT`]
    /// (`SecurityAlerts`,
    /// [Security alerts](https://calimero-network.github.io/core/protocol/identities/#security-alerts)).
    /// Written at apply from entries that carry their time; left out when empty, as
    /// `activity`.
    #[serde(default, skip_serializing_if = "Rows::is_empty")]
    pub alerts: Rows<AlertRows>,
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

/// [`Accounts::alerts`]'s table.
pub struct AlertRows;
impl rows::Collection for AlertRows {
    const NAME: &'static str = "security_alerts";
    type Key = AccountId;
    type Value = VecDeque<crate::types::SecurityAlert>;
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
        self.records.attach(store.clone());
        self.activity.attach(store.clone());
        self.alerts.attach(store.clone());
        self.credentials.attach(store.clone());
    }

    /// Hand the changed API keys to `store` ([`SystemState::flush`]); the tables wrote theirs
    /// as they changed.
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.api_keys.flush("api_keys", store);
        self.changes.flush("account_changes", store);
    }

    /// Every row of these tables, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.api_keys.write_all("api_keys", out);
        self.changes.write_all("account_changes", out);
        self.records.copy_rows(out);
        self.activity.copy_rows(out);
        self.alerts.copy_rows(out);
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
const ACCOUNT_EXISTS: Rejection = Rejection::new(RejectionKind::Rejected, "account exists");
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
        SystemCmd::CreateApiKey {
            hash,
            record,
            consent,
            ..
        } => create_api_key(state, hash, record, &consent),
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
    // Judged before anything changes: a refusal leaves no trace.
    let admission = state.admits(invite.as_ref())?;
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
    let added = SecurityEvent::PasskeyAdded {
        credential_id: credential.id.clone(),
    };
    record.passkeys.push(credential.clone());
    drop(record);
    let _prev = state
        .accounts
        .credentials
        .insert(credential.id, account.clone());
    let by = approving_passkey(consent);
    state.record_alert(&account, at, by, added);
    Ok(Value::Null)
}

/// Remove a passkey (never the last) with every session it opened: a removed device keeps no
/// session. Where `ChangeWaits` is active it waits instead, unless an older passkey removes one
/// added within the wait (`PasskeyRank`)
/// ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
fn remove_passkey(
    state: &mut SystemState,
    account: &str,
    credential_id: &str,
    now: u64,
    consent: &Value,
) -> Result<Value, Rejection> {
    let by = approving_passkey(consent);
    if !state.cluster_brings(Feature::ChangeWaits) {
        return drop_passkey(state, account, credential_id, now, by);
    }
    let approver = by.clone().unwrap_or_default();
    let at_once = state.cluster_brings(Feature::PasskeyRank)
        && state.outranks_new(account, &approver, credential_id, now);
    if at_once {
        return drop_passkey(state, account, credential_id, now, by);
    }
    let pending = state
        .accounts
        .changes
        .get(account)
        .cloned()
        .unwrap_or_default();
    if pending.passkeys.contains_key(credential_id) {
        return Err(CHANGE_PENDING);
    }
    let record = state.accounts.records.get(account).ok_or(UNKNOWN_ACCOUNT)?;
    if !record
        .passkeys
        .iter()
        .any(|credential| credential.id == credential_id)
    {
        return Err(NO_SUCH_PASSKEY);
    }
    // The passkeys left once every removal under way finishes: never none.
    if record.passkeys.len() <= pending.passkeys.len() + 1 {
        return Err(LAST_PASSKEY);
    }
    let change = crate::types::PendingChange {
        by: approver,
        started_at: now,
        ready_at: now.saturating_add(crate::types::ACCOUNT_CHANGE_DELAY_SECS),
    };
    let ready_at = change.ready_at;
    let mut changes = pending;
    let _prev = changes.passkeys.insert(credential_id.to_owned(), change);
    let view = changes
        .views()
        .into_iter()
        .find(|v| v.credential_id.as_deref() == Some(credential_id));
    let _prev = state.accounts.changes.insert(account.to_owned(), changes);
    state.record_alert(
        account,
        now,
        by,
        SecurityEvent::PasskeyRemovalPending {
            credential_id: credential_id.to_owned(),
            ready_at,
        },
    );
    Ok(json!({ "pending": view }))
}

/// Take a passkey off the account at once (never the last), with every session it opened.
fn drop_passkey(
    state: &mut SystemState,
    account: &str,
    credential_id: &str,
    now: u64,
    by: Option<String>,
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
    state.forget_change(
        account,
        &crate::types::AccountChange::RemovePasskey {
            credential_id: credential_id.to_owned(),
        },
    );
    state.forget_changes_by(account, credential_id);
    state.record_alert(
        account,
        now,
        by,
        SecurityEvent::PasskeyRemoved {
            credential_id: credential_id.to_owned(),
        },
    );
    Ok(Value::Null)
}

/// Cancel a change under way, with a passkey of the account other than one it removes; where
/// `PasskeyRank` is active, one added neither within the wait nor after the change started
/// ([Older passkeys outrank newer ones](https://calimero-network.github.io/core/protocol/identities/#older-passkeys-outrank-newer-ones)).
fn cancel_account_change(
    state: &mut SystemState,
    account: &str,
    change: &crate::types::AccountChange,
    consent: &Value,
    at: u64,
) -> Result<Value, Rejection> {
    use crate::types::AccountChange;
    let by = approving_passkey(consent).unwrap_or_default();
    let pending = state
        .accounts
        .changes
        .get(account)
        .cloned()
        .unwrap_or_default();
    let started_at = match change {
        AccountChange::RemovePasskey { credential_id } => {
            let started = pending
                .passkeys
                .get(credential_id)
                .ok_or(NO_CHANGE_PENDING)?
                .started_at;
            if *credential_id == by {
                return Err(CANCELS_OWN_REMOVAL);
            }
            started
        }
        AccountChange::RecoveryCode => pending.code.as_ref().ok_or(NO_CHANGE_PENDING)?.started_at,
    };
    if state.cluster_brings(Feature::PasskeyRank)
        && state.too_new_to_cancel(account, &by, started_at, at)
    {
        return Err(PASSKEY_TOO_NEW);
    }
    state.forget_change(account, change);
    let event = match change {
        AccountChange::RemovePasskey { credential_id } => SecurityEvent::PasskeyRemovalCancelled {
            credential_id: credential_id.clone(),
        },
        AccountChange::RecoveryCode => SecurityEvent::RecoveryCodeChangeCancelled,
    };
    state.record_alert(account, at, Some(by), event);
    Ok(Value::Null)
}

/// Finish a change under way once its wait passed, judged at `at`: the passkey goes, or the
/// code is replaced or removed.
fn finish_account_change(
    state: &mut SystemState,
    account: &str,
    change: &crate::types::AccountChange,
    at: u64,
) -> Result<Value, Rejection> {
    use crate::types::AccountChange;
    let pending = state
        .accounts
        .changes
        .get(account)
        .cloned()
        .unwrap_or_default();
    match change {
        AccountChange::RemovePasskey { credential_id } => {
            let ready_at = pending
                .passkeys
                .get(credential_id)
                .ok_or(NO_CHANGE_PENDING)?
                .ready_at;
            if at < ready_at {
                return Err(CHANGE_NOT_READY);
            }
            drop_passkey(state, account, credential_id, at, None)
        }
        AccountChange::RecoveryCode => {
            let code = pending.code.ok_or(NO_CHANGE_PENDING)?;
            if at < code.ready_at {
                return Err(CHANGE_NOT_READY);
            }
            super::recovery::finish_code_change(state, account, code.recovery_key, at)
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
    consent: &Value,
) -> Result<Value, Rejection> {
    state.api_key_room(&record.account)?;
    if let Some(scope) = &record.upgrades {
        state.upgrade_key_fits(&record, scope)?;
    }
    let id = record.key_id.clone();
    let account = record.account.clone();
    let _prev = state.accounts.api_keys.insert(hash, record);
    // The time is the consent's: the key's record carries none.
    let made = serde_json::from_value::<crate::proof::Consent>(consent.clone())
        .ok()
        .map(|c| (c.assertion.credential_id, c.at));
    if let Some((passkey, at)) = made {
        state.record_alert(
            &account,
            at,
            Some(passkey),
            SecurityEvent::ApiKeyCreated { key_id: id.clone() },
        );
    }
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
/// passkeys before the entry applies. None for an entry with no consent (a test's).
pub(super) fn approving_passkey(consent: &Value) -> Option<String> {
    serde_json::from_value::<crate::proof::Consent>(consent.clone())
        .ok()
        .map(|c| c.assertion.credential_id)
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

    /// Whether `account`'s passkey `credential` was added within
    /// [`crate::types::ACCOUNT_CHANGE_DELAY_SECS`] before `at`; never the one the account was
    /// created with, which no one added to it (it stamps the account's creation time)
    /// ([Older passkeys outrank newer ones](https://calimero-network.github.io/core/protocol/identities/#older-passkeys-outrank-newer-ones)).
    #[must_use]
    pub fn newly_added(&self, account: &str, credential: &str, at: u64) -> bool {
        let added = self.passkey_added_at(account, credential);
        let created = self
            .accounts
            .records
            .get(account)
            .map_or(0, |a| a.created_at);
        added > created && at < added.saturating_add(crate::types::ACCOUNT_CHANGE_DELAY_SECS)
    }

    /// A passkey's rank, lower being older: when it was added, then its place among the
    /// account's passkeys (which keep the order they were added in). `None` for one the
    /// account does not hold.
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

    /// Drop `change` from `account`'s changes under way, and the account's row once none is
    /// left.
    pub(super) fn forget_change(&mut self, account: &str, change: &crate::types::AccountChange) {
        let Some(changes) = self.accounts.changes.get_mut(account) else {
            return;
        };
        match change {
            crate::types::AccountChange::RemovePasskey { credential_id } => {
                let _gone = changes.passkeys.remove(credential_id);
            }
            crate::types::AccountChange::RecoveryCode => changes.code = None,
        }
        if changes.is_empty() {
            let _gone = self.accounts.changes.remove(account);
        }
    }

    /// Drop every change under way for `account` that passkey `by` approved.
    fn forget_changes_by(&mut self, account: &str, by: &str) {
        let Some(changes) = self.accounts.changes.get_mut(account) else {
            return;
        };
        changes.passkeys.retain(|_, change| change.by != by);
        if changes.code.as_ref().is_some_and(|code| code.by == by) {
            changes.code = None;
        }
        if changes.is_empty() {
            let _gone = self.accounts.changes.remove(account);
        }
    }

    /// Records a security alert for `account` at `at`, approved by passkey `by` (none for a
    /// recovery code's or a finish's), where `SecurityAlerts` is active; none at time 0 (an
    /// earlier release's entry) or for an account the state does not hold.
    pub(super) fn record_alert(
        &mut self,
        account: &str,
        at: u64,
        by: Option<String>,
        what: SecurityEvent,
    ) {
        if !self.cluster_brings(Feature::SecurityAlerts)
            || !self.accounts.records.contains_key(account)
        {
            return;
        }
        crate::types::record_alert(
            &mut self.accounts.alerts.entry(account.to_owned()).or_default(),
            crate::types::SecurityAlert {
                at,
                passkey: by,
                what,
            },
        );
    }

    /// Whether the cluster's sign-up policy lets an account in with `invite`
    /// (none, an organization invite or a cluster sign-up invite), and how.
    /// `open` takes anyone, `invite` an invite of either kind, `closed` a
    /// cluster sign-up invite only. An invite presented is checked whatever
    /// the policy: unknown, expired or used up is a refusal, never an account
    /// created without it.
    ///
    /// # Errors
    /// The refusal ([`RejectionKind::SignUpRefused`]).
    pub fn admits(&self, invite: Option<&SignUpRedemption>) -> Result<Admission, Rejection> {
        self.admits_key(invite.map(|r| (r.invite_key.as_str(), r.now)))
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
