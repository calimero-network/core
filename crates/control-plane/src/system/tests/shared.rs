//! Rules no one area owns: the party governance gives each decision, audiences, the registries
//! epoch and the system entry's shape.

use super::*;

/// Each decision (releases, app upgrades, outbound hosts) belongs to
/// exactly one party, chosen independently at deployment: where the
/// operator holds it the owner cannot take it, and the other way round.
#[test]
fn each_decision_belongs_to_the_party_the_deployment_chose() {
    let both = [Authority::Owner, Authority::Operator];
    for releases in both {
        for app_upgrades in both {
            for outbound in both {
                let g = Governance {
                    releases,
                    app_upgrades,
                    outbound,
                    ..Governance::default()
                };
                check(&g);
            }
        }
    }
}

fn check(g: &Governance) {
    let op = |a: Authority| a == Authority::Operator;
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(g.clone())).unwrap();
    let _ok = m.run_authorized(account("alice")).unwrap();
    if let Some(o) = m.state.orgs.get_mut(&p("alice")) {
        let _new = o.approved_releases.insert("2.0.0".into());
    }
    for hash in ["b1", "b2"] {
        let _prev = m.state.bundles.insert(
            hash.into(),
            serde_json::from_value(json!({ "hash": hash, "size": 1, "uploadedBy": "alice" }))
                .unwrap(),
        );
    }
    let _prev = m.state.apps.insert(
        "app".into(),
        serde_json::from_value(json!({
            "appId": "app", "name": "app", "group": 2, "bundle": "b1",
            "owner": "alice", "org": p("alice"), "replicas": [1, 2, 3], "createdAt": 0
        }))
        .unwrap(),
    );
    let _prev = m.state.packages.insert(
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

    // App upgrades.
    let upgrade = |by_operator: bool, actor: &str| SystemCmd::UpgradeApp {
        compute_bundle: None,
        app_id: "app".into(),
        bundle: "b2".into(),
        by_operator,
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
    let by_operator = m.run_authorized(upgrade(true, "")).is_ok();
    let by_owner = m.run_authorized(upgrade(false, "alice")).is_ok();
    assert_eq!(by_operator, op(g.app_upgrades), "{g:?}: operator upgrade");
    assert_eq!(by_owner, !op(g.app_upgrades), "{g:?}: owner upgrade");
    assert!(
        m.run_authorized(upgrade(false, "mallory")).is_err(),
        "{g:?}"
    );

    // Release approvals.
    let ops_release = m.run_authorized(SystemCmd::SetOperatorRelease {
        version: "2.1.0".into(),
        approved: true,
        proof: serde_json::Value::Null,
    });
    let owner_release = m.run_authorized(SystemCmd::SetReleaseApproval {
        scope: ReleaseScope::Org { org: p("alice") },
        version: "2.1.0".into(),
        approved: true,
        actor: "alice".into(),
        consent: serde_json::Value::Null,
        standing: None,
    });
    assert_eq!(
        ops_release.is_ok(),
        op(g.releases),
        "{g:?}: operator release"
    );
    assert_eq!(
        owner_release.is_ok(),
        !op(g.releases),
        "{g:?}: owner release"
    );
    let app = m.state.apps["app"].clone();
    assert!(m.state.release_may_hold(&app, Some("2.0.0")), "{g:?}");
    assert!(m.state.release_may_hold(&app, Some("2.1.0")), "{g:?}");
    assert!(!m.state.release_may_hold(&app, Some("9.9.9")), "{g:?}");

    // Outbound approvals.
    let outbound = |scope: ReleaseScope, actor: &str| SystemCmd::SetOutboundApproval {
        scope,
        package: "p".into(),
        selection: calimero_primitives::outbound::OutboundSelection::Manifest,
        replace: false,
        actor: actor.into(),
        consent: serde_json::Value::Null,
        standings: Vec::new(),
        reads_version: None,
        at_sign_in: None,
    };
    let ops_outbound = m
        .run_authorized(outbound(ReleaseScope::Cluster, ""))
        .is_ok();
    let owner_outbound = m
        .run_authorized(outbound(ReleaseScope::Org { org: p("alice") }, "alice"))
        .is_ok();
    assert_eq!(ops_outbound, op(g.outbound), "{g:?}: operator outbound");
    assert_eq!(owner_outbound, !op(g.outbound), "{g:?}: owner outbound");
    let approved = m
        .state
        .outbound_approval(&app, "did:key:zP")
        .map(|a| a.prefixes.clone());
    assert_eq!(
        approved,
        Some(vec!["https://api.example.com/v1/".to_owned()]),
        "{g:?}: the app reads the approval its deployment's party made"
    );
}

/// Each audience reaches who it names and nobody else, judged against the
/// state at delivery: someone who leaves after the event was sent no longer
/// receives it.
#[test]
fn each_audience_reaches_only_who_it_names() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    {
        let org = m.state.orgs.get_mut("org").unwrap();
        let _prev = org.members.insert("carol".into(), OrgRole::Admin);
        let _prev = org.members.insert("dave".into(), OrgRole::Member);
        let _prev = org
            .teams
            .get_mut("t")
            .unwrap()
            .members
            .insert("bob".into(), true);
    }
    let app: AppRecord = serde_json::from_value(json!({
        "appId": "shared", "name": "shared", "group": 5, "bundle": "b1", "owner": "alice",
        "org": "org", "grants": [{ "kind": "org" }], "replicas": [1, 2, 3], "createdAt": 0
    }))
    .unwrap();
    let audience = |v: Value| -> Audience { serde_json::from_value(v).unwrap() };
    let who = |m: &SystemMachine, a: &Audience| -> Vec<&'static str> {
        ["alice", "bob", "carol", "dave", "eve"]
            .into_iter()
            .filter(|x| m.state.receives_self(&app, a, Some("bob"), Some(x)))
            .collect()
    };

    let caller = audience(json!({ "kind": "caller" }));
    let accounts = audience(json!({ "kind": "accounts", "accounts": ["carol", "eve"] }));
    let team = audience(json!({ "kind": "team", "team": "t" }));
    let members = audience(json!({ "kind": "orgMembers", "org": "org" }));
    let admins = audience(json!({ "kind": "orgAdmins", "org": "org" }));
    let other_org = audience(json!({ "kind": "orgMembers", "org": p("alice") }));

    assert_eq!(who(&m, &caller), ["bob"]);
    assert_eq!(
        who(&m, &accounts),
        ["carol"],
        "eve is named but not in the org"
    );
    assert_eq!(who(&m, &team), ["bob"]);
    assert_eq!(who(&m, &members), ["alice", "bob", "carol", "dave"]);
    assert_eq!(who(&m, &admins), ["alice", "carol"]);
    assert!(who(&m, &other_org).is_empty(), "an org the app is not in");
    for a in [&caller, &accounts, &team, &members, &admins] {
        assert!(
            !m.state.receives_self(&app, a, Some("bob"), None),
            "no account"
        );
    }

    // Membership is read at delivery, not when the event was sent.
    {
        let org = m.state.orgs.get_mut("org").unwrap();
        let _gone = org.members.remove("bob");
        let _prev = org.members.insert("carol".into(), OrgRole::Member);
    }
    assert!(who(&m, &caller).is_empty(), "the caller left");
    assert!(who(&m, &team).is_empty(), "a team member who left the org");
    assert_eq!(who(&m, &members), ["alice", "carol", "dave"]);
    assert_eq!(who(&m, &admins), ["alice"], "carol was demoted");
    assert!(who(&m, &accounts).contains(&"carol"));
}

/// A root write that changes no registry (a sign-up without an invite) keeps
/// root's registries epoch, so `Node::sync_tenant` scans no tenant's replica
/// again for it; one that may change a registry (a node registered) takes a
/// new one. Design: <https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>.
#[test]
fn only_a_write_that_may_change_a_registry_moves_the_registries_epoch() {
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    let before = m.state.clone();
    let epoch = m.registries_epoch();
    let _ok = m.run_authorized(account("alice")).unwrap();
    assert_eq!(m.registries_epoch(), epoch, "a sign-up moved the epoch");
    // What it kept the epoch for: no registry a tenant replicates changed.
    assert!(
        super::tenant_sync::root_diff(&before, &m.state, "elsewhere", &Default::default(), true)
            .is_empty(),
        "a sign-up without an invite changed a registry"
    );
    register(&mut m, 7, "replica");
    assert_ne!(
        m.registries_epoch(),
        epoch,
        "a node registered kept the epoch"
    );
}

/// A system entry in the shape 1.0.0-rc.40 logged (its fields beside `op`) does not decode,
/// so the system group stops on it ([`super::SystemMachine`]'s `apply`), never reads it with
/// its fields missing; the same command with its fields under `args` decodes, and a command
/// with no fields reads the same in both.
#[test]
fn a_system_entry_of_the_earlier_shape_does_not_decode() {
    let entry = |v: Value| crate::stored::entry(&v).unwrap();
    let fields = json!({ "org_id": "o1", "name": "N", "actor": "a" });
    let mut flat = json!({ "op": "createOrg" });
    flat.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    assert!(crate::system::decode_cmd(&entry(flat)).is_err());
    let tagged = entry(json!({ "op": "createOrg", "args": fields }));
    assert!(matches!(
        crate::system::decode_cmd(&tagged).unwrap(),
        SystemCmd::CreateOrg { .. }
    ));
    let unit = entry(json!({ "op": "expireProofs" }));
    assert!(matches!(
        crate::system::decode_cmd(&unit).unwrap(),
        SystemCmd::ExpireProofs
    ));
}

/// A name a person reads holds no character that hides or reorders text: an organization
/// named `Acme\u{202E}moc.evil` reads as another, and a zero-width space makes two names that
/// look alike differ. An alias, a path segment, is plain ASCII.
#[test]
fn names_refuse_invisible_and_reordering_characters() {
    assert!(crate::system::org_name_fits("Acme Corp").is_ok());
    assert!(crate::system::org_name_fits("Café Ünïcode 日本").is_ok());
    for name in [
        "Acme\u{202E}moc.evil",
        "Ac\u{200B}me",
        "Acme\u{2066}",
        "\u{FEFF}Acme",
        "Ac\u{00AD}me",
        "Acme\u{E0041}",
        "Ac\nme",
    ] {
        assert!(crate::system::org_name_fits(name).is_err(), "{name:?}");
        assert!(
            crate::system::deployment_name_fits(name).is_err(),
            "{name:?}"
        );
    }
    assert!(crate::system::apps::alias_fits("main"));
    assert!(crate::system::apps::alias_fits("my-app_2.prod"));
    for alias in ["", "my app", "mаin", "a/b", "m\u{200B}ain", &"a".repeat(65)] {
        assert!(!crate::system::apps::alias_fits(alias), "{alias:?}");
    }
}
