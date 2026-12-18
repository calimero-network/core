//! Changes that wait and the passkey rank, where `ChangeWaits` is active and as before below it
//! ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)).

use super::*;
use crate::system::accounts::{CANCELS_OWN_REMOVAL, LAST_PASSKEY};
use crate::system::cluster_version::Feature;
use crate::system::{CHANGE_NOT_READY, CHANGE_PENDING, NO_CHANGE_PENDING, PASSKEY_TOO_NEW};
use crate::types::{AccountChange, Activity, ACCOUNT_CHANGE_DELAY_SECS};

/// When the tests' passkeys are added: long after alice's, whose time is unknown (oldest).
const T0: u64 = 1_000_000;
/// A time at which a passkey added at [`T0`] no longer counts as new.
const SETTLED: u64 = T0 + 2 * ACCOUNT_CHANGE_DELAY_SECS;

/// [`proven_cluster`] on the release that brings the waits.
fn waiting_cluster() -> (SystemMachine, Soft, Soft, Soft) {
    let (mut m, alice, bob, carol) = proven_cluster();
    *m.state.cluster_version = Some(Feature::ChangeWaits.since().into());
    (m, alice, bob, carol)
}

/// `pk`'s consent over `method` on `subject` with `args`, given at `at`.
fn consent_at(pk: &mut Soft, subject: &str, method: &str, args: &Value, at: u64) -> Value {
    let mut c = consent(pk, subject, method, args);
    c["at"] = json!(at);
    c
}

/// Add a new passkey to alice at `at`, approved with `approver`.
fn add_device(m: &mut SystemMachine, approver: &mut Soft, at: u64) -> (Soft, String) {
    let mut device = Soft::new("localhost", "http://localhost:3000");
    let rp = calimero_identity::RelyingParty {
        id: "localhost".into(),
        origins: vec!["http://localhost:3000".into()],
        require_uv: false,
    };
    let challenge = calimero_identity::random::<32>();
    let cred =
        calimero_identity::verify_registration(&rp, &challenge, &device.register(&challenge))
            .unwrap();
    let args = json!({ "credentialId": cred.id, "publicKey": cred.public_key });
    let c = consent_at(approver, "account:alice", "__add_passkey", &args, at);
    let id = cred.id.clone();
    let _ok = m
        .run(SystemCmd::AddPasskey {
            account: "alice".into(),
            credential: cred,
            consent: c,
            at,
        })
        .unwrap();
    (device, id)
}

/// Remove alice's passkey `target` at `now`, approved with `approver`.
fn remove(
    m: &mut SystemMachine,
    approver: &mut Soft,
    target: &str,
    now: u64,
) -> Result<Value, Rejection> {
    let args = json!({ "credentialId": target });
    let c = consent_at(approver, "account:alice", "__remove_passkey", &args, now);
    m.run(SystemCmd::RemovePasskey {
        account: "alice".into(),
        credential_id: target.into(),
        now,
        consent: c,
    })
}

/// Cancel alice's `change` at `at`, approved with `pk`.
fn cancel(
    m: &mut SystemMachine,
    pk: &mut Soft,
    change: &AccountChange,
    at: u64,
) -> Result<Value, Rejection> {
    let c = consent_at(
        pk,
        "account:alice",
        "__cancel_change",
        &json!({ "change": change }),
        at,
    );
    m.run(SystemCmd::CancelAccountChange {
        account: "alice".into(),
        change: change.clone(),
        consent: c,
        at,
    })
}

fn finish(m: &mut SystemMachine, change: &AccountChange, at: u64) -> Result<Value, Rejection> {
    m.run(SystemCmd::FinishAccountChange {
        account: "alice".into(),
        change: change.clone(),
        at,
    })
}

/// Set alice's recovery code to `key` at `at`, approved with `pk`.
fn set_code_at(
    m: &mut SystemMachine,
    pk: &mut Soft,
    key: &str,
    at: u64,
) -> Result<Value, Rejection> {
    let args = json!({ "recoveryKey": key });
    let c = consent_at(pk, "account:alice", "__set_recovery", &args, at);
    m.run(SystemCmd::SetAccountRecoveryKey {
        account: "alice".into(),
        recovery_key: key.into(),
        consent: c,
        at,
    })
}

/// A passkey registered on a new device, as a recovery's start registers one.
fn new_device() -> (Soft, calimero_identity::Credential) {
    let mut device = Soft::new("localhost", "http://localhost:3000");
    let rp = calimero_identity::RelyingParty {
        id: "localhost".into(),
        origins: vec!["http://localhost:3000".into()],
        require_uv: true,
    };
    let challenge = calimero_identity::random::<32>();
    let cred =
        calimero_identity::verify_registration(&rp, &challenge, &device.register(&challenge))
            .unwrap();
    (device, cred)
}

fn new_code() -> (String, String) {
    let code = calimero_identity::normalize_recovery_code(&calimero_identity::new_recovery_code())
        .unwrap();
    let key = crate::proof::recovery_key(&code);
    (code, key)
}

fn removal(id: &str) -> AccountChange {
    AccountChange::RemovePasskey {
        credential_id: id.into(),
    }
}

fn has_passkey(m: &SystemMachine, id: &str) -> bool {
    m.state
        .accounts
        .records
        .get("alice")
        .unwrap()
        .passkeys
        .iter()
        .any(|c| c.id == id)
}

/// What `alice`'s activity records of her security, oldest first: each entry's kind, leaving
/// out the sign-ins and the generic approvals every passkey consent adds.
fn security_entries(m: &SystemMachine) -> Vec<crate::types::ActivityEntry> {
    let log = m.state.accounts.activity.get("alice").unwrap_or_default();
    log.into_iter()
        .filter(|e| !matches!(e.what, Activity::SignIn { .. } | Activity::Approval { .. }))
        .collect()
}

fn security_kinds(m: &SystemMachine) -> Vec<String> {
    security_entries(m)
        .iter()
        .map(|e| {
            serde_json::to_value(e).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// Removing a passkey waits a day: the passkey stays (and still signs) until a finish at or
/// after `readyAt`, which takes it off with its sessions.
#[test]
fn removing_a_passkey_waits_a_day_then_finishes() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let (_phone, phone) = add_device(&mut m, &mut alice, T0);
    let (_t, hash, record) = refresh_token("alice", &phone, "phone-session");
    let _prev = m.state.sessions.refresh.insert(hash, record);
    assert!(!m.state.sessions.is_revoked("phone-session"));

    let out = remove(&mut m, &mut alice, &phone, SETTLED).unwrap();
    let ready = SETTLED + ACCOUNT_CHANGE_DELAY_SECS;
    assert_eq!(out["pending"]["readyAt"], json!(ready), "{out}");
    assert_eq!(out["pending"]["change"]["kind"], json!("removePasskey"));
    assert!(has_passkey(&m, &phone), "not removed before the wait");
    assert_eq!(
        remove(&mut m, &mut alice, &phone, SETTLED + 1).unwrap_err(),
        CHANGE_PENDING
    );

    assert_eq!(
        finish(&mut m, &removal(&phone), ready - 1).unwrap_err(),
        CHANGE_NOT_READY
    );
    assert!(has_passkey(&m, &phone));
    let _ok = finish(&mut m, &removal(&phone), ready).unwrap();
    assert!(!has_passkey(&m, &phone), "removed once the wait passed");
    assert!(m.state.accounts.changes.get("alice").is_none());
    assert!(
        m.state.sessions.is_revoked("phone-session"),
        "its sessions end with it"
    );
    assert_eq!(
        finish(&mut m, &removal(&phone), ready).unwrap_err(),
        NO_CHANGE_PENDING
    );
}

/// Another passkey of the account cancels a removal; the passkey being removed does not save
/// itself, and the last passkey is never left to go.
#[test]
fn another_passkey_cancels_a_removal_but_not_the_one_removed() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let (mut phone, phone_id) = add_device(&mut m, &mut alice, T0);
    let (mut laptop, laptop_id) = add_device(&mut m, &mut alice, T0);
    let alice_id = alice.credential_id();

    let _pending = remove(&mut m, &mut phone, &alice_id, SETTLED).unwrap();
    assert_eq!(
        cancel(&mut m, &mut alice, &removal(&alice_id), SETTLED + 1).unwrap_err(),
        CANCELS_OWN_REMOVAL
    );
    let _ok = cancel(&mut m, &mut laptop, &removal(&alice_id), SETTLED + 1).unwrap();
    assert!(m.state.accounts.changes.get("alice").is_none());
    assert_eq!(
        finish(
            &mut m,
            &removal(&alice_id),
            SETTLED + ACCOUNT_CHANGE_DELAY_SECS
        )
        .unwrap_err(),
        NO_CHANGE_PENDING
    );

    // Two removals under way leave one passkey: a third is refused.
    let _a = remove(&mut m, &mut phone, &alice_id, SETTLED + 2).unwrap();
    let _b = remove(&mut m, &mut alice, &phone_id, SETTLED + 2).unwrap();
    assert_eq!(
        remove(&mut m, &mut alice, &laptop_id, SETTLED + 2).unwrap_err(),
        LAST_PASSKEY
    );
}

/// A new passkey neither bypasses the wait nor cancels a change, even once a day old if added
/// after it started; an older passkey removes a new one at once.
#[test]
fn a_newer_passkey_neither_cancels_nor_bypasses_the_wait() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let (_laptop, laptop) = add_device(&mut m, &mut alice, T0);
    let alice_id = alice.credential_id();

    // A thief's passkey, added now: its removal of alice's waits.
    let (mut thief, thief_id) = add_device(&mut m, &mut alice, SETTLED);
    let out = remove(&mut m, &mut thief, &alice_id, SETTLED + 1).unwrap();
    assert!(
        out["pending"].is_object(),
        "no bypass for a new passkey: {out}"
    );
    assert!(has_passkey(&m, &alice_id));

    // Alice's removal of the laptop: the new passkey cannot cancel it.
    let _pending = remove(&mut m, &mut alice, &laptop, SETTLED + 2).unwrap();
    assert_eq!(
        cancel(&mut m, &mut thief, &removal(&laptop), SETTLED + 3).unwrap_err(),
        PASSKEY_TOO_NEW
    );
    // One added after the change started cannot either, even once it is a day old.
    let (mut late, _late_id) = add_device(&mut m, &mut alice, SETTLED + 4);
    let after_a_day = SETTLED + 4 + ACCOUNT_CHANGE_DELAY_SECS + 1;
    assert_eq!(
        cancel(&mut m, &mut late, &removal(&laptop), after_a_day).unwrap_err(),
        PASSKEY_TOO_NEW
    );

    // Alice (older) removes the thief's new passkey at once, and its pending removal of
    // alice's passkey ends with it.
    let out = remove(&mut m, &mut alice, &thief_id, SETTLED + 5).unwrap();
    assert_eq!(out, Value::Null, "at once");
    assert!(!has_passkey(&m, &thief_id));
    assert!(
        m.state
            .accounts
            .changes
            .get("alice")
            .unwrap()
            .iter()
            .all(|c| c.change != removal(&alice_id)),
        "what the removed passkey approved ends with it"
    );
}

/// A passkey is new by when it was added, not by its place in the list: with every passkey
/// before a thief's gone, the thief's is still new inside the wait.
#[test]
fn a_passkey_stays_new_when_every_older_one_is_gone() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let (_thief, thief) = add_device(&mut m, &mut alice, SETTLED);
    let creation = alice.credential_id();
    m.state
        .accounts
        .records
        .get_mut("alice")
        .unwrap()
        .passkeys
        .retain(|c| c.id != creation);
    assert!(m.state.newly_added("alice", &thief, SETTLED + 1));
    assert!(!m
        .state
        .newly_added("alice", &thief, SETTLED + ACCOUNT_CHANGE_DELAY_SECS));
}

/// A passkey added in the second the account was created is new, and the one created with
/// is older: removing it applies at once, and the reverse waits.
#[test]
fn a_passkey_added_in_the_creation_second_is_newer_than_the_first() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let created = m.state.accounts.records.get("alice").unwrap().created_at;
    let (mut second, second_id) = add_device(&mut m, &mut alice, created);
    assert!(m.state.newly_added("alice", &second_id, created + 1));
    assert!(!m
        .state
        .newly_added("alice", &alice.credential_id(), created + 1));

    let out = remove(&mut m, &mut second, &alice.credential_id(), created + 1).unwrap();
    assert!(out["pending"].is_object(), "the newer one waits: {out}");
    let out = remove(&mut m, &mut alice, &second_id, created + 2).unwrap();
    assert_eq!(out, Value::Null, "the first removes it at once");
    assert!(!has_passkey(&m, &second_id));
}

/// The passkey an account is created with was never added to it: it stamps the account's own
/// creation time, so it is never new, and one added after is.
#[test]
fn the_passkey_an_account_is_created_with_is_never_new() {
    let (mut m, _alice, _bob, _carol) = waiting_cluster();
    let mut dave = Soft::new("localhost", "http://localhost:3000");
    let challenge = calimero_identity::random::<32>();
    let rp = calimero_identity::RelyingParty {
        id: "localhost".into(),
        origins: vec!["http://localhost:3000".into()],
        require_uv: false,
    };
    let cred = calimero_identity::verify_registration(&rp, &challenge, &dave.register(&challenge))
        .unwrap();
    let first = cred.id.clone();
    let account: crate::types::Account = serde_json::from_value(json!({
        "accountId": "dave", "name": "dave", "createdAt": T0, "passkeys": [cred],
    }))
    .unwrap();
    let args = crate::system::account_args(&account, None);
    let _ok = m
        .run(SystemCmd::CreateAccount {
            at: T0 + 7,
            consent: consent(&mut dave, "account:dave", "__create_account", &args),
            account,
            invite: None,
            refresh: None,
        })
        .unwrap();
    let times = &m.state.accounts.records.get("dave").unwrap().passkey_times;
    assert_eq!(
        times[&first].added_at,
        Some(T0),
        "stamped with the creation time"
    );
    assert!(!m.state.newly_added("dave", &first, T0 + 8));
}

/// Replacing the code waits a day, the old code working until the finish; another passkey
/// cancels it. Removing the code waits the same way; the first code does not wait.
#[test]
fn replacing_the_code_waits_a_day_and_a_passkey_cancels_it() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let (mut phone, _phone) = add_device(&mut m, &mut alice, T0);
    let (_c1, first) = new_code();
    assert_eq!(
        set_code_at(&mut m, &mut alice, &first, SETTLED).unwrap(),
        Value::Null
    );
    assert_eq!(
        m.state.recovery.codes.get(&first).map(String::as_str),
        Some("alice")
    );

    let (_c2, second) = new_code();
    let out = set_code_at(&mut m, &mut phone, &second, SETTLED + 1).unwrap();
    assert_eq!(out["pending"]["change"]["kind"], json!("recoveryCode"));
    assert_eq!(out["pending"]["recoveryKey"], json!(second), "{out}");
    assert!(
        m.state.recovery.codes.contains_key(&first),
        "the old code still works"
    );
    assert!(!m.state.recovery.codes.contains_key(&second));
    let (_c3, third) = new_code();
    assert_eq!(
        set_code_at(&mut m, &mut alice, &third, SETTLED + 2).unwrap_err(),
        CHANGE_PENDING
    );
    let _ok = cancel(
        &mut m,
        &mut alice,
        &AccountChange::RecoveryCode,
        SETTLED + 3,
    )
    .unwrap();

    let _pending = set_code_at(&mut m, &mut phone, &second, SETTLED + 4).unwrap();
    let ready = SETTLED + 4 + ACCOUNT_CHANGE_DELAY_SECS;
    assert_eq!(
        finish(&mut m, &AccountChange::RecoveryCode, ready - 1).unwrap_err(),
        CHANGE_NOT_READY
    );
    let _ok = finish(&mut m, &AccountChange::RecoveryCode, ready).unwrap();
    assert!(!m.state.recovery.codes.contains_key(&first));
    assert_eq!(
        m.state.recovery.codes.get(&second).map(String::as_str),
        Some("alice")
    );

    let c = consent_at(
        &mut alice,
        "account:alice",
        "__remove_recovery",
        &json!({}),
        ready + 1,
    );
    let out = m
        .run(SystemCmd::RemoveAccountRecoveryKey {
            account: "alice".into(),
            consent: c,
            at: ready + 1,
        })
        .unwrap();
    assert_eq!(out["pending"]["change"]["kind"], json!("recoveryCode"));
    assert!(out["pending"].get("recoveryKey").is_none(), "{out}");
    assert!(m.state.recovery.codes.contains_key(&second));
    let _ok = finish(
        &mut m,
        &AccountChange::RecoveryCode,
        ready + 1 + ACCOUNT_CHANGE_DELAY_SECS,
    )
    .unwrap();
    assert!(m.state.recovery.codes.is_empty());
}

/// A recovery is not cancelled by a passkey added after it started, however old that passkey
/// is by then, nor by one added within the wait; a passkey from before cancels it.
#[test]
fn a_recovery_is_not_cancelled_by_a_passkey_added_after_it_began() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let (code, key) = new_code();
    let _ok = set_code_at(&mut m, &mut alice, &key, T0).unwrap();
    let (mut fresh, _fresh_id) = add_device(&mut m, &mut alice, SETTLED - 10);
    let (_device, cred) = new_device();
    let started = SETTLED;
    let signature = crate::proof::sign_recover(&code, "alice", &cred, started);
    let _ok = m
        .run(SystemCmd::StartAccountRecovery {
            recovery_key: key,
            account: "alice".into(),
            credential: cred.clone(),
            at: started,
            signature,
        })
        .unwrap();
    let (mut late, _late_id) = add_device(&mut m, &mut alice, started + 1);
    let cancel_with = |m: &mut SystemMachine, pk: &mut Soft, at: u64| {
        let args = json!({ "credentialId": cred.id });
        let c = consent_at(pk, "account:alice", "__cancel_recovery", &args, at);
        m.run(SystemCmd::CancelAccountRecovery {
            account: "alice".into(),
            credential_id: cred.id.clone(),
            consent: c,
            at,
        })
    };
    let later = started + 1 + ACCOUNT_CHANGE_DELAY_SECS + 1;
    assert_eq!(
        cancel_with(&mut m, &mut late, later).unwrap_err(),
        PASSKEY_TOO_NEW
    );
    assert_eq!(
        cancel_with(&mut m, &mut fresh, started + 2).unwrap_err(),
        PASSKEY_TOO_NEW
    );
    assert!(m.state.recovery.pending.contains_key("alice"));
    let _ok = cancel_with(&mut m, &mut alice, later).unwrap();
    assert!(!m.state.recovery.pending.contains_key("alice"));
}

/// Every change to the account's security is in its activity, with its time and the passkey
/// that approved it (the one that started a change, for its finish).
#[test]
fn security_changes_are_recorded_in_the_activity() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let (_phone, phone) = add_device(&mut m, &mut alice, T0);
    let (code, key) = new_code();
    let _set = set_code_at(&mut m, &mut alice, &key, T0 + 1).unwrap();
    let (_c2, key2) = new_code();
    let _pending = set_code_at(&mut m, &mut alice, &key2, T0 + 2).unwrap();
    let _cancelled = cancel(&mut m, &mut alice, &AccountChange::RecoveryCode, T0 + 3).unwrap();
    let _removal = remove(&mut m, &mut alice, &phone, SETTLED).unwrap();
    let done = SETTLED + ACCOUNT_CHANGE_DELAY_SECS;
    let _done = finish(&mut m, &removal(&phone), done).unwrap();
    let (_device, cred) = new_device();
    let signature = crate::proof::sign_recover(&code, "alice", &cred, done + 1);
    let _started = m
        .run(SystemCmd::StartAccountRecovery {
            recovery_key: key,
            account: "alice".into(),
            credential: cred.clone(),
            at: done + 1,
            signature,
        })
        .unwrap();

    assert_eq!(
        security_kinds(&m),
        [
            "passkeyAdded",
            "changeStarted",
            "changeCancelled",
            "changeStarted",
            "changeApplied",
            "recoveryStarted",
        ]
    );
    let entries = security_entries(&m);
    let alice_id = alice.credential_id();
    assert_eq!((entries[0].at, &entries[0].passkey), (T0, &alice_id));
    assert_eq!((entries[4].at, &entries[4].passkey), (done, &alice_id));
    assert_eq!(
        entries[5].passkey, cred.id,
        "the passkey the recovery would add"
    );
}

/// Below the release that brings them, every change applies at once as before, a new
/// passkey cancels a recovery, nothing is added to the activity, and the new commands are held back.
#[test]
fn below_the_feature_version_changes_apply_at_once() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let (_phone, phone) = add_device(&mut m, &mut alice, T0);
    assert_eq!(
        remove(&mut m, &mut alice, &phone, SETTLED).unwrap(),
        Value::Null
    );
    assert!(!has_passkey(&m, &phone));
    let (_c, first) = new_code();
    let (_c, second) = new_code();
    let _ok = set_code_at(&mut m, &mut alice, &first, SETTLED).unwrap();
    assert_eq!(
        set_code_at(&mut m, &mut alice, &second, SETTLED + 1).unwrap(),
        Value::Null
    );
    assert!(m.state.recovery.codes.contains_key(&second));
    assert!(m.state.accounts.changes.is_empty());
    assert!(security_entries(&m).is_empty());
    let cmd = SystemCmd::FinishAccountChange {
        account: "alice".into(),
        change: AccountChange::RecoveryCode,
        at: 0,
    };
    assert_eq!(cmd.features(), vec![Feature::ChangeWaits]);
    assert!(crate::system::cluster_version::check(
        m.state.cluster_version.as_deref(),
        &cmd.features()
    )
    .is_err());
}

/// State written before these tables reads with none and writes the same bytes; state
/// holding a change under way reads back as written.
#[test]
fn state_from_before_the_waits_reads_and_writes_as_before() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(before.get("accountChanges").is_none());
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);

    let (_phone, phone) = add_device(&mut m, &mut alice, T0);
    let _pending = remove(&mut m, &mut alice, &phone, SETTLED).unwrap();
    let now = serde_json::to_value(&m.state).unwrap();
    assert_eq!(
        now["accountChanges"]["alice"][0]["readyAt"],
        json!(SETTLED + ACCOUNT_CHANGE_DELAY_SECS)
    );
    let restored: SystemState = serde_json::from_value(now.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), now);
}

/// Sign-ins past the log's size push out older sign-ins, never the changes to the account's
/// security, and the log stays bounded.
#[test]
fn sign_ins_do_not_push_security_entries_out_of_the_activity() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let (_phone, _cred) = add_device(&mut m, &mut alice, T0);
    for i in 0..crate::types::ROUTINE_KEPT * 2 {
        m.state.record_activity(
            "alice",
            crate::types::ActivityEntry {
                at: T0 + 1 + i as u64,
                passkey: alice.credential_id(),
                what: Activity::SignIn {
                    app: Some(format!("app{i}")),
                    origin: None,
                },
            },
        );
    }
    assert_eq!(security_kinds(&m), ["passkeyAdded"]);
    let len = m
        .state
        .accounts
        .activity
        .get("alice")
        .unwrap_or_default()
        .len();
    assert_eq!(len, crate::types::ROUTINE_KEPT + 1);
}

/// A passkey-added entry at `at`, a security entry.
fn security_entry(at: u64) -> crate::types::ActivityEntry {
    crate::types::ActivityEntry {
        at,
        passkey: "pk".into(),
        what: Activity::PasskeyAdded {
            credential_id: format!("c{at}"),
        },
    }
}

/// A sign-in at `at`, a routine entry.
fn sign_in_entry(at: u64) -> crate::types::ActivityEntry {
    crate::types::ActivityEntry {
        at,
        passkey: "pk".into(),
        what: Activity::SignIn {
            app: Some(format!("app{at}")),
            origin: None,
        },
    }
}

/// A sign-in recorded into a log full of security entries is kept.
#[test]
fn a_sign_in_is_kept_when_the_log_holds_a_full_set_of_security_entries() {
    let mut log = std::collections::VecDeque::new();
    for i in 0..crate::types::SECURITY_KEPT as u64 {
        crate::types::record_activity(&mut log, security_entry(1 + i));
    }
    crate::types::record_activity(&mut log, sign_in_entry(1_000));
    assert!(matches!(log.back().unwrap().what, Activity::SignIn { .. }));
    assert_eq!(log.len(), crate::types::SECURITY_KEPT + 1);
}

/// Security entries past their bound drop the oldest, keeping the newest.
#[test]
fn security_entries_past_their_bound_drop_the_oldest() {
    let mut log = std::collections::VecDeque::new();
    let fed = crate::types::SECURITY_KEPT as u64 + 5;
    for i in 0..fed {
        crate::types::record_activity(&mut log, security_entry(1 + i));
    }
    let ats: Vec<u64> = log.iter().map(|e| e.at).collect();
    assert_eq!(ats, (6..=fed).collect::<Vec<_>>());
}

/// Routine entries past their bound drop the oldest routine one, every security entry stays.
#[test]
fn routine_entries_past_their_bound_drop_the_oldest_routine_one() {
    let mut log = std::collections::VecDeque::new();
    for i in 0..crate::types::SECURITY_KEPT as u64 {
        crate::types::record_activity(&mut log, security_entry(1 + i));
    }
    let base = 1_000;
    for i in 0..crate::types::ROUTINE_KEPT as u64 + 1 {
        crate::types::record_activity(&mut log, sign_in_entry(base + i));
    }
    let routine: Vec<u64> = log
        .iter()
        .filter(|e| matches!(e.what, Activity::SignIn { .. }))
        .map(|e| e.at)
        .collect();
    assert_eq!(routine.len(), crate::types::ROUTINE_KEPT);
    assert_eq!(routine[0], base + 1);
    assert_eq!(log.len() - routine.len(), crate::types::SECURITY_KEPT);
}
