//! The sign-up policy and sign-up invites: the [`super::super::sign_up`] area.

use serde_json::json;

use super::super::{
    Governance, Rejection, RejectionKind, SignUp, SignUpInvite, SignUpRedemption, SystemCmd,
    SystemMachine, SystemState, OPERATOR, SIGN_UP_PREFIX,
};
use super::{account_with, operator_signed};

fn machine(policy: SignUp) -> SystemMachine {
    let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let mut m = SystemMachine::default();
    let _ok = m
        .run(SystemCmd::Genesis {
            governance: Governance {
                sign_up: policy,
                ..Governance::default()
            },
            release: Some("1.0.0".into()),
            operator_key: Some(crate::proof::OperatorKey {
                key: hex::encode(key.verifying_key().to_bytes()),
                cluster: "c".into(),
            }),
            nodes: Vec::new(),
        })
        .unwrap();
    m
}

/// `id`'s account with its passkey's consent, presenting `token`
/// (signed for `id` at `now`).
fn signing_up(id: &str, token: Option<&str>, now: u64) -> SystemCmd {
    let mut pk =
        calimero_identity::testing::SoftAuthenticator::new("localhost", "http://localhost:3000");
    let SystemCmd::CreateAccount {
        admission: None,
        account,
        refresh,
        consent,
        ..
    } = account_with(id, &mut pk)
    else {
        unreachable!()
    };
    SystemCmd::CreateAccount {
        admission: None,
        at: 0,
        account,
        invite: token.map(|t| SignUpRedemption {
            invite_key: crate::proof::invite_key(t),
            now,
            signature: crate::proof::sign_invite_redeem(t, id, now),
        }),
        refresh,
        consent,
    }
}

fn sign_up_invite(token: &str, uses: u32, expires_at: u64) -> SystemCmd {
    let invite = SignUpInvite {
        expires_at,
        uses_left: uses,
        created_by: OPERATOR.into(),
        created_at: 1,
    };
    let key = crate::proof::invite_key(token);
    let args = super::super::sign_up_invite_args(&key, &invite);
    SystemCmd::CreateSignUpInvite {
        invite_key: key,
        invite,
        actor: OPERATOR.into(),
        proof: Some(operator_signed("cluster", "__create_sign_up_invite", &args)),
        consent: None,
    }
}

/// Alice (an account from before, whatever the policy) owns `org`,
/// which has a one-use member invite under `token`.
fn org_invite(m: &mut SystemMachine, token: &str) {
    let _prev = m.state.accounts.records.insert(
        "alice".into(),
        serde_json::from_value(
            json!({ "accountId": "alice", "name": "a", "createdAt": 0, "passkeys": [] }),
        )
        .unwrap(),
    );
    let _prev = m.state.orgs.records.insert(
        "org".into(),
        serde_json::from_value(json!({
            "orgId": "org", "name": "Docs", "members": { "alice": "owner" }, "teams": {}
        }))
        .unwrap(),
    );
    let _prev = m.state.orgs.invites.insert(
        crate::proof::invite_key(token),
        serde_json::from_value(json!({
            "org": "org", "role": "member", "teams": [], "expiresAt": 100, "usesLeft": 1,
            "createdBy": "alice",
        }))
        .unwrap(),
    );
}

/// Signing up with an organization invite that gives every app added
/// later grants it only while the invite's creator is still an admin,
/// as redeeming it does.
#[test]
fn a_sign_up_with_an_all_apps_invite_is_clamped_like_a_redeem() {
    let granted = |creator_role: &str, id: &str| {
        let mut m = machine(SignUp::Open);
        org_invite(&mut m, "inv_x");
        let o = m.state.orgs.records.get_mut("org").unwrap();
        let _prev = o.members.insert(
            "alice".into(),
            serde_json::from_value(json!(creator_role)).unwrap(),
        );
        let invite = m
            .state
            .orgs
            .invites
            .get_mut(&crate::proof::invite_key("inv_x"))
            .unwrap();
        invite.all_apps = true;
        invite.created_by = "alice".into();
        let cmd = signing_up(id, Some("inv_x"), 10);
        let _ok = m.run(cmd).unwrap();
        assert!(
            m.state.orgs.records["org"].members.contains_key(id),
            "joined"
        );
        m.state.orgs.records["org"].all_apps.contains(id)
    };
    assert!(granted("owner", "c"), "the creator still owns it");
    assert!(!granted("member", "c"), "the creator was demoted");
}

fn refused(r: Result<serde_json::Value, Rejection>) -> Rejection {
    let e = r.unwrap_err();
    assert_eq!(e.kind(), RejectionKind::SignUpRefused, "{e}");
    assert!(e.message().starts_with(SIGN_UP_PREFIX), "{e}");
    e
}

/// Open takes anyone, as before; an invite presented there is still
/// checked and, for an organization's, joins it.
#[test]
fn an_open_cluster_takes_anyone() {
    let mut m = machine(SignUp::Open);
    let _ok = m.run(signing_up("a", None, 10)).unwrap();
    let _e = refused(m.run(signing_up("b", Some("inv_unknown"), 10)));
    assert!(!m.state.accounts.records.contains_key("b"));
    org_invite(&mut m, "inv_org");
    let v = m.run(signing_up("c", Some("inv_org"), 10)).unwrap();
    assert_eq!(v["org"], "org");
    assert!(m.state.orgs.records["org"].members.contains_key("c"));
}

/// Invite: refused without one, with an unknown, expired or used
/// one, or a forged signature; taken with an organization invite (the
/// account joins) and with a sign-up invite (spent per account).
#[test]
fn an_invite_cluster_takes_only_invited_people() {
    let mut m = machine(SignUp::Invite);
    let e = refused(m.run(signing_up("a", None, 10)));
    assert!(e.message().contains("invite only"), "{e}");
    let _e = refused(m.run(signing_up("a", Some("inv_unknown"), 10)));

    org_invite(&mut m, "inv_org");
    let _e = refused(m.run(signing_up("a", Some("inv_org"), 100)));
    let SystemCmd::CreateAccount {
        admission: None,
        account,
        refresh,
        consent,
        ..
    } = signing_up("a", None, 10)
    else {
        unreachable!()
    };
    let forged = SystemCmd::CreateAccount {
        admission: None,
        at: 0,
        account,
        invite: Some(SignUpRedemption {
            invite_key: crate::proof::invite_key("inv_org"),
            now: 10,
            signature: crate::proof::sign_invite_redeem("inv_guess", "a", 10),
        }),
        refresh,
        consent,
    };
    assert!(m.run(forged).is_err(), "not the token's key");
    let _ok = m.run(signing_up("a", Some("inv_org"), 10)).unwrap();
    assert_eq!(
        m.state.orgs.records["org"].members["a"],
        crate::types::OrgRole::Member
    );
    let _e = refused(m.run(signing_up("b", Some("inv_org"), 10)));

    let _ok = m.run(sign_up_invite("sup_two", 2, 50)).unwrap();
    let _ok = m.run(signing_up("b", Some("sup_two"), 10)).unwrap();
    assert_eq!(
        m.state.sign_up.invites[&crate::proof::invite_key("sup_two")].uses_left,
        1
    );
    let _e = refused(m.run(signing_up("c", Some("sup_two"), 50)));
    let _ok = m.run(signing_up("c", Some("sup_two"), 11)).unwrap();
    assert!(
        m.state.sign_up.invites.is_empty(),
        "the last use removes it"
    );
    let _e = refused(m.run(signing_up("d", Some("sup_two"), 12)));
    assert_eq!(m.state.accounts.records.len(), 4);
}

/// Closed: only a sign-up invite (a pre-authorization) lets anyone
/// in; an organization invite does not.
#[test]
fn a_closed_cluster_takes_only_preauthorized_people() {
    let mut m = machine(SignUp::Closed);
    let e = refused(m.run(signing_up("a", None, 10)));
    assert!(e.message().contains("pre-authorized"), "{e}");
    org_invite(&mut m, "inv_org");
    let _e = refused(m.run(signing_up("a", Some("inv_org"), 10)));
    assert_eq!(m.state.orgs.invites.len(), 1, "a refusal spends nothing");
    let _ok = m.run(sign_up_invite("sup_one", 1, 50)).unwrap();
    let _ok = m.run(signing_up("a", Some("sup_one"), 10)).unwrap();
    let _e = refused(m.run(signing_up("b", Some("sup_one"), 10)));
}

/// The policy and sign-up invites change only with the operator's
/// signature over exactly that change, once; with the cluster's owner
/// named (`deployers: owner`), only with the owner's passkey.
#[test]
fn the_policy_changes_only_with_the_operators_signature() {
    let mut m = machine(SignUp::Open);
    let set = |policy: SignUp, proof: Option<serde_json::Value>| SystemCmd::SetSignUp {
        policy,
        actor: OPERATOR.into(),
        proof,
        consent: None,
    };
    let closed = json!({ "policy": "closed" });
    assert!(m.run(set(SignUp::Closed, None)).is_err(), "no signature");
    let wrong = operator_signed("cluster", "__sign_up", &json!({ "policy": "invite" }));
    assert!(
        m.run(set(SignUp::Closed, Some(wrong))).is_err(),
        "another change"
    );
    let mut forged = operator_signed("cluster", "__sign_up", &closed);
    forged["signature"] = json!("00".repeat(64));
    assert!(m.run(set(SignUp::Closed, Some(forged))).is_err(), "forged");
    let as_alice = SystemCmd::SetSignUp {
        policy: SignUp::Closed,
        actor: "alice".into(),
        proof: Some(operator_signed("cluster", "__sign_up", &closed)),
        consent: None,
    };
    assert!(m.run(as_alice).is_err(), "only the operator signs");
    assert_eq!(m.state.governance().sign_up, SignUp::Open);
    let proof = operator_signed("cluster", "__sign_up", &closed);
    let _ok = m.run(set(SignUp::Closed, Some(proof.clone()))).unwrap();
    assert_eq!(m.state.governance().sign_up, SignUp::Closed);
    assert!(m.run(set(SignUp::Closed, Some(proof))).is_err(), "replay");

    // A sign-up invite and its revocation: signed, once.
    let SystemCmd::CreateSignUpInvite {
        invite_key, invite, ..
    } = sign_up_invite("sup_x", 1, 50)
    else {
        unreachable!()
    };
    let unsigned = SystemCmd::CreateSignUpInvite {
        invite_key,
        invite,
        actor: OPERATOR.into(),
        proof: None,
        consent: None,
    };
    assert!(m.run(unsigned).is_err(), "no signature");
    let _ok = m.run(sign_up_invite("sup_x", 1, 50)).unwrap();
    let key = crate::proof::invite_key("sup_x");
    let revoke = |proof| SystemCmd::RevokeSignUpInvite {
        invite_key: key.clone(),
        actor: OPERATOR.into(),
        proof,
        consent: None,
    };
    assert!(m.run(revoke(None)).is_err());
    let args = json!({ "inviteKey": key });
    let _ok = m
        .run(revoke(Some(operator_signed(
            "cluster",
            "__revoke_sign_up_invite",
            &args,
        ))))
        .unwrap();
    let _e = refused(m.run(signing_up("a", Some("sup_x"), 10)));

    // Once the cluster's owner is named, the operator's signature no
    // longer changes the policy.
    m.state.governance.as_mut().unwrap().deployers = super::super::Deployers::Owner;
    let _e = refused(m.run(signing_up("owner", None, 10)));
    let _prev = m.state.accounts.records.insert(
        "owner".into(),
        serde_json::from_value(
            json!({ "accountId": "owner", "name": "o", "createdAt": 0, "passkeys": [] }),
        )
        .unwrap(),
    );
    *m.state.deployments.cluster_owner = Some(super::super::Deployer::Account("owner".into()));
    let open = json!({ "policy": "open" });
    let e = m
        .run(set(
            SignUp::Open,
            Some(operator_signed("cluster", "__sign_up", &open)),
        ))
        .unwrap_err();
    assert!(e.message().contains("owner"), "{e}");
    assert!(m.state.runs_sign_up("owner").is_ok());
    assert!(m.state.runs_sign_up(OPERATOR).is_err());
}

/// State from before sign-up policies reads as `open` with no
/// sign-up invites, and writes the bytes it did; a `CreateAccount`
/// from before (no `invite`) applies as before.
#[test]
fn state_from_before_sign_up_reads_as_open() {
    let mut m = SystemMachine::default();
    let _ok = m
        .run_authorized(super::genesis(Governance::default()))
        .unwrap();
    let old = serde_json::to_value(&m.state).unwrap();
    assert!(old.get("signUpInvites").is_none(), "{old}");
    assert!(old["governance"].get("signUp").is_none(), "{old}");
    let mut restored: SystemState = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(restored.governance().sign_up, SignUp::Open);
    assert!(restored.sign_up.invites.is_empty());
    assert_eq!(serde_json::to_value(&restored).unwrap(), old);
    // A command the previous release logged.
    let cmd: SystemCmd = serde_json::from_value(json!({
        "op": "createAccount", "args": {
        "account": { "accountId": "a", "name": "a", "createdAt": 0, "passkeys": [] } }
    }))
    .unwrap();
    let mut m = SystemMachine {
        state: restored.clone(),
        ..SystemMachine::default()
    };
    let _ok = m.run_authorized(cmd).unwrap();
    restored = m.state;
    assert!(restored.accounts.records.contains_key("a"));
}

/// An invited sign-up's account records its invite for root's leader to unbind
/// (`Orgs::unbinding`), the recorded last step of the flow, and `UnbindInvite` settles it. A
/// sign-up invite of the cluster's records nothing: it has no routing entry.
#[test]
fn an_invited_account_records_its_invite_for_the_unbind() {
    let mut m = machine(SignUp::Invite);
    org_invite(&mut m, "inv_tenant");
    // The invite lives on the organization's tenant, which registered `a` a member as it spent
    // the use; root holds the routing entry and, through its mirror, the member.
    let key = crate::proof::invite_key("inv_tenant");
    let _held = m.state.orgs.invites.remove(&key);
    let _prev = m.state.orgs.invite_org.insert(key.clone(), "org".into());
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .insert("a".into(), crate::types::OrgRole::Member);
    let _ok = m.run(signing_up("a", Some("inv_tenant"), 10)).unwrap();
    assert_eq!(
        m.state.orgs.unbinding.get(&key).map(String::as_str),
        Some("org"),
        "the account recorded the invite's next step"
    );

    let _ok = m
        .run(SystemCmd::UnbindInvite {
            invite_key: key.clone(),
            org: "org".into(),
        })
        .unwrap();
    assert!(!m.state.orgs.invite_org.contains_key(&key));
    assert!(m.state.orgs.unbinding.is_empty(), "the unbind settled it");

    let _ok = m.run(sign_up_invite("sup_one", 1, 50)).unwrap();
    let _ok = m.run(signing_up("b", Some("sup_one"), 10)).unwrap();
    assert!(
        m.state.orgs.unbinding.is_empty(),
        "a cluster invite has no entry"
    );
}
