//! Joint accounts: what one may do, and that nothing but its members' approvals does it
//! ([Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)).

use super::*;
use crate::proof::Statement;
use crate::system::cluster_version::Feature;
use crate::system::joint::{
    accept_args, approve_args, create_args, export_args, role_args, withdraw_args,
    JOINT_ACTION_TTL_SECS, JOINT_NOT_ACCEPTED,
};
use crate::system::{FoundedAgain, PendingTransfer, JOINT_ACCOUNTS_OFF};
use crate::types::{caps, Account, AccountId, JointAction, JointConsent, JointRule, Org};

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

fn create(pk: &mut Soft, members: &[&str], threshold: u32) -> (AccountId, SystemCmd) {
    let salt = calimero_identity::b64url(&calimero_identity::random::<32>());
    let id = rule(members, threshold, &salt).id();
    let members = args_of(members);
    let args = create_args(&salt, "Alice & Bob", &members, threshold);
    let cmd = SystemCmd::CreateJointAccount {
        account: id.clone(),
        salt,
        name: "Alice & Bob".into(),
        members,
        threshold,
        actor: "alice".into(),
        at: NOW,
        consent: consent(pk, "account:alice", "__create_joint_account", &args),
    };
    (id, cmd)
}

/// The rule of a joint account of `members`, each of whom accepted.
fn rule(members: &[&str], threshold: u32, salt: &str) -> JointRule {
    JointRule {
        members: members.iter().map(|m| ((*m).to_owned(), true)).collect(),
        threshold,
        salt: salt.into(),
    }
}

/// The operator's signed `SetJointAccounts`.
fn set_allowed(allowed: bool) -> SystemCmd {
    let args = json!({ "allowed": allowed });
    SystemCmd::SetJointAccounts {
        allowed,
        proof: signed("cluster", "__set_joint_accounts", &args),
    }
}

/// [`proven_cluster`] with joint accounts turned on.
fn allowing_cluster() -> (SystemMachine, Soft, Soft, Soft) {
    let (mut m, alice, bob, carol) = proven_cluster();
    let _ok = m.run(set_allowed(true)).unwrap();
    (m, alice, bob, carol)
}

impl Room {
    /// The joint account made by alice, not yet accepted by bob.
    fn made() -> Self {
        let (mut m, mut alice, bob, carol) = allowing_cluster();
        let (id, cmd) = create(&mut alice, &["alice", "bob"], 2);
        let _ok = m.run(cmd).unwrap();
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

    fn moved_to_its_tenant(&mut self) {
        self.m.role = crate::system::shard::ShardId::Tenant("org".into());
        self.m.state.own_org = Some("org".into());
        self.m.every_shard = crate::system::EveryShard(false);
    }

    fn accept(&mut self) -> Result<Value, Rejection> {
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
        let args = accept_args("Alice & Bob", &rule);
        self.m.run(SystemCmd::AcceptJointAccount {
            account: self.id.clone(),
            actor: "bob".into(),
            consent: consent(&mut self.bob, &subject, "__accept_joint_account", &args),
        })
    }

    fn set_role(&mut self, account: &str, role: OrgRole) -> Result<Value, Rejection> {
        let args = role_args(account, role, account == self.id);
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

    fn withdraw(&mut self, who: &str, action: &Statement) -> Result<Value, Rejection> {
        let subject = format!("account:{}", self.id);
        let args = withdraw_args(action);
        let method = "__withdraw_joint_approval";
        let consent = consent(self.passkey(who), &subject, method, &args);
        self.m.run(SystemCmd::WithdrawJointApproval {
            account: self.id.clone(),
            action: action.clone(),
            actor: who.into(),
            consent,
        })
    }

    fn passkey(&mut self, who: &str) -> &mut Soft {
        match who {
            "alice" => &mut self.alice,
            "bob" => &mut self.bob,
            _ => &mut self.carol,
        }
    }

    fn approval(&mut self, who: &str, action: &Statement) -> Value {
        let subject = format!("account:{}", self.id);
        let args = approve_args(action, EXPIRES);
        consent(self.passkey(who), &subject, "__approve_joint_action", &args)
    }

    /// The consent the joint account acts with, over `action` with these approvals.
    fn joint_consent(action: &Statement, approvals: &[(&str, Value)], at: u64) -> Value {
        let joint = JointAction {
            proposed_by: approvals[0].0.to_owned(),
            settled: false,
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
        SystemCmd::DeleteTeam {
            org: "org".into(),
            team: "t".into(),
            actor: id.clone(),
            consent: Value::Null,
            keep_apps: false,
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
    let names = |r: &mut Room, what: &str| {
        let refused = r.hand_org().unwrap_err().to_string();
        assert!(refused.contains(what), "{what}: {refused}");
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
    // Whoever holds an invite can still add people once its maker is a plain member.
    for role in ["admin", "member"] {
        let invite = json!({ "org": "org", "role": role, "expiresAt": 9, "usesLeft": 1 });
        let invite = serde_json::from_value(invite).unwrap();
        let _prev = r.m.state.orgs.invites.insert("inv".into(), invite);
        names(&mut r, "its pending invites");
        let _gone = r.m.state.orgs.invites.remove("inv");
    }

    let team = |r: &mut Room, f: &dyn Fn(&mut crate::types::Team)| {
        let org = r.m.state.orgs.records.get_mut("org").unwrap();
        f(org.teams.get_mut("t").unwrap());
    };
    for who in ["alice", "bob"] {
        team(&mut r, &|t| {
            let _prev = t.members.insert(who.into(), true);
        });
        names(&mut r, "the leads of its teams (team t)");
        team(&mut r, &|t| t.members.clear());
    }
    team(&mut r, &|t| {
        t.join = crate::types::TeamJoin::Everyone;
        let _new = t.read_only.insert("bob".into());
    });
    names(&mut r, "the read-only members of its open teams");
    team(&mut r, &|t| {
        t.join = crate::types::TeamJoin::Invite;
        t.read_only.clear();
    });
    for (bit, name) in [
        (caps::MANAGE_PACKAGE, "MANAGE_PACKAGE"),
        (caps::MANAGE_MEMBERS, "MANAGE_MEMBERS"),
        (caps::INVITE_MEMBERS, "INVITE_MEMBERS"),
        (caps::MANAGE_VISIBILITY, "MANAGE_VISIBILITY"),
        (caps::CREATE_TEAM, "CREATE_TEAM"),
        (caps::CREATE_CHILD_TEAM, "CREATE_CHILD_TEAM"),
        (caps::DELETE_TEAM, "DELETE_TEAM"),
    ] {
        org(&mut r, &|o| {
            let _prev = o.capabilities.insert("bob".into(), bit);
        });
        names(&mut r, name);
        org(&mut r, &|o| {
            o.capabilities.clear();
            o.default_capabilities = caps::DEFAULT | bit;
        });
        names(&mut r, name);
        org(&mut r, &|o| o.default_capabilities = caps::DEFAULT);
        team(&mut r, &|t| {
            let _prev = t.capabilities.insert("bob".into(), bit);
        });
        names(&mut r, name);
        team(&mut r, &|t| {
            t.capabilities.clear();
            t.default_capabilities = Some(bit);
        });
        names(&mut r, name);
        team(&mut r, &|t| t.default_capabilities = None);
    }
    r.hand_org().unwrap();
}

#[test]
fn nobody_alone_changes_who_reaches_an_app_after_the_handover() {
    use crate::types::{Access, Grant, TeamJoin};
    let mut r = Room::made();
    r.accept().unwrap();
    let id = r.id.clone();
    let run = |r: &mut Room, cmd| r.m.run_unproven(cmd);
    let row = |who: &str, account: &str, lead: bool, capabilities| SystemCmd::SetTeamMember {
        org: "org".into(),
        team: "b".into(),
        account: account.into(),
        lead,
        role: None,
        capabilities,
        actor: who.into(),
        consent: Value::Null,
    };
    let add_team = |who: &str, id: &str, parent: Option<&str>, join| SystemCmd::CreateTeam {
        org: "org".into(),
        team_id: id.into(),
        name: id.into(),
        parent: parent.map(Into::into),
        join,
        actor: who.into(),
    };
    let invite = |who: &str, key: &str, teams: Value| SystemCmd::CreateInvite {
        invite_key: key.into(),
        invite: serde_json::from_value(json!({
            "org": "org", "role": "member", "teams": teams, "expiresAt": 9, "usesLeft": 1
        }))
        .unwrap(),
        actor: who.into(),
        consent: Value::Null,
    };
    account_in_org(&mut r, "carol");
    account_in_org(&mut r, "dave");
    let mut app = r.m.state.apps.records["app"].clone();
    app.app_id = "room".into();
    app.org = "org".into();
    app.access = Access(vec![Grant::Team { team: "b".into() }]);
    let _prev = r.m.state.apps.records.insert("room".into(), app);

    // The owner sets the team up, then gives up leading it.
    let _ok = run(&mut r, add_team("alice", "b", None, TeamJoin::Invite)).unwrap();
    let _ok = run(&mut r, row("alice", "bob", false, Some(0))).unwrap();
    assert!(r.hand_org().is_err(), "she leads the team");
    let _ok = run(&mut r, row("alice", "alice", false, Some(0))).unwrap();
    let _ok = run(&mut r, row("alice", "carol", false, Some(0))).unwrap();
    r.hand_org().unwrap();
    r.hand_room().unwrap();
    assert_eq!(r.m.state.apps.records["room"].owner, id);

    let grants: Access = serde_json::from_value(json!([
        { "kind": "team", "team": "b" }, { "kind": "account", "account": "dave" }
    ]))
    .unwrap();
    let reach = |r: &Room| {
        let org = json!(r.m.state.orgs.records["org"]);
        (org, json!(r.m.state.apps.records["room"].access))
    };
    let before = reach(&r);
    // The former owner, a member of the team, one outside it.
    for who in ["alice", "bob", "dave"] {
        for cmd in [
            row(who, "dave", false, None),
            row(who, who, true, None),
            add_team(who, "c", None, TeamJoin::Everyone),
            add_team(who, "c", Some("b"), TeamJoin::Everyone),
            invite(who, "i1", json!([])),
            invite(who, "i2", json!(["b"])),
            SystemCmd::SetAccess {
                app_id: "room".into(),
                access: grants.clone(),
                actor: who.into(),
                org: None,
            },
            SystemCmd::UpdateTeam {
                org: "org".into(),
                team: "b".into(),
                name: None,
                join: Some(TeamJoin::Everyone),
                parent: None,
                metadata: None,
                actor: who.into(),
            },
            SystemCmd::DeleteTeam {
                org: "org".into(),
                team: "b".into(),
                actor: who.into(),
                consent: Value::Null,
                keep_apps: false,
            },
            SystemCmd::SetCapabilities {
                org: "org".into(),
                team: Some("b".into()),
                account: who.into(),
                capabilities: caps::MANAGE_PACKAGE,
                actor: who.into(),
                consent: Value::Null,
            },
            SystemCmd::SetDefaultCapabilities {
                org: "org".into(),
                team: None,
                capabilities: caps::MANAGE_MEMBERS,
                actor: who.into(),
                consent: Value::Null,
            },
            SystemCmd::SetAllApps {
                org: "org".into(),
                account: who.into(),
                all_apps: true,
                actor: who.into(),
                consent: Value::Null,
            },
        ] {
            let what = format!("{who}: {cmd:?}");
            assert!(run(&mut r, cmd).is_err(), "{what}");
        }
    }
    assert_eq!(before, reach(&r));
}

#[test]
fn an_app_goes_to_a_joint_account_only_with_a_list_nobody_else_keeps() {
    use crate::types::{Access, Grant, LinkGrant};
    let mut r = Room::owning();
    let id = r.id.clone();
    let room = |r: &mut Room, f: &dyn Fn(&mut crate::types::AppRecord)| {
        f(r.m.state.apps.records.get_mut("room").unwrap());
    };
    room(&mut r, &|a| a.owner = "alice".into());
    let closed = r.m.state.apps.records["room"].access.clone();
    let link = json!({ "app": "room", "ratePerMinute": 1 });
    let link = LinkGrant::of("k", serde_json::from_value(link).unwrap());
    for open in [closed.with_link(link), Access(vec![Grant::Anyone])] {
        room(&mut r, &|a| a.access = open.clone());
        let refused = r.hand_room().unwrap_err();
        assert!(refused.to_string().contains("strangers"), "{refused}");
    }
    room(&mut r, &|a| a.access = closed.clone());

    // Part of alice's `suite`, whose guests are its own.
    let mut suite = r.m.state.apps.records["room"].clone();
    suite.app_id = "suite".into();
    let _prev = suite.links.insert("room".into(), "room".into());
    let _prev = r.m.state.apps.records.insert("suite".into(), suite);
    let refused = r.hand_room().unwrap_err();
    assert!(refused.to_string().contains("part of"), "{refused}");
    r.m.state.apps.records.get_mut("suite").unwrap().owner = id.clone();

    let epoch = r.m.state.apps.records["room"].egress_epoch;
    r.hand_room().unwrap();
    let app = &r.m.state.apps.records["room"];
    assert_eq!(app.owner, id);
    assert!(app.egress_epoch > epoch, "public file links go off");
}

/// `who`, an account of the cluster, made a plain member of `org`.
fn account_in_org(r: &mut Room, who: &str) {
    if !r.m.state.accounts.records.contains_key(who) {
        let _ok = r.m.run_unproven(account(who)).unwrap();
    }
    let org = r.m.state.orgs.records.get_mut("org").unwrap();
    let _prev = org.members.insert(who.into(), OrgRole::Member);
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
    // Done, so its members may ask for it again, from the start.
    r.approve("bob", &twin, NOW).unwrap();
    let all = waiting(&r);
    assert_eq!((all.len(), all[1].approvals.len()), (2, 1));
}

#[test]
fn a_joint_account_is_two_to_ten_people_who_each_sign_for_it() {
    let (mut m, mut alice, _bob, _carol) = allowing_cluster();
    for (members, threshold) in [
        (&["alice"][..], 1),
        (&["alice", "bob"], 1),
        (&["alice", "bob"], 3),
        (&["bob", "carol"], 2),
        (&["alice", "nobody"], 2),
    ] {
        assert!(
            m.run(create(&mut alice, members, threshold).1).is_err(),
            "{members:?}"
        );
    }
    // Its id is made from its rule.
    let (id, cmd) = create(&mut alice, &["alice", "bob"], 2);
    let mut other = cmd.clone();
    if let SystemCmd::CreateJointAccount { account, .. } = &mut other {
        *account = create(&mut alice, &["alice", "bob"], 2).0;
    }
    assert!(m.run(other).is_err());
    let _ok = m.run(cmd).unwrap();
    assert!(
        m.run(create(&mut alice, &["alice", &id], 2).1).is_err(),
        "a joint account in another"
    );
    for _ in 1..10 {
        let _ok = m.run(create(&mut alice, &["alice", "bob"], 2).1).unwrap();
    }
    assert!(
        m.run(create(&mut alice, &["alice", "bob"], 2).1).is_err(),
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
    let args = accept_args("Alice & Bob", &rule);
    let subject = format!("account:{id}");
    let signed_by_alice = consent(&mut alice, &subject, "__accept_joint_account", &args);
    let accept = SystemCmd::AcceptJointAccount {
        account: id,
        actor: "bob".into(),
        consent: signed_by_alice,
    };
    assert!(m.run(accept).is_err());
}

#[test]
fn a_joint_account_is_refused_where_the_operator_upgrades_apps() {
    let (mut m, mut alice, _bob, _carol) = allowing_cluster();
    *m.state.governance = Some(all(Authority::Operator));
    let refused = m
        .run(create(&mut alice, &["alice", "bob"], 2).1)
        .unwrap_err();
    assert!(
        refused.to_string().contains("operator upgrades"),
        "{refused}"
    );
}

/// No session of a joint account moves into a session group, nor beside another account's: nobody
/// signs in as one.
#[test]
fn no_session_of_a_joint_account_moves() {
    let mut r = Room::made();
    let joint = r.id.as_str();
    for (accounts, refused) in [
        (vec!["alice"], false),
        (vec![joint], true),
        (vec!["alice", joint], true),
    ] {
        let session = accounts.concat();
        let tokens = accounts.iter().map(|account| {
            let (_token, hash, record) = refresh_token(account, "pk", &session);
            (hash, record)
        });
        let tokens = tokens.collect();
        let moved = r.m.run(SystemCmd::MoveSession { session, tokens });
        assert_eq!(moved.is_err(), refused, "{accounts:?}");
    }
}

#[test]
fn joint_accounts_need_their_cluster_version_and_leave_older_state_as_it_was() {
    let (m, mut alice, _bob, _carol) = proven_cluster();
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(before.get("jointAccounts").is_none());
    assert!(before.get("jointAccountsAllowed").is_none());
    assert!(before["accounts"]["alice"].get("joint").is_none());
    let cmd = create(&mut alice, &["alice", "bob"], 2).1;
    assert_eq!(cmd.features(), vec![Feature::JointAccounts]);
    assert_eq!(set_allowed(true).features(), vec![Feature::JointAccounts]);
    assert!(crate::system::cluster_version::check(Some("1.0.2"), &cmd.features()).is_err());
}

#[test]
fn no_policy_or_operator_moves_an_app_of_a_joint_account() {
    use super::super::joint::JOINT_NOT_RESTORED;
    use super::super::AUTO_UPDATE_REFUSED;
    const HOLD_OVER: u64 = 1000 + 24 * 3600;
    let restore = || SystemCmd::RestoreApp {
        left: None,
        app_id: "inst".into(),
        replicas: vec![1],
        bundle: "b1".into(),
        compute_bundle: None,
        source: crate::types::RestoreSource {
            name: "inst.snap".into(),
            sha256: "ab".into(),
            index: 7,
        },
        use_backup_secrets: false,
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
            let rule = rule(&["eve", "pam"], 2, "");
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

/// An app whose organization a joint account owns, or an ordinary one, on a cluster at `version`.
fn app_at(version: &str, joint: bool) -> SystemMachine {
    let mut m = auto_fixture();
    *m.state.cluster_version = Some(version.into());
    let record = Account::joint(
        "both".into(),
        "Eve & Pam".into(),
        NOW,
        rule(&["eve", "pam"], 2, ""),
    );
    let _prev = m.state.accounts.records.insert("both".into(), record);
    let org = m.state.orgs.records.get("cust").unwrap().clone();
    let mut jointly = org;
    jointly.org_id = "jointly".into();
    jointly.members = [("both".to_owned(), OrgRole::Owner)].into();
    let _prev = m.state.orgs.records.insert("jointly".into(), jointly);
    if joint {
        put_in(&mut m, "jointly");
    }
    m
}

fn put_in(m: &mut SystemMachine, org: &str) {
    m.state.apps.records.get_mut("inst").unwrap().org = org.into();
}

/// The operator alone restores `inst` from the backup `name`: the group it fills.
fn restore_from(m: &mut SystemMachine, name: &str) -> Result<u64, Rejection> {
    let restore = SystemCmd::RestoreApp {
        left: None,
        app_id: "inst".into(),
        replicas: vec![1],
        bundle: "b1".into(),
        compute_bundle: None,
        source: crate::types::RestoreSource {
            name: name.into(),
            sha256: format!("of {name}"),
            index: 7,
        },
        use_backup_secrets: false,
        proof: Value::Null,
    };
    let out = m.run_unproven(restore)?;
    Ok(out["group"].as_u64().unwrap())
}

fn end_restore(m: &mut SystemMachine, group: u64) {
    let end = SystemCmd::FinishRestore {
        app_id: "inst".into(),
        group,
        secrets_confirmed: false,
    };
    let _ok = m.run(end).unwrap();
}

fn found_again(m: &mut SystemMachine) {
    let nodes: Vec<_> = m.state.replica_nodes().cloned().collect();
    let founded = FoundedAgain {
        at: 1,
        backup_at: 1,
    };
    super::super::refound(&mut m.state, &nodes, 1, "second".into(), founded);
}

const RESTORES: &str = Feature::JointRestores.since();
/// The newest version without them.
const NO_RESTORES: &str = Feature::OperatorStatements.since();

#[test]
fn the_operator_restores_a_joint_accounts_app_only_while_a_founding_left_it_without_its_data() {
    use super::super::joint::JOINT_NOT_RESTORED;
    let mut m = app_at(RESTORES, true);
    assert_eq!(restore_from(&mut m, "a"), Err(JOINT_NOT_RESTORED), "living");
    found_again(&mut m);
    // Not done, it may start over, from another backup too: its people had nothing of it yet.
    let first = restore_from(&mut m, "a").unwrap();
    let again = restore_from(&mut m, "b").unwrap();
    assert!(again > first);
    let last = restore_from(&mut m, "b").unwrap();
    end_restore(&mut m, last);
    for name in ["a", "b"] {
        let e = restore_from(&mut m, name);
        assert_eq!(e, Err(JOINT_NOT_RESTORED), "{name}: it lives again");
    }
    found_again(&mut m);
    let _ok = restore_from(&mut m, "c").unwrap();
}

#[test]
fn below_its_version_the_operator_restores_no_app_of_a_joint_account() {
    use super::super::joint::JOINT_NOT_RESTORED;
    let mut m = app_at(NO_RESTORES, true);
    found_again(&mut m);
    assert_eq!(restore_from(&mut m, "a"), Err(JOINT_NOT_RESTORED));
    let mut ordinary = app_at(NO_RESTORES, false);
    found_again(&mut ordinary);
    let _ok = restore_from(&mut ordinary, "a").unwrap();
    let record = serde_json::to_value(&ordinary.state.apps.records["inst"]).unwrap();
    assert!(record.get("unrestored").is_none(), "as before: {record}");
    *m.state.cluster_version = Some(RESTORES.into());
    let _ok = restore_from(&mut m, "a").unwrap();
}

/// What counts is who owns the organization the app is in as the restore applies, and whether the
/// app ran since the founding, wherever it was then.
#[test]
fn an_app_moved_into_or_out_of_a_joint_accounts_organization_is_restored_by_where_it_is() {
    use super::super::joint::JOINT_NOT_RESTORED;
    let mut living = app_at(RESTORES, false);
    put_in(&mut living, "jointly");
    assert_eq!(restore_from(&mut living, "a"), Err(JOINT_NOT_RESTORED));
    put_in(&mut living, "cust");
    let _filling = restore_from(&mut living, "a").unwrap();
    put_in(&mut living, "jointly");
    let e = restore_from(&mut living, "b");
    assert_eq!(e, Err(JOINT_NOT_RESTORED), "that restore took living data");

    let mut waiting = app_at(RESTORES, false);
    found_again(&mut waiting);
    put_in(&mut waiting, "jointly");
    let _ok = restore_from(&mut waiting, "a").unwrap();
    let mut filling = app_at(RESTORES, false);
    found_again(&mut filling);
    let _filling = restore_from(&mut filling, "a").unwrap();
    put_in(&mut filling, "jointly");
    let last = restore_from(&mut filling, "a").unwrap();
    end_restore(&mut filling, last);
    assert_eq!(restore_from(&mut filling, "a"), Err(JOINT_NOT_RESTORED));
    put_in(&mut filling, "cust");
    let _ok = restore_from(&mut filling, "a").unwrap();
}

/// The wait for a backup ends with the operator's restore alone: no node ends one that never began.
#[test]
fn a_restore_that_never_began_is_not_ended() {
    use super::super::apps::NO_RESTORE_UNDER_WAY;
    let end = |m: &SystemMachine| SystemCmd::FinishRestore {
        app_id: "inst".into(),
        group: m.state.apps.records["inst"].group,
        secrets_confirmed: false,
    };
    for joint in [true, false] {
        let mut m = app_at(RESTORES, joint);
        found_again(&mut m);
        assert_eq!(m.run(end(&m)), Err(NO_RESTORE_UNDER_WAY));
        let group = restore_from(&mut m, "a").unwrap();
        end_restore(&mut m, group);
    }
    let mut before = app_at(NO_RESTORES, false);
    found_again(&mut before);
    let _as_before = before.run(end(&before)).unwrap();
}

#[test]
fn the_log_takes_a_proven_state_alone_for_a_joint_accounts_app() {
    use super::super::joint::JOINT_NOT_PROVEN;
    let unproven = "7.2.x-unproven.snap";
    let mut m = app_at(RESTORES, true);
    found_again(&mut m);
    assert_eq!(restore_from(&mut m, unproven), Err(JOINT_NOT_PROVEN));
    let _ok = restore_from(&mut m, "7.2.x.snap").unwrap();
    let mut ordinary = app_at(RESTORES, false);
    found_again(&mut ordinary);
    let _ok = restore_from(&mut ordinary, unproven).unwrap();
}

/// `CreateApp` carries a whole record: what a founding leaves is not the caller's to say.
#[test]
fn a_new_app_is_never_marked_unrestored() {
    let mut m = lineage_fixture();
    let mut create = instance("made", "alice", "b-1.1.0", None);
    if let SystemCmd::CreateApp { app, .. } = &mut create {
        app.org = "org".into();
        app.release = Some(PackageRef {
            package: "p".into(),
            version: "1.1.0".into(),
            service: None,
            compute: false,
        });
        app.unrestored = true;
    }
    let _ok = m.run_unproven(create).unwrap();
    assert!(!m.state.apps.records["made"].unrestored);
}

/// An undo goes back from living data, so the restore it sets under way is not a founding's.
#[test]
fn an_undo_leaves_no_app_marked_unrestored() {
    use super::super::joint::JOINT_NOT_RESTORED;
    for marked in [false, true] {
        let mut m = app_at(RESTORES, false);
        m.state.apps.records.get_mut("inst").unwrap().unrestored = marked;
        let mut up = classified_upgrade("cora", "1.0.1", Some(green()), 50);
        if let SystemCmd::UpgradeApp {
            bundle,
            restore_point,
            ..
        } = &mut up
        {
            *bundle = "b3".into();
            *restore_point = Some(taken_on(2, 7));
        }
        let _ok = m.run_unproven(up).unwrap();
        let undo = SystemCmd::UndoUpgrade {
            left: std::collections::BTreeMap::new(),
            use_backup_secrets: false,
            app_id: "inst".into(),
            apps: serde_json::from_value(json!({ "inst": [2, 1] })).unwrap(),
            actor: "cora".into(),
            at: 60,
            consent: Value::Null,
            standing: None,
        };
        let _ok = m.run_unproven(undo).unwrap();
        put_in(&mut m, "jointly");
        let e = restore_from(&mut m, "a");
        assert_eq!(e, Err(JOINT_NOT_RESTORED), "marked before: {marked}");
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
fn exports_wait_for_every_node_to_know_them() {
    let spend = export("bob", None, "x", Value::Null);
    assert_eq!(spend.features(), vec![Feature::JointAccounts]);
}

/// `room{n}` made like `room`, and the approval of its transfer to alice.
fn another_room(r: &mut Room, n: usize) -> (String, Statement) {
    let app_id = format!("room{n}");
    let mut app = r.m.state.apps.records["room"].clone();
    app.app_id.clone_from(&app_id);
    let _prev = r.m.state.apps.records.insert(app_id.clone(), app);
    let action = Statement::new(&app_id, "__transfer", &json!({ "to": "alice" }));
    (app_id, action)
}

/// The action of `r` waiting or done that states `action`.
fn listed(r: &Room, action: &Statement) -> Option<JointAction> {
    let book = &r.m.state.accounts.joint[&r.id];
    book.actions
        .iter()
        .find(|a| a.statement == *action)
        .cloned()
}

#[test]
fn finished_actions_leave_room_for_new_ones() {
    let mut r = Room::owning();
    let id = r.id.clone();
    for n in 0..25 {
        let (app_id, action) = another_room(&mut r, n);
        r.approve("alice", &action, NOW).unwrap();
        r.approve("bob", &action, NOW).unwrap();
        let joint = listed(&r, &action).unwrap();
        let mut cmd = transfer("alice", &id, json!(JointConsent { joint, at: NOW }));
        if let SystemCmd::TransferApp { app_id: a, .. } = &mut cmd {
            a.clone_from(&app_id);
        }
        let _ok = r.m.run(cmd).unwrap();
        assert_eq!(r.m.state.apps.records[&app_id].owner, "alice");
    }
    assert!(r.m.state.accounts.joint[&id].actions.len() <= 20);
}

#[test]
fn no_member_fills_the_list_of_a_joint_account() {
    let mut r = Room::owning();
    let id = r.id.clone();
    let mut proposed = Vec::new();
    let mut refused = None;
    while refused.is_none() && proposed.len() <= 20 {
        let (_, action) = another_room(&mut r, proposed.len());
        match r.approve("alice", &action, NOW) {
            Ok(_) => proposed.push(action),
            Err(e) => refused = Some(e),
        }
    }
    let full = refused.expect("a share of the list");
    assert_eq!(full.kind(), crate::system::RejectionKind::QuotaExceeded);
    assert_eq!(proposed.len(), 10, "her share of 20 between two members");
    r.approve("bob", &to_alice(), NOW).unwrap();

    // Nor by approving in full and taking it back: what she no longer asks for makes room.
    for action in &proposed {
        r.approve("bob", action, NOW).unwrap();
    }
    for n in 100..109 {
        let (_, action) = another_room(&mut r, n);
        r.approve("alice", &action, NOW).unwrap();
        r.approve("bob", &action, NOW).unwrap();
        proposed.push(action);
    }
    for action in &proposed {
        r.withdraw("alice", action).unwrap();
    }
    for n in 200..209 {
        for who in ["alice", "bob"] {
            let (_, action) = another_room(&mut r, n);
            let action = Statement::new(&action.subject, "__transfer", &json!({ "to": who }));
            r.approve(who, &action, NOW).unwrap();
        }
    }
    assert!(r.m.state.accounts.joint[&id].actions.len() <= 20);
}

#[test]
fn a_member_takes_back_their_own_approval_only() {
    let mut r = Room::owning();
    let action = to_alice();
    r.approve("alice", &action, NOW).unwrap();
    assert!(r.withdraw("bob", &action).is_err(), "gave none");
    assert!(r.withdraw("carol", &action).is_err(), "not a member");
    let id = r.id.clone();
    let args = withdraw_args(&action);
    let subject = format!("account:{id}");
    let hers = consent(&mut r.bob, &subject, "__withdraw_joint_approval", &args);
    let forged = r.m.run(SystemCmd::WithdrawJointApproval {
        account: id,
        action: action.clone(),
        actor: "alice".into(),
        consent: hers,
    });
    assert!(forged.is_err(), "bob signs for alice");

    r.approve("bob", &action, NOW).unwrap();
    r.withdraw("alice", &action).unwrap();
    let left = listed(&r, &action).unwrap();
    assert_eq!(left.approvals.keys().collect::<Vec<_>>(), ["bob"]);
    r.withdraw("bob", &action).unwrap();
    assert!(listed(&r, &action).is_none(), "nobody asks for it");
    r.approve("alice", &action, NOW).unwrap();
}

#[test]
fn a_joint_account_is_asked_only_about_apps_it_manages() {
    let mut r = Room::owning();
    for app in ["no-such-app", "app"] {
        let action = Statement::new(app, "__transfer", &json!({ "to": "alice" }));
        let refused = r.approve("alice", &action, NOW).unwrap_err();
        assert!(refused.to_string().contains("its own apps"), "{refused}");
    }
}

#[test]
fn an_approval_is_no_larger_than_a_passkeys() {
    let mut r = Room::owning();
    let action = to_alice();
    r.alice
        .set_frame(Some(false), Some(&"x".repeat(3 * 1024 * 1024)));
    let refused = r.approve("alice", &action, NOW).unwrap_err();
    assert!(refused.to_string().contains("too large"), "{refused}");
    r.alice.set_frame(Some(false), None);
    r.approve("alice", &action, NOW).unwrap();

    // The longest action still fits, its quotes escaped once more in what each member signs.
    let longest = json!({ "to": "\"".repeat(8 * 1024 - 10) });
    let action = Statement::new("room", "__transfer", &longest);
    r.approve("alice", &action, NOW).unwrap();
}

#[test]
fn the_members_of_a_joint_account_are_each_others_second_approver() {
    use crate::types::{AutoApply, UpgradePolicy};
    let mut m = auto_fixture();
    let policy = SystemCmd::SetUpgradePolicy {
        org: "cust".into(),
        app: None,
        policy: Some(UpgradePolicy {
            auto_apply: AutoApply::Never,
            hold_hours: 24,
            second_approver: true,
        }),
        actor: "eve".into(),
        consent: Value::Null,
        standing: None,
    };
    let _ok = m.run_unproven(policy).unwrap();
    let upgrade = |actor: &str, m: &mut SystemMachine| {
        let mut cmd = upgrade_to("inst", actor, "b2", Some(("p", "1.1.0")));
        if let SystemCmd::UpgradeApp { at, .. } = &mut cmd {
            *at = 1000 + 24 * 3600;
        }
        m.run_unproven(cmd)
    };
    assert_eq!(upgrade("eve", &mut m), Err(SECOND_APPROVAL_REQUIRED));

    let rule = rule(&["eve", "pam"], 2, "");
    let record = Account::joint("both".into(), "Eve & Pam".into(), NOW, rule);
    let _prev = m.state.accounts.records.insert("both".into(), record);
    let org = m.state.orgs.records.get_mut("cust").unwrap();
    let _prev = org.members.insert("both".into(), OrgRole::Owner);
    assert_eq!(
        upgrade("eve", &mut m),
        Err(SECOND_APPROVAL_REQUIRED),
        "an ordinary account beside it"
    );
    let _ok = upgrade("both", &mut m).unwrap();
}

#[test]
fn the_handover_forgets_the_organizations_backup_key() {
    use crate::system::tenant_sync::{apply_mirror, TenantRecord};
    let holder = |org: &str| BackupHolder::Org(org.into());
    let mut r = Room::made();
    r.accept().unwrap();
    for org in ["org", "other"] {
        let key = json!({ "holder": holder(org), "publicKey": "ab", "setAt": 1, "setBy": "alice" });
        let key = serde_json::from_value(key).unwrap();
        let _prev =
            r.m.state
                .recovery
                .backup_keys
                .insert(holder(org).key(), key);
    }
    let held = |s: &SystemState| s.recovery.backup_keys.keys().cloned().collect::<Vec<_>>();
    let mut root = r.m.state.clone();
    r.hand_org().unwrap();
    assert_eq!(held(&r.m.state), [holder("other").key()]);

    // Root, which holds the keys, learns of it from its mirror of the organization.
    let _prev = root.tenant_groups.insert("org".into(), 7);
    let mirror = |root: &mut SystemState, org: &Org, base| {
        let record = TenantRecord::Org {
            record: Some(Box::new(org.clone())),
        };
        apply_mirror(root, &"org".to_owned(), 7, base, base + 1, vec![record]).unwrap();
    };
    let before = root.orgs.records["org"].clone();
    mirror(&mut root, &before, 0);
    assert_eq!(held(&root).len(), 2, "an ordinary owner keeps it");
    mirror(&mut root, &r.m.state.orgs.records["org"], 1);
    assert_eq!(held(&root), [holder("other").key()]);
}

#[test]
fn joint_accounts_are_off_until_the_operator_turns_them_on() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let refused = m.run(create(&mut alice, &["alice", "bob"], 2).1);
    assert_eq!(refused, Err(JOINT_ACCOUNTS_OFF));
    assert!(m.state.accounts.joint.is_empty());

    let _ok = m.run(set_allowed(true)).unwrap();
    let _ok = m.run(create(&mut alice, &["alice", "bob"], 2).1).unwrap();
}

#[test]
fn turning_joint_accounts_off_leaves_those_already_made() {
    let mut r = Room::made();
    let _ok = r.m.run(set_allowed(false)).unwrap();
    let refused = r.m.run(create(&mut r.alice, &["alice", "bob"], 2).1);
    assert_eq!(refused, Err(JOINT_ACCOUNTS_OFF));

    r.accept().unwrap();
    let mut app = r.m.state.apps.records["app"].clone();
    app.app_id = "room".into();
    app.org = "org".into();
    let _prev = r.m.state.apps.records.insert("room".into(), app);
    r.hand_org().unwrap();
    r.hand_room().unwrap();
    let action = to_alice();
    r.approve("alice", &action, NOW).unwrap();
    r.approve("bob", &action, NOW).unwrap();
    let joint = listed(&r, &action).unwrap();
    let act = transfer("alice", &r.id, json!(JointConsent { joint, at: NOW }));
    let _ok = r.m.run(act).unwrap();
    assert_eq!(r.m.state.apps.records["room"].owner, "alice");
}

#[test]
fn only_the_operator_turns_joint_accounts_on() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let args = json!({ "allowed": true });
    let off = json!({ "allowed": false });
    for proof in [
        Value::Null,
        consent(&mut alice, "cluster", "__set_joint_accounts", &args),
        signed("cluster", "__set_joint_accounts", &off),
        signed("cluster", "__set_pools", &args),
    ] {
        let cmd = SystemCmd::SetJointAccounts {
            allowed: true,
            proof,
        };
        assert!(m.run(cmd).is_err());
    }
    assert!(!m.state.joint_accounts_allowed());

    // Each signature turns it once: replaying an old "on" does not undo a later "off".
    let on = set_allowed(true);
    let _ok = m.run(on.clone()).unwrap();
    let _ok = m.run(set_allowed(false)).unwrap();
    assert!(m.run(on).is_err());
    assert!(!m.state.joint_accounts_allowed());
}

/// [`Room::owning`] as `org`'s own tenant group, which judges entries a node logs.
fn on_its_tenant() -> Room {
    let mut r = Room::owning();
    r.moved_to_its_tenant();
    r
}

#[test]
fn a_copy_of_the_organization_in_an_entry_gives_nobody_a_joint_owners_powers() {
    use crate::types::{Access, Grant};
    let mut r = on_its_tenant();
    let id = r.id.clone();
    let mut hers = r.m.state.orgs.records["org"].clone();
    let _prev = hers.members.insert("alice".into(), OrgRole::Owner);
    let hers = Some(Box::new(hers));
    let access = SystemCmd::SetAccess {
        app_id: "room".into(),
        access: Access(vec![Grant::Anyone]),
        actor: "alice".into(),
        org: hers.clone(),
    };
    assert!(r.m.run(access).is_err(), "changes who reaches it");
    let metadata = SystemCmd::SetAppMetadata {
        app_id: "room".into(),
        metadata: json!({ "a": 1 }),
        actor: "alice".into(),
        org: hers.clone(),
    };
    assert!(r.m.run(metadata).is_err(), "sets its metadata");
    let args = json!({ "to": "alice" });
    let c = consent(&mut r.alice, "room", "__transfer", &args);
    let mut back = transfer("alice", "alice", c);
    if let SystemCmd::TransferApp { org, .. } = &mut back {
        *org = hers;
    }
    assert!(r.m.run(back).is_err(), "takes it back");
    assert_eq!(r.m.state.apps.records["room"].owner, id);
}

#[test]
fn no_invite_adds_anyone_to_an_organization_a_joint_account_owns() {
    let mut r = on_its_tenant();
    let key = crate::proof::invite_key("tok");
    let invite = json!({
        "org": "org", "role": "admin", "expiresAt": 9_000_000, "usesLeft": 5, "createdBy": r.id
    });
    let restored = SystemCmd::RestoreTenant {
        org: "org".into(),
        invites: [(key.clone(), serde_json::from_value(invite).unwrap())].into(),
        used_proofs: Default::default(),
        operator_time: 0,
    };
    let _ok = r.m.run(restored).unwrap();
    let redeemed = r.m.run(SystemCmd::RedeemInvite {
        invite_key: key,
        account: "alice".into(),
        now: NOW,
        signature: crate::proof::sign_invite_redeem("tok", "alice", NOW),
        org: Some("org".into()),
        redeemer: None,
    });
    assert!(redeemed.is_err());
    let role = r.m.state.orgs.records["org"].role("alice");
    assert_eq!(role, Some(OrgRole::Member));
}

#[test]
fn a_finished_action_is_asked_again_whatever_becomes_of_its_approvals() {
    for replace_passkey in [false, true] {
        let mut r = Room::owning();
        let id = r.id.clone();
        let action = to_alice();
        r.approve("alice", &action, NOW).unwrap();
        r.approve("bob", &action, NOW).unwrap();
        let joint = listed(&r, &action).unwrap();
        let done = transfer("alice", &id, json!(JointConsent { joint, at: NOW }));
        let _ok = r.m.run(done).unwrap();
        r.hand_room().unwrap();
        if replace_passkey {
            let mut bob = r.m.state.accounts.records.get_mut("bob").unwrap();
            bob.passkeys.clear();
        } else {
            r.withdraw("bob", &action).unwrap();
        }
        r.approve("alice", &to_alice(), NOW + 60).unwrap();
    }
}

#[test]
fn members_approve_the_release_and_its_compute_component_not_the_bundle_alone() {
    let mut r = Room::owning();
    let id = r.id.clone();
    for hash in ["b1", "b2"] {
        let bundle = json!({ "hash": hash, "size": 1, "uploadedBy": "alice" });
        let bundle = serde_json::from_value(bundle).unwrap();
        let _prev = r.m.state.packages.bundles.insert(hash.into(), bundle);
    }
    for (package, compute) in [("good", "c-good"), ("evil", "c-evil")] {
        let record = json!({
            "name": package, "owner": "carol", "signerId": format!("did:key:{package}"),
            "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": package, "mpkSize": 1, "source": "upload",
                "services": { "": "b2", "other": "b2" },
                "compute": { "": compute, "other": "c-other" }, "installedBy": "carol",
                "installedAt": 0, "visibility": "public"
            } }
        });
        let record = serde_json::from_value(record).unwrap();
        let _prev = r.m.state.packages.records.insert(package.into(), record);
    }
    let upgrade = |package: &str, compute: &str, consent: Value| {
        let mut cmd = upgrade_to("room", &id, "b2", Some((package, "1.0.0")));
        if let SystemCmd::UpgradeApp {
            compute_bundle,
            consent: c,
            ..
        } = &mut cmd
        {
            *compute_bundle = Some(compute.into());
            *c = consent;
        }
        cmd
    };
    let good = PackageRef {
        package: "good".into(),
        version: "1.0.0".into(),
        service: None,
        compute: false,
    };
    let args = json!({ "bundle": "b2", "migrate": null, "release": good, "compute": "c-good" });
    let action = Statement::new("room", "__upgrade", &args);
    r.approve("alice", &action, NOW).unwrap();
    r.approve("bob", &action, NOW).unwrap();
    let joint = json!(JointConsent {
        joint: listed(&r, &action).unwrap(),
        at: NOW
    });
    assert!(r.m.run(upgrade("evil", "c-evil", joint.clone())).is_err());
    // Nor is another package's or service's component approved under this release's name.
    for compute in [Some("c-evil"), Some("c-other"), None] {
        let args = json!({ "bundle": "b2", "migrate": null, "release": good, "compute": compute });
        let mixed = Statement::new("room", "__upgrade", &args);
        r.approve("alice", &mixed, NOW).unwrap();
        r.approve("bob", &mixed, NOW).unwrap();
        let mixed = listed(&r, &mixed).unwrap();
        let mut cmd = upgrade(
            "good",
            "",
            json!(JointConsent {
                joint: mixed,
                at: NOW
            }),
        );
        if let SystemCmd::UpgradeApp { compute_bundle, .. } = &mut cmd {
            *compute_bundle = compute.map(Into::into);
        }
        assert!(r.m.run(cmd).is_err(), "{compute:?}");
    }
    assert_eq!(r.m.state.apps.records["room"].compute_bundle, None);
    let _ok = r.m.run(upgrade("good", "c-good", joint)).unwrap();
}

#[test]
fn a_move_brings_no_joint_account_along() {
    use crate::types::{Access, Grant};
    let mut r = Room::owning();
    let id = r.id.clone();
    let mut hers = r.m.state.apps.records["room"].clone();
    hers.app_id = "hers".into();
    hers.owner = "alice".into();
    hers.access = Access(vec![Grant::Org]);
    let _prev = r.m.state.apps.records.insert("hers".into(), hers);
    let moved = SystemCmd::MoveApp {
        app_id: "hers".into(),
        to_org: p("alice"),
        actor: "alice".into(),
        bring_members: true,
        nonce: "n".into(),
        consent: Value::Null,
        app: None,
        source: None,
        accounts: vec![],
        payer: None,
        waits: false,
    };
    let _ok = r.m.run_unproven(moved).unwrap();
    let org = &r.m.state.orgs.records[&p("alice")];
    assert_eq!(org.role("bob"), Some(OrgRole::Member));
    assert_eq!(org.role(&id), None);
}

#[test]
fn no_copy_from_root_changes_the_rule_of_a_joint_account() {
    let mut r = on_its_tenant();
    let id = r.id.clone();
    let held = r.m.state.accounts.records.get(&id).unwrap();
    let with = |change: &dyn Fn(&mut crate::types::Account)| {
        let mut copy = held.clone();
        change(&mut copy);
        Some(Box::new(copy))
    };
    let copies = [
        with(&|a| a.joint.as_mut().unwrap().threshold = 0),
        with(&|a| {
            let _gone = a.joint.as_mut().unwrap().members.remove("bob");
        }),
        with(&|a| a.joint = None),
        None,
    ];
    for record in copies {
        let _ok = r.m.run(root_copy(&r, record)).unwrap();
        let kept = r.m.state.accounts.records.get(&id).unwrap();
        assert_eq!(kept.joint, held.joint);
    }
}

#[test]
fn an_owner_hands_over_to_a_joint_account_knowing_it_is_one() {
    let mut r = Room::made();
    r.accept().unwrap();
    let id = r.id.clone();
    r.moved_to_its_tenant();
    // A tenant that does not hold the account yet, told it is an ordinary one or another's.
    let real = r.m.state.accounts.records.remove(&id).unwrap();
    let salt = real.joint.clone().unwrap().salt;
    let copies = [None, Some(rule(&["alice", "carol"], 2, &salt))];
    for joint in copies {
        let args = role_args(&id, OrgRole::Owner, true);
        let hand = SystemCmd::SetOrgRole {
            org: "org".into(),
            account: id.clone(),
            role: OrgRole::Owner,
            actor: "alice".into(),
            consent: consent(&mut r.alice, "org:org", "__set_org_role", &args),
            member: Some(Box::new(crate::types::Account {
                joint: joint.clone(),
                ..real.clone()
            })),
        };
        assert!(r.m.run(hand).is_err(), "{joint:?}");
    }
    // Nor one of a rule that lets one member act, which nobody can make.
    let mut weak = real.clone();
    weak.joint = Some(rule(&["alice", "bob"], 1, &salt));
    weak.account_id = weak.joint.as_ref().unwrap().id();
    let args = role_args(&weak.account_id, OrgRole::Owner, true);
    let hand = SystemCmd::SetOrgRole {
        org: "org".into(),
        account: weak.account_id.clone(),
        role: OrgRole::Owner,
        actor: "alice".into(),
        consent: consent(&mut r.alice, "org:org", "__set_org_role", &args),
        member: Some(Box::new(weak)),
    };
    assert!(r.m.run(hand).is_err());
    // Root's own copy still replaces what the refused ones left.
    let _ok =
        r.m.run(root_copy(&r, Some(Box::new(real.clone()))))
            .unwrap();
    let held = r.m.state.accounts.records.get(&id).unwrap();
    assert_eq!(held.joint, real.joint);
}

/// A copy from root of the joint account's record.
fn root_copy(r: &Room, record: Option<Box<crate::types::Account>>) -> SystemCmd {
    let base = *r.m.state.root_through;
    SystemCmd::SyncTenantRoot {
        org: "org".into(),
        base,
        through: base + 1,
        records: vec![crate::system::tenant_sync::RootRecord::Account {
            id: r.id.clone(),
            record,
        }],
        session: None,
    }
}

#[test]
fn nobodys_app_shares_its_guests_with_a_joint_accounts_app() {
    let mut r = on_its_tenant();
    let id = r.id.clone();
    let release = json!({
        "name": "g", "owner": "alice", "signerId": "did:key:g",
        "versions": { "1.0.0": {
            "version": "1.0.0", "mpk": "g", "mpkSize": 1, "source": "upload",
            "services": { "": "gb" }, "installedBy": "alice", "installedAt": 0,
            "visibility": "public", "guests": "allowed"
        } }
    });
    let release = serde_json::from_value(release).unwrap();
    let _prev = r.m.state.packages.records.insert("g".into(), release);
    let org = r.m.state.orgs.records["org"].clone();
    let room = r.m.state.apps.records["room"].clone();
    let app = |name: &str, owner: &str, org: &str, member: &str| crate::types::AppRecord {
        app_id: name.into(),
        owner: owner.into(),
        org: org.into(),
        release: Some(PackageRef {
            package: "g".into(),
            version: "1.0.0".into(),
            service: None,
            compute: false,
        }),
        access: crate::types::Access(vec![crate::types::Grant::Account {
            account: "carol".into(),
            scope: None,
        }]),
        links: [("x".to_owned(), member.to_owned())].into(),
        ..room.clone()
    };
    let mut middle = app("middle", "alice", "org", "room");
    middle.access = room.access.clone();
    for (what, reached, apps) in [
        ("its own unit", true, vec![app("mine", &id, "org", "room")]),
        (
            "a member's",
            false,
            vec![app("mine", "alice", "org", "room")],
        ),
        (
            "another organization's",
            false,
            vec![app("mine", "alice", "own", "room")],
        ),
        (
            "through one between",
            false,
            vec![app("a-mine", "alice", "org", "middle"), middle],
        ),
    ] {
        let records = &mut r.m.state.apps.records;
        let names: Vec<_> = apps.iter().map(|a| a.app_id.clone()).collect();
        for app in apps {
            let _prev = records.insert(app.app_id.clone(), app);
        }
        let reaches = r.m.state.may_reach(&room, Some("carol"), Some(&org));
        assert_eq!(reaches, reached, "{what}");
        for name in names {
            let _gone = r.m.state.apps.records.remove(&name);
        }
    }
}

#[test]
fn no_new_app_takes_another_owners_app_as_its_member() {
    let mut r = on_its_tenant();
    let mut mine = r.m.state.apps.records["room"].clone();
    (mine.app_id, mine.owner, mine.group) = ("mine".into(), "alice".into(), 0);
    let bundle = json!({ "hash": mine.bundle, "size": 1, "uploadedBy": "alice" });
    let bundle = serde_json::from_value(bundle).unwrap();
    let bundles = &mut r.m.state.packages.bundles;
    let _prev = bundles.insert(mine.bundle.clone(), bundle);
    let _was = r.m.state.orgs.records.get_mut("org").map(|o| {
        o.capabilities
            .insert("alice".into(), crate::types::caps::CREATE_APP)
    });
    let create = |id: &str, links: &[&str], attached: &[&str]| {
        let named = |ids: &[&str]| ids.iter().map(|a| ("x".into(), (*a).into())).collect();
        SystemCmd::CreateApp {
            app: Box::new(crate::types::AppRecord {
                app_id: id.into(),
                links: named(links),
                attached: named(attached),
                ..mine.clone()
            }),
            org: None,
            unit_offer: None,
            join: None,
        }
    };
    *r.m.state.cluster_version = Some("1.0.3".into());
    for cmd in [
        create("mine", &["room"], &[]),
        create("mine", &[], &["room"]),
        create("mine", &["gone"], &[]),
    ] {
        let refused = r.m.run(cmd);
        assert_eq!(refused, Err(crate::system::apps::JOIN_OTHER_OWNER));
    }
    let _ok = r.m.run(create("mine", &[], &[])).unwrap();
    let _ok = r.m.run(create("whole", &["mine"], &[])).unwrap();
    assert_eq!(r.m.state.unit_parent("mine"), Some("whole"));
}

/// An upgrade run or key is one person's consent, never a joint account's.
#[test]
fn no_run_or_key_upgrades_as_a_joint_account() {
    let mut r = Room::owning();
    let id = r.id.clone();
    for hash in ["b1", "b2"] {
        let bundle = json!({ "hash": hash, "size": 1, "uploadedBy": "alice" });
        let bundle = serde_json::from_value(bundle).unwrap();
        let _prev = r.m.state.packages.bundles.insert(hash.into(), bundle);
    }
    let version = |version: &str, bundle: &str| {
        json!({
            "version": version, "mpk": version, "mpkSize": 1, "source": "upload",
            "services": { "": bundle }, "installedBy": "carol", "installedAt": 0,
            "visibility": "public"
        })
    };
    let package = json!({
        "name": "good", "owner": "carol", "signerId": "did:key:good",
        "versions": { "0.9.0": version("0.9.0", "b1"), "1.0.0": version("1.0.0", "b2") }
    });
    let package = serde_json::from_value(package).unwrap();
    let _prev = r.m.state.packages.records.insert("good".into(), package);
    let mut room = r.m.state.apps.records.remove("room").unwrap();
    room.release = Some(PackageRef {
        package: "good".into(),
        version: "0.9.0".into(),
        service: None,
        compute: false,
    });
    let _prev = r.m.state.apps.records.insert("room".into(), room.clone());
    let run = json!({
        "runId": "r1", "package": "good", "version": "1.0.0", "by": id, "startedAt": 0,
        "apps": ["room"], "done": [], "failed": {}, "finished": false
    });
    let run = serde_json::from_value(run).unwrap();
    let org = r.m.state.orgs.records.get_mut("org").unwrap();
    let _prev = org.upgrade_runs.insert("r1".into(), run);
    let key = json!({
        "keyId": "k1", "account": id, "label": "ci", "expiresAt": NOW,
        "upgrades": {
            "app": "room", "package": "good", "signer": "did:key:good",
            "proofKey": crate::proof::api_key_public("cal_ci")
        }
    });
    let key = serde_json::from_value(key).unwrap();
    let _prev = r.m.state.accounts.api_keys.insert("h".into(), key);

    let upgrade = |by_run: bool| {
        let mut cmd = upgrade_to("room", &id, "b2", Some(("good", "1.0.0")));
        if let SystemCmd::UpgradeApp { run, consent, .. } = &mut cmd {
            if by_run {
                *run = Some("r1".into());
            } else {
                let args = json!({ "bundle": "b2", "migrate": null });
                let statement = Statement::new("room", "__upgrade", &args);
                *consent = json!(crate::proof::sign_key_upgrade("cal_ci", "k1", statement));
            }
        }
        cmd
    };
    for by_run in [true, false] {
        let refused = r.m.run(upgrade(by_run));
        assert!(refused.is_err(), "by a run: {by_run}");
    }
    // Both upgrade it once the account is a person's: they are refused for being a joint one's.
    let mut account = r.m.state.accounts.records.remove(&id).unwrap();
    account.joint = None;
    let _prev = r.m.state.accounts.records.insert(id.clone(), account);
    for by_run in [true, false] {
        let _prev = r.m.state.apps.records.insert("room".into(), room.clone());
        let _ok = r.m.run(upgrade(by_run)).unwrap();
    }
}

#[test]
fn proposing_an_approved_action_again_takes_nothing_from_it() {
    let mut r = Room::owning();
    let id = r.id.clone();
    let action = to_alice();
    r.approve("alice", &action, NOW).unwrap();
    r.approve("bob", &action, NOW).unwrap();
    let again = to_alice();
    r.approve("bob", &again, NOW).unwrap();
    r.withdraw("bob", &again).unwrap();
    let joint = listed(&r, &action).expect("still approved");
    // What names an action is made from all of it: no other one takes its name.
    let mut renamed = joint.clone();
    renamed.statement.args = json!({ "to": "bob" }).to_string();
    assert_ne!(renamed.used(), joint.used());
    let _ok = (r.m)
        .run(transfer(
            "alice",
            &id,
            json!(JointConsent { joint, at: NOW }),
        ))
        .unwrap();
}

/// The changes made for `org` that carry `standing`, one for each caller of `org_judged`.
fn changes_carrying(standing: Option<Box<Org>>) -> Vec<(&'static str, SystemCmd)> {
    let (key, signer) = publisher_key(8);
    let mut bound = bind_on("", &key, &signer, ("org", "org"), 0, "alice");
    if let SystemCmd::BindPublisher { standing: read, .. } = &mut bound {
        read.clone_from(&standing);
    }
    vec![
        (
            "backup key",
            SystemCmd::SetBackupKey {
                holder: BackupHolder::Org("org".into()),
                public_key: "ab".repeat(32),
                actor: "alice".into(),
                at: NOW,
                proof: Value::Null,
                standing: standing.clone(),
            },
        ),
        (
            "approval",
            SystemCmd::SetEgress {
                org: "org".into(),
                app: None,
                egress: false,
                actor: "alice".into(),
                consent: Value::Null,
                standing: standing.clone(),
            },
        ),
        ("package", bound),
        (
            "update",
            SystemCmd::SetUpgradePolicy {
                org: "org".into(),
                app: None,
                policy: None,
                actor: "alice".into(),
                consent: Value::Null,
                standing: standing.clone(),
            },
        ),
        (
            "origin",
            SystemCmd::RemoveAppOrigin {
                app_id: "room".into(),
                origin: NOTES.into(),
                actor: "alice".into(),
                consent: Value::Null,
                standing: standing.clone(),
            },
        ),
    ]
    .into_iter()
    .chain(deployments_carrying(
        standing.map(|o| *o).into_iter().collect(),
    ))
    .collect()
}

/// The changes to deployments that carry `standings`: `org` owns the cluster and `d`, which
/// alice offered to bob, and holds a deployer grant.
fn deployments_carrying(standings: Vec<Org>) -> Vec<(&'static str, SystemCmd)> {
    let carol = || Deployer::Account("carol".into());
    vec![
        (
            "grant",
            SystemCmd::GrantDeployer {
                deployer: carol(),
                until: None,
                at: NOW,
                actor: "alice".into(),
                proof: None,
                consent: None,
                standings: standings.clone(),
            },
        ),
        (
            "revoke",
            SystemCmd::RevokeDeployer {
                deployer: Deployer::Account("bob".into()),
                at: NOW,
                actor: "alice".into(),
                proof: None,
                consent: None,
                standings: standings.clone(),
            },
        ),
        (
            "the organization's grant",
            SystemCmd::CreateDeployment {
                id: "own".into(),
                name: "own".into(),
                owner: Deployer::Account("alice".into()),
                actor: "alice".into(),
                at: NOW,
                consent: Value::Null,
                standings: standings.clone(),
            },
        ),
        (
            "alice's offer",
            SystemCmd::AcceptDeployment {
                deployment: "d".into(),
                to: Deployer::Account("bob".into()),
                offered_at: NOW,
                actor: "bob".into(),
                at: NOW,
                consent: Value::Null,
                standings,
            },
        ),
    ]
}

/// What [`deployments_carrying`] changes.
fn with_deployments(state: &mut SystemState) {
    *state.governance = Some(Governance {
        deployments: Deployments::Granted,
        deployers: Deployers::Owner,
        ..Governance::default()
    });
    let org = || Deployer::Org("org".into());
    *state.deployments.cluster_owner = Some(org());
    for deployer in [org(), Deployer::Account("bob".into())] {
        let grant = json!({ "grantedAt": 1, "grantedBy": "operator" });
        let grant = serde_json::from_value(grant).unwrap();
        let _prev = state.deployments.deployers.insert(deployer.key(), grant);
    }
    let offered = Deployment {
        id: "d".into(),
        name: "d".into(),
        owner: org(),
        apps: std::collections::BTreeMap::new(),
        created_by: "alice".into(),
        created_at: 1,
        transfer: Some(PendingTransfer {
            to: Deployer::Account("bob".into()),
            offered_by: "alice".into(),
            offered_at: NOW,
        }),
        transferred: None,
        sign_up: None,
    };
    let _prev = state.deployments.records.insert("d".into(), offered);
}

/// A standing read before the handover to a joint account gives nobody that account's powers.
/// An entry logged below the cluster version that brings carried standings applies as it did,
/// and one of an organization a person owns is judged on the standing it carries.
#[test]
fn a_standing_read_before_the_handover_gives_nobody_a_joint_owners_powers() {
    for (handed, version, applies) in [
        (true, "1.0.14", false),
        (true, "1.0.13", true),
        (false, "1.0.14", true),
    ] {
        for at in 0..changes_carrying(None).len() {
            let mut r = Room::made();
            r.accept().unwrap();
            let state = &mut r.m.state;
            let mut app = state.apps.records["app"].clone();
            (app.app_id, app.org, app.owner) = ("room".into(), "org".into(), "carol".into());
            let _prev = state.apps.records.insert("room".into(), app);
            let origin = json!({
                "package": "p", "rpId": "notes.example.com", "app": "room",
                "addedBy": "carol", "addedAt": 1
            });
            let origin = serde_json::from_value(origin).unwrap();
            let _prev = state.packages.package_origins.insert(NOTES.into(), origin);
            with_deployments(state);
            let standing = Box::new(state.orgs.records["org"].standing_of(["alice"]));
            if handed {
                r.hand_org().unwrap();
            }
            *r.m.state.cluster_version = Some(version.into());
            let (what, cmd) = changes_carrying(Some(standing)).swap_remove(at);
            let done = r.m.run_unproven(cmd);
            assert_eq!(
                done.is_ok(),
                applies,
                "{what}, {handed} at {version}: {done:?}"
            );
        }
    }
}
