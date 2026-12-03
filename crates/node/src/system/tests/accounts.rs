//! Accounts, passkeys, sign-ins, sessions, refresh tokens and API keys: the
//! [`super::super::accounts`] area.
//! [`super::super::accounts`] area.

use super::*;

/// Credentials an account gets (passkeys, API keys) apply only with a
/// passkey it already has, over exactly that credential, once.
#[test]
fn credentials_need_the_accounts_own_passkey() {
    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    let mut phone = Soft::new("localhost", "http://localhost:3000");
    let rp = calimero_identity::RelyingParty {
        id: "localhost".into(),
        origins: vec!["http://localhost:3000".into()],
        require_uv: false,
    };
    let challenge = calimero_identity::random::<32>();
    let cred = calimero_identity::verify_registration(&rp, &challenge, &phone.register(&challenge))
        .unwrap();
    let add = |consent| SystemCmd::AddPasskey {
        at: 0,
        account: "alice".into(),
        credential: cred.clone(),
        consent,
    };
    let args = json!({ "credentialId": cred.id, "publicKey": cred.public_key });
    // Neither the new passkey itself nor another account's approves it.
    for pk in [&mut phone, &mut bob] {
        let c = consent(pk, "account:alice", "__add_passkey", &args);
        assert!(m.run(add(c)).is_err());
    }
    let other = json!({ "credentialId": cred.id, "publicKey": "AAAA" });
    needs_consent(
        &mut m,
        &mut alice,
        ("account:alice", "__add_passkey"),
        &args,
        &other,
        add,
    );
    assert_eq!(m.state.accounts.get("alice").unwrap().passkeys.len(), 2);

    let remove = |consent| SystemCmd::RemovePasskey {
        account: "alice".into(),
        credential_id: cred.id.clone(),
        now: 1,
        consent,
    };
    needs_consent(
        &mut m,
        &mut alice,
        ("account:alice", "__remove_passkey"),
        &json!({ "credentialId": cred.id }),
        &json!({ "credentialId": "another" }),
        remove,
    );
    assert_eq!(m.state.accounts.get("alice").unwrap().passkeys.len(), 1);

    let record: crate::types::ApiKeyRecord = serde_json::from_value(json!({
        "keyId": "k1", "account": "alice", "label": "ci", "apps": ["app"],
        "methods": null, "readOnly": true, "allowConfirm": false, "expiresAt": 99,
    }))
    .unwrap();
    let args = super::api_key_args("h1", &record, &[]);
    let mut wider = args.clone();
    wider["readOnly"] = json!(false);
    let create = |consent| SystemCmd::CreateApiKey {
        hash: "h1".into(),
        record: record.clone(),
        consent,
        owner_in_org: true,
        owner_in_team: true,
        owner_approves: false,
        then: Vec::new(),
    };
    // Another key's hash under the same consent: refused.
    let c = consent(&mut alice, "account:alice", "__create_api_key", &args);
    assert!(m
        .run(SystemCmd::CreateApiKey {
            hash: "h2".into(),
            record: record.clone(),
            consent: c,
            owner_in_org: true,
            owner_in_team: true,
            owner_approves: false,
            then: Vec::new(),
        })
        .is_err());
    needs_consent(
        &mut m,
        &mut alice,
        ("account:alice", "__create_api_key"),
        &args,
        &wider,
        create,
    );
    assert!(m.state.api_keys.contains_key("h1"));

    // A key made with follow-up calls: its consent states them, and the entry
    // must carry the same ones.
    let then = vec![crate::types::SignedFollowUp {
        app: "app".into(),
        method: "setAccess".into(),
        args_hash: "a1".into(),
    }];
    let record = crate::types::ApiKeyRecord {
        key_id: "k2".into(),
        ..record
    };
    let args = super::api_key_args("h2", &record, &then);
    let with = |then: Vec<crate::types::SignedFollowUp>| {
        let record = record.clone();
        move |consent| SystemCmd::CreateApiKey {
            hash: "h2".into(),
            record: record.clone(),
            consent,
            owner_in_org: true,
            owner_in_team: true,
            owner_approves: false,
            then: then.clone(),
        }
    };
    let c = consent(&mut alice, "account:alice", "__create_api_key", &args);
    assert!(m.run(with(Vec::new())(c)).is_err(), "follow-ups dropped");
    let mut other = args.clone();
    other["then"][0]["argsHash"] = json!("a2");
    needs_consent(
        &mut m,
        &mut alice,
        ("account:alice", "__create_api_key"),
        &args,
        &other,
        with(then),
    );
    assert!(m.state.api_keys.contains_key("h2"));
}

/// A key's consent, and so the system log every node holds, states each
/// follow-up's arguments by a salted hash alone, never the app's data, and
/// that hash tells apart any two arguments that differ.
#[test]
fn a_keys_statement_names_follow_up_arguments_by_a_salted_hash_only() {
    let record: crate::types::ApiKeyRecord = serde_json::from_value(json!({
        "keyId": "k1", "account": "alice", "label": "ci", "expiresAt": 99,
    }))
    .unwrap();
    let call = |args: serde_json::Value| crate::types::KeyFollowUp {
        app: "app".into(),
        method: "setAccess".into(),
        args,
    };
    let hash = |args: serde_json::Value, salt: &[u8]| call(args).signed(salt).args_hash;
    let secret = json!({ "role": "writer", "bucket": "payroll-secret", "at": { "b": 1, "a": 2 } });
    let signed = call(secret.clone()).signed(b"salt-1");
    let stated = super::api_key_args("h1", &record, std::slice::from_ref(&signed)).to_string();
    assert!(!stated.contains("payroll-secret"), "{stated}");
    assert_eq!(
        stated,
        json!({ "hash": "h1", "keyId": "k1", "label": "ci", "apps": null, "methods": null,
            "readOnly": false, "allowConfirm": false, "expiresAt": 99,
            "then": [{ "app": "app", "method": "setAccess", "argsHash": signed.args_hash }] })
        .to_string()
    );
    // Key order, at any depth, does not matter.
    let reordered =
        json!({ "at": { "a": 2, "b": 1 }, "bucket": "payroll-secret", "role": "writer" });
    assert_eq!(hash(reordered, b"salt-1"), signed.args_hash);
    // Any difference does, past what a double holds and between 1 and 1.0.
    assert_ne!(
        hash(json!({ "role": "owner" }), b"salt-1"),
        hash(json!({ "role": "writer" }), b"salt-1")
    );
    let big = |n: &str| {
        serde_json::from_str::<serde_json::Value>(&format!(r#"{{"amount":{n}}}"#)).unwrap()
    };
    assert_ne!(
        hash(big("9007199254740993"), b"s"),
        hash(big("9007199254740992"), b"s")
    );
    assert_ne!(hash(big("1"), b"s"), hash(big("1.0"), b"s"));
    // The same arguments of another key, under its own salt, state another hash.
    assert_ne!(hash(secret, b"salt-2"), signed.args_hash);
}

/// A pipeline key's consent states its pipelines, so the log takes none under a consent
/// without them; and an upgrade key takes none.
#[test]
fn a_pipeline_keys_consent_states_its_pipelines() {
    let plain: crate::types::ApiKeyRecord = serde_json::from_value(json!({
        "keyId": "k1", "account": "alice", "label": "ci", "apps": ["app"], "expiresAt": 99,
    }))
    .unwrap();
    let scoped = crate::types::ApiKeyRecord {
        pipelines: Some(vec!["ingest".into()]),
        ..plain.clone()
    };
    let stated = super::api_key_args("h1", &scoped, &[]);
    assert_eq!(stated["pipelines"], json!(["ingest"]));
    assert_ne!(stated, super::api_key_args("h1", &plain, &[]));
    let scope = crate::types::UpgradeScope {
        app: "app".into(),
        package: "p".into(),
        signer: "s".into(),
        proof_key: "k".into(),
    };
    let upgrade = crate::types::ApiKeyRecord {
        apps: None,
        ..scoped
    };
    assert_eq!(
        SystemState::default().upgrade_key_fits(&upgrade, &scope, false),
        Err("an upgrade key has no other scope")
    );
}

/// A key without follow-ups states the bytes it did before they existed, so
/// its consent verifies on every release.
#[test]
fn a_plain_keys_statement_is_unchanged() {
    let record: crate::types::ApiKeyRecord = serde_json::from_value(json!({
        "keyId": "k1", "account": "alice", "label": "ci", "apps": ["app"],
        "methods": null, "readOnly": true, "allowConfirm": false, "expiresAt": 99,
    }))
    .unwrap();
    assert_eq!(
        super::api_key_args("h1", &record, &[]).to_string(),
        r#"{"hash":"h1","keyId":"k1","label":"ci","apps":["app"],"methods":null,"readOnly":true,"allowConfirm":false,"expiresAt":99}"#
    );
}

/// A cluster begun before session proofs replays what it logged then as
/// it applied it, proofless, and requires the proofs from the entry its
/// first leader on this release wrote; genesis requires them from the
/// start. The mark is written once and only tightens.
#[test]
fn session_commands_logged_before_their_proofs_apply_as_they_did() {
    let mut m = SystemMachine::default();
    *m.state.governance = Some(Governance::default());
    m.index = 3;
    let _ok = m.run(account("alice")).unwrap();
    m.index = 5;
    let _ok = m.run(SystemCmd::RequireSessionProofs).unwrap();
    assert_eq!(m.state.session_proofs_from, Some(5));
    assert!(m.run(SystemCmd::RequireSessionProofs).is_err(), "once");
    m.index = 6;
    assert!(m.run(account("bob")).is_err(), "proofless after the mark");
    // A restart from a snapshot before the mark replays what came before it.
    m.index = 4;
    let _ok = m.run(account("carol")).unwrap();

    let mut fresh = SystemMachine {
        index: 1,
        ..SystemMachine::default()
    };
    let _ok = fresh.run(genesis(all(Authority::Owner))).unwrap();
    assert_eq!(fresh.state.session_proofs_from, Some(1));
    fresh.index = 2;
    assert!(
        fresh.run(account("alice")).is_err(),
        "required from genesis"
    );
    // State from before reads without the mark and writes as it did.
    let before = serde_json::to_value(SystemState::default()).unwrap();
    assert!(before.get("sessionProofsFrom").is_none());
}

/// A sign-in's refresh token applies only with that sign-in's assertion,
/// by the passkey its record names, over a challenge stating that token;
/// once.
#[test]
fn a_sign_ins_refresh_token_needs_its_passkeys_assertion() {
    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    let (_token, hash, record) = refresh_token("alice", &alice.credential_id(), "s1");
    let create = |consent| SystemCmd::CreateRefresh {
        hash: hash.clone(),
        record: record.clone(),
        consent,
        then: Vec::new(),
    };
    let args = super::sign_in_args(&hash, &record, &[]);
    // Bob's passkey does not sign alice in, nor does a record naming bob's
    // passkey take alice's assertion.
    let c = consent(&mut bob, "session", "__sign_in", &args);
    assert!(m.run(create(c)).is_err());
    let c = consent(&mut alice, "session", "__sign_in", &args);
    let mut bobs = record.clone();
    bobs.passkey = Some(bob.credential_id());
    assert!(m
        .run(SystemCmd::CreateRefresh {
            hash: hash.clone(),
            record: bobs,
            consent: c,
            then: Vec::new(),
        })
        .is_err());
    // An assertion over another token: refused.
    let (_t, other_hash, other) = refresh_token("alice", &alice.credential_id(), "s1");
    let c = consent(
        &mut alice,
        "session",
        "__sign_in",
        &super::sign_in_args(&other_hash, &other, &[]),
    );
    assert!(m.run(create(c)).is_err());
    needs_consent(
        &mut m,
        &mut alice,
        ("session", "__sign_in"),
        &args,
        &json!({ "refresh": hash, "key": "00", "session": "s1", "expiresAt": 99 }),
        create,
    );
    assert_eq!(m.state.refresh.get(&hash).unwrap().account, "alice");
}

const SIGN_IN_PREFIX: &str = "https://api.example.com/v1/"; // what package `p` declares

/// `proven_cluster` with a package `p` whose release declares [`SIGN_IN_PREFIX`].
fn cluster_with_outbound_package() -> (SystemMachine, Soft, Soft) {
    let (mut m, alice, bob, _carol) = proven_cluster();
    let _prev = m.state.packages.insert(
        "p".into(),
        serde_json::from_value(json!({
            "name": "p", "signerId": "did:key:zP", "owner": "alice",
            "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": "00", "mpkSize": 1, "source": "upload",
                "services": { "": "b1" }, "outbound": [SIGN_IN_PREFIX],
                "installedBy": "alice", "installedAt": 0
            } }
        }))
        .unwrap(),
    );
    (m, alice, bob)
}

/// A sign-in by `pk` for `account` whose passkey also approves `then`: its refresh token's
/// command, and the consent the follow-ups reuse.
fn sign_in_with(
    pk: &mut Soft,
    account: &str,
    then: &[crate::types::SignInFollowUp],
) -> (SystemCmd, Value) {
    let (_token, hash, record) = refresh_token(account, &pk.credential_id(), "s1");
    let args = super::sign_in_args(&hash, &record, then);
    let c = consent(pk, "session", "__sign_in", &args);
    let cmd = SystemCmd::CreateRefresh {
        hash,
        record,
        consent: c.clone(),
        then: then.to_vec(),
    };
    (cmd, c)
}

fn approve_at_sign_in(prefixes: &[&str]) -> crate::types::SignInFollowUp {
    crate::types::SignInFollowUp::ApproveOutbound {
        org: "org".into(),
        new_org: None,
        package: "p".into(),
        prefixes: prefixes.iter().map(|p| (*p).to_owned()).collect(),
        replace: false,
    }
}

/// `SetOutboundApproval` of `prefixes` on `org` by `actor`, follow-up `at` of a sign-in.
fn outbound_at_sign_in(prefixes: &[&str], actor: &str, consent: Value, at: usize) -> SystemCmd {
    SystemCmd::SetOutboundApproval {
        scope: ReleaseScope::Org { org: "org".into() },
        package: "p".into(),
        selection: calimero_primitives::outbound::OutboundSelection::Prefixes(
            prefixes.iter().map(|p| (*p).to_owned()).collect(),
        ),
        replace: false,
        actor: actor.into(),
        consent,
        standings: Vec::new(),
        reads_version: None,
        at_sign_in: Some(at),
    }
}

/// One passkey assertion over a sign-in that states an outbound approval opens the session
/// and approves exactly the prefixes it states, for the passkey's own account, once.
#[test]
fn one_sign_in_assertion_opens_the_session_and_approves_its_outbound_prefixes() {
    let (mut m, mut alice, mut bob) = cluster_with_outbound_package();
    let (sign_in, c) = sign_in_with(
        &mut alice,
        "alice",
        &[approve_at_sign_in(&[SIGN_IN_PREFIX])],
    );
    let _ok = m.run(sign_in).unwrap();

    let narrower = "https://api.example.com/v1/chat";
    assert_eq!(
        m.run(outbound_at_sign_in(&[narrower], "alice", c.clone(), 0)),
        Err("the consent is for another change".into()),
        "prefixes other than the signed ones"
    );
    assert_eq!(
        m.run(outbound_at_sign_in(
            &[SIGN_IN_PREFIX],
            "alice",
            c.clone(),
            1
        )),
        Err("the consent is for another change".into()),
        "a follow-up the sign-in did not state"
    );
    let (_, bobs) = sign_in_with(&mut bob, "bob", &[approve_at_sign_in(&[SIGN_IN_PREFIX])]);
    assert!(
        m.run(outbound_at_sign_in(&[SIGN_IN_PREFIX], "alice", bobs, 0))
            .is_err(),
        "another account's passkey"
    );

    let got = m
        .run(outbound_at_sign_in(
            &[SIGN_IN_PREFIX],
            "alice",
            c.clone(),
            0,
        ))
        .unwrap();
    assert_eq!(got["approval"]["prefixes"], json!([SIGN_IN_PREFIX]));
    assert_eq!(
        m.run(outbound_at_sign_in(&[SIGN_IN_PREFIX], "alice", c, 0)),
        Err("that consent was used already".into()),
        "the same assertion approves once"
    );
}

/// A sign-in approves nothing it does not state, and its consent counts only as a
/// sign-in's follow-up: a plain sign-in approves no prefix, a follow-up's command states
/// which, and a sign-in logged without the `then` it signed opens no session.
#[test]
fn a_sign_in_consent_approves_only_the_follow_ups_it_states() {
    let (mut m, mut alice, _bob) = cluster_with_outbound_package();
    let (plain, c) = sign_in_with(&mut alice, "alice", &[]);
    let _ok = m.run(plain).unwrap();
    assert_eq!(
        m.run(outbound_at_sign_in(&[SIGN_IN_PREFIX], "alice", c, 0)),
        Err("the consent is for another change".into()),
        "a sign-in with no then"
    );

    let (signed, c) = sign_in_with(
        &mut alice,
        "alice",
        &[approve_at_sign_in(&[SIGN_IN_PREFIX])],
    );
    let mut not_at_sign_in = outbound_at_sign_in(&[SIGN_IN_PREFIX], "alice", c, 0);
    if let SystemCmd::SetOutboundApproval { at_sign_in, .. } = &mut not_at_sign_in {
        *at_sign_in = None;
    }
    assert_eq!(
        m.run(not_at_sign_in),
        Err("the consent is for another change".into()),
        "a sign-in consent logged as the approval's own"
    );
    let SystemCmd::CreateRefresh {
        hash,
        record,
        consent,
        ..
    } = signed
    else {
        unreachable!()
    };
    assert_eq!(
        m.run(SystemCmd::CreateRefresh {
            hash,
            record,
            consent,
            then: Vec::new(),
        }),
        Err("the consent is for another change".into()),
        "a session logged without the then its passkey signed"
    );
}

/// A sign-in follow-up gives no authority the route would not: a member without
/// organization-wide MANAGE_APPLICATION signs it and is refused where it applies.
#[test]
fn a_sign_in_follow_up_needs_manage_application_as_the_route_does() {
    let (mut m, _alice, mut bob) = cluster_with_outbound_package();
    let (sign_in, c) = sign_in_with(&mut bob, "bob", &[approve_at_sign_in(&[SIGN_IN_PREFIX])]);
    let _ok = m.run(sign_in).unwrap();
    assert_eq!(
        m.run(outbound_at_sign_in(&[SIGN_IN_PREFIX], "bob", c, 0)),
        Err("approving outbound hosts needs MANAGE_APPLICATION in the organization".into())
    );
    assert!(m.state.orgs["org"].outbound_approvals.is_empty());
}

/// Every sign-in's proof stayed in `used_proofs` for good, so
/// the system state (one snapshot row) only grew. From the `ExpireProofs` mark
/// on, a sign-in's proof is forgotten once the session it opened expires (at an
/// entry's own time, never a clock), and a sign-in whose session expired by
/// then is refused instead: the forgotten proof cannot be logged again. Proofs
/// from before the mark are kept, as the releases that logged them kept them.
#[test]
fn sign_in_proofs_are_forgotten_once_their_session_expires() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let mut sign_in = |m: &mut SystemMachine, session: &str, expires_at: u64| {
        let (_token, hash, mut record) = refresh_token("alice", &alice.credential_id(), session);
        record.expires_at = expires_at;
        let c = consent(
            &mut alice,
            "session",
            "__sign_in",
            &super::sign_in_args(&hash, &record, &[]),
        );
        let cmd = SystemCmd::CreateRefresh {
            hash,
            record,
            consent: c,
            then: Vec::new(),
        };
        let used = super::authorize(&m.state, &cmd).unwrap().unwrap();
        let _ok = m.run(cmd.clone()).unwrap();
        (cmd, used)
    };
    let revoke = |m: &mut SystemMachine, session: &str, now: u64| {
        let _ok = m
            .run(SystemCmd::RevokeSession {
                session: session.into(),
                actor: "alice".into(),
                now,
            })
            .unwrap();
    };

    let (_, before_mark) = sign_in(&mut m, "s0", 10);
    let _ok = m.run(SystemCmd::ExpireProofs).unwrap();
    assert!(m.run(SystemCmd::ExpireProofs).is_err(), "written once");
    let (expiring, used) = sign_in(&mut m, "s1", 20);
    let (_, later) = sign_in(&mut m, "s2", 40);
    assert_eq!(
        m.state.proof_expiry.get(&20).unwrap(),
        [used.clone()].into()
    );
    assert_eq!(
        m.state.proof_expiry.get(&40).unwrap(),
        [later.clone()].into()
    );

    // Before its session expires, the proof is kept and a replay is refused by it.
    revoke(&mut m, "s1", 15);
    assert!(m.state.used_proofs.contains(&used));
    assert_eq!(
        m.run(expiring.clone()).unwrap_err(),
        "that consent was used already"
    );

    // Once it expired (an entry's `now`), it is forgotten; the one from before the
    // mark stays, and so does the one whose session has not expired.
    revoke(&mut m, "s1", 30);
    assert!(!m.state.used_proofs.contains(&used));
    assert!(m.state.used_proofs.contains(&before_mark));
    assert!(m.state.used_proofs.contains(&later));
    assert!(!m.state.proof_expiry.contains_key(&20));
    assert_eq!(m.state.proofs_forgotten_through, 20);

    // Logged again, the forgotten proof is refused by its signed expiry.
    let state = serde_json::to_value(&m.state).unwrap();
    assert_eq!(
        m.run(expiring).unwrap_err(),
        "that sign-in's session has expired: sign in again"
    );
    assert_eq!(serde_json::to_value(&m.state).unwrap(), state);
    // A sign-in whose session is still to come applies as before.
    let (_, fresh) = sign_in(&mut m, "s3", 50);
    assert!(m.state.used_proofs.contains(&fresh));
}

/// State from before the mark reads and writes as it did: none of the new fields
/// is written until `ExpireProofs` applies.
#[test]
fn proofs_from_before_the_expiry_mark_read_and_write_as_they_did() {
    let (m, _alice, _bob, _carol) = proven_cluster();
    let v = serde_json::to_value(&m.state).unwrap();
    for field in ["expiresProofs", "proofExpiry", "proofsForgottenThrough"] {
        assert!(v.get(field).is_none(), "{field}");
    }
}

/// A reused token that was bound to a holder key revokes its session only with that key's proof
/// for it, made near the entry's time; an unbound one revokes it as before. So a copy of an old
/// token taken off the device cannot sign its owner out, through any node.
#[test]
fn a_reused_holder_bound_token_revokes_only_with_its_holders_proof() {
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
    let device = || {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let public = calimero_identity::b64url(pair.public_key().as_ref());
        (pair, public)
    };
    let prove = |pair: &EcdsaKeyPair, hash: &str, at: u64| crate::types::HolderProof {
        at,
        signature: calimero_identity::b64url(
            pair.sign(
                &SystemRandom::new(),
                &crate::proof::refresh_holder_message(hash, at),
            )
            .unwrap()
            .as_ref(),
        ),
    };
    let (mut m, alice, _bob, _carol) = proven_cluster();
    let (key, public) = device();
    let (other, _) = device();
    let (_t, hash, mut held) = refresh_token("alice", &alice.credential_id(), "s-held");
    held.holder = Some(public);
    let _prev = m.state.rotated_refresh.insert(hash.clone(), held);
    let now = 1_700_000_000;
    let reuse = |holder_proof| SystemCmd::RefreshReused {
        hash: hash.clone(),
        now,
        holder_proof,
        session: None,
    };
    for (why, proof) in [
        ("no proof", None),
        ("another key's", Some(prove(&other, &hash, now))),
        ("for another token", Some(prove(&key, "other-hash", now))),
        ("stale", Some(prove(&key, &hash, now - 600))),
    ] {
        assert!(m.run(reuse(proof)).is_err(), "{why}");
        assert!(!m.state.revoked_sessions.contains("s-held"), "{why}");
    }
    let _ok = m.run(reuse(Some(prove(&key, &hash, now - 30)))).unwrap();
    assert!(m.state.revoked_sessions.contains("s-held"));

    // An unbound token's reuse needs no proof, as before.
    let (_t, plain_hash, plain) = refresh_token("alice", &alice.credential_id(), "s-plain");
    let _prev = m.state.rotated_refresh.insert(plain_hash.clone(), plain);
    let _ok = m
        .run(SystemCmd::RefreshReused {
            hash: plain_hash,
            now,
            holder_proof: None,
            session: None,
        })
        .unwrap();
    assert!(m.state.revoked_sessions.contains("s-plain"));
}

/// A refresh token is exchanged only with its own key's signature, for
/// the session it already belongs to.
#[test]
fn a_refresh_token_is_exchanged_with_its_own_key() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let (token, hash, record) = refresh_token("alice", &alice.credential_id(), "s1");
    let c = consent(
        &mut alice,
        "session",
        "__sign_in",
        &super::sign_in_args(&hash, &record, &[]),
    );
    let _ok = m
        .run(SystemCmd::CreateRefresh {
            hash: hash.clone(),
            record: record.clone(),
            consent: c,
            then: Vec::new(),
        })
        .unwrap();
    let (next, next_hash, next_record) = refresh_token("alice", &alice.credential_id(), "s1");
    let message = |r: &crate::types::RefreshRecord| {
        crate::proof::refresh_use_message(&hash, &next_hash, &r.key, &r.session, r.expires_at, 5)
    };
    let exchange = |record: crate::types::RefreshRecord, signature: String| SystemCmd::UseRefresh {
        old_hash: hash.clone(),
        new_hash: next_hash.clone(),
        record,
        now: 5,
        signature,
    };
    for (why, cmd) in [
        ("unsigned", exchange(next_record.clone(), String::new())),
        (
            "signed with another token",
            exchange(
                next_record.clone(),
                crate::proof::sign_refresh_use(&next, &message(&next_record)),
            ),
        ),
        (
            "into another session",
            exchange(
                crate::types::RefreshRecord {
                    session: "s2".into(),
                    ..next_record.clone()
                },
                crate::proof::sign_refresh_use(
                    &token,
                    &message(&crate::types::RefreshRecord {
                        session: "s2".into(),
                        ..next_record.clone()
                    }),
                ),
            ),
        ),
        (
            "signed over another expiry",
            exchange(
                next_record.clone(),
                crate::proof::sign_refresh_use(
                    &token,
                    &message(&crate::types::RefreshRecord {
                        expires_at: 1,
                        ..next_record.clone()
                    }),
                ),
            ),
        ),
        // A session keeps the registered origin it was opened on, so
        // removing the origin still ends it after an exchange.
        (
            "onto another origin",
            exchange(
                crate::types::RefreshRecord {
                    origin: Some("https://elsewhere.example.com".into()),
                    ..next_record.clone()
                },
                crate::proof::sign_refresh_use(&token, &message(&next_record)),
            ),
        ),
        // An unbound session is not bound to a holder key by an exchange: the passkey
        // signed the session without one.
        (
            "bound to a holder key the session lacks",
            exchange(
                crate::types::RefreshRecord {
                    holder: Some("BHolder".into()),
                    ..next_record.clone()
                },
                crate::proof::sign_refresh_use(&token, &message(&next_record)),
            ),
        ),
    ] {
        assert!(m.run(cmd).is_err(), "{why}");
    }
    assert!(m.state.refresh.contains_key(&hash));
    let signed = crate::proof::sign_refresh_use(&token, &message(&next_record));
    let _ok = m
        .run(exchange(next_record.clone(), signed.clone()))
        .unwrap();
    assert!(m.state.refresh.contains_key(&next_hash));
    assert!(m.run(exchange(next_record, signed)).is_err(), "replayed");

    // A holder-bound session stays bound: an exchange that drops the key, or names
    // another, is refused, so no node can turn the token into one usable off the device.
    let (held_token, held_hash, mut held) = refresh_token("alice", &alice.credential_id(), "s4");
    held.holder = Some("BDevice".into());
    let _prev = m.state.refresh.insert(held_hash.clone(), held.clone());
    let (_n, then_hash, then_record) = refresh_token("alice", &alice.credential_id(), "s4");
    for (why, holder) in [("dropped", None), ("swapped", Some("BOther".to_owned()))] {
        let record = crate::types::RefreshRecord {
            holder,
            ..then_record.clone()
        };
        let message = crate::proof::refresh_use_message(
            &held_hash,
            &then_hash,
            &record.key,
            "s4",
            record.expires_at,
            5,
        );
        assert_eq!(
            m.run(SystemCmd::UseRefresh {
                old_hash: held_hash.clone(),
                new_hash: then_hash.clone(),
                record,
                now: 5,
                signature: crate::proof::sign_refresh_use(&held_token, &message),
            })
            .unwrap_err()
            .message(),
            "the exchange is for another session",
            "{why}"
        );
    }
    let kept = crate::types::RefreshRecord {
        holder: held.holder.clone(),
        ..then_record
    };
    let message = crate::proof::refresh_use_message(
        &held_hash,
        &then_hash,
        &kept.key,
        "s4",
        kept.expires_at,
        5,
    );
    let _ok = m
        .run(SystemCmd::UseRefresh {
            old_hash: held_hash,
            new_hash: then_hash.clone(),
            record: kept,
            now: 5,
            signature: crate::proof::sign_refresh_use(&held_token, &message),
        })
        .unwrap();
    assert_eq!(
        m.state.refresh.get(&then_hash).unwrap().holder.as_deref(),
        Some("BDevice")
    );

    // A token from before keys is not exchanged at all.
    let (old, old_hash, mut keyless) = refresh_token("alice", &alice.credential_id(), "s3");
    keyless.key = String::new();
    let _prev = m.state.refresh.insert(old_hash.clone(), keyless.clone());
    let (_n, new_hash, new_record) = refresh_token("alice", &alice.credential_id(), "s3");
    let message = crate::proof::refresh_use_message(
        &old_hash,
        &new_hash,
        &new_record.key,
        "s3",
        new_record.expires_at,
        5,
    );
    assert_eq!(
        m.run(SystemCmd::UseRefresh {
            old_hash,
            new_hash,
            record: new_record,
            now: 5,
            signature: crate::proof::sign_refresh_use(&old, &message),
        })
        .unwrap_err(),
        "this refresh token has no key; sign in again"
    );
}

/// Passkey and session times come from the entries: a sign-up's and an
/// added passkey's `at`, a sign-in's `opened_at`. The latest sign-in wins
/// whatever order they commit in, and an exchange keeps when its session
/// opened. Entries an earlier release logged carry none, and leave the
/// times unknown on every replica instead of making one up.
#[test]
fn passkey_and_session_times_come_from_their_entries() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let cred = alice.credential_id();
    // `proven_cluster`'s sign-ups are an earlier release's: no `at`.
    assert!(m
        .state
        .accounts
        .get("alice")
        .unwrap()
        .passkey_times
        .is_empty());
    let mut sign_in = |m: &mut SystemMachine, session: &str, opened_at: u64| {
        let (token, hash, record) = refresh_token("alice", &cred, session);
        let record = crate::types::RefreshRecord {
            opened_at,
            ..record
        };
        let c = consent(
            &mut alice,
            "session",
            "__sign_in",
            &super::sign_in_args(&hash, &record, &[]),
        );
        let _ok = m
            .run(SystemCmd::CreateRefresh {
                hash: hash.clone(),
                record,
                consent: c,
                then: Vec::new(),
            })
            .unwrap();
        (token, hash)
    };
    let _old = sign_in(&mut m, "s0", 0);
    assert!(
        m.state
            .accounts
            .get("alice")
            .unwrap()
            .passkey_times
            .is_empty(),
        "a sign-in an earlier release logged moves nothing"
    );
    let (token, hash) = sign_in(&mut m, "s1", 40);
    let _later = sign_in(&mut m, "s2", 50);
    let _earlier = sign_in(&mut m, "s3", 45);
    assert_eq!(
        m.state.accounts.get("alice").unwrap().passkey_times[&cred],
        crate::types::PasskeyTimes {
            added_at: None,
            last_sign_in_at: Some(50),
        },
        "added before it was kept; the latest sign-in wins"
    );
    assert_eq!(m.state.refresh.get(&hash).unwrap().opened_at, 40);

    // An exchange that states no opening (an earlier release's) keeps
    // the session's.
    let (_next, next_hash, next_record) = refresh_token("alice", &cred, "s1");
    let signed = crate::proof::sign_refresh_use(
        &token,
        &crate::proof::refresh_use_message(
            &hash,
            &next_hash,
            &next_record.key,
            "s1",
            next_record.expires_at,
            5,
        ),
    );
    let _ok = m
        .run(SystemCmd::UseRefresh {
            old_hash: hash,
            new_hash: next_hash.clone(),
            record: next_record,
            now: 5,
            signature: signed,
        })
        .unwrap();
    assert_eq!(m.state.refresh.get(&next_hash).unwrap().opened_at, 40);
    assert_eq!(
        m.state.accounts.get("alice").unwrap().passkey_times[&cred].last_sign_in_at,
        Some(50),
        "a refresh is no sign-in"
    );

    // A sign-up on this release: added and signed in at its `at`, and
    // its session opened then.
    let mut dave = Soft::new("localhost", "http://localhost:3000");
    let SystemCmd::CreateAccount { account, .. } = account_with("dave", &mut dave) else {
        unreachable!()
    };
    let (_t, dave_hash, record) = refresh_token("dave", &dave.credential_id(), "d1");
    let grant = super::RefreshGrant {
        hash: dave_hash.clone(),
        record,
    };
    let args = super::account_args(&account, Some(&grant));
    let _ok = m
        .run(SystemCmd::CreateAccount {
            consent: consent(&mut dave, "account:dave", "__create_account", &args),
            account,
            invite: None,
            refresh: Some(grant),
            at: 70,
            personal_org: None,
        })
        .unwrap();
    assert_eq!(
        m.state.accounts.get("dave").unwrap().passkey_times[&dave.credential_id()],
        crate::types::PasskeyTimes {
            added_at: Some(70),
            last_sign_in_at: Some(70),
        }
    );
    // The session lives in its session group, where the node puts it, opened
    // at the entry's time (`api::auth`).
    assert!(!m.state.refresh.contains_key(&dave_hash));
}

/// An account and a refresh record as an earlier release wrote them read
/// with their times unknown and write back byte for byte, and so does
/// the account a sign-up's passkey signs (`account_args`), so a replica
/// on either release checks the same consent.
#[test]
fn accounts_and_sessions_from_before_the_times_read_and_write_as_they_did() {
    let account = json!({
        "accountId": "alice", "name": "alice", "createdAt": 3,
        "passkeys": [{ "id": "c1", "public_key": { "alg": "Es256", "key": "pk" }, "sign_count": 0 }],
        "passkeyLabels": { "c1": "laptop" }, "aliases": {},
    });
    let read: crate::types::Account = serde_json::from_value(account.clone()).unwrap();
    assert!(read.passkey_times.is_empty());
    assert_eq!(serde_json::to_value(&read).unwrap(), account);
    let record = json!({
        "account": "alice", "session": "s1", "expiresAt": 99, "passkey": "c1", "key": "ab",
    });
    let read: crate::types::RefreshRecord = serde_json::from_value(record.clone()).unwrap();
    assert_eq!(read.opened_at, 0);
    assert_eq!(serde_json::to_value(&read).unwrap(), record);
    // An entry an earlier release logged replays as the same command.
    let entry = json!({ "op": "addPasskey", "args": { "account": "alice",
            "credential": { "id": "c2", "public_key": { "alg": "Es256", "key": "pk" }, "sign_count": 0 }, "consent": null } });
    let cmd: SystemCmd = serde_json::from_value(entry.clone()).unwrap();
    assert!(matches!(cmd, SystemCmd::AddPasskey { at: 0, .. }));
    assert_eq!(serde_json::to_value(&cmd).unwrap(), entry);
}

/// An account's activity comes from the entries' own times: a sign-in's
/// session opening (with the app and origin it is bound to) and a
/// step-up's consent time, under the passkey that gave it. A repeated
/// sign-in moves the newest entry's time; a refused command, a consent
/// with no time (an earlier release's) and an earlier release's sign-in
/// add nothing; the oldest entries go past the cap; nobody else's
/// activity moves.
#[test]
fn activity_records_sign_ins_and_step_ups_from_their_times() {
    use crate::types::{Activity, ActivityEntry, ACTIVITY_KEPT};
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let cred = alice.credential_id();
    assert!(m.state.activity.get("alice").unwrap_or_default().is_empty());
    let mut session = 0;
    let mut sign_in =
        |m: &mut SystemMachine, alice: &mut Soft, opened_at: u64, app: Option<&str>| {
            session += 1;
            let (_token, hash, record) = refresh_token("alice", &cred, &format!("s{session}"));
            let record = crate::types::RefreshRecord {
                opened_at,
                app: app.map(str::to_owned),
                origin: app.map(|a| format!("https://{a}.example.com")),
                ..record
            };
            let c = consent(
                alice,
                "session",
                "__sign_in",
                &super::sign_in_args(&hash, &record, &[]),
            );
            let _ok = m
                .run(SystemCmd::CreateRefresh {
                    hash,
                    record,
                    consent: c,
                    then: Vec::new(),
                })
                .unwrap();
        };
    let timed = |c: serde_json::Value, at: u64| {
        let mut c = c;
        c["at"] = json!(at);
        c
    };
    let signed_in = |at: u64, app: Option<&str>| ActivityEntry {
        at,
        passkey: cred.clone(),
        what: Activity::SignIn {
            app: app.map(str::to_owned),
            origin: app.map(|a| format!("https://{a}.example.com")),
        },
    };

    sign_in(&mut m, &mut alice, 0, None);
    assert!(
        m.state.activity.get("alice").unwrap_or_default().is_empty(),
        "an earlier release's sign-in adds nothing"
    );
    sign_in(&mut m, &mut alice, 40, Some("com.notes"));
    sign_in(&mut m, &mut alice, 45, Some("com.notes"));
    assert_eq!(
        m.state.activity.get("alice").unwrap_or_default(),
        [signed_in(45, Some("com.notes"))],
        "a repeated sign-in moves the newest entry's time"
    );

    // A step-up: its method and subject, never its arguments.
    let args = json!({ "version": "2.0.0" });
    let wrong = timed(
        consent(&mut alice, "org:p-bob", "__approve_release", &args),
        50,
    );
    assert!(m.run(approve_with("alice", "2.0.0", wrong)).is_err());
    let real = timed(
        consent(&mut alice, "org:p-alice", "__approve_release", &args),
        50,
    );
    let _ok = m.run(approve_with("alice", "2.0.0", real)).unwrap();
    let approved = ActivityEntry {
        at: 50,
        passkey: cred.clone(),
        what: Activity::Approval {
            method: "__approve_release".into(),
            subject: "org:p-alice".into(),
        },
    };
    assert_eq!(
        m.state.activity.get("alice").unwrap_or_default(),
        [signed_in(45, Some("com.notes")), approved.clone()],
        "a refused command adds nothing"
    );
    // A consent with no time (an earlier release's) adds nothing.
    let untimed = consent(&mut alice, "org:p-alice", "__withdraw_release", &args);
    let _ok = m
        .run(SystemCmd::SetReleaseApproval {
            scope: ReleaseScope::Org { org: p("alice") },
            version: "2.0.0".into(),
            approved: false,
            actor: "alice".into(),
            consent: untimed,
            standing: None,
        })
        .unwrap();
    assert_eq!(m.state.activity.get("alice").unwrap_or_default().len(), 2);
    // Stored as the route lists it, and left out when empty.
    assert_eq!(
        serde_json::to_value(&approved).unwrap(),
        json!({ "at": 50, "passkey": cred, "kind": "approval",
                "method": "__approve_release", "subject": "org:p-alice" })
    );
    assert!(serde_json::to_value(SystemState::default())
        .unwrap()
        .get("activity")
        .is_none());

    // Past the cap the oldest go first.
    for i in 0..ACTIVITY_KEPT {
        let app = if i % 2 == 0 { "com.a" } else { "com.b" };
        sign_in(&mut m, &mut alice, 100 + i as u64, Some(app));
    }
    let kept = &m.state.activity.get("alice").unwrap_or_default();
    assert_eq!(kept.len(), ACTIVITY_KEPT);
    assert!(!kept.contains(&approved), "the oldest went first");
    assert_eq!(kept.back().unwrap().at, 100 + ACTIVITY_KEPT as u64 - 1);
    assert!(!m.state.activity.contains_key("bob"));
    assert!(!m.state.activity.contains_key("carol"));
}

/// An account is created only by its own new passkey, over the whole
/// account and the session its sign-up opens; never with a refresh token
/// for another account.
#[test]
fn an_account_is_created_by_its_own_passkey() {
    let (mut m, _alice, mut bob, _carol) = proven_cluster();
    let mut dave = Soft::new("localhost", "http://localhost:3000");
    let SystemCmd::CreateAccount { account, .. } = account_with("dave", &mut dave) else {
        unreachable!()
    };
    let (_token, hash, record) = refresh_token("dave", &dave.credential_id(), "s1");
    let grant = super::RefreshGrant { hash, record };
    let create = |refresh: Option<super::RefreshGrant>, consent| SystemCmd::CreateAccount {
        at: 0,
        account: account.clone(),
        invite: None,
        refresh,
        consent,
        personal_org: None,
    };
    let args = super::account_args(&account, Some(&grant));
    let mut elsewhere = account.clone();
    elsewhere.name = "someone else".to_owned();
    let (_t, h, alices) = refresh_token("alice", &dave.credential_id(), "s1");
    let for_alice = super::RefreshGrant {
        hash: h,
        record: alices,
    };
    for (why, cmd) in [
        (
            "no consent",
            create(Some(grant.clone()), serde_json::Value::Null),
        ),
        (
            "another passkey's",
            create(
                Some(grant.clone()),
                consent(&mut bob, "account:dave", "__create_account", &args),
            ),
        ),
        (
            "over another release",
            create(
                Some(grant.clone()),
                consent(
                    &mut dave,
                    "account:dave",
                    "__create_account",
                    &super::account_args(&elsewhere, Some(&grant)),
                ),
            ),
        ),
        (
            "a refresh token for alice",
            create(
                Some(for_alice.clone()),
                consent(
                    &mut dave,
                    "account:dave",
                    "__create_account",
                    &super::account_args(&account, Some(&for_alice)),
                ),
            ),
        ),
    ] {
        assert!(m.run(cmd).is_err(), "{why}");
    }
    assert!(!m.state.accounts.contains_key("dave"));
    let real = consent(&mut dave, "account:dave", "__create_account", &args);
    let _ok = m.run(create(Some(grant.clone()), real)).unwrap();
    assert!(m.state.accounts.contains_key("dave"));
    // The session lives in its session group, where the node puts it.
    assert!(
        !m.state.refresh.contains_key(&grant.hash),
        "root keeps no copy"
    );
}

/// An API key is revoked only with its account's passkey consent over
/// that key, once.
#[test]
fn an_api_key_is_revoked_with_its_accounts_passkey() {
    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    let record: crate::types::ApiKeyRecord = serde_json::from_value(json!({
        "keyId": "k1", "account": "alice", "label": "ci", "apps": null,
        "methods": null, "readOnly": false, "allowConfirm": false, "expiresAt": 99,
    }))
    .unwrap();
    let _prev = m.state.api_keys.insert("h1".into(), record.clone());
    let _prev = m.state.api_keys.insert(
        "h2".into(),
        crate::types::ApiKeyRecord {
            key_id: "k2".into(),
            ..record
        },
    );
    let revoke = |consent| SystemCmd::RevokeApiKey {
        key_id: "k1".into(),
        actor: "alice".into(),
        consent,
    };
    let args = json!({ "keyId": "k1" });
    let c = consent(&mut bob, "account:alice", "__revoke_api_key", &args);
    assert!(m.run(revoke(c)).is_err(), "bob's passkey");
    needs_consent(
        &mut m,
        &mut alice,
        ("account:alice", "__revoke_api_key"),
        &args,
        &json!({ "keyId": "k2" }),
        revoke,
    );
    assert!(!m.state.api_keys.contains_key("h1"));
    assert!(m.state.api_keys.contains_key("h2"));
}

/// A passkey's counter moves only to what an assertion of that passkey
/// carries.
#[test]
fn a_counter_moves_with_the_assertion_that_moved_it() {
    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    let id = alice.credential_id();
    let set = |count, assertion: &calimero_identity::Assertion| SystemCmd::SetSignCount {
        credential_id: id.clone(),
        count,
        assertion: serde_json::to_value(assertion).unwrap(),
    };
    let theirs = calimero_identity::Assertion {
        credential_id: id.clone(),
        ..bob.assert(&[1; 32])
    };
    let a = alice.assert(&[1; 32]);
    let carried = calimero_identity::assertion_counter(
        &m.state.account_of_credential(&id).unwrap().1.clone(),
        &a,
    )
    .unwrap();
    assert!(m
        .run(SystemCmd::SetSignCount {
            credential_id: id.clone(),
            count: u32::MAX,
            assertion: serde_json::Value::Null,
        })
        .is_err());
    assert!(m.run(set(u32::MAX, &a)).is_err(), "past what it carries");
    assert!(m.run(set(carried, &theirs)).is_err(), "bob's signature");
    let _ok = m.run(set(carried, &a)).unwrap();
    assert_eq!(
        m.state.accounts.get("alice").unwrap().passkeys[0].sign_count,
        carried
    );
    assert!(m.run(set(carried, &a)).is_err(), "replayed");
}

/// An upgrade key's upgrade is judged where it applies, on fresh state:
/// the key's own signature, spent once; refused once its account may no
/// longer upgrade the app (a member who lost `MANAGE_APPLICATION`, or
/// left), once the key is revoked or expired, and for a bundle of another
/// package or of its package reinstalled under another signer.
#[test]
fn an_upgrade_keys_upgrade_holds_only_while_its_maker_may_upgrade() {
    use crate::types::caps::MANAGE_APPLICATION;
    let (_key, signer) = publisher_key(9);
    let mut m = publishing(&signer, "owner");
    if let Some(o) = m.state.orgs.get_mut("cust") {
        let _prev = o.capabilities.insert("dan".into(), MANAGE_APPLICATION);
    }
    let secret = "cal_ci-secret";
    let record = |expires_at: u64| super::ApiKeyRecord {
        key_id: "k1".into(),
        account: "dan".into(),
        label: "ci".into(),
        apps: None,
        methods: None,
        pipelines: None,
        read_only: false,
        allow_confirm: false,
        expires_at,
        upgrades: Some(crate::types::UpgradeScope {
            app: "inst".into(),
            package: "p".into(),
            signer: signer.clone(),
            proof_key: crate::proof::api_key_public(secret),
        }),
    };
    let r = record(100);
    assert_eq!(
        m.state
            .upgrade_key_fits(&r, r.upgrades.as_ref().unwrap(), false),
        Ok(())
    );
    assert!(
        m.state
            .upgrade_key_fits(
                &record(100),
                &crate::types::UpgradeScope {
                    app: "rawapp".into(),
                    ..r.upgrades.clone().unwrap()
                },
                false
            )
            .is_err(),
        "an app that runs no release of the package"
    );
    let _prev = m.state.api_keys.insert("h1".into(), r);
    let upgrade = |bundle: &str, at: u64, secret: &str| {
        let statement = crate::proof::Statement::new(
            "inst",
            "__upgrade",
            &json!({ "bundle": bundle, "migrate": null, "manifest": null }),
        );
        SystemCmd::UpgradeApp {
            app_id: "inst".into(),
            bundle: bundle.into(),
            compute_bundle: None,
            by_operator: false,
            actor: "dan".into(),
            at,
            run: None,
            consent: json!(crate::proof::sign_key_upgrade(secret, "k1", statement)),
            release: None,
            owner_in_org: true,
            owner_in_team: true,
            in_deployment: false,
            owner_approves: false,
            class: None,
            auto: false,
            members_stay: false,
            restore_point: None,
        }
    };
    let e = m.run(upgrade("b2", 10, "cal_other")).unwrap_err();
    assert!(e.message().contains("not signed with the API key"), "{e}");
    let e = m.run(upgrade("raw", 10, secret)).unwrap_err();
    assert!(e.message().contains("only to signed releases"), "{e}");
    let e = m.run(upgrade("b2", 100, secret)).unwrap_err();
    assert!(e.message().contains("expired"), "{e}");
    let once = upgrade("b2", 10, secret);
    let _ok = m.run(once.clone()).unwrap();
    assert_eq!(m.state.apps["inst"].bundle, "b2");
    assert_eq!(
        m.state.apps["inst"]
            .last_upgrade
            .as_ref()
            .and_then(|u| u.api_key.as_deref()),
        Some("k1")
    );
    let e = m.run(once).unwrap_err();
    assert!(e.message().contains("used already"), "{e}");

    // Its maker loses the right to upgrade: so does the key.
    if let Some(o) = m.state.orgs.get_mut("cust") {
        let _prev = o.capabilities.insert("dan".into(), 0);
    }
    assert!(!m.state.may_upgrade(&m.state.apps["inst"], "dan", false));
    assert!(m.run(upgrade("b1", 10, secret)).is_err(), "descoped");
    if let Some(o) = m.state.orgs.get_mut("cust") {
        let _prev = o.capabilities.insert("dan".into(), MANAGE_APPLICATION);
    }
    let _ok = m.run(upgrade("b1", 11, secret)).unwrap();

    // The package under another signer, then the key revoked.
    let (_other, other_signer) = publisher_key(10);
    if let Some(p) = m.state.packages.get_mut("p") {
        p.signer_id = other_signer;
    }
    let e = m.run(upgrade("b2", 12, secret)).unwrap_err();
    assert!(e.message().contains("signer it names"), "{e}");
    if let Some(p) = m.state.packages.get_mut("p") {
        p.signer_id = signer.clone();
    }
    let _ok = m
        .run_unproven(SystemCmd::RevokeApiKey {
            key_id: "k1".into(),
            actor: "dan".into(),
            consent: serde_json::Value::Null,
        })
        .unwrap();
    let e = m.run(upgrade("b2", 13, secret)).unwrap_err();
    assert!(e.message().contains("revoked"), "{e}");
}

/// A passkey removed takes its site with it: the credential id, used again, is the cluster's own.
#[test]
fn a_removed_passkey_forgets_its_site() {
    let mut m = instance_of_a_shared_bundle();
    let rp = calimero_identity::RelyingParty {
        id: "notes.example.com".into(),
        origins: vec![NOTES.into()],
        require_uv: false,
    };
    let mut creds = Vec::new();
    for _ in 0..2 {
        let challenge = calimero_identity::random::<32>();
        let mut pk = Soft::new("notes.example.com", NOTES);
        creds.push(
            calimero_identity::verify_registration(&rp, &challenge, &pk.register(&challenge))
                .unwrap(),
        );
    }
    for c in &creds {
        let mut alice = m.state.accounts.get_mut("alice").unwrap();
        alice.passkeys.push(c.clone());
        let _prev = alice.passkey_sites.insert(c.id.clone(), NOTES.into());
        drop(alice);
        let _prev = m.state.credentials.insert(c.id.clone(), "alice".into());
    }
    let _ok = m
        .run_unproven(SystemCmd::RemovePasskey {
            account: "alice".into(),
            credential_id: creds[0].id.clone(),
            now: 1,
            consent: Value::Null,
        })
        .unwrap();
    let left: Vec<String> = m
        .state
        .accounts
        .get("alice")
        .unwrap()
        .passkey_sites
        .into_keys()
        .collect();
    assert_eq!(left, [creds[1].id.clone()]);
}

/// A refresh record as a live token holds it: every field set.
fn full_record(session: &str, expires_at: u64) -> crate::types::RefreshRecord {
    serde_json::from_value(json!({
        "account": "alice", "session": session, "expiresAt": expires_at,
        "passkey": "pk", "app": "app", "origin": "https://kv.example.com",
        "registration": "reg", "key": "k".repeat(64), "openedAt": 5,
    }))
    .unwrap()
}

/// A state on a cluster version that brings `IndexedSessions`.
fn bounded() -> SystemState {
    SystemState {
        cluster_version: Some(
            super::cluster_version::Feature::IndexedSessions
                .since()
                .to_owned(),
        )
        .into(),
        ..SystemState::default()
    }
}

/// Once the cluster version brings `IndexedSessions`, a session keeps only its latest
/// `MAX_ROTATED_PER_SESSION` exchanged tokens, each holding only what reuse detection reads.
/// Before, a session refreshed every hour kept a whole record per exchange for the tokens'
/// 30 days: about 700 for one in steady use, on every replica of its group.
#[test]
fn a_session_keeps_its_latest_exchanged_tokens_and_only_what_reuse_reads() {
    use super::MAX_ROTATED_PER_SESSION;
    let mut s = bounded();
    for i in 0..30_u64 {
        s.note_rotated(format!("h{i:02}"), full_record("s1", 1_000 + i));
    }
    s.note_rotated("other".into(), full_record("s2", 2_000));
    let kept: Vec<String> = s
        .rotated_refresh
        .iter()
        .filter(|(_, r)| r.session == "s1")
        .map(|(h, _)| h)
        .collect();
    assert_eq!(kept.len(), MAX_ROTATED_PER_SESSION);
    assert_eq!(
        kept.first().map(|h| h.as_str()),
        Some("h22"),
        "the latest ones: {kept:?}"
    );
    assert!(
        s.rotated_refresh.contains_key("other"),
        "another session keeps its own"
    );
    let held = s.rotated_refresh.get("h29").unwrap();
    assert_eq!(
        (
            held.account.as_str(),
            held.session.as_str(),
            held.expires_at
        ),
        ("alice", "s1", 1_029)
    );
    assert_eq!(
        (
            held.passkey.as_ref(),
            held.app.as_ref(),
            held.origin.as_ref()
        ),
        (None, None, None)
    );
    assert!(held.registration.is_empty() && held.key.is_empty() && held.opened_at == 0);
    // The indexes hold exactly what `rotated_refresh` holds.
    assert_eq!(
        s.rotated_by_session.get("s1").unwrap().len(),
        MAX_ROTATED_PER_SESSION
    );
    let indexed: usize = s.rotated_expiry.values().map(|v| v.len()).sum();
    assert_eq!(indexed, s.rotated_refresh.len());
}

/// A prune forgets the exchanged tokens that expired, through the expiry index, and keeps the
/// session index in step.
#[test]
fn a_prune_forgets_the_expired_exchanged_tokens_by_their_expiry() {
    let mut s = bounded();
    s.note_rotated("a".into(), full_record("s1", 100));
    s.note_rotated("b".into(), full_record("s1", 200));
    s.note_rotated("c".into(), full_record("s2", 150));
    s.prune_sessions(150);
    let left: Vec<String> = s.rotated_refresh.keys().collect();
    assert_eq!(left, ["b"]);
    assert_eq!(s.rotated_by_session.get("s1"), Some(vec!["b".to_owned()]));
    assert!(!s.rotated_by_session.contains_key("s2"));
    assert_eq!(s.rotated_expiry.keys().collect::<Vec<_>>(), [200]);
}

/// Tokens exchanged before the cluster version brought `IndexedSessions` are kept whole and
/// unbounded, as before; the first prune past the mark indexes and trims them, the same on every
/// replica.
#[test]
fn tokens_exchanged_before_the_mark_are_indexed_and_trimmed_once_it_comes() {
    use super::MAX_ROTATED_PER_SESSION;
    let mut s = SystemState::default();
    for i in 0..12_u64 {
        s.note_rotated(format!("h{i:02}"), full_record("s1", 1_000 + i));
    }
    assert_eq!(s.rotated_refresh.len(), 12, "unbounded below the mark");
    assert_eq!(
        s.rotated_refresh.get("h00").unwrap().passkey.as_deref(),
        Some("pk")
    );
    assert!(s.rotated_by_session.is_empty() && !*s.rotated_indexed);

    *s.cluster_version = Some(
        super::cluster_version::Feature::IndexedSessions
            .since()
            .to_owned(),
    );
    let mut other = s.clone();
    s.prune_sessions(10);
    other.prune_sessions(10);
    assert_eq!(s.rotated_refresh.len(), MAX_ROTATED_PER_SESSION);
    assert!(s.rotated_refresh.contains_key("h11") && !s.rotated_refresh.contains_key("h03"));
    assert_eq!(s.rotated_refresh.get("h11").unwrap().passkey, None);
    assert!(*s.rotated_indexed);
    assert_eq!(
        crate::stored::row(&s).unwrap(),
        crate::stored::row(&other).unwrap(),
        "every replica ends with the same bytes"
    );
}

/// A reused token's session is still revoked from the trimmed record; one exchanged earlier than
/// the latest `MAX_ROTATED_PER_SESSION` is refused as unknown and leaves the session alone.
#[test]
fn reuse_of_a_kept_token_revokes_and_an_older_one_is_unknown() {
    use super::MAX_ROTATED_PER_SESSION;
    let mut m = SystemMachine::default();
    *m.state.cluster_version = Some(
        super::cluster_version::Feature::IndexedSessions
            .since()
            .to_owned(),
    );
    for i in 0..=MAX_ROTATED_PER_SESSION as u64 {
        m.state
            .note_rotated(format!("h{i:02}"), full_record("s1", 10_000 + i));
    }
    let reuse = |hash: &str| SystemCmd::RefreshReused {
        hash: hash.into(),
        now: 50,
        holder_proof: None,
        session: None,
    };
    assert!(
        m.run_authorized(reuse("h00")).is_err(),
        "the oldest, dropped: unknown"
    );
    assert!(!m.state.revoked_sessions.contains("s1"));
    m.run_authorized(reuse("h05")).unwrap();
    assert!(m.state.revoked_sessions.contains("s1"));
}

/// The session index (`refresh_by_session`) holds exactly the live tokens of each session, through
/// puts, removals and revocations, and revoking one session leaves every other session's tokens.
#[test]
fn the_session_index_follows_the_live_tokens_and_a_revocation_reads_only_its_own() {
    let mut s = bounded();
    for (hash, session) in [("a", "s1"), ("b", "s1"), ("c", "s2"), ("d", "s3")] {
        s.insert_refresh(hash.into(), full_record(session, 9_999));
    }
    let gone = s.remove_refresh("b").unwrap();
    assert_eq!(gone.session, "s1");
    s.revoke_session("s2", 10);
    let live: Vec<String> = s.refresh.keys().collect();
    assert_eq!(live, ["a", "d"]);
    let index: Vec<(String, Vec<String>)> = s
        .refresh_by_session
        .iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect();
    assert_eq!(
        index,
        [
            ("s1".to_owned(), vec!["a".to_owned()]),
            ("s3".to_owned(), vec!["d".to_owned()])
        ]
    );
    assert!(s.revoked_sessions.contains("s2"));
    assert_eq!(s.session_tokens("s1").len(), 1);
}

/// Revoking every session of an account reads that account's sessions through
/// `sessions_by_account`, not every live token: it revokes exactly the sessions it opened by
/// then, leaves every other account's, and keeps the indexes in step with the live tokens.
#[test]
fn revoking_an_accounts_sessions_takes_its_own_through_the_account_index() {
    let token = |account: &str, session: &str, opened: u64| {
        let mut r = full_record(session, 9_999);
        r.account = account.into();
        r.opened_at = opened;
        r
    };
    let mut s = bounded();
    s.insert_refresh("a1".into(), token("alice", "sa", 5));
    s.insert_refresh("a2".into(), token("alice", "sa", 5));
    s.insert_refresh("a3".into(), token("alice", "sb", 5));
    // Opened after the revocation's time: a retried revocation never ends it.
    s.insert_refresh("a4".into(), token("alice", "sc", 50));
    s.insert_refresh("b1".into(), token("bob", "sx", 5));
    assert_eq!(
        s.sessions_by_account.get("alice"),
        Some(["sa", "sb", "sc"].map(String::from).into())
    );

    assert_eq!(s.revoke_account_sessions("alice", 10), 2);
    let live: Vec<String> = s.refresh.keys().collect();
    assert_eq!(live, ["a4", "b1"]);
    assert!(s.revoked_sessions.contains("sa") && s.revoked_sessions.contains("sb"));
    assert!(!s.revoked_sessions.contains("sc") && !s.revoked_sessions.contains("sx"));
    assert_eq!(
        s.sessions_by_account.get("alice"),
        Some(["sc"].map(String::from).into())
    );
    assert_eq!(
        s.sessions_by_account.get("bob"),
        Some(["sx"].map(String::from).into())
    );
    assert!(s.refresh_by_session.get("sa").is_none());
    // The last token of a session gone, the session leaves its account's index.
    let _gone = s.remove_refresh("b1");
    assert!(s.sessions_by_account.get("bob").is_none());
}

/// Revocations are forgotten by their time index once no token of theirs can be valid, and
/// only those.
#[test]
fn old_revocations_are_forgotten_by_their_time() {
    let mut s = bounded();
    s.revoke_session("old", 10);
    s.revoke_session("new", 10 + super::super::REVOKED_SESSION_KEEP_SECS);
    s.prune_sessions(10 + super::super::REVOKED_SESSION_KEEP_SECS);
    assert!(!s.revoked_sessions.contains("old") && s.revoked_at.get("old").is_none());
    assert!(s.revoked_sessions.contains("new"));
    assert_eq!(
        s.revoked_by_time.keys().collect::<Vec<_>>(),
        [10 + super::super::REVOKED_SESSION_KEEP_SECS]
    );
}

/// Live tokens issued before the cluster version brought `IndexedSessions` are indexed by the
/// first change past the mark, the same on every replica; below the mark nothing is indexed.
#[test]
fn live_tokens_issued_before_the_mark_are_indexed_once_it_comes() {
    let mut s = SystemState::default();
    for i in 0..6_u64 {
        s.insert_refresh(format!("h{i}"), full_record(&format!("s{}", i % 2), 9_999));
    }
    assert!(s.refresh_by_session.is_empty() && !*s.refresh_indexed);
    *s.cluster_version = Some(
        super::cluster_version::Feature::IndexedSessions
            .since()
            .to_owned(),
    );
    let mut other = s.clone();
    s.revoke_session("s0", 10);
    other.revoke_session("s0", 10);
    assert!(*s.refresh_indexed);
    assert_eq!(s.refresh.len(), 3);
    assert!(s.refresh.values().all(|r| r.session == "s1"));
    assert_eq!(s.refresh_by_session.get("s1").unwrap().len(), 3);
    assert_eq!(
        crate::stored::row(&s).unwrap(),
        crate::stored::row(&other).unwrap()
    );
}
