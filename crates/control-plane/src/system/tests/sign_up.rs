//! The sign-up policy and sign-up invites: the [`super::super::sign_up`] area.

use serde_json::json;

use super::super::{
    DeploymentSignUp, DeploymentSignUpPolicy, Governance, Rejection, RejectionKind, SignUp,
    SignUpInvite, SignUpRedemption, SystemCmd, SystemMachine, SystemState, OPERATOR,
    SIGN_UP_PREFIX,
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
        account,
        refresh,
        consent,
        ..
    } = account_with(id, &mut pk)
    else {
        unreachable!()
    };
    SystemCmd::CreateAccount {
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
        account,
        refresh,
        consent,
        ..
    } = signing_up("a", None, 10)
    else {
        unreachable!()
    };
    let forged = SystemCmd::CreateAccount {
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

// Sign-up through a deployment: its own setting judges what comes through it, where the
// account applies.

/// `id`'s account through `deployment`, taken at `at`, with its passkey's consent over the
/// account (the deployment among it).
fn through(id: &str, deployment: Option<&str>, at: u64) -> SystemCmd {
    through_invited(id, deployment, None, at)
}

/// [`through`], presenting invite `token` (signed for `id` at `at`).
fn through_invited(id: &str, deployment: Option<&str>, token: Option<&str>, at: u64) -> SystemCmd {
    through_from(id, deployment, None, token, at)
}

/// [`through_invited`], its passkey held to `site` (`None`: the cluster's own).
fn through_from(
    id: &str,
    deployment: Option<&str>,
    site: Option<&str>,
    token: Option<&str>,
    at: u64,
) -> SystemCmd {
    let mut pk =
        calimero_identity::testing::SoftAuthenticator::new("localhost", "http://localhost:3000");
    let SystemCmd::CreateAccount { mut account, .. } = account_with(id, &mut pk) else {
        unreachable!()
    };
    account.deployment = deployment.map(str::to_owned);
    if let (Some(site), Some(passkey)) = (site, account.passkeys.first()) {
        let _prev = account
            .passkey_sites
            .insert(passkey.id.clone(), site.to_owned());
    }
    let args = super::super::account_args(&account, None);
    SystemCmd::CreateAccount {
        at,
        consent: super::consent(&mut pk, &format!("account:{id}"), "__create_account", &args),
        account,
        invite: token.map(|t| SignUpRedemption {
            invite_key: crate::proof::invite_key(t),
            now: at,
            signature: crate::proof::sign_invite_redeem(t, id, at),
        }),
        refresh: None,
    }
}

/// Deployment `id` of alice's, with `sign_up` as its setting (`None`: the defaults).
fn deployment(m: &mut SystemMachine, id: &str, sign_up: Option<DeploymentSignUp>) {
    let mut d: super::super::Deployment = serde_json::from_value(json!({
        "id": id, "name": id, "owner": { "account": "alice" }, "apps": {},
        "createdBy": "alice", "createdAt": 0
    }))
    .unwrap();
    d.sign_up = sign_up;
    let _prev = m.state.deployments.records.insert(id.into(), d);
}

fn setting(policy: DeploymentSignUpPolicy, per_minute: u32, total: u64) -> DeploymentSignUp {
    DeploymentSignUp {
        policy,
        per_minute,
        total,
    }
}

/// A deployment that takes no new accounts refuses every sign-up through it, and a gated one
/// asks for an admission first; neither leaves an account or a count behind. A deployment
/// the cluster does not have admits no one.
#[test]
fn a_none_or_gated_deployment_refuses_sign_up_through_it() {
    let mut m = machine(SignUp::Open);
    deployment(
        &mut m,
        "shut",
        Some(setting(DeploymentSignUpPolicy::None, 10, 100)),
    );
    deployment(
        &mut m,
        "gate",
        Some(setting(DeploymentSignUpPolicy::Gated, 10, 100)),
    );
    let e = m.run(through("a", Some("shut"), 60)).unwrap_err();
    assert_eq!(e.kind(), RejectionKind::SignUpRefused, "{e}");
    assert!(e.message().contains("takes no new accounts"), "{e}");
    let e = m.run(through("b", Some("gate"), 60)).unwrap_err();
    assert_eq!(e.kind(), RejectionKind::AdmissionRequired, "{e}");
    assert_eq!(e.kind().code(), "ADMISSION_REQUIRED");
    assert_eq!(e.kind().status(), 403);
    let e = m.run(through("c", Some("gone"), 60)).unwrap_err();
    assert_eq!(e.kind(), RejectionKind::SignUpRefused, "{e}");
    assert!(m.state.accounts.records.is_empty());
    assert!(m.state.sign_up.deployments.is_empty());
    // On an open cluster, a sign-up through no deployment is the cluster policy's alone.
    let _ok = m.run(through("d", None, 60)).unwrap();
}

/// Past its allowance in a minute a deployment refuses (`429 QUOTA_EXCEEDED`), while another
/// deployment still signs people up; the next minute it takes them again. The account
/// records the deployment it came through.
#[test]
fn past_its_allowance_a_deployment_refuses_while_another_still_signs_people_up() {
    let mut m = machine(SignUp::Open);
    deployment(
        &mut m,
        "busy",
        Some(setting(DeploymentSignUpPolicy::Open, 2, 100)),
    );
    deployment(&mut m, "calm", None);
    // Minute 1 (60..120): two through `busy`, then a refusal.
    let _ok = m.run(through("a", Some("busy"), 60)).unwrap();
    let _ok = m.run(through("b", Some("busy"), 119)).unwrap();
    let e = m.run(through("c", Some("busy"), 100)).unwrap_err();
    assert_eq!(e.kind(), RejectionKind::QuotaExceeded, "{e}");
    assert!(!m.state.accounts.records.contains_key("c"));
    // An earlier time counts in the minute already counted: no fresh allowance.
    let _e = m.run(through("c", Some("busy"), 0)).unwrap_err();
    // Another deployment, in the same minute.
    let _ok = m.run(through("d", Some("calm"), 100)).unwrap();
    assert_eq!(
        m.state
            .accounts
            .records
            .get("d")
            .unwrap()
            .deployment
            .as_deref(),
        Some("calm")
    );
    // The next minute.
    let _ok = m.run(through("c", Some("busy"), 120)).unwrap();
    let made = &m.state.sign_up.deployments["busy"];
    assert_eq!((made.total, made.minute, made.in_minute), (3, 2, 1));
}

/// The allowance is per node: the log admits it once for each replica node.
#[test]
fn the_allowance_counts_each_replica_node() {
    let mut m = machine(SignUp::Open);
    super::register(&mut m, 1, "replica");
    super::register(&mut m, 2, "replica");
    super::register(&mut m, 3, "job");
    deployment(
        &mut m,
        "busy",
        Some(setting(DeploymentSignUpPolicy::Open, 1, 100)),
    );
    let _ok = m.run(through("a", Some("busy"), 60)).unwrap();
    let _ok = m.run(through("b", Some("busy"), 60)).unwrap();
    let e = m.run(through("c", Some("busy"), 60)).unwrap_err();
    assert_eq!(e.kind(), RejectionKind::QuotaExceeded, "{e}");
}

/// Past its total a deployment refuses for good, whatever the minute; a lowered total
/// counts the accounts made through it already.
#[test]
fn past_its_total_a_deployment_refuses() {
    let mut m = machine(SignUp::Open);
    deployment(
        &mut m,
        "d",
        Some(setting(DeploymentSignUpPolicy::Open, 10, 2)),
    );
    let _ok = m.run(through("a", Some("d"), 60)).unwrap();
    let _ok = m.run(through("b", Some("d"), 600)).unwrap();
    let e = m.run(through("c", Some("d"), 6_000)).unwrap_err();
    assert_eq!(e.kind(), RejectionKind::QuotaExceeded, "{e}");
    assert!(
        e.message().contains("sign-ups through this deployment"),
        "{e}"
    );
    assert_eq!(m.state.sign_up.deployments["d"].total, 2);
}

/// The cluster's `deployments` policy takes a sign-up through a deployment that allows it,
/// or an invite as `invite` does; a sign-up through none and with no invite is refused.
#[test]
fn the_deployments_policy_refuses_a_sign_up_through_no_deployment() {
    let mut m = machine(SignUp::Deployments);
    deployment(
        &mut m,
        "d",
        Some(setting(DeploymentSignUpPolicy::Open, 10, 100)),
    );
    let e = m.run(through("a", None, 60)).unwrap_err();
    assert_eq!(e.kind(), RejectionKind::SignUpRefused, "{e}");
    assert!(e.message().contains("through a deployment"), "{e}");
    assert!(m.state.accounts.records.is_empty());
    let _ok = m.run(through("a", Some("d"), 60)).unwrap();
    org_invite(&mut m, "inv_org");
    let _ok = m.run(signing_up("b", Some("inv_org"), 10)).unwrap();
    // The policy reads and writes as `deployments`.
    let v = serde_json::to_value(m.state.governance()).unwrap();
    assert_eq!(v["signUp"], "deployments");
}

/// An account made before records no deployment, reads and writes as it did, and keeps
/// working whatever the deployments' settings: they judge only a new sign-up.
#[test]
fn accounts_from_before_name_no_deployment() {
    let old = json!({ "accountId": "old", "name": "old", "createdAt": 0, "passkeys": [],
        "passkeyLabels": {}, "aliases": {} });
    let account: crate::types::Account = serde_json::from_value(old.clone()).unwrap();
    assert!(account.deployment.is_none());
    assert_eq!(serde_json::to_value(&account).unwrap(), old);
    // A deployment from before has no setting, and writes none.
    let d: super::super::Deployment = serde_json::from_value(json!({
        "id": "d", "name": "d", "owner": { "account": "alice" }, "apps": {},
        "createdBy": "alice", "createdAt": 0
    }))
    .unwrap();
    assert!(d.sign_up.is_none());
    assert!(serde_json::to_value(&d).unwrap().get("signUp").is_none());

    let mut m = machine(SignUp::Open);
    let _ok = m.run(through("old", None, 60)).unwrap();
    deployment(
        &mut m,
        "shut",
        Some(setting(DeploymentSignUpPolicy::None, 10, 1)),
    );
    let state = serde_json::to_value(&m.state).unwrap();
    assert!(state.get("deploymentSignUps").is_none(), "{state}");
    assert!(state["accounts"]["old"].get("deployment").is_none());
    // The old account still signs in, adds a passkey, and so on: nothing of it is judged
    // against a deployment.
    assert!(m
        .state
        .accounts
        .records
        .get("old")
        .unwrap()
        .deployment
        .is_none());
}

/// Under the `deployments` policy a deployment opts in: one that never set its sign-up takes
/// no one through it, and writes no count. Under `open` the cluster's policy alone judges a
/// sign-up through it, as before the setting existed.
#[test]
fn a_deployment_with_no_setting_takes_no_one_under_the_deployments_policy() {
    let mut m = machine(SignUp::Deployments);
    deployment(&mut m, "unset", None);
    let e = refused(m.run(through("a", Some("unset"), 60)));
    assert!(e.message().contains("has not opened sign-up"), "{e}");
    assert!(m.state.accounts.records.is_empty());
    assert!(m.state.sign_up.deployments.is_empty());

    let mut m = machine(SignUp::Open);
    deployment(&mut m, "unset", None);
    let _ok = m.run(through("a", Some("unset"), 60)).unwrap();
}

/// An invite admits on its own: a sign-up through a deployment that is gated, takes no one,
/// never set its sign-up or used up its total is taken with a valid organization or cluster
/// sign-up invite, records the deployment, and is not counted against it.
#[test]
fn an_invite_admits_through_any_deployment_and_is_not_counted() {
    let mut m = machine(SignUp::Deployments);
    deployment(
        &mut m,
        "gate",
        Some(setting(DeploymentSignUpPolicy::Gated, 10, 100)),
    );
    deployment(
        &mut m,
        "shut",
        Some(setting(DeploymentSignUpPolicy::None, 10, 100)),
    );
    deployment(&mut m, "unset", None);
    deployment(
        &mut m,
        "full",
        Some(setting(DeploymentSignUpPolicy::Open, 10, 1)),
    );
    let _ok = m.run(through("first", Some("full"), 60)).unwrap();
    let _e = m.run(through("second", Some("full"), 60)).unwrap_err();
    org_invite(&mut m, "inv_org");
    let _ok = m.run(sign_up_invite("sup_many", 10, 1_000)).unwrap();
    let mut n = 0;
    for d in ["gate", "shut", "unset", "full"] {
        for token in ["sup_many", "inv_org"] {
            if token == "inv_org" && d != "full" {
                continue; // one use
            }
            n += 1;
            let id = format!("a{n}");
            let _ok = m
                .run(through_invited(&id, Some(d), Some(token), 60))
                .unwrap_or_else(|e| panic!("{d} with {token}: {e}"));
            assert_eq!(
                m.state
                    .accounts
                    .records
                    .get(&id)
                    .unwrap()
                    .deployment
                    .as_deref(),
                Some(d)
            );
        }
    }
    assert_eq!(m.state.sign_up.deployments["full"].total, 1, "not counted");
    for d in ["gate", "shut", "unset"] {
        assert!(!m.state.sign_up.deployments.contains_key(d), "{d}");
    }
}

/// A sign-up stamped far in the future by a node whose clock ran ahead moves the minute
/// counted, but never holds the sign-ups at real time to it: the next one at real time
/// counts in its own minute, so the allowance is there again.
#[test]
fn a_far_future_sign_up_does_not_block_sign_ups_at_real_time() {
    let mut m = machine(SignUp::Open);
    deployment(
        &mut m,
        "d",
        Some(setting(DeploymentSignUpPolicy::Open, 2, 100)),
    );
    let now = 1_000 * 60;
    let _ok = m.run(through("a", Some("d"), now)).unwrap();
    let _ok = m.run(through("ahead", Some("d"), now + 86_400)).unwrap();
    let _ok = m.run(through("future2", Some("d"), now + 86_400)).unwrap();
    for (i, at) in [now + 1, now + 2, now + 61, now + 62]
        .into_iter()
        .enumerate()
    {
        let _ok = m
            .run(through(&format!("b{i}"), Some("d"), at))
            .unwrap_or_else(|e| panic!("at real time {at}: {e}"));
    }
    // Within the skew the window holds: a slightly slower clock gets no fresh allowance.
    let e = m.run(through("c", Some("d"), now + 61 - 60)).unwrap_err();
    assert_eq!(e.kind(), RejectionKind::QuotaExceeded, "{e}");
}

/// Package `name` signed by `signer`, with one release.
fn package(m: &mut SystemMachine, name: &str, signer: &str) {
    let _prev = m.state.packages.records.insert(
        name.into(),
        serde_json::from_value(json!({
            "name": name, "signerId": signer, "owner": "alice",
            "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": "00", "mpkSize": 1, "source": "upload",
                "services": { "": "b1" }, "installedBy": "alice", "installedAt": 0
            } }
        }))
        .unwrap(),
    );
}

/// Deployment `id`, open, offering `package`.
fn offering(m: &mut SystemMachine, id: &str, package: &str) {
    deployment(m, id, Some(setting(DeploymentSignUpPolicy::Open, 10, 100)));
    let offer = serde_json::from_value(json!({
        "package": package, "version": "1.0.0", "addedBy": "alice", "addedAt": 0
    }))
    .unwrap();
    let d = m.state.deployments.records.get_mut(id).unwrap();
    let _prev = d.apps.insert("app".into(), offer);
}

/// A sign-up names only a deployment that offers the package of the site its passkey is made
/// on: that package's own host, a registered origin of it, or the deployment's own host.
/// Another package's site, or another deployment's host of the same package, is refused where
/// the account applies, invited or not, and leaves no account and no count; a passkey of the
/// cluster's own (no site) is the API's to judge.
#[test]
fn a_sign_up_names_only_a_deployment_that_offers_its_sites_package() {
    use crate::origins::Site;
    let mut m = machine(SignUp::Open);
    package(&mut m, "com.a", "did:key:zA");
    package(&mut m, "com.b", "did:key:zB");
    offering(&mut m, "da", "com.a");
    offering(&mut m, "da2", "com.a");
    offering(&mut m, "db", "com.b");
    let origin = |package: &str| crate::origins::PackageOrigin {
        package: package.into(),
        rp_id: "example.com".into(),
        added_by: "alice".into(),
        added_at: 0,
        served: false,
        app: None,
        registration: "r1".into(),
    };
    let _prev = m
        .state
        .packages
        .package_origins
        .insert("https://a.example.com".into(), origin("com.a"));
    let site = |m: &SystemMachine, package: &str, deployment: Option<&str>| {
        m.state
            .served_site(&Site {
                package: package.into(),
                deployment: deployment.map(str::to_owned),
            })
            .unwrap()
    };
    let b_host = site(&m, "com.b", None);
    let db_host = site(&m, "com.b", Some("db"));
    let da2_host = site(&m, "com.a", Some("da2"));
    for (who, from) in [("x1", &b_host), ("x2", &db_host), ("x3", &da2_host)] {
        let e = m
            .run(through_from(who, Some("da"), Some(from), None, 60))
            .unwrap_err();
        assert_eq!(e.kind(), RejectionKind::SignUpRefused, "{from}: {e}");
        assert!(
            e.message().contains(super::super::DEPLOYMENT_NOT_OFFERED),
            "{e}"
        );
    }
    // Invited, too: the account would record a deployment that is not its app's.
    let _ok = m
        .run(sign_up_invite("sup_mismatch_000000", 1, 1_000))
        .unwrap();
    let e = m
        .run(through_from(
            "x4",
            Some("da"),
            Some(&b_host),
            Some("sup_mismatch_000000"),
            60,
        ))
        .unwrap_err();
    assert_eq!(e.kind(), RejectionKind::SignUpRefused, "{e}");
    assert!(m.state.accounts.records.is_empty());
    assert!(m.state.sign_up.deployments.is_empty());

    let a_host = site(&m, "com.a", None);
    let da_host = site(&m, "com.a", Some("da"));
    let registered = crate::origins::origin_site("https://a.example.com", "r1");
    for (who, from) in [
        ("a1", Some(&a_host)),
        ("a2", Some(&da_host)),
        ("a3", Some(&registered)),
        ("a4", None),
    ] {
        let _ok = m
            .run(through_from(
                who,
                Some("da"),
                from.map(String::as_str),
                None,
                60,
            ))
            .unwrap();
    }
    assert_eq!(m.state.sign_up.deployments["da"].total, 4);
}
