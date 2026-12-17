//! System commands for account and organization recovery.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either
//! is one call to a function of its own, in the order of the arms, and each
//! refusal of this area's own rules is a named [`Rejection`] below.
//!
//! This area owns its tables ([`Recovery`]): the recovery codes, the account recoveries under
//! way and the recovery disk's backup keys.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::*;
use crate::proof::verify_consent;
use crate::system::cluster_version::Feature;
use crate::types::SecurityEvent;

/// The recovery area's tables. [`SystemState`] holds them flattened (`recovery`), so the
/// state's rows and its JSON are what they were when these were its own fields: each keeps its
/// row name (`recovery_keys`, `account_recoveries`, `backup_keys`).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recovery {
    /// Recovery codes: the code's public key ([`crate::proof::recovery_key`],
    /// hex) -> the account it recovers. At most one per account; the code
    /// itself is never logged. Stored as the state's `recovery_keys` field was, and left out
    /// when empty, so state from before reads and writes as it did.
    #[serde(
        rename = "recoveryKeys",
        default,
        skip_serializing_if = "rows::skip::empty_map"
    )]
    pub codes: TrackedMap<String, AccountId>,
    /// Account recoveries under way, by account: the passkey the start
    /// logged and when it may finish ([Account recovery](https://calimero-network.github.io/core/protocol/identities/#account-recovery)). At
    /// most one per account. Stored as the state's `account_recoveries` field was, and left
    /// out when empty, as `codes`.
    #[serde(
        rename = "accountRecoveries",
        default,
        skip_serializing_if = "rows::skip::empty_map"
    )]
    pub pending: TrackedMap<AccountId, crate::types::PendingAccountRecovery>,
    /// The public keys the recovery disk encrypts backups to, by
    /// [`BackupHolder::key`] (`SetBackupKey`): whoever upgrades an app holds
    /// the key that opens its backups ([`SystemState::backup_holder`]). Left
    /// out when empty, so state from before reads and writes as it did.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub backup_keys: TrackedMap<String, BackupKey>,
}

impl Recovery {
    /// Read `store`: each map as it holds it ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.codes = TrackedMap::load(store, "recovery_keys");
        self.pending = TrackedMap::load(store, "account_recoveries");
        self.backup_keys = TrackedMap::load(store, "backup_keys");
    }

    /// Hand the changed keys of each map to `store` ([`SystemState::flush`]).
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.codes.flush("recovery_keys", store);
        self.pending.flush("account_recoveries", store);
        self.backup_keys.flush("backup_keys", store);
    }

    /// Every row of these maps, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.codes.write_all("recovery_keys", out);
        self.pending.write_all("account_recoveries", out);
        self.backup_keys.write_all("backup_keys", out);
    }
}

/// What an organization recovery's start answers: when it started and when it may finish
/// (Unix seconds).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryStarted {
    pub started_at: u64,
    pub ready_at: u64,
}

/// What an organization recovery's finish answers: the organization and the owners it replaced.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryFinished {
    pub org: OrgId,
    pub previous_owners: Vec<AccountId>,
}

// This area's refusals. Each is `400 REJECTED`, the kind the bare message it
// names was answered with; the message is what a client reads.

/// An account recovery's start whose code signature was spent before.
const RECOVERY_USED: Rejection =
    Rejection::new(RejectionKind::Rejected, "that recovery was used already");
/// An account recovery's finish whose session is not for the new passkey.
const SESSION_FOR_ANOTHER_PASSKEY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the session is for another passkey",
);
/// An organization recovery's start whose signature was spent before.
const RECOVERY_SIGNATURE_USED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "that recovery signature was used already",
);
/// A recovery code another account holds.
const CODE_IN_USE: Rejection =
    Rejection::new(RejectionKind::Rejected, "that recovery code is in use");
/// Removing a recovery code from an account that has none.
const NO_CODE_SET: Rejection = Rejection::new(RejectionKind::Rejected, "no recovery code is set");
/// An imported pinned app with no floor that parses and no release version to set one from.
const UNFLOORED_IMPORT: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an imported pinned app has neither a floor nor a release version that parses",
);
/// An import of a package governed by an organization this cluster does not hold, or whose key
/// is bound here to another.
const GOVERNING_ORG_NOT_HERE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a package's governing organization is not on this cluster, or its key is bound to another",
);
/// An imported app's release that does not ship its bundle as this cluster holds the package.
const RELEASE_NOT_SHIPPED_HERE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an imported app's release does not ship its bundle on this cluster",
);
/// An organization recovery started for its owner.
const OWNS_ALREADY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "that account owns the organization already",
);
/// An import whose slice is not the holder's, or whose key is malformed.
const NOT_THE_HOLDERS_SLICE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the slice is not that holder's, or its key is malformed",
);
/// An imported app outside the slice, here already, or on unknown replicas.
const BAD_IMPORTED_APP: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an imported app is not the slice's, is here already, or names unknown replicas",
);

/// Judge the proof a command of this area carries ([`super::authorize`]).
///
/// [Account recovery](https://calimero-network.github.io/core/protocol/identities/#account-recovery): making and removing a
/// code, and cancelling a recovery, are the account's own passkey consent;
/// starting is the code key's signature over the new passkey; finishing is
/// that new passkey's sign-in assertion over the session it opens.
/// Organization recovery: setting the key and cancelling are the owner's
/// passkey consent, finishing the recovering account's; starting is the
/// recovery key's signature, checked against the key the organization holds
/// now, so a rotated key's signatures are refused.
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        SystemCmd::SetAccountRecoveryKey {
            account,
            recovery_key,
            consent,
            ..
        } => passkey_consent(
            proofs,
            account,
            consent,
            &format!("account:{account}"),
            "__set_recovery",
            &json!({ "recoveryKey": recovery_key }),
        ),
        SystemCmd::RemoveAccountRecoveryKey {
            account, consent, ..
        } => passkey_consent(
            proofs,
            account,
            consent,
            &format!("account:{account}"),
            "__remove_recovery",
            &json!({}),
        ),
        SystemCmd::StartAccountRecovery {
            recovery_key,
            account,
            credential,
            at,
            signature,
        } => authorize_account_recovery_start(
            proofs,
            recovery_key,
            account,
            credential,
            *at,
            signature,
        ),
        SystemCmd::CancelAccountRecovery {
            account,
            credential_id,
            consent,
            ..
        } => passkey_consent(
            proofs,
            account,
            consent,
            &format!("account:{account}"),
            "__cancel_recovery",
            &json!({ "credentialId": credential_id }),
        ),
        SystemCmd::FinishAccountRecovery {
            account,
            refresh,
            consent,
            ..
        } => authorize_account_recovery_finish(proofs, account, refresh, consent),
        SystemCmd::SetRecoveryKey {
            org,
            public_key,
            actor,
            consent,
            ..
        } => passkey_consent(
            proofs,
            actor,
            consent,
            &format!("org:{org}"),
            "__set_recovery_key",
            &json!({ "publicKey": public_key }),
        ),
        SystemCmd::StartRecovery {
            org,
            account,
            nonce,
            signature,
            ..
        } => authorize_recovery_start(proofs, org, account, nonce, signature),
        SystemCmd::CancelRecovery {
            org,
            account,
            actor,
            consent,
        } => passkey_consent(
            proofs,
            actor,
            consent,
            &format!("org:{org}"),
            "__cancel_recovery",
            &json!({ "account": account }),
        ),
        SystemCmd::FinishRecovery {
            org,
            actor,
            consent,
            ..
        } => passkey_consent(
            proofs,
            actor,
            consent,
            &format!("org:{org}"),
            "__finish_recovery",
            &json!({ "org": org }),
        ),
        SystemCmd::CancelRecoveryKeyChange {
            org,
            actor,
            consent,
        } => passkey_consent(
            proofs,
            actor,
            consent,
            &format!("org:{org}"),
            "__cancel_recovery_key_change",
            &json!({}),
        ),
        SystemCmd::SetBackupKey {
            holder,
            public_key,
            actor,
            proof,
            ..
        } => authorize_backup_key(proofs, holder, public_key, actor, proof),
        // The cluster admits an import with the operator's signature over
        // exactly its files.
        SystemCmd::ImportHolder {
            holder,
            slice_sha256,
            apps,
            proof,
            ..
        } => {
            let (statement, used) = proofs.fresh(proofs.operator(proof)?)?;
            let stated = import_holder_args(holder, slice_sha256, apps);
            proofs.states(&statement, "cluster", "__recover_holder", &|args| {
                *args == stated
            })?;
            Ok(Some(used))
        }
        _ => Ok(None),
    }
}

/// `actor`'s passkey consent, not used before, stating `method` on `subject`
/// with exactly the arguments `stated`.
fn passkey_consent(
    proofs: &Proofs<'_>,
    actor: &str,
    consent: &Value,
    subject: &str,
    method: &str,
    stated: &Value,
) -> Result<Option<String>, Rejection> {
    let (statement, used) = proofs.fresh(proofs.consent_of(actor, consent)?)?;
    proofs.states(&statement, subject, method, &|args| args == stated)?;
    Ok(Some(used))
}

/// The code's key signs an account recovery's start: only a node the person
/// typed the code into can make it, never one that only saw the log.
fn authorize_account_recovery_start(
    proofs: &Proofs<'_>,
    recovery_key: &str,
    account: &str,
    credential: &Credential,
    at: u64,
    signature: &str,
) -> Result<Option<String>, Rejection> {
    let state = proofs.s;
    if state.recovery.codes.get(recovery_key).map(String::as_str) != Some(account) {
        return Err(UNKNOWN_RECOVERY_CODE.into());
    }
    let used = crate::proof::verify_recover(recovery_key, account, credential, at, signature)?;
    if state.used_proofs.contains_key(&used) {
        return Err(RECOVERY_USED);
    }
    Ok(Some(used))
}

/// The passkey the start logged signs the session the finish opens, as any
/// sign-in does (`CreateRefresh`): user verified, over a challenge stating
/// that refresh token, for that passkey, unbound.
fn authorize_account_recovery_finish(
    proofs: &Proofs<'_>,
    account: &str,
    refresh: &RefreshGrant,
    consent: &Value,
) -> Result<Option<String>, Rejection> {
    let pending = proofs
        .s
        .recovery
        .pending
        .get(account)
        .ok_or(NO_ACCOUNT_RECOVERY_PENDING)?;
    let new = std::slice::from_ref(&pending.credential);
    let (statement, used) = proofs.fresh(verify_consent(consent, new)?)?;
    if refresh.record.account != account
        || refresh.record.passkey.as_deref() != Some(pending.credential.id.as_str())
        || refresh.record.app.is_some()
    {
        return Err(SESSION_FOR_ANOTHER_PASSKEY);
    }
    let stated = sign_in_args(&refresh.hash, &refresh.record, &[]);
    proofs.states(&statement, "session", "__sign_in", &|args| *args == stated)?;
    Ok(Some(used))
}

/// An organization recovery's start: the recovery key the organization holds
/// now signs it.
fn authorize_recovery_start(
    proofs: &Proofs<'_>,
    org: &str,
    account: &str,
    nonce: &str,
    signature: &str,
) -> Result<Option<String>, Rejection> {
    let state = proofs.s;
    let key = state
        .orgs
        .records
        .get(org)
        .ok_or(NO_SUCH_ORG)?
        .recovery
        .as_ref()
        .ok_or(NO_RECOVERY_KEY)?;
    let used = crate::proof::verify_recovery(&key.public_key, org, account, nonce, signature)?;
    if state.used_proofs.contains_key(&used) {
        return Err(RECOVERY_SIGNATURE_USED);
    }
    Ok(Some(used))
}

/// A backup key: the operator's signature for the operator's own, else the
/// actor's passkey; either over the key it sets. Who may set which holder's
/// is judged at apply, on the state then.
fn authorize_backup_key(
    proofs: &Proofs<'_>,
    holder: &BackupHolder,
    public_key: &str,
    actor: &str,
    proof: &Value,
) -> Result<Option<String>, Rejection> {
    let (statement, used) = if *holder == BackupHolder::Operator {
        proofs.fresh(proofs.operator(proof)?)?
    } else {
        proofs.fresh(proofs.consent_of(actor, proof)?)?
    };
    let stated = json!({ "publicKey": public_key });
    proofs.states(&statement, &holder.key(), "__set_backup_key", &|args| {
        *args == stated
    })?;
    Ok(Some(used))
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let state = &mut *m.state;
    match cmd {
        SystemCmd::ImportHolder {
            holder,
            slice,
            public_key,
            seed,
            apps,
            at,
            ..
        } => import_holder(state, holder, *slice, public_key, seed, apps, at),
        SystemCmd::SetBackupKey {
            holder,
            public_key,
            actor,
            at,
            ..
        } => set_backup_key(state, holder, public_key, actor, at),
        SystemCmd::SetAccountRecoveryKey {
            account,
            recovery_key,
            consent,
            at,
        } => set_account_recovery_key(state, account, recovery_key, &consent, at),
        SystemCmd::RemoveAccountRecoveryKey {
            account,
            consent,
            at,
        } => remove_account_recovery_key(state, &account, &consent, at),
        SystemCmd::StartAccountRecovery {
            recovery_key,
            account,
            credential,
            at,
            ..
        } => start_account_recovery(state, &recovery_key, account, credential, at),
        SystemCmd::CancelAccountRecovery {
            account,
            credential_id,
            consent,
            at,
        } => cancel_account_recovery(state, &account, &credential_id, &consent, at),
        SystemCmd::FinishAccountRecovery {
            account,
            at,
            refresh,
            consent,
        } => finish_account_recovery(state, account, at, refresh, consent),
        SystemCmd::SetRecoveryKey {
            org,
            public_key,
            at,
            actor,
            ..
        } => set_recovery_key(state, &org, public_key, at, &actor),
        SystemCmd::StartRecovery {
            org, account, at, ..
        } => start_recovery(state, &org, account, at),
        SystemCmd::CancelRecovery {
            org,
            account,
            actor,
            ..
        } => cancel_recovery(state, &org, &account, &actor),
        SystemCmd::FinishRecovery { org, at, actor, .. } => finish_recovery(state, org, at, actor),
        SystemCmd::CancelRecoveryKeyChange { org, actor, .. } => {
            cancel_recovery_key_change(state, &org, &actor)
        }
        SystemCmd::FinishRecoveryKeyChange { org, actor, at } => {
            finish_recovery_key_change(state, &org, &actor, at)
        }
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached recovery::apply"),
    }
}

/// Set a holder's backup key: well formed, by whoever may set that holder's.
fn set_backup_key(
    state: &mut SystemState,
    holder: BackupHolder,
    public_key: String,
    actor: AccountId,
    at: u64,
) -> Result<Value, Rejection> {
    if !backup_key_fits(&public_key) {
        return Err(BAD_BACKUP_KEY.into());
    }
    if !state.may_set_backup_key(&holder, &actor) {
        return Err(NOT_BACKUP_HOLDER.into());
    }
    let key = BackupKey {
        holder: holder.clone(),
        public_key,
        set_at: at,
        set_by: actor,
    };
    let _prev = state.recovery.backup_keys.insert(holder.key(), key);
    Ok(Value::Null)
}

/// Set an account's recovery code, one per account (a new one replaces the
/// old), never one another account holds. Where `ChangeWaits` is active, replacing a code
/// waits ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait));
/// the first code does not.
fn set_account_recovery_key(
    state: &mut SystemState,
    account: AccountId,
    recovery_key: String,
    consent: &Value,
    at: u64,
) -> Result<Value, Rejection> {
    if !state.accounts.records.contains_key(&account) {
        return Err(UNKNOWN_ACCOUNT);
    }
    if state.recovery.codes.contains_key(&recovery_key)
        || code_pending_anywhere(state, &recovery_key)
    {
        return Err(CODE_IN_USE);
    }
    let by = super::accounts::approving_passkey(consent);
    let has_code = state
        .recovery
        .codes
        .values()
        .any(|holder| *holder == account);
    if has_code && state.cluster_brings(Feature::ChangeWaits) {
        return start_code_change(state, &account, Some(recovery_key), by, at);
    }
    state.recovery.codes.retain(|_, holder| *holder != account);
    let _prev = state.recovery.codes.insert(recovery_key, account.clone());
    let event = if has_code {
        SecurityEvent::RecoveryCodeReplaced
    } else {
        SecurityEvent::RecoveryCodeSet
    };
    state.record_alert(&account, at, by, event);
    Ok(Value::Null)
}

/// Remove an account's recovery code; where `ChangeWaits` is active, once the wait passed.
fn remove_account_recovery_key(
    state: &mut SystemState,
    account: &str,
    consent: &Value,
    at: u64,
) -> Result<Value, Rejection> {
    if !state
        .recovery
        .codes
        .values()
        .any(|holder| holder == account)
    {
        return Err(NO_CODE_SET);
    }
    let by = super::accounts::approving_passkey(consent);
    if state.cluster_brings(Feature::ChangeWaits) {
        return start_code_change(state, account, None, by, at);
    }
    state.recovery.codes.retain(|_, holder| holder != account);
    state.record_alert(account, at, by, SecurityEvent::RecoveryCodeRemoved);
    Ok(Value::Null)
}

/// Whether a code change under way for any account would set `recovery_key`.
fn code_pending_anywhere(state: &SystemState, recovery_key: &str) -> bool {
    state.accounts.changes.values().any(|changes| {
        changes
            .code
            .as_ref()
            .is_some_and(|code| code.recovery_key.as_deref() == Some(recovery_key))
    })
}

/// Start replacing (`Some`) or removing (`None`) an account's code: one change at a time.
fn start_code_change(
    state: &mut SystemState,
    account: &str,
    recovery_key: Option<String>,
    by: Option<String>,
    at: u64,
) -> Result<Value, Rejection> {
    let mut changes = state
        .accounts
        .changes
        .get(account)
        .cloned()
        .unwrap_or_default();
    if changes.code.is_some() {
        return Err(CHANGE_PENDING);
    }
    let removal = recovery_key.is_none();
    let ready_at = at.saturating_add(crate::types::ACCOUNT_CHANGE_DELAY_SECS);
    changes.code = Some(crate::types::PendingCodeChange {
        recovery_key,
        by: by.clone().unwrap_or_default(),
        started_at: at,
        ready_at,
    });
    let view = changes
        .views()
        .into_iter()
        .find(|v| v.credential_id.is_none());
    let _prev = state.accounts.changes.insert(account.to_owned(), changes);
    state.record_alert(
        account,
        at,
        by,
        SecurityEvent::RecoveryCodeChangePending { ready_at, removal },
    );
    Ok(json!({ "pending": view }))
}

/// Finish a code change whose wait passed (`FinishAccountChange`): the new code replaces the
/// account's, or none removes it.
pub(super) fn finish_code_change(
    state: &mut SystemState,
    account: &str,
    recovery_key: Option<String>,
    at: u64,
) -> Result<Value, Rejection> {
    if recovery_key.as_ref().is_some_and(|key| {
        state
            .recovery
            .codes
            .get(key)
            .is_some_and(|holder| holder != account)
    }) {
        return Err(CODE_IN_USE);
    }
    state.forget_change(account, &crate::types::AccountChange::RecoveryCode);
    state.recovery.codes.retain(|_, holder| holder != account);
    let event = match recovery_key {
        Some(key) => {
            let _prev = state.recovery.codes.insert(key, account.to_owned());
            SecurityEvent::RecoveryCodeReplaced
        }
        None => SecurityEvent::RecoveryCodeRemoved,
    };
    state.record_alert(account, at, None, event);
    Ok(Value::Null)
}

/// Cancel the recovery under way for `account` that would add `credential_id`: a passkey the
/// account holds; where `PasskeyRank` is active, not one added within the change wait, and
/// where `RecoveryBeatsNewerCancel` is, not one added after the recovery started
/// ([Older passkeys outrank newer ones](https://calimero-network.github.io/core/protocol/identities/#older-passkeys-outrank-newer-ones)).
fn cancel_account_recovery(
    state: &mut SystemState,
    account: &str,
    credential_id: &str,
    consent: &Value,
    at: u64,
) -> Result<Value, Rejection> {
    let Some(pending) = state
        .recovery
        .pending
        .get(account)
        .filter(|pending| pending.credential.id == credential_id)
        .cloned()
    else {
        return Err(NO_ACCOUNT_RECOVERY_PENDING.into());
    };
    let by = super::accounts::approving_passkey(consent).unwrap_or_default();
    if state.cluster_brings(Feature::PasskeyRank) && state.newly_added(account, &by, at) {
        return Err(PASSKEY_TOO_NEW);
    }
    if state.cluster_brings(Feature::RecoveryBeatsNewerCancel)
        && state.passkey_added_at(account, &by) > pending.started_at
    {
        return Err(PASSKEY_TOO_NEW);
    }
    let _gone = state.recovery.pending.remove(account);
    state.record_alert(
        account,
        at,
        Some(by),
        SecurityEvent::RecoveryCancelled {
            credential_id: credential_id.to_owned(),
        },
    );
    Ok(Value::Null)
}

/// Start an account recovery with its code, which it spends: one at a time
/// per account, with a passkey registered nowhere.
fn start_account_recovery(
    state: &mut SystemState,
    recovery_key: &str,
    account: AccountId,
    credential: Credential,
    at: u64,
) -> Result<Value, Rejection> {
    if state.recovery.codes.get(recovery_key) != Some(&account) {
        return Err(UNKNOWN_RECOVERY_CODE.into());
    }
    if !state.accounts.records.contains_key(&account) {
        return Err(UNKNOWN_ACCOUNT);
    }
    // One at a time: a code holder cannot replace a pending recovery with
    // their own, nor stack a second.
    if state.recovery.pending.contains_key(&account) {
        return Err(ACCOUNT_RECOVERY_PENDING);
    }
    if state.accounts.credentials.contains_key(&credential.id)
        || state
            .recovery
            .pending
            .values()
            .any(|pending| pending.credential.id == credential.id)
    {
        return Err(CREDENTIAL_REGISTERED);
    }
    // Single use, whether it finishes or is cancelled.
    let _spent = state.recovery.codes.remove(recovery_key);
    let pending = crate::types::PendingAccountRecovery {
        credential,
        started_at: at,
        ready_at: at.saturating_add(crate::types::RECOVERY_DELAY_SECS),
    };
    let out = json!(pending.view(&account));
    let started = SecurityEvent::RecoveryStarted {
        credential_id: pending.credential.id.clone(),
        ready_at: pending.ready_at,
    };
    let _prev = state.recovery.pending.insert(account.clone(), pending);
    state.record_alert(&account, at, None, started);
    Ok(out)
}

/// Finish an account recovery once it is ready: the new passkey joins the
/// account and opens the session, and whoever holds the lost devices keeps no
/// session nor API key.
fn finish_account_recovery(
    state: &mut SystemState,
    account: AccountId,
    at: u64,
    refresh: RefreshGrant,
    consent: Value,
) -> Result<Value, Rejection> {
    let pending = state
        .recovery
        .pending
        .get(&account)
        .ok_or(NO_ACCOUNT_RECOVERY_PENDING)?;
    if at < pending.ready_at {
        return Err(RECOVERY_NOT_READY);
    }
    if state
        .accounts
        .credentials
        .contains_key(&pending.credential.id)
    {
        return Err(CREDENTIAL_REGISTERED);
    }
    if state.sessions.known(&refresh.hash) {
        return Err(REFRESH_ISSUED);
    }
    let mut credential = pending.credential.clone();
    // The finish's assertion moved the passkey's counter: the next sign-in
    // must count past it.
    if let Some(count) = serde_json::from_value::<crate::proof::Consent>(consent)
        .ok()
        .and_then(|proof| calimero_identity::assertion_counter(&credential, &proof.assertion).ok())
    {
        credential.sign_count = credential.sign_count.max(count);
    }
    let mut record = state
        .accounts
        .records
        .get_mut(&account)
        .ok_or(UNKNOWN_ACCOUNT)?;
    // Not held to the 10-passkey cap: a person who lost every passkey of a
    // full account must still get back in. Each recovery spends a code a
    // passkey approved, so this grows by one per code at most.
    record.passkeys.push(credential.clone());
    // Added and signed in with when the session opened (none: a finish an
    // earlier release logged).
    let opened = refresh.record.opened_at;
    if opened > 0 {
        let mut times = crate::types::PasskeyTimes {
            added_at: Some(opened),
            last_sign_in_at: None,
        };
        times.signed_in(opened);
        let _prev = record.passkey_times.insert(credential.id.clone(), times);
    }
    drop(record);
    let added = credential.id.clone();
    let _prev = state
        .accounts
        .credentials
        .insert(credential.id, account.clone());
    let _done = state.recovery.pending.remove(&account);
    // What the lost devices left under way ends with them.
    if state.cluster_brings(Feature::ChangeWaits) {
        let _gone = state.accounts.changes.remove(&account);
    }
    let revoked = state.revoke_account_sessions(&account, at);
    let keys_before = state.accounts.api_keys.len();
    state
        .accounts
        .api_keys
        .retain(|_, key| key.account != account);
    let revoked_keys = keys_before - state.accounts.api_keys.len();
    if let Some(entry) = sign_in_of(&refresh.record) {
        state.record_activity(&account, entry);
    }
    state.record_alert(
        &account,
        at,
        None,
        SecurityEvent::RecoveryFinished {
            credential_id: added,
        },
    );
    // The session lives in its session group, where the node puts it
    // (`PutSession`).
    Ok(json!({
        "accountId": account,
        "revoked": revoked,
        "revokedApiKeys": revoked_keys,
    }))
}

/// Set (or, with none, remove) an organization's recovery key: its owner's, and never
/// removed while the organization owns a deployment that needs one. A new key, or none,
/// ends a recovery under way with the old one. Where `ChangeWaits` is active, replacing or
/// removing a key the organization holds waits
/// ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).
fn set_recovery_key(
    state: &mut SystemState,
    org: &str,
    public_key: Option<String>,
    at: u64,
    actor: &str,
) -> Result<Value, Rejection> {
    let keeps_key = public_key.is_none() && !state.may_remove_recovery(org);
    let waits = state.cluster_brings(Feature::ChangeWaits);
    let recovery = public_key
        .clone()
        .map(|key| recovery_key_of(key, at))
        .transpose()?;
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if organization.role(actor) != Some(OrgRole::Owner) {
        return Err(OWNER_ONLY_RECOVERY.into());
    }
    if keeps_key {
        return Err(RECOVERY_KEY_REQUIRED);
    }
    if let Some(current) = organization.recovery.as_mut().filter(|_| waits) {
        if current.rotation.is_some() {
            return Err(CHANGE_PENDING);
        }
        let rotation = crate::types::PendingKeyChange {
            public_key,
            by: actor.to_owned(),
            started_at: at,
            ready_at: at.saturating_add(crate::types::RECOVERY_KEY_CHANGE_DELAY_SECS),
        };
        let out = json!({ "pending": rotation });
        current.rotation = Some(rotation);
        return Ok(out);
    }
    organization.recovery = recovery;
    Ok(Value::Null)
}

/// Cancel the rotation or removal of an organization's recovery key under way: its owner's.
fn cancel_recovery_key_change(
    state: &mut SystemState,
    org: &str,
    actor: &str,
) -> Result<Value, Rejection> {
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if organization.role(actor) != Some(OrgRole::Owner) {
        return Err(OWNER_ONLY_RECOVERY.into());
    }
    let recovery = organization
        .recovery
        .as_mut()
        .filter(|r| r.rotation.is_some())
        .ok_or(NO_CHANGE_PENDING)?;
    recovery.rotation = None;
    Ok(Value::Null)
}

/// Finish the rotation or removal of an organization's recovery key once its wait passed,
/// judged at `at`: its owner's. The new key, or none, ends a recovery under way with the old.
fn finish_recovery_key_change(
    state: &mut SystemState,
    org: &str,
    actor: &str,
    at: u64,
) -> Result<Value, Rejection> {
    let may_remove = state.may_remove_recovery(org);
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if organization.role(actor) != Some(OrgRole::Owner) {
        return Err(OWNER_ONLY_RECOVERY.into());
    }
    let rotation = organization
        .recovery
        .as_ref()
        .and_then(|r| r.rotation.clone())
        .ok_or(NO_CHANGE_PENDING)?;
    if at < rotation.ready_at {
        return Err(CHANGE_NOT_READY);
    }
    if rotation.public_key.is_none() && !may_remove {
        return Err(RECOVERY_KEY_REQUIRED);
    }
    organization.recovery = rotation
        .public_key
        .map(|key| recovery_key_of(key, at))
        .transpose()?;
    Ok(Value::Null)
}

/// Start an organization's recovery for an account not its owner, under its
/// recovery key, one at a time.
fn start_recovery(
    state: &mut SystemState,
    org: &str,
    account: AccountId,
    at: u64,
) -> Result<Value, Rejection> {
    if !state.accounts.records.contains_key(&account) {
        return Err(UNKNOWN_ACCOUNT);
    }
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if organization.role(&account) == Some(OrgRole::Owner) {
        return Err(OWNS_ALREADY);
    }
    let recovery = organization.recovery.as_mut().ok_or(NO_RECOVERY_KEY)?;
    if recovery.pending.is_some() {
        return Err(RECOVERY_PENDING);
    }
    let pending = crate::types::PendingRecovery {
        account,
        started_at: at,
        ready_at: at.saturating_add(crate::types::RECOVERY_DELAY_SECS),
    };
    let out = json!(RecoveryStarted {
        started_at: pending.started_at,
        ready_at: pending.ready_at,
    });
    recovery.pending = Some(pending);
    Ok(out)
}

/// Cancel an organization's recovery for `account`: its owner's.
fn cancel_recovery(
    state: &mut SystemState,
    org: &str,
    account: &str,
    actor: &str,
) -> Result<Value, Rejection> {
    let organization = state.orgs.records.get_mut(org).ok_or(NO_SUCH_ORG)?;
    if organization.role(actor) != Some(OrgRole::Owner) {
        return Err(OWNER_ONLY_RECOVERY.into());
    }
    let recovery = organization.recovery.as_mut().ok_or(NO_RECOVERY_KEY)?;
    if recovery
        .pending
        .as_ref()
        .map(|pending| pending.account.as_str())
        != Some(account)
    {
        return Err(NO_RECOVERY_PENDING.into());
    }
    recovery.pending = None;
    Ok(Value::Null)
}

/// Finish an organization's recovery once it is ready: the recovering
/// account becomes its owner, the previous owners leave it, and their apps in
/// it move to the new owner.
fn finish_recovery(
    state: &mut SystemState,
    org: OrgId,
    at: u64,
    actor: AccountId,
) -> Result<Value, Rejection> {
    if !state.accounts.records.contains_key(&actor) {
        return Err(UNKNOWN_ACCOUNT);
    }
    let organization = state.orgs.records.get_mut(&org).ok_or(NO_SUCH_ORG)?;
    let recovery = organization.recovery.as_mut().ok_or(NO_RECOVERY_KEY)?;
    let Some(pending) = recovery
        .pending
        .as_ref()
        .filter(|pending| pending.account == actor)
    else {
        return Err(NO_RECOVERY_PENDING.into());
    };
    if at < pending.ready_at {
        return Err(RECOVERY_NOT_READY);
    }
    recovery.pending = None;
    // A key change the previous owner started ends with their ownership.
    recovery.rotation = None;
    let previous: Vec<AccountId> = organization
        .members
        .iter()
        .filter(|(_, role)| **role == OrgRole::Owner)
        .map(|(member, _)| member.clone())
        .collect();
    for owner in &previous {
        drop_member_rows(organization, owner);
    }
    let _prev = organization.members.insert(actor.clone(), OrgRole::Owner);
    // The previous owner's apps in the organization reach their owner
    // whatever the membership: they move with it.
    let mut reassigned = Vec::new();
    for (id, app) in state.apps.records.iter_mut() {
        if app.org == org && previous.contains(&app.owner) {
            app.owner.clone_from(&actor);
            reassigned.push(id.clone());
        }
    }
    for app in &reassigned {
        state.forget_app_origins(app);
        state.forget_operator_grants(&Grantee::App(app.clone()));
    }
    Ok(json!(RecoveryFinished {
        org,
        previous_owners: previous,
    }))
}

/// Every row `account` holds in the organization and its teams.
fn drop_member_rows(organization: &mut Org, account: &str) {
    let _prev = organization.members.remove(account);
    let _caps = organization.capabilities.remove(account);
    let _meta = organization.member_metadata.remove(account);
    let _all = organization.all_apps.remove(account);
    for team in organization.teams.values_mut() {
        let _prev = team.members.remove(account);
        let _was = team.read_only.remove(account);
        let _caps = team.capabilities.remove(account);
    }
}

/// Apply `ImportHolder` (see it): all of it or nothing.
fn import_holder(
    state: &mut SystemState,
    holder: BackupHolder,
    slice: HolderSlice,
    public_key: String,
    seed: u64,
    apps: Vec<ImportedApp>,
    at: u64,
) -> Result<Value, Rejection> {
    check_importable(state, &holder, &slice, &public_key)?;
    if slice
        .packages
        .values()
        .any(PackageRecord::has_handover_state)
        && !state.cluster_brings(super::cluster_version::Feature::PackageHandover)
    {
        return Err(super::packages::HANDOVER_NOT_ACTIVE);
    }
    check_imported_apps(state, &slice, seed, &apps)?;
    // A passkey another account here holds would sign in as either.
    let incoming: Vec<&SliceAccount> = slice
        .accounts
        .iter()
        .filter(|account| !state.accounts.records.contains_key(&account.account_id))
        .collect();
    if incoming
        .iter()
        .flat_map(|account| account.passkeys.iter())
        .any(|credential| state.accounts.credentials.contains_key(&credential.id))
    {
        return Err(ALREADY_HERE.into());
    }
    let mut pins = BTreeMap::new();
    for app in &apps {
        let record = &slice.apps[&app.app_id];
        if !state.packages.bundles.contains_key(&record.bundle)
            && !slice.bundles.contains_key(&record.bundle)
        {
            return Err(RESTORE_BUNDLE_GONE.into());
        }
        let _prev = pins.insert(app.app_id.clone(), imported_lineage(state, &slice, record)?);
        if !imported_release_ships(state, &slice, record) {
            return Err(RELEASE_NOT_SHIPPED_HERE);
        }
    }
    let slice_org = slice.org.as_ref().map(|o| o.org_id.as_str());
    let governed_by_unknown_org = |p: &PackageRecord| {
        p.governing_org.as_deref().is_some_and(|g| {
            let here = state.orgs.records.contains_key(g) || Some(g) == slice_org;
            let bound = state.publisher_of_signer(&p.signer_id);
            !here || bound.is_some_and(|b| b != g)
        })
    };
    if slice
        .packages
        .iter()
        .filter(|(name, _)| !state.packages.records.contains_key(*name))
        .any(|(_, p)| governed_by_unknown_org(p))
    {
        return Err(GOVERNING_ORG_NOT_HERE);
    }
    // Checked: from here nothing is refused.
    for (hash, bundle) in &slice.bundles {
        if !state.packages.bundles.contains_key(hash) {
            let _prev = state.packages.bundles.insert(hash.clone(), bundle.clone());
        }
    }
    add_imported_accounts(state, &incoming);
    for (name, mut package) in slice.packages {
        if !state.packages.records.contains_key(&name) {
            if let Some(retired) = state.packages.retired_handovers.remove(&name) {
                package.handovers = package.generation().max(retired);
            }
            let _new = state.packages.records.insert(name, package);
        }
    }
    if let Some(org) = slice.org {
        let org_id = org.org_id.clone();
        let _prev = state.orgs.records.insert(org_id.clone(), org);
        super::orgs::bind_tenant_group(state, &org_id);
    }
    let mut groups = Vec::new();
    for app in apps {
        let mut record = slice.apps[&app.app_id].clone();
        record.lineage = pins.remove(&app.app_id).flatten();
        let group = state.apps.next_group.max(1) + 1;
        *state.apps.next_group = group;
        record.group = group;
        record.replicas = app.replicas;
        record.restore = Some(crate::types::PendingRestore {
            seed: Some(seed),
            source: Some(app.source),
        });
        groups.push(json!({ "app": app.app_id, "group": group }));
        let _prev = state.apps.records.insert(app.app_id, record);
    }
    let key = BackupKey {
        holder: holder.clone(),
        public_key,
        set_at: at,
        set_by: OPERATOR.to_owned(),
    };
    let _prev = state.recovery.backup_keys.insert(holder.key(), key);
    let mut answer = json!({ "apps": groups });
    let locked = locked_passkeys(state, &incoming);
    if !locked.is_empty() {
        answer["lockedPasskeys"] = json!(locked);
    }
    Ok(answer)
}

/// The accounts `incoming` brought whose recorded passkey sites this cluster does not hold (a
/// site's registration or deployment is never carried over): those keys sign in nowhere here.
fn locked_passkeys(state: &SystemState, incoming: &[&SliceAccount]) -> Vec<Value> {
    let live = state.live_sites();
    incoming
        .iter()
        .filter_map(|a| {
            let gone: Vec<String> = state
                .accounts
                .records
                .get(&a.account_id)?
                .passkey_sites
                .into_values()
                .filter(|site| !live.contains(site))
                .collect();
            let kinds: BTreeSet<&str> = gone.iter().filter_map(|s| s.split(':').next()).collect();
            (!gone.is_empty())
                .then(|| json!({ "account": a.account_id, "locked": gone.len(), "kinds": kinds }))
        })
        .collect()
}

/// Whether `record`'s release ships its bundle and compute part as this cluster will hold its
/// package (here, else the slice's), under the signer the slice holds it under. A record that
/// names no release is judged by the release its bundle is recorded from, which the slice must
/// carry and, where this cluster records that bundle too, must agree with; a raw bundle passes.
fn imported_release_ships(state: &SystemState, slice: &HolderSlice, record: &AppRecord) -> bool {
    let attributed = |hash: &str| {
        let theirs = slice.bundles.get(hash)?;
        let ours = state.packages.bundles.get(hash).unwrap_or(theirs);
        (ours.package == theirs.package).then_some(theirs.package.clone())
    };
    let r = match &record.release {
        Some(r) => r.clone(),
        None => match attributed(&record.bundle) {
            Some(Some(r)) => r,
            Some(None) => return true,
            None => return false,
        },
    };
    if record
        .compute_bundle
        .as_deref()
        .is_some_and(|c| record.release.is_none() && attributed(c).is_none())
    {
        return false;
    }
    let (Some(theirs), Some(held)) = (
        slice.packages.get(&r.package),
        state
            .packages
            .records
            .get(&r.package)
            .or(slice.packages.get(&r.package)),
    ) else {
        return false;
    };
    let ships = |hash: &str| {
        held.versions
            .get(&r.version)
            .is_some_and(|v| v.parts(&r.package).any(|(h, _)| h == hash))
    };
    held.signed_by(&theirs.signer_id)
        && ships(&record.bundle)
        && record.compute_bundle.as_deref().is_none_or(ships)
}

/// The lineage `record` keeps on import: its own, else its release's as the slice records it,
/// and only where this cluster will hold that package under the same signer.
///
/// # Errors
/// [`OUTSIDE_LINEAGE`] when the package is held under another signer, or by none.
fn imported_lineage(
    state: &SystemState,
    slice: &HolderSlice,
    record: &AppRecord,
) -> Result<Option<AppLineage>, Rejection> {
    let release = record
        .release
        .as_ref()
        .or_else(|| slice.bundles.get(&record.bundle)?.package.as_ref());
    // Pinning as the slice records the release, or as this cluster holds it.
    let pinning = |r: &PackageRef| {
        [
            slice.packages.get(&r.package),
            state.packages.records.get(&r.package),
        ]
        .into_iter()
        .flatten()
        .find(|p| {
            p.versions
                .get(&r.version)
                .is_some_and(|v| !v.lineage.is_free())
        })
        .map(|p| AppLineage {
            package: r.package.clone(),
            signer_id: p.signer_id.clone(),
            floor: r.version.clone(),
        })
    };
    let Some(pin) = record.lineage.clone().or_else(|| release.and_then(pinning)) else {
        return Ok(None);
    };
    if release.is_some_and(|r| r.package != pin.package) {
        return Err(OUTSIDE_LINEAGE);
    }
    let held = state
        .packages
        .records
        .get(&pin.package)
        .or(slice.packages.get(&pin.package));
    let theirs = slice.packages.get(&pin.package);
    if !held.is_some_and(|p| p.signed_by(&pin.signer_id))
        || theirs.is_some_and(|p| !p.signed_by(&pin.signer_id))
    {
        return Err(OUTSIDE_LINEAGE);
    }
    // The release it runs: named, else the newest lineage release shipping its code here.
    let runs = match &record.release {
        Some(r) => r.version.clone(),
        None => held
            .and_then(|p| p.shipping(&record.bundle, record.compute_bundle.as_deref()))
            .ok_or(OUTSIDE_LINEAGE)?,
    };
    let mut pin = pin;
    if let Some(p) = held {
        pin.signer_id.clone_from(&p.signer_id);
    }
    floor_at_least_runs(&mut pin, Some(&runs))?;
    Ok(Some(pin))
}

/// Raise an imported pin's floor to the release the record runs; where the floor is missing or
/// does not parse, that release's version becomes it, and with none that parses the import is
/// refused.
///
/// # Errors
/// [`UNFLOORED_IMPORT`].
fn floor_at_least_runs(pin: &mut AppLineage, runs: Option<&str>) -> Result<(), Rejection> {
    let parses = |v: &str| semver::Version::parse(v).is_ok();
    match runs.filter(|v| parses(v)) {
        Some(v) => pin.raise_floor(v),
        None if !parses(&pin.floor) => return Err(UNFLOORED_IMPORT),
        None => {}
    }
    Ok(())
}

/// An import is of an organization or account this cluster does not hold,
/// where owners upgrade apps, from that holder's slice with a well-formed key.
fn check_importable(
    state: &SystemState,
    holder: &BackupHolder,
    slice: &HolderSlice,
    public_key: &str,
) -> Result<(), Rejection> {
    if *holder == BackupHolder::Operator || state.governance().app_upgrades == Authority::Operator {
        return Err(NOT_IMPORTABLE.into());
    }
    if slice.holder != *holder || !backup_key_fits(public_key) {
        return Err(NOT_THE_HOLDERS_SLICE);
    }
    match holder {
        BackupHolder::Org(org) => {
            if state.orgs.records.contains_key(org)
                || slice.org.as_ref().map(|slice_org| &slice_org.org_id) != Some(org)
            {
                return Err(ALREADY_HERE.into());
            }
        }
        BackupHolder::Account(account) => {
            if state.accounts.records.contains_key(account) {
                return Err(ALREADY_HERE.into());
            }
        }
        BackupHolder::Operator => return Err(NOT_IMPORTABLE.into()),
    }
    Ok(())
}

/// Each imported app is the slice's, new here, named once, seeded from
/// `seed` first, on distinct replica nodes this cluster holds.
fn check_imported_apps(
    state: &SystemState,
    slice: &HolderSlice,
    seed: u64,
    apps: &[ImportedApp],
) -> Result<(), Rejection> {
    let mut seen = BTreeSet::new();
    for app in apps {
        let fits = slice.apps.contains_key(&app.app_id)
            && !state.apps.records.contains_key(&app.app_id)
            && seen.insert(app.app_id.clone())
            && app.replicas.first() == Some(&seed)
            && app.replicas.iter().collect::<BTreeSet<_>>().len() == app.replicas.len()
            && app
                .replicas
                .iter()
                .all(|id| state.replica_node(id).is_some());
        if !fits {
            return Err(BAD_IMPORTED_APP);
        }
    }
    Ok(())
}

/// The site each of `imported`'s passkeys was registered on, as its slice carries it. A slice
/// from before they were kept names none: it carries no origin a site's passkey is told by.
fn imported_sites(imported: &SliceAccount) -> BTreeMap<String, String> {
    let Some(known) = &imported.passkey_sites else {
        return BTreeMap::new();
    };
    imported
        .passkeys
        .iter()
        .filter_map(|c| Some((c.id.clone(), known.get(&c.id)?.clone())))
        .collect()
}

/// The slice's accounts this cluster did not hold, with their passkeys.
fn add_imported_accounts(state: &mut SystemState, incoming: &[&SliceAccount]) {
    for imported in incoming {
        let account = Account {
            account_id: imported.account_id.clone(),
            name: imported.name.clone(),
            created_at: imported.created_at,
            passkeys: imported.passkeys.clone(),
            passkey_labels: BTreeMap::new(),
            aliases: BTreeMap::new(),
            passkey_times: BTreeMap::new(),
            passkey_sites: imported_sites(imported),
        };
        for credential in &imported.passkeys {
            let _prev = state
                .accounts
                .credentials
                .insert(credential.id.clone(), imported.account_id.clone());
        }
        let _prev = state
            .accounts
            .records
            .insert(imported.account_id.clone(), account);
    }
}
