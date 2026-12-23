//! Joint accounts: what one may do, and that nothing but its members' approvals does it
//! ([Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)).

use super::*;
use crate::proof::Statement;
use crate::system::cluster_version::Feature;
use crate::system::joint::{
    accept_args, approve_args, create_args, export_args, JOINT_ACTION_TTL_SECS, JOINT_NOT_ACCEPTED,
};
use crate::types::{
    caps, Account, AccountId, JointAction, JointConsent, JointRule, NewJointKey, Org,
};
use calimero_identity::joint_key::{approval_message, proof_message};
use calimero_identity::testing::JointSigner;

const NOW: u64 = 1_000_000;
const EXPIRES: u64 = NOW + JOINT_ACTION_TTL_SECS;

/// Alice (owner of `org`) and bob with joint account `id`, and carol, who is no member of it.
struct Room {
    m: SystemMachine,
    alice: Soft,
    bob: Soft,
    carol: Soft,
    id: AccountId,
}

fn args_of(names: &[&str]) -> std::collections::BTreeSet<AccountId> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

fn create(pk: &mut Soft, id: &str, members: &[&str], threshold: u32) -> SystemCmd {
    let members = args_of(members);
    let args = create_args(id, "Alice & Bob", &members, threshold, None);
    SystemCmd::CreateJointAccount {
        account: id.into(),
        name: "Alice & Bob".into(),
        members,
        threshold,
        actor: "alice".into(),
        at: NOW,
        consent: consent(pk, "account:alice", "__create_joint_account", &args),
        key: None,
    }
}

fn new_id() -> AccountId {
    calimero_identity::b64url(&calimero_identity::random::<32>())
}

impl Room {
    /// The joint account made by alice, not yet accepted by bob.
    fn made() -> Self {
        let (mut m, mut alice, bob, carol) = proven_cluster();
        let id = new_id();
        let _ok = m
            .run(create(&mut alice, &id, &["alice", "bob"], 2))
            .unwrap();
        Self {
            m,
            alice,
            bob,
            carol,
            id,
        }
    }

    /// [`Self::made`], accepted, owning `org` and its app `room`.
    fn owning() -> Self {
        let mut r = Self::made();
        r.accept().unwrap();
        let mut app = r.m.state.apps.records["app"].clone();
        app.app_id = "room".into();
        app.org = "org".into();
        let _prev = r.m.state.apps.records.insert("room".into(), app);
        r.hand_org().unwrap();
        r.hand_room().unwrap();
        r
    }

    fn accept(&mut self) -> Result<Value, Rejection> {
        self.accept_with(None)
    }

    fn accept_with(&mut self, key: Option<NewJointKey>) -> Result<Value, Rejection> {
        let rule = self
            .m
            .state
            .accounts
            .records
            .get(&self.id)
            .unwrap()
            .joint
            .clone()
            .unwrap();
        let subject = format!("account:{}", self.id);
        let public = key.as_ref().map(|k| k.public_key.as_str());
        let args = accept_args("Alice & Bob", &rule, public);
        self.m.run(SystemCmd::AcceptJointAccount {
            account: self.id.clone(),
            actor: "bob".into(),
            consent: consent(&mut self.bob, &subject, "__accept_joint_account", &args),
            key,
        })
    }

    fn set_role(&mut self, account: &str, role: OrgRole) -> Result<Value, Rejection> {
        let args = json!({ "account": account, "role": role });
        self.m.run(SystemCmd::SetOrgRole {
            org: "org".into(),
            account: account.into(),
            role,
            actor: "alice".into(),
            consent: consent(&mut self.alice, "org:org", "__set_org_role", &args),
            member: None,
        })
    }

    fn hand_org(&mut self) -> Result<Value, Rejection> {
        let id = self.id.clone();
        self.set_role(&id, OrgRole::Owner)
    }

    fn hand_room(&mut self) -> Result<Value, Rejection> {
        let args = json!({ "to": self.id });
        let c = consent(&mut self.alice, "room", "__transfer", &args);
        self.m.run(transfer(&self.id.clone(), "alice", c))
    }

    /// `who`'s approval of `action`, given at `at`.
    fn approve(&mut self, who: &str, action: &Statement, at: u64) -> Result<Value, Rejection> {
        let consent = self.approval(who, action);
        self.m.run(SystemCmd::ApproveJointAction {
            account: self.id.clone(),
            action: action.clone(),
            expires_at: EXPIRES,
            actor: who.into(),
            at,
            consent,
        })
    }

    fn approval(&mut self, who: &str, action: &Statement) -> Value {
        let subject = format!("account:{}", self.id);
        let args = approve_args(action, EXPIRES);
        let pk = match who {
            "alice" => &mut self.alice,
            "bob" => &mut self.bob,
            _ => &mut self.carol,
        };
        consent(pk, &subject, "__approve_joint_action", &args)
    }

    /// The consent the joint account acts with, over `action` with these approvals.
    fn joint_consent(action: &Statement, approvals: &[(&str, Value)], at: u64) -> Value {
        let joint = JointAction {
            statement: action.clone(),
            expires_at: EXPIRES,
            approvals: approvals
                .iter()
                .map(|(w, c)| ((*w).to_owned(), serde_json::from_value(c.clone()).unwrap()))
                .collect(),
        };
        json!(JointConsent { joint, at })
    }
}

fn transfer(to: &str, actor: &str, consent: Value) -> SystemCmd {
    SystemCmd::TransferApp {
        app_id: "room".into(),
        to: to.into(),
        actor: actor.into(),
        consent,
        org: None,
    }
}

fn to_alice() -> Statement {
    Statement::new("room", "__transfer", &json!({ "to": "alice" }))
}

#[test]
fn a_joint_account_acts_only_with_enough_distinct_members_approvals_of_that_action_once() {
    let mut r = Room::owning();
    let id = r.id.clone();
    let action = to_alice();
    let a = r.approval("alice", &action);
    let b = r.approval("bob", &action);
    let c = r.approval("carol", &action);
    let other = Statement::new("room", "__transfer", &json!({ "to": "bob" }));
    let b_other = r.approval("bob", &other);
    let stated = approve_args(&action, EXPIRES);
    let b_elsewhere = consent(
        &mut r.bob,
        "account:another",
        "__approve_joint_action",
        &stated,
    );
    let b_unasked = consent(&mut r.bob, &format!("account:{id}"), "__other", &stated);
    let b_plain = consent(&mut r.bob, "room", "__transfer", &json!({ "to": "alice" }));
    let mut refused = |what: &str, consent: Value| {
        assert!(r.m.run(transfer("alice", &id, consent)).is_err(), "{what}");
    };
    refused("nothing", Value::Null);
    refused("a member's own consent", b_plain.clone());
    refused(
        "one approval",
        Room::joint_consent(&action, &[("alice", a.clone())], NOW),
    );
    refused(
        "one member's approval twice",
        Room::joint_consent(&action, &[("alice", a.clone()), ("bob", a.clone())], NOW),
    );
    refused(
        "a stranger's",
        Room::joint_consent(&action, &[("alice", a.clone()), ("carol", c)], NOW),
    );
    refused(
        "an approval of another action",
        Room::joint_consent(&action, &[("alice", a.clone()), ("bob", b_other)], NOW),
    );
    refused(
        "an approval as a member of another joint account",
        Room::joint_consent(&action, &[("alice", a.clone()), ("bob", b_elsewhere)], NOW),
    );
    refused(
        "a consent to something else",
        Room::joint_consent(&action, &[("alice", a.clone()), ("bob", b_unasked)], NOW),
    );
    refused(
        "a member's consent for themselves",
        Room::joint_consent(&action, &[("alice", a.clone()), ("bob", b_plain)], NOW),
    );
    let both = [("alice", a.clone()), ("bob", b.clone())];
    refused("expired", Room::joint_consent(&action, &both, EXPIRES));
    let ready = Room::joint_consent(&action, &both, NOW);
    let elsewhere = r.m.run(transfer("bob", &id, ready.clone())).unwrap_err();
    assert_eq!(elsewhere, "the consent is for another change");

    let _ok = r.m.run(transfer("alice", &id, ready.clone())).unwrap();
    assert_eq!(r.m.state.apps.records["room"].owner, "alice");
    r.hand_room().unwrap();
    let again = r.m.run(transfer("alice", &id, ready)).unwrap_err();
    assert_eq!(again, "that consent was used already");
}

#[test]
fn an_approval_stops_counting_with_the_passkey_that_gave_it() {
    let mut r = Room::owning();
    let id = r.id.clone();
    let action = to_alice();
    let both = [
        ("alice", r.approval("alice", &action)),
        ("bob", r.approval("bob", &action)),
    ];
    r.m.state
        .accounts
        .records
        .get_mut("bob")
        .unwrap()
        .passkeys
        .clear();
    let ready = Room::joint_consent(&action, &both, NOW);
    assert!(r.m.run(transfer("alice", &id, ready)).is_err());
}

#[test]
fn nobody_goes_around_a_joint_owner() {
    let mut r = Room::owning();
    let id = r.id.clone();
    let org = r.m.state.orgs.records["org"].clone();
    assert_eq!(
        org.role("alice"),
        Some(OrgRole::Member),
        "not left an admin"
    );
    let app = r.m.state.apps.records["room"].clone();
    for who in ["alice", "bob"] {
        assert!(!r.m.state.may_upgrade(&app, who), "{who} upgrades alone");
        assert!(
            !r.m.state.manages_app(&app, who, Some(&org)),
            "{who} manages alone"
        );
    }
    // Commands that carry no consent, from a node that would log them anyway.
    for cmd in [
        SystemCmd::DeleteApp {
            app_id: "room".into(),
            actor: id.clone(),
            members: Default::default(),
        },
        SystemCmd::StartRecovery {
            org: "org".into(),
            account: id.clone(),
            at: NOW,
            signature: String::new(),
            nonce: String::new(),
        },
    ] {
        assert_eq!(
            r.m.run(cmd).unwrap_err(),
            "a joint account upgrades, transfers and exports apps, nothing else"
        );
    }
    // Its members' approvals of anything else count for nothing.
    let action = Statement::new(
        "org:org",
        "__set_org_role",
        &json!({ "account": "alice", "role": "owner" }),
    );
    let both = [
        ("alice", r.approval("alice", &action)),
        ("bob", r.approval("bob", &action)),
    ];
    assert!(r.approve("alice", &action, NOW).is_err());
    let consent = Room::joint_consent(&action, &both, NOW);
    assert!(r
        .m
        .run(SystemCmd::SetOrgRole {
            org: "org".into(),
            account: "alice".into(),
            role: OrgRole::Owner,
            actor: id,
            consent,
            member: None,
        })
        .is_err());
}

#[test]
fn a_joint_account_takes_an_organization_only_when_nobody_else_holds_the_owners_powers() {
    let alone = |r: &mut Room| {
        assert!(r
            .hand_org()
            .unwrap_err()
            .to_string()
            .contains("no other way in"));
    };
    let mut r = Room::made();
    assert_eq!(r.hand_org().unwrap_err(), JOINT_NOT_ACCEPTED);
    r.accept().unwrap();
    let id = r.id.clone();
    assert!(
        r.set_role(&id, OrgRole::Admin).is_err(),
        "only as its owner"
    );

    let _ok = r.set_role("bob", OrgRole::Admin).unwrap();
    alone(&mut r);
    let _ok = r.set_role("bob", OrgRole::Member).unwrap();

    let org =
        |r: &mut Room, f: &dyn Fn(&mut Org)| f(r.m.state.orgs.records.get_mut("org").unwrap());
    org(&mut r, &|o| {
        let _prev = o.capabilities.insert("bob".into(), caps::MANAGE_PACKAGE);
    });
    alone(&mut r);
    org(&mut r, &|o| {
        o.capabilities.clear();
        o.default_capabilities |= caps::MANAGE_PACKAGE;
    });
    alone(&mut r);
    org(&mut r, &|o| {
        o.default_capabilities = caps::DEFAULT;
        o.recovery = Some(serde_json::from_value(json!({ "publicKey": "k", "setAt": 0 })).unwrap());
    });
    alone(&mut r);
    org(&mut r, &|o| o.recovery = None);
    let invite = json!({ "org": "org", "role": "admin", "expiresAt": 9, "usesLeft": 1 });
    let _prev =
        r.m.state
            .orgs
            .invites
            .insert("inv".into(), serde_json::from_value(invite).unwrap());
    alone(&mut r);
    let _gone = r.m.state.orgs.invites.remove("inv");
    r.hand_org().unwrap();
}

#[test]
fn a_joint_account_owns_no_app_where_an_admin_could_upgrade_it() {
    let mut r = Room::made();
    r.accept().unwrap();
    let mut app = r.m.state.apps.records["app"].clone();
    app.app_id = "room".into();
    app.org = "org".into();
    let _prev = r.m.state.apps.records.insert("room".into(), app);
    // Even where a record made it a member without owning the organization.
    let id = r.id.clone();
    let _prev =
        r.m.state
            .orgs
            .records
            .get_mut("org")
            .unwrap()
            .members
            .insert(id, OrgRole::Member);
    assert!(r.hand_room().unwrap_err().to_string().contains("it owns"));
}

#[test]
fn members_approve_one_action_until_it_expires() {
    let mut r = Room::owning();
    let id = r.id.clone();
    let action = to_alice();
    let waiting = |r: &Room| r.m.state.accounts.joint[&id].actions.clone();
    assert!(r.approve("carol", &action, NOW).is_err(), "not a member");
    assert!(r.approve("alice", &action, EXPIRES).is_err(), "expired");
    assert!(
        r.approve("alice", &action, NOW - 1).is_err(),
        "past the longest wait"
    );
    r.approve("alice", &action, NOW).unwrap();
    // The same action asked under another nonce is the one that waits.
    let twin = to_alice();
    assert_eq!(
        r.approve("bob", &twin, NOW).unwrap_err().kind(),
        crate::system::RejectionKind::ApprovalPending
    );
    r.approve("bob", &action, NOW).unwrap();
    let all = waiting(&r);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].approvals.len(), 2);
    let ready = json!(JointConsent {
        joint: all[0].clone(),
        at: NOW
    });
    let _ok = r.m.run(transfer("alice", &id, ready)).unwrap();
    // Done, so its members may ask for it again.
    r.approve("bob", &twin, NOW).unwrap();
    let all = waiting(&r);
    assert_eq!((all.len(), all[0].approvals.len()), (1, 1));
}

#[test]
fn a_joint_account_is_two_to_ten_people_who_each_sign_for_it() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let id = new_id();
    for (members, threshold) in [
        (&["alice"][..], 1),
        (&["alice", "bob"], 1),
        (&["alice", "bob"], 3),
        (&["bob", "carol"], 2),
        (&["alice", "nobody"], 2),
    ] {
        assert!(
            m.run(create(&mut alice, &id, members, threshold)).is_err(),
            "{members:?}"
        );
    }
    assert!(m
        .run(create(&mut alice, "short", &["alice", "bob"], 2))
        .is_err());
    let _ok = m
        .run(create(&mut alice, &id, &["alice", "bob"], 2))
        .unwrap();
    assert!(
        m.run(create(&mut alice, &new_id(), &["alice", &id], 2))
            .is_err(),
        "a joint account in another"
    );
    for _ in 1..10 {
        let _ok = m
            .run(create(&mut alice, &new_id(), &["alice", "bob"], 2))
            .unwrap();
    }
    assert!(
        m.run(create(&mut alice, &new_id(), &["alice", "bob"], 2))
            .is_err(),
        "too many"
    );
    // Accepting it is each member's own.
    let rule = m
        .state
        .accounts
        .records
        .get(&id)
        .unwrap()
        .joint
        .clone()
        .unwrap();
    let args = accept_args("Alice & Bob", &rule, None);
    let subject = format!("account:{id}");
    let signed_by_alice = consent(&mut alice, &subject, "__accept_joint_account", &args);
    let accept = SystemCmd::AcceptJointAccount {
        account: id,
        actor: "bob".into(),
        consent: signed_by_alice,
        key: None,
    };
    assert!(m.run(accept).is_err());
}

#[test]
fn a_joint_account_is_refused_where_the_operator_upgrades_apps() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    *m.state.governance = Some(all(Authority::Operator));
    let refused = m
        .run(create(&mut alice, &new_id(), &["alice", "bob"], 2))
        .unwrap_err();
    assert!(
        refused.to_string().contains("operator upgrades"),
        "{refused}"
    );
}

#[test]
fn joint_accounts_need_their_cluster_version_and_leave_older_state_as_it_was() {
    let (m, mut alice, _bob, _carol) = proven_cluster();
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(before.get("jointAccounts").is_none());
    assert!(before["accounts"]["alice"].get("joint").is_none());
    let cmd = create(&mut alice, &new_id(), &["alice", "bob"], 2);
    assert_eq!(cmd.features(), vec![Feature::JointAccounts]);
    assert!(crate::system::cluster_version::check(Some("1.0.2"), &cmd.features()).is_err());
}

#[test]
fn no_policy_or_operator_moves_an_app_of_a_joint_account() {
    use super::super::joint::JOINT_NOT_RESTORED;
    use super::super::AUTO_UPDATE_REFUSED;
    const HOLD_OVER: u64 = 1000 + 24 * 3600;
    let restore = || SystemCmd::RestoreApp {
        app_id: "inst".into(),
        replicas: vec![1],
        bundle: "b1".into(),
        compute_bundle: None,
        source: crate::types::RestoreSource {
            name: "inst.snap".into(),
            sha256: "ab".into(),
            index: 7,
        },
        proof: Value::Null,
    };
    let update = || {
        auto_upgrade(
            "1.0.1",
            "b3",
            Some(green()),
            HOLD_OVER,
            Some(taken_on(1, 7)),
        )
    };
    let fixture = |joint: bool| {
        let mut m = auto_fixture();
        automatic(&mut m, 24);
        if joint {
            let rule = JointRule {
                members: [("eve".to_owned(), true), ("pam".to_owned(), true)].into(),
                threshold: 2,
                keys: Default::default(),
            };
            let record = Account::joint("both".into(), "Eve & Pam".into(), NOW, rule);
            let _prev = m.state.accounts.records.insert("both".into(), record);
            let org = m.state.orgs.records.get_mut("cust").unwrap();
            org.members = [("both".to_owned(), OrgRole::Owner)].into();
        }
        m
    };
    let _ok = fixture(false).run(update()).unwrap();
    let _ok = fixture(false).run_unproven(restore()).unwrap();

    assert!(fixture(true)
        .state
        .auto_update_candidates(HOLD_OVER)
        .is_empty());
    assert_eq!(fixture(true).run(update()), Err(AUTO_UPDATE_REFUSED));
    let e = fixture(true).run_unproven(restore());
    assert_eq!(e, Err(JOINT_NOT_RESTORED));
}

/// Bob's key approves by its signature over the approval bob is asked for.
fn key_approval(signer: &JointSigner, id: &str, action: &Statement) -> Value {
    let args = approve_args(action, EXPIRES);
    let statement = Statement::new(&format!("account:{id}"), "__approve_joint_action", &args);
    let signature = signer.sign(&approval_message(&statement.challenge().unwrap()));
    json!({ "statement": statement, "signature": signature })
}

fn new_key(signer: &JointSigner, account: &str) -> NewJointKey {
    NewJointKey {
        public_key: signer.public_key(),
        proof: signer.sign(&proof_message(account)),
    }
}

#[test]
fn a_members_signing_key_approves_in_place_of_their_passkey() {
    for signer in [JointSigner::p256(), JointSigner::ed25519()] {
        let mut r = Room::made();
        let mut unproven = new_key(&signer, "carol");
        assert!(r.accept_with(Some(unproven.clone())).is_err(), "no proof");
        unproven.public_key = "MCowBQYDK2VwAyEA".into();
        assert!(r.accept_with(Some(unproven)).is_err(), "no key");
        r.accept_with(Some(new_key(&signer, "bob"))).unwrap();
        let other = JointSigner::ed25519();
        let swapped = r.accept_with(Some(new_key(&other, "bob"))).unwrap_err();
        assert!(swapped.to_string().contains("does not change"), "{swapped}");

        let mut app = r.m.state.apps.records["app"].clone();
        (app.app_id, app.org) = ("room".into(), "org".into());
        let _prev = r.m.state.apps.records.insert("room".into(), app);
        r.hand_org().unwrap();
        r.hand_room().unwrap();

        let id = r.id.clone();
        let action = to_alice();
        let a = r.approval("alice", &action);
        let elsewhere = key_approval(&signer, "another", &action);
        let mut altered = key_approval(&signer, &id, &action);
        altered["statement"]["args"] = json!("{}");
        for (what, b) in [
            ("bob's passkey", r.approval("bob", &action)),
            ("another key", key_approval(&other, &id, &action)),
            ("another joint account", elsewhere),
            ("another statement", altered),
            ("alice's passkey", a.clone()),
        ] {
            let ready = Room::joint_consent(&action, &[("alice", a.clone()), ("bob", b)], NOW);
            assert!(r.m.run(transfer("alice", &id, ready)).is_err(), "{what}");
        }
        let b = key_approval(&signer, &id, &action);
        let approve = |consent: Value| SystemCmd::ApproveJointAction {
            account: id.clone(),
            action: action.clone(),
            expires_at: EXPIRES,
            actor: "bob".into(),
            at: NOW,
            consent,
        };
        let passkey = r.approval("bob", &action);
        assert!(r.m.run(approve(passkey)).is_err(), "the passkey instead");
        let _ok = r.m.run(approve(b.clone())).unwrap();
        let ready = Room::joint_consent(&action, &[("alice", a), ("bob", b)], NOW);
        let _ok = r.m.run(transfer("alice", &id, ready)).unwrap();
    }
}

fn export(to: &str, reference: Option<&str>, actor: &str, consent: Value) -> SystemCmd {
    SystemCmd::SpendJointExport {
        app_id: "room".into(),
        to: to.into(),
        reference: reference.map(Into::into),
        actor: actor.into(),
        consent,
    }
}

#[test]
fn an_export_goes_once_to_the_member_its_approvals_name() {
    let mut r = Room::owning();
    let id = r.id.clone();
    let ready = |r: &mut Room, to: &str, file: Option<&str>, method: &str| {
        let action = Statement::new("room", method, &export_args(to, file));
        let both = [
            ("alice", r.approval("alice", &action)),
            ("bob", r.approval("bob", &action)),
        ];
        Room::joint_consent(&action, &both, NOW)
    };
    let whole = ready(&mut r, "bob", None, "__export");
    let file = ready(&mut r, "bob", Some("f1"), "__export_ref");
    for (what, cmd) in [
        ("to alice", export("alice", None, &id, whole.clone())),
        ("one file", export("bob", Some("f1"), &id, whole.clone())),
        ("the whole app", export("bob", None, &id, file.clone())),
        ("another file", export("bob", Some("f2"), &id, file.clone())),
        ("as alice", export("bob", None, "alice", whole.clone())),
    ] {
        assert!(r.m.run(cmd).is_err(), "{what}");
    }
    let own = consent(
        &mut r.alice,
        "room",
        "__export",
        &export_args("alice", None),
    );
    assert!(r.m.run(export("alice", None, "alice", own)).is_err());
    let out = ready(&mut r, "carol", None, "__export");
    let refused = r.m.run(export("carol", None, &id, out)).unwrap_err();
    assert!(refused.to_string().contains("one of its members"));
    for cmd in [
        export("bob", None, &id, whole),
        export("bob", Some("f1"), &id, file),
    ] {
        let _ok = r.m.run(cmd.clone()).unwrap();
        assert_eq!(r.m.run(cmd).unwrap_err(), "that consent was used already");
    }
    let foreign = ready(&mut r, "bob", None, "__export");
    r.m.state.apps.records.get_mut("room").unwrap().owner = "alice".into();
    let _prev =
        r.m.state
            .orgs
            .records
            .get_mut("org")
            .unwrap()
            .members
            .remove(&id);
    assert!(
        r.m.run(export("bob", None, &id, foreign)).is_err(),
        "not its app"
    );
}

#[test]
fn exports_and_signing_keys_wait_for_every_node_to_know_them() {
    let mut r = Room::owning();
    let action = Statement::new("room", "__export", &export_args("bob", None));
    let approve = SystemCmd::ApproveJointAction {
        account: r.id.clone(),
        action: action.clone(),
        expires_at: EXPIRES,
        actor: "alice".into(),
        at: NOW,
        consent: r.approval("alice", &action),
    };
    let mut keyed = create(&mut r.alice, &new_id(), &["alice", "bob"], 2);
    if let SystemCmd::CreateJointAccount { key, .. } = &mut keyed {
        *key = Some(new_key(&JointSigner::ed25519(), "alice"));
    }
    assert!(approve.features().contains(&Feature::JointExports));
    assert!(keyed.features().contains(&Feature::JointKeys));
    let spend = export("bob", None, "x", Value::Null);
    assert_eq!(spend.features(), vec![Feature::JointExports]);
}
