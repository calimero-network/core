//! Account and organization recovery, backup keys and imported slices: the
//! [`super::super::recovery`] area.

use super::*;
use crate::system::{JudgedMove, WaitingMove};

/// A canonical recovery code and its public key.
fn recovery_code() -> (String, String) {
    let code = calimero_identity::normalize_recovery_code(&calimero_identity::new_recovery_code())
        .unwrap();
    let key = crate::proof::recovery_key(&code);
    (code, key)
}

/// Set `account`'s recovery code with `pk`'s consent.
fn set_code(m: &mut SystemMachine, pk: &mut Soft, account: &str, key: &str) {
    let c = consent(
        pk,
        &format!("account:{account}"),
        "__set_recovery",
        &json!({ "recoveryKey": key }),
    );
    let _ok = m
        .run(SystemCmd::SetAccountRecoveryKey {
            account: account.into(),
            recovery_key: key.into(),
            consent: c,
            at: 0,
        })
        .unwrap();
}

/// A passkey registered on a new device, as the start registers one.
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

fn start_with(
    key: &str,
    account: &str,
    credential: &calimero_identity::Credential,
    at: u64,
    signature: String,
) -> SystemCmd {
    SystemCmd::StartAccountRecovery {
        recovery_key: key.into(),
        account: account.into(),
        credential: credential.clone(),
        at,
        signature,
    }
}

/// The finish of `account`'s recovery at `at`, opening `record` with
/// `pk`'s sign-in assertion over it.
fn finish_with(
    pk: &mut Soft,
    account: &str,
    at: u64,
    (hash, record): (&str, &crate::types::RefreshRecord),
) -> SystemCmd {
    SystemCmd::FinishAccountRecovery {
        account: account.into(),
        at,
        refresh: RefreshGrant {
            hash: hash.into(),
            record: record.clone(),
        },
        consent: consent(
            pk,
            "session",
            "__sign_in",
            &super::sign_in_args(hash, record, &[]),
        ),
    }
}

/// A recovery code is set with the account's own passkey, replaced by
/// the next, and removed with the passkey too.
#[test]
fn a_recovery_code_is_set_and_removed_with_the_accounts_passkey() {
    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    let (_code, key) = recovery_code();
    // Another account's passkey does not set alice's code.
    let c = consent(
        &mut bob,
        "account:alice",
        "__set_recovery",
        &json!({ "recoveryKey": key }),
    );
    assert!(m
        .run(SystemCmd::SetAccountRecoveryKey {
            account: "alice".into(),
            recovery_key: key.clone(),
            consent: c,
            at: 0,
        })
        .is_err());
    needs_consent(
        &mut m,
        &mut alice,
        ("account:alice", "__set_recovery"),
        &json!({ "recoveryKey": key }),
        &json!({ "recoveryKey": "00" }),
        |consent| SystemCmd::SetAccountRecoveryKey {
            account: "alice".into(),
            recovery_key: key.clone(),
            consent,
            at: 0,
        },
    );
    assert_eq!(
        m.state.recovery.codes.get(&key).map(String::as_str),
        Some("alice")
    );
    // A new code replaces the old: one per account.
    let (_code, second) = recovery_code();
    set_code(&mut m, &mut alice, "alice", &second);
    assert_eq!(m.state.recovery.codes.len(), 1);
    assert!(m.state.recovery.codes.contains_key(&second));
    needs_consent(
        &mut m,
        &mut alice,
        ("account:alice", "__remove_recovery"),
        &json!({}),
        &json!({ "all": true }),
        |consent| SystemCmd::RemoveAccountRecoveryKey {
            account: "alice".into(),
            consent,
            at: 0,
        },
    );
    assert!(m.state.recovery.codes.is_empty());
}

/// The start carries the code key's signature over the account and the
/// new passkey: a forged one, one for another account or another
/// passkey, and a replay are refused, and the code is spent. One
/// recovery at a time; only a passkey the account has cancels it.
#[test]
fn an_account_recovery_starts_only_with_the_codes_signature_and_the_account_cancels() {
    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    let (code, key) = recovery_code();
    set_code(&mut m, &mut alice, "alice", &key);
    let (mut device, cred) = new_device();
    let start = |account: &str, signature: String| start_with(&key, account, &cred, 100, signature);

    // Forged: none, another code's key, a signature over another time.
    assert!(m.run(start("alice", String::new())).is_err(), "none");
    let (guess, _) = recovery_code();
    let forged = crate::proof::sign_recover(&guess, "alice", &cred, 100);
    assert!(m.run(start("alice", forged)).is_err(), "another code");
    let later = crate::proof::sign_recover(&code, "alice", &cred, 101);
    assert!(m.run(start("alice", later)).is_err(), "another time");
    // Wrong account: alice's code does not start bob's recovery, nor
    // does a signature for bob start alice's.
    let for_bob = crate::proof::sign_recover(&code, "bob", &cred, 100);
    assert_eq!(
        m.run(start("bob", for_bob.clone())).unwrap_err(),
        UNKNOWN_RECOVERY_CODE
    );
    assert!(m.run(start("alice", for_bob)).is_err(), "signed for bob");
    // Another passkey than the one signed for.
    let (_other_device, other) = new_device();
    let for_other = crate::proof::sign_recover(&code, "alice", &other, 100);
    assert!(m
        .run(start_with(&key, "alice", &cred, 100, for_other))
        .is_err());

    let real = crate::proof::sign_recover(&code, "alice", &cred, 100);
    let out = m.run(start("alice", real.clone())).unwrap();
    assert_eq!(
        out["readyAt"],
        json!(100 + crate::types::RECOVERY_DELAY_SECS)
    );
    assert!(m.state.recovery.codes.is_empty(), "the code is spent");
    assert_eq!(
        m.state
            .accounts
            .records
            .get("alice")
            .unwrap()
            .passkeys
            .len(),
        1,
        "no passkey yet"
    );
    // Replay: the code is spent, and the signature used.
    assert!(m.run(start("alice", real)).is_err(), "replay");
    // A second code does not start a second recovery while one is pending.
    let (code2, key2) = recovery_code();
    set_code(&mut m, &mut alice, "alice", &key2);
    let (_d2, cred2) = new_device();
    let second = crate::proof::sign_recover(&code2, "alice", &cred2, 101);
    assert_eq!(
        m.run(start_with(&key2, "alice", &cred2, 101, second))
            .unwrap_err(),
        ACCOUNT_RECOVERY_PENDING
    );

    // Cancel: not bob's passkey, not the pending passkey itself, not for
    // another passkey; alice's, once.
    let cancel = |consent| SystemCmd::CancelAccountRecovery {
        account: "alice".into(),
        credential_id: cred.id.clone(),
        consent,
        at: 0,
    };
    let args = json!({ "credentialId": cred.id });
    let by_bob = consent(&mut bob, "account:alice", "__cancel_recovery", &args);
    assert!(m.run(cancel(by_bob)).is_err(), "another account");
    let by_new = consent(&mut device, "account:alice", "__cancel_recovery", &args);
    assert!(m.run(cancel(by_new)).is_err(), "the pending passkey");
    let wrong = consent(
        &mut alice,
        "account:alice",
        "__cancel_recovery",
        &json!({ "credentialId": cred2.id }),
    );
    assert!(m
        .run(SystemCmd::CancelAccountRecovery {
            account: "alice".into(),
            credential_id: cred2.id.clone(),
            consent: wrong,
            at: 0,
        })
        .is_err());
    needs_consent(
        &mut m,
        &mut alice,
        ("account:alice", "__cancel_recovery"),
        &args,
        &json!({ "credentialId": "another" }),
        cancel,
    );
    assert!(m.state.recovery.pending.is_empty());
    // Cancelled, so nothing to finish.
    let (_t, hash, record) = refresh_token("alice", &cred.id, "s2");
    assert_eq!(
        m.run(finish_with(
            &mut device,
            "alice",
            u64::MAX,
            (&hash, &record)
        ))
        .unwrap_err(),
        NO_ACCOUNT_RECOVERY_PENDING
    );
}

/// The finish waits out the delay, judged at its own time; only the
/// passkey the start logged signs it, over the session it opens. It adds
/// that passkey, ends every session the account had and opens the new
/// one, once.
#[test]
fn an_account_recovery_finishes_after_the_delay_with_the_new_passkey() {
    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    // Alice's lost device still has a session.
    let (_t, old_hash, old) = refresh_token("alice", &alice.credential_id(), "s1");
    let c = consent(
        &mut alice,
        "session",
        "__sign_in",
        &super::sign_in_args(&old_hash, &old, &[]),
    );
    let _ok = m
        .run(SystemCmd::CreateRefresh {
            hash: old_hash.clone(),
            record: old,
            consent: c,
            then: Vec::new(),
        })
        .unwrap();
    let (code, key) = recovery_code();
    set_code(&mut m, &mut alice, "alice", &key);
    let (mut device, cred) = new_device();
    let signature = crate::proof::sign_recover(&code, "alice", &cred, 200);
    let _ok = m
        .run(start_with(&key, "alice", &cred, 200, signature))
        .unwrap();
    let ready = 200 + crate::types::RECOVERY_DELAY_SECS;
    let (_t, hash, record) = refresh_token("alice", &cred.id, "s2");

    // Before the delay: refused, and the assertion is not spent.
    let early = finish_with(&mut device, "alice", ready - 1, (&hash, &record));
    assert_eq!(m.run(early).unwrap_err(), RECOVERY_NOT_READY);
    // Not alice's old passkey, nor bob's: only the one the start logged.
    assert!(m
        .run(finish_with(&mut alice, "alice", ready, (&hash, &record)))
        .is_err());
    assert!(m
        .run(finish_with(&mut bob, "alice", ready, (&hash, &record)))
        .is_err());
    // Not a session naming another passkey or bound to a package.
    let (_t, h2, mut other) = refresh_token("alice", &alice.credential_id(), "s3");
    assert!(m
        .run(finish_with(&mut device, "alice", ready, (&h2, &other)))
        .is_err());
    other.passkey = Some(cred.id.clone());
    other.app = Some("pkg".into());
    assert!(m
        .run(finish_with(&mut device, "alice", ready, (&h2, &other)))
        .is_err());
    // Bob's account has no recovery under way.
    let (_t, h3, for_bob) = refresh_token("bob", &cred.id, "s4");
    assert_eq!(
        m.run(finish_with(&mut device, "bob", ready, (&h3, &for_bob)))
            .unwrap_err(),
        NO_ACCOUNT_RECOVERY_PENDING
    );
    // A sign-in assertion over another session does not finish this one.
    let (_t, h4, r4) = refresh_token("alice", &cred.id, "s5");
    let mut crossed = finish_with(&mut device, "alice", ready, (&h4, &r4));
    if let SystemCmd::FinishAccountRecovery { refresh, .. } = &mut crossed {
        *refresh = RefreshGrant {
            hash: hash.clone(),
            record: record.clone(),
        };
    }
    assert!(m.run(crossed).is_err());

    let finish = finish_with(&mut device, "alice", ready, (&hash, &record));
    let out = m.run(finish.clone()).unwrap();
    assert_eq!(out["revoked"], json!(1));
    let a = &m.state.accounts.records.get("alice").unwrap();
    assert_eq!(a.passkeys.len(), 2);
    assert!(
        a.passkeys
            .iter()
            .any(|c| c.id == cred.id && c.sign_count > 0),
        "the finish's counter is kept"
    );
    assert_eq!(m.state.accounts.credentials.get(&cred.id).unwrap(), "alice");
    assert!(m.state.recovery.pending.is_empty());
    assert!(
        !m.state.sessions.refresh.contains_key(&old_hash),
        "the old session ended"
    );
    assert!(m.state.sessions.revoked_sessions.contains("s1"));
    // The new session lives in its session group, where the node puts it.
    assert!(
        !m.state.sessions.refresh.contains_key(&hash),
        "root keeps no copy"
    );
    // Replay: nothing is pending any more.
    assert_eq!(m.run(finish).unwrap_err(), NO_ACCOUNT_RECOVERY_PENDING);
    // The new passkey signs in as any of the account's.
    let (_t, h5, mut r5) = refresh_token("alice", &cred.id, "s6");
    // Its session outlives the recovery's delay, past which proofs are forgotten.
    r5.expires_at = u64::MAX;
    let c = consent(
        &mut device,
        "session",
        "__sign_in",
        &super::sign_in_args(&h5, &r5, &[]),
    );
    let _ok = m
        .run(SystemCmd::CreateRefresh {
            hash: h5,
            record: r5,
            consent: c,
            then: Vec::new(),
        })
        .unwrap();
}

/// An API key of `account`, kept under `hash`.
fn api_key(m: &mut SystemMachine, hash: &str, account: &str) {
    let record: crate::types::ApiKeyRecord = serde_json::from_value(json!({
        "keyId": hash, "account": account, "label": "ci", "apps": null,
        "methods": null, "readOnly": false, "allowConfirm": false, "expiresAt": 99,
    }))
    .unwrap();
    let _prev = m.state.accounts.api_keys.insert(hash.into(), record);
}

/// Start alice's recovery with a new device's passkey: the finish that
/// device signs once the delay passed.
fn ready_recovery(m: &mut SystemMachine, alice: &mut Soft) -> SystemCmd {
    let (code, key) = recovery_code();
    set_code(m, alice, "alice", &key);
    let (mut device, cred) = new_device();
    let signature = crate::proof::sign_recover(&code, "alice", &cred, 200);
    let _ok = m
        .run(start_with(&key, "alice", &cred, 200, signature))
        .unwrap();
    let ready = 200 + crate::types::RECOVERY_DELAY_SECS;
    let (_t, hash, record) = refresh_token("alice", &cred.id, "s2");
    finish_with(&mut device, "alice", ready, (&hash, &record))
}

/// Whoever stole the lost passkey keeps no machine credential: the
/// finish revokes every API key of the account, and no other account's.
#[test]
fn an_account_recovery_revokes_the_accounts_api_keys() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    api_key(&mut m, "a1", "alice");
    api_key(&mut m, "a2", "alice");
    api_key(&mut m, "b1", "bob");
    let finish = ready_recovery(&mut m, &mut alice);
    let out = m.run(finish).unwrap();
    assert_eq!(out["revokedApiKeys"], json!(2), "{out}");
    assert_eq!(
        m.state.accounts.api_keys.keys().collect::<Vec<_>>(),
        ["b1"],
        "alice's keys are gone, bob's stays"
    );
}

/// State written before account recovery reads with no codes and no
/// recovery under way, and writes back the same bytes; state holding
/// both reads back as written.
#[test]
fn state_from_before_account_recovery_reads_and_writes_as_before() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(before.get("recoveryKeys").is_none());
    assert!(before.get("accountRecoveries").is_none());
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert!(restored.recovery.codes.is_empty());
    assert!(restored.recovery.pending.is_empty());
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);
    assert_eq!(
        serde_json::to_vec(&restored).unwrap(),
        serde_json::to_vec(&m.state).unwrap()
    );

    let (code, key) = recovery_code();
    set_code(&mut m, &mut alice, "alice", &key);
    let (_device, cred) = new_device();
    let signature = crate::proof::sign_recover(&code, "alice", &cred, 5);
    let _ok = m
        .run(start_with(&key, "alice", &cred, 5, signature))
        .unwrap();
    let (_code, key2) = recovery_code();
    set_code(&mut m, &mut alice, "alice", &key2);
    let now = serde_json::to_value(&m.state).unwrap();
    assert_eq!(now["recoveryKeys"][&key2], json!("alice"));
    assert_eq!(
        now["accountRecoveries"]["alice"]["readyAt"],
        json!(5 + crate::types::RECOVERY_DELAY_SECS)
    );
    let restored: SystemState = serde_json::from_value(now.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), now);
}

/// An imported record's release (named, else the one its bundle is recorded from) must ship its
/// bundle as this cluster holds that package, under the same signer: one held here under
/// another signer, with other bytes, is refused.
#[test]
fn an_import_refuses_a_release_that_does_not_ship_its_bundle_here() {
    use super::{BackupHolder, ImportedApp};
    let old = lineage_fixture();
    let holder = BackupHolder::Org("org".into());
    let slice = old.state.holder_slice(&holder);
    let mut m = SystemMachine::default();
    let _ok = m.run_unproven(genesis(Governance::default())).unwrap();
    register(&mut m, 1, "replica");
    let mut theirs = old.state.packages.records["q"].clone();
    theirs.signer_id = "did:key:other".into();
    let v = theirs.versions.get_mut("1.0.0").unwrap();
    let _prev = v.services.insert(String::new(), "b-other".into());
    let _prev = m.state.packages.records.insert("q".into(), theirs);
    let import = SystemCmd::ImportHolder {
        holder: holder.clone(),
        slice: Box::new(slice),
        slice_sha256: "cd".repeat(32),
        public_key: "ef".repeat(32),
        seed: 1,
        apps: vec![ImportedApp {
            app_id: "plain".into(),
            replicas: vec![1],
            source: crate::types::RestoreSource {
                name: "app-plain.rbak".into(),
                sha256: "ab".repeat(32),
                index: 9,
            },
        }],
        at: 7,
        proof: Value::Null,
    };
    // Refused whole: nothing of the slice is written, its bundle records included.
    let before = serde_json::to_value(&m.state).unwrap();
    let refused = m.run_unproven(import.clone()).unwrap_err();
    assert!(refused.message().contains("ship"), "{refused}");
    assert_eq!(serde_json::to_value(&m.state).unwrap(), before);
    // A record that names no release is judged by the release its bundle is recorded from.
    let SystemCmd::ImportHolder { mut slice, .. } = import.clone() else {
        unreachable!()
    };
    slice.apps.get_mut("plain").unwrap().release = None;
    let mut bare = import;
    if let SystemCmd::ImportHolder { slice: s, .. } = &mut bare {
        *s = slice;
    }
    let refused = m.run_unproven(bare).unwrap_err();
    assert!(refused.message().contains("ship"), "{refused}");
    assert!(!m.state.apps.records.contains_key("plain"));
}

/// A release-less record is judged by this cluster's own record of its bundle where it has one,
/// which must agree with the slice's; the slice must carry the bundle and its package (the
/// signer is always checked), and the release must ship the record's compute part too.
#[test]
fn an_import_judges_a_release_less_record_by_its_bundles_attribution() {
    use super::{BackupHolder, ImportedApp};
    let old = lineage_fixture();
    let holder = BackupHolder::Org("org".into());
    let mut slice = old.state.holder_slice(&holder);
    slice.apps.get_mut("plain").unwrap().release = None;
    let fresh = || {
        let mut m = SystemMachine::default();
        let _ok = m.run_unproven(genesis(Governance::default())).unwrap();
        register(&mut m, 1, "replica");
        m
    };
    let import = |slice: &super::HolderSlice| SystemCmd::ImportHolder {
        holder: holder.clone(),
        slice: Box::new(slice.clone()),
        slice_sha256: "cd".repeat(32),
        public_key: "ef".repeat(32),
        seed: 1,
        apps: vec![ImportedApp {
            app_id: "plain".into(),
            replicas: vec![1],
            source: crate::types::RestoreSource {
                name: "app-plain.rbak".into(),
                sha256: "ab".repeat(32),
                index: 9,
            },
        }],
        at: 7,
        proof: Value::Null,
    };
    let refused = |m: &mut SystemMachine, slice: &super::HolderSlice, why: &str| {
        let e = m.run_unproven(import(slice)).unwrap_err();
        assert!(e.message().contains("ship"), "{why}: {e}");
        assert!(!m.state.apps.records.contains_key("plain"), "{why}");
    };
    // The unit a run moved it for is the old cluster's: its run does not come along.
    let mut in_unit = slice.clone();
    in_unit.apps.get_mut("plain").unwrap().moved_with = Some(crate::types::UnitMove {
        instance: "i".into(),
        package: "q".into(),
        version: "1.0.0".into(),
    });
    let mut m = fresh();
    let _ok = m.run_unproven(import(&in_unit)).unwrap();
    assert_eq!(m.state.apps.records["plain"].moved_with, None);

    // Here the bundle is recorded from another release than the slice says.
    let mut m = fresh();
    let mut ours = old.state.packages.bundles["b-q"].clone();
    ours.package = Some(PackageRef {
        package: "x".into(),
        version: "9.0.0".into(),
        service: None,
        compute: false,
    });
    let _prev = m.state.packages.bundles.insert("b-q".into(), ours);
    refused(&mut m, &slice, "another attribution here");

    let mut no_bundle = slice.clone();
    let _gone = no_bundle.bundles.remove("b-q");
    let mut m = fresh();
    let _prev = m
        .state
        .packages
        .bundles
        .insert("b-q".into(), old.state.packages.bundles["b-q"].clone());
    refused(&mut m, &no_bundle, "no bundle entry in the slice");

    // The package held here under another signer, the slice carrying none to compare.
    let mut no_package = slice.clone();
    let _gone = no_package.packages.remove("q");
    let mut m = fresh();
    let mut theirs = old.state.packages.records["q"].clone();
    theirs.signer_id = "did:key:other".into();
    let _prev = m.state.packages.records.insert("q".into(), theirs);
    refused(&mut m, &no_package, "no package entry in the slice");

    let mut compute = slice.clone();
    compute.apps.get_mut("plain").unwrap().compute_bundle = Some("c-elsewhere".into());
    refused(
        &mut fresh(),
        &compute,
        "a compute part its release does not ship",
    );
}

/// The owner (and only the owner) sets the key with a passkey; then the
/// seed, and nothing else, starts a recovery for the account it signed
/// for; the owner cancels with a passkey; the recovering account finishes
/// with its own passkey once the delay passed, and takes the
/// organization and the previous owner's apps in it.
#[test]
fn recovery_needs_the_owners_passkey_the_seed_and_the_delay() {
    let (mut m, mut alice, mut bob, mut carol) = proven_cluster();
    let _ = m
        .state
        .apps
        .records
        .get_mut("app")
        .map(|a| a.org = "org".into());
    let key = Some(public(&SEED));
    let args = json!({ "publicKey": key });

    // No key yet: the seed starts nothing.
    assert_eq!(
        m.run(start(&SEED, "carol", "n0", 100)).unwrap_err(),
        NO_RECOVERY_KEY
    );
    // A member's own passkey does not set it.
    let by_bob = consent(&mut bob, "org:org", "__set_recovery_key", &args);
    assert_eq!(
        m.run(set_key(key.clone(), "bob", by_bob)).unwrap_err(),
        OWNER_ONLY_RECOVERY
    );
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__set_recovery_key"),
        &args,
        &json!({ "publicKey": public(&[1; 32]) }),
        |c| set_key(key.clone(), "alice", c),
    );
    assert_eq!(
        m.state.orgs.records["org"]
            .recovery
            .as_ref()
            .unwrap()
            .set_at,
        10
    );

    // A wrong seed, a signature for another account, and another org's
    // signature are refused where the command applies.
    assert!(m.run(start(&[1; 32], "carol", "n1", 100)).is_err());
    assert!(m
        .run(start_signed_for(&SEED, "carol", "bob", "n1", 100))
        .is_err());
    let mut other_org = start(&SEED, "carol", "n1", 100);
    if let SystemCmd::StartRecovery { org, .. } = &mut other_org {
        *org = "elsewhere".into();
    }
    assert!(m.run(other_org).is_err());

    // The seed's signature for carol: pending, and only one at a time.
    let out = m.run(start(&SEED, "carol", "n1", 100)).unwrap();
    assert_eq!(
        out["readyAt"],
        json!(100 + crate::types::RECOVERY_DELAY_SECS)
    );
    assert_eq!(
        m.run(start(&SEED, "bob", "n2", 101)).unwrap_err(),
        RECOVERY_PENDING
    );

    // The owner cancels; the same signature cannot start it again.
    let cancel = |actor: &str, c| SystemCmd::CancelRecovery {
        org: "org".into(),
        account: "carol".into(),
        actor: actor.into(),
        consent: c,
    };
    let by_bob = consent(
        &mut bob,
        "org:org",
        "__cancel_recovery",
        &json!({ "account": "carol" }),
    );
    assert_eq!(
        m.run(cancel("bob", by_bob)).unwrap_err(),
        OWNER_ONLY_RECOVERY
    );
    let by_alice = consent(
        &mut alice,
        "org:org",
        "__cancel_recovery",
        &json!({ "account": "carol" }),
    );
    let _ok = m.run(cancel("alice", by_alice)).unwrap();
    assert_eq!(
        m.run(start(&SEED, "carol", "n1", 100)).unwrap_err(),
        "that recovery signature was used already"
    );

    // Started again; finished only by carol, with her passkey, after the delay.
    let _ok = m.run(start(&SEED, "carol", "n3", 200)).unwrap();
    let ready = 200 + crate::types::RECOVERY_DELAY_SECS;
    let finish = |actor: &str, at: u64, c| SystemCmd::FinishRecovery {
        org: "org".into(),
        at,
        actor: actor.into(),
        consent: c,
    };
    let args = json!({ "org": "org" });
    let early = consent(&mut carol, "org:org", "__finish_recovery", &args);
    assert_eq!(
        m.run(finish("carol", ready - 1, early)).unwrap_err(),
        RECOVERY_NOT_READY
    );
    let by_bob = consent(&mut bob, "org:org", "__finish_recovery", &args);
    assert_eq!(
        m.run(finish("bob", ready, by_bob)).unwrap_err(),
        NO_RECOVERY_PENDING
    );
    let by_alice_for_carol = consent(&mut alice, "org:org", "__finish_recovery", &args);
    assert!(m.run(finish("carol", ready, by_alice_for_carol)).is_err());
    let _prev = m.state.packages.package_origins.insert(
        NOTES.into(),
        crate::origins::PackageOrigin {
            package: "p".into(),
            rp_id: "notes.example.com".into(),
            added_by: "alice".into(),
            added_at: 1,
            served: false,
            app: Some("app".into()),
            registration: "r".into(),
        },
    );
    grant_operator(&mut m, &[crate::system::Grantee::App("app".into())]);
    // An app of hers on its way into the organization, with her and bob.
    let mut app = m.state.apps.records["app"].clone();
    app.app_id = "moving".into();
    let waiting = WaitingMove {
        to: "org".into(),
        judged: JudgedMove {
            app,
            reached: ["alice", "bob"]
                .map(|m| (m.to_owned(), OrgRole::Member))
                .into(),
            read_only: Default::default(),
            owner_reached: true,
            nonce: "m".into(),
        },
        actor: "alice".into(),
    };
    let _new = (m.state.apps.waiting_moves).insert("moving".into(), waiting);
    let done = m
        .run(finish(
            "carol",
            ready,
            consent(&mut carol, "org:org", "__finish_recovery", &args),
        ))
        .unwrap();
    assert_eq!(done["previousOwners"], json!(["alice"]));
    assert!(
        m.state.deployments.operator_secrets["API_KEY"]
            .grants
            .is_empty(),
        "an operator secret granted to the previous owner's instance"
    );
    assert_eq!(
        *m.state.deployments.operator_secrets_version, 1,
        "the drop moved it"
    );
    let o = &m.state.orgs.records["org"];
    assert_eq!(o.role("carol"), Some(OrgRole::Owner));
    assert_eq!(o.role("alice"), None, "the previous owner left");
    assert_eq!(o.role("bob"), Some(OrgRole::Member));
    assert!(o.recovery.as_ref().unwrap().pending.is_none());
    assert_eq!(
        m.state.apps.records["app"].owner, "carol",
        "the org's apps moved with it"
    );
    let judged = &m.state.apps.waiting_moves["moving"].judged;
    assert_eq!(judged.reached, [("bob".to_owned(), OrgRole::Member)]);
    assert_eq!(judged.app.owner, "carol", "as the organization's own apps");
    assert_eq!(m.state.origins_of_app("app").count(), 0);
    assert!(
        m.state.origin_registration(NOTES, Some("p"), "r").is_none(),
        "the previous owner's sessions there end"
    );
    // Alice's passkeys and account are her own still.
    assert!(m.state.accounts.records.contains_key("alice"));
}

/// Rotating the key cancels a pending recovery and retires the old seed;
/// removing it leaves nothing to recover with.
#[test]
fn rotating_the_recovery_key_retires_the_old_seed() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let set = |m: &mut SystemMachine, alice: &mut Soft, key: Option<String>| {
        let c = consent(
            alice,
            "org:org",
            "__set_recovery_key",
            &json!({ "publicKey": key }),
        );
        m.run(set_key(key, "alice", c)).unwrap();
    };
    set(&mut m, &mut alice, Some(public(&SEED)));
    let _ok = m.run(start(&SEED, "carol", "n1", 100)).unwrap();
    set(&mut m, &mut alice, Some(public(&[2; 32])));
    assert!(m.state.orgs.records["org"]
        .recovery
        .as_ref()
        .unwrap()
        .pending
        .is_none());
    assert!(
        m.run(start(&SEED, "carol", "n2", 100)).is_err(),
        "the old seed"
    );
    let _ok = m.run(start(&[2; 32], "carol", "n2", 100)).unwrap();
    set(&mut m, &mut alice, None);
    assert!(m.state.orgs.records["org"].recovery.is_none());
    assert_eq!(
        m.run(start(&[2; 32], "carol", "n3", 100)).unwrap_err(),
        NO_RECOVERY_KEY
    );
    // A key that is not an Ed25519 public key is refused.
    let bad = Some("not-a-key".to_owned());
    let c = consent(
        &mut alice,
        "org:org",
        "__set_recovery_key",
        &json!({ "publicKey": bad }),
    );
    assert!(m.run(set_key(bad, "alice", c)).is_err());
}

/// An organization written before recovery keys reads with none and
/// writes back the same bytes, so a snapshot from before restores
/// unchanged; its owner can set a key afterwards.
#[test]
fn state_from_before_recovery_reads_with_none_and_writes_as_before() {
    let written = json!({
        "orgId": "org", "name": "Docs", "members": { "alice": "owner" }, "teams": {},
        "defaultCapabilities": crate::types::caps::DEFAULT, "capabilities": {},
        "approvedReleases": ["2.0.0"], "outboundApprovals": {}, "metadata": null,
        "memberMetadata": {}, "upgradeRuns": {},
    });
    let org: crate::types::Org = serde_json::from_value(written.clone()).unwrap();
    assert!(org.recovery.is_none());
    assert_eq!(serde_json::to_value(&org).unwrap(), written);
    // `CreateOrg` as the previous release logged it.
    let cmd: SystemCmd = serde_json::from_value(json!({
        "op": "createOrg", "args": { "org_id": "o2", "name": "N", "actor": "alice", "release": null }
    }))
    .unwrap();
    assert!(matches!(
        cmd,
        SystemCmd::CreateOrg {
            recovery_key: None,
            at: 0,
            ..
        }
    ));

    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let _prev = m.state.orgs.records.insert("org".into(), org);
    let before = serde_json::to_value(&m.state).unwrap();
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);
    let key = Some(public(&SEED));
    let c = consent(
        &mut alice,
        "org:org",
        "__set_recovery_key",
        &json!({ "publicKey": key }),
    );
    let _ok = m.run(set_key(key.clone(), "alice", c)).unwrap();
    assert_eq!(
        m.state.orgs.records["org"]
            .recovery
            .as_ref()
            .map(|r| &r.public_key),
        key.as_ref()
    );
}

fn set_backup_key(holder: BackupHolder, public_key: &str, actor: &str, proof: Value) -> SystemCmd {
    SystemCmd::SetBackupKey {
        holder,
        public_key: public_key.into(),
        actor: actor.into(),
        at: 5,
        proof,
        standing: None,
    }
}

/// Where owners upgrade apps, each app's backups open with its owner's key:
/// an organization's, set by those who upgrade all its apps, or a personal
/// app's owner's, set by that account; each with their own passkey over the
/// key, once. The operator sets none.
#[test]
fn backup_keys_are_set_by_whoever_upgrades_the_apps() {
    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    let mut org_app = m.state.apps.records["app"].clone();
    org_app.app_id = "oa".into();
    org_app.org = "org".into();
    let _prev = m.state.apps.records.insert("oa".into(), org_app);
    // Alice's app made without an organization is in her personal one.
    assert_eq!(
        m.state.backup_holder(&m.state.apps.records["app"]),
        BackupHolder::Org(p("alice"))
    );
    assert_eq!(
        m.state.backup_holder(&m.state.apps.records["oa"]),
        BackupHolder::Org("org".into())
    );
    let key = "ab".repeat(32);
    let args = json!({ "publicKey": key });
    needs_consent(
        &mut m,
        &mut alice,
        ("account:alice", "__set_backup_key"),
        &args,
        &json!({ "publicKey": "cd".repeat(32) }),
        |c| set_backup_key(BackupHolder::Account("alice".into()), &key, "alice", c),
    );
    assert_eq!(
        m.state.recovery.backup_keys["account:alice"].public_key,
        key
    );
    assert_eq!(m.state.recovery.backup_keys["account:alice"].set_at, 5);
    // Bob's passkey sets neither alice's key nor the organization's, where
    // he is a member without MANAGE_PACKAGE.
    let c = consent(&mut bob, "account:alice", "__set_backup_key", &args);
    assert_eq!(
        refused(
            &mut m,
            set_backup_key(BackupHolder::Account("alice".into()), &key, "bob", c)
        ),
        NOT_BACKUP_HOLDER
    );
    let c = consent(&mut bob, "org:org", "__set_backup_key", &args);
    assert_eq!(
        refused(
            &mut m,
            set_backup_key(BackupHolder::Org("org".into()), &key, "bob", c)
        ),
        NOT_BACKUP_HOLDER
    );
    // The organization's owner upgrades its apps, so sets its key.
    let c = consent(&mut alice, "org:org", "__set_backup_key", &args);
    let _ok = m
        .run(set_backup_key(
            BackupHolder::Org("org".into()),
            &key,
            "alice",
            c,
        ))
        .unwrap();
    assert_eq!(m.state.recovery.backup_keys["org:org"].set_by, "alice");
    // A key that is not 32 bytes of lowercase hex, or all zeros, is refused.
    for bad in ["ab".repeat(31), "AB".repeat(32), "0".repeat(64)] {
        let c = consent(
            &mut alice,
            "account:alice",
            "__set_backup_key",
            &json!({ "publicKey": bad }),
        );
        assert_eq!(
            refused(
                &mut m,
                set_backup_key(BackupHolder::Account("alice".into()), &bad, "alice", c)
            ),
            BAD_BACKUP_KEY
        );
    }
    // The operator does not upgrade apps here, so holds no backup key.
    let proof = signed("operator", "__set_backup_key", &args);
    assert_eq!(
        refused(
            &mut m,
            set_backup_key(BackupHolder::Operator, &key, OPERATOR, proof)
        ),
        NOT_BACKUP_HOLDER
    );
}

/// Where the operator upgrades apps, every app's backups open with the
/// operator's key, set with its signature over the key, once; no owner
/// sets one.
#[test]
fn where_the_operator_upgrades_apps_it_holds_the_backup_key() {
    let mut m = SystemMachine::default();
    let _ok = m
        .run(SystemCmd::Genesis {
            governance: all(Authority::Operator),
            release: Some("2.0.0".into()),
            operator_key: Some(operator_signer().1),
            nodes: vec![],
        })
        .unwrap();
    let mut alice = Soft::new("localhost", "http://localhost:3000");
    let _ok = m.run(account_with("alice", &mut alice)).unwrap();
    let app: crate::types::AppRecord = serde_json::from_value(json!({
        "appId": "app", "name": "app", "group": 2, "bundle": "b1",
        "owner": "alice", "org": p("alice"), "replicas": [1], "createdAt": 0
    }))
    .unwrap();
    assert_eq!(m.state.backup_holder(&app), BackupHolder::Operator);
    let key = "ab".repeat(32);
    needs_signature(
        &mut m,
        ("operator", "__set_backup_key"),
        &json!({ "publicKey": key }),
        &json!({ "publicKey": "cd".repeat(32) }),
        |p| set_backup_key(BackupHolder::Operator, &key, OPERATOR, p),
    );
    assert_eq!(m.state.recovery.backup_keys["operator"].public_key, key);
    let c = consent(
        &mut alice,
        "account:alice",
        "__set_backup_key",
        &json!({ "publicKey": key }),
    );
    assert_eq!(
        refused(
            &mut m,
            set_backup_key(BackupHolder::Account("alice".into()), &key, "alice", c)
        ),
        NOT_BACKUP_HOLDER
    );
}

/// An organization's slice comes in whole, admitted by the operator's
/// signature over exactly its files, and only where nothing of it is here:
/// its org, people (with their passkeys, which sign in as them) and apps, each
/// app waiting in a new group for its file on the seed, with no move under way; its backup key is the
/// one its files were sealed to.
#[test]
fn an_organizations_slice_is_imported_once_with_the_operators_signature() {
    use super::{import_holder_args, ImportedApp, ALREADY_HERE};
    use crate::types::RestoreSource;
    let (mut old, _alice, _bob, _carol) = proven_cluster();
    let mut org_app = old.state.apps.records["app"].clone();
    org_app.app_id = "oa".into();
    org_app.org = "org".into();
    org_app.replicas = vec![1, 2, 3, 4];
    org_app.moving = Some("cut short".into());
    let _prev = old.state.apps.records.insert("oa".into(), org_app);
    let _prev = old.state.packages.bundles.insert(
        "b1".into(),
        super::BundleRecord {
            hash: "b1".into(),
            size: 1,
            uploaded_by: "alice".into(),
            package: None,
        },
    );
    let holder = BackupHolder::Org("org".into());
    let slice = old.state.holder_slice(&holder);
    assert_eq!(slice.apps.keys().collect::<Vec<_>>(), ["oa"]);
    assert_eq!(slice.accounts.len(), 2, "the org's members: alice and bob");

    // A cluster that never held them.
    let mut m = SystemMachine::default();
    let _ok = m
        .run(SystemCmd::Genesis {
            governance: all(Authority::Owner),
            release: Some("2.0.0".into()),
            operator_key: Some(operator_signer().1),
            nodes: [1, 2, 3]
                .map(|id| crate::types::NodeRecord {
                    id,
                    addr: format!("http://n{id}/"),
                    zone: String::new(),
                    role: crate::types::NodeRole::Replica,
                    pool: String::new(),
                    slots: 0,
                })
                .to_vec(),
        })
        .unwrap();
    let apps = vec![ImportedApp {
        app_id: "oa".into(),
        replicas: vec![2, 1, 3],
        source: RestoreSource {
            name: "app-oa.rbak".into(),
            sha256: "ab".repeat(32),
            index: 9,
        },
    }];
    let import = |proof: Value| SystemCmd::ImportHolder {
        holder: holder.clone(),
        slice: Box::new(slice.clone()),
        slice_sha256: "cd".repeat(32),
        public_key: "ef".repeat(32),
        seed: 2,
        apps: apps.clone(),
        at: 7,
        proof,
    };
    let args = import_holder_args(&holder, &"cd".repeat(32), &apps);
    needs_signature(
        &mut m,
        ("cluster", "__recover_holder"),
        &args,
        &json!({ "holder": "org:other" }),
        import,
    );
    let app = &m.state.apps.records["oa"];
    assert_eq!((&app.replicas[..], &app.moving), (&[2, 1, 3][..], &None));
    let restore = app.restore.as_ref().unwrap();
    assert_eq!(restore.seed, Some(2));
    assert_eq!(restore.source.as_ref().unwrap().index, 9);
    assert!(m.state.orgs.records.contains_key("org"));
    let alice_key = &old.state.accounts.records.get("alice").unwrap().passkeys[0].id;
    assert_eq!(
        m.state
            .account_of_credential(alice_key)
            .map(|(a, _)| a.account_id),
        Some("alice".to_owned()),
        "she signs in with the passkey she had"
    );
    assert_eq!(
        m.state.recovery.backup_keys["org:org"].public_key,
        "ef".repeat(32)
    );
    // Once: the organization is here now.
    let proof = signed("cluster", "__recover_holder", &args);
    assert_eq!(refused(&mut m, import(proof)), ALREADY_HERE);
}

/// Setting an organization's backup key is judged on the state when it
/// applies: an admin may, and once removed from the organization may not,
/// whatever they held before.
#[test]
fn a_removed_member_no_longer_sets_the_organizations_backup_key() {
    let (mut m, _alice, mut bob, _carol) = proven_cluster();
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Admin);
    let holder = BackupHolder::Org("org".into());
    let key = "ab".repeat(32);
    let c = consent(
        &mut bob,
        "org:org",
        "__set_backup_key",
        &json!({ "publicKey": key }),
    );
    let _ok = m
        .run(set_backup_key(holder.clone(), &key, "bob", c))
        .unwrap();
    assert_eq!(m.state.recovery.backup_keys["org:org"].set_by, "bob");
    let _gone = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .remove("bob");
    let other = "cd".repeat(32);
    let c = consent(
        &mut bob,
        "org:org",
        "__set_backup_key",
        &json!({ "publicKey": other }),
    );
    assert_eq!(
        refused(&mut m, set_backup_key(holder, &other, "bob", c)),
        NOT_BACKUP_HOLDER
    );
    assert_eq!(m.state.recovery.backup_keys["org:org"].public_key, key);
}

/// Regression: an organization's backup key, which every app of it is
/// backed up to in full, was set by any member holding `MANAGE_PACKAGE`
/// organization-wide, though only its owner and admins upgrade its apps. It is
/// set only by those who approve its upgrades.
#[test]
fn an_organizations_backup_key_is_set_by_its_owner_and_admins() {
    use crate::types::caps;

    let key = "ab".repeat(32);
    let args = json!({ "publicKey": key });
    let set = |m: &mut SystemMachine, pk: &mut Soft, actor: &str| {
        let c = consent(pk, "org:org", "__set_backup_key", &args);
        m.run(set_backup_key(
            BackupHolder::Org("org".into()),
            &key,
            actor,
            c,
        ))
    };
    let manages_apps = |m: &mut SystemMachine| {
        let _prev = m
            .state
            .orgs
            .records
            .get_mut("org")
            .unwrap()
            .capabilities
            .insert("bob".into(), caps::MANAGE_PACKAGE);
        assert!(m.state.manages_apps_self("org", "bob", None));
        assert!(!m.state.approves_upgrades("org", "bob"));
    };

    // Refused for him; the owner, and an admin, set it.
    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    manages_apps(&mut m);
    assert_eq!(set(&mut m, &mut bob, "bob").unwrap_err(), NOT_BACKUP_HOLDER);
    assert!(!m.state.recovery.backup_keys.contains_key("org:org"));
    let _ok = set(&mut m, &mut alice, "alice").unwrap();
    assert_eq!(m.state.recovery.backup_keys["org:org"].set_by, "alice");
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Admin);
    let _ok = set(&mut m, &mut bob, "bob").unwrap();
    assert_eq!(m.state.recovery.backup_keys["org:org"].set_by, "bob");
}

/// An imported package keeps its governing organization only where that organization exists
/// here (or comes with the slice): otherwise the import is refused, nothing applied.
#[test]
fn an_import_naming_a_governing_organization_that_is_not_here_is_refused() {
    use super::{BackupHolder, ImportedApp};
    let old = lineage_fixture();
    let holder = BackupHolder::Org("org".into());
    let import = |governing: &str| {
        let mut slice = old.state.holder_slice(&holder);
        slice.packages.get_mut("p").unwrap().governing_org = Some(governing.into());
        SystemCmd::ImportHolder {
            holder: holder.clone(),
            slice: Box::new(slice),
            slice_sha256: "cd".repeat(32),
            public_key: "ef".repeat(32),
            seed: 1,
            apps: vec![ImportedApp {
                app_id: "kv".into(),
                replicas: vec![1],
                source: crate::types::RestoreSource {
                    name: "app-kv.rbak".into(),
                    sha256: "ab".repeat(32),
                    index: 9,
                },
            }],
            at: 7,
            proof: Value::Null,
        }
    };
    let mut m = SystemMachine::default();
    let _ok = m.run_unproven(genesis(Governance::default())).unwrap();
    register(&mut m, 1, "replica");
    *m.state.cluster_version = Some("1.0.2".into());
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(m.run_unproven(import("elsewhere")).is_err());
    assert_eq!(serde_json::to_value(&m.state).unwrap(), before);
    let _ok = m.run_unproven(import("org")).unwrap();
    assert_eq!(
        m.state.packages.records["p"].governing_org.as_deref(),
        Some("org")
    );
}

/// An import cannot take a package from the organization its key is bound to here, even by
/// naming the slice's own organization as the one governing it.
#[test]
fn an_import_does_not_take_a_package_from_a_key_bound_here() {
    use super::{BackupHolder, ImportedApp};
    let old = lineage_fixture();
    let holder = BackupHolder::Org("org".into());
    let mut slice = old.state.holder_slice(&holder);
    let signer = slice.packages["p"].signer_id.clone();
    slice.packages.get_mut("p").unwrap().governing_org = Some("org".into());
    let import = SystemCmd::ImportHolder {
        holder: holder.clone(),
        slice: Box::new(slice),
        slice_sha256: "cd".repeat(32),
        public_key: "ef".repeat(32),
        seed: 1,
        apps: vec![ImportedApp {
            app_id: "kv".into(),
            replicas: vec![1],
            source: crate::types::RestoreSource {
                name: "app-kv.rbak".into(),
                sha256: "ab".repeat(32),
                index: 9,
            },
        }],
        at: 7,
        proof: Value::Null,
    };
    let mut m = SystemMachine::default();
    let _ok = m.run_unproven(genesis(Governance::default())).unwrap();
    register(&mut m, 1, "replica");
    *m.state.cluster_version = Some("1.0.2".into());
    let _prev = m
        .state
        .orgs
        .records
        .insert("victim".into(), org(&[("alice", "owner")], &[], &[]));
    let _prev = m.state.packages.publishers.insert(
        signer,
        crate::system::PublisherBinding {
            org: "victim".into(),
            generation: 1,
        },
    );
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(m.run_unproven(import).is_err());
    assert_eq!(serde_json::to_value(&m.state).unwrap(), before);
}

/// A slice that carries a package's handover state is imported only where the cluster version
/// brings handovers, and its count never falls below one this cluster retired.
#[test]
fn an_import_with_handover_state_needs_the_feature_and_keeps_the_retired_count() {
    use super::{BackupHolder, ImportedApp};
    let old = lineage_fixture();
    let holder = BackupHolder::Org("org".into());
    let mut slice = old.state.holder_slice(&holder);
    let record = slice.packages.get_mut("p").unwrap();
    record.previous_signers.push("did:key:old".into());
    record.handovers = 3;
    let import = SystemCmd::ImportHolder {
        holder: holder.clone(),
        slice: Box::new(slice),
        slice_sha256: "cd".repeat(32),
        public_key: "ef".repeat(32),
        seed: 1,
        apps: vec![ImportedApp {
            app_id: "kv".into(),
            replicas: vec![1],
            source: crate::types::RestoreSource {
                name: "app-kv.rbak".into(),
                sha256: "ab".repeat(32),
                index: 9,
            },
        }],
        at: 7,
        proof: Value::Null,
    };
    assert_eq!(
        import.features(),
        vec![crate::system::cluster_version::Feature::PackageHandover]
    );
    let mut m = SystemMachine::default();
    let _ok = m.run_unproven(genesis(Governance::default())).unwrap();
    register(&mut m, 1, "replica");
    let before = serde_json::to_value(&m.state).unwrap();
    assert_eq!(
        m.run_unproven(import.clone()).unwrap_err(),
        crate::system::packages::HANDOVER_NOT_ACTIVE
    );
    assert_eq!(serde_json::to_value(&m.state).unwrap(), before);
    *m.state.cluster_version = Some("1.0.2".into());
    let _prev = m.state.packages.retired_handovers.insert("p".into(), 7);
    let _ok = m.run_unproven(import).unwrap();
    assert_eq!(m.state.packages.records["p"].generation(), 7);
    assert!(!m.state.packages.retired_handovers.contains_key("p"));
}

/// A slice can carry what `embedPages` brings in three places: a release recording the pages
/// other websites may frame, an app's last upgrade and an organization's pending approval
/// carrying `embedAdded`. An older node drops the first and cannot decode the other two, so
/// an import carrying any of them needs the feature; a slice with none needs nothing
/// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
#[test]
fn an_import_carrying_framed_pages_needs_embed_pages() {
    use super::{BackupHolder, HolderSlice, ImportedApp};
    use crate::system::cluster_version::Feature;
    let old = lineage_fixture();
    let holder = BackupHolder::Org("org".into());
    let slice = old.state.holder_slice(&holder);
    let import = |slice: HolderSlice| SystemCmd::ImportHolder {
        holder: holder.clone(),
        slice: Box::new(slice),
        slice_sha256: "cd".repeat(32),
        public_key: "ef".repeat(32),
        seed: 1,
        apps: vec![ImportedApp {
            app_id: "kv".into(),
            replicas: vec![1],
            source: crate::types::RestoreSource {
                name: "app-kv.rbak".into(),
                sha256: "ab".repeat(32),
                index: 9,
            },
        }],
        at: 7,
        proof: Value::Null,
    };
    assert!(import(slice.clone()).features().is_empty());
    let added = calimero_bundle::update::Reason::EmbedAdded {
        member: None,
        package: "p".into(),
        patterns: vec!["widget/*".into()],
    };
    let mut release = slice.clone();
    release
        .packages
        .get_mut("p")
        .unwrap()
        .versions
        .values_mut()
        .next()
        .unwrap()
        .frontend_embed = vec!["widget/*".into()];
    let mut upgraded = slice.clone();
    upgraded.apps.get_mut("kv").unwrap().last_upgrade = Some(crate::types::UpgradeRecord {
        from: "b-1.0.0".into(),
        to: "b-1.1.0".into(),
        at: 5,
        by: "alice".into(),
        ok: true,
        error: Value::Null,
        run: None,
        api_key: None,
        from_release: None,
        to_release: None,
        class: Some(calimero_bundle::update::Class::Red),
        reasons: vec![added.clone()],
        approved_by: None,
        auto: false,
        undo: false,
        after_undo: None,
        use_backup_secrets: false,
    });
    let mut pending = slice;
    let _prev = pending.org.as_mut().unwrap().pending_upgrades.insert(
        "kv".into(),
        crate::types::PendingApproval {
            package: "p".into(),
            version: "1.1.0".into(),
            targets: BTreeMap::new(),
            by: "alice".into(),
            at: 5,
            class: crate::types::UpgradeClass {
                class: calimero_bundle::update::Class::Red,
                reasons: vec![added],
            },
        },
    );
    for (what, slice) in [
        ("a release", release),
        ("a last upgrade", upgraded),
        ("a pending approval", pending),
    ] {
        let cmd = import(slice);
        assert_eq!(cmd.features(), vec![Feature::EmbedPages], "{what}");
        assert!(
            crate::system::cluster_version::check(Some("1.0.2"), &cmd.features()).is_err(),
            "{what}"
        );
    }
}

/// A slice carries what `embedSites` brings in two places: an app whose owner named the
/// websites that may frame its pages, and an organization that switched embedding off. An
/// older node drops both, so it would frame nothing for the first and, worse, let the second's
/// instances be framed again: an import carrying either needs the feature, and one whose
/// apps name none in an organization that allows embedding needs nothing
/// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
#[test]
fn an_import_carrying_embed_sites_needs_embed_sites() {
    use super::{BackupHolder, HolderSlice, ImportedApp};
    use crate::system::cluster_version::Feature;
    let old = lineage_fixture();
    let holder = BackupHolder::Org("org".into());
    let slice = old.state.holder_slice(&holder);
    let import = |slice: HolderSlice| SystemCmd::ImportHolder {
        holder: holder.clone(),
        slice: Box::new(slice),
        slice_sha256: "cd".repeat(32),
        public_key: "ef".repeat(32),
        seed: 1,
        apps: vec![ImportedApp {
            app_id: "kv".into(),
            replicas: vec![1],
            source: crate::types::RestoreSource {
                name: "app-kv.rbak".into(),
                sha256: "ab".repeat(32),
                index: 9,
            },
        }],
        at: 7,
        proof: Value::Null,
    };
    assert!(import(slice.clone()).features().is_empty());
    let mut named = slice.clone();
    named.apps.get_mut("kv").unwrap().embed_sites = vec!["https://shop.example.com".into()];
    let mut off = slice;
    off.org.as_mut().unwrap().allow_embedding = false;
    for (what, slice) in [("an instance's websites", named), ("the switch off", off)] {
        let cmd = import(slice);
        assert_eq!(cmd.features(), vec![Feature::EmbedSites], "{what}");
        assert!(
            crate::system::cluster_version::check(Some("1.0.12"), &cmd.features()).is_err(),
            "{what}"
        );
    }
}

/// An import keeps each passkey's site as its slice carries it, and names the accounts whose
/// sites this cluster does not hold. A slice written before they were kept brings its passkeys
/// as they were, whatever origins the cluster holds.
#[test]
fn an_import_carries_its_passkeys_sites() {
    use super::{BackupHolder, ImportedApp};
    let old = lineage_fixture();
    let holder = BackupHolder::Org("org".into());
    let mut slice = old.state.holder_slice(&holder);
    let rp = calimero_identity::RelyingParty {
        id: "notes.example.com".into(),
        origins: vec![NOTES.into()],
        require_uv: false,
    };
    let challenge = calimero_identity::random::<32>();
    let mut pk = Soft::new("notes.example.com", NOTES);
    let cred =
        calimero_identity::verify_registration(&rp, &challenge, &pk.register(&challenge)).unwrap();
    let account = slice
        .accounts
        .first_mut()
        .expect("the slice carries its people");
    account.passkeys.push(cred.clone());
    let site_name = format!("origin:r:{NOTES}");
    account.passkey_sites = Some(std::collections::BTreeMap::from([(
        cred.id.clone(),
        site_name.clone(),
    )]));
    let id = account.account_id.clone();
    let mut legacy = slice.clone();
    legacy.accounts[0].passkey_sites = None;
    let import = |slice: &super::HolderSlice| SystemCmd::ImportHolder {
        holder: holder.clone(),
        slice: Box::new(slice.clone()),
        slice_sha256: "cd".repeat(32),
        public_key: "ef".repeat(32),
        seed: 1,
        apps: vec![ImportedApp {
            app_id: "kv".into(),
            replicas: vec![1],
            source: crate::types::RestoreSource {
                name: "app-kv.rbak".into(),
                sha256: "ab".repeat(32),
                index: 9,
            },
        }],
        at: 7,
        proof: Value::Null,
    };
    let site = crate::origins::PackageOrigin {
        package: "q".into(),
        rp_id: "notes.example.com".into(),
        added_by: "alice".into(),
        added_at: 1,
        served: false,
        app: None,
        registration: "r".into(),
    };
    let locked = json!([{ "account": id, "locked": 1, "kinds": ["origin"] }]);
    for (slice, origins, want, answer) in [
        (&slice, false, Some(site_name.as_str()), Some(&locked)),
        (&slice, true, Some(site_name.as_str()), None),
        (&legacy, false, None, None),
        (&legacy, true, None, None),
    ] {
        let mut m = SystemMachine::default();
        let _ok = m.run_unproven(genesis(Governance::default())).unwrap();
        register(&mut m, 1, "replica");
        if origins {
            let _prev = m
                .state
                .packages
                .package_origins
                .insert(NOTES.into(), site.clone());
        }
        let done = m.run_unproven(import(slice)).unwrap();
        let kept = m
            .state
            .accounts
            .records
            .get(&id)
            .unwrap()
            .passkey_sites
            .get(&cred.id)
            .cloned();
        assert_eq!(kept.as_deref(), want, "origins: {origins}");
        assert_eq!(done.get("lockedPasskeys"), answer, "origins: {origins}");
    }
}
