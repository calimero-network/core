//! Organizations, members, teams, capabilities, invites and tenant groups: the
//! [`super::super::orgs`] area.

// A test below names `super::orgs::bind_tenant_group`, as it did in `system/tests.rs`; from here
// `super::orgs` is this module, which imports it.
use super::super::orgs::bind_tenant_group;
use super::*;

/// Leaving an open team sticks. Inheritance would put the
/// leaver straight back, so leaving would change nothing; they come back
/// only by an explicit act, a lead re-adding them, never by themselves.
#[test]
fn leaving_an_open_team_sticks_until_someone_lets_you_back_in() {
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob"] {
        let _ok = m.run_authorized(account(who)).unwrap();
    }
    let _prev = m.state.orgs.records.insert(
        "org".into(),
        serde_json::from_value(json!({
            "orgId": "org", "name": "Docs",
            "members": { "alice": "owner", "bob": "member" },
            "teams": { "open": {
                "teamId": "open", "name": "Open", "join": "everyone",
                "members": { "alice": true, "bob": false }
            } }
        }))
        .unwrap(),
    );
    let reaches = |m: &SystemMachine| m.state.orgs.records["org"].in_team("bob", "open");
    let join = |actor: &str| SystemCmd::SetTeamMember {
        org: "org".into(),
        team: "open".into(),
        account: "bob".into(),
        lead: false,
        role: None,
        capabilities: None,
        actor: actor.into(),
        consent: serde_json::Value::Null,
    };
    assert!(reaches(&m), "a direct row");

    let _ok = m
        .run_authorized(SystemCmd::RemoveTeamMember {
            org: "org".into(),
            team: "open".into(),
            account: "bob".into(),
            actor: "bob".into(),
            consent: serde_json::Value::Null,
            subtree: true,
        })
        .unwrap();
    assert!(!reaches(&m), "inheritance does not put a leaver back");
    assert!(
        m.run_authorized(join("bob")).is_err(),
        "nor may they rejoin themselves"
    );

    let _ok = m.run_authorized(join("alice")).unwrap();
    assert!(reaches(&m), "a lead re-adds them");
}

/// `MANAGE_APPLICATION`: in an organization, an admin or a member
/// holding the capability (org-wide, or on the app's team) upgrades its
/// apps and approves its outbound hosts, as the org owner does. A personal
/// app stays its owner's, and a team-only grant reaches only that team.
#[test]
fn manage_application_lets_a_member_upgrade_and_approve_outbound() {
    const MANAGE_APPLICATION: u32 = 1 << 4;
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob", "carol", "dave", "erin", "frank"] {
        let _ok = m.run_authorized(account(who)).unwrap();
    }
    let _prev = m.state.orgs.records.insert(
        "org".into(),
        serde_json::from_value(json!({
            "orgId": "org", "name": "Docs",
            "members": {
                "alice": "owner", "bob": "member", "carol": "member",
                "dave": "admin", "frank": "member"
            },
            "capabilities": { "bob": MANAGE_APPLICATION },
            "teams": { "t": {
                "teamId": "t", "name": "T", "join": "invite",
                "members": { "frank": false },
                "capabilities": { "frank": MANAGE_APPLICATION }
            } }
        }))
        .unwrap(),
    );
    for hash in ["b1", "b2"] {
        let _prev = m.state.packages.bundles.insert(
            hash.into(),
            serde_json::from_value(json!({ "hash": hash, "size": 1, "uploadedBy": "alice" }))
                .unwrap(),
        );
    }
    let app = |id: &str, org: Option<&str>, access: serde_json::Value| {
        serde_json::from_value::<crate::types::AppRecord>(json!({
            "appId": id, "name": id, "group": 2, "bundle": "b1", "owner": "alice",
            "org": org.unwrap_or("p-alice"), "grants": access, "replicas": [1, 2, 3], "createdAt": 0
        }))
        .unwrap()
    };
    for (id, a) in [
        (
            "in-org",
            app("in-org", Some("org"), json!([{ "kind": "org" }])),
        ),
        (
            "in-team",
            app(
                "in-team",
                Some("org"),
                json!([{ "kind": "team", "team": "t" }]),
            ),
        ),
        ("personal", app("personal", None, json!([]))),
    ] {
        let _prev = m.state.apps.records.insert(id.into(), a);
    }
    let upgrade = |app: &str, actor: &str| SystemCmd::UpgradeApp {
        compute_bundle: None,
        app_id: app.into(),
        bundle: "b2".into(),
        by_operator: false,
        actor: actor.into(),
        at: 0,
        run: None,
        consent: serde_json::Value::Null,
        release: None,
        owner_in_org: true,
        owner_in_team: true,
        in_deployment: false,
        owner_approves: false,
        class: None,
        auto: false,
        members_stay: false,
        restore_point: None,
    };
    for (app, actor, may) in [
        ("in-org", "bob", true),
        ("in-team", "bob", true),
        ("in-org", "dave", true),
        ("in-org", "alice", true),
        ("in-org", "carol", false),
        ("in-org", "erin", false),
        ("in-team", "frank", true),
        ("in-org", "frank", false),
        ("personal", "bob", false),
        ("personal", "dave", false),
    ] {
        assert_eq!(
            m.run_authorized(upgrade(app, actor)).is_ok(),
            may,
            "{actor} upgrading {app}"
        );
    }

    let _prev = m.state.packages.records.insert(
        "p".into(),
        serde_json::from_value(json!({
            "name": "p", "signerId": "did:key:zP", "owner": "alice",
            "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": "00", "mpkSize": 1, "source": "upload",
                "services": { "": "b1" }, "outbound": ["https://api.example.com/v1/"],
                "installedBy": "alice", "installedAt": 0
            } }
        }))
        .unwrap(),
    );
    let outbound = |actor: &str| SystemCmd::SetOutboundApproval {
        scope: ReleaseScope::Org { org: "org".into() },
        package: "p".into(),
        selection: calimero_primitives::outbound::OutboundSelection::Manifest,
        replace: false,
        actor: actor.into(),
        consent: serde_json::Value::Null,
        standings: Vec::new(),
        reads_version: None,
        at_sign_in: None,
    };
    // An approval covers the whole organization, so a team-only grant
    // does not reach it.
    for (actor, may) in [
        ("bob", true),
        ("dave", true),
        ("alice", true),
        ("carol", false),
        ("frank", false),
        ("erin", false),
    ] {
        assert_eq!(
            m.run_authorized(outbound(actor)).is_ok(),
            may,
            "{actor} approving"
        );
    }
}

/// "Move this team to the top" is `parent: Some(None)`; it was lost on its
/// way through the log, where `null` read back as absent.
#[test]
fn moving_a_team_to_the_top_survives_the_log() {
    let update = |parent| SystemCmd::UpdateTeam {
        org: "o".into(),
        team: "t".into(),
        name: None,
        join: None,
        parent,
        metadata: None,
        actor: "a".into(),
        all_apps_rows: true,
        close_drops_below: true,
    };
    let round = |cmd: &SystemCmd| -> SystemCmd {
        crate::system::decode_cmd(&crate::system::encode_cmd(cmd).unwrap()).unwrap()
    };
    assert!(matches!(
        round(&update(Some(None))),
        SystemCmd::UpdateTeam {
            parent: Some(None),
            ..
        }
    ));
    assert!(matches!(
        round(&update(None)),
        SystemCmd::UpdateTeam { parent: None, .. }
    ));
    assert!(matches!(
        round(&update(Some(Some("p".into())))),
        SystemCmd::UpdateTeam {
            parent: Some(Some(_)),
            ..
        }
    ));
}

/// An organization is renamed by its owner or an admin with their
/// passkey consent over exactly the new name, once; a member below
/// admin and someone outside it are refused, and so is a name that
/// would not make an organization.
#[test]
fn an_organization_is_renamed_with_an_admins_passkey() {
    let (mut m, mut alice, mut bob, mut carol) = proven_cluster();
    let rename = |actor: &str, name: &str, consent: Value| SystemCmd::RenameOrg {
        org: "org".into(),
        name: name.into(),
        actor: actor.into(),
        consent,
    };
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__rename_org"),
        &json!({ "name": "Docs Labs" }),
        &json!({ "name": "Other" }),
        |c| rename("alice", "Docs Labs", c),
    );
    assert_eq!(m.state.orgs.records["org"].name, "Docs Labs");
    for (actor, pk) in [("bob", &mut bob), ("carol", &mut carol)] {
        let c = consent(pk, "org:org", "__rename_org", &json!({ "name": "Mine" }));
        assert_eq!(
            m.run(rename(actor, "Mine", c)).unwrap_err(),
            super::ONLY_ADMINS_RENAME,
            "{actor}"
        );
    }
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Admin);
    for bad in [
        String::new(),
        " Docs".to_owned(),
        "Do\ncs".to_owned(),
        "x".repeat(super::MAX_ORG_NAME_CHARS + 1),
    ] {
        assert!(
            m.run_unproven(rename("bob", &bad, Value::Null)).is_err(),
            "{bad:?}"
        );
    }
    let long = "y".repeat(super::MAX_ORG_NAME_CHARS);
    let c = consent(
        &mut bob,
        "org:org",
        "__rename_org",
        &json!({ "name": long }),
    );
    let out = m.run(rename("bob", &long, c)).unwrap();
    assert_eq!(out, json!({ "orgId": "org", "name": long }));
    assert_eq!(m.state.orgs.records["org"].name, long);
}

/// A `CreateOrg` an earlier release logged (no `name_fits`) replays
/// taking any name, as that release did; one the API logs now refuses a
/// name that does not fit, and the flag is left out when false, so an
/// entry from before writes as it did.
#[test]
fn a_create_org_entry_from_before_takes_any_name() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let cmd: SystemCmd = serde_json::from_value(json!({
        "op": "createOrg", "args": { "org_id": "o1", "name": " padded ", "actor": "alice" }
    }))
    .unwrap();
    let back = serde_json::to_value(&cmd).unwrap();
    assert!(back["args"].get("name_fits").is_none(), "{back}");
    let _ok = m.run_unproven(cmd).unwrap();
    assert_eq!(m.state.orgs.records["o1"].name, " padded ");
    let create = |id: &str, name: &str| SystemCmd::CreateOrg {
        org_id: id.into(),
        name: name.into(),
        actor: "alice".into(),
        release: None,
        recovery_key: None,
        at: 0,
        name_fits: true,
        personal: false,
        app_team: None,
        capabilities: None,
    };
    assert!(m.run_unproven(create("o2", " padded ")).is_err());
    assert!(!m.state.orgs.records.contains_key("o2"));
    let _ok = m.run_unproven(create("o2", "Fits")).unwrap();
    assert_eq!(m.state.orgs.records["o2"].name, "Fits");
}

/// Every account has its personal organization from sign-up
/// (`CreateAccount { personal_org }`): it alone owns it, it is outside the
/// organization quota, and a second one is refused. An ordinary
/// organization's entry and state leave the flag out.
#[test]
fn an_account_has_one_personal_organization_outside_its_quota() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let mine = p("alice");
    let o = &m.state.orgs.records[&mine];
    assert!(o.personal);
    assert_eq!(o.name, super::PERSONAL_ORG_NAME);
    assert_eq!(o.role("alice"), Some(OrgRole::Owner));
    assert_eq!(o.members.len(), 1);
    assert_eq!(
        o.approved_releases
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["1.0.0"],
        "the release the account signed up through"
    );
    assert_eq!(m.state.personal_org_of("alice"), Some(&mine));

    // Alice may own one more ordinary organization than she does.
    let owned = m
        .state
        .orgs
        .records
        .values()
        .filter(|o| !o.personal && o.role("alice") == Some(OrgRole::Owner))
        .count();
    m.state.fleet.quotas.max_orgs_per_account = u32::try_from(owned + 1).unwrap();
    let create = |id: &str, actor: &str, personal: bool| SystemCmd::CreateOrg {
        org_id: id.into(),
        name: "Team".into(),
        actor: actor.into(),
        release: Some("2.3.145".into()),
        recovery_key: None,
        at: 0,
        name_fits: true,
        personal,
        app_team: None,
        capabilities: None,
    };
    let entry = serde_json::to_value(create("team", "alice", false)).unwrap();
    assert!(entry.get("personal").is_none(), "{entry}");
    let _ok = m.run_unproven(create("team", "alice", false)).unwrap();
    let refused = m.run_unproven(create("team2", "alice", false)).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
    assert!(!serde_json::to_value(&m.state.orgs.records["team"])
        .unwrap()
        .as_object()
        .unwrap()
        .contains_key("personal"));

    // One per account.
    assert_eq!(
        m.run_unproven(create("mine2", "alice", true)),
        Err(super::PERSONAL_ORG_EXISTS)
    );

    // An app there shared with listed accounts reaches them without making
    // them members; in another organization the list reaches only members.
    let shared = |org: &str| -> crate::types::AppRecord {
        serde_json::from_value(json!({
            "appId": format!("in-{org}"), "name": "n", "group": 2, "bundle": "b",
            "owner": "alice", "org": org, "replicas": [1], "createdAt": 0,
            "grants": [{ "kind": "account", "account": "carol" }],
        }))
        .unwrap()
    };
    assert!(m.state.may_reach_self(&shared(&mine), Some("carol")));
    assert!(!m.state.may_reach_self(&shared(&mine), Some("bob")));
    assert!(!m.state.may_reach_self(&shared("team"), Some("carol")));

    // An app there handed to someone outside it goes to their personal
    // organization, `team` access becoming the organization's.
    let mut app = shared(&mine);
    app.app_id = "gift".into();
    app.access = crate::types::Access::team("t".into());
    let _prev = m.state.apps.records.insert("gift".into(), app);
    let transfer = |to: &str| SystemCmd::TransferApp {
        app_id: "gift".into(),
        to: to.into(),
        actor: "alice".into(),
        consent: Value::Null,
        owner_in_org: true,
        owner_in_team: true,
        org: None,
    };
    let _ok = m.run_unproven(transfer("bob")).unwrap();
    let gift = &m.state.apps.records["gift"];
    assert_eq!(
        (gift.owner.as_str(), gift.org.as_str()),
        ("bob", p("bob").as_str())
    );
    assert_eq!(gift.access, crate::types::Access::org());

    // An app record names its organization: one without is not read.
    let without: Result<crate::types::AppRecord, _> = serde_json::from_value(json!({
        "appId": "x", "name": "x", "group": 2, "bundle": "b", "owner": "alice",
        "replicas": [1], "createdAt": 0,
    }));
    assert!(without.is_err());

    // A state written with it reads back the same.
    let before = serde_json::to_value(&m.state).unwrap();
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);
}

/// From the cluster version that makes organizations ordinary
/// (`Feature::OrdinaryOrgs`, `SystemState::ordinary_orgs`) a sign-up makes no
/// organization (even one proposed below it with a personal seed), no personal one is
/// made, and one made before is an organization like any other: it counts against
/// `maxOrgsPerAccount` and its apps go only to its members. Its instances
/// still reach the accounts they name. Entries logged before the version replay as they
/// applied: a sign-up still made its personal organization then.
#[test]
fn once_organizations_are_ordinary_a_personal_one_is_like_any_other() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let mine = p("alice");
    // Before the version: a sign-up makes its personal organization, as it did.
    let _ok = m.run_unproven(account("dave")).unwrap();
    assert!(m.state.orgs.records[&p("dave")].personal);
    assert!(!m.state.ordinary_orgs());
    assert_eq!(m.state.personal_org_of("alice"), Some(&mine));

    let rc32 = "1.0.0-rc.32";
    let _ok = m
        .run_unproven(SystemCmd::SetClusterVersion {
            version: rc32.into(),
            nodes: (1..=4).map(|id| (id, rc32.to_owned())).collect(),
        })
        .unwrap();
    assert!(m.state.ordinary_orgs());
    assert_eq!(m.state.personal_org_of("alice"), None);

    // A sign-up proposed below the version (it carries a seed) and applied after it:
    // the account, and no organization.
    let _ok = m.run_unproven(account("erin")).unwrap();
    assert!(m.state.accounts.records.contains_key("erin"));
    assert!(!m.state.orgs.records.contains_key(&p("erin")));
    assert!(m.state.orgs_of("erin").is_empty());

    // No personal organization is made any more.
    let create = |id: &str, actor: &str, personal: bool| SystemCmd::CreateOrg {
        org_id: id.into(),
        name: "Team".into(),
        actor: actor.into(),
        release: None,
        recovery_key: None,
        at: 0,
        name_fits: true,
        personal,
        app_team: None,
        capabilities: None,
    };
    assert_eq!(
        m.run_unproven(create("erins", "erin", true)),
        Err(super::NO_PERSONAL_ORGS)
    );
    assert!(!m.state.orgs.records.contains_key("erins"));

    // The one made before counts against the quota, as any organization she owns.
    let owned = m
        .state
        .orgs
        .records
        .values()
        .filter(|o| o.role("alice") == Some(OrgRole::Owner))
        .count();
    m.state.fleet.quotas.max_orgs_per_account = u32::try_from(owned).unwrap();
    let refused = m.run_unproven(create("team", "alice", false)).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
    m.state.fleet.quotas.max_orgs_per_account = u32::try_from(owned + 1).unwrap();
    let _ok = m.run_unproven(create("team", "alice", false)).unwrap();
    // Erin's first organization is an ordinary one she creates.
    let _ok = m.run_unproven(create("erins", "erin", false)).unwrap();
    assert_eq!(m.state.orgs_of("erin"), [&"erins".to_owned()]);

    // An app there goes only to a member: bob, outside it, is refused, and nothing
    // moves.
    let app: crate::types::AppRecord = serde_json::from_value(json!({
        "appId": "gift", "name": "n", "group": 2, "bundle": "b",
        "owner": "alice", "org": mine, "replicas": [1], "createdAt": 0,
        "grants": [{ "kind": "account", "account": "carol" }],
    }))
    .unwrap();
    let _prev = m.state.apps.records.insert("gift".into(), app);
    let transfer = SystemCmd::TransferApp {
        app_id: "gift".into(),
        to: "bob".into(),
        actor: "alice".into(),
        consent: Value::Null,
        owner_in_org: true,
        owner_in_team: true,
        org: None,
    };
    assert_eq!(
        m.run_unproven(transfer),
        Err(super::NEW_OWNER_NOT_A_MEMBER.into())
    );
    let gift = &m.state.apps.records["gift"];
    assert_eq!(
        (gift.owner.as_str(), gift.org.as_str()),
        ("alice", mine.as_str())
    );

    // Its listed accounts still reach it without being members.
    assert!(m
        .state
        .may_reach_self(&m.state.apps.records["gift"], Some("carol")));
    assert!(!m
        .state
        .may_reach_self(&m.state.apps.records["gift"], Some("bob")));
}

/// Deleting a team with `keep_apps` keeps the instances only it admitted: each loses the team's
/// grant and keeps the rest (a guest), or with nothing left is its owner's alone (an empty
/// grant list, a `team` mode included); an instance another team admits loses only the grant,
/// as without the flag. The flag is a feature of its own, stated in the deleter's consent; an
/// entry without it deletes them, as before.
#[test]
fn a_team_deleted_keeping_its_instances_leaves_them_their_other_grants() {
    use super::cluster_version::Feature;
    use crate::types::{Access, Grant};
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let _ok = m.run_unproven(account("erin")).unwrap();
    let release = json!({
        "version": "1.0.0", "mpk": "g-mpk", "mpkSize": 1, "source": "upload",
        "services": { "": "b-g" }, "installedBy": "alice", "installedAt": 5, "guests": "allowed",
    });
    let _ok = m
        .run_unproven(SystemCmd::InstallPackage {
            package: "g".into(),
            signer_id: "did:key:g".into(),
            release: serde_json::from_value(release).unwrap(),
        })
        .unwrap();
    let rc33 = "1.0.0-rc.33";
    let _ok = m
        .run_unproven(SystemCmd::SetClusterVersion {
            version: rc33.into(),
            nodes: (1..=4).map(|id| (id, rc33.to_owned())).collect(),
        })
        .unwrap();
    {
        let o = m.state.orgs.records.get_mut("org").unwrap();
        for id in ["u", "v"] {
            let mut team = o.teams["t"].clone();
            team.team_id = id.into();
            let _prev = o.teams.insert(id.into(), team);
        }
    }
    let grants = |list: Value| -> Access { serde_json::from_value(list).unwrap() };
    let guest = json!({ "kind": "account", "account": "erin" });
    for (id, access) in [
        // Only u, and a guest.
        (
            "g",
            grants(json!([{ "kind": "team", "team": "u" }, guest.clone()])),
        ),
        // Only u.
        ("e", grants(json!([{ "kind": "team", "team": "u" }]))),
        // u alone.
        ("m", Access::team("u".into())),
        // u and t: keeps t either way.
        (
            "k",
            grants(json!([{ "kind": "team", "team": "u" }, { "kind": "team", "team": "t" }])),
        ),
        // Only v: deleted with v (the flag absent).
        ("d", grants(json!([{ "kind": "team", "team": "v" }]))),
    ] {
        let record = json!({
            "appId": id, "name": id, "group": 2, "bundle": "b-g", "owner": "alice",
            "org": "org", "replicas": [1], "createdAt": 0, "grants": access,
            "release": { "package": "g", "version": "1.0.0" },
        });
        let _prev = m
            .state
            .apps
            .records
            .insert(id.into(), serde_json::from_value(record).unwrap());
    }
    let delete = |team: &str, keep_apps: bool, consent: Value| SystemCmd::DeleteTeam {
        org: "org".into(),
        team: team.into(),
        actor: "alice".into(),
        consent,
        apps_need_consent: true,
        keep_apps,
    };
    assert_eq!(
        delete("u", true, Value::Null).features(),
        [Feature::KeepTeamApps]
    );
    assert!(delete("u", false, Value::Null).features().is_empty());
    assert_eq!(
        serde_json::to_value(delete("u", false, Value::Null)).unwrap()["args"]["keep_apps"],
        Value::Null,
        "an entry without the flag is written as before"
    );
    assert_eq!(m.state.team_apps("org", "u"), ["e", "g", "m"]);
    // The consent states the flag: one over a plain deletion keeps nothing.
    let keep_args = super::delete_team_args("u", &["e".into(), "g".into(), "m".into()], true);
    assert_eq!(keep_args["keepApps"], json!(true));
    let plain = super::delete_team_args("u", &["e".into(), "g".into(), "m".into()], false);
    assert!(m.run(delete("u", true, Value::Null)).is_err(), "no consent");
    let wrong = consent(&mut alice, "org:org", "__delete_team", &plain);
    assert!(
        m.run(delete("u", true, wrong)).is_err(),
        "a plain deletion's"
    );
    let real = consent(&mut alice, "org:org", "__delete_team", &keep_args);
    let out = m.run(delete("u", true, real)).unwrap();
    assert_eq!(out["keptApps"], json!(["e", "g", "m"]));
    assert_eq!(out["apps"], json!([]));
    let reaches = |m: &SystemMachine, id: &str, who: &str| {
        m.state.may_reach_self(&m.state.apps.records[id], Some(who))
    };
    assert!(!m.state.orgs.records["org"].teams.contains_key("u"));
    assert_eq!(m.state.apps.records["g"].access, grants(json!([guest])));
    assert!(reaches(&m, "g", "erin"), "the guest keeps their way in");
    assert!(reaches(&m, "g", "alice"), "and the owner");
    for id in ["e", "m"] {
        assert_eq!(m.state.apps.records[id].access, grants(json!([])), "{id}");
        assert!(reaches(&m, id, "alice"), "the owner alone: {id}");
        assert!(!reaches(&m, id, "bob"), "{id}");
    }
    assert_eq!(
        m.state.apps.records["k"].access.grants(),
        [Grant::Team { team: "t".into() }]
    );
    // The default deletes them, as an entry an earlier release logged does.
    let logged: SystemCmd =
        serde_json::from_value(json!({ "op": "deleteTeam", "args": { "org": "org",
        "team": "v", "actor": "alice" } }))
        .unwrap();
    let out = m.run_unproven(logged).unwrap();
    assert_eq!(out["apps"], json!(["d"]));
    assert!(!m.state.apps.records.contains_key("d"));
}

/// From the current-rules mark on, a `CreateOrg` without `name_fits` is
/// judged as the API logs it now: a name that does not fit is refused.
/// Before the mark it replays taking any name.
#[test]
fn a_create_org_after_the_current_rules_mark_needs_a_name_that_fits() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let old = |id: &str| -> SystemCmd {
        serde_json::from_value(json!({
            "op": "createOrg", "args": { "org_id": id, "name": " padded ", "actor": "alice" }
        }))
        .unwrap()
    };
    m.index = 10;
    let _ok = m.run(old("before")).unwrap();
    assert_eq!(m.state.orgs.records["before"].name, " padded ");
    m.index = 11;
    let _ok = m.run(SystemCmd::RequireCurrentRules).unwrap();
    m.index = 12;
    assert!(m.run(old("after")).is_err());
    assert!(!m.state.orgs.records.contains_key("after"));
}

/// Membership changes apply only with the actor's passkey consent over
/// exactly that change, once; a member leaving consents too.
#[test]
fn memberships_need_the_actors_passkey() {
    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__set_org_role"),
        &json!({ "account": "bob", "role": "admin" }),
        &json!({ "account": "bob", "role": "member" }),
        |consent| SystemCmd::SetOrgRole {
            org: "org".into(),
            account: "bob".into(),
            role: OrgRole::Admin,
            actor: "alice".into(),
            consent,
            member: None,
        },
    );
    assert_eq!(m.state.orgs.records["org"].members["bob"], OrgRole::Admin);
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__set_team_member"),
        &json!({ "team": "t", "account": "bob", "lead": false, "role": null, "capabilities": null }),
        &json!({ "team": "t", "account": "bob", "lead": true, "role": null, "capabilities": null }),
        |consent| SystemCmd::SetTeamMember {
            org: "org".into(),
            team: "t".into(),
            account: "bob".into(),
            lead: false,
            role: None,
            capabilities: None,
            actor: "alice".into(),
            consent,
        },
    );
    assert!(m.state.orgs.records["org"].in_team("bob", "t"));
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__set_capabilities"),
        &json!({ "team": "t", "account": "bob", "capabilities": 3 }),
        &json!({ "team": null, "account": "bob", "capabilities": 3 }),
        |consent| SystemCmd::SetCapabilities {
            org: "org".into(),
            team: Some("t".into()),
            account: "bob".into(),
            capabilities: 3,
            actor: "alice".into(),
            consent,
        },
    );
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__set_default_capabilities"),
        &json!({ "capabilities": 5 }),
        &json!({ "capabilities": 7 }),
        |consent| SystemCmd::SetDefaultCapabilities {
            org: "org".into(),
            team: None,
            capabilities: 5,
            actor: "alice".into(),
            consent,
        },
    );
    assert_eq!(m.state.orgs.records["org"].default_capabilities, 5);
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__remove_team_member"),
        &json!({ "team": "t", "account": "bob" }),
        &json!({ "team": "t", "account": "alice" }),
        |consent| SystemCmd::RemoveTeamMember {
            org: "org".into(),
            team: "t".into(),
            account: "bob".into(),
            actor: "alice".into(),
            consent,
            subtree: true,
        },
    );
    // Leaving takes the leaver's own consent, not the owner's.
    let leave = |consent| SystemCmd::RemoveOrgMember {
        org: "org".into(),
        account: "bob".into(),
        actor: "bob".into(),
        consent,
    };
    let args = json!({ "account": "bob" });
    let c = consent(&mut alice, "org:org", "__remove_member", &args);
    assert!(m.run(leave(c)).is_err());
    needs_consent(
        &mut m,
        &mut bob,
        ("org:org", "__remove_member"),
        &args,
        &json!({ "account": "alice" }),
        leave,
    );
    assert!(!m.state.orgs.records["org"].members.contains_key("bob"));
}

/// An invite is minted with the actor's consent over its key and terms,
/// and redeemed only with a signature by the token's key, for the
/// account it names, once: a node that saw only the log cannot.
#[test]
fn invites_are_redeemed_with_the_tokens_key() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let token = "inv_secret";
    let key = crate::proof::invite_key(token);
    let invite: crate::types::Invite = serde_json::from_value(json!({
        "org": "org", "role": "member", "teams": [], "expiresAt": 100, "usesLeft": 2,
    }))
    .unwrap();
    let args = super::invite_args(&key, &invite);
    let mut admin = args.clone();
    admin["role"] = json!("admin");
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__create_invite"),
        &args,
        &admin,
        |consent| SystemCmd::CreateInvite {
            invite_key: key.clone(),
            invite: invite.clone(),
            actor: "alice".into(),
            consent,
            teams_seen: true,
        },
    );
    let redeem = |signature: String| SystemCmd::RedeemInvite {
        invite_key: key.clone(),
        account: "carol".into(),
        now: 10,
        signature,
        free_when_unchanged: true,
        clamp_grants: false,
        org: None,
        redeemer: None,
    };
    assert!(m.run(redeem(String::new())).is_err(), "no signature");
    let forged = crate::proof::sign_invite_redeem("inv_guess", "carol", 10);
    assert!(m.run(redeem(forged)).is_err(), "another token's key");
    let for_bob = crate::proof::sign_invite_redeem(token, "bob", 10);
    assert!(m.run(redeem(for_bob)).is_err(), "another account");
    let earlier = crate::proof::sign_invite_redeem(token, "carol", 9);
    assert!(m.run(redeem(earlier)).is_err(), "another time");
    assert!(!m.state.orgs.records["org"].members.contains_key("carol"));
    let real = crate::proof::sign_invite_redeem(token, "carol", 10);
    let _ok = m.run(redeem(real.clone())).unwrap();
    assert!(m.state.orgs.records["org"].members.contains_key("carol"));
    assert!(m.run(redeem(real)).is_err(), "replay");
    assert_eq!(m.state.orgs.invites[&key].uses_left, 1);
}

/// `account`'s redemption of `token` at `now`, as this release's API logs it.
fn redemption(token: &str, account: &str, now: u64) -> SystemCmd {
    SystemCmd::RedeemInvite {
        invite_key: crate::proof::invite_key(token),
        account: account.into(),
        now,
        signature: crate::proof::sign_invite_redeem(token, account, now),
        free_when_unchanged: true,
        clamp_grants: true,
        org: None,
        redeemer: None,
    }
}

/// The owner opening their own one-use link changes nothing for them, so
/// it spends nothing: the person it was made for still joins with it, and
/// only that redemption removes it. Before, the owner's spent the only
/// use and the invitee was told the invite was unknown.
#[test]
fn a_member_redeeming_an_invite_leaves_its_use_for_the_invitee() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    keep_invite(&mut m, "inv_link", "member", &[], 1);
    let key = crate::proof::invite_key("inv_link");
    let out = m.run(redemption("inv_link", "alice", 10)).unwrap();
    assert_eq!(out, json!({ "org": "org" }));
    assert_eq!(m.state.orgs.records["org"].members["alice"], OrgRole::Owner);
    assert_eq!(
        m.state.orgs.invites[&key].uses_left, 1,
        "the owner spent none"
    );
    // A member at the invite's role spends none either.
    let _same = m.run(redemption("inv_link", "bob", 11)).unwrap();
    assert_eq!(m.state.orgs.invites[&key].uses_left, 1, "bob spent none");
    let out = m.run(redemption("inv_link", "carol", 12)).unwrap();
    assert_eq!(out, json!({ "org": "org" }));
    assert_eq!(
        m.state.orgs.records["org"].members["carol"],
        OrgRole::Member
    );
    assert!(
        !m.state.orgs.invites.contains_key(&key),
        "the invitee used it up"
    );
    let e = m.run(redemption("inv_link", "carol", 13)).unwrap_err();
    assert_eq!(e, INVITE_GONE);
}

/// A member spends a use when the invite gives them something: a higher
/// role, or a team they are not in yet.
#[test]
fn a_member_spends_a_use_when_the_invite_raises_or_adds() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    keep_invite(&mut m, "inv_admin", "admin", &[], 2);
    let _ok = m.run(redemption("inv_admin", "bob", 10)).unwrap();
    assert_eq!(m.state.orgs.records["org"].members["bob"], OrgRole::Admin);
    let admin = crate::proof::invite_key("inv_admin");
    assert_eq!(m.state.orgs.invites[&admin].uses_left, 1, "a raised role");
    keep_invite(&mut m, "inv_team", "member", &["t"], 2);
    let _ok = m.run(redemption("inv_team", "bob", 11)).unwrap();
    assert!(m.state.orgs.records["org"].teams["t"]
        .members
        .contains_key("bob"));
    let team = crate::proof::invite_key("inv_team");
    assert_eq!(m.state.orgs.invites[&team].uses_left, 1, "an added team");
    // In the team now, and an admin: the same invite gives bob nothing.
    let _same = m.run(redemption("inv_team", "bob", 12)).unwrap();
    assert_eq!(m.state.orgs.invites[&team].uses_left, 1, "nothing new");
}

/// A redemption an earlier release logged (no `free_when_unchanged`)
/// replays as that release applied it: the owner's spends the only use
/// and removes the invite, so the invitee's later redemption is refused
/// on a replica that replays the log after a restart as on one that
/// applied it then.
#[test]
fn a_redemption_logged_before_free_redemptions_replays_as_it_did() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    keep_invite(&mut m, "inv_link", "member", &[], 1);
    let key = crate::proof::invite_key("inv_link");
    // The entry as rc.10 logged it: no flag.
    let logged = json!({
        "op": "redeemInvite", "args": {
        "invite_key": &key,
        "account": "alice",
        "now": 10,
        "signature": crate::proof::sign_invite_redeem("inv_link", "alice", 10) }
    });
    let old: SystemCmd = serde_json::from_value(logged).unwrap();
    let out = m.run(old).unwrap();
    assert_eq!(out, json!({ "org": "org" }));
    assert!(!m.state.orgs.invites.contains_key(&key), "spent, as it was");
    let e = m.run(redemption("inv_link", "carol", 11)).unwrap_err();
    assert_eq!(e, INVITE_GONE);
    assert!(!m.state.orgs.records["org"].members.contains_key("carol"));
    // This release logs the flag, so its entries replay the new rule.
    let new = serde_json::to_value(redemption("inv_link", "alice", 10)).unwrap();
    assert_eq!(new["args"]["free_when_unchanged"], json!(true), "{new}");
}

/// `proven_cluster` plus a restricted team `c` under `t`, bob with a
/// direct row in both, and an app `inapp` on `c`.
fn nested_teams() -> (SystemMachine, Soft, Soft) {
    let (mut m, alice, bob, _carol) = proven_cluster();
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o.teams.insert(
        "c".into(),
        serde_json::from_value(json!({
            "teamId": "c", "name": "C", "parent": "t", "join": "invite", "members": {}
        }))
        .unwrap(),
    );
    for team in ["t", "c"] {
        let _prev = o
            .teams
            .get_mut(team)
            .unwrap()
            .members
            .insert("bob".into(), false);
    }
    let _prev = m.state.apps.records.insert(
        "inapp".into(),
        serde_json::from_value(json!({
            "appId": "inapp", "name": "inapp", "group": 3, "bundle": "b1",
            "owner": "alice", "org": "org", "grants": [{ "kind": "team", "team": "c" }],
            "replicas": [1, 2, 3], "createdAt": 0
        }))
        .unwrap(),
    );
    (m, alice, bob)
}

/// A removal from a team takes the direct rows below it too.
#[test]
fn a_team_removal_takes_the_rows_below_it() {
    let (mut m, mut alice, _bob) = nested_teams();
    let c = consent(
        &mut alice,
        "org:org",
        "__remove_team_member",
        &json!({ "team": "t", "account": "bob" }),
    );
    let _ok = m
        .run(SystemCmd::RemoveTeamMember {
            org: "org".into(),
            team: "t".into(),
            account: "bob".into(),
            actor: "alice".into(),
            consent: c,
            subtree: true,
        })
        .unwrap();
    let o = &m.state.orgs.records["org"];
    assert!(!o.in_team("bob", "t") && !o.in_team("bob", "c"));
    assert!(!m
        .state
        .may_reach_self(&m.state.apps.records["inapp"], Some("bob")));
}

/// Deleting a team that holds apps needs the deleter's passkey over
/// exactly those apps; one without apps goes without it.
#[test]
fn deleting_a_team_with_apps_needs_consent_over_them() {
    let (mut m, mut alice, _bob) = nested_teams();
    let delete = |team: &str, consent| SystemCmd::DeleteTeam {
        org: "org".into(),
        team: team.into(),
        actor: "alice".into(),
        consent,
        apps_need_consent: true,
        keep_apps: false,
    };
    assert_eq!(
        m.run(delete("t", serde_json::Value::Null)).unwrap_err(),
        DELETE_TEAM_NEEDS_CONSENT
    );
    let fewer = consent(
        &mut alice,
        "org:org",
        "__delete_team",
        &json!({ "team": "t", "apps": [] }),
    );
    assert!(m.run(delete("t", fewer)).is_err(), "another list of apps");
    let real = consent(
        &mut alice,
        "org:org",
        "__delete_team",
        &json!({ "team": "t", "apps": ["inapp"] }),
    );
    let out = m.run(delete("t", real)).unwrap();
    assert_eq!(out["apps"], json!(["inapp"]));
    assert!(!m.state.apps.records.contains_key("inapp"));

    let (mut m, _alice, _bob) = nested_teams();
    let _gone = m.state.apps.records.remove("inapp");
    let out = m.run(delete("c", serde_json::Value::Null)).unwrap();
    assert_eq!(out["apps"], json!([]));
}

/// Below admin, an invite names only teams the inviter sees, whatever
/// INVITE_MEMBERS they hold organization-wide.
#[test]
fn an_invite_names_only_teams_the_inviter_sees() {
    let (mut m, _alice, mut bob) = nested_teams();
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o.teams.insert(
        "x".into(),
        serde_json::from_value(json!({
            "teamId": "x", "name": "X", "join": "invite", "members": {}
        }))
        .unwrap(),
    );
    let _prev = o
        .capabilities
        .insert("bob".into(), crate::types::caps::INVITE_MEMBERS);
    let mint = |m: &mut SystemMachine, bob: &mut Soft, token: &str, team: &str| {
        let key = crate::proof::invite_key(token);
        let invite: crate::types::Invite = serde_json::from_value(json!({
            "org": "org", "role": "member", "teams": [team], "expiresAt": 100, "usesLeft": 1,
        }))
        .unwrap();
        let c = consent(
            bob,
            "org:org",
            "__create_invite",
            &super::invite_args(&key, &invite),
        );
        m.run(SystemCmd::CreateInvite {
            invite_key: key,
            invite,
            actor: "bob".into(),
            consent: c,
            teams_seen: true,
        })
    };
    assert!(
        mint(&mut m, &mut bob, "inv_t", "t").is_ok(),
        "a team he is in"
    );
    assert_eq!(
        mint(&mut m, &mut bob, "inv_x", "x").unwrap_err(),
        "an invite names only teams the inviter sees"
    );
}

/// Commands an earlier release logged, without this release's flags,
/// replay as that release applied them: a team removal takes one row, an
/// invite skips the sight check, a team deletion needs no passkey. The
/// entries this release logs carry the flags.
#[test]
fn team_commands_logged_before_these_rules_replay_as_they_did() {
    let (mut m, mut alice, mut bob) = nested_teams();
    let c = consent(
        &mut alice,
        "org:org",
        "__remove_team_member",
        &json!({ "team": "t", "account": "bob" }),
    );
    let old: SystemCmd = serde_json::from_value(json!({
        "op": "removeTeamMember", "args": { "org": "org", "team": "t", "account": "bob",
        "actor": "alice", "consent": c }
    }))
    .unwrap();
    let _ok = m.run(old).unwrap();
    assert!(
        m.state.orgs.records["org"].in_team("bob", "c"),
        "the row below stays"
    );

    let _prev = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .capabilities
        .insert("bob".into(), crate::types::caps::INVITE_MEMBERS);
    let key = crate::proof::invite_key("inv_old");
    let invite: crate::types::Invite = serde_json::from_value(json!({
        "org": "org", "role": "member", "teams": ["t"], "expiresAt": 100, "usesLeft": 1,
    }))
    .unwrap();
    let c = consent(
        &mut bob,
        "org:org",
        "__create_invite",
        &super::invite_args(&key, &invite),
    );
    let old: SystemCmd = serde_json::from_value(json!({
        "op": "createInvite", "args": { "invite_key": key, "invite": invite, "actor": "bob",
        "consent": c }
    }))
    .unwrap();
    let _ok = m.run(old).unwrap();
    assert!(m.state.orgs.invites.contains_key(&key), "minted as it was");

    let old: SystemCmd = serde_json::from_value(json!({
        "op": "deleteTeam", "args": { "org": "org", "team": "t", "actor": "alice" }
    }))
    .unwrap();
    let out = m.run(old).unwrap();
    assert_eq!(out["apps"], json!(["inapp"]), "deleted without a passkey");

    let new = |cmd: SystemCmd| serde_json::to_value(cmd).unwrap();
    let removal = new(SystemCmd::RemoveTeamMember {
        org: "org".into(),
        team: "t".into(),
        account: "bob".into(),
        actor: "alice".into(),
        consent: serde_json::Value::Null,
        subtree: true,
    });
    assert_eq!(removal["args"]["subtree"], json!(true), "{removal}");
    let deletion = new(SystemCmd::DeleteTeam {
        org: "org".into(),
        team: "t".into(),
        actor: "alice".into(),
        consent: serde_json::Value::Null,
        apps_need_consent: true,
        keep_apps: false,
    });
    assert_eq!(
        deletion["args"]["apps_need_consent"],
        json!(true),
        "{deletion}"
    );
}

/// From the `RequireCurrentRules` mark on, team commands apply under this
/// release's rules whatever flags the entry carries: a removal takes the
/// rows below, an invite names only teams its inviter sees, a deletion
/// that takes apps needs the passkey, and a redemption that changes
/// nothing spends no use.
#[test]
fn team_commands_after_the_current_rules_mark_apply_under_them() {
    let (mut m, mut alice, mut bob) = nested_teams();
    m.index = 10;
    let _ok = m.run(SystemCmd::RequireCurrentRules).unwrap();
    m.index = 11;
    let c = consent(
        &mut alice,
        "org:org",
        "__remove_team_member",
        &json!({ "team": "t", "account": "bob" }),
    );
    let old: SystemCmd = serde_json::from_value(json!({
        "op": "removeTeamMember", "args": { "org": "org", "team": "t", "account": "bob",
        "actor": "alice", "consent": c }
    }))
    .unwrap();
    let _ok = m.run(old).unwrap();
    assert!(
        !m.state.orgs.records["org"].in_team("bob", "c"),
        "the row below goes too"
    );

    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o.teams.insert(
        "x".into(),
        serde_json::from_value(json!({
            "teamId": "x", "name": "X", "join": "invite", "members": {}
        }))
        .unwrap(),
    );
    let _prev = o
        .capabilities
        .insert("bob".into(), crate::types::caps::INVITE_MEMBERS);
    let key = crate::proof::invite_key("inv_old");
    let invite: crate::types::Invite = serde_json::from_value(json!({
        "org": "org", "role": "member", "teams": ["x"], "expiresAt": 100, "usesLeft": 1,
    }))
    .unwrap();
    let c = consent(
        &mut bob,
        "org:org",
        "__create_invite",
        &super::invite_args(&key, &invite),
    );
    let old: SystemCmd = serde_json::from_value(json!({
        "op": "createInvite", "args": { "invite_key": key, "invite": invite, "actor": "bob",
        "consent": c }
    }))
    .unwrap();
    assert_eq!(
        m.run(old).unwrap_err(),
        "an invite names only teams the inviter sees"
    );

    let old: SystemCmd = serde_json::from_value(json!({
        "op": "deleteTeam", "args": { "org": "org", "team": "t", "actor": "alice" }
    }))
    .unwrap();
    assert_eq!(m.run(old).unwrap_err(), DELETE_TEAM_NEEDS_CONSENT);
    assert!(m.state.apps.records.contains_key("inapp"));

    keep_invite(&mut m, "inv_link", "member", &[], 1);
    let key = crate::proof::invite_key("inv_link");
    let old: SystemCmd = serde_json::from_value(json!({
        "op": "redeemInvite", "args": {
        "invite_key": &key,
        "account": "alice",
        "now": 10,
        "signature": crate::proof::sign_invite_redeem("inv_link", "alice", 10) }
    }))
    .unwrap();
    let _ok = m.run(old).unwrap();
    assert_eq!(
        m.state.orgs.invites[&key].uses_left, 1,
        "left for the invitee"
    );
}

/// An account an organization's app names (its owner, an `account`
/// grant) reaches it, and receives its events, only while a member.
#[test]
fn an_org_app_is_reached_only_by_current_members() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let listed: AppRecord = serde_json::from_value(json!({
        "appId": "dm", "name": "dm", "group": 4, "bundle": "b1", "owner": "bob",
        "org": "org", "grants": [{ "kind": "account", "account": "alice" }, { "kind": "account", "account": "bob" }, { "kind": "account", "account": "carol" }],
        "replicas": [1, 2, 3], "createdAt": 0
    }))
    .unwrap();
    let s = &m.state;
    assert!(s.may_reach_self(&listed, Some("alice")) && s.may_reach_self(&listed, Some("bob")));
    assert!(
        !s.may_reach_self(&listed, Some("carol")),
        "listed, never a member"
    );
    let _gone = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .remove("bob");
    let s = &m.state;
    assert!(
        !s.may_reach_self(&listed, Some("bob")),
        "listed owner, removed"
    );
    assert!(!s.receives_self(&listed, &Audience::All, Some("alice"), Some("bob")));
    assert!(s.receives_self(&listed, &Audience::All, Some("bob"), Some("alice")));
    // In its owner's personal organization, the list alone decides.
    let personal = AppRecord {
        org: p("bob"),
        ..listed
    };
    assert!(m.state.may_reach_self(&personal, Some("carol")));
}

/// An instance only named people reach (a DM, a private channel) of a package with an
/// app team in its organization is reached only by those who reach the
/// app team, its owner too: a person out of Chat is out of its DMs. An
/// instance of a package with no app team there keeps its list alone. A
/// `ScopeApps` an earlier release logged (no `accounts_in_app_team`)
/// finds who reaches such an instance as that release did.
#[test]
fn an_accounts_instance_is_reached_only_through_its_app_team() {
    let dm = |id: &str, bundle: &str| -> AppRecord {
        serde_json::from_value(json!({
            "appId": id, "name": id, "group": 7, "bundle": bundle, "owner": "carol",
            "org": "org",
            "grants": [{ "kind": "account", "account": "alice" }, { "kind": "account", "account": "bob" }, { "kind": "account", "account": "carol" }, { "kind": "account", "account": "dave" }],
            "replicas": [1, 2, 3], "createdAt": 0
        }))
        .unwrap()
    };
    let fresh = || {
        let (mut m, _alice, _bob, _carol) = proven_cluster();
        chat_org(&mut m);
        let _prev = m.state.apps.records.insert("dm".into(), dm("dm", "bc"));
        m
    };
    let m = fresh();
    let chat = m.state.apps.records["dm"].clone();
    let s = &m.state;
    assert!(s.may_reach_self(&chat, Some("alice")) && s.may_reach_self(&chat, Some("bob")));
    assert!(
        !s.may_reach_self(&chat, Some("carol")),
        "the owner, out of Chat"
    );
    assert!(
        !s.may_reach_self(&chat, Some("dave")),
        "listed, out of Chat"
    );
    assert!(!s.receives_self(&chat, &Audience::All, Some("bob"), Some("dave")));
    // No app team for its package: the list alone, as before.
    let raw = dm("raw", "b1");
    assert!(s.may_reach_self(&raw, Some("carol")) && s.may_reach_self(&raw, Some("dave")));

    // Moving the DM onto Chat's team gives rows to who reaches it: Alice and Bob.
    let scope = SystemCmd::ScopeApps {
        org: "org".into(),
        apps: Some(vec![super::ScopeApp {
            package: "com.chat".into(),
            name: None,
            instances: Some(vec!["dm".into()]),
            join: None,
            keep: None,
            child_teams: None,
        }]),
        shared: None,
        nonce: "n".into(),
        actor: "alice".into(),
        consent: Value::Null,
        member_child_teams: true,
        all_apps_rows: true,
        by_release: true,
    };
    let rows = |m: &SystemMachine| -> Vec<String> {
        m.state.orgs.records["org"].teams["chat"]
            .members
            .keys()
            .cloned()
            .collect()
    };
    let mut m = fresh();
    let _ok = m.run_authorized(scope).unwrap();
    assert_eq!(rows(&m), ["alice", "bob"]);
}

/// Two packages ship one component (`bc`): a `ScopeApps` puts each
/// instance in the app team of the package its release names. One an
/// earlier release logged (no `by_release`) replays as that release
/// judged it, by the bundle's record (Chat's): both instances on Chat's
/// team, Notes' made empty.
#[test]
fn scoping_judges_an_instance_by_its_release_and_old_entries_by_the_bundle() {
    let instance = |id: &str, package: &str| -> AppRecord {
        serde_json::from_value(json!({
            "appId": id, "name": id, "group": 7, "bundle": "bc", "owner": "alice",
            "org": "org", "grants": [{ "kind": "org" }], "replicas": [1, 2, 3],
            "createdAt": 0, "release": { "package": package, "version": "1.0.0" }
        }))
        .unwrap()
    };
    let fresh = || {
        let (mut m, _alice, _bob, _carol) = proven_cluster();
        chat_org(&mut m);
        let mut notes = m.state.packages.records["com.chat"].clone();
        "com.notes".clone_into(&mut notes.name);
        let _prev = m.state.packages.records.insert("com.notes".into(), notes);
        for (id, package) in [("c1", "com.chat"), ("n1", "com.notes")] {
            let _prev = m
                .state
                .apps
                .records
                .insert(id.into(), instance(id, package));
        }
        m
    };
    let scope = |flag: bool| SystemCmd::ScopeApps {
        org: "org".into(),
        apps: Some(
            ["com.chat", "com.notes"]
                .map(|package| super::ScopeApp {
                    package: package.into(),
                    name: None,
                    instances: None,
                    join: None,
                    keep: None,
                    child_teams: None,
                })
                .to_vec(),
        ),
        shared: None,
        nonce: "n".into(),
        actor: "alice".into(),
        consent: Value::Null,
        member_child_teams: true,
        all_apps_rows: true,
        by_release: flag,
    };
    // The team each instance is on after the step.
    let teams = |m: &SystemMachine| -> Vec<Option<String>> {
        ["c1", "n1"]
            .map(|id| {
                let team = m.state.apps.records[id].access.the_team()?;
                m.state.orgs.records["org"].teams[team]
                    .app_package()
                    .map(str::to_owned)
            })
            .to_vec()
    };
    let mut m = fresh();
    let _ok = m.run_authorized(scope(true)).unwrap();
    assert_eq!(
        teams(&m),
        [Some("com.chat".to_owned()), Some("com.notes".to_owned())]
    );
    let mut m = fresh();
    let _ok = m.run_authorized(scope(false)).unwrap();
    assert_eq!(
        teams(&m),
        [Some("com.chat".to_owned()), Some("com.chat".to_owned())]
    );
    // Such an entry reads without the flag and writes as it was logged.
    let old = serde_json::to_value(scope(false)).unwrap();
    assert!(old["args"].get("by_release").is_none(), "{old}");
    let read: SystemCmd = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap(), old);
    assert_eq!(
        serde_json::to_value(scope(true)).unwrap()["args"]["by_release"],
        json!(true)
    );
}

/// An app team made before its default held `CREATE_CHILD_TEAM` gets it
/// only when an admin says so (`ScopeApps` with a package's
/// `childTeams`), never on replay or as a side effect: a step without it
/// leaves the default and the rows as they are. Naming it decides that
/// team alone, as `join` does, so another open app team stays open.
#[test]
fn an_older_app_team_gets_child_teams_when_an_admin_turns_them_on() {
    use crate::types::caps;

    let (mut m, _alice, _bob, _carol) = proven_cluster();
    chat_org(&mut m);
    let o = m.state.orgs.records.get_mut("org").unwrap();
    // Chat's team as an earlier release made it: inviting, no channels;
    // Carol's row, added one by one, holds what it got then.
    let chat = o.teams.get_mut("chat").unwrap();
    chat.default_capabilities = Some(caps::INVITE_MEMBERS);
    let _prev = chat.members.insert("carol".into(), false);
    let _prev = chat
        .capabilities
        .insert("carol".into(), caps::INVITE_MEMBERS);
    let _prev = o.teams.insert(
        "blocks".into(),
        serde_json::from_value(json!({
            "teamId": "blocks", "name": "Blocks", "join": "everyone",
            "members": { "alice": true },
            "metadata": { "app": { "package": "com.blocks" } }
        }))
        .unwrap(),
    );
    let scope = |child_teams: Option<bool>| SystemCmd::ScopeApps {
        org: "org".into(),
        apps: Some(vec![super::ScopeApp {
            package: "com.chat".into(),
            name: None,
            instances: Some(vec![]),
            join: None,
            keep: None,
            child_teams,
        }]),
        // Absent, a step without `childTeams` would close every app
        // team here (there are two): this one keeps Blocks open.
        shared: child_teams.is_none().then_some(false),
        nonce: "n".into(),
        actor: "alice".into(),
        consent: Value::Null,
        member_child_teams: true,
        all_apps_rows: true,
        by_release: true,
    };
    let channel = |id: &str, who: &str| SystemCmd::CreateTeam {
        org: "org".into(),
        team_id: id.into(),
        name: id.into(),
        parent: Some("chat".into()),
        join: TeamJoin::Invite,
        actor: who.into(),
        member_child_teams: true,
    };
    let default =
        |m: &SystemMachine| m.state.orgs.records["org"].teams["chat"].default_capabilities;
    let refused = "not allowed to create this team";

    // Without it (as every entry before it): the default stays, and
    // Bob and Carol, in Chat, make no channel.
    let _ok = m.run_authorized(scope(None)).unwrap();
    assert_eq!(default(&m), Some(caps::INVITE_MEMBERS));
    for who in ["bob", "carol"] {
        assert_eq!(m.run_authorized(channel(who, who)), Err(refused.into()));
    }

    // Turned on, the step names Chat alone: both make one (Carol by her
    // own row too), and Blocks stays open.
    let _ok = m.run_authorized(scope(Some(true))).unwrap();
    let both = caps::INVITE_MEMBERS | caps::CREATE_CHILD_TEAM;
    assert_eq!(default(&m), Some(both));
    let o = &m.state.orgs.records["org"];
    assert_eq!(o.teams["chat"].capabilities["carol"], both);
    assert_eq!(o.teams["blocks"].join, TeamJoin::Everyone);
    for who in ["bob", "carol"] {
        let id = format!("{who}1");
        let _ok = m.run_authorized(channel(&id, who)).unwrap();
    }

    // Turned off again: no more.
    let _ok = m.run_authorized(scope(Some(false))).unwrap();
    assert_eq!(default(&m), Some(caps::INVITE_MEMBERS));
    for who in ["bob", "carol"] {
        let id = format!("{who}2");
        assert_eq!(m.run_authorized(channel(&id, who)), Err(refused.into()));
    }

    // An earlier release's entry carries no `childTeams`, and one
    // without it is logged as before.
    let logged: super::ScopeApp = serde_json::from_value(json!({ "package": "com.chat" })).unwrap();
    assert_eq!(logged.child_teams, None);
    assert_eq!(
        serde_json::to_value(&logged).unwrap(),
        json!({ "package": "com.chat" })
    );
}

/// A standing grant of every app added later is the owner's or an
/// admin's: set on a member with their passkey consent over exactly
/// that, once, and minted on an invite only by them. Redeeming such an
/// invite gives it (and is a change, so it spends a use even for a
/// member at the invite's role); removal from the organization ends it.
/// An invite without it is consented to in the bytes it was before.
#[test]
fn every_app_added_later_is_an_admins_to_give() {
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let set = |actor: &str, account: &str, on: bool, consent: Value| SystemCmd::SetAllApps {
        org: "org".into(),
        account: account.into(),
        all_apps: on,
        actor: actor.into(),
        consent,
    };
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__set_all_apps"),
        &super::all_apps_args("bob", true),
        &super::all_apps_args("bob", false),
        |c| set("alice", "bob", true, c),
    );
    assert!(m.state.orgs.records["org"].all_apps.contains("bob"));
    assert_eq!(
        m.run_unproven(set("bob", "bob", false, Value::Null)),
        Err(super::ONLY_ADMINS_ALL_APPS.into())
    );
    assert!(m
        .run_unproven(set("alice", "carol", true, Value::Null))
        .is_err());
    let _ok = m
        .run_unproven(set("alice", "bob", false, Value::Null))
        .unwrap();
    assert!(m.state.orgs.records["org"].all_apps.is_empty());

    // Invites: only an admin's carries it, and only then is it named.
    let invite = |all_apps: bool| -> crate::types::Invite {
        serde_json::from_value(json!({
            "org": "org", "role": "member", "expiresAt": 100, "usesLeft": 2,
            "allApps": all_apps,
        }))
        .unwrap()
    };
    assert!(super::invite_args("k", &invite(false))
        .get("allApps")
        .is_none());
    assert_eq!(super::invite_args("k", &invite(true))["allApps"], true);
    let create = |actor: &str, token: &str| SystemCmd::CreateInvite {
        invite_key: crate::proof::invite_key(token),
        invite: invite(true),
        actor: actor.into(),
        consent: Value::Null,
        teams_seen: true,
    };
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o
        .capabilities
        .insert("bob".into(), crate::types::caps::INVITE_MEMBERS);
    assert_eq!(
        m.run_unproven(create("bob", "by-bob")),
        Err(super::ONLY_ADMINS_ALL_APPS.into())
    );
    let _ok = m.run_unproven(create("alice", "all")).unwrap();
    // Bob, a member already, redeems it: a change, so a use is spent.
    let _ok = m.run_unproven(redemption("all", "bob", 1)).unwrap();
    let key = crate::proof::invite_key("all");
    assert_eq!(m.state.orgs.invites[&key].uses_left, 1);
    assert!(m.state.orgs.records["org"].all_apps.contains("bob"));
    // Again: nothing changes, nothing is spent.
    let _ok = m.run_unproven(redemption("all", "bob", 2)).unwrap();
    assert_eq!(m.state.orgs.invites[&key].uses_left, 1);
    // Removed from the organization, the grant goes with them.
    let _ok = m
        .run_unproven(SystemCmd::RemoveOrgMember {
            org: "org".into(),
            account: "bob".into(),
            actor: "alice".into(),
            consent: Value::Null,
        })
        .unwrap();
    assert!(m.state.orgs.records["org"].all_apps.is_empty());
    let back = serde_json::to_value(&m.state.orgs.records["org"]).unwrap();
    assert!(back.get("allApps").is_none(), "{back}");
}

/// Each app team made from now on gives a row to the members who get
/// every app added later, whoever else it names: one `ScopeApps` makes
/// (closed with an empty list, too), one a move makes in the target, and
/// a team marked as an app team (unless they were removed from it). An
/// app team already there gets nobody. The same entries as an earlier
/// release logged them (no `all_apps_rows`) replay filling no such rows.
#[test]
fn a_new_app_team_gives_its_all_apps_members_a_row() {
    let fresh = || {
        let (mut m, _alice, _bob, _carol) = proven_cluster();
        chat_org(&mut m);
        let s = &mut m.state;
        let _prev = s.packages.bundles.insert(
            "bn".into(),
            serde_json::from_value(json!({
                "hash": "bn", "size": 1, "uploadedBy": "alice",
                "package": { "package": "com.notes", "version": "1.0.0" }
            }))
            .unwrap(),
        );
        let _prev = s.packages.records.insert(
            "com.notes".into(),
            serde_json::from_value(json!({
                "name": "com.notes", "signerId": "did:key:zN", "owner": "alice",
                "versions": { "1.0.0": {
                    "version": "1.0.0", "mpk": "00", "mpkSize": 1, "source": "upload",
                    "services": { "": "bn" }, "installedBy": "alice", "installedAt": 0
                } }
            }))
            .unwrap(),
        );
        let _prev = s.apps.records.insert(
            "notes".into(),
            serde_json::from_value(json!({
                "appId": "notes", "name": "notes", "group": 8, "bundle": "bn",
                "owner": "alice", "org": "org", "grants": [{ "kind": "org" }],
                "replicas": [1, 2, 3], "createdAt": 0
            }))
            .unwrap(),
        );
        let _new = s
            .orgs
            .records
            .get_mut("org")
            .unwrap()
            .all_apps
            .insert("dave".into());
        m
    };
    let closed = |package: &str, flag: bool| SystemCmd::ScopeApps {
        org: "org".into(),
        apps: Some(vec![super::ScopeApp {
            package: package.into(),
            name: None,
            instances: None,
            join: Some(TeamJoin::Invite),
            keep: Some(Vec::new()),
            child_teams: None,
        }]),
        shared: None,
        nonce: "n".into(),
        actor: "alice".into(),
        consent: Value::Null,
        member_child_teams: true,
        all_apps_rows: flag,
        by_release: true,
    };
    for flag in [true, false] {
        let mut m = fresh();
        let out = m.run_unproven(closed("com.notes", flag)).unwrap();
        let team = out["teams"][0]["teamId"].as_str().unwrap().to_owned();
        let s = &m.state;
        let t = &s.orgs.records["org"].teams[&team];
        assert_eq!(t.join, TeamJoin::Invite);
        assert_eq!(t.members.contains_key("dave"), flag, "{flag}");
        assert_eq!(
            s.may_reach_self(&s.apps.records["notes"], Some("dave")),
            flag,
            "{flag}"
        );
        assert!(!s.may_reach_self(&s.apps.records["notes"], Some("carol")));
    }
    // Chat's team was there already: closing it again adds nobody.
    let mut m = fresh();
    let app = {
        let mut a = (*m.state.apps.records)["notes"].clone();
        a.app_id = "chat".into();
        a.bundle = "bc".into();
        a
    };
    let _instance = m.state.apps.records.insert("chat".into(), app);
    let _ok = m.run_unproven(closed("com.chat", true)).unwrap();
    assert!(!m.state.orgs.records["org"].teams["chat"]
        .members
        .contains_key("dave"));

    // A team marked as an app team now.
    let mark = |team: &str, flag: bool| SystemCmd::UpdateTeam {
        org: "org".into(),
        team: team.into(),
        name: None,
        join: None,
        parent: None,
        metadata: Some(json!({ "app": { "package": "com.notes" } })),
        actor: "alice".into(),
        all_apps_rows: flag,
        close_drops_below: true,
    };
    for flag in [true, false] {
        let mut m = fresh();
        let _ok = m.run_unproven(mark("t", flag)).unwrap();
        let t = &m.state.orgs.records["org"].teams["t"];
        assert_eq!(t.members.contains_key("dave"), flag, "{flag}");
    }
    let mut m = fresh();
    let _new = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .teams
        .get_mut("t")
        .unwrap()
        .removed
        .insert("dave".into());
    let _ok = m.run_unproven(mark("t", true)).unwrap();
    assert!(!m.state.orgs.records["org"].teams["t"]
        .members
        .contains_key("dave"));

    // A move into an organization makes its app team there.
    for flag in [true, false] {
        let (mut m, _alice, _bob) = moving();
        let target = m.state.orgs.records.get_mut("new").unwrap();
        let _prev = target.members.insert("bob".into(), OrgRole::Member);
        let _prev = target.members.insert("carol".into(), OrgRole::Member);
        let _new = target.all_apps.insert("carol".into());
        let mut cmd = move_app("oa", "new", "alice", false, Value::Null);
        if let SystemCmd::MoveApp { all_apps_rows, .. } = &mut cmd {
            *all_apps_rows = flag;
        }
        let out = m.run_unproven(cmd).unwrap();
        let team = out["grants"][0]["team"].as_str().unwrap();
        let t = &m.state.orgs.records["new"].teams[team];
        assert_eq!(t.members.contains_key("carol"), flag, "{flag}");
        assert!(t.members.contains_key("bob"), "the owner, as before");
    }
    // As an earlier release logged them, without the flag: left out.
    let back = serde_json::to_value(closed("com.notes", false)).unwrap();
    assert!(back.get("all_apps_rows").is_none(), "{back}");
}

/// `org` (alice its owner, bob, carol and dave members) with Chat's
/// restricted app team (alice its lead, bob in it) and a release of
/// `com.chat` whose WASM is `bc`.
fn chat_org(m: &mut SystemMachine) {
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o.members.insert("carol".into(), OrgRole::Member);
    let _prev = o.members.insert("dave".into(), OrgRole::Member);
    let _prev = o.teams.insert(
        "chat".into(),
        serde_json::from_value(json!({
            "teamId": "chat", "name": "Chat", "join": "invite",
            "members": { "alice": true, "bob": false },
            "metadata": { "app": { "package": "com.chat" } }
        }))
        .unwrap(),
    );
    let _prev = m.state.packages.bundles.insert(
        "bc".into(),
        serde_json::from_value(json!({
            "hash": "bc", "size": 1, "uploadedBy": "alice",
            "package": { "package": "com.chat", "version": "1.0.0" }
        }))
        .unwrap(),
    );
    let _prev = m.state.packages.records.insert(
        "com.chat".into(),
        serde_json::from_value(json!({
            "name": "com.chat", "signerId": "did:key:zC", "owner": "alice",
            "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": "00", "mpkSize": 1, "source": "upload",
                "services": { "": "bc" }, "installedBy": "alice", "installedAt": 0
            } }
        }))
        .unwrap(),
    );
}

/// A member who writes a team whose default capabilities hold
/// `CREATE_CHILD_TEAM` (an app team's) creates a restricted team below
/// it and leads it; never an open one, never from a read-only row,
/// without the capability, outside the team, or in an entry an earlier
/// release logged. Removed from the parent, they leave the child too.
#[test]
fn a_member_of_a_team_creates_a_private_team_below_it() {
    use crate::types::{caps, TeamJoin};

    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o.members.insert("carol".into(), OrgRole::Member);
    let t = o.teams.get_mut("t").unwrap();
    let _prev = t.members.insert("bob".into(), false);
    t.default_capabilities = Some(caps::CREATE_CHILD_TEAM);
    let create = |id: &str, who: &str, join: TeamJoin, flag: bool| SystemCmd::CreateTeam {
        org: "org".into(),
        team_id: id.into(),
        name: id.into(),
        parent: Some("t".into()),
        join,
        actor: who.into(),
        member_child_teams: flag,
    };
    let refused = "not allowed to create this team";
    assert_eq!(
        m.run_authorized(create("old", "bob", TeamJoin::Invite, false)),
        Err(refused.into()),
        "as logged before"
    );
    assert_eq!(
        m.run_authorized(create("open", "bob", TeamJoin::Everyone, true)),
        Err(refused.into())
    );
    assert_eq!(
        m.run_authorized(create("c", "carol", TeamJoin::Invite, true)),
        Err(refused.into()),
        "not in the team"
    );
    let _ok = m
        .run_authorized(create("dm", "bob", TeamJoin::Invite, true))
        .unwrap();
    let o = &m.state.orgs.records["org"];
    assert_eq!(o.teams["dm"].parent.as_deref(), Some("t"));
    assert!(o.manages_team("bob", "dm") && !o.manages_team("bob", "t"));

    // Read-only, or without the capability: no.
    let t = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .teams
        .get_mut("t")
        .unwrap();
    let _new = t.read_only.insert("bob".into());
    assert_eq!(
        m.run_authorized(create("ro", "bob", TeamJoin::Invite, true)),
        Err(refused.into())
    );
    let t = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .teams
        .get_mut("t")
        .unwrap();
    let _was = t.read_only.remove("bob");
    t.default_capabilities = Some(caps::INVITE_MEMBERS);
    assert_eq!(
        m.run_authorized(create("nocap", "bob", TeamJoin::Invite, true)),
        Err(refused.into())
    );

    // Removed from the parent, Bob is out of the team he made below it.
    let _ok = m
        .run_authorized(SystemCmd::RemoveTeamMember {
            org: "org".into(),
            team: "t".into(),
            account: "bob".into(),
            actor: "alice".into(),
            consent: Value::Null,
            subtree: true,
        })
        .unwrap();
    let o = &m.state.orgs.records["org"];
    assert!(!o.in_team("bob", "dm") && !o.manages_team("bob", "dm"));
}

/// Closing an open team with a plain `UpdateTeam` takes, from whoever
/// loses it (in it by inheritance alone), their rows in the teams below
/// it, as a removal from the team does; whoever keeps it (a direct row)
/// keeps them. An `UpdateTeam` an earlier release logged (no
/// `close_drops_below`) replays keeping every row, as it did.
#[test]
fn closing_a_team_takes_the_rows_below_of_whoever_loses_it() {
    let fresh = || {
        let (mut m, _alice, _bob, _carol) = proven_cluster();
        let o = m.state.orgs.records.get_mut("org").unwrap();
        let _prev = o.members.insert("carol".into(), OrgRole::Member);
        let _prev = o.teams.insert(
            "chat".into(),
            serde_json::from_value(json!({
                "teamId": "chat", "name": "Chat", "join": "everyone",
                "members": { "alice": true, "bob": false }
            }))
            .unwrap(),
        );
        // Carol, in Chat by inheritance, leads a private channel below
        // it that Bob is in.
        let _prev = o.teams.insert(
            "dm".into(),
            serde_json::from_value(json!({
                "teamId": "dm", "name": "dm", "join": "invite", "parent": "chat",
                "members": { "carol": true, "bob": false }
            }))
            .unwrap(),
        );
        m
    };
    let close = |flag: bool| SystemCmd::UpdateTeam {
        org: "org".into(),
        team: "chat".into(),
        name: None,
        join: Some(TeamJoin::Invite),
        parent: None,
        metadata: None,
        actor: "alice".into(),
        all_apps_rows: true,
        close_drops_below: flag,
    };
    let mut m = fresh();
    assert!(m.state.orgs.records["org"].in_team("carol", "chat"));
    let _ok = m.run_authorized(close(true)).unwrap();
    let o = &m.state.orgs.records["org"];
    assert!(!o.in_team("carol", "chat"));
    assert!(!o.in_team("carol", "dm") && !o.manages_team("carol", "dm"));
    assert!(o.in_team("bob", "dm"), "Bob keeps Chat, and the channel");
    assert!(!o.teams["chat"].removed.contains("carol"), "not barred");

    // As logged before: the rows below stay.
    let mut m = fresh();
    let _ok = m.run_authorized(close(false)).unwrap();
    let o = &m.state.orgs.records["org"];
    assert!(!o.in_team("carol", "chat") && o.in_team("carol", "dm"));
    let logged: SystemCmd = serde_json::from_value(json!({
        "op": "updateTeam", "args": { "org": "org", "team": "chat", "join": "invite",
        "actor": "alice" }
    }))
    .unwrap();
    assert!(matches!(
        logged,
        SystemCmd::UpdateTeam {
            close_drops_below: false,
            ..
        }
    ));
}

/// One account's rows in several teams in one entry, with one passkey
/// consent over exactly those rows: each team judged as its own
/// `SetTeamMember` (or `RemoveTeamMember`) would be, and the whole batch
/// refused, nothing changed, when any one is. A batch names 1 to
/// `MAX_TEAM_BATCH` teams, each once.
#[test]
fn one_accounts_rows_in_several_teams_are_set_and_taken_at_once() {
    use super::{TeamRow, MAX_TEAM_BATCH};
    use crate::types::TeamRole;

    let (mut m, mut alice, mut bob, _carol) = proven_cluster();
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o.members.insert("carol".into(), OrgRole::Member);
    for (id, parent) in [("chat", None), ("blocks", None), ("dm", Some("chat"))] {
        let _prev = o.teams.insert(
            id.into(),
            serde_json::from_value(json!({
                "teamId": id, "name": id, "join": "invite", "parent": parent,
                "members": { "bob": true }
            }))
            .unwrap(),
        );
    }
    let row = |team: &str, role: Option<TeamRole>| TeamRow {
        team: team.into(),
        role,
        capabilities: None,
    };
    let set = |actor: &str, teams: Vec<TeamRow>| SystemCmd::SetTeamMembers {
        org: "org".into(),
        account: "carol".into(),
        teams,
        actor: actor.into(),
        consent: Value::Null,
    };
    let remove = |actor: &str, teams: &[&str]| SystemCmd::RemoveTeamMembers {
        org: "org".into(),
        account: "carol".into(),
        teams: teams.iter().map(|t| (*t).to_owned()).collect(),
        actor: actor.into(),
        consent: Value::Null,
    };
    let rows = |m: &SystemMachine| -> Vec<String> {
        let o = &m.state.orgs.records["org"];
        ["t", "chat", "blocks", "dm"]
            .into_iter()
            .filter(|t| o.teams[*t].members.contains_key("carol"))
            .map(str::to_owned)
            .collect()
    };

    // Bob leads Chat and Blocks, not `t`: a batch naming `t` is refused
    // whole, though the other two would be his to set.
    let refused = set(
        "bob",
        vec![row("chat", None), row("blocks", None), row("t", None)],
    );
    assert_eq!(
        m.run_authorized(refused),
        Err("not allowed to manage this team".into())
    );
    assert!(rows(&m).is_empty(), "nothing set");
    for (teams, why) in [
        (vec![], "name at least one team"),
        (
            vec![row("chat", None), row("chat", None)],
            "a team is named twice",
        ),
        (
            (0..=MAX_TEAM_BATCH)
                .map(|i| row(&format!("t{i}"), None))
                .collect(),
            "too many teams in one step",
        ),
        (vec![row("nope", None)], "no such team"),
    ] {
        assert_eq!(m.run_authorized(set("alice", teams)), Err(why.into()));
    }
    // Not a member of the organization: no row anywhere.
    let mut outsider = set("alice", vec![row("chat", None)]);
    if let SystemCmd::SetTeamMembers { account, .. } = &mut outsider {
        *account = "erin".into();
    }
    assert_eq!(
        m.run_authorized(outsider),
        Err("only organization members join teams".into())
    );

    // With one passkey consent over exactly the rows: all three at once.
    let teams = vec![
        row("chat", None),
        row("blocks", Some(TeamRole::ReadOnly)),
        row("dm", Some(TeamRole::Lead)),
    ];
    let args = super::team_members_args("carol", &teams);
    let mut fewer = teams.clone();
    let _last = fewer.pop();
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__set_team_members"),
        &args,
        &super::team_members_args("carol", &fewer),
        |consent| SystemCmd::SetTeamMembers {
            org: "org".into(),
            account: "carol".into(),
            teams: teams.clone(),
            actor: "alice".into(),
            consent,
        },
    );
    assert_eq!(rows(&m), ["chat", "blocks", "dm"]);
    let o = &m.state.orgs.records["org"];
    assert_eq!(o.team_role("carol", "blocks"), Some(TeamRole::ReadOnly));
    assert!(o.manages_team("carol", "dm") && !o.manages_team("carol", "chat"));

    // Taking them: Bob may not take her from `t`, so nothing goes.
    let _ok = m
        .run_authorized(set("alice", vec![row("t", None)]))
        .unwrap();
    assert_eq!(
        m.run_authorized(remove("bob", &["chat", "t"])),
        Err("not allowed to manage this team".into())
    );
    assert_eq!(rows(&m), ["t", "chat", "blocks", "dm"]);
    // Out of Chat and Blocks with one consent: the channel below Chat
    // goes too, and `t` stays.
    needs_consent(
        &mut m,
        &mut bob,
        ("org:org", "__remove_team_members"),
        &super::remove_team_members_args("carol", &["chat".into(), "blocks".into()]),
        &super::remove_team_members_args("carol", &["chat".into()]),
        |consent| SystemCmd::RemoveTeamMembers {
            org: "org".into(),
            account: "carol".into(),
            teams: vec!["chat".into(), "blocks".into()],
            actor: "bob".into(),
            consent,
        },
    );
    assert_eq!(rows(&m), ["t"]);
    let o = &m.state.orgs.records["org"];
    assert!(o.teams["chat"].removed.contains("carol"));
    // She leaves `t` herself, in a batch of one.
    let _ok = m.run_authorized(remove("carol", &["t"])).unwrap();
    assert!(rows(&m).is_empty());
}

/// `APPROVE_RELEASES`: the owner and admins hold it (as `MANAGE_APPLICATION`),
/// a member only when granted organization-wide; a team grant, a guest,
/// someone outside, a revoked grant and a removed member do not.
#[test]
fn approving_releases_is_a_capability() {
    use crate::types::caps::APPROVE_RELEASES;
    let mut m = SystemMachine::default();
    let _ok = m.run_unproven(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob", "carol", "dave", "erin", "frank", "gina"] {
        let _ok = m.run_unproven(account(who)).unwrap();
    }
    let mut o = org(
        &[
            ("alice", "owner"),
            ("bob", "member"),
            ("carol", "member"),
            ("dave", "admin"),
            ("frank", "member"),
            ("gina", "guest"),
        ],
        &[("bob", APPROVE_RELEASES), ("gina", APPROVE_RELEASES)],
        &["2.0.0"],
    );
    let _prev = o.teams.insert(
        "t".into(),
        serde_json::from_value(json!({
            "teamId": "t", "name": "T", "join": "invite",
            "members": { "frank": false }, "capabilities": { "frank": APPROVE_RELEASES }
        }))
        .unwrap(),
    );
    let _prev = m.state.orgs.records.insert("org".into(), o);

    for (actor, may) in [
        ("alice", true),
        ("dave", true),
        ("bob", true),
        ("carol", false),
        ("frank", false),
        ("gina", false),
        ("erin", false),
    ] {
        assert_eq!(
            m.state.approves_releases("org", actor),
            may,
            "{actor} holds it"
        );
        let r = m.run_unproven(approve("org", &format!("2.1.{}", actor.len()), actor));
        assert_eq!(r.is_ok(), may, "{actor} approving: {r:?}");
    }
    assert_eq!(
        m.state.release_approvers("org"),
        vec!["alice".to_owned(), "bob".into(), "dave".into()]
    );

    // Revoked: refused at apply, whatever the API saw before.
    let _ok = m
        .run_unproven(SystemCmd::SetCapabilities {
            org: "org".into(),
            team: None,
            account: "bob".into(),
            capabilities: 0,
            actor: "alice".into(),
            consent: serde_json::Value::Null,
        })
        .unwrap();
    assert!(m.run_unproven(approve("org", "2.2.0", "bob")).is_err());
    // Removed: gone with the membership.
    let _ok = m
        .run_unproven(SystemCmd::SetCapabilities {
            org: "org".into(),
            team: None,
            account: "bob".into(),
            capabilities: APPROVE_RELEASES,
            actor: "alice".into(),
            consent: serde_json::Value::Null,
        })
        .unwrap();
    let _ok = m
        .run_unproven(SystemCmd::RemoveOrgMember {
            org: "org".into(),
            account: "bob".into(),
            actor: "dave".into(),
            consent: serde_json::Value::Null,
        })
        .unwrap();
    assert!(m.run_unproven(approve("org", "2.2.0", "bob")).is_err());

    // An account's personal organization's releases stay its own.
    let own = SystemCmd::SetReleaseApproval {
        scope: ReleaseScope::Org { org: p("erin") },
        version: "2.4.0".into(),
        approved: true,
        actor: "erin".into(),
        consent: serde_json::Value::Null,
        standing: None,
    };
    let _ok = m.run_unproven(own).unwrap();
    assert!(m.state.orgs.records[&p("erin")]
        .approved_releases
        .contains("2.4.0"));

    // Where the operator holds release approvals, nobody in an org does.
    let mut m = SystemMachine::default();
    let _ok = m.run_unproven(genesis(all(Authority::Operator))).unwrap();
    let _ok = m.run_unproven(account("alice")).unwrap();
    let _prev = m
        .state
        .orgs
        .records
        .insert("org".into(), org(&[("alice", "owner")], &[], &["2.0.0"]));
    assert!(!m.state.approves_releases("org", "alice"));
    assert!(m.run_unproven(approve("org", "2.1.0", "alice")).is_err());
}

/// Deleting an organization drops the keys bound to it: an organization
/// created later under the same id is not their publisher, and each key
/// keeps its generation, so the signature that bound it stays spent.
#[test]
fn a_deleted_organization_takes_its_publisher_bindings_with_it() {
    let (key, signer) = publisher_key(7);
    let mut m = publishing(&signer, "owner");
    let _ok = m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 0, "pam"))
        .unwrap();
    let _ok = m
        .run_unproven(SystemCmd::DeleteOrg {
            org: "pub".into(),
            actor: "pam".into(),
            consent: Value::Null,
            at: 0,
        })
        .unwrap();
    let _ok = m
        .run_unproven(SystemCmd::CreateOrg {
            org_id: "pub".into(),
            name: "pub".into(),
            actor: "dan".into(),
            release: None,
            recovery_key: None,
            at: 0,
            name_fits: true,
            personal: false,
            app_team: None,
            capabilities: None,
        })
        .unwrap();
    assert_eq!(m.state.publisher_of_signer(&signer), None);
    let p1 = PackageRef {
        package: "p".into(),
        version: "1.0.0".into(),
        service: None,
        compute: false,
    };
    assert_eq!(m.state.publisher_of(Some(&p1)), None);
    assert_eq!(m.state.binding_generation(&signer), 1);
    assert!(m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 0, "dan"))
        .is_err());
    let _ok = m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 1, "dan"))
        .unwrap();
    assert_eq!(
        m.state.publisher_of_signer(&signer),
        Some(&"pub".to_owned())
    );
    assert_eq!(m.state.binding_generation(&signer), 2);
}

/// Invites, teams and default-capability entries from before app teams
/// read with no creator, no team default and the organization's default,
/// and write the bytes they did.
#[test]
fn invites_teams_and_default_caps_from_before_app_teams_read_and_write_as_before() {
    let invite = json!({
        "org": "o", "role": "member", "teams": ["t"], "expiresAt": 9, "usesLeft": 2
    });
    let read: crate::types::Invite = serde_json::from_value(invite.clone()).unwrap();
    assert!(read.created_by.is_empty());
    assert_eq!(read.created_at, 0);
    assert_eq!(serde_json::to_value(&read).unwrap(), invite);

    let team = json!({
        "teamId": "t", "name": "chat", "parent": null, "join": "everyone",
        "members": { "a": true }, "readOnly": [], "capabilities": {},
        "metadata": { "app": { "package": "com.chat" } }, "removed": []
    });
    let read: crate::types::Team = serde_json::from_value(team.clone()).unwrap();
    assert_eq!(read.default_capabilities, None);
    assert_eq!(read.app_package(), Some("com.chat"));
    assert_eq!(serde_json::to_value(&read).unwrap(), team);

    let cmd = json!({
        "op": "setDefaultCapabilities", "args": { "org": "o", "capabilities": 4,
        "actor": "a", "consent": null }
    });
    let read: SystemCmd = serde_json::from_value(cmd.clone()).unwrap();
    assert!(matches!(
        read,
        SystemCmd::SetDefaultCapabilities { team: None, .. }
    ));
    assert_eq!(serde_json::to_value(&read).unwrap(), cmd);
    // Its consent states what it did before.
    assert_eq!(
        super::default_capabilities_args(None, 4),
        json!({ "capabilities": 4 })
    );
}

#[test]
fn a_scope_apps_from_before_a_per_app_join_reads_writes_and_consents_as_before() {
    let cmd = json!({
        "op": "scopeApps", "args": { "org": "o", "apps": [{ "package": "com.chat" }],
        "shared": true, "nonce": "n", "actor": "a", "consent": null }
    });
    let read: SystemCmd = serde_json::from_value(cmd.clone()).unwrap();
    let SystemCmd::ScopeApps { apps, shared, .. } = &read else {
        panic!("{read:?}");
    };
    let apps = apps.as_deref().unwrap();
    assert_eq!((apps[0].join, apps[0].keep.as_ref()), (None, None));
    assert_eq!(serde_json::to_value(&read).unwrap(), cmd);
    assert_eq!(
        super::scope_apps_args(Some(apps), *shared),
        json!({ "apps": [{ "package": "com.chat" }], "shared": true })
    );
}

/// A consent-page `createOrg` asked from an app's frontend: the organization
/// and that package's app team in one entry, open (standalone), the creator
/// its lead and its members able to make channels below it; the team's id
/// comes from the org's, so every replica makes the same one.
#[test]
fn an_organization_made_from_an_app_starts_with_its_app_team() {
    use crate::types::{caps, OrgMode};

    let package = |m: &mut SystemMachine| {
        let _prev = m.state.packages.records.insert(
            "com.chat".into(),
            serde_json::from_value(json!({
                "name": "com.chat", "signerId": "did:key:z", "owner": "alice",
                "versions": { "1.0.0": {
                    "version": "1.0.0", "mpk": "m", "mpkSize": 1, "source": "upload",
                    "services": { "": "b" }, "installedBy": "alice", "installedAt": 0,
                    "metadata": { "name": "Chat" }
                } }
            }))
            .unwrap(),
        );
    };
    let create = |id: &str, app_team: Option<&str>| SystemCmd::CreateOrg {
        org_id: id.into(),
        name: "Acme".into(),
        actor: "alice".into(),
        release: None,
        recovery_key: None,
        at: 0,
        name_fits: true,
        personal: false,
        app_team: app_team.map(str::to_owned),
        capabilities: None,
    };
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let (mut other, _a, _b, _c) = proven_cluster();
    package(&mut m);
    package(&mut other);

    let made = m.run_unproven(create("acme", Some("com.chat"))).unwrap();
    let again = other
        .run_unproven(create("acme", Some("com.chat")))
        .unwrap();
    assert_eq!(made, again, "every replica makes the same team");
    let team_id = made["teamId"].as_str().unwrap().to_owned();
    assert_eq!(made["orgId"], json!("acme"));
    let o = &m.state.orgs.records["acme"];
    assert_eq!(o.mode(), OrgMode::Standalone);
    let t = o.app_team("com.chat").expect("the app team");
    assert_eq!(t.team_id, team_id);
    assert_eq!(t.name, "Chat");
    assert_eq!(t.join, TeamJoin::Everyone);
    assert_eq!(t.members.get("alice"), Some(&true), "the creator leads it");
    assert_eq!(
        t.default_capabilities,
        Some(caps::INVITE_MEMBERS | caps::CREATE_CHILD_TEAM)
    );

    // An unknown package takes nothing: no organization either.
    assert!(m.run_unproven(create("ghost", Some("com.ghost"))).is_err());
    assert!(!m.state.orgs.records.contains_key("ghost"));

    // Without it the entry and the organization are as before.
    let plain = create("plain", None);
    let entry = serde_json::to_value(&plain).unwrap();
    assert!(entry.get("app_team").is_none(), "{entry}");
    assert_eq!(m.run_unproven(plain).unwrap(), json!({ "orgId": "plain" }));
    assert_eq!(m.state.orgs.records["plain"].mode(), OrgMode::Legacy);
}

/// A `CreateOrg` naming `capabilities` sets the organization's member default
/// in the same entry (with or without an app team), so every replica applies
/// it alike; without it the entry, the default and an earlier release's log
/// entry are as before.
#[test]
fn an_organization_created_with_capabilities_sets_its_member_default() {
    use crate::types::caps;

    let wanted = caps::CREATE_APP | caps::INVITE_MEMBERS | caps::JOIN_OPEN_TEAMS;
    let create = |id: &str, capabilities: Option<u32>| SystemCmd::CreateOrg {
        org_id: id.into(),
        name: "Acme".into(),
        actor: "alice".into(),
        release: None,
        recovery_key: None,
        at: 0,
        name_fits: true,
        personal: false,
        app_team: None,
        capabilities,
    };
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let (mut other, _a, _b, _c) = proven_cluster();

    let _ok = m.run_unproven(create("acme", Some(wanted))).unwrap();
    let _ok = other.run_unproven(create("acme", Some(wanted))).unwrap();
    assert_eq!(m.state.orgs.records["acme"].default_capabilities, wanted);
    assert_eq!(
        serde_json::to_value(&m.state.orgs.records["acme"]).unwrap(),
        serde_json::to_value(&other.state.orgs.records["acme"]).unwrap(),
        "every replica applies it alike"
    );

    // Zero is a choice too: members hold nothing by default.
    let _ok = m.run_unproven(create("none", Some(0))).unwrap();
    assert_eq!(m.state.orgs.records["none"].default_capabilities, 0);

    // Absent: the default is what a new organization holds, and the entry
    // does not name the field.
    let plain = create("plain", None);
    let entry = serde_json::to_value(&plain).unwrap();
    assert!(entry.get("capabilities").is_none(), "{entry}");
    assert!(plain.features().is_empty());
    let _ok = m.run_unproven(plain).unwrap();
    assert_eq!(
        m.state.orgs.records["plain"].default_capabilities,
        caps::DEFAULT
    );

    // An entry an earlier release logged has no field and replays unchanged.
    let old: SystemCmd = serde_json::from_value(json!({
        "op": "createOrg", "args": { "org_id": "old", "name": "N", "actor": "alice", "release": null }
    }))
    .unwrap();
    assert!(matches!(
        old,
        SystemCmd::CreateOrg {
            capabilities: None,
            ..
        }
    ));
    let _ok = m.run_unproven(old).unwrap();
    assert_eq!(
        m.state.orgs.records["old"].default_capabilities,
        caps::DEFAULT
    );
}

/// `actor` mints an invite of `org` under `token` carrying `capabilities`,
/// with their passkey's consent over exactly those terms.
fn mint_with_capabilities(
    m: &mut SystemMachine,
    pk: &mut Soft,
    actor: &str,
    token: &str,
    capabilities: Option<u32>,
) -> Result<serde_json::Value, super::Rejection> {
    let key = crate::proof::invite_key(token);
    let mut invite: crate::types::Invite = serde_json::from_value(json!({
        "org": "org", "role": "member", "expiresAt": 100, "usesLeft": 2,
    }))
    .unwrap();
    invite.capabilities = capabilities;
    let c = consent(
        pk,
        "org:org",
        "__create_invite",
        &super::invite_args(&key, &invite),
    );
    m.run(SystemCmd::CreateInvite {
        invite_key: key,
        invite,
        actor: actor.into(),
        consent: c,
        teams_seen: true,
    })
}

/// An invite carrying capabilities gives a new member exactly those bits as
/// their own setting; one without leaves them on the organization's default,
/// and a member already in keeps what they have.
#[test]
fn an_invite_carrying_capabilities_gives_them_to_a_new_member() {
    use crate::types::caps;

    let granted = caps::CREATE_APP | caps::INVITE_MEMBERS | caps::MANAGE_METADATA;
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let _ok = mint_with_capabilities(&mut m, &mut alice, "alice", "inv_c", Some(granted)).unwrap();
    let _ok = mint_with_capabilities(&mut m, &mut alice, "alice", "inv_p", None).unwrap();
    let key = crate::proof::invite_key("inv_c");
    assert_eq!(m.state.orgs.invites[&key].capabilities, Some(granted));

    // An existing member redeeming it keeps their own setting.
    let _same = m.run(redemption("inv_c", "bob", 10)).unwrap();
    assert!(!m.state.orgs.records["org"].capabilities.contains_key("bob"));

    let _ok = m.run(redemption("inv_c", "carol", 11)).unwrap();
    let o = &m.state.orgs.records["org"];
    assert_eq!(o.capabilities["carol"], granted);
    assert_eq!(o.org_caps("carol"), granted);

    // Without capabilities the member is on the default, as before.
    let _gone = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .remove("carol");
    let _gone = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .capabilities
        .remove("carol");
    let _ok = m.run(redemption("inv_p", "carol", 12)).unwrap();
    let o = &m.state.orgs.records["org"];
    assert!(!o.capabilities.contains_key("carol"));
    assert_eq!(o.org_caps("carol"), o.default_capabilities);
}

/// Below admin, an invite grants only a subset of what its creator holds, so
/// every node refuses an over-grant alike; an admin may grant any bits.
#[test]
fn an_invite_never_grants_capabilities_its_creator_lacks() {
    use crate::types::caps;

    let (mut m, _alice, mut bob, _carol) = proven_cluster();
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o
        .capabilities
        .insert("bob".into(), caps::INVITE_MEMBERS | caps::CREATE_APP);

    let over = caps::CREATE_APP | caps::MANAGE_MEMBERS;
    assert_eq!(
        mint_with_capabilities(&mut m, &mut bob, "bob", "inv_over", Some(over)).unwrap_err(),
        super::CANNOT_GRANT_UNHELD.to_owned()
    );
    assert!(!m
        .state
        .orgs
        .invites
        .contains_key(&crate::proof::invite_key("inv_over")));
    let _ok =
        mint_with_capabilities(&mut m, &mut bob, "bob", "inv_ok", Some(caps::CREATE_APP)).unwrap();
    let _ok = mint_with_capabilities(&mut m, &mut bob, "bob", "inv_none", Some(0)).unwrap();

    let _prev = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Admin);
    let _ok = mint_with_capabilities(&mut m, &mut bob, "bob", "inv_admin", Some(over)).unwrap();
}

/// An invite from before the field has none and writes without it; the
/// consent names it only when it is given.
#[test]
fn an_invite_without_capabilities_reads_writes_and_is_consented_as_before() {
    let old: crate::types::Invite = serde_json::from_value(json!({
        "org": "org", "role": "member", "expiresAt": 1, "usesLeft": 1,
    }))
    .unwrap();
    assert_eq!(old.capabilities, None);
    assert!(serde_json::to_value(&old)
        .unwrap()
        .get("capabilities")
        .is_none());
    assert!(super::invite_args("k", &old).get("capabilities").is_none());
    let mut with = old;
    with.capabilities = Some(3);
    assert_eq!(super::invite_args("k", &with)["capabilities"], json!(3));
    assert_eq!(
        serde_json::to_value(&with).unwrap()["capabilities"],
        json!(3)
    );
}

/// What a creator no longer holds is not handed out by their invite: the
/// bits are clamped at redeem to what the creator may grant now, and a
/// creator who left the organization grants no member-specific bits.
#[test]
fn an_invite_redeems_at_most_what_its_creator_may_grant_now() {
    use crate::types::caps;

    let wide = caps::CREATE_APP | caps::MANAGE_MEMBERS | caps::INVITE_MEMBERS;
    let minted = |token: &str| {
        let (mut m, _alice, mut bob, _carol) = proven_cluster();
        let o = m.state.orgs.records.get_mut("org").unwrap();
        let _prev = o.members.insert("bob".into(), OrgRole::Admin);
        let _ok = mint_with_capabilities(&mut m, &mut bob, "bob", token, Some(wide)).unwrap();
        m
    };

    // Demoted to a member holding one of the bits.
    let mut m = minted("inv_d");
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o.members.insert("bob".into(), OrgRole::Member);
    let _prev = o.capabilities.insert("bob".into(), caps::CREATE_APP);
    let _ok = m.run(redemption("inv_d", "carol", 10)).unwrap();
    assert_eq!(
        m.state.orgs.records["org"].capabilities["carol"],
        caps::CREATE_APP
    );

    // Stripped of every capability.
    let mut m = minted("inv_s");
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o.members.insert("bob".into(), OrgRole::Member);
    let _prev = o.capabilities.insert("bob".into(), 0);
    let _ok = m.run(redemption("inv_s", "carol", 10)).unwrap();
    assert_eq!(m.state.orgs.records["org"].capabilities["carol"], 0);

    // Still an admin: all of it.
    let mut m = minted("inv_a");
    let _ok = m.run(redemption("inv_a", "carol", 10)).unwrap();
    assert_eq!(m.state.orgs.records["org"].capabilities["carol"], wide);

    // Removed from the organization: the default applies.
    let mut m = minted("inv_r");
    let _gone = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .remove("bob");
    let _ok = m.run(redemption("inv_r", "carol", 10)).unwrap();
    assert!(!m.state.orgs.records["org"]
        .capabilities
        .contains_key("carol"));
}

/// Bits no capability has are refused in the new fields, in the log too.
#[test]
fn capability_bits_outside_the_defined_set_are_refused() {
    use crate::types::caps;

    let unknown = caps::CREATE_APP | (1 << 20);
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let create = SystemCmd::CreateOrg {
        org_id: "bad".into(),
        name: "Bad".into(),
        actor: "alice".into(),
        release: None,
        recovery_key: None,
        at: 0,
        name_fits: true,
        personal: false,
        app_team: None,
        capabilities: Some(unknown),
    };
    assert_eq!(
        m.run_unproven(create).unwrap_err(),
        super::UNKNOWN_CAPABILITIES
    );
    assert!(!m.state.orgs.records.contains_key("bad"));
    assert_eq!(
        mint_with_capabilities(&mut m, &mut alice, "alice", "inv_bad", Some(unknown)).unwrap_err(),
        super::UNKNOWN_CAPABILITIES
    );
    let _ok =
        mint_with_capabilities(&mut m, &mut alice, "alice", "inv_ok", Some(caps::DEFINED)).unwrap();
}

/// With an app team and capabilities in one entry both apply, and a refused
/// app team leaves no organization behind.
#[test]
fn an_organization_with_an_app_team_and_capabilities_is_all_or_nothing() {
    use crate::types::caps;

    let create = |id: &str, package: &str| SystemCmd::CreateOrg {
        org_id: id.into(),
        name: "Acme".into(),
        actor: "alice".into(),
        release: None,
        recovery_key: None,
        at: 0,
        name_fits: true,
        personal: false,
        app_team: Some(package.into()),
        capabilities: Some(caps::INVITE_MEMBERS),
    };
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let _prev = m.state.packages.records.insert(
        "com.chat".into(),
        serde_json::from_value(json!({
            "name": "com.chat", "signerId": "did:key:z", "owner": "alice",
            "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": "m", "mpkSize": 1, "source": "upload",
                "services": { "": "b" }, "installedBy": "alice", "installedAt": 0,
                "metadata": { "name": "Chat" }
            } }
        }))
        .unwrap(),
    );
    let _ok = m.run_unproven(create("acme", "com.chat")).unwrap();
    let o = &m.state.orgs.records["acme"];
    assert_eq!(o.default_capabilities, caps::INVITE_MEMBERS);
    assert!(o.app_team("com.chat").is_some());

    assert!(m.run_unproven(create("ghost", "com.ghost")).is_err());
    assert!(!m.state.orgs.records.contains_key("ghost"));
}

/// A member already in the organization keeps their own capabilities when
/// they redeem an invite that carries others.
#[test]
fn an_existing_member_redeeming_a_capability_invite_keeps_their_own() {
    use crate::types::caps;

    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .capabilities
        .insert("bob".into(), caps::CREATE_TEAM);
    let _ok = mint_with_capabilities(&mut m, &mut alice, "alice", "inv_c", Some(caps::CREATE_APP))
        .unwrap();
    let _ok = m.run(redemption("inv_c", "bob", 10)).unwrap();
    assert_eq!(
        m.state.orgs.records["org"].capabilities["bob"],
        caps::CREATE_TEAM
    );
}

/// An invite's `all_apps` grant stands at redeem only while its creator is
/// still an owner or admin; an entry logged without the flag keeps granting
/// as minted, so every replica of an older log agrees.
#[test]
fn an_all_apps_invite_grants_only_while_its_creator_is_still_an_admin() {
    let minted = |token: &str| {
        let (mut m, _alice, _bob, _carol) = proven_cluster();
        let o = m.state.orgs.records.get_mut("org").unwrap();
        let _prev = o.members.insert("bob".into(), OrgRole::Admin);
        let invite: crate::types::Invite = serde_json::from_value(json!({
            "org": "org", "role": "member", "expiresAt": 100, "usesLeft": 1,
            "allApps": true, "createdBy": "bob", "capabilities": 3,
        }))
        .unwrap();
        let _prev = m
            .state
            .orgs
            .invites
            .insert(crate::proof::invite_key(token), invite);
        m
    };

    let mut m = minted("inv_a");
    let _ok = m.run(redemption("inv_a", "carol", 10)).unwrap();
    assert!(
        m.state.orgs.records["org"].all_apps.contains("carol"),
        "still admin"
    );

    let mut m = minted("inv_d");
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Member);
    let _ok = m.run(redemption("inv_d", "carol", 10)).unwrap();
    assert!(
        !m.state.orgs.records["org"].all_apps.contains("carol"),
        "demoted"
    );
    // Both clamps at once: bob holds only the default, create-apps is gone.
    assert_eq!(
        m.state.orgs.records["org"].capabilities["carol"],
        3 & m.state.orgs.records["org"].default_capabilities
    );
    assert!(
        m.state.orgs.records["org"].members.contains_key("carol"),
        "joined"
    );

    let mut m = minted("inv_r");
    let _gone = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .remove("bob");
    let _ok = m.run(redemption("inv_r", "carol", 10)).unwrap();
    assert!(
        !m.state.orgs.records["org"].all_apps.contains("carol"),
        "removed"
    );
    assert!(!m.state.orgs.records["org"]
        .capabilities
        .contains_key("carol"));

    // As an earlier release logged it: no flag, granted as minted.
    let mut m = minted("inv_o");
    let _gone = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .remove("bob");
    let old: SystemCmd = serde_json::from_value(json!({
        "op": "redeemInvite", "args": { "invite_key": crate::proof::invite_key("inv_o"),
        "account": "carol", "now": 10,
        "signature": crate::proof::sign_invite_redeem("inv_o", "carol", 10) }
    }))
    .unwrap();
    assert!(old.features().is_empty());
    let _ok = m.run(old).unwrap();
    assert!(m.state.orgs.records["org"].all_apps.contains("carol"));
    assert_eq!(
        redemption("inv_o", "carol", 10).features(),
        [super::cluster_version::Feature::InviteCapabilities]
    );
}

/// A creator still in the organization with no capability row of their own
/// grants what the organization's default gives them.
#[test]
fn an_invite_is_clamped_to_the_default_when_its_creator_has_no_row() {
    use crate::types::caps;

    let (mut m, _alice, mut bob, _carol) = proven_cluster();
    let o = m.state.orgs.records.get_mut("org").unwrap();
    o.default_capabilities = caps::INVITE_MEMBERS | caps::CREATE_APP;
    assert!(!o.capabilities.contains_key("bob"));
    let _ok = mint_with_capabilities(
        &mut m,
        &mut bob,
        "bob",
        "inv_c",
        Some(caps::INVITE_MEMBERS | caps::CREATE_APP),
    )
    .unwrap();
    m.state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .default_capabilities = caps::CREATE_APP;
    let _ok = m.run(redemption("inv_c", "carol", 10)).unwrap();
    assert_eq!(
        m.state.orgs.records["org"].capabilities["carol"],
        caps::CREATE_APP
    );
}

/// Once the logged cluster version reaches the release that clamps an
/// `all_apps` grant, every redemption is clamped whatever its entry's flag
/// says; before, an unflagged entry grants as minted. Read from state at
/// apply, so every replica agrees at each log position.
#[test]
fn the_all_apps_clamp_follows_the_logged_cluster_version() {
    let minted = |version: Option<&str>| {
        let (mut m, _alice, _bob, _carol) = proven_cluster();
        *m.state.cluster_version = version.map(str::to_owned);
        let o = m.state.orgs.records.get_mut("org").unwrap();
        let _prev = o.members.insert("bob".into(), OrgRole::Member);
        let invite: crate::types::Invite = serde_json::from_value(json!({
            "org": "org", "role": "member", "expiresAt": 100, "usesLeft": 1,
            "allApps": true, "createdBy": "bob",
        }))
        .unwrap();
        let _prev = m
            .state
            .orgs
            .invites
            .insert(crate::proof::invite_key("inv_v"), invite);
        m
    };
    let unflagged = || -> SystemCmd {
        serde_json::from_value(json!({
            "op": "redeemInvite", "args": { "invite_key": crate::proof::invite_key("inv_v"),
            "account": "carol", "now": 10,
            "signature": crate::proof::sign_invite_redeem("inv_v", "carol", 10) }
        }))
        .unwrap()
    };
    for (version, clamped) in [
        (None, false),
        (Some("1.0.0-rc.28"), false),
        (Some("1.0.0-rc.29"), true),
        (Some("1.0.0-rc.30"), true),
    ] {
        let mut m = minted(version);
        let _ok = m.run(unflagged()).unwrap();
        assert_eq!(
            m.state.orgs.records["org"].all_apps.contains("carol"),
            !clamped,
            "{version:?}"
        );
    }
}

/// `actor`'s `SetTeamMember` writing `account`'s row in `team` with
/// `capabilities`, with `pk`'s consent over exactly that.
fn team_row(
    pk: &mut Soft,
    team: &str,
    account: &str,
    capabilities: Option<u32>,
    actor: &str,
) -> SystemCmd {
    let c = consent(
        pk,
        "org:org",
        "__set_team_member",
        &json!({ "team": team, "account": account, "lead": false, "role": null,
                 "capabilities": capabilities }),
    );
    SystemCmd::SetTeamMember {
        org: "org".into(),
        team: team.into(),
        account: account.into(),
        lead: false,
        role: None,
        capabilities,
        actor: actor.into(),
        consent: c,
    }
}

/// `actor`'s `SetCapabilities` of `account`'s row in `team`.
fn team_caps(
    pk: &mut Soft,
    team: &str,
    account: &str,
    capabilities: u32,
    actor: &str,
) -> SystemCmd {
    let c = consent(
        pk,
        "org:org",
        "__set_capabilities",
        &json!({ "team": team, "account": account, "capabilities": capabilities }),
    );
    SystemCmd::SetCapabilities {
        org: "org".into(),
        team: Some(team.into()),
        account: account.into(),
        capabilities,
        actor: actor.into(),
        consent: c,
    }
}

/// `actor`'s `SetDefaultCapabilities` of `team`.
fn team_default(pk: &mut Soft, team: &str, capabilities: u32, actor: &str) -> SystemCmd {
    let c = consent(
        pk,
        "org:org",
        "__set_default_capabilities",
        &json!({ "team": team, "capabilities": capabilities }),
    );
    SystemCmd::SetDefaultCapabilities {
        org: "org".into(),
        team: Some(team.into()),
        capabilities,
        actor: actor.into(),
        consent: c,
    }
}

/// Regression: a member holding `MANAGE_MEMBERS` (org-wide, which
/// `Org::may` falls back to on a team without a row) wrote their own row into
/// a restricted team they could not see, with `MANAGE_APPLICATION` there, and
/// so managed its apps and could open them to `anyone`. From the logged
/// version that brings `heldTeamGrants`, below admin a row, a row's
/// capabilities and a team's default are set only on a team the actor sees
/// and grant only bits the actor holds organization-wide, as an invite's; an
/// entry logged before replays as it applied.
#[test]
fn a_team_row_grants_only_what_its_maker_holds_on_a_team_they_see() {
    use super::cluster_version::Feature;
    use crate::types::caps;

    let escalate = caps::MANAGE_MEMBERS | caps::MANAGE_APPLICATION;
    // Bob, a member, holds MANAGE_MEMBERS organization-wide; team `t` is closed
    // (`join: invite`) and he is not in it.
    let with_manage_members = |m: &mut SystemMachine| {
        let o = m.state.orgs.records.get_mut("org").unwrap();
        let _prev = o.capabilities.insert("bob".into(), caps::MANAGE_MEMBERS);
        assert!(!o.sees_team("bob", "t"));
    };

    // Before the version: the escalation applies, as an earlier release logged it.
    let (mut m, _alice, mut bob, _carol) = cluster_at(None);
    with_manage_members(&mut m);
    let _ok = m
        .run(team_row(&mut bob, "t", "bob", Some(escalate), "bob"))
        .unwrap();
    assert!(m.state.orgs.records["org"].in_team("bob", "t"));
    assert!(
        m.state.manages_apps_self("org", "bob", Some("t")),
        "the old rule"
    );

    // From it: a team he does not see is refused, and nothing is written.
    let (mut m, mut alice, mut bob, _carol) = cluster_at(Some(Feature::HeldTeamGrants.since()));
    with_manage_members(&mut m);
    assert_eq!(
        refused(
            &mut m,
            team_row(&mut bob, "t", "bob", Some(escalate), "bob")
        ),
        TEAM_NOT_SEEN
    );
    assert_eq!(
        refused(&mut m, team_row(&mut bob, "t", "bob", None, "bob")),
        TEAM_NOT_SEEN,
        "no row in a restricted team either"
    );
    assert!(!m.state.orgs.records["org"].in_team("bob", "t"));
    assert!(!m.state.manages_apps_self("org", "bob", Some("t")));

    // Once the owner puts him in `t` holding MANAGE_MEMBERS there, he still
    // grants no bit he lacks organization-wide: not to his own row, not
    // through the team's default, not to someone else.
    let _ok = m
        .run(team_row(
            &mut alice,
            "t",
            "bob",
            Some(caps::MANAGE_MEMBERS),
            "alice",
        ))
        .unwrap();
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .insert("carol".into(), OrgRole::Member);
    assert_eq!(
        refused(&mut m, team_caps(&mut bob, "t", "bob", escalate, "bob")),
        super::CANNOT_GRANT_UNHELD
    );
    assert_eq!(
        refused(
            &mut m,
            team_default(&mut bob, "t", caps::MANAGE_APPLICATION, "bob")
        ),
        super::CANNOT_GRANT_UNHELD
    );
    assert_eq!(
        refused(
            &mut m,
            team_row(&mut bob, "t", "carol", Some(escalate), "bob")
        ),
        super::CANNOT_GRANT_UNHELD
    );
    assert!(!m.state.manages_apps_self("org", "bob", Some("t")));
    assert!(!m.state.orgs.records["org"].in_team("carol", "t"));
    // What he holds he hands on, and an unknown bit is refused to anyone.
    let _ok = m
        .run(team_row(
            &mut bob,
            "t",
            "carol",
            Some(caps::MANAGE_MEMBERS),
            "bob",
        ))
        .unwrap();
    assert!(m.state.orgs.records["org"].in_team("carol", "t"));
    assert_eq!(
        refused(
            &mut m,
            team_caps(&mut alice, "t", "carol", 1 << 31, "alice")
        ),
        super::UNKNOWN_CAPABILITIES
    );
    // The owner grants any defined bit.
    let _ok = m
        .run(team_caps(&mut alice, "t", "carol", escalate, "alice"))
        .unwrap();
    assert!(m.state.manages_apps_self("org", "carol", Some("t")));
}

/// `bob`'s invite of `org` under `token`: `role`, `teams`, five uses.
fn bobs_invite(m: &mut SystemMachine, token: &str, role: &str, teams: &[&str]) {
    keep_invite(m, token, role, teams, 5);
    m.state
        .orgs
        .invites
        .get_mut(&crate::proof::invite_key(token))
        .unwrap()
        .created_by = "bob".into();
}

/// Regression: an organization invite clamped its capabilities to what
/// its creator holds at redemption, but not its role or teams, and removing
/// a member left their invites, so an admin about to be removed minted an
/// admin invite and came back as admin with it. From the logged version that
/// brings `inviteCreatorStanding`, a creator removed, demoted below the
/// invite's role, or no longer seeing a team it names gives nothing; an
/// entry logged before replays as it applied.
#[test]
fn a_removed_or_demoted_creators_invite_gives_nothing() {
    use super::cluster_version::Feature;

    let since = Feature::InviteCreatorStanding.since();
    // Bob was an admin, minted an admin invite naming the closed team `t`,
    // then was removed.
    let removed = |m: &mut SystemMachine| {
        bobs_invite(m, "inv_back", "admin", &["t"]);
        let _gone = m
            .state
            .orgs
            .records
            .get_mut("org")
            .unwrap()
            .members
            .remove("bob");
    };

    // Before the version he is back as admin, as an earlier release applied it.
    let (mut m, ..) = cluster_at(None);
    removed(&mut m);
    let _ok = m.run(redemption("inv_back", "bob", 10)).unwrap();
    assert_eq!(m.state.orgs.records["org"].members["bob"], OrgRole::Admin);

    // From it, neither he nor anyone else redeems it, and no use is spent.
    let (mut m, ..) = cluster_at(Some(since));
    removed(&mut m);
    let key = crate::proof::invite_key("inv_back");
    assert_eq!(
        refused(&mut m, redemption("inv_back", "bob", 10)),
        INVITE_CREATOR_LACKS
    );
    assert_eq!(
        refused(&mut m, redemption("inv_back", "carol", 11)),
        INVITE_CREATOR_LACKS
    );
    assert!(!m.state.orgs.records["org"].members.contains_key("bob"));
    assert!(!m.state.orgs.records["org"].members.contains_key("carol"));
    assert_eq!(m.state.orgs.invites[&key].uses_left, 5);

    // Demoted to member: his admin invite gives nothing, nor one naming a
    // team he does not see; a member invite naming none still works.
    let (mut m, ..) = cluster_at(Some(since));
    bobs_invite(&mut m, "inv_admin", "admin", &[]);
    bobs_invite(&mut m, "inv_team", "member", &["t"]);
    bobs_invite(&mut m, "inv_member", "member", &[]);
    assert_eq!(m.state.orgs.records["org"].members["bob"], OrgRole::Member);
    assert_eq!(
        refused(&mut m, redemption("inv_admin", "carol", 10)),
        INVITE_CREATOR_LACKS
    );
    assert_eq!(
        refused(&mut m, redemption("inv_team", "carol", 11)),
        INVITE_CREATOR_LACKS
    );
    let _ok = m.run(redemption("inv_member", "carol", 12)).unwrap();
    assert_eq!(
        m.state.orgs.records["org"].members["carol"],
        OrgRole::Member
    );

    // An admin who still is one gives what the invite says.
    let (mut m, ..) = cluster_at(Some(since));
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Admin);
    bobs_invite(&mut m, "inv_ok", "admin", &["t"]);
    let _ok = m.run(redemption("inv_ok", "carol", 10)).unwrap();
    assert_eq!(m.state.orgs.records["org"].members["carol"], OrgRole::Admin);
    assert!(m.state.orgs.records["org"].in_team("carol", "t"));
}

/// A tenant group's log is not root's, so it holds no cluster version or rule
/// marks of its own: `SyncTenantMarks` brings it to root's, the version only
/// rising and an index mark starting at the entry that sets it; root refuses it
/// ([design note](https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md)).
#[test]
fn a_tenant_takes_roots_marks_from_the_entry_that_syncs_them() {
    let mut root = SystemMachine::default();
    *root.state.cluster_version = Some("1.0.0".to_owned());
    *root.state.current_rules_from = Some(40);
    *root.state.expires_proofs = true;
    let mut tenant = SystemMachine::new(
        String::new(),
        super::shard::ShardId::Tenant("acme".to_owned()),
    );
    let sync = super::tenant_marks_lag("acme", &tenant.state, &root.state)
        .expect("a fresh tenant lags root");
    tenant.index = 7;
    tenant.run(sync).unwrap();
    assert_eq!(tenant.state.cluster_version.as_deref(), Some("1.0.0"));
    assert_eq!(tenant.state.current_rules_from, Some(7));
    assert!(tenant.state.holds_current_rules(7));
    assert!(*tenant.state.expires_proofs);
    assert!(tenant.state.session_proofs_from.is_none());
    assert!(super::tenant_marks_lag("acme", &tenant.state, &root.state).is_none());

    // A lower version never lowers it, and root does not take the command.
    tenant
        .run(SystemCmd::SyncTenantMarks {
            org: "acme".into(),
            cluster_version: Some("0.9.0".into()),
            current_rules: false,
            session_proofs: false,
            attributes_by_release: false,
            expires_proofs: false,
            session: None,
        })
        .unwrap();
    assert_eq!(tenant.state.cluster_version.as_deref(), Some("1.0.0"));
    let mut lagging = SystemMachine::default();
    let e = lagging
        .run(SystemCmd::SyncTenantMarks {
            org: "acme".into(),
            cluster_version: Some("1.0.0".into()),
            current_rules: false,
            session_proofs: false,
            attributes_by_release: false,
            expires_proofs: false,
            session: None,
        })
        .unwrap_err();
    assert!(e.to_string().contains("tenant group"), "{e}");
    assert!(lagging.state.cluster_version.is_none());
}

/// On an organization's own tenant group a governance command is judged by the
/// organization's record there, never by the standing it carries: that standing was read
/// at propose, and the tenant's record is at least as new (an admin demoted meanwhile
/// is a member). Root, which holds no authoritative record, judges by the standing.
#[test]
fn a_carried_standing_is_ignored_on_the_organizations_own_tenant() {
    let org = |role: &str| -> crate::types::Org {
        serde_json::from_value(json!({
            "orgId": "acme",
            "name": "Acme",
            "members": { "alice": role },
            "teams": {},
        }))
        .unwrap()
    };
    let carried = org("admin");
    let mut tenant = SystemMachine::new(
        String::new(),
        super::shard::ShardId::Tenant("acme".to_owned()),
    );
    let _prev = tenant
        .state
        .orgs
        .records
        .insert("acme".into(), org("member"));
    let judged = tenant.state.org_judged("acme", Some(&carried)).unwrap();
    assert_eq!(judged.role("alice"), Some(OrgRole::Member));
    // Restored from a checkpoint, it still knows whose tenant it is.
    let data = tenant.snapshot_rows();
    tenant.install(&data);
    let judged = tenant.state.org_judged("acme", Some(&carried)).unwrap();
    assert_eq!(judged.role("alice"), Some(OrgRole::Member));

    let mut root = SystemMachine::root(String::new());
    let _prev = root.state.orgs.records.insert("acme".into(), org("member"));
    let judged = root.state.org_judged("acme", Some(&carried)).unwrap();
    assert_eq!(judged.role("alice"), Some(OrgRole::Admin));
}

/// Root with account `alice` and her organization `acme` created through the
/// log, and a tenant state for `acme` that holds more than root's mirror does:
/// a member added, an app and its invite.
fn root_and_acme_tenant() -> (SystemMachine, SystemState) {
    let mut root = SystemMachine::root(String::new());
    let _prev = root.state.accounts.records.insert(
        "alice".into(),
        serde_json::from_value(json!({
            "accountId": "alice", "name": "alice", "createdAt": 1, "passkeys": [],
        }))
        .unwrap(),
    );
    let _ok = root
        .run_unproven(SystemCmd::CreateOrg {
            org_id: "acme".into(),
            name: "Acme".into(),
            actor: "alice".into(),
            release: None,
            recovery_key: None,
            at: 0,
            name_fits: true,
            personal: false,
            app_team: None,
            capabilities: None,
        })
        .unwrap();
    let mut tenant = SystemState::default();
    let mut org = root.state.orgs.records["acme"].clone();
    let _prev = org.members.insert("bob".into(), OrgRole::Member);
    let _prev = tenant.orgs.records.insert("acme".into(), org);
    let app: crate::types::AppRecord = serde_json::from_value(json!({
        "appId": "notes", "name": "notes", "group": 5, "bundle": "b1", "owner": "alice",
        "org": "acme", "replicas": [1], "createdAt": 0
    }))
    .unwrap();
    let _prev = tenant.apps.records.insert("notes".into(), app);
    let _prev = tenant.apps.app_invites.insert(
        "k1".into(),
        serde_json::from_value(json!({ "app": "notes", "expiresAt": 99, "usesLeft": 1 })).unwrap(),
    );
    (root, tenant)
}

/// A tenant mirror computed while its organization lived but committed after
/// root applied the organization's deletion brings none of it back: not the
/// organization, its apps or their invites, and root keeps no mirror base for
/// it ([tenant sync](https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md)).
#[test]
fn a_mirror_committed_after_its_organizations_deletion_brings_nothing_back() {
    let (mut root, tenant) = root_and_acme_tenant();
    let base = root.state.mirrored.get("acme").copied().unwrap_or_default();
    let records = super::tenant_sync::mirror_diff("acme", &root.state, &tenant);
    assert_eq!(records.len(), 3, "{records:?}");
    let stale = SystemCmd::MirrorTenant {
        org: "acme".into(),
        base,
        through: 9,
        records,
    };
    let _deleted = root
        .run_unproven(SystemCmd::DeleteOrg {
            org: "acme".into(),
            actor: "alice".into(),
            consent: Value::Null,
            at: 0,
        })
        .unwrap();
    let refused = root.run_unproven(stale).unwrap_err();
    assert!(refused.to_string().contains("no longer"), "{refused}");
    assert!(!root.state.orgs.records.contains_key("acme"));
    assert!(!root.state.tenant_groups.contains_key("acme"));
    assert!(!root.state.apps.records.contains_key("notes"));
    assert!(root.state.apps.app_invites.is_empty());
    assert!(!root.state.mirrored.contains_key("acme"));
}

/// Root drops an instance's grant of an operator secret when its organization's mirror
/// hands the instance on or moves it out, and an organization's grant when root deletes it.
#[test]
fn root_drops_operator_grants_as_mirrors_and_deletions_say() {
    use crate::system::Grantee;
    let (mut root, mut tenant) = root_and_acme_tenant();
    let mirror = |root: &mut SystemMachine, tenant: &SystemState, base: u64| {
        let records = super::tenant_sync::mirror_diff("acme", &root.state, tenant);
        let _ok = root
            .run_unproven(SystemCmd::MirrorTenant {
                org: "acme".into(),
                base,
                through: base + 1,
                records,
            })
            .unwrap();
    };
    mirror(&mut root, &tenant, 0);
    let notes = || Grantee::App("notes".into());
    let acme = Grantee::Org("acme".into());
    grant_operator(&mut root, &[notes(), acme.clone()]);
    tenant.apps.records.get_mut("notes").unwrap().owner = "bob".into();
    mirror(&mut root, &tenant, 1);
    assert_eq!(
        root.state.deployments.operator_secrets["API_KEY"].grants,
        [acme.clone()].into(),
        "handed on"
    );
    assert_eq!(
        *root.state.deployments.operator_secrets_version, 1,
        "the hand-on's drop"
    );

    let other = root.state.orgs.records["acme"].clone();
    let _prev = root.state.orgs.records.insert("other".into(), other);
    root.state.orgs.records.get_mut("other").unwrap().org_id = "other".into();
    super::orgs::bind_tenant_group(&mut root.state, "other");
    grant_operator(&mut root, &[notes(), acme.clone()]);
    let _gone = tenant.apps.records.remove("notes");
    let _prev = tenant.apps.moved_out.insert("notes".into(), "other".into());
    mirror(&mut root, &tenant, 2);
    assert_eq!(root.state.apps.records["notes"].org, "other");
    assert_eq!(
        root.state.deployments.operator_secrets["API_KEY"].grants,
        [acme].into(),
        "moved out"
    );
    assert_eq!(
        *root.state.deployments.operator_secrets_version, 2,
        "the move's drop"
    );

    let _deleted = root
        .run_unproven(SystemCmd::DeleteOrg {
            org: "acme".into(),
            actor: "alice".into(),
            consent: Value::Null,
            at: 0,
        })
        .unwrap();
    assert!(root.state.deployments.operator_secrets["API_KEY"]
        .grants
        .is_empty());
    assert_eq!(
        *root.state.deployments.operator_secrets_version, 3,
        "the deletion's drop"
    );
}

/// Deleting an organization that holds no grant moves no version, and with no operator
/// secret the state writes as before them, so an older log replays as it did.
#[test]
fn deleting_an_organization_without_an_operator_grant_leaves_the_version_as_it_was() {
    for held in [false, true] {
        let (mut root, _tenant) = root_and_acme_tenant();
        if held {
            grant_operator(&mut root, &[crate::system::Grantee::Org("other".into())]);
        }
        let _deleted = root
            .run_unproven(SystemCmd::DeleteOrg {
                org: "acme".into(),
                actor: "alice".into(),
                consent: Value::Null,
                at: 0,
            })
            .unwrap();
        assert_eq!(
            *root.state.deployments.operator_secrets_version, 0,
            "held elsewhere: {held}"
        );
        let written = serde_json::to_value(&root.state).unwrap();
        assert_eq!(written.get("operatorSecretsVersion"), None, "{held}");
    }
}

/// An app its organization hands to one that root has since deleted is
/// removed on root, as the deletion would have removed it had the move come
/// first: root holds no app of an organization that is gone.
#[test]
fn an_app_moved_to_a_deleted_organization_is_removed_on_root() {
    let (mut root, mut tenant) = root_and_acme_tenant();
    // Root mirrors acme as its tenant holds it.
    let records = super::tenant_sync::mirror_diff("acme", &root.state, &tenant);
    let _ok = root
        .run_unproven(SystemCmd::MirrorTenant {
            org: "acme".into(),
            base: 0,
            through: 9,
            records,
        })
        .unwrap();
    assert!(root.state.apps.records.contains_key("notes"));
    // The tenant hands the app to `gone`, an organization root deletes first.
    let acme = root.state.orgs.records["acme"].clone();
    let _prev = root.state.orgs.records.insert("gone".into(), acme);
    root.state.orgs.records.get_mut("gone").unwrap().org_id = "gone".into();
    super::orgs::bind_tenant_group(&mut root.state, "gone");
    let _deleted = root
        .run_unproven(SystemCmd::DeleteOrg {
            org: "gone".into(),
            actor: "alice".into(),
            consent: Value::Null,
            at: 0,
        })
        .unwrap();
    let _gone = tenant.apps.records.remove("notes");
    let _prev = tenant.apps.moved_out.insert("notes".into(), "gone".into());
    let records = super::tenant_sync::mirror_diff("acme", &root.state, &tenant);
    let _ok = root
        .run_unproven(SystemCmd::MirrorTenant {
            org: "acme".into(),
            base: 9,
            through: 12,
            records,
        })
        .unwrap();
    assert!(
        !root.state.apps.records.contains_key("notes"),
        "{:?}",
        root.state.apps.records.get("notes")
    );
}

/// Creating and deleting organizations in a loop keeps no more tenant groups
/// alive than the owner's quota: a deleted organization counts against
/// `maxOrgsPerAccount` for `DELETED_ORG_HOLD_SECS`, while every node drops its
/// group, and stops counting after. A deletion an earlier release logged (no
/// time) frees its place at once, as it did.
#[test]
fn a_deleted_organization_counts_against_its_owner_while_its_group_is_dropped() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let owned = m
        .state
        .orgs
        .records
        .values()
        .filter(|o| !o.personal && o.role("alice") == Some(OrgRole::Owner))
        .count();
    m.state.fleet.quotas.max_orgs_per_account = u32::try_from(owned + 1).unwrap();
    let create = |id: &str, at: u64| SystemCmd::CreateOrg {
        org_id: id.into(),
        name: "Team".into(),
        actor: "alice".into(),
        release: None,
        recovery_key: None,
        at,
        name_fits: true,
        personal: false,
        app_team: None,
        capabilities: None,
    };
    let delete = |id: &str, at: u64| SystemCmd::DeleteOrg {
        org: id.into(),
        actor: "alice".into(),
        consent: Value::Null,
        at,
    };
    let t = 1_000;
    let _ok = m.run_unproven(create("loop1", t)).unwrap();
    let _ok = m.run_unproven(delete("loop1", t + 1)).unwrap();
    let held = m.run_unproven(create("loop2", t + 2)).unwrap_err();
    assert_eq!(held.kind(), super::RejectionKind::QuotaExceeded, "{held:?}");
    let _ok = m
        .run_unproven(create("loop2", t + 1 + super::DELETED_ORG_HOLD_SECS))
        .unwrap();
    assert!(
        m.state.orgs.held_deleted.is_empty(),
        "a hold past its time is forgotten"
    );
    // An earlier release's deletion, with no time, holds nothing.
    let _ok = m.run_unproven(delete("loop2", 0)).unwrap();
    let _ok = m.run_unproven(create("loop3", 0)).unwrap();
}

/// Root records a formed tenant or session group's voters (`NoteGroupVoters`), sorted and each
/// once, and refuses a group it does not know as formed, an empty or oversized list, and a
/// write to a tenant group; an organization's deletion drops its group's record, and a note
/// computed before the deletion never puts it back
/// ([design](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
#[test]
fn root_records_a_formed_groups_voters_until_its_organization_goes() {
    use super::shard::SESSION_GROUP_BASE;
    let (mut root, _tenant) = root_and_acme_tenant();
    let group = root.state.tenant_groups["acme"];
    let note = |group: u64, voters: Vec<u64>| SystemCmd::NoteGroupVoters { group, voters };

    // Not formed yet: nobody knows it as a group that votes.
    assert!(root.run_unproven(note(group, vec![1, 2, 3])).is_err());
    let _new = root.state.formed_groups.insert(group);
    let _new = root.state.formed_groups.insert(SESSION_GROUP_BASE);
    let _ok = root.run_unproven(note(group, vec![3, 1, 2, 1])).unwrap();
    assert_eq!(root.state.group_voters.get(&group), Some(&vec![1, 2, 3]));
    let _ok = root
        .run_unproven(note(SESSION_GROUP_BASE, vec![4]))
        .unwrap();
    assert_eq!(
        root.state.group_voters.get(&SESSION_GROUP_BASE),
        Some(&vec![4])
    );

    assert!(root.run_unproven(note(group, Vec::new())).is_err());
    let many: Vec<u64> = (1..=super::super::MAX_GROUP_VOTERS as u64 + 1).collect();
    assert!(root.run_unproven(note(group, many)).is_err());
    // An app group, formed or not, is no family group.
    let _new = root.state.formed_groups.insert(5);
    assert!(root.run_unproven(note(5, vec![1])).is_err());
    assert_eq!(root.state.group_voters.get(&group), Some(&vec![1, 2, 3]));

    let mut tenant =
        SystemMachine::new(String::new(), super::shard::ShardId::Tenant("acme".into()));
    assert!(tenant.run_unproven(note(group, vec![1])).is_err());

    let _deleted = root
        .run_unproven(SystemCmd::DeleteOrg {
            org: "acme".into(),
            actor: "alice".into(),
            consent: Value::Null,
            at: 0,
        })
        .unwrap();
    assert!(root.state.group_voters.get(&group).is_none());
    assert!(root.run_unproven(note(group, vec![1, 2, 3])).is_err());
    assert!(root.state.group_voters.get(&group).is_none());
}
