//! Changes that wait, the rank between an account's passkeys and its security alerts
//! ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait)):
//! the accounts and recovery areas where `ChangeWaits`, `PasskeyRank`,
//! `RecoveryBeatsNewerCancel` and `SecurityAlerts` are active, and as before below them.

use super::*;
use crate::system::accounts::{CANCELS_OWN_REMOVAL, LAST_PASSKEY};
use crate::system::cluster_version::Feature;
use crate::system::{CHANGE_NOT_READY, CHANGE_PENDING, NO_CHANGE_PENDING, PASSKEY_TOO_NEW};
use crate::types::{AccountChange, ACCOUNT_CHANGE_DELAY_SECS, RECOVERY_KEY_CHANGE_DELAY_SECS};

/// When the tests' passkeys are added: long after alice's, whose time is unknown (oldest).
const T0: u64 = 1_000_000;
/// A time at which a passkey added at [`T0`] no longer counts as new.
const SETTLED: u64 = T0 + 2 * ACCOUNT_CHANGE_DELAY_SECS;

/// [`proven_cluster`] on the release that brings the waits, the rank and the alerts.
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

fn alert_kinds(m: &SystemMachine) -> Vec<String> {
    m.state
        .accounts
        .alerts
        .get("alice")
        .unwrap_or_default()
        .iter()
        .map(|a| {
            serde_json::to_value(a).unwrap()["kind"]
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
    assert_eq!(out["pending"]["kind"], json!("removePasskey"));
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

/// A passkey added within the wait neither removes an older one at once nor cancels a change;
/// one added after a change started does not cancel it even once it is a day old. An older
/// passkey removes a newly added one at once.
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
        !m.state
            .accounts
            .changes
            .get("alice")
            .unwrap()
            .passkeys
            .contains_key(&alice_id),
        "what the removed passkey approved ends with it"
    );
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
    assert_eq!(
        out["pending"]["kind"],
        json!("replaceRecoveryCode"),
        "{out}"
    );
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
    assert_eq!(out["pending"]["kind"], json!("removeRecoveryCode"));
    assert!(m.state.recovery.codes.contains_key(&second));
    let _ok = finish(
        &mut m,
        &AccountChange::RecoveryCode,
        ready + 1 + ACCOUNT_CHANGE_DELAY_SECS,
    )
    .unwrap();
    assert!(m.state.recovery.codes.is_empty());
}

/// Rotating an organization's recovery key waits three days: a recovery started with the old
/// key before then stays under way, and the owner may cancel the rotation.
#[test]
fn rotating_an_organizations_recovery_key_waits_three_days() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let set = |m: &mut SystemMachine, alice: &mut Soft, key: Option<String>| {
        let c = consent(
            alice,
            "org:org",
            "__set_recovery_key",
            &json!({ "publicKey": key }),
        );
        m.run(set_key(key, "alice", c))
    };
    // The first key does not wait.
    assert_eq!(
        set(&mut m, &mut alice, Some(public(&SEED))).unwrap(),
        Value::Null
    );
    let out = set(&mut m, &mut alice, Some(public(&[2; 32]))).unwrap();
    let ready = 10 + RECOVERY_KEY_CHANGE_DELAY_SECS;
    assert_eq!(out["pending"]["readyAt"], json!(ready), "{out}");
    assert_eq!(set(&mut m, &mut alice, None).unwrap_err(), CHANGE_PENDING);
    // The old seed still starts a recovery, and the rotation does not end it yet.
    let _started = m.run(start(&SEED, "carol", "n1", 100)).unwrap();

    let finish_key = |m: &mut SystemMachine, actor: &str, at| {
        m.run(SystemCmd::FinishRecoveryKeyChange {
            org: "org".into(),
            actor: actor.into(),
            at,
        })
    };
    assert_eq!(
        finish_key(&mut m, "bob", ready).unwrap_err(),
        OWNER_ONLY_RECOVERY
    );
    assert_eq!(
        finish_key(&mut m, "alice", ready - 1).unwrap_err(),
        CHANGE_NOT_READY
    );
    let recovery = m.state.orgs.records["org"].recovery.clone().unwrap();
    assert_eq!(recovery.public_key, public(&SEED));
    assert!(recovery.pending.is_some());

    let _ok = finish_key(&mut m, "alice", ready).unwrap();
    let recovery = m.state.orgs.records["org"].recovery.clone().unwrap();
    assert_eq!(recovery.public_key, public(&[2; 32]));
    assert!(
        recovery.pending.is_none(),
        "the new key ends the old one's recovery"
    );
    assert!(recovery.rotation.is_none());

    // The owner cancels a rotation with their passkey.
    let _pending = set(&mut m, &mut alice, None).unwrap();
    let c = consent(
        &mut alice,
        "org:org",
        "__cancel_recovery_key_change",
        &json!({}),
    );
    let _ok = m
        .run(SystemCmd::CancelRecoveryKeyChange {
            org: "org".into(),
            actor: "alice".into(),
            consent: c,
        })
        .unwrap();
    let recovery = m.state.orgs.records["org"].recovery.clone().unwrap();
    assert!(recovery.rotation.is_none());
    assert_eq!(recovery.public_key, public(&[2; 32]));
}

/// A tenant whose copy of the cluster version lags root's would judge an organization's
/// recovery key commands by the rules before `ChangeWaits`: rotating at once. Such a command
/// is named, so a node that could not bring the tenant to root's version holds it back; a
/// command no apply rule bears on, or a tenant in step, is not.
#[test]
fn a_tenant_behind_roots_version_misjudges_only_commands_a_rule_bears_on() {
    let mut root = SystemMachine::default();
    *root.state.cluster_version = Some(Feature::ChangeWaits.since().into());
    let mut tenant = SystemMachine::new(
        String::new(),
        crate::system::shard::ShardId::Tenant("org".to_owned()),
    );
    *tenant.state.cluster_version = Some("1.0.0".into());
    let rotate = set_key(Some(public(&[2; 32])), "alice", json!({}));
    let finish = SystemCmd::FinishRecoveryKeyChange {
        org: "org".into(),
        actor: "alice".into(),
        at: 10,
    };
    let rename = SystemCmd::RenameOrg {
        org: "org".into(),
        name: "Acme".into(),
        actor: "alice".into(),
        consent: json!({}),
    };
    let misjudges = |cmd: &SystemCmd, t: &SystemMachine| {
        crate::system::tenant_misjudges(cmd, &t.state, &root.state)
    };
    assert!(misjudges(&rotate, &tenant));
    assert!(misjudges(&finish, &tenant));
    assert!(!misjudges(&rename, &tenant));

    *tenant.state.cluster_version = Some(Feature::ChangeWaits.since().into());
    assert!(!misjudges(&rotate, &tenant));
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

/// Every change to the account's security is listed, with its time and the passkey that
/// approved it.
#[test]
fn alerts_list_each_security_change() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let (_phone, phone) = add_device(&mut m, &mut alice, T0);
    let (_c, key) = new_code();
    let _set = set_code_at(&mut m, &mut alice, &key, T0 + 1).unwrap();
    let (_c2, key2) = new_code();
    let _pending = set_code_at(&mut m, &mut alice, &key2, T0 + 2).unwrap();
    let _cancelled = cancel(&mut m, &mut alice, &AccountChange::RecoveryCode, T0 + 3).unwrap();
    let _removal = remove(&mut m, &mut alice, &phone, SETTLED).unwrap();
    let _done = finish(
        &mut m,
        &removal(&phone),
        SETTLED + ACCOUNT_CHANGE_DELAY_SECS,
    )
    .unwrap();
    let record: crate::types::ApiKeyRecord = serde_json::from_value(json!({
        "keyId": "k1", "account": "alice", "label": "ci", "apps": null,
        "methods": null, "readOnly": false, "allowConfirm": false, "expiresAt": 99,
    }))
    .unwrap();
    let args = api_key_args("h1", &record, &[]);
    let c = consent_at(
        &mut alice,
        "account:alice",
        "__create_api_key",
        &args,
        SETTLED + ACCOUNT_CHANGE_DELAY_SECS + 1,
    );
    let _key = m
        .run(SystemCmd::CreateApiKey {
            hash: "h1".into(),
            record,
            consent: c,
            then: Vec::new(),
        })
        .unwrap();

    assert_eq!(
        alert_kinds(&m),
        [
            "passkeyAdded",
            "recoveryCodeSet",
            "recoveryCodeChangePending",
            "recoveryCodeChangeCancelled",
            "passkeyRemovalPending",
            "passkeyRemoved",
            "apiKeyCreated",
        ]
    );
    let alerts = m.state.accounts.alerts.get("alice").unwrap();
    assert_eq!(alerts[0].at, T0);
    assert_eq!(
        alerts[0].passkey.as_deref(),
        Some(alice.credential_id().as_str())
    );
    assert_eq!(
        alerts[5].passkey, None,
        "a finish after the wait is no passkey's"
    );
}

/// Below the release that brings them, every change applies at once as before, a new
/// passkey cancels a recovery, no alert is kept, and the new commands are held back.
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
    assert!(m.state.accounts.alerts.get("alice").is_none());
    for cmd in [
        SystemCmd::FinishAccountChange {
            account: "alice".into(),
            change: AccountChange::RecoveryCode,
            at: 0,
        },
        SystemCmd::FinishRecoveryKeyChange {
            org: "org".into(),
            actor: "alice".into(),
            at: 0,
        },
    ] {
        assert_eq!(cmd.features(), vec![Feature::ChangeWaits]);
        assert!(crate::system::cluster_version::check(
            m.state.cluster_version.as_deref(),
            &cmd.features()
        )
        .is_err());
    }
}

/// State written before these tables reads with none and writes the same bytes; state
/// holding a change under way and alerts reads back as written.
#[test]
fn state_from_before_the_waits_reads_and_writes_as_before() {
    let (mut m, mut alice, _bob, _carol) = waiting_cluster();
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(before.get("accountChanges").is_none());
    assert!(before.get("alerts").is_none());
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);

    let (_phone, phone) = add_device(&mut m, &mut alice, T0);
    let _pending = remove(&mut m, &mut alice, &phone, SETTLED).unwrap();
    let now = serde_json::to_value(&m.state).unwrap();
    assert_eq!(
        now["accountChanges"]["alice"]["passkeys"][&phone]["readyAt"],
        json!(SETTLED + ACCOUNT_CHANGE_DELAY_SECS)
    );
    let restored: SystemState = serde_json::from_value(now.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), now);
}
