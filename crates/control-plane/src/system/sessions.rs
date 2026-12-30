//! System commands for sessions: refresh tokens, their exchange, reuse and revocation.
//!
//! This area owns its tables ([`Sessions`]): the live refresh tokens, the exchanged ones kept
//! for reuse detection, and the revoked sessions. Other areas reach them through [`Sessions`]'s
//! methods. [`authorize`] judges the proof each command carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either is one call to a
//! function of its own, and each refusal of this area's own rules is a named [`Rejection`] below.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::*;

/// What `RevokeAllSessions` answers: how many sessions ended.
#[derive(Debug, Serialize, Deserialize)]
pub struct SessionsRevoked {
    pub revoked: usize,
}

// This area's refusals. Each but `REFRESH_EXCHANGED` is `400 REJECTED`, the kind the bare
// message it names was answered with; the message is what a client reads.

/// An exchange of a refresh token the cluster does not hold.
const UNKNOWN_REFRESH_TOKEN: Rejection =
    Rejection::new(RejectionKind::Rejected, "unknown refresh token");
/// A reused token bound to a holder key, without a proof by that key, or with one that does not
/// verify at the entry's time.
const NO_HOLDER_PROOF: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this refresh token is bound to a device key: a reuse ends its session only with that key's proof",
);
/// An exchange the log took already, sent again because its answer was lost.
pub const REFRESH_EXCHANGED: Rejection = Rejection::new(
    RejectionKind::RefreshExchanged,
    "this exchange was made already",
);
/// An exchange of a refresh token recorded without a key.
const REFRESH_WITHOUT_KEY: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this refresh token has no key; sign in again",
);
/// An exchange whose new token continues another session than the old one's.
const OTHER_SESSION: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "the exchange is for another session",
);
/// An exchange of a token past its expiry, or of another account's.
const REFRESH_EXPIRED: Rejection = Rejection::new(RejectionKind::Rejected, "refresh token expired");
/// An exchange in a revoked session.
const SESSION_REVOKED: Rejection = Rejection::new(RejectionKind::Rejected, "session revoked");

/// A session opening an app its passkey did not approve it to open.
const APP_NOT_APPROVED: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "this session's passkey did not approve opening that app",
);
/// A session opened for another account, passkey or browser session than the one opening it, one
/// not bound to a holder key, one that opens others in turn, or one that outlives a new token.
const NOT_AN_OPENED_SESSION: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "an opened app's session continues the one that opened it, bound to the app's own device key",
);

/// A move that carries a token of another session or account than the one it moves.
const NOT_ONE_SESSION: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a move carries the tokens of one session of one account",
);

/// How long a revoked session is remembered: past every token it could have
/// minted (sessions live 15 minutes), with room for clock differences.
pub const REVOKED_SESSION_KEEP_SECS: u64 = 60 * 60;

/// The most exchanged refresh tokens a session keeps for reuse detection, once the cluster
/// version brings `IndexedSessions`. A token exchanged earlier than the latest this many
/// is refused as unknown when presented again, rather than revoking its session: refused either
/// way, it only no longer ends the session. Without a bound, a session refreshed every hour keeps
/// one record per exchange for the tokens' 30 days, about 700 for one in steady use, held by every
/// replica of its group.
pub const MAX_ROTATED_PER_SESSION: usize = 8;

/// The most live tokens a session holds, its own and the apps' it opened: past it, the opened
/// one closest to its expiry goes, and that app signs in or is opened again.
pub const MAX_TOKENS_PER_SESSION: usize = 32;

/// How long an expired live token stays: a day, so that a node whose clock runs up to a day ahead
/// has no valid one forgotten.
pub(super) const EXPIRED_TOKEN_KEEP_SECS: u64 = 24 * 60 * 60;

/// The live tokens one command looks at for expired ones ([`Sessions::forget_expired`]).
const TOKENS_CHECKED: usize = 32;

/// The [`Rotated::seq`] of the mark a move leaves ([`move_session`]): never dropped to make room.
const MARK_SEQ: u64 = u64::MAX;

/// The sessions area's tables. [`SystemState`] holds them flattened (`sessions`), so the
/// state's rows and its JSON are what they were when these were its own fields: each keeps its
/// row name (`refresh`, `revokedSessions`, `revokedAt`, `rotatedRefresh`, `rotatedSeq`).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sessions {
    /// Live refresh tokens: hash -> record, indexed by account and by session.
    pub refresh: Rows<RefreshRows>,
    /// The sessions revoked and not yet forgotten: a token of one stops verifying.
    pub revoked_sessions: TrackedSet<String>,
    /// When each session in `revoked_sessions` was revoked (Unix seconds), indexed by that
    /// time, so a prune forgets the ones no token can still outlive by reading only them.
    #[serde(default)]
    pub revoked_at: Rows<RevokedAtRows>,
    /// Refresh tokens already exchanged (hash -> whose session, until when), indexed by
    /// session (in the order they were exchanged) and by expiry: a second use is a stolen
    /// token, and revokes the session. From `IndexedSessions` on, each holds only what that
    /// judgement reads (account, session, expiry, holder key: [`SystemState::note_rotated`]),
    /// and a session keeps its latest [`MAX_ROTATED_PER_SESSION`].
    #[serde(default)]
    pub rotated_refresh: Rows<RotatedRows>,
    /// The order of the last exchanged token noted in `rotated_refresh`: each one's `seq`,
    /// which orders a session's exchanged tokens oldest first. Left out when 0.
    #[serde(default, skip_serializing_if = "rows::skip::zero")]
    pub rotated_seq: Tracked<u64>,
    /// The live token `Sessions::forget_expired` looked at last. Left out when `None`.
    #[serde(default, skip_serializing_if = "rows::skip::none")]
    pub refresh_checked: Tracked<Option<String>>,
}

/// [`Sessions::refresh`]'s table: refresh token hash -> record, indexed by account and by
/// session, so an account's or a session's tokens are a range of the index. A record is led
/// by its token hash's hash, the key a refresh reads it by; each index by its owner's
/// ([`rows::owned`]).
pub struct RefreshRows;
impl rows::Collection for RefreshRows {
    const NAME: &'static str = "refresh";
    type Key = String;
    type Value = RefreshRecord;
    /// Every refresh, and every request a refresh token's session makes, reads its record.
    const CACHED: usize = 1024;
    const INDEXES: &'static [calimero_collections::table::FieldSet] = &[
        ("account", &["account#", "account"]),
        ("session", &["session#", "session"]),
    ];
    const FAMILY: Option<shard::Family> = Some(shard::Family::Sessions);
    fn field(value: &RefreshRecord, field: &str) -> KeyPart {
        match field {
            "account#" => rows::lead(shard::Family::Accounts, &value.account),
            "account" => KeyPart::Str(value.account.clone()),
            "session#" => rows::lead(shard::Family::Sessions, &value.session),
            _ => KeyPart::Str(value.session.clone()),
        }
    }
}

/// An exchanged refresh token as [`Sessions::rotated_refresh`] keeps it: its record and
/// the order it was exchanged in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rotated {
    pub seq: u64,
    pub record: RefreshRecord,
}

/// [`Sessions::rotated_refresh`]'s table: exchanged token hash -> record, indexed by
/// session in the order they were exchanged (what bounds a session's) and by expiry (what a
/// prune forgets).
pub struct RotatedRows;
impl rows::Collection for RotatedRows {
    const NAME: &'static str = "rotatedRefresh";
    type Key = String;
    type Value = Rotated;
    const INDEXES: &'static [calimero_collections::table::FieldSet] = &[
        ("session", &["session#", "session", "seq"]),
        ("expiry", &["expiry"]),
    ];
    const FAMILY: Option<shard::Family> = Some(shard::Family::Sessions);
    fn field(value: &Rotated, field: &str) -> KeyPart {
        match field {
            "session#" => rows::lead(shard::Family::Sessions, &value.record.session),
            "session" => KeyPart::Str(value.record.session.clone()),
            "seq" => KeyPart::Int(value.seq.into()),
            _ => KeyPart::Int(value.record.expires_at.into()),
        }
    }
}

/// [`Sessions::revoked_at`]'s table: a revoked session -> when it was revoked (Unix seconds),
/// indexed by that time, so the revocations old enough to forget are a range of the index.
pub struct RevokedAtRows;
impl rows::Collection for RevokedAtRows {
    const NAME: &'static str = "revokedAt";
    type Key = String;
    type Value = u64;
    const INDEXES: &'static [calimero_collections::table::FieldSet] = &[("at", &["at"])];
    const FAMILY: Option<shard::Family> = Some(shard::Family::Sessions);
    fn field(value: &u64, _field: &str) -> KeyPart {
        KeyPart::Int((*value).into())
    }
}

/// What an exchanged token's record keeps from `IndexedSessions` on: the account, the
/// session, its expiry and its holder key, which reuse detection reads; the rest (its passkey,
/// package, origin, registration, signing key, opening time) is the live token's business and is
/// dropped, so the record serializes small.
fn rotated_only(mut record: RefreshRecord) -> RefreshRecord {
    record.passkey = None;
    record.app = None;
    record.origin = None;
    record.registration = String::new();
    record.key = String::new();
    record.opened_at = 0;
    record.opens = BTreeSet::new();
    record
}

/// Judge the proof a command of this area carries ([`super::authorize`]).
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        SystemCmd::CreateRefresh {
            hash,
            record,
            consent,
            then,
        } => authorize_sign_in(proofs, hash, record, consent, then),
        SystemCmd::UseRefresh {
            old_hash,
            new_hash,
            record,
            now,
            signature,
        } => authorize_exchange(proofs, old_hash, new_hash, record, *now, signature),
        SystemCmd::OpenAppSession {
            from,
            hash,
            record,
            now,
            signature,
        } => authorize_opening(proofs, from, hash, record, *now, signature),
        SystemCmd::RefreshReused {
            hash,
            now,
            holder_proof,
            ..
        } => authorize_reuse(proofs, hash, *now, holder_proof.as_ref()),
        _ => Ok(None),
    }
}

/// A sign-in: the assertion it took, by the passkey the session names, over
/// a challenge that states this refresh token.
fn authorize_sign_in(
    proofs: &Proofs<'_>,
    hash: &str,
    record: &RefreshRecord,
    consent: &Value,
    then: &[crate::types::SignInFollowUp],
) -> Result<Option<String>, Rejection> {
    let passkey: Vec<Credential> = proofs
        .s
        .accounts
        .records
        .get(&record.account)
        .ok_or(UNKNOWN_ACCOUNT)?
        .passkeys
        .iter()
        .filter(|credential| record.passkey.as_deref() == Some(credential.id.as_str()))
        .cloned()
        .collect();
    let (statement, used) = proofs.fresh(crate::proof::verify_sign_in(consent, &passkey)?)?;
    let stated = sign_in_args(hash, record, then);
    proofs.states(&statement, "session", "__sign_in", &|args| *args == stated)?;
    Ok(Some(used))
}

/// An exchange: the old token's key, over the new token and the session it
/// continues, which stays the old one's.
fn authorize_exchange(
    proofs: &Proofs<'_>,
    old_hash: &str,
    new_hash: &str,
    record: &RefreshRecord,
    now: u64,
    signature: &str,
) -> Result<Option<String>, Rejection> {
    let live = &proofs.s.sessions.refresh;
    let Some(old) = live.get(old_hash) else {
        // Only the node that made the new token can name it: this very exchange, sent again.
        let made = live
            .get(new_hash)
            .is_some_and(|new| new.session == record.session && new.key == record.key);
        return Err(if made {
            REFRESH_EXCHANGED
        } else {
            UNKNOWN_REFRESH_TOKEN
        });
    };
    if old.key.is_empty() {
        return Err(REFRESH_WITHOUT_KEY);
    }
    if old.account != record.account
        || old.session != record.session
        || old.passkey != record.passkey
        || old.app != record.app
        || old.origin != record.origin
        // A session bound to a holder key stays bound to it: no node drops the binding
        // (or binds an unbound one) in an exchange.
        || old.holder != record.holder
        || old.registration != record.registration
        // The passkey approved these; an exchange only gives some up.
        || !record.opens.is_subset(&old.opens)
    {
        return Err(OTHER_SESSION);
    }
    let message = crate::proof::refresh_use_message(
        old_hash,
        new_hash,
        &record.key,
        &record.session,
        record.expires_at,
        now,
    );
    crate::proof::verify_refresh_use(&old.key, &message, signature)?;
    Ok(None)
}

/// Another app's session, opened by the holder of the live token `from`: an app the session's
/// passkey approved, in the same session, signed with that token's key.
fn authorize_opening(
    proofs: &Proofs<'_>,
    from: &str,
    hash: &str,
    record: &RefreshRecord,
    now: u64,
    signature: &str,
) -> Result<Option<String>, Rejection> {
    let opener = proofs
        .s
        .sessions
        .refresh
        .get(from)
        .ok_or(UNKNOWN_REFRESH_TOKEN)?;
    if opener.key.is_empty() {
        return Err(REFRESH_WITHOUT_KEY);
    }
    if !record
        .app
        .as_ref()
        .is_some_and(|app| opener.opens.contains(app))
    {
        return Err(APP_NOT_APPROVED);
    }
    if opener.account != record.account
        || opener.session != record.session
        || opener.passkey != record.passkey
        || opener.opened_at != record.opened_at
        || opener.holder.is_none()
        || record.holder.is_none()
        || record.key.is_empty()
        || !record.opens.is_empty()
        || record.expires_at > now.saturating_add(record.ttl())
    {
        return Err(NOT_AN_OPENED_SESSION);
    }
    let message = crate::proof::open_app_message(from, hash, record, now);
    crate::proof::verify_refresh_use(&opener.key, &message, signature)?;
    Ok(None)
}

/// A reuse of a token bound to a holder key: that key's proof for the token, at the entry's
/// time. Unbound tokens, and tokens the state does not hold (refused at apply), need none.
fn authorize_reuse(
    proofs: &Proofs<'_>,
    hash: &str,
    now: u64,
    holder_proof: Option<&crate::types::HolderProof>,
) -> Result<Option<String>, Rejection> {
    let Some(holder) = proofs.s.sessions.rotated(hash).and_then(|r| r.holder) else {
        return Ok(None);
    };
    let proof = holder_proof.ok_or(NO_HOLDER_PROOF)?;
    crate::proof::verify_refresh_holder(&holder, hash, proof.at, &proof.signature, now)
        .map_err(|_| NO_HOLDER_PROOF)?;
    Ok(None)
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let state = &mut *m.state;
    match cmd {
        SystemCmd::CreateRefresh { hash, record, .. } => create_refresh(state, hash, record),
        SystemCmd::UseRefresh {
            old_hash,
            new_hash,
            record,
            now,
            ..
        } => use_refresh(state, old_hash, new_hash, record, now),
        SystemCmd::OpenAppSession {
            from,
            hash,
            record,
            now,
            ..
        } => open_app_session(state, &from, hash, record, now),
        SystemCmd::PutSession {
            hash,
            record,
            exchanged,
        } => put_session(state, hash, record, exchanged),
        SystemCmd::MoveSession { session, tokens } => {
            let moved = move_session(&mut state.sessions, &session, tokens)?;
            Ok(json!({ "moved": moved }))
        }
        SystemCmd::RefreshReused { hash, now, .. } => {
            refresh_reused(&mut state.sessions, &hash, now)
        }
        SystemCmd::RevokeSession {
            session,
            actor,
            now,
        } => revoke_session(state, &session, &actor, now),
        SystemCmd::RevokeAllSessions { actor, now } => revoke_all(state, &actor, now),
        SystemCmd::RevokeShardSessions {
            actor,
            now,
            passkey: Some(passkey),
            ..
        } => revoke_passkey_sessions(&mut state.sessions, &actor, &passkey, now),
        SystemCmd::RevokeShardSessions { actor, now, .. } => revoke_all(state, &actor, now),
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached sessions::apply"),
    }
}

/// Record a sign-in's refresh token. Its passkey's last sign-in is when the
/// session opened (unknown in an earlier release's entry).
fn create_refresh(
    state: &mut SystemState,
    hash: String,
    record: RefreshRecord,
) -> Result<Value, Rejection> {
    if state.sessions.known(&hash) {
        return Err(REFRESH_ISSUED);
    }
    super::accounts::note_sign_in(state, &record);
    let now = record.opened_at;
    state.sessions.insert(hash, record);
    state.forget_expired_sign_ins(now);
    Ok(Value::Null)
}

/// Exchange a refresh token for a new one in the same session: an unexpired
/// token of the same account, in a session not revoked.
fn use_refresh(
    state: &mut SystemState,
    old_hash: String,
    new_hash: String,
    mut record: RefreshRecord,
    now: u64,
) -> Result<Value, Rejection> {
    if state.sessions.known(&new_hash) {
        return Err(REFRESH_ISSUED);
    }
    let old = state
        .sessions
        .remove(&old_hash)
        .ok_or(UNKNOWN_REFRESH_TOKEN)?;
    if old.expires_at <= now || old.account != record.account {
        return Err(REFRESH_EXPIRED);
    }
    if state.sessions.is_revoked(&old.session) {
        return Err(SESSION_REVOKED);
    }
    // The session opened when its first token did, whatever the exchange
    // states (an earlier release's states none).
    record.opened_at = old.opened_at;
    state.note_rotated(old_hash, old);
    state.sessions.insert(new_hash, record);
    state.prune_sessions(now);
    Ok(Value::Null)
}

/// Keep an opened app's token beside its session's ([`authorize_opening`]), at most
/// [`MAX_TOKENS_PER_SESSION`] of them.
fn open_app_session(
    state: &mut SystemState,
    from: &str,
    hash: String,
    record: RefreshRecord,
    now: u64,
) -> Result<Value, Rejection> {
    let sessions = &mut state.sessions;
    if sessions.known(&hash) {
        return Err(REFRESH_ISSUED);
    }
    let opener = sessions.refresh.get(from).ok_or(UNKNOWN_REFRESH_TOKEN)?;
    if opener.expires_at <= now {
        return Err(REFRESH_EXPIRED);
    }
    if sessions.is_revoked(&opener.session) {
        return Err(SESSION_REVOKED);
    }
    let mut opened = sessions.refresh.find(
        "session",
        &rows::owned(shard::Family::Sessions, &opener.session),
        None,
        None,
    );
    let over = (opened.len() + 1).saturating_sub(MAX_TOKENS_PER_SESSION);
    opened.retain(|(held, _)| held != from);
    opened.sort_by(|(a, x), (b, y)| (x.expires_at, a).cmp(&(y.expires_at, b)));
    for (oldest, _) in opened.into_iter().take(over) {
        let _gone = sessions.remove(&oldest);
    }
    sessions.insert(hash, record);
    state.forget_expired_sign_ins(now);
    Ok(Value::Null)
}

/// A session group's copy of a session root opened or exchanged (`PutSession`). A session this
/// group revoked stays out, and a token it knows is not put again.
fn put_session(
    state: &mut SystemState,
    hash: String,
    record: RefreshRecord,
    exchanged: bool,
) -> Result<Value, Rejection> {
    if !state.sessions.known(&hash) && !state.sessions.is_revoked(&record.session) {
        if exchanged {
            state.note_rotated(hash, record);
        } else {
            let now = record.opened_at;
            state.sessions.insert(hash, record);
            state.forget_expired_sign_ins(now);
        }
    }
    Ok(Value::Null)
}

/// Take every token of a session only root holds (`MoveSession`), and a mark that outlasts them:
/// however the session goes on or ends, these then hold something of it while root's copy lasts,
/// so it moves once. Whether it moved.
fn move_session(
    sessions: &mut Sessions,
    session: &str,
    tokens: Vec<(String, RefreshRecord)>,
) -> Result<bool, Rejection> {
    let one =
        |(_, r): &(String, RefreshRecord)| r.session == session && r.account == tokens[0].1.account;
    if !tokens.iter().all(one) {
        return Err(NOT_ONE_SESSION);
    }
    if sessions.holds(session) {
        return Ok(false);
    }
    let Some((hash, record)) = moved_mark(session, tokens.iter().map(|(_, r)| r)) else {
        return Ok(false);
    };
    let mark = Rotated {
        seq: MARK_SEQ,
        record: rotated_only(record),
    };
    let _new = sessions.rotated_refresh.insert(hash, mark);
    for (hash, record) in tokens {
        sessions.insert(hash, record);
    }
    Ok(true)
}

/// An exchanged token, no real one's hash (which has no colon), by which a group remembers
/// `session` for longer than root's `copies` of it last, by more than two nodes' clocks differ.
/// `None` without a copy.
#[must_use]
pub fn moved_mark<'a>(
    session: &str,
    copies: impl IntoIterator<Item = &'a RefreshRecord>,
) -> Option<(String, RefreshRecord)> {
    let mut record = copies.into_iter().max_by_key(|r| r.expires_at)?.clone();
    record.expires_at += REVOKED_SESSION_KEEP_SECS;
    Some((format!("moved:{session}"), record))
}

/// A second use of an exchanged token: a stolen token, so its session ends.
fn refresh_reused(sessions: &mut Sessions, hash: &str, now: u64) -> Result<Value, Rejection> {
    let reused = sessions.rotated(hash).ok_or(UNKNOWN_REFRESH_TOKEN)?;
    sessions.revoke(&reused.session, now);
    Ok(json!({ "revoked": reused.session }))
}

/// Revoke `session`, only for its own account, and forget what no token can outlive.
fn revoke_session(
    state: &mut SystemState,
    session: &str,
    actor: &str,
    now: u64,
) -> Result<Value, Rejection> {
    let theirs = !state
        .sessions
        .tokens_of(session)
        .iter()
        .any(|token| token.account != actor);
    if theirs {
        state.sessions.revoke(session, now);
    }
    state.prune_sessions(now);
    Ok(Value::Null)
}

/// Revoke every session of `actor` (`RevokeAllSessions`, and a session group's
/// `RevokeShardSessions` without a passkey).
fn revoke_all(state: &mut SystemState, actor: &str, now: u64) -> Result<Value, Rejection> {
    let revoked = state.revoke_account_sessions(actor, now);
    Ok(json!(SessionsRevoked { revoked }))
}

/// Only the sessions a removed passkey opened, as `RemovePasskey` revokes those root holds.
fn revoke_passkey_sessions(
    sessions: &mut Sessions,
    actor: &str,
    passkey: &str,
    now: u64,
) -> Result<Value, Rejection> {
    let opened: BTreeSet<String> = sessions
        .refresh
        .values()
        .filter(|t| t.account == actor && t.passkey.as_deref() == Some(passkey))
        .map(|t| t.session.clone())
        .collect();
    let revoked = opened.len();
    for session in opened {
        sessions.revoke(&session, now);
    }
    Ok(json!(SessionsRevoked { revoked }))
}

impl Sessions {
    /// Read `store`: the revoked set and the exchange order as it holds them, the tables
    /// from it as they are asked for ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.rotated_seq = Tracked::load(store, "rotated_seq");
        self.refresh_checked = Tracked::load(store, "refresh_checked");
        self.revoked_sessions = TrackedSet::load(store, "revoked_sessions");
        self.refresh.attach(store.clone());
        self.rotated_refresh.attach(store.clone());
        self.revoked_at.attach(store.clone());
    }

    /// Hand the changed small field and set keys to `store` ([`SystemState::flush`]); the
    /// tables wrote theirs as they changed.
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.rotated_seq.flush("rotated_seq", store);
        self.refresh_checked.flush("refresh_checked", store);
        self.revoked_sessions.flush("revoked_sessions", store);
    }

    /// Every row of these tables, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.rotated_seq.write("rotated_seq", out);
        self.refresh_checked.write("refresh_checked", out);
        self.revoked_sessions.write_all("revoked_sessions", out);
        self.refresh.copy_rows(out);
        self.rotated_refresh.copy_rows(out);
        self.revoked_at.copy_rows(out);
    }

    /// Whether a refresh token was ever issued under `hash` and is still
    /// remembered (live or exchanged).
    #[must_use]
    pub fn known(&self, hash: &str) -> bool {
        self.refresh.contains_key(hash) || self.rotated_refresh.contains_key(hash)
    }

    /// Whether `session` was revoked (and is not yet forgotten): its tokens stop verifying.
    #[must_use]
    pub fn is_revoked(&self, session: &str) -> bool {
        self.revoked_sessions.contains(session)
    }

    /// Exchanged refresh token `hash`'s record, if it is still remembered.
    #[must_use]
    pub fn rotated(&self, hash: &str) -> Option<RefreshRecord> {
        self.rotated_refresh.get(hash).map(|r| r.record)
    }

    /// The live tokens of `session` (their records), by the session index.
    #[must_use]
    pub fn tokens_of(&self, session: &str) -> Vec<RefreshRecord> {
        self.live_of(session).into_iter().map(|(_, r)| r).collect()
    }

    /// The live tokens of `session`, each under its hash, by the session index.
    #[must_use]
    pub fn live_of(&self, session: &str) -> Vec<(String, RefreshRecord)> {
        self.refresh.find(
            "session",
            &rows::owned(shard::Family::Sessions, session),
            None,
            None,
        )
    }

    /// The exchanged tokens of `session` still remembered (their records), by the session index.
    #[must_use]
    pub fn exchanged_of(&self, session: &str) -> Vec<RefreshRecord> {
        self.rotated_refresh
            .find(
                "session",
                &rows::owned(shard::Family::Sessions, session),
                None,
                None,
            )
            .into_iter()
            .map(|(_, r)| r.record)
            .collect()
    }

    /// Whether these hold anything of `session`: a live token, an exchanged one or its end.
    #[must_use]
    pub fn holds(&self, session: &str) -> bool {
        self.is_revoked(session)
            || !self.tokens_of(session).is_empty()
            || !self.exchanged_of(session).is_empty()
    }

    /// Put live refresh token `hash` (the table indexes it by account and session).
    pub fn insert(&mut self, hash: String, record: RefreshRecord) {
        let _new = self.refresh.insert(hash, record);
    }

    /// Take live refresh token `hash` out.
    pub fn remove(&mut self, hash: &str) -> Option<RefreshRecord> {
        self.refresh.remove(hash)
    }

    /// Revoke `session`: its refresh tokens go and its tokens stop verifying.
    pub fn revoke(&mut self, session: &str, now: u64) {
        for (hash, _) in self.refresh.find(
            "session",
            &rows::owned(shard::Family::Sessions, session),
            None,
            None,
        ) {
            let _gone = self.refresh.remove(&hash);
        }
        let _new = self.revoked_sessions.insert(session.to_owned());
        let _prev = self.revoked_at.insert(session.to_owned(), now);
    }

    /// Revoke every session `account` opened by `now`: answers how many.
    fn revoke_account(&mut self, account: &str, now: u64) -> usize {
        // Only sessions opened by `now`: a revocation retried later (a session group that did
        // not take it at once, `Node::revoke_sessions_everywhere`) never ends a session the
        // account opened after it.
        // The account's tokens, read through the account index: which sessions, then every
        // refresh token of theirs through the session index.
        let sessions: BTreeSet<String> = self
            .refresh
            .find(
                "account",
                &rows::owned(shard::Family::Accounts, account),
                None,
                None,
            )
            .into_iter()
            .filter(|(_, r)| r.opened_at <= now)
            .map(|(_, r)| r.session)
            .collect();
        let n = sessions.len();
        for session in &sessions {
            for (hash, _) in self.refresh.find(
                "session",
                &rows::owned(shard::Family::Sessions, session),
                None,
                None,
            ) {
                let _gone = self.refresh.remove(&hash);
            }
        }
        for session in sessions {
            let _new = self.revoked_sessions.insert(session.clone());
            let _prev = self.revoked_at.insert(session, now);
        }
        n
    }

    /// Note exchanged token `hash` as [`rotated_only`] keeps it, and drop its session's
    /// oldest past [`MAX_ROTATED_PER_SESSION`], a move's mark aside.
    fn note_rotated(&mut self, hash: String, record: RefreshRecord) {
        let record = rotated_only(record);
        *self.rotated_seq += 1;
        let session = record.session.clone();
        let _new = self.rotated_refresh.insert(
            hash,
            Rotated {
                seq: *self.rotated_seq,
                record,
            },
        );
        let mut held = self.rotated_refresh.find(
            "session",
            &rows::owned(shard::Family::Sessions, &session),
            None,
            None,
        );
        held.retain(|(_, r)| r.seq != MARK_SEQ);
        let over = held.len().saturating_sub(MAX_ROTATED_PER_SESSION);
        for (old, _) in held.into_iter().take(over) {
            let _gone = self.rotated_refresh.remove(&old);
        }
    }

    /// Forget revocations no token can outlive, and exchanged refresh tokens
    /// past their expiry.
    pub(super) fn prune(&mut self, now: u64) {
        // Revoked at or before `now - REVOKED_SESSION_KEEP_SECS`: a range of the time index, so
        // a prune reads only the revocations it forgets.
        if let Some(through) = now.checked_sub(REVOKED_SESSION_KEEP_SECS) {
            let old = self.revoked_at.find(
                "at",
                &[],
                None,
                Some(vec![KeyPart::Int(i128::from(through) + 1)]),
            );
            for (s, _) in old {
                let _gone = self.revoked_at.remove(&s);
                let _gone = self.revoked_sessions.remove(&s);
            }
        }
        // The exchanged tokens that expired by `now`, by the expiry index: only those.
        let expired = self.rotated_refresh.find(
            "expiry",
            &[],
            None,
            Some(vec![KeyPart::Int(i128::from(now) + 1)]),
        );
        for (hash, _) in expired {
            let _gone = self.rotated_refresh.remove(&hash);
        }
    }

    /// Forget the expired live tokens among the next [`TOKENS_CHECKED`]: a sign-in nobody renews
    /// leaves its token here. Each is kept [`EXPIRED_TOKEN_KEEP_SECS`] past its expiry, so an access
    /// token made just before it still finds its session here when the account signs out.
    pub(super) fn forget_expired(&mut self, now: u64) {
        let page = self
            .refresh
            .page_after(self.refresh_checked.as_ref(), TOKENS_CHECKED);
        *self.refresh_checked = (page.len() == TOKENS_CHECKED)
            .then(|| page.last().map(|(hash, _)| hash.clone()))
            .flatten();
        for (hash, token) in page {
            if token.expires_at.saturating_add(EXPIRED_TOKEN_KEEP_SECS) <= now {
                let _gone = self.refresh.remove(&hash);
            }
        }
    }

    /// Fold a session group's sessions into these, root's ([`fold_sessions`]): a session the
    /// group holds replaces root's copy, and one it revoked stays revoked.
    #[cfg(any(test, feature = "testing"))]
    pub(super) fn fold(&mut self, group: &Self) {
        let held: BTreeSet<String> = group
            .refresh
            .values()
            .chain(group.rotated_refresh.values().map(|r| r.record))
            .map(|r| r.session)
            .chain(group.revoked_sessions.iter().cloned())
            .collect();
        self.refresh.retain(|_, r| !held.contains(&r.session));
        self.refresh.extend(group.refresh.iter());
        self.rotated_refresh.extend(group.rotated_refresh.iter());
        *self.rotated_seq = (*self.rotated_seq).max(*group.rotated_seq);
        self.revoked_sessions
            .extend(group.revoked_sessions.iter().cloned());
        self.revoked_at.extend(group.revoked_at.iter());
    }
}

impl SystemState {
    /// Revoke every session `account` has, and forget what no token can
    /// outlive: answers how many it revoked.
    pub(super) fn revoke_account_sessions(&mut self, account: &str, now: u64) -> usize {
        let n = self.sessions.revoke_account(account, now);
        self.prune_sessions(now);
        n
    }

    /// Note refresh token `hash` exchanged: only what a second use is judged by
    /// (`sessions::authorize_reuse` reads the holder key, `RefreshReused` the session), and the
    /// session's oldest exchanged tokens dropped past [`MAX_ROTATED_PER_SESSION`], read through
    /// the session index.
    pub fn note_rotated(&mut self, hash: String, record: RefreshRecord) {
        self.sessions.note_rotated(hash, record);
    }
}
