//! The app directory: instances, upgrades and runs, moves, access, invites, public links, pinned
//! lineages and restores: the [`super::super::apps`] area.

// A test below names `super::apps::RELEASE_NOT_USABLE`, as it did in `system/tests.rs`; from here
// `super::apps` is this module, which imports it.
use super::super::apps::{
    JOIN_NAME_TAKEN, JOIN_OTHER_OWNER, JOIN_TOO_DEEP, MOVE_NAMES_NO_STEP, MOVE_STEPS_TOO_EARLY,
    NOT_A_REFERENCE_NAME, RELEASE_NOT_USABLE,
};
use super::*;
use crate::limits::MAX_UNIT_DEPTH;
use crate::system::{
    cluster_version, JudgedMove, MoveStep, MovedOut, AN_APP_MOVES, CHANGED_WHILE_MOVING,
    MOVE_REPLACED, MOVE_WAITS,
};
use crate::types::UnitJoin;

/// An organization-wide run is consented to once; each app's upgrade
/// is then judged by the run, never by a consent of its own.
#[test]
fn an_upgrade_names_its_consent_or_its_run() {
    let (mut m, mut alice, _bob) = two_accounts();
    let upgrade = |consent: serde_json::Value, run: Option<&str>| SystemCmd::UpgradeApp {
        compute_bundle: None,
        app_id: "app".into(),
        bundle: "b2".into(),
        by_operator: false,
        actor: "alice".into(),
        at: 0,
        run: run.map(str::to_owned),
        consent,
        release: None,
        class: None,
        auto: false,
        restore_point: None,
        group: None,
    };
    assert!(super::authorize(&m.state, &upgrade(serde_json::Value::Null, None)).is_err());
    let c = consent(
        &mut alice,
        "app",
        "__upgrade",
        &json!({ "bundle": "b2", "migrate": null }),
    );
    assert!(super::authorize(&m.state, &upgrade(c, None))
        .unwrap()
        .is_some());
    let c = consent(&mut alice, "app", "__upgrade", &json!({ "bundle": "b3" }));
    assert!(super::authorize(&m.state, &upgrade(c, None)).is_err());
    // A run nobody started names nothing.
    assert!(super::authorize(&m.state, &upgrade(serde_json::Value::Null, Some("r1"))).is_err());
    let _ = &mut m;
}

/// `proven_cluster` plus package `p` with releases 1.0.0, 2.0.0 and
/// 3.0.0 (WASM `b-<version>`), and three apps of `org`: `p1` on 1.0.0,
/// `p3` on 3.0.0 and `q` on a raw bundle.
fn org_with_package_apps() -> (SystemMachine, Soft) {
    let (mut m, alice, _bob, _carol) = proven_cluster();
    let versions: serde_json::Map<String, serde_json::Value> = ["1.0.0", "2.0.0", "3.0.0"]
        .iter()
        .map(|v| {
            let release = json!({
                "version": v, "mpk": v, "mpkSize": 1, "source": "upload",
                "services": { "": format!("b-{v}") }, "installedBy": "alice", "installedAt": 0
            });
            ((*v).to_owned(), release)
        })
        .collect();
    let _prev = m.state.packages.records.insert(
        "p".into(),
        serde_json::from_value(json!({
            "name": "p", "signerId": "did:key:z", "owner": "alice", "versions": versions
        }))
        .unwrap(),
    );
    for v in ["1.0.0", "2.0.0", "3.0.0"] {
        let hash = format!("b-{v}");
        let _prev = m.state.packages.bundles.insert(
            hash.clone(),
            serde_json::from_value(json!({
                "hash": hash, "size": 1, "uploadedBy": "alice",
                "package": { "package": "p", "version": v }
            }))
            .unwrap(),
        );
    }
    for (id, bundle, release) in [
        ("p1", "b-1.0.0", Some("1.0.0")),
        ("p3", "b-3.0.0", Some("3.0.0")),
        ("q", "b1", None),
    ] {
        let _prev = m.state.apps.records.insert(
            id.into(),
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 7, "bundle": bundle, "owner": "alice",
                "org": "org", "grants": [{ "kind": "org" }], "replicas": [1, 2, 3],
                "createdAt": 0,
                "release": release.map(|v| json!({ "package": "p", "version": v })),
            }))
            .unwrap(),
        );
    }
    (m, alice)
}

/// An organization's upgrade run covers what the state says its consent
/// covers, whatever apps or progress the entry lists, and moves each app
/// once, along its package and never to an older release.
#[test]
fn an_upgrade_run_covers_what_its_consent_covers_and_moves_each_app_once() {
    use super::{NOT_IN_RUN, RUN_MOVED_APP, RUN_OLDER_RELEASE};
    let (mut m, mut alice) = org_with_package_apps();
    let start = |alice: &mut Soft, run_id: &str| {
        let c = consent(
            alice,
            "org:org",
            "__upgrade_org",
            &json!({
                "package": "p", "version": "2.0.0", "team": null,
                "cascade": false, "migrate": null,
            }),
        );
        let run: crate::types::UpgradeRun = serde_json::from_value(json!({
            "runId": run_id, "package": "p", "version": "2.0.0", "by": "alice",
            "startedAt": 0, "apps": ["p1", "p3", "q", "app"], "done": ["p1"],
            "failed": { "p3": "made up" }, "finished": true,
        }))
        .unwrap();
        SystemCmd::StartUpgradeRun {
            org: "org".into(),
            run: Box::new(run),
            consent: c,
            published: None,
        }
    };
    let upgrade = |app: &str, bundle: &str, version: &str| SystemCmd::UpgradeApp {
        compute_bundle: None,
        app_id: app.into(),
        bundle: bundle.into(),
        by_operator: false,
        actor: "alice".into(),
        at: 0,
        run: Some("r1".into()),
        consent: serde_json::Value::Null,
        release: Some(super::PackageRef {
            package: "p".into(),
            version: version.into(),
            service: None,
            compute: false,
        }),
        class: None,
        auto: false,
        restore_point: None,
        group: None,
    };

    m.index = 11;
    let _ok = m.run(start(&mut alice, "r1")).unwrap();
    let r = &m.state.orgs.records["org"].upgrade_runs["r1"];
    assert_eq!(
        r.apps,
        ["p1", "p3"],
        "the org's apps of `p`, from the state"
    );
    assert!(r.done.is_empty() && r.failed.is_empty() && !r.finished);

    assert_eq!(
        m.run(upgrade("q", "b-2.0.0", "2.0.0")).unwrap_err(),
        NOT_IN_RUN
    );
    assert_eq!(
        m.run(upgrade("p3", "b-2.0.0", "2.0.0")).unwrap_err(),
        RUN_OLDER_RELEASE
    );
    let _ok = m.run(upgrade("p1", "b-2.0.0", "2.0.0")).unwrap();
    assert_eq!(m.state.apps.records["p1"].bundle, "b-2.0.0");
    assert_eq!(
        m.run(upgrade("p1", "b-2.0.0", "2.0.0")).unwrap_err(),
        RUN_MOVED_APP
    );
    // A run id is one run in the cluster.
    assert_eq!(
        m.run(start(&mut alice, "r1")).unwrap_err(),
        "that run exists"
    );
}

/// From `Feature::CarriedStandings` on a failure of a run noted for an app that run moved already changes
/// neither the run nor the app's last upgrade; one of an app it did not move is noted.
#[test]
fn a_run_that_moved_an_app_notes_no_later_failure_of_it() {
    for (version, keeps) in [("1.0.13", false), ("1.0.14", true)] {
        let (mut m, _alice) = org_with_package_apps();
        *m.state.cluster_version = Some(version.into());
        let run: crate::types::UpgradeRun = serde_json::from_value(json!({
            "runId": "r1", "package": "p", "version": "2.0.0", "by": "alice", "startedAt": 0,
            "apps": ["p1", "p3"], "done": ["p1"], "failed": {}, "finished": false,
        }))
        .unwrap();
        let org = m.state.orgs.records.get_mut("org").unwrap();
        let _prev = org.upgrade_runs.insert("r1".into(), run);
        let failed = |app: &str| SystemCmd::UpgradeFailed {
            app_id: app.into(),
            bundle: "b-2.0.0".into(),
            by: "alice".into(),
            at: 1,
            error: json!("late"),
            run: Some("r1".into()),
            release: None,
            from_release: None,
        };
        let noted = |app: &str| SystemCmd::NoteRunOutcome {
            org: "org".into(),
            run_id: "r1".into(),
            app_id: app.into(),
            error: Some(json!("late")),
        };
        let _ok = m.run_unproven(failed("p1")).unwrap();
        let last = m.state.apps.records["p1"].last_upgrade.is_none();
        assert_eq!(last, keeps, "{version}: the app's last upgrade");
        let done = |m: &SystemMachine| m.state.orgs.records["org"].upgrade_runs["r1"].done.clone();
        assert_eq!(done(&m).len(), usize::from(keeps), "{version}");
        if keeps {
            let _ok = m.run_unproven(noted("p1")).unwrap();
            assert_eq!(done(&m), ["p1"]);
        }
        for cmd in [noted("p3"), failed("p3")] {
            let _ok = m.run_unproven(cmd).unwrap();
        }
        assert!(m.state.orgs.records["org"].upgrade_runs["r1"]
            .failed
            .contains_key("p3"));
        assert!(m.state.apps.records["p3"].last_upgrade.is_some());
    }
}

/// An app's move in a run applies only to a release its owner may use, whoever started the
/// run.
#[test]
fn a_run_moves_an_app_only_to_a_release_its_owner_may_use() {
    use super::apps::RELEASE_NOT_USABLE;
    let (mut m, mut alice) = org_with_package_apps();
    let c = consent(
        &mut alice,
        "org:org",
        "__upgrade_org",
        &json!({
            "package": "p", "version": "2.0.0", "team": null,
            "cascade": false, "migrate": null,
        }),
    );
    let run: crate::types::UpgradeRun = serde_json::from_value(json!({
        "runId": "r1", "package": "p", "version": "2.0.0", "by": "alice",
        "startedAt": 0, "apps": [], "done": [], "failed": {}, "finished": false,
    }))
    .unwrap();
    m.index = 11;
    let _ok = m
        .run(SystemCmd::StartUpgradeRun {
            org: "org".into(),
            run: Box::new(run),
            consent: c,
            published: None,
        })
        .unwrap();
    let release = m
        .state
        .packages
        .records
        .get_mut("p")
        .and_then(|p| p.versions.get_mut("2.0.0"))
        .unwrap();
    release.visibility = Some(super::Visibility::Private);
    release.orgs = ["elsewhere".to_owned()].into();
    let upgrade = || {
        let mut cmd = upgrade_to("p1", "alice", "b-2.0.0", Some(("p", "2.0.0")));
        if let SystemCmd::UpgradeApp { run, .. } = &mut cmd {
            *run = Some("r1".into());
        }
        cmd
    };

    m.index = 12;
    assert_eq!(m.run(upgrade()).unwrap_err(), RELEASE_NOT_USABLE);
    assert_eq!(m.state.apps.records["p1"].bundle, "b-1.0.0");
}

/// A publisher's run covers the instances that run a release of its package
/// (`SystemState::app_release`), as an organization's run and each app's
/// `UpgradeApp { run }` judge it: not the instances whose WASM another
/// package's release shipped first.
#[test]
fn a_publishers_run_covers_the_instances_that_run_its_package() {
    let (mut m, mut alice) = org_with_package_apps();
    // `x` 1.0.0 ships p's 2.0.0 component, and `bx` was recorded from `x`.
    let _prev = m.state.packages.records.insert(
        "x".into(),
        serde_json::from_value(json!({
            "name": "x", "signerId": "did:key:zx", "owner": "alice", "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": "x1", "mpkSize": 1, "source": "upload",
                "services": { "": "b-2.0.0" }, "installedBy": "alice", "installedAt": 0
            } }
        }))
        .unwrap(),
    );
    let _prev = m.state.packages.bundles.insert(
        "bx".into(),
        serde_json::from_value(json!({
            "hash": "bx", "size": 1, "uploadedBy": "alice",
            "package": { "package": "x", "version": "1.0.0" }
        }))
        .unwrap(),
    );
    for (id, bundle, package, version) in [
        // Runs `x`, on a component first recorded from `p`.
        ("xa", "b-2.0.0", "x", "1.0.0"),
        // Runs `p`, on a component first recorded from `x`.
        ("pb", "bx", "p", "1.0.0"),
    ] {
        let _prev = m.state.apps.records.insert(
            id.into(),
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 7, "bundle": bundle, "owner": "alice",
                "org": "org", "grants": [{ "kind": "org" }], "replicas": [1, 2, 3],
                "createdAt": 0, "release": { "package": package, "version": version },
            }))
            .unwrap(),
        );
    }
    m.index = 10;
    let mut start = |run_id: &str| {
        let c = consent(
            &mut alice,
            "org:org",
            "__upgrade_published",
            &json!({ "package": "p", "version": "3.0.0", "migrate": null }),
        );
        let run: crate::types::UpgradeRun = serde_json::from_value(json!({
            "runId": run_id, "package": "p", "version": "3.0.0", "by": "alice",
            "startedAt": 0, "apps": [], "done": [], "failed": {}, "finished": false,
        }))
        .unwrap();
        m.index += 1;
        let _ok = m
            .run(SystemCmd::StartUpgradeRun {
                org: "org".into(),
                run: Box::new(run),
                consent: c,
                published: None,
            })
            .unwrap();
        let mut apps = m.state.orgs.records["org"].upgrade_runs[run_id]
            .apps
            .clone();
        apps.sort();
        apps
    };
    assert_eq!(start("now"), ["p1", "p3", "pb"]);
}

/// Guests: an account named on an instance (an `account` grant)
/// that is not a member of its organization reaches it, and the apps its unit created for
/// it, only while both the release it runs (`guests:
/// allowed`) and its organization (`allowGuests`, its owner's or an admin's with a passkey)
/// allow. Instance invites, on any instance, name the redeemer on it with the token's key (the
/// instance's access becoming grants); a manager of the instance's access mints and revokes
/// them; deleting the instance drops them.
#[test]
fn a_guest_reaches_one_instance_while_its_release_and_its_organization_allow() {
    use super::{OrgSettings, APP_INVITE_GONE, GUESTS_NOT_ALLOWED};
    use crate::types::AppInvite;
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let _ok = m.run_unproven(account("erin")).unwrap();
    for (package, guests) in [("g", json!("allowed")), ("f", Value::Null)] {
        let mut release = json!({
            "version": "1.0.0", "mpk": format!("{package}-mpk"), "mpkSize": 1, "source": "upload",
            "services": { "": format!("b-{package}") }, "installedBy": "alice", "installedAt": 5,
        });
        if !guests.is_null() {
            release["guests"] = guests;
        }
        let cmd = SystemCmd::InstallPackage {
            package: package.into(),
            signer_id: format!("did:key:{package}"),
            release: serde_json::from_value(release).unwrap(),
        };
        let _ok = m.run_unproven(cmd).unwrap();
    }
    let app = |id: &str, package: &str, access: Value, links: Value| -> crate::types::AppRecord {
        serde_json::from_value(json!({
            "appId": id, "name": id, "group": 2, "bundle": format!("b-{package}"), "owner": "alice",
            "org": "org", "replicas": [1], "createdAt": 0, "grants": access, "links": links,
            "release": { "package": package, "version": "1.0.0" },
        }))
        .unwrap()
    };
    let listed = json!([{ "kind": "account", "account": "carol" }]);
    for a in [
        app("open", "g", listed.clone(), json!({ "kv": "member" })),
        app("closed", "f", listed.clone(), json!({})),
        app("member", "g", json!([{ "kind": "org" }]), json!({})),
        app("wide", "g", json!([{ "kind": "org" }]), json!({})),
    ] {
        let _prev = m.state.apps.records.insert(a.app_id.clone(), a);
    }
    let reaches = |m: &SystemMachine, id: &str, who: &str| {
        m.state.may_reach_self(&m.state.apps.records[id], Some(who))
    };

    // The release allows guests: carol reaches it and its unit's member, not the rest.
    assert!(reaches(&m, "open", "carol"));
    assert!(m
        .state
        .is_guest_self(&m.state.apps.records["open"], "carol"));
    assert!(
        reaches(&m, "member", "carol"),
        "a unit's member, by its instance's list"
    );
    assert!(
        !reaches(&m, "closed", "carol"),
        "a release that says nothing forbids them"
    );
    assert!(!reaches(&m, "wide", "carol"));
    assert!(!m
        .state
        .manages_grants_self(&m.state.apps.records["open"], "carol"));

    // The organization's switch: its owner, with a passkey, once; a member is refused.
    let settings = |allow: bool, actor: &str, consent: Value| SystemCmd::SetOrgSettings {
        org: "org".into(),
        settings: OrgSettings {
            allow_guests: Some(allow),
            allow_public_links: None,
            allow_embedding: None,
        },
        actor: actor.into(),
        consent,
    };
    assert!(m.run_unproven(settings(false, "bob", Value::Null)).is_err());
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__set_org_settings"),
        &json!({ "allowGuests": false }),
        &json!({ "allowGuests": true }),
        |c| settings(false, "alice", c),
    );
    assert!(!reaches(&m, "open", "carol"), "off: refused at once");
    assert!(!reaches(&m, "member", "carol"));
    let _ok = m
        .run_unproven(settings(true, "alice", Value::Null))
        .unwrap();
    assert!(reaches(&m, "open", "carol"));

    // Instance invites: a manager of the instance's access mints one, while it takes
    // guests and has a list; the redemption carries the token key's signature.
    let token = "inv_guest";
    let key = crate::proof::invite_key(token);
    let invite = |app: &str, uses: u32| AppInvite {
        app: app.into(),
        expires_at: 1_000,
        uses_left: uses,
        created_by: String::new(),
        created_at: 10,
        scope: None,
    };
    let create = |key: &str, app: &str, actor: &str, consent: Value| SystemCmd::CreateAppInvite {
        invite_key: key.into(),
        invite: invite(app, 1),
        actor: actor.into(),
        consent,
    };
    assert!(m
        .run_unproven(create(&key, "open", "bob", Value::Null))
        .is_err());
    // Any instance takes one, not only a list, whatever its switches say: whether guests are
    // allowed is judged when someone redeems it.
    let closed_token = "inv_closed";
    let closed_key = crate::proof::invite_key(closed_token);
    let mut closed = create(&closed_key, "closed", "alice", Value::Null);
    if let SystemCmd::CreateAppInvite { invite, .. } = &mut closed {
        invite.uses_left = 2;
    }
    let _ok = m.run_unproven(closed).unwrap();
    let redeem_as = |key: &str, token: &str, who: &str| SystemCmd::RedeemAppInvite {
        invite_key: key.into(),
        account: who.into(),
        now: 20,
        signature: crate::proof::sign_invite_redeem(token, who, 20),
    };
    // Its release forbids guests: an outsider is refused, a member of its organization is
    // named on it.
    assert_eq!(
        m.run(redeem_as(&closed_key, closed_token, "erin")),
        Err(GUESTS_NOT_ALLOWED)
    );
    assert!(!reaches(&m, "closed", "erin"));
    let out = m.run(redeem_as(&closed_key, closed_token, "bob")).unwrap();
    assert_eq!(
        out,
        json!({ "app": "closed", "org": "org", "member": true })
    );
    assert!(reaches(&m, "closed", "bob"));
    assert!(m.state.apps.records["closed"].access.names("bob"));
    let _ok = m
        .run_unproven(create("k-wide", "wide", "alice", Value::Null))
        .unwrap();
    let args = super::app_invite_args(&key, &invite("open", 1));
    needs_consent(
        &mut m,
        &mut alice,
        ("open", "__create_app_invite"),
        &args,
        &json!({ "inviteKey": key, "expiresAt": 1, "uses": 1 }),
        |c| create(&key, "open", "alice", c),
    );
    assert_eq!(m.state.apps.app_invites[&key].created_by, "alice");
    let redeem = |signature: String| SystemCmd::RedeemAppInvite {
        invite_key: key.clone(),
        account: "erin".into(),
        now: 20,
        signature,
    };
    assert!(
        m.run(redeem("00".repeat(64))).is_err(),
        "a forged redemption"
    );
    let signed = crate::proof::sign_invite_redeem(token, "erin", 20);
    let out = m.run(redeem(signed.clone())).unwrap();
    assert_eq!(out, json!({ "app": "open", "org": "org", "member": false }));
    assert!(reaches(&m, "open", "erin"));
    assert!(reaches(&m, "open", "carol"), "the list it had is kept");
    assert!(
        m.state.orgs.records["org"].role("erin").is_none(),
        "a guest, not a member"
    );
    assert!(
        !m.state.apps.app_invites.contains_key(&key),
        "its one use spent"
    );
    assert!(m.run(redeem(signed)).is_err());
    assert_eq!(
        m.run_unproven(redeem(String::new())),
        Err(APP_INVITE_GONE.into())
    );

    // The organization's switch turned off after an invite was made: an outsider's
    // redemption is refused on the state it applies to, and the invite stays.
    let off_token = "inv_off";
    let off_key = crate::proof::invite_key(off_token);
    let _ok = m
        .run_unproven(create(&off_key, "open", "alice", Value::Null))
        .unwrap();
    let _ok = m.run_unproven(account("frank")).unwrap();
    let _ok = m
        .run_unproven(settings(false, "alice", Value::Null))
        .unwrap();
    assert_eq!(
        m.run(redeem_as(&off_key, off_token, "frank")),
        Err(GUESTS_NOT_ALLOWED)
    );
    assert!(!reaches(&m, "open", "frank"));
    assert!(m.state.apps.app_invites.contains_key(&off_key));
    let _ok = m
        .run_unproven(settings(true, "alice", Value::Null))
        .unwrap();
    let _ok = m.run(redeem_as(&off_key, off_token, "frank")).unwrap();
    assert!(reaches(&m, "open", "frank"));

    // Revoked by its creator; dropped with its instance.
    let _ok = m
        .run_unproven(create("k2", "open", "alice", Value::Null))
        .unwrap();
    let _ok = m
        .run_unproven(SystemCmd::RevokeAppInvite {
            app_id: "open".into(),
            invite_key: "k2".into(),
            actor: "alice".into(),
            consent: Value::Null,
        })
        .unwrap();
    assert!(!m.state.apps.app_invites.contains_key("k2"));
    let _ok = m
        .run_unproven(create("k3", "open", "alice", Value::Null))
        .unwrap();
    m.state.remove_app("open");
    m.state.remove_app("wide");
    m.state.remove_app("closed");
    assert!(m.state.apps.app_invites.is_empty());

    // A state without invites or the switch writes as it did.
    let o = serde_json::to_value(&m.state.orgs.records["org"]).unwrap();
    assert!(o.get("allowGuests").is_none(), "{o}");
    let st = serde_json::to_value(&m.state).unwrap();
    assert!(st.get("appInvites").is_none());
}

/// Public links: whoever may change an instance's access makes one
/// with their passkey over its terms, while the organization allows public links; a link
/// admits visitors until it expires, is revoked, its
/// organization turns links off, or its instance goes. Only the token's key is logged.
#[test]
fn a_public_link_admits_visitors_while_it_and_its_organization_allow() {
    use super::{OrgSettings, PUBLIC_LINKS_OFF, PUBLIC_LINK_GONE};
    use crate::types::PublicLink;
    let (mut m, mut alice, _bob, _carol) = proven_cluster();
    let _prev = m.state.apps.records.insert(
        "forms".into(),
        serde_json::from_value(json!({
            "appId": "forms", "name": "forms", "group": 2, "bundle": "b", "owner": "alice",
            "org": "org", "replicas": [1], "createdAt": 0, "grants": [{ "kind": "org" }],
        }))
        .unwrap(),
    );
    let key = crate::proof::public_link_key("pl_token");
    let link = |expires_at: Option<u64>| PublicLink {
        app: "forms".into(),
        label: Some("Survey".into()),
        expires_at,
        rate_per_minute: 30,
        max_body_bytes: 0,
        created_by: String::new(),
        created_at: 10,
    };
    let create = |key: &str, actor: &str, consent: Value, expires_at: Option<u64>| {
        SystemCmd::CreatePublicLink {
            link_key: key.into(),
            link: link(expires_at),
            actor: actor.into(),
            consent,
        }
    };
    let admits = |m: &SystemMachine, key: &str, now: u64| {
        let org = m.state.orgs.records.get("org");
        let forms = &m.state.apps.records["forms"];
        forms.access.admitting_link(key, org, now).is_some()
    };
    // A member who may not change the instance's access makes none.
    assert!(m
        .run_unproven(create(&key, "bob", Value::Null, None))
        .is_err());
    needs_consent(
        &mut m,
        &mut alice,
        ("forms", "__create_public_link"),
        &super::public_link_args(&key, &link(None)),
        &json!({ "linkKey": key, "label": null, "expiresAt": null, "ratePerMinute": 30 }),
        |c| create(&key, "alice", c, None),
    );
    // The link is one more grant of the instance, beside its `org` grant; it admits no
    // account.
    let forms = &m.state.apps.records["forms"];
    assert_eq!(forms.access.link(&key).unwrap().created_by, "alice");
    assert_eq!(forms.access.grants()[0], crate::types::Grant::Org);
    assert!(m.state.may_reach_self(forms, Some("bob")));
    assert!(!m.state.may_reach_self(forms, None));
    // Setting the grants keeps the link as it is; a link it does not hold is never made
    // that way.
    let set = |access: Value| SystemCmd::SetAccess {
        app_id: "forms".into(),
        access: serde_json::from_value(access).unwrap(),
        actor: "alice".into(),
        org: None,
    };
    let _ok = m.run_unproven(set(json!([]))).unwrap();
    assert!(m.state.apps.records["forms"].access.link(&key).is_some());
    let forged = json!([{ "kind": "link", "link": "forged",
        "ratePerMinute": 600, "createdBy": "alice", "createdAt": 0 }]);
    assert_eq!(
        m.run_unproven(set(forged)),
        Err(
            "a public link is made with its own consent, not by setting the instance's access"
                .to_owned()
                .into()
        )
    );
    let _ok = m.run_unproven(set(json!([{ "kind": "org" }]))).unwrap();
    assert_eq!(m.state.apps.records["forms"].access.links().len(), 1);
    assert!(admits(&m, &key, 20));

    // The organization turns links off: no new one, and the existing one admits nobody.
    let settings = |allow: bool| SystemCmd::SetOrgSettings {
        org: "org".into(),
        settings: OrgSettings {
            allow_guests: None,
            allow_public_links: Some(allow),
            allow_embedding: None,
        },
        actor: "alice".into(),
        consent: Value::Null,
    };
    let _ok = m.run_unproven(settings(false)).unwrap();
    assert!(!admits(&m, &key, 20));
    assert_eq!(
        m.run_unproven(create("other", "alice", Value::Null, None)),
        Err(PUBLIC_LINKS_OFF.into())
    );
    let _ok = m.run_unproven(settings(true)).unwrap();
    assert!(admits(&m, &key, 20));

    // An expired link admits nobody.
    let _ok = m
        .run_unproven(create("soon", "alice", Value::Null, Some(100)))
        .unwrap();
    assert!(admits(&m, "soon", 99));
    assert!(!admits(&m, "soon", 100));

    // Whoever may change the instance's access sets what the link takes from visitors, with a
    // passkey over the new allowance, within 16 MiB; the link keeps its place and terms.
    let bodies = |max: u64, actor: &str, c: Value| SystemCmd::SetPublicLinkBodies {
        app_id: "forms".into(),
        link_key: key.clone(),
        max_body_bytes: max,
        actor: actor.into(),
        consent: c,
    };
    assert!(m.run_unproven(bodies(1 << 20, "bob", Value::Null)).is_err());
    assert!(m
        .run_unproven(bodies(
            crate::system::MAX_PUBLIC_LINK_BODY_BYTES + 1,
            "alice",
            Value::Null
        ))
        .is_err());
    let grants = m.state.apps.records["forms"].access.grants().len();
    needs_consent(
        &mut m,
        &mut alice,
        ("forms", "__set_public_link_bodies"),
        &crate::system::public_link_bodies_args(&key, 1 << 20),
        &json!({ "linkKey": key, "maxBodyBytes": 1 }),
        |c| bodies(1 << 20, "alice", c),
    );
    let forms = &m.state.apps.records["forms"];
    let set = forms.access.link(&key).unwrap();
    assert_eq!((set.max_body_bytes, set.rate_per_minute), (1 << 20, 30));
    assert_eq!(forms.access.grants().len(), grants);
    assert_eq!(
        serde_json::to_value(set).unwrap()["maxBodyBytes"],
        1 << 20,
        "kept with the link"
    );

    // Revoked by its creator with a passkey; gone after.
    let revoke = |c: Value| SystemCmd::RevokePublicLink {
        app_id: "forms".into(),
        link_key: key.clone(),
        actor: "alice".into(),
        consent: c,
    };
    needs_consent(
        &mut m,
        &mut alice,
        ("forms", "__revoke_public_link"),
        &json!({ "linkKey": key }),
        &json!({ "linkKey": "other" }),
        revoke,
    );
    assert!(!admits(&m, &key, 20));
    assert_eq!(
        m.run_unproven(revoke(Value::Null)),
        Err(PUBLIC_LINK_GONE.into())
    );
    // Dropped with its instance.
    m.state.remove_app("forms");
    assert_eq!(m.state.public_link_count(), 0);
    let st = serde_json::to_value(&m.state).unwrap();
    assert!(st.get("publicLinks").is_none());
    let o = serde_json::to_value(&m.state.orgs.records["org"]).unwrap();
    assert!(o.get("allowPublicLinks").is_none(), "{o}");
}

/// A visitor's proof is its own key's signature over the link, its key and a time near
/// the node's clock: another key's, another link's, a stale or a future one are refused.
#[test]
fn a_visitors_proof_names_its_link_key_and_time() {
    use crate::proof::{public_link_key, sign_visitor, verify_visitor, VISITOR_PROOF_WINDOW_SECS};
    let link = public_link_key("pl_token");
    assert_ne!(
        link,
        crate::proof::invite_key("pl_token"),
        "a link is not an invite"
    );
    let (key, sig) = sign_visitor(&[9; 32], &link, 1_000);
    assert!(verify_visitor(&link, &key, 1_000, &sig, 1_000).is_ok());
    assert!(verify_visitor(&link, &key, 1_000, &sig, 1_000 + VISITOR_PROOF_WINDOW_SECS).is_ok());
    assert!(verify_visitor(&link, &key, 1_000, &sig, 1_001 + VISITOR_PROOF_WINDOW_SECS).is_err());
    assert!(
        verify_visitor(&link, &key, 1_001, &sig, 1_000).is_err(),
        "another time"
    );
    let other = public_link_key("pl_other");
    assert!(
        verify_visitor(&other, &key, 1_000, &sig, 1_000).is_err(),
        "another link"
    );
    let (key2, _) = sign_visitor(&[8; 32], &link, 1_000);
    assert!(
        verify_visitor(&link, &key2, 1_000, &sig, 1_000).is_err(),
        "another key"
    );
    assert!(verify_visitor(&link, &key.to_uppercase(), 1_000, &sig, 1_000).is_err());
}

/// An instance's access is a list of grants: a team, named members and guests together ("team
/// t plus a partner"), each judged on its own; a guest's grant carries the app's scope; a list
/// that cannot stand is refused where it applies. An invite names its redeemer on any
/// instance: a guest, or a named member when they are a member, with the invite's scope.
/// Deleting a team takes the instances only it admitted and its grant from the rest.
#[test]
fn an_instances_access_is_a_list_of_grants() {
    use crate::types::{Access, AppInvite, Grant};
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    for who in ["dan", "erin"] {
        let _ok = m.run_unproven(account(who)).unwrap();
    }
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
    {
        let o = m.state.orgs.records.get_mut("org").unwrap();
        let _prev = o
            .members
            .insert("dan".into(), crate::types::OrgRole::Member);
        let mut u = o.teams["t"].clone();
        u.team_id = "u".into();
        u.members.clear();
        let _prev = o.teams.insert("u".into(), u);
        let _lead = o
            .teams
            .get_mut("t")
            .unwrap()
            .members
            .insert("bob".into(), false);
    }
    for id in ["x", "y", "z", "w"] {
        let record = json!({
            "appId": id, "name": id, "group": 2, "bundle": "b-g", "owner": "alice",
            "org": "org", "replicas": [1], "createdAt": 0, "grants": [],
            "release": { "package": "g", "version": "1.0.0" },
        });
        let _prev = m
            .state
            .apps
            .records
            .insert(id.into(), serde_json::from_value(record).unwrap());
    }
    let set = |app: &str, grants: Value| SystemCmd::SetAccess {
        app_id: app.into(),
        access: serde_json::from_value(grants).unwrap(),
        actor: "alice".into(),
        org: None,
    };
    let partners = json!({ "channel": "partners" });
    let x = set(
        "x",
        json!([{ "kind": "team", "team": "t" },
            { "kind": "account", "account": "carol", "scope": partners },
            { "kind": "account", "account": "dan" }]),
    );
    let _ok = m.run_unproven(x).unwrap();
    let reaches = |m: &SystemMachine, id: &str, who: Option<&str>| {
        m.state.may_reach_self(&m.state.apps.records[id], who)
    };
    // The team, a named member outside it, a guest; not another outsider, nor anyone signed
    // out, nor the owner outside the team (an owner is judged by the teams, as on `team`).
    for (who, want) in [
        (Some("alice"), false),
        (Some("bob"), true),
        (Some("dan"), true),
        (Some("carol"), true),
        (Some("erin"), false),
        (None, false),
    ] {
        assert_eq!(reaches(&m, "x", who), want, "{who:?}");
    }
    let xa = &m.state.apps.records["x"];
    assert!(m.state.is_guest_self(xa, "carol") && !m.state.is_guest_self(xa, "dan"));
    assert_eq!(xa.access.scope_of("carol"), Some(&partners));
    assert_eq!(xa.access.the_team().map(String::as_str), Some("t"));
    // Anyone: every signed-in account, a member or not, never a caller without one.
    let _ok = m
        .run_unproven(set("w", json!([{ "kind": "anyone" }])))
        .unwrap();
    assert!(!reaches(&m, "w", None), "signed out: refused");
    assert!(reaches(&m, "w", Some("erin")), "a signed-in outsider");
    assert!(reaches(&m, "w", Some("dan")), "a member");
    assert_eq!(
        serde_json::to_value(&m.state.apps.records["w"]).unwrap()["grants"],
        json!([{ "kind": "anyone" }])
    );

    // Lists that cannot stand.
    let big = json!({ "note": "x".repeat(300) });
    for (bad, why) in [
        (
            json!([{ "kind": "org" }, { "kind": "team", "team": "t" }]),
            "a grant to the organization covers its teams: not both",
        ),
        (
            json!([{ "kind": "team", "team": "t" }, { "kind": "team", "team": "t" }]),
            "a grant is listed twice",
        ),
        (
            json!([{ "kind": "account", "account": "dan" },
                { "kind": "account", "account": "dan", "scope": 1 }]),
            "a grant is listed twice",
        ),
        (
            json!([{ "kind": "team", "team": "nope" }]),
            "no such team in the app's organization",
        ),
        (
            json!([{ "kind": "account", "account": "nobody" }]),
            "unknown account",
        ),
        (
            json!([{ "kind": "account", "account": "carol", "scope": big }]),
            "a grant's scope is at most 256 bytes of JSON",
        ),
    ] {
        assert_eq!(m.run_unproven(set("y", bad)), Err(why.into()));
    }
    assert!(
        serde_json::from_value::<Grant>(json!({ "kind": "team", "team": "t", "extra": 1 }))
            .is_err(),
        "closed input"
    );

    // An invite on a `team` instance, with a scope: a guest is named with it, a member too.
    let _ok = m
        .run_unproven(SystemCmd::SetAccess {
            app_id: "y".into(),
            access: Access::team("t".into()),
            actor: "alice".into(),
            org: None,
        })
        .unwrap();
    for token in ["inv_a", "inv_b"] {
        let _ok = m
            .run_unproven(SystemCmd::CreateAppInvite {
                invite_key: crate::proof::invite_key(token),
                invite: AppInvite {
                    app: "y".into(),
                    expires_at: 1_000,
                    uses_left: 1,
                    created_by: String::new(),
                    created_at: 10,
                    scope: Some(partners.clone()),
                },
                actor: "alice".into(),
                consent: Value::Null,
            })
            .unwrap();
    }
    let redeem = |token: &str, who: &str| SystemCmd::RedeemAppInvite {
        invite_key: crate::proof::invite_key(token),
        account: who.into(),
        now: 20,
        signature: crate::proof::sign_invite_redeem(token, who, 20),
    };
    assert!(!reaches(&m, "y", Some("erin")));
    let out = m.run(redeem("inv_a", "erin")).unwrap();
    assert_eq!(out, json!({ "app": "y", "org": "org", "member": false }));
    let out = m.run(redeem("inv_b", "dan")).unwrap();
    assert_eq!(out, json!({ "app": "y", "org": "org", "member": true }));
    let ya = &m.state.apps.records["y"];
    assert_eq!(
        ya.access.grants(),
        [
            Grant::Team { team: "t".into() },
            Grant::Account {
                account: "erin".into(),
                scope: Some(partners.clone())
            },
            Grant::Account {
                account: "dan".into(),
                scope: Some(partners.clone())
            },
        ]
    );
    assert!(reaches(&m, "y", Some("erin")) && reaches(&m, "y", Some("dan")));
    assert!(reaches(&m, "y", Some("bob")), "the team keeps its way in");

    // Deleting team u: z (t and u) keeps t; w2 (only u, and a guest) goes with it.
    let _ok = m
        .run_unproven(set(
            "z",
            json!([{ "kind": "team", "team": "t" }, { "kind": "team", "team": "u" }]),
        ))
        .unwrap();
    let _ok = m
        .run_unproven(set(
            "w",
            json!([{ "kind": "team", "team": "u" }, { "kind": "account", "account": "carol" }]),
        ))
        .unwrap();
    assert_eq!(m.state.team_apps("org", "u"), ["w"]);
    let _ok = m
        .run_unproven(SystemCmd::DeleteTeam {
            org: "org".into(),
            team: "u".into(),
            actor: "alice".into(),
            consent: Value::Null,
            keep_apps: false,
        })
        .unwrap();
    assert!(!m.state.apps.records.contains_key("w"));
    assert_eq!(
        m.state.apps.records["z"].access.grants(),
        [Grant::Team { team: "t".into() }]
    );
}

/// `proven_cluster` with carol a member too and an app `oa` of the
/// organization that bob owns.
fn org_app_of_bob() -> (SystemMachine, Soft, Soft) {
    let (mut m, alice, bob, _carol) = proven_cluster();
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o.members.insert("carol".into(), OrgRole::Member);
    let _prev = m.state.apps.records.insert(
        "oa".into(),
        serde_json::from_value(json!({
            "appId": "oa", "name": "oa", "group": 5, "bundle": "b1", "owner": "bob",
            "org": "org", "grants": [], "replicas": [1, 2, 3], "createdAt": 0
        }))
        .unwrap(),
    );
    (m, alice, bob)
}

fn set_access(app: &str, actor: &str) -> SystemCmd {
    SystemCmd::SetAccess {
        app_id: app.into(),
        access: Access::new(vec![crate::types::Grant::Anyone]),
        actor: actor.into(),
        org: None,
    }
}

fn set_app_metadata(app: &str, actor: &str) -> SystemCmd {
    SystemCmd::SetAppMetadata {
        app_id: app.into(),
        metadata: json!({ "pinned": true }),
        actor: actor.into(),
        org: None,
    }
}

fn transfer_app(pk: &mut Soft, app: &str, actor: &str, to: &str) -> SystemCmd {
    SystemCmd::TransferApp {
        app_id: app.into(),
        to: to.into(),
        actor: actor.into(),
        consent: consent(pk, app, "__transfer", &json!({ "to": to })),
        org: None,
    }
}

fn granted_run(payer: &str) -> std::collections::BTreeMap<String, super::RunSlot> {
    std::collections::BTreeMap::from([(
        "r".to_owned(),
        super::RunSlot {
            payer: payer.into(),
            fuel: 1,
            seq: 1,
            granted: true,
            refused: false,
            pool: String::new(),
        },
    )])
}

/// A move takes its manager's passkey consent over exactly its target
/// and whether members come along, once.
#[test]
fn moving_an_app_needs_its_managers_consent_over_the_target() {
    let (mut m, mut alice, _bob) = moving();
    needs_consent(
        &mut m,
        &mut alice,
        ("oa", "__move"),
        &super::move_app_args("new", true),
        &super::move_app_args("new", false),
        |c| move_app("oa", "new", "alice", true, c),
    );
    assert_eq!(m.state.apps.records["oa"].org.as_str(), "new");
}

/// The app moves with its data's bill, its access and the people who
/// reach it: the target pays its files and runs, a new open app team of
/// its package holds it (alice, who moved it, leads it), bob comes in as
/// a member and carol, a guest, as a guest, each with a row there, and
/// the invites into the team it left are revoked once no app of the
/// source is on it; an organization-wide invite stays.
#[test]
fn a_moved_app_takes_its_payer_access_and_people_to_the_target() {
    let (mut m, mut alice, _bob) = moving();
    m.state.set_app_file_bytes("oa", 100);
    let _prev = m.state.compute.runs.insert("oa".into(), granted_run("org"));
    keep_invite(&mut m, "into-pad", "member", &["pt"], 1);
    keep_invite(&mut m, "org-wide", "member", &[], 1);

    let args = super::move_app_args("new", true);
    let out = m
        .run(move_app(
            "oa",
            "new",
            "alice",
            true,
            consent(&mut alice, "oa", "__move", &args),
        ))
        .unwrap();
    assert_eq!(out["created"], true, "{out}");
    assert_eq!(out["added"], json!(["bob", "carol"]), "{out}");
    assert_eq!(out["revokedInvites"], 1, "{out}");
    let s = &m.state;
    let app = &s.apps.records["oa"];
    assert_eq!(app.org.as_str(), "new");
    let Some(team) = app.access.the_team() else {
        panic!("{:?}", app.access);
    };
    let o = &s.orgs.records["new"];
    let t = &o.teams[team];
    assert_eq!(t.app_package(), Some("p"));
    assert_eq!(t.name, "Pad");
    assert_eq!(t.join, crate::types::TeamJoin::Everyone);
    assert_eq!(t.members.get("alice"), Some(&true));
    assert_eq!(t.members.get("bob"), Some(&false));
    assert_eq!(t.members.get("carol"), Some(&false));
    assert_eq!(o.role("alice"), Some(OrgRole::Owner));
    assert_eq!(o.role("bob"), Some(OrgRole::Member));
    assert_eq!(o.role("carol"), Some(OrgRole::Guest));
    for who in ["alice", "bob", "carol"] {
        assert!(s.may_reach_self(app, Some(who)), "{who}");
    }
    assert_eq!((s.file_bytes("org"), s.file_bytes("new")), (0, 100));
    assert_eq!(s.compute.runs["oa"]["r"].payer, "new");
    assert!(!s
        .orgs
        .invites
        .contains_key(&crate::proof::invite_key("into-pad")));
    assert!(s
        .orgs
        .invites
        .contains_key(&crate::proof::invite_key("org-wide")));
    // Its source keeps its own team and people.
    assert!(s.orgs.records["org"].teams.contains_key("pt"));
    assert_eq!(s.orgs.records["org"].role("bob"), Some(OrgRole::Member));
}

/// Without `bring_members` nobody joins the target, so an app whose
/// owner is not a member there is refused: an organization's app is owned
/// by one of its members, and only the owner's own consented transfer
/// changes who that is. Once the owner is a member it moves, and those
/// outside the target stop reaching it.
#[test]
fn an_app_moves_without_its_people_only_to_where_its_owner_is() {
    let (mut m, _alice, _bob) = moving();
    let e = m
        .run_unproven(move_app("oa", "new", "alice", false, Value::Null))
        .unwrap_err();
    assert_eq!(e, super::MOVE_OWNER_NOT_IN_TARGET);
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Member);
    let out = m
        .run_unproven(move_app("oa", "new", "alice", false, Value::Null))
        .unwrap();
    assert_eq!(out["added"], json!([]), "{out}");
    let s = &m.state;
    assert_eq!(s.orgs.records["new"].role("carol"), None);
    assert!(!s.may_reach_self(&s.apps.records["oa"], Some("carol")));
    assert!(s.may_reach_self(&s.apps.records["oa"], Some("bob")));

    // Into a target whose app teams are all closed, without its people:
    // the owner still reaches (and manages) it, with a row of their own.
    let (mut m, _alice, _bob) = moving();
    let target = m.state.orgs.records.get_mut("new").unwrap();
    target.teams.get_mut("qt").unwrap().join = crate::types::TeamJoin::Invite;
    let _prev = target.members.insert("bob".into(), OrgRole::Member);
    let out = m
        .run_unproven(move_app("oa", "new", "alice", false, Value::Null))
        .unwrap();
    let team = out["grants"][0]["team"].as_str().unwrap().to_owned();
    let s = &m.state;
    assert_eq!(
        s.orgs.records["new"].teams[&team].join,
        crate::types::TeamJoin::Invite
    );
    assert_eq!(
        s.orgs.records["new"].teams[&team].members.get("bob"),
        Some(&false)
    );
    assert!(s.may_reach_self(&s.apps.records["oa"], Some("bob")));
    assert!(s.owner_acts_self(&s.apps.records["oa"], "bob"));
}

/// Who moves: the app's manager where it is now, as an admin of the
/// target. A guest, an owner removed from (or who left) the source, an
/// admin of the target demoted to member, and a member of the target
/// who manages nothing are each refused, on the state of the moment, and
/// the app stays where it was.
#[test]
fn only_the_apps_manager_as_the_targets_admin_moves_it() {
    let (mut m, _alice, _bob) = moving();
    let set_role = |m: &mut SystemMachine, org: &str, who: &str, role: Option<OrgRole>| {
        let o = m.state.orgs.records.get_mut(org).unwrap();
        match role {
            Some(r) => {
                let _prev = o.members.insert(who.into(), r);
            }
            None => {
                let _gone = o.members.remove(who);
            }
        }
    };
    let refused = |m: &mut SystemMachine, actor: &str, why: &str| {
        let e = m
            .run_unproven(move_app("oa", "new", actor, true, Value::Null))
            .unwrap_err();
        assert_eq!(e, why, "{actor}");
        assert_eq!(m.state.apps.records["oa"].org.as_str(), "org", "{actor}");
    };
    // Carol, a guest of the source, an admin of the target: no manager.
    set_role(&mut m, "new", "carol", Some(OrgRole::Admin));
    refused(&mut m, "carol", super::ONLY_MANAGERS_MOVE);
    // Bob owns it, but is only a member of the target.
    set_role(&mut m, "new", "bob", Some(OrgRole::Member));
    refused(&mut m, "bob", super::ONLY_ADMINS_MOVE_IN);
    // Made an admin there, then removed from the source (or gone of his
    // own accord: the same row gone): no longer its owner in effect.
    set_role(&mut m, "new", "bob", Some(OrgRole::Admin));
    set_role(&mut m, "org", "bob", None);
    refused(&mut m, "bob", super::ONLY_MANAGERS_MOVE);
    // Back as a member: he moves it.
    set_role(&mut m, "org", "bob", Some(OrgRole::Member));
    let _ok = m
        .run_unproven(move_app("oa", "new", "bob", true, Value::Null))
        .unwrap();
    assert_eq!(m.state.apps.records["oa"].org.as_str(), "new");
    // Moving it to where it is is refused.
    assert!(m
        .run_unproven(move_app("oa", "new", "alice", true, Value::Null))
        .is_err());
}

/// The target pays from the move on, so its quotas must hold what the
/// app holds: its files, and its granted runs (count and fuel). A move
/// past either is refused and changes nothing.
#[test]
fn a_move_past_the_targets_quota_is_refused() {
    let (mut m, _alice, _bob) = moving();
    m.state.fleet.quotas.max_file_bytes_per_org = 150;
    m.state.set_app_file_bytes("oa", 100);
    let app = {
        let mut a = (*m.state.apps.records)["oa"].clone();
        a.app_id = "na".into();
        a.org = "new".into();
        a.access = crate::types::Access::org();
        a.owner = "alice".into();
        a
    };
    let _prev = m.state.apps.records.insert("na".into(), app);
    m.state.set_app_file_bytes("na", 60);
    let e = m
        .run_unproven(move_app("oa", "new", "alice", true, Value::Null))
        .unwrap_err();
    assert!(e.is_quota(), "{e}");
    m.state.set_app_file_bytes("na", 50);

    m.state.fleet.quotas.max_concurrent_runs_per_org = 1;
    let _prev = m.state.compute.runs.insert("oa".into(), granted_run("org"));
    let _prev = m.state.compute.runs.insert("na".into(), granted_run("new"));
    let e = m
        .run_unproven(move_app("oa", "new", "alice", true, Value::Null))
        .unwrap_err();
    assert!(e.is_quota(), "{e}");
    let s = &m.state;
    assert_eq!(s.apps.records["oa"].org.as_str(), "org");
    assert_eq!((s.file_bytes("org"), s.file_bytes("new")), (100, 50));
    assert_eq!(s.orgs.records["new"].role("bob"), None, "nobody joined");

    m.state.fleet.quotas.max_concurrent_runs_per_org = 2;
    let _ok = m
        .run_unproven(move_app("oa", "new", "alice", true, Value::Null))
        .unwrap();
    assert_eq!(m.state.file_bytes("new"), 150);
}

/// A move judges the target's quotas as every other charge does: its own
/// override where the operator set one (`SetOrgQuotas`), else the cluster's.
#[test]
fn a_move_is_judged_by_the_targets_own_quota() {
    let setup = || {
        let (mut m, _alice, _bob) = moving();
        m.state.fleet.quotas.max_file_bytes_per_org = 150;
        m.state.fleet.quotas.max_concurrent_runs_per_org = 1;
        m.state.set_app_file_bytes("oa", 100);
        let _prev = m.state.compute.runs.insert("oa".into(), granted_run("org"));
        let cmd = move_app("oa", "new", "alice", true, Value::Null);
        (m, cmd)
    };

    // The target may hold more than the cluster's default: the move fits.
    let (mut m, cmd) = setup();
    let _prev = m.state.fleet.org_quotas.insert(
        "new".into(),
        super::OrgQuotas {
            max_concurrent_runs: Some(4),
            compute_fuel: None,
            max_file_bytes: Some(1_000),
            ..super::OrgQuotas::default()
        },
    );
    m.state.set_app_file_bytes("na", 0);
    let _prev = m.state.compute.runs.insert("na".into(), granted_run("new"));
    let _ok = m.run_unproven(cmd).unwrap();
    assert_eq!(m.state.apps.records["oa"].org.as_str(), "new");
    assert_eq!(m.state.file_bytes("new"), 100);

    // The target may hold less: the move that fits the default is refused.
    let (mut m, cmd) = setup();
    let _prev = m.state.compute.runs.remove("oa");
    let _prev = m.state.fleet.org_quotas.insert(
        "new".into(),
        super::OrgQuotas {
            max_concurrent_runs: None,
            compute_fuel: None,
            max_file_bytes: Some(50),
            ..super::OrgQuotas::default()
        },
    );
    let e = m.run_unproven(cmd).unwrap_err();
    assert!(e.is_quota(), "{e}");
    assert_eq!(m.state.apps.records["oa"].org.as_str(), "org");
}

/// An app on a team other than its package's app team (a team below it,
/// or a plain team) is refused: those rows, leads and capabilities are
/// the source's grants, which the target's admins never saw. So is a
/// move to an organization that approves none of the releases holding
/// the app now.
#[test]
fn a_move_off_a_sub_team_or_onto_other_releases_is_refused() {
    let (mut m, _alice, _bob) = moving();
    let o = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = o.teams.insert(
        "sub".into(),
        serde_json::from_value(json!({
            "teamId": "sub", "name": "Sub", "parent": "pt", "join": "invite",
            "members": { "bob": true }
        }))
        .unwrap(),
    );
    for team in ["sub", "t"] {
        m.state.apps.records.get_mut("oa").unwrap().access =
            crate::types::Access::team(team.into());
        let e = m
            .run_unproven(move_app("oa", "new", "alice", true, Value::Null))
            .unwrap_err();
        assert_eq!(e, super::MOVE_NEEDS_APP_TEAM, "{team}");
    }
    m.state.apps.records.get_mut("oa").unwrap().access = crate::types::Access::org();
    m.state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .approved_releases
        .insert("2.0.0".into());
    m.state
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .approved_releases
        .insert("3.0.0".into());
    let e = m
        .run_unproven(move_app("oa", "new", "alice", true, Value::Null))
        .unwrap_err();
    assert_eq!(e, super::MOVE_RELEASES_DISJOINT);
    m.state
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .approved_releases
        .insert("2.0.0".into());
    let _ok = m
        .run_unproven(move_app("oa", "new", "alice", true, Value::Null))
        .unwrap();
}

/// The target's mode decides the access: a shared target (some app team
/// closed) gets a closed app team, as its others are; a legacy target
/// (no app team) keeps organization access and gets no team, so moving
/// an app in never changes how it holds its other apps; a target that
/// has the package's app team already uses it.
#[test]
fn a_moved_app_follows_the_targets_mode() {
    let (mut m, _alice, _bob) = moving();
    m.state
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .teams
        .get_mut("qt")
        .unwrap()
        .join = crate::types::TeamJoin::Invite;
    let out = m
        .run_unproven(move_app("oa", "new", "alice", true, Value::Null))
        .unwrap();
    let team = out["grants"][0]["team"].as_str().unwrap().to_owned();
    let t = &m.state.orgs.records["new"].teams[&team];
    assert_eq!(t.join, crate::types::TeamJoin::Invite);
    assert_eq!(
        t.default_capabilities,
        Some(crate::types::caps::CREATE_CHILD_TEAM)
    );
    assert!(m
        .state
        .may_reach_self(&m.state.apps.records["oa"], Some("bob")));

    // A second instance goes onto the same team.
    let app = {
        let mut a = (*m.state.apps.records)["oa"].clone();
        a.app_id = "ob".into();
        a.org = "org".into();
        a.access = crate::types::Access::team("pt".into());
        a
    };
    let _prev = m.state.apps.records.insert("ob".into(), app);
    let out = m
        .run_unproven(move_app("ob", "new", "alice", true, Value::Null))
        .unwrap();
    assert_eq!(out["created"], false, "{out}");
    assert_eq!(out["grants"][0]["team"], team, "{out}");

    // Into a legacy organization: organization access, no team.
    let _prev = m.state.orgs.records.insert(
        "leg".into(),
        serde_json::from_value(json!({
            "orgId": "leg", "name": "Leg", "members": { "alice": "owner" }, "teams": {}
        }))
        .unwrap(),
    );
    let out = m
        .run_unproven(move_app("ob", "leg", "alice", true, Value::Null))
        .unwrap();
    assert_eq!(out["grants"], json!([{ "kind": "org" }]), "{out}");
    assert!(m.state.orgs.records["leg"].teams.is_empty());
    assert!(m
        .state
        .may_reach_self(&m.state.apps.records["ob"], Some("bob")));

    // One app team closed alone (another still open): the team made for
    // the moved app is open, as the other apps' are.
    let (mut m, _alice, _bob) = moving();
    let target = m.state.orgs.records.get_mut("new").unwrap();
    target.teams.get_mut("qt").unwrap().join = crate::types::TeamJoin::Invite;
    let _prev = target.teams.insert(
        "rt".into(),
        serde_json::from_value(json!({
            "teamId": "rt", "name": "R", "join": "everyone", "members": {},
            "metadata": { "app": { "package": "r", "name": "R" } }
        }))
        .unwrap(),
    );
    let out = m
        .run_unproven(move_app("oa", "new", "alice", true, Value::Null))
        .unwrap();
    let team = out["grants"][0]["team"].as_str().unwrap().to_owned();
    let t = &m.state.orgs.records["new"].teams[&team];
    assert_eq!(t.join, crate::types::TeamJoin::Everyone);
    assert_eq!(
        t.default_capabilities,
        Some(crate::types::caps::INVITE_MEMBERS | crate::types::caps::CREATE_CHILD_TEAM)
    );
    assert_eq!(
        m.state.orgs.records["new"].teams["rt"].join,
        crate::types::TeamJoin::Everyone
    );
}

/// An instance only named people reach (a DM) of a package whose app team in the
/// target is closed is reached there only by those in that team: a move
/// with its people gives each one who reaches it now (bob, a member, and
/// carol, a guest) a plain row on that team, and they reach it after. A
/// move an earlier release logged gives none; an open team needs none.
#[test]
fn a_moved_dm_brings_its_people_into_the_targets_closed_app_team() {
    let dm: AppRecord = serde_json::from_value(json!({
        "appId": "dm", "name": "dm", "group": 6, "bundle": "b1", "owner": "bob",
        "org": "org", "grants": [{ "kind": "account", "account": "bob" }, { "kind": "account", "account": "carol" }],
        "replicas": [1, 2, 3], "createdAt": 0
    }))
    .unwrap();
    let np: Team = serde_json::from_value(json!({
        "teamId": "np", "name": "Pad", "join": "invite", "members": { "alice": true },
        "metadata": { "app": { "package": "p", "name": "Pad" } }
    }))
    .unwrap();
    let (mut m, _alice, _bob) = moving();
    let s = &mut m.state;
    let _prev = s.apps.records.insert("dm".into(), dm.clone());
    let _prev = s
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .teams
        .insert("np".into(), np.clone());
    let out = m
        .run_unproven(move_app("dm", "new", "alice", true, Value::Null))
        .unwrap();
    assert_eq!(out["added"], json!(["bob", "carol"]), "{out}");
    let s = &m.state;
    let team = &s.orgs.records["new"].teams["np"];
    assert_eq!(team.members.get("alice"), Some(&true));
    assert_eq!(team.members.get("bob"), Some(&false));
    assert_eq!(team.members.get("carol"), Some(&false));
    for who in ["bob", "carol"] {
        assert!(s.may_reach_self(&s.apps.records["dm"], Some(who)), "{who}");
    }
    assert!(s.owner_acts_self(&s.apps.records["dm"], "bob"));

    // An open app team in the target: its members reach the DM already,
    // and nothing is added.
    let (mut m, _alice, _bob) = moving();
    let s = &mut m.state;
    let _prev = s.apps.records.insert("dm".into(), dm);
    let open = Team {
        join: TeamJoin::Everyone,
        ..np
    };
    let _prev = s
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .teams
        .insert("np".into(), open);
    let _ok = m
        .run_unproven(move_app("dm", "new", "alice", true, Value::Null))
        .unwrap();
    let s = &m.state;
    assert_eq!(s.orgs.records["new"].teams["np"].members.len(), 1);
    assert!(s.may_reach_self(&s.apps.records["dm"], Some("bob")));
}

/// A personal app moves into an organization its owner administers,
/// keeping its access, and its files go to the organization's bill. It
/// is its owner's alone to move, and only into an organization they
/// administer.
#[test]
fn a_personal_app_moves_into_an_organization_its_owner_administers() {
    let (mut m, _alice, _bob) = moving();
    m.state.set_app_file_bytes("app", 7);
    let before = m.state.apps.records["app"].access.clone();
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Admin);
    let e = m
        .run_unproven(move_app("app", "new", "bob", false, Value::Null))
        .unwrap_err();
    assert_eq!(e, super::ONLY_MANAGERS_MOVE);
    let e = m
        .run_unproven(move_app("app", "org", "alice", false, Value::Null))
        .map(|_| ());
    assert!(e.is_ok(), "alice owns org: {e:?}");
    assert_eq!(m.state.apps.records["app"].org.as_str(), "org");
    assert_eq!(m.state.apps.records["app"].access, before);
    assert_eq!(m.state.file_bytes("org"), 7);
    assert_eq!(m.state.file_bytes("account:alice"), 0);

    // Bob's own app, into an organization where he is only a member.
    let app = {
        let mut a = (*m.state.apps.records)["app"].clone();
        a.app_id = "bp".into();
        a.org = p("bob");
        a.owner = "bob".into();
        a
    };
    let _prev = m.state.apps.records.insert("bp".into(), app);
    let e = m
        .run_unproven(move_app("bp", "org", "bob", false, Value::Null))
        .unwrap_err();
    assert_eq!(e, super::ONLY_ADMINS_MOVE_IN);
    let _ok = m
        .run_unproven(move_app("bp", "new", "bob", false, Value::Null))
        .unwrap();
}

/// A `MoveApp` entry that names neither `bring_members` nor `nonce`
/// reads as a move without members, and the state it applies to has no
/// new field: an app's record moved reads and writes as any other.
#[test]
fn a_move_entry_without_its_optional_fields_reads_as_a_plain_move() {
    let cmd: SystemCmd = serde_json::from_value(json!({
        "op": "moveApp", "args": { "app_id": "oa", "to_org": "new", "actor": "alice" }
    }))
    .unwrap();
    let SystemCmd::MoveApp {
        bring_members,
        nonce,
        consent,
        ..
    } = &cmd
    else {
        panic!("{cmd:?}");
    };
    assert!(!bring_members);
    assert!(nonce.is_empty());
    assert!(consent.is_null());
    let (mut m, _alice, _bob) = moving();
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Member);
    let _ok = m.run_unproven(cmd).unwrap();
    let record = serde_json::to_value(&m.state.apps.records["oa"]).unwrap();
    let back: AppRecord = serde_json::from_value(record.clone()).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), record);
}

/// An organization's app is managed by its owner only while they are a
/// member of the organization (`member` or above); once removed, or made
/// a guest, they change its access, metadata or owner, delete it no more.
/// Its upgrades are the organization's owner's and admins' either way.
#[test]
fn an_org_apps_owner_manages_it_only_while_a_member() {
    let (mut m, _alice, mut bob) = org_app_of_bob();
    assert!(m.state.owner_acts_self(&m.state.apps.records["oa"], "bob"));
    assert!(!m.state.may_upgrade(&m.state.apps.records["oa"], "bob"));
    let _ok = m.run(set_app_metadata("oa", "bob")).unwrap();

    for demoted in [Some(OrgRole::Guest), None] {
        let o = m.state.orgs.records.get_mut("org").unwrap();
        match demoted {
            Some(role) => {
                let _prev = o.members.insert("bob".into(), role);
            }
            None => {
                let _gone = o.members.remove("bob");
            }
        }
        let app = &m.state.apps.records["oa"];
        assert!(!m.state.owner_acts_self(app, "bob"), "{demoted:?}");
        assert!(!m.state.manages_app_self(app, "bob"), "{demoted:?}");
        assert!(!m.state.may_upgrade(app, "bob"), "{demoted:?}");
        assert!(m.run(set_access("oa", "bob")).is_err(), "{demoted:?}");
        assert!(m.run(set_app_metadata("oa", "bob")).is_err(), "{demoted:?}");
        assert!(m.run(delete_app("oa", "bob")).is_err(), "{demoted:?}");
        let transfer = transfer_app(&mut bob, "oa", "bob", "carol");
        assert!(m.run(transfer).is_err(), "{demoted:?}");
    }
    let app = &m.state.apps.records["oa"];
    assert_eq!(
        (app.owner.as_str(), &app.access),
        ("bob", &Access::default())
    );
}

/// An app on a team is reached and managed by its owner only while they
/// are in that team: an owner removed from it, who left it, or who lost
/// it when it closed, reaches it, changes it, deletes it and upgrades it
/// no more, and the organization's admins transfer it. Back in the team,
/// they own it again. An entry an earlier release logged (no
/// `owner_in_team`) replays judging the owner without the team.
#[test]
fn an_apps_owner_reaches_and_manages_an_app_on_a_team_only_while_in_it() {
    let (mut m, mut alice, mut bob) = org_app_of_bob();
    let team = |members: &[&str], join: TeamJoin| Team {
        team_id: "t".into(),
        name: "chat".into(),
        parent: None,
        join,
        members: members.iter().map(|a| ((*a).to_owned(), false)).collect(),
        read_only: BTreeSet::new(),
        capabilities: BTreeMap::new(),
        metadata: json!({ "app": { "package": "com.chat" } }),
        removed: BTreeSet::new(),
        default_capabilities: None,
    };
    let set = |m: &mut SystemMachine, t: Team| {
        let _prev = m
            .state
            .orgs
            .records
            .get_mut("org")
            .unwrap()
            .teams
            .insert("t".into(), t);
    };
    set(&mut m, team(&["bob"], TeamJoin::Invite));
    m.state.apps.records.get_mut("oa").unwrap().access = Access::team("t".into());
    let app = m.state.apps.records["oa"].clone();
    assert!(m.state.may_reach_self(&app, Some("bob")));
    assert!(m.state.owner_acts_self(&app, "bob"));
    let _ok = m.run(set_app_metadata("oa", "bob")).unwrap();

    // Kicked or left (no row), closed without them (no row, no longer
    // open), or barred from the open team (`removed`).
    let mut barred = team(&[], TeamJoin::Everyone);
    let _new = barred.removed.insert("bob".into());
    for out in [team(&[], TeamJoin::Invite), barred] {
        set(&mut m, out);
        let app = &m.state.apps.records["oa"];
        assert!(!m.state.may_reach_self(app, Some("bob")));
        assert!(!m.state.owner_acts_self(app, "bob"));
        assert!(!m.state.manages_app_self(app, "bob"));
        assert!(!m.state.may_upgrade(app, "bob"));
        assert!(m.run(set_access("oa", "bob")).is_err());
        assert!(m.run(set_app_metadata("oa", "bob")).is_err());
        assert!(m.run(delete_app("oa", "bob")).is_err());
        assert!(m.run(transfer_app(&mut bob, "oa", "bob", "carol")).is_err());
    }
    // Open to the organization again: Bob, a member, is in it.
    set(&mut m, team(&[], TeamJoin::Everyone));
    assert!(m
        .state
        .may_reach_self(&m.state.apps.records["oa"], Some("bob")));
    assert!(m.state.owner_acts_self(&m.state.apps.records["oa"], "bob"));
    set(&mut m, team(&["carol"], TeamJoin::Invite));
    let _ok = m
        .run(transfer_app(&mut alice, "oa", "alice", "carol"))
        .unwrap();
    assert!(m
        .state
        .owner_acts_self(&m.state.apps.records["oa"], "carol"));
}

/// The organization's admins clean up an app whose owner left: they
/// transfer it to a member or delete it. A member who neither owns nor
/// administers it does neither.
#[test]
fn an_org_admin_transfers_or_deletes_an_app_whose_owner_left() {
    let (mut m, mut alice, _bob) = org_app_of_bob();
    let mut carol = Soft::new("localhost", "http://localhost:3000");
    let _gone = m
        .state
        .orgs
        .records
        .get_mut("org")
        .unwrap()
        .members
        .remove("bob");
    let app = {
        let mut b = m.state.apps.records["oa"].clone();
        b.app_id = "ob".into();
        b
    };
    let _prev = m.state.apps.records.insert("ob".into(), app);
    assert!(m
        .run(transfer_app(&mut carol, "oa", "carol", "carol"))
        .is_err());
    assert!(m.run(delete_app("oa", "carol")).is_err());

    let _ok = m
        .run(transfer_app(&mut alice, "oa", "alice", "carol"))
        .unwrap();
    assert_eq!(m.state.apps.records["oa"].owner, "carol");
    assert!(m
        .state
        .owner_acts_self(&m.state.apps.records["oa"], "carol"));
    let _ok = m.run(delete_app("ob", "alice")).unwrap();
    assert!(!m.state.apps.records.contains_key("ob"));
}

/// A member owner of an organization's app, and the owner of an app in an
/// organization of their own, manage it.
#[test]
fn a_member_owner_and_a_sole_owner_manage_their_apps() {
    let (mut m, mut alice, mut bob) = org_app_of_bob();
    let _ok = m.run(set_access("oa", "bob")).unwrap();
    let _ok = m.run(set_app_metadata("oa", "bob")).unwrap();
    let _ok = m.run(transfer_app(&mut bob, "oa", "bob", "carol")).unwrap();
    assert_eq!(m.state.apps.records["oa"].owner, "carol");

    // `app` is alice's, in an organization she alone is in: it is handed only to a member.
    assert!(m
        .state
        .owner_acts_self(&m.state.apps.records["app"], "alice"));
    assert!(!m
        .state
        .manages_app_self(&m.state.apps.records["app"], "bob"));
    let _ok = m.run(set_access("app", "alice")).unwrap();
    let _ok = m.run(set_app_metadata("app", "alice")).unwrap();
    assert!(m
        .run(transfer_app(&mut alice, "app", "alice", "bob"))
        .is_err());
    let _ok = m.run(delete_app("app", "alice")).unwrap();
    assert!(!m.state.apps.records.contains_key("app"));
}

/// A move is signed once, over its target: the union step applies with
/// the signature and leaves it unspent, the target spends it, and the
/// union replayed after the move is refused.
#[test]
fn a_replica_move_is_signed_once_over_its_target() {
    let (mut m, ..) = proven_cluster();
    let set = |replicas: &[u64], proof: &serde_json::Value| SystemCmd::SetReplicas {
        app_id: "app".into(),
        replicas: replicas.to_vec(),
        step: None,
        proof: proof.clone(),
    };
    let proof = signed("app", "__set_replicas", &json!({ "replicas": [2, 3, 4] }));
    assert!(m.run(set(&[2, 3, 4], &serde_json::Value::Null)).is_err());
    let other = signed("app", "__set_replicas", &json!({ "replicas": [1, 3, 4] }));
    assert!(m.run(set(&[2, 3, 4], &other)).is_err(), "another target");
    let elsewhere = signed("other", "__set_replicas", &json!({ "replicas": [2, 3, 4] }));
    assert!(m.run(set(&[2, 3, 4], &elsewhere)).is_err(), "another app");
    assert!(
        m.run(set(&[1, 2, 3, 4, 9], &proof)).is_err(),
        "not the union"
    );

    let _ok = m.run(set(&[1, 2, 3, 4], &proof)).unwrap();
    assert_eq!(m.state.apps.records["app"].replicas, [1, 2, 3, 4]);
    let _ok = m.run(set(&[4, 3, 2], &proof)).unwrap();
    assert_eq!(m.state.apps.records["app"].replicas, [4, 3, 2]);
    assert_eq!(
        m.run(set(&[1, 2, 3, 4], &proof)).unwrap_err(),
        "that consent was used already",
        "the union step replayed after the move"
    );
    assert!(
        m.run(set(&[2, 3, 4], &proof)).is_err(),
        "the final step replayed"
    );
    assert_eq!(m.state.apps.records["app"].replicas, [4, 3, 2]);
}

/// A machine on the cluster version that brings a move's steps.
fn cluster_with_move_steps() -> SystemMachine {
    let (mut m, ..) = proven_cluster();
    *m.state.cluster_version = Some(cluster_version::supported().to_owned());
    m
}

/// A step of a move of "app" under `proof`.
fn step(replicas: &[u64], step: MoveStep, proof: &Value) -> SystemCmd {
    SystemCmd::SetReplicas {
        app_id: "app".into(),
        replicas: replicas.to_vec(),
        step: Some(step),
        proof: proof.clone(),
    }
}

/// The beginning of a move whose writer read the app's record in `m`.
fn begins(m: &SystemMachine) -> MoveStep {
    let app = &m.state.apps.records["app"];
    MoveStep::Begin {
        org: app.org.clone(),
        epoch: app.replicas_epoch,
    }
}

/// Only the move the record names may end. One that a newer move, or a restore into a new
/// group, took the place of is refused, and cannot begin again; the one under way may begin
/// again (a caller's retry) and ends once.
#[test]
fn a_move_another_took_the_place_of_never_ends() {
    let mut m = cluster_with_move_steps();
    let _ok = m.run_unproven(raw_bundle("alice", "b1", 5)).unwrap();
    let org = m.state.apps.records["app"].org.clone();
    let to = |n: u64| {
        let args = json!({ "org": org, "replicas": [n] });
        signed("app", "__set_replicas", &args)
    };
    let (old, new) = (to(2), to(4));
    let app = |m: &SystemMachine| m.state.apps.records["app"].clone();

    let began = m.run(step(&[1, 2, 3], begins(&m), &old)).unwrap();
    assert_eq!(began["move"], json!(app(&m).moving));
    let _again = m.run(step(&[1, 2, 3], begins(&m), &old)).unwrap();
    let _ok = m.run(step(&[1, 2, 3, 4], begins(&m), &new)).unwrap();
    let late = m.run(step(&[2], MoveStep::Finish, &old)).unwrap_err();
    assert_eq!(late, MOVE_REPLACED);
    let again = m.run(step(&[1, 2, 3, 4], begins(&m), &old));
    assert_eq!(again.unwrap_err(), "that consent was used already");
    let _ok = m.run(step(&[4], MoveStep::Finish, &new)).unwrap();
    assert_eq!((app(&m).replicas, app(&m).moving), (vec![4], None));
    assert!(m.run(step(&[4], MoveStep::Finish, &new)).is_err());

    // Nor may a move end in the group a restore put the app in.
    let back = to(1);
    let _ok = m.run(step(&[4, 1], begins(&m), &back)).unwrap();
    let source = crate::types::RestoreSource {
        name: "b".into(),
        sha256: String::new(),
        index: 1,
    };
    let _ok = m
        .run_unproven(SystemCmd::RestoreApp {
            left: None,
            use_backup_secrets: false,
            app_id: "app".into(),
            replicas: vec![4],
            bundle: "b1".into(),
            compute_bundle: None,
            source,
            proof: Value::Null,
        })
        .unwrap();
    let late = m.run(step(&[1], MoveStep::Finish, &back));
    assert_eq!(late.unwrap_err(), MOVE_REPLACED);
    assert_eq!(app(&m).replicas, [4]);
}

/// A move begins only on the record its writer read: not in the group a restore put the app in, and
/// not over a move that began since, or ended, though the nodes of both make the same set.
#[test]
fn a_move_begins_only_on_the_record_it_read() {
    let mut m = cluster_with_move_steps();
    let _ok = m.run_unproven(raw_bundle("alice", "b1", 5)).unwrap();
    *m.state.apps.next_group = m.state.apps.records["app"].group;
    let org = m.state.apps.records["app"].org.clone();
    let to = |ids: &[u64]| {
        let args = json!({ "org": org, "replicas": ids });
        signed("app", "__set_replicas", &args)
    };
    let all = [1, 2, 3, 4];

    let read = begins(&m);
    let newer = to(&[1, 3, 4]);
    let _ok = m.run(step(&all, begins(&m), &newer)).unwrap();
    let late = m.run(step(&all, read.clone(), &to(&[1, 2, 4])));
    assert_eq!(late.unwrap_err(), MOVE_REPLACED);
    let _ok = m.run(step(&[1, 3, 4], MoveStep::Finish, &newer)).unwrap();
    let late = m.run(step(&all, read, &to(&[1, 2, 4])));
    assert_eq!(late.unwrap_err(), MOVE_REPLACED);

    // Nor where the newer move ended on the nodes the record named before it.
    let read = begins(&m);
    let same = to(&[1, 3, 4]);
    let _ok = m.run(step(&[1, 3, 4], begins(&m), &same)).unwrap();
    let _ok = m.run(step(&[1, 3, 4], MoveStep::Finish, &same)).unwrap();
    let late = m.run(step(&all, read, &to(&[1, 2, 4])));
    assert_eq!(late.unwrap_err(), MOVE_REPLACED);

    let read = begins(&m);
    let _ok = m
        .run_unproven(SystemCmd::RestoreApp {
            left: None,
            app_id: "app".into(),
            replicas: vec![3, 1, 4],
            bundle: "b1".into(),
            compute_bundle: None,
            source: crate::types::RestoreSource {
                name: "b".into(),
                sha256: String::new(),
                index: 1,
            },
            use_backup_secrets: false,
            proof: Value::Null,
        })
        .unwrap();
    let late = m.run(step(&all, read, &to(&[1, 2, 4])));
    assert_eq!(late.unwrap_err(), MOVE_REPLACED);
    assert_eq!(m.state.apps.records["app"].replicas, [3, 1, 4]);
}

/// A move to another organization counts too, and a move begins only in the organization its writer
/// read the app in, whatever epoch the record it carried has. Below the cluster version of a move's
/// steps nothing counts, so every node's record stays the same.
#[test]
fn a_move_begins_only_in_the_organization_it_read_the_app_in() {
    let epoch = |m: &SystemMachine| m.state.apps.records["oa"].replicas_epoch;
    let begin = |org: &str, epoch| SystemCmd::SetReplicas {
        app_id: "oa".into(),
        replicas: vec![1, 2, 3],
        step: Some(MoveStep::Begin {
            org: org.into(),
            epoch,
        }),
        proof: signed(
            "oa",
            "__set_replicas",
            &json!({ "org": "new", "replicas": [2] }),
        ),
    };
    let mut s = shards();
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    let _landed = land(&mut s.target, "new", VISIT, true);
    let mut m = s.target;
    assert_eq!(epoch(&m), 1);
    for (org, epoch) in [("org", 1), ("new", 0)] {
        let late = m.run(begin(org, epoch)).unwrap_err();
        assert_eq!(late, MOVE_REPLACED, "{org} {epoch}");
    }
    let _ok = m.run(begin("new", 1)).unwrap();
    assert_eq!(epoch(&m), 2);

    let (mut m, ..) = moving();
    *m.state.cluster_version = Some("1.0.13".into());
    let bring = move_app("oa", "new", "alice", true, Value::Null);
    let _ok = m.run_unproven(bring).unwrap();
    let end = SystemCmd::SetReplicas {
        app_id: "oa".into(),
        replicas: vec![2],
        step: None,
        proof: Value::Null,
    };
    let _ok = m.run_unproven(end).unwrap();
    assert_eq!(epoch(&m), 0);
}

/// A leader on a release before the steps writes none: refused once the cluster has them, or
/// the end of its move could undo a newer one.
#[test]
fn a_move_without_its_step_is_refused_once_the_cluster_has_them() {
    let mut m = cluster_with_move_steps();
    let proof = signed("app", "__set_replicas", &json!({ "replicas": [2] }));
    let end = SystemCmd::SetReplicas {
        app_id: "app".into(),
        replicas: vec![2],
        step: None,
        proof,
    };
    assert_eq!(m.run(end).unwrap_err(), MOVE_NAMES_NO_STEP);
}

/// A group whose copy of the cluster version is behind takes no step, and a record under a move
/// refuses a write without one whatever that copy says.
#[test]
fn a_group_behind_the_cluster_version_mixes_no_moves_with_and_without_steps() {
    let mut m = cluster_with_move_steps();
    let version = m.state.cluster_version.clone();
    let org = m.state.apps.records["app"].org.clone();
    let to = |n: u64| {
        let args = json!({ "org": org, "replicas": [n] });
        signed("app", "__set_replicas", &args)
    };
    let (old, new) = (to(2), to(4));
    let begin = step(&[1, 2, 3, 4], begins(&m), &new);

    *m.state.cluster_version = Some("1.0.0".to_owned());
    assert_eq!(m.run(begin.clone()).unwrap_err(), MOVE_STEPS_TOO_EARLY);

    *m.state.cluster_version = version;
    let _ok = m.run(begin).unwrap();
    let under_way = m.state.apps.records["app"].clone();
    *m.state.cluster_version = Some("1.0.0".to_owned());
    for replicas in [vec![2], vec![1, 2, 3, 4]] {
        let end = SystemCmd::SetReplicas {
            app_id: "app".into(),
            replicas,
            step: None,
            proof: old.clone(),
        };
        assert_eq!(m.run(end).unwrap_err(), MOVE_NAMES_NO_STEP);
    }
    let kept = &m.state.apps.records["app"];
    assert_eq!(
        (&kept.replicas, &kept.moving),
        (&under_way.replicas, &under_way.moving)
    );
}

/// The highest group of a block is that of any app in the block, whosever it is.
#[test]
fn the_highest_group_of_a_block_is_over_every_app() {
    use crate::system::shard::{tenant_app_groups, TENANT_GROUP_BASE};
    let (mut m, ..) = proven_cluster();
    let (own, other) = (TENANT_GROUP_BASE, TENANT_GROUP_BASE + 1);
    let app = m.state.apps.records["app"].clone();
    let mut hold = |id: &str, org: &str, group: u64| {
        let (app_id, org) = (id.to_owned(), org.to_owned());
        let held = AppRecord {
            app_id,
            org,
            group,
            ..app.clone()
        };
        let _prev = m.state.apps.records.insert(id.to_owned(), held);
        [own, other].map(|t| m.state.apps.highest_group_of(t) - tenant_app_groups(t))
    };
    assert_eq!(hold("first", "org", tenant_app_groups(own) + 1), [1, 0]);
    let moved_out = tenant_app_groups(own) + 5;
    assert_eq!(hold("moved-out", "elsewhere", moved_out), [5, 0]);
    let moved_in = tenant_app_groups(other) + 9;
    assert_eq!(hold("moved-in", "org", moved_in), [5, 9]);
}

/// A restore is the operator's decision over one backup (`<app> /
/// __restore_app / { backup, sha256 }`), spent once. It moves the app to
/// a new group seeded by its first replica, on the bundle the backup's
/// state runs, and only the seed's `FinishRestore` for that group ends it.
#[test]
fn a_restore_is_signed_over_its_backup_and_ends_in_its_own_group() {
    let (mut m, ..) = proven_cluster();
    // The fixture puts the app in group 2 directly; `CreateApp` would have
    // allocated that group and left `next_group` at it.
    *m.state.apps.next_group = m.state.apps.records["app"].group;
    let _prev = m.state.packages.bundles.insert(
        "b0".into(),
        serde_json::from_value(json!({ "hash": "b0", "size": 1, "uploadedBy": "alice" })).unwrap(),
    );
    let source = |name: &str| crate::types::RestoreSource {
        name: name.into(),
        sha256: "ab".into(),
        index: 7,
    };
    let restore =
        |bundle: &str, replicas: &[u64], proof: &serde_json::Value| SystemCmd::RestoreApp {
            left: None,
            use_backup_secrets: false,
            app_id: "app".into(),
            replicas: replicas.to_vec(),
            bundle: bundle.into(),
            compute_bundle: None,
            source: source("7.2.x.snap"),
            proof: proof.clone(),
        };
    let args = json!({ "backup": "7.2.x.snap", "sha256": "ab" });
    let proof = signed("app", "__restore_app", &args);
    assert!(m
        .run(restore("b0", &[2, 1, 3], &serde_json::Value::Null))
        .is_err());
    let other = signed(
        "app",
        "__restore_app",
        &json!({ "backup": "8.2.x.snap", "sha256": "ab" }),
    );
    assert!(
        m.run(restore("b0", &[2, 1, 3], &other)).is_err(),
        "another backup"
    );
    let elsewhere = signed("other", "__restore_app", &args);
    assert!(
        m.run(restore("b0", &[2, 1, 3], &elsewhere)).is_err(),
        "another app"
    );
    assert_eq!(
        m.run(restore("gone", &[2, 1, 3], &proof)).unwrap_err(),
        crate::system::RESTORE_BUNDLE_GONE
    );
    assert!(
        m.run(restore("b0", &[2, 9], &proof)).is_err(),
        "an unknown node"
    );
    assert!(
        m.run(restore("b0", &[2, 2], &proof)).is_err(),
        "a node twice"
    );

    let before = m.state.apps.records["app"].group;
    let out = m.run(restore("b0", &[2, 1, 3], &proof)).unwrap();
    let app = m.state.apps.records["app"].clone();
    assert_eq!(out["group"], json!(app.group));
    assert!(app.group > before && app.group == *m.state.apps.next_group);
    assert_eq!(
        (app.bundle.as_str(), app.replicas.as_slice()),
        ("b0", &[2, 1, 3][..])
    );
    assert_eq!(
        app.restore,
        Some(crate::types::PendingRestore {
            secrets_as_of: None,
            seed: Some(2),
            source: Some(source("7.2.x.snap")),
            use_backup_secrets: false,
        })
    );
    assert_eq!(
        m.run(restore("b0", &[2, 1, 3], &proof)).unwrap_err(),
        "that consent was used already"
    );
    let finish = |group: u64| SystemCmd::FinishRestore {
        secrets_confirmed: false,
        app_id: "app".into(),
        group,
    };
    assert!(m.run(finish(before)).is_err(), "the group before");
    let _ok = m.run(finish(app.group)).unwrap();
    assert_eq!(m.state.apps.records["app"].restore, None);
    assert!(m.run(finish(app.group)).is_err(), "nothing under way");
}

/// A restore that says which group its app leaves is refused once the app is in another one, and what
/// its seed did not read again stays in the app's record until the backup's values take its place.
#[test]
fn a_restore_leaves_the_group_its_seed_read() {
    use crate::types::LeftGroup;
    let (mut m, ..) = proven_cluster();
    *m.state.apps.next_group = m.state.apps.records["app"].group;
    let bundle = json!({ "hash": "b0", "size": 1, "uploadedBy": "alice" });
    let bundles = &mut m.state.packages.bundles;
    let _prev = bundles.insert("b0".into(), serde_json::from_value(bundle).unwrap());
    let source: crate::types::RestoreSource =
        serde_json::from_value(json!({ "name": "n", "sha256": "ab", "index": 7 })).unwrap();
    let restore = |group: u64, as_of: Option<u64>| SystemCmd::RestoreApp {
        app_id: "app".into(),
        replicas: vec![2, 1, 3],
        bundle: "b0".into(),
        compute_bundle: None,
        source: source.clone(),
        use_backup_secrets: as_of.is_none(),
        left: Some(LeftGroup {
            group,
            secrets_as_of: as_of,
        }),
        proof: serde_json::Value::Null,
    };
    let before = m.state.apps.records["app"].group;
    let refused = m.run_unproven(restore(before + 1, Some(5)));
    assert_eq!(refused.unwrap_err(), crate::system::APP_GROUP_CHANGED);
    assert_eq!(m.state.apps.records["app"].group, before);
    // What it says, whether the seed read them again, and what the record says then.
    for (as_of, secrets_confirmed, says) in [
        (Some(5), true, None),
        (Some(6), false, Some(6)),
        (Some(7), true, Some(6)),
        (Some(8), false, Some(8)),
        (None, false, None),
    ] {
        let group = m.state.apps.records["app"].group;
        let _ok = m.run_unproven(restore(group, as_of)).unwrap();
        let _ok = m
            .run_unproven(SystemCmd::FinishRestore {
                app_id: "app".into(),
                group: m.state.apps.records["app"].group,
                secrets_confirmed,
            })
            .unwrap();
        assert_eq!(m.state.apps.records["app"].secrets_as_of, says, "{as_of:?}");
    }
}

/// What is signed for a restore and an undo, byte for byte: only one that uses the backup's secret
/// values says so.
#[test]
fn a_restore_and_an_undo_state_the_backups_secret_values_only_where_used() {
    let mut m = SystemMachine::default();
    let mut put = |id: &str, more: serde_json::Value| {
        let mut app = json!({ "appId": id, "name": id, "group": 2, "bundle": "b2", "owner": "o",
            "org": "g", "replicas": [1], "createdAt": 0 });
        app.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let _prev = (m.state.apps.records).insert(id.into(), serde_json::from_value(app).unwrap());
    };
    put(
        "free",
        json!({ "restorePoint": { "fromBundle": "b1", "toBundle": "b2", "at": 1, "by": "o",
        "file": { "node": 1, "group": 2, "source": { "name": "p", "sha256": "cd", "index": 3 } } } }),
    );
    put(
        "pinned",
        json!({ "lineage": { "package": "p", "signerId": "s", "floor": "1.0.0" } }),
    );
    let source = crate::types::RestoreSource {
        name: "7.snap".into(),
        sha256: "ab".into(),
        index: 7,
    };
    let text = |subject: &str, method: &str, args: &serde_json::Value| {
        crate::proof::Statement::new(subject, method, args).args
    };
    let restore = |app: &str, chosen| {
        let args = (m.state).restore_args(app, &source, ("b1", None), (2, &[1]), chosen);
        text(app, "__restore_app", &args)
    };
    assert_eq!(
        restore("free", false),
        r#"{"backup":"7.snap","sha256":"ab"}"#
    );
    assert_eq!(
        restore("free", true),
        r#"{"backup":"7.snap","sha256":"ab","useBackupSecrets":true}"#
    );
    assert_eq!(
        restore("pinned", false),
        r#"{"backup":"7.snap","sha256":"ab","bundle":"b1","computeBundle":null}"#
    );
    assert_eq!(
        restore("pinned", true),
        r#"{"backup":"7.snap","sha256":"ab","bundle":"b1","computeBundle":null,"useBackupSecrets":true}"#
    );
    let undo = |chosen| {
        let args = m.state.undo_args([&"free".to_owned()], chosen);
        text("free", "__undo_upgrade", &args)
    };
    let apps = r#"{"apps":{"free":{"to":null,"bundle":"b1","from":null,"restorePoint":"cd"}}"#;
    assert_eq!(undo(false), format!("{apps}}}"));
    assert_eq!(undo(true), format!(r#"{apps},"useBackupSecrets":true}}"#));
}

/// Every part of a restore a statement names, and one statement for one group: from the cluster
/// version that brings it, a restore that differs in any of them from what was signed is refused.
#[test]
fn a_restore_does_only_what_its_statement_names() {
    use crate::system::cluster_version::Feature;
    use crate::types::LeftGroup;
    let (mut m, ..) = proven_cluster();
    bring(&mut m, Feature::OperatorStatements);
    let group = m.state.apps.records["app"].group;
    *m.state.apps.next_group = group;
    for bundle in ["b0", "b1"] {
        let record = json!({ "hash": bundle, "size": 1, "uploadedBy": "alice" });
        let record = serde_json::from_value(record).unwrap();
        let _prev = m.state.packages.bundles.insert(bundle.into(), record);
    }
    let org = m.state.apps.records["app"].org.clone();
    let args = json!({ "org": org, "backup": "7.2.x-unproven.snap", "sha256": "ab", "index": 7, "unproven": true,
        "group": group, "replicas": [2, 1, 3], "bundle": "b0", "computeBundle": null,
        "useBackupSecrets": false });
    let command = |change: &dyn Fn(&mut SystemCmd), args: &Value| {
        let mut cmd = signed_restore("b0", None, &Value::Null);
        if let SystemCmd::RestoreApp {
            source,
            left,
            proof,
            ..
        } = &mut cmd
        {
            source.name = "7.2.x-unproven.snap".into();
            *left = Some(LeftGroup {
                group,
                secrets_as_of: Some(5),
            });
            *proof = signed("app", "__restore_app", args);
        }
        change(&mut cmd);
        cmd
    };
    type Change = fn(&mut SystemCmd);
    let changes: [(&str, Change); 8] = [
        ("backup", |c| {
            if let SystemCmd::RestoreApp { source, .. } = c {
                source.name = "8.snap".into()
            }
        }),
        ("sha256", |c| {
            if let SystemCmd::RestoreApp { source, .. } = c {
                source.sha256 = "cd".into()
            }
        }),
        ("index", |c| {
            if let SystemCmd::RestoreApp { source, .. } = c {
                source.index = 8
            }
        }),
        ("group", |c| {
            if let SystemCmd::RestoreApp {
                left: Some(left), ..
            } = c
            {
                left.group += 1
            }
        }),
        ("replicas", |c| {
            if let SystemCmd::RestoreApp { replicas, .. } = c {
                replicas.swap(0, 1)
            }
        }),
        ("bundle", |c| {
            if let SystemCmd::RestoreApp { bundle, .. } = c {
                *bundle = "b1".into()
            }
        }),
        ("computeBundle", |c| {
            if let SystemCmd::RestoreApp { compute_bundle, .. } = c {
                *compute_bundle = Some("c0".into())
            }
        }),
        ("useBackupSecrets", |c| {
            if let SystemCmd::RestoreApp {
                use_backup_secrets, ..
            } = c
            {
                *use_backup_secrets = true
            }
        }),
    ];
    for (part, change) in changes {
        assert_eq!(
            m.run(command(&change, &args)).unwrap_err(),
            "the consent is for another change",
            "{part}"
        );
    }
    let before = json!({ "backup": "7.2.x-unproven.snap", "sha256": "ab" });
    let mut proven = args.clone();
    proven["unproven"] = json!(false);
    let mut elsewhere = args.clone();
    elsewhere["org"] = json!("other");
    for stated in [&before, &proven, &elsewhere] {
        let refused = m.run(command(&|_| (), stated)).unwrap_err();
        assert_eq!(refused, "the consent is for another change", "{stated}");
    }
    let _ok = m.run(command(&|_| (), &args)).unwrap();
    // The app is in another group now: a second statement over the first one does nothing.
    let refused = m.run(command(&|_| (), &args)).unwrap_err();
    assert_eq!(refused, crate::system::APP_GROUP_CHANGED);
}

/// A new app's id has the form a node gives one, from the cluster version that brings the rule.
#[test]
fn a_new_app_has_an_id_of_the_form_a_node_gives() {
    use crate::system::cluster_version::Feature;
    // Of releases 1.0.0-rc.47 to rc.49: base64url of 16 bytes, starting with no `-`.
    let given = ["AAECAwQFBgcICQoLDA0ODw", "_-AAAAAAAAAAAAAAAAAAAA"];
    let others = [
        "kv",
        "",
        "-AECAwQFBgcICQoLDA0ODw",
        "AAECAwQFBgcICQoLDA0ODw==",
        "AAECAwQFBgcICQoLDA0O",
        "AAECAwQFBgcICQoLDA0ODxA",
        "AAECAwQFBgcICQoLDA0OD/",
        "AAECAwQFBgcICQoLDA0ODx",
        "../AwQFBgcICQoLDA0ODw",
    ];
    let refused = |brought: bool, id: &str| {
        let (mut m, ..) = proven_cluster();
        if brought {
            bring(&mut m, Feature::OperatorStatements);
        }
        let mut app = m.state.apps.records["app"].clone();
        app.app_id = id.into();
        crate::system::apps::check_new_app_id(&m.state, &app).is_err()
    };
    for id in given {
        assert!(!refused(true, id), "{id}");
    }
    for id in others {
        assert!(refused(true, id), "{id}");
        assert!(!refused(false, id), "{id}: below the version");
    }
}

/// The command and the statement agree on whose secret values are used, or it is refused.
#[test]
fn a_restore_is_refused_where_its_statement_says_other_secret_values() {
    let args = json!({ "backup": "7.2.x.snap", "sha256": "ab" });
    let mut chosen = args.clone();
    chosen["useBackupSecrets"] = json!(true);
    for (command, stated, taken) in [
        (false, &args, true),
        (true, &chosen, true),
        (true, &args, false),
        (false, &chosen, false),
    ] {
        let (mut m, ..) = proven_cluster();
        *m.state.apps.next_group = m.state.apps.records["app"].group;
        let bundle = json!({ "hash": "b0", "size": 1, "uploadedBy": "alice" });
        let bundle = serde_json::from_value(bundle).unwrap();
        let _prev = m.state.packages.bundles.insert("b0".into(), bundle);
        let restore = SystemCmd::RestoreApp {
            left: None,
            use_backup_secrets: command,
            app_id: "app".into(),
            replicas: vec![2, 1, 3],
            bundle: "b0".into(),
            compute_bundle: None,
            source: crate::types::RestoreSource {
                name: "7.2.x.snap".into(),
                sha256: "ab".into(),
                index: 7,
            },
            proof: signed("app", "__restore_app", stated),
        };
        assert_eq!(restore.features().is_empty(), !command);
        assert_eq!(m.run(restore).is_ok(), taken, "{command}: {stated}");
        let under_way = m.state.apps.records["app"].restore.as_ref();
        assert_eq!(
            under_way.map(|r| r.use_backup_secrets),
            taken.then_some(command)
        );
    }
}

/// A release that ships the WASM of an earlier one of its package is an
/// upgrade of its own: an instance running it is upgraded as that
/// release says, not as the first release with that WASM did. An
/// `owner` release is its owners' even when a `publisher` one shipped
/// the same WASM first.
#[test]
fn an_instance_is_upgraded_as_the_release_it_runs_says() {
    use crate::types::caps::MANAGE_PACKAGE;
    let (key, signer) = publisher_key(10);
    let mut m = publishing(&signer, "publisher");
    if let Some(o) = m.state.orgs.records.get_mut("pub") {
        let _prev = o.capabilities.insert("bob".into(), MANAGE_PACKAGE);
    }
    let _ok = m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 0, "pam"))
        .unwrap();
    // 2.0.0 gives upgrades to owners and ships 1.0.0's WASM.
    let _ok = m
        .run_unproven(SystemCmd::InstallPackage {
            package: "p".into(),
            signer_id: signer.clone(),
            release: serde_json::from_value(json!({
                "version": "2.0.0", "mpk": "20", "mpkSize": 1, "source": "upload",
                "services": { "": "b1" }, "installedBy": "pam", "installedAt": 0,
                "upgrades": "owner"
            }))
            .unwrap(),
        })
        .unwrap();
    instance_of(
        &mut m,
        "own",
        "b1",
        json!({ "package": "p", "version": "2.0.0" }),
    );
    let may = |m: &SystemMachine, app: &str, who: &str| {
        m.state.may_upgrade(&m.state.apps.records[app], who)
    };
    assert!(may(&m, "own", "cora"), "the owner upgrades it");
    assert!(
        !may(&m, "own", "pam") && !may(&m, "own", "bob"),
        "the publisher does not"
    );
    assert!(!m.state.upgrades_unbound(&m.state.apps.records["own"]));
    // Whatever its release says, the organization's owner approves an instance's upgrades.
    assert!(may(&m, "inst", "cora") && !may(&m, "inst", "bob"));

    let e = m
        .run_unproven(upgrade_to("own", "pam", "b1", Some(("p", "2.0.0"))))
        .unwrap_err();
    assert_eq!(e, NOT_AN_UPGRADE_APPROVER, "{e}");
    let e = m
        .run_unproven(upgrade_to("own", "cora", "b2", Some(("p", "1.1.0"))))
        .unwrap_err();
    assert!(
        e.message().contains("not moved"),
        "never to a publisher release: {e}"
    );
}

/// Only an owner or admin of an app's
/// organization approves its upgrades, whatever its package declares: not the app's
/// creator as a member, a team's lead or a member holding `MANAGE_PACKAGE`, nor
/// the publisher's organization for an instance elsewhere; a `publisher` package's
/// instance is its organization's to upgrade, its key bound or not. Judged at apply.
/// Runs and upgrade keys follow the same rule.
#[test]
fn only_an_organizations_owner_and_admins_approve_its_upgrades() {
    use super::NOT_AN_UPGRADE_APPROVER;
    use crate::types::caps::MANAGE_PACKAGE;
    let (key, signer) = publisher_key(14);
    let mut m = publishing(&signer, "owner");
    for who in ["eve", "lee", "mia"] {
        let _ok = m.run_unproven(account(who)).unwrap();
    }
    if let Some(o) = m.state.orgs.records.get_mut("cust") {
        for (who, role) in [
            ("eve", crate::types::OrgRole::Admin),
            ("lee", crate::types::OrgRole::Member),
            ("mia", crate::types::OrgRole::Member),
        ] {
            let _prev = o.members.insert(who.into(), role);
        }
        let _prev = o.capabilities.insert("mia".into(), MANAGE_PACKAGE);
        let _prev = o.teams.insert(
            "t".into(),
            serde_json::from_value(json!({
                "teamId": "t", "name": "T", "join": "invite",
                "members": { "lee": true, "dan": false }
            }))
            .unwrap(),
        );
    }
    for (id, grants) in [
        ("mine", json!([{ "kind": "org" }])),
        ("onteam", json!([{ "kind": "team", "team": "t" }])),
    ] {
        let _prev = m.state.apps.records.insert(
            id.into(),
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 4, "bundle": "b1", "owner": "dan",
                "org": "cust", "grants": grants, "replicas": [1], "createdAt": 0,
                "release": { "package": "p", "version": "1.0.0" }
            }))
            .unwrap(),
        );
    }
    let may = |m: &SystemMachine, app: &str, who: &str| {
        m.state.may_upgrade(&m.state.apps.records[app], who)
    };
    // The owner and admins only: not the creator as a member, the team's lead or a holder
    // of the capability.
    for app in ["mine", "onteam"] {
        for (who, expected) in [
            ("cora", true),
            ("eve", true),
            ("dan", false),
            ("lee", false),
            ("mia", false),
            ("pam", false),
        ] {
            assert_eq!(may(&m, app, who), expected, "{app} {who}");
        }
    }
    let up = |app: &str, who: &str| upgrade_to(app, who, "b2", Some(("p", "1.1.0")));
    assert!(upgrade_to("mine", "dan", "b2", None).features().is_empty());
    for (app, who) in [("mine", "dan"), ("onteam", "lee"), ("mine", "mia")] {
        assert_eq!(
            m.run_unproven(up(app, who)),
            Err(NOT_AN_UPGRADE_APPROVER.into()),
            "{app} {who}"
        );
    }
    let _ok = m.run_unproven(up("onteam", "eve")).unwrap();
    let _ok = m.run_unproven(up("mine", "cora")).unwrap();
    assert_eq!(m.state.apps.records["mine"].bundle, "b2");
    // A run: only the organization's owner or an admin starts one.
    let run = |by: &str, id: &str| -> SystemCmd {
        serde_json::from_value(json!({ "op": "startUpgradeRun", "args": { "org": "cust",
            "run": { "runId": id, "package": "p", "version": "1.1.0", "by": by,
                "startedAt": 1, "apps": [], "done": [], "failed": {}, "finished": false } } }))
        .unwrap()
    };
    assert_eq!(
        m.run_unproven(run("mia", "r1")),
        Err(NOT_AN_UPGRADE_APPROVER.into())
    );
    let _ok = m.run_unproven(run("eve", "r2")).unwrap();

    // An upgrade key: made only for an account the rule lets upgrade the app.
    let record = |account: &str| super::ApiKeyRecord {
        key_id: "k1".into(),
        account: account.into(),
        label: "ci".into(),
        apps: None,
        package: None,
        org: None,
        methods: None,
        legacy_pipelines: None,
        read_only: false,
        allow_confirm: false,
        expires_at: 100,
        upgrades: Some(crate::types::UpgradeScope {
            app: "inst".into(),
            package: "p".into(),
            signer: signer.clone(),
            proof_key: String::new(),
        }),
    };
    let fits = |account: &str| {
        let r = record(account);
        m.state.upgrade_key_fits(&r, r.upgrades.as_ref().unwrap())
    };
    assert_eq!(fits("mia"), Err(NOT_AN_UPGRADE_APPROVER));
    assert_eq!(fits("eve"), Ok(()));

    // A package its publisher upgrades: the customer's owner and admins approve, the
    // publisher's admins do not, bound or not; a publisher's run covers only the
    // organizations its starter is an owner or admin of.
    let mut sealed = publishing(&signer, "publisher");
    let _ok = sealed.run_unproven(account("eve")).unwrap();
    if let Some(o) = sealed.state.orgs.records.get_mut("cust") {
        let _prev = o.members.insert("eve".into(), crate::types::OrgRole::Admin);
    }
    if let Some(o) = sealed.state.orgs.records.get_mut("pub") {
        let _prev = o.members.insert("bob".into(), crate::types::OrgRole::Admin);
    }
    let inst =
        |m: &SystemMachine, who: &str| m.state.may_upgrade(&m.state.apps.records["inst"], who);
    assert!(inst(&sealed, "cora") && inst(&sealed, "eve"));
    let _ok = sealed
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 0, "pam"))
        .unwrap();
    for (who, expected) in [
        ("cora", true),
        ("eve", true),
        ("pam", false),
        ("bob", false),
    ] {
        assert_eq!(inst(&sealed, who), expected, "{who}");
    }
    let _prev = sealed.state.apps.records.insert(
        "own".into(),
        serde_json::from_value(json!({
            "appId": "own", "name": "own", "group": 5, "bundle": "b1", "owner": "pam",
            "org": "pub", "grants": [{ "kind": "org" }], "replicas": [1], "createdAt": 0,
            "release": { "package": "p", "version": "1.0.0" }
        }))
        .unwrap(),
    );
    assert_eq!(sealed.state.published_run_apps("p", "bob"), ["own"]);
    let sealed_up = |who: &str| upgrade_to("inst", who, "b2", Some(("p", "1.1.0")));
    assert_eq!(
        sealed.run_unproven(sealed_up("bob")),
        Err(NOT_AN_UPGRADE_APPROVER.into())
    );
    let _ok = sealed.run_unproven(sealed_up("eve")).unwrap();
    assert_eq!(sealed.state.apps.records["inst"].bundle, "b2");
}

/// An instance created from a pinning release records its package and signer, and every
/// move it makes is judged at apply, the operator's too: never to another package, a raw
/// bundle, a package now signed by another key, or an older release.
#[test]
fn a_pinned_instance_moves_only_forward_on_its_package_and_signer() {
    use super::{Deployments, Rejection, LINEAGE_OLDER_RELEASE, OUTSIDE_LINEAGE};
    let mut m = deploying(Deployments::Open);
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        let _ok = m.run_unproven(install_pinned("alice", version)).unwrap();
    }
    let other = SystemCmd::InstallPackage {
        package: "q".into(),
        signer_id: "did:key:q".into(),
        release: serde_json::from_value(json!({
            "version": "1.0.0", "mpk": "q", "mpkSize": 1, "source": "upload",
            "services": { "": "b-q" }, "installedBy": OPERATOR, "installedAt": 5
        }))
        .unwrap(),
    };
    let _ok = m.run_unproven(other).unwrap();
    let _ok = m.run_unproven(raw_bundle("alice", "raw", 5)).unwrap();
    let mut create = instance("kv", "alice", "b-1.1.0", None);
    if let SystemCmd::CreateApp { app, .. } = &mut create {
        app.release = Some(PackageRef {
            package: "p".into(),
            version: "1.1.0".into(),
            service: None,
            compute: false,
        });
    }
    let _ok = m.run_unproven(create).unwrap();
    assert_eq!(
        m.state.apps.records["kv"].lineage,
        Some(crate::types::AppLineage {
            package: "p".into(),
            signer_id: "did:key:z".into(),
            floor: "1.1.0".into(),
        })
    );

    let refuse = |m: &mut SystemMachine, why: &str, cmd: SystemCmd, refused: Rejection| {
        assert_eq!(m.run_unproven(cmd).unwrap_err(), refused, "{why}");
        assert_eq!(m.state.apps.records["kv"].bundle, "b-1.1.0", "{why}");
    };
    let older = || upgrade_to("kv", "alice", "b-1.0.0", Some(("p", "1.0.0")));
    let other = || upgrade_to("kv", "alice", "b-q", Some(("q", "1.0.0")));
    refuse(&mut m, "an older release", older(), LINEAGE_OLDER_RELEASE);
    refuse(&mut m, "another package", other(), OUTSIDE_LINEAGE);
    let raw = upgrade_to("kv", "alice", "raw", None);
    refuse(&mut m, "a raw bundle", raw, OUTSIDE_LINEAGE);

    // Where the operator upgrades apps, it is held to the same lineage.
    let owners = m.state.governance.clone();
    *m.state.governance = Some(Governance {
        app_upgrades: Authority::Operator,
        ..m.state.governance()
    });
    let by_operator = |mut cmd: SystemCmd| {
        if let SystemCmd::UpgradeApp { by_operator, .. } = &mut cmd {
            *by_operator = true;
        }
        cmd
    };
    refuse(
        &mut m,
        "operator, older",
        by_operator(older()),
        LINEAGE_OLDER_RELEASE,
    );
    refuse(
        &mut m,
        "operator, another package",
        by_operator(other()),
        OUTSIDE_LINEAGE,
    );
    *m.state.governance = owners;

    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-1.1.0", Some(("p", "1.1.0"))))
        .unwrap();

    // The package's record signed by another key (its releases all gone and installed again).
    m.state.packages.records.get_mut("p").unwrap().signer_id = "did:key:other".into();
    assert_eq!(
        m.run_unproven(upgrade_to("kv", "alice", "b-1.2.0", Some(("p", "1.2.0"))))
            .unwrap_err(),
        OUTSIDE_LINEAGE
    );
    m.state.packages.records.get_mut("p").unwrap().signer_id = "did:key:z".into();
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-1.2.0", Some(("p", "1.2.0"))))
        .unwrap();
    assert_eq!(m.state.apps.records["kv"].bundle, "b-1.2.0");
    assert_eq!(
        m.state.apps.records["kv"].lineage.as_ref().unwrap().floor,
        "1.2.0"
    );
    // The floor is the instance's own: a record that names no release is judged by it.
    m.state.apps.records.get_mut("kv").unwrap().release = None;
    assert_eq!(
        m.run_unproven(upgrade_to("kv", "alice", "b-1.1.0", Some(("p", "1.1.0"))))
            .unwrap_err(),
        LINEAGE_OLDER_RELEASE
    );
}

/// An empty floor (a record written before floors) is no floor beyond the release the instance
/// runs: forward from it goes, back from it does not, and the next upgrade sets the floor.
#[test]
fn an_empty_floor_is_judged_by_the_release_alone() {
    use super::LINEAGE_OLDER_RELEASE;
    let mut m = deploying(super::Deployments::Open);
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        let _ok = m.run_unproven(install_pinned("alice", version)).unwrap();
    }
    let mut create = instance("kv", "alice", "b-1.1.0", None);
    if let SystemCmd::CreateApp { app, .. } = &mut create {
        app.release = Some(PackageRef {
            package: "p".into(),
            version: "1.1.0".into(),
            service: None,
            compute: false,
        });
    }
    let _ok = m.run_unproven(create).unwrap();
    m.state
        .apps
        .records
        .get_mut("kv")
        .unwrap()
        .lineage
        .as_mut()
        .unwrap()
        .floor = String::new();
    assert_eq!(
        m.run_unproven(upgrade_to("kv", "alice", "b-1.0.0", Some(("p", "1.0.0"))))
            .unwrap_err(),
        LINEAGE_OLDER_RELEASE
    );
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-1.2.0", Some(("p", "1.2.0"))))
        .unwrap();
    assert_eq!(
        m.state.apps.records["kv"].lineage.as_ref().unwrap().floor,
        "1.2.0"
    );
}

/// A floor is only ever set to a version that parses.
#[test]
fn a_floor_is_never_set_unparseable() {
    let mut lineage = crate::types::AppLineage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        floor: "1.1.0".into(),
    };
    lineage.raise_floor("nightly");
    assert_eq!(lineage.floor, "1.1.0");
    lineage.floor = "garbage".into();
    lineage.raise_floor("nightly");
    assert_eq!(lineage.floor, "garbage", "nothing better to set");
    lineage.raise_floor("1.2.0");
    assert_eq!(lineage.floor, "1.2.0");
}

/// A pinned instance of a release with only a compute component moves forward as any other.
#[test]
fn a_compute_only_pinned_instance_moves_forward() {
    let mut m = deploying(super::Deployments::Open);
    for version in ["1.0.0", "1.1.0"] {
        let mut cmd = install_pinned("alice", version);
        if let SystemCmd::InstallPackage { release, .. } = &mut cmd {
            release.services.clear();
            release.components = crate::types::Components::ComputeOnly;
            let _prev = release
                .compute
                .insert(String::new(), format!("c-{version}"));
        }
        let _ok = m.run_unproven(cmd).unwrap();
    }
    let mut create = instance("job", "alice", "c-1.0.0", None);
    if let SystemCmd::CreateApp { app, .. } = &mut create {
        app.components = crate::types::Components::ComputeOnly;
        app.compute_bundle = Some("c-1.0.0".into());
        app.release = Some(PackageRef {
            package: "p".into(),
            version: "1.0.0".into(),
            service: None,
            compute: false,
        });
    }
    let _ok = m.run_unproven(create).unwrap();
    assert!(m.state.apps.records["job"].lineage.is_some());
    let mut up = upgrade_to("job", "alice", "c-1.1.0", Some(("p", "1.1.0")));
    if let SystemCmd::UpgradeApp { compute_bundle, .. } = &mut up {
        *compute_bundle = Some("c-1.1.0".into());
    }
    let _ok = m.run_unproven(up).unwrap();
    assert_eq!(
        m.state.apps.records["job"].lineage.as_ref().unwrap().floor,
        "1.1.0"
    );
}

/// An upgrade of `app` to `bundle` of `release` taking a restore point, at 10.
fn upgrade_with_point(app: &str, bundle: &str, release: (&str, &str)) -> SystemCmd {
    let mut cmd = upgrade_to(app, "alice", bundle, Some(release));
    if let SystemCmd::UpgradeApp { restore_point, .. } = &mut cmd {
        *restore_point = Some(crate::types::TakenRestorePoint::default());
    }
    cmd
}

/// An undo goes back along the lineage, to an older release too, and keeps the pin; it
/// never goes back to another package, as undoing the upgrade that pinned it would.
#[test]
fn an_undo_keeps_a_pinned_instance_on_its_lineage() {
    use super::OUTSIDE_LINEAGE;
    let mut m = lineage_fixture();
    let _ok = m
        .run_unproven(upgrade_with_point("kv", "b-1.2.0", ("p", "1.2.0")))
        .unwrap();
    let pinned = m.state.apps.records["kv"].lineage.clone();
    assert!(pinned.is_some());
    let _ok = m.run_unproven(undo("kv")).unwrap();
    let kv = &m.state.apps.records["kv"];
    assert_eq!(kv.release.as_ref().unwrap().version, "1.1.0");
    assert_eq!(kv.lineage, pinned, "an undo keeps the pin");

    let _ok = m
        .run_unproven(upgrade_with_point("plain", "b-1.1.0", ("p", "1.1.0")))
        .unwrap();
    assert!(
        m.state.apps.records["plain"].lineage.is_some(),
        "pinned by the upgrade"
    );
    assert_eq!(m.run_unproven(undo("plain")).unwrap_err(), OUTSIDE_LINEAGE);
    assert_eq!(
        m.state.apps.records["plain"].bundle, "b-1.1.0",
        "nothing moved"
    );
}

/// The operator restores a pinned instance only from a backup a release of its lineage ships,
/// never one older than its floor; the pin stays.
#[test]
fn a_restore_keeps_a_pinned_instance_on_its_lineage() {
    use super::{LINEAGE_OLDER_RELEASE, OUTSIDE_LINEAGE};
    let mut m = lineage_fixture();
    register(&mut m, 1, "replica");
    let _ok = m
        .run_unproven(upgrade_with_point("kv", "b-1.2.0", ("p", "1.2.0")))
        .unwrap();
    let pinned = m.state.apps.records["kv"].lineage.clone();
    for (why, bundle, refused) in [
        ("another package", "b-q", OUTSIDE_LINEAGE),
        ("an older release", "b-1.1.0", LINEAGE_OLDER_RELEASE),
    ] {
        assert_eq!(
            m.run_unproven(restore_kv(bundle)).unwrap_err(),
            refused,
            "{why}"
        );
        assert_eq!(
            m.state.apps.records["kv"].bundle, "b-1.2.0",
            "{why}: nothing moved"
        );
    }
    let _ok = m.run_unproven(restore_kv("b-1.2.0")).unwrap();
    assert_eq!(m.state.apps.records["kv"].lineage, pinned);
}

/// The operator's restore of `kv` onto `bundle`, unproven.
fn restore_kv(bundle: &str) -> SystemCmd {
    SystemCmd::RestoreApp {
        left: None,
        use_backup_secrets: false,
        app_id: "kv".into(),
        replicas: vec![1],
        bundle: bundle.into(),
        compute_bundle: None,
        source: crate::types::RestoreSource {
            name: "kv.snap".into(),
            sha256: "ab".into(),
            index: 7,
        },
        proof: Value::Null,
    }
}

/// A pinned instance's floor is its own: uninstalling the newest release that ships its bundle
/// opens no gap below it, for a restore as for an upgrade.
#[test]
fn uninstalling_a_release_lowers_no_floor() {
    use super::LINEAGE_OLDER_RELEASE;
    let mut m = lineage_fixture();
    register(&mut m, 1, "replica");
    for (version, bundle) in [("1.2.5", "b-1.2.5"), ("1.3.0", "b-1.2.0")] {
        let mut cmd = install_pinned("alice", version);
        if let SystemCmd::InstallPackage { release, .. } = &mut cmd {
            let _prev = release.services.insert(String::new(), bundle.into());
        }
        let _ok = m.run_unproven(cmd).unwrap();
    }
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-1.2.0", Some(("p", "1.3.0"))))
        .unwrap();
    // As a restore onto another bundle leaves it.
    m.state.apps.records.get_mut("kv").unwrap().release = None;
    let _ok = m
        .run_unproven(SystemCmd::UninstallPackage {
            package: "p".into(),
            version: Some("1.3.0".into()),
            actor: "alice".into(),
        })
        .unwrap();
    assert_eq!(
        m.run_unproven(restore_kv("b-1.2.5")).unwrap_err(),
        LINEAGE_OLDER_RELEASE
    );
    assert_eq!(
        m.run_unproven(upgrade_to("kv", "alice", "b-1.2.5", Some(("p", "1.2.5"))))
            .unwrap_err(),
        LINEAGE_OLDER_RELEASE
    );
}

/// A pinned instance with only a compute component is restored onto newer code as any other.
#[test]
fn a_compute_only_pinned_instance_is_restored_forward() {
    let mut m = deploying(super::Deployments::Open);
    register(&mut m, 1, "replica");
    for version in ["1.0.0", "1.1.0"] {
        let mut cmd = install_pinned("alice", version);
        if let SystemCmd::InstallPackage { release, .. } = &mut cmd {
            release.services.clear();
            release.components = crate::types::Components::ComputeOnly;
            let _prev = release
                .compute
                .insert(String::new(), format!("c-{version}"));
        }
        let _ok = m.run_unproven(cmd).unwrap();
    }
    let mut create = instance("job", "alice", "c-1.0.0", None);
    if let SystemCmd::CreateApp { app, .. } = &mut create {
        app.components = crate::types::Components::ComputeOnly;
        app.compute_bundle = Some("c-1.0.0".into());
        app.release = Some(PackageRef {
            package: "p".into(),
            version: "1.0.0".into(),
            service: None,
            compute: false,
        });
    }
    let _ok = m.run_unproven(create).unwrap();
    m.state.apps.records.get_mut("job").unwrap().release = None;
    let _ok = m
        .run_unproven(SystemCmd::RestoreApp {
            left: None,
            use_backup_secrets: false,
            app_id: "job".into(),
            replicas: vec![1],
            bundle: "c-1.1.0".into(),
            compute_bundle: Some("c-1.1.0".into()),
            source: crate::types::RestoreSource {
                name: "job.snap".into(),
                sha256: "ab".into(),
                index: 7,
            },
            proof: Value::Null,
        })
        .unwrap();
    assert_eq!(
        m.state.apps.records["job"].lineage.as_ref().unwrap().floor,
        "1.1.0"
    );
}

/// `proven_cluster` with `app` pinned to `p` at 1.1.0 (`b1`, compute `c1`); 1.0.0 ships `b0`.
fn pinned_proven() -> SystemMachine {
    let (mut m, ..) = proven_cluster();
    let signer = "did:key:z".to_owned();
    let _prev = m.state.packages.records.insert(
        "p".into(),
        serde_json::from_value(json!({ "name": "p", "signerId": signer, "owner": "alice",
            "versions": {
                "1.0.0": { "version": "1.0.0", "mpk": "a", "mpkSize": 1, "source": "upload",
                    "services": { "": "b0" }, "installedBy": "alice", "installedAt": 0,
                    "lineage": "pinned" },
                "1.0.5": { "version": "1.0.5", "mpk": "c", "mpkSize": 1, "source": "upload",
                    "services": { "": "b1" }, "compute": { "": "c0" }, "installedBy": "alice",
                    "installedAt": 0, "lineage": "pinned" },
                "1.0.6": { "version": "1.0.6", "mpk": "d", "mpkSize": 1, "source": "upload",
                    "services": { "": "b1" }, "installedBy": "alice", "installedAt": 0,
                    "lineage": "pinned" },
                "1.1.0": { "version": "1.1.0", "mpk": "b", "mpkSize": 1, "source": "upload",
                    "services": { "": "b1" }, "compute": { "": "c1" }, "installedBy": "alice",
                    "installedAt": 0, "lineage": "pinned" } } }))
        .unwrap(),
    );
    for hash in ["b0", "b1", "c0", "c1", "c9"] {
        let _prev = m.state.packages.bundles.insert(
            hash.into(),
            serde_json::from_value(json!({ "hash": hash, "size": 1, "uploadedBy": "alice" }))
                .unwrap(),
        );
    }
    let app = m.state.apps.records.get_mut("app").unwrap();
    app.bundle = "b1".into();
    app.compute_bundle = Some("c1".into());
    app.release = Some(PackageRef {
        package: "p".into(),
        version: "1.1.0".into(),
        service: None,
        compute: false,
    });
    app.lineage = Some(crate::types::AppLineage {
        package: "p".into(),
        signer_id: signer,
        floor: "1.1.0".into(),
    });
    m
}

/// The operator's restore of `app` onto `bundle` and `compute`, signed over `args`.
fn signed_restore(bundle: &str, compute: Option<&str>, args: &Value) -> SystemCmd {
    SystemCmd::RestoreApp {
        left: None,
        use_backup_secrets: false,
        app_id: "app".into(),
        replicas: vec![2, 1, 3],
        bundle: bundle.into(),
        compute_bundle: compute.map(str::to_owned),
        source: crate::types::RestoreSource {
            name: "7.2.x.snap".into(),
            sha256: "ab".into(),
            index: 7,
        },
        proof: signed("app", "__restore_app", args),
    }
}

/// A pinned store is not rolled back: a restore to older code is refused though the operator
/// signed it.
#[test]
fn an_older_restore_of_a_pinned_instance_is_refused_though_signed() {
    let mut m = pinned_proven();
    let args = json!({ "backup": "7.2.x.snap", "sha256": "ab", "bundle": "b0",
        "computeBundle": null });
    let refused = m.run(signed_restore("b0", None, &args)).unwrap_err();
    assert_eq!(refused, super::LINEAGE_OLDER_RELEASE);
    assert_eq!(m.state.apps.records["app"].bundle, "b1");
}

/// A restore's age is judged on the release that ships its exact code, compute part included:
/// older compute under the same app bundle, or no compute at all, is older code.
#[test]
fn an_older_compute_part_is_older_code() {
    let mut m = pinned_proven();
    for (why, compute) in [("older compute", Some("c0")), ("no compute", None)] {
        let args = json!({ "backup": "7.2.x.snap", "sha256": "ab", "bundle": "b1",
            "computeBundle": compute });
        assert_eq!(
            m.run(signed_restore("b1", compute, &args)).unwrap_err(),
            super::LINEAGE_OLDER_RELEASE,
            "{why}"
        );
        assert_eq!(
            m.state.apps.records["app"].compute_bundle.as_deref(),
            Some("c1"),
            "{why}"
        );
    }
}

/// Code two releases ship is as new as the newer one: restoring it is not older, and the floor
/// rises to that release.
#[test]
fn code_two_releases_ship_is_judged_at_the_newer() {
    let mut m = pinned_proven();
    let mut later = m.state.packages.records["p"].versions["1.0.5"].clone();
    later.version = "1.3.0".into();
    let _prev = m
        .state
        .packages
        .records
        .get_mut("p")
        .unwrap()
        .versions
        .insert("1.3.0".into(), later);
    let args = json!({ "backup": "7.2.x.snap", "sha256": "ab", "bundle": "b1",
        "computeBundle": "c0" });
    let _ok = m.run(signed_restore("b1", Some("c0"), &args)).unwrap();
    assert_eq!(
        m.state.apps.records["app"].lineage.as_ref().unwrap().floor,
        "1.3.0"
    );
}

/// The operator's signature on a pinned instance's restore names the bundle and compute part
/// it runs, and both must ship in one release of the lineage.
#[test]
fn a_pinned_instances_restore_is_signed_over_what_it_runs() {
    let mut m = pinned_proven();
    let backup = json!({ "backup": "7.2.x.snap", "sha256": "ab" });
    assert!(
        m.run(signed_restore("b1", Some("c1"), &backup)).is_err(),
        "a signature over the backup alone"
    );
    let other = json!({ "backup": "7.2.x.snap", "sha256": "ab", "bundle": "b1",
        "computeBundle": "c9" });
    assert!(
        m.run(signed_restore("b1", Some("c1"), &other)).is_err(),
        "a signature over another compute part"
    );
    let app = m.state.apps.records["app"].clone();
    assert_eq!(
        m.state.ships_on_lineage(&app, "b1", Some("c9")),
        Err(super::OUTSIDE_LINEAGE),
        "a compute part no lineage release ships with the bundle"
    );
    let args = json!({ "backup": "7.2.x.snap", "sha256": "ab", "bundle": "b1",
        "computeBundle": "c1" });
    let _ok = m.run(signed_restore("b1", Some("c1"), &args)).unwrap();
}

/// [`lineage_fixture`] with `p@2.0.0`, `3.0.0` and `4.0.0` installed after `kv` was created,
/// `kv` upgraded to 2.0.0 and then 3.0.0 (taking restore points at 10 and 11), and a replica.
fn late_releases() -> SystemMachine {
    let mut m = lineage_fixture();
    for version in ["2.0.0", "3.0.0", "4.0.0"] {
        let mut cmd = install_pinned("alice", version);
        if let SystemCmd::InstallPackage { release, .. } = &mut cmd {
            release.installed_at = 50;
        }
        let _ok = m.run_unproven(cmd).unwrap();
    }
    register(&mut m, 1, "replica");
    for (version, at) in [("2.0.0", 10), ("3.0.0", 11)] {
        let mut up = upgrade_with_point("kv", &format!("b-{version}"), ("p", version));
        if let SystemCmd::UpgradeApp { at: when, .. } = &mut up {
            *when = at;
        }
        let _ok = m.run_unproven(up).unwrap();
    }
    m
}

/// A pinned instance the operator restored onto newer code moves on from there.
#[test]
fn a_restored_pinned_instance_still_moves_forward() {
    let mut m = late_releases();
    let _ok = m.run_unproven(restore_kv("b-4.0.0")).unwrap();
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-4.0.0", Some(("p", "4.0.0"))))
        .unwrap();
}

/// An imported pinned instance keeps its pin, or takes it again from its release in the
/// slice where the record lost it, only where its package here is held by the same signer;
/// where it is held by another, or by none, the import is refused.
#[test]
fn an_import_keeps_a_pinned_instance_on_its_lineage() {
    use super::{BackupHolder, ImportedApp, OUTSIDE_LINEAGE};
    let old = lineage_fixture();
    let holder = BackupHolder::Org("org".into());
    let slice = old.state.holder_slice(&holder);
    let pinned = old.state.apps.records["kv"].lineage.clone();
    assert!(pinned.is_some() && slice.apps.contains_key("kv"));
    let fresh = |theirs: Option<&str>| {
        let mut m = SystemMachine::default();
        let _ok = m.run_unproven(genesis(Governance::default())).unwrap();
        register(&mut m, 1, "replica");
        if let Some(signer) = theirs {
            let mut p = old.state.packages.records["p"].clone();
            p.signer_id = signer.into();
            let _prev = m.state.packages.records.insert("p".into(), p);
        }
        m
    };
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
    let mut stripped = slice.clone();
    stripped.apps.get_mut("kv").unwrap().lineage = None;
    let mut unshipped = slice.clone();
    let _gone = unshipped.packages.remove("p");
    // A record naming no release, its floor stale or missing, takes the floor of the release
    // its bundle ships in: nothing older than that is reachable after the import.
    for floor in ["1.0.0", ""] {
        let mut stale = slice.clone();
        let kv = stale.apps.get_mut("kv").unwrap();
        kv.release = None;
        kv.lineage.as_mut().unwrap().floor = floor.into();
        let mut m = fresh(None);
        let _ok = m.run_unproven(import(&stale)).unwrap();
        assert_eq!(
            m.state.apps.records["kv"].lineage, pinned,
            "floor {floor:?}"
        );
        m.state.apps.records.get_mut("kv").unwrap().restore = None;
        let _prev = m.state.packages.bundles.insert(
            "b-1.0.0".into(),
            old.state.packages.bundles["b-1.0.0"].clone(),
        );
        assert_eq!(
            m.run_unproven(upgrade_to("kv", "alice", "b-1.0.0", Some(("p", "1.0.0"))))
                .unwrap_err(),
            super::LINEAGE_OLDER_RELEASE,
            "floor {floor:?}"
        );
    }
    // A floor behind the release the record names is raised to it.
    let mut behind = slice.clone();
    behind
        .apps
        .get_mut("kv")
        .unwrap()
        .lineage
        .as_mut()
        .unwrap()
        .floor = "1.0.0".into();
    let mut m = fresh(None);
    let _ok = m.run_unproven(import(&behind)).unwrap();
    assert_eq!(
        m.state.apps.records["kv"].lineage, pinned,
        "floor raised to 1.1.0"
    );
    for (why, slice) in [("kept", &slice), ("stripped", &stripped)] {
        let mut m = fresh(None);
        let _ok = m.run_unproven(import(slice)).unwrap();
        assert_eq!(m.state.apps.records["kv"].lineage, pinned, "{why}");
        let mut m = fresh(Some("did:key:z"));
        let _ok = m.run_unproven(import(slice)).unwrap();
        assert_eq!(
            m.state.apps.records["kv"].lineage, pinned,
            "{why}, same signer here"
        );
        let mut m = fresh(Some("did:key:other"));
        assert_eq!(
            m.run_unproven(import(slice)).unwrap_err(),
            OUTSIDE_LINEAGE,
            "{why}, another signer here"
        );
        assert!(!m.state.apps.records.contains_key("kv"));
        let mut m = fresh(Some("did:key:new"));
        m.state
            .packages
            .records
            .get_mut("p")
            .unwrap()
            .previous_signers = vec!["did:key:z".into()];
        let _ok = m.run_unproven(import(slice)).unwrap();
        let moved = m.state.apps.records["kv"].lineage.clone().unwrap();
        assert_eq!(
            (moved.package, moved.signer_id),
            ("p".into(), "did:key:new".into()),
            "{why}, the package was handed over here: the pin follows"
        );
    }
    let mut m = fresh(None);
    assert_eq!(
        m.run_unproven(import(&unshipped)).unwrap_err(),
        OUTSIDE_LINEAGE,
        "the package nowhere"
    );
    // The slice's release declares nothing, but this cluster holds it as pinning: pinned.
    let mut unflagged = stripped.clone();
    for v in unflagged
        .packages
        .get_mut("p")
        .unwrap()
        .versions
        .values_mut()
    {
        v.lineage = calimero_bundle::Lineage::Free;
    }
    let mut m = fresh(Some("did:key:z"));
    let _ok = m.run_unproven(import(&unflagged)).unwrap();
    assert_eq!(
        m.state.apps.records["kv"].lineage, pinned,
        "pinned as this cluster holds it"
    );
    // Held here as pinning under another signer: refused, nothing written.
    let mut m = fresh(Some("did:key:other"));
    let bundles = serde_json::to_value(&m.state.packages.bundles).unwrap();
    assert!(m.run_unproven(import(&unflagged)).is_err());
    assert_eq!(
        serde_json::to_value(&m.state.packages.bundles).unwrap(),
        bundles,
        "no bundle record written"
    );
    assert!(!m.state.apps.records.contains_key("kv"));
    // A floor that does not parse takes the release the record runs, and moves on from there.
    let mut garbled = slice.clone();
    garbled
        .apps
        .get_mut("kv")
        .unwrap()
        .lineage
        .as_mut()
        .unwrap()
        .floor = "nightly".into();
    let mut m = fresh(None);
    let _ok = m.run_unproven(import(&garbled)).unwrap();
    assert_eq!(
        m.state.apps.records["kv"].lineage, pinned,
        "floor normalized to 1.1.0"
    );
    m.state.apps.records.get_mut("kv").unwrap().restore = None;
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-1.1.0", Some(("p", "1.1.0"))))
        .unwrap();
    // A record that names no release is floored at the newest lineage release shipping its
    // code; one whose code no lineage release ships is refused.
    let mut low = slice.clone();
    let kv = low.apps.get_mut("kv").unwrap();
    kv.release = None;
    kv.lineage.as_mut().unwrap().floor = "1.0.0".into();
    let mut m = fresh(None);
    let _ok = m.run_unproven(import(&low)).unwrap();
    assert_eq!(
        m.state.apps.records["kv"].lineage, pinned,
        "floored at the shipping release"
    );
    let mut unshipped_code = low.clone();
    unshipped_code.apps.get_mut("kv").unwrap().compute_bundle = Some("c-none".into());
    let mut m = fresh(None);
    let _prev = m.state.packages.bundles.insert(
        "b-1.1.0".into(),
        old.state.packages.bundles["b-1.1.0"].clone(),
    );
    assert!(
        m.run_unproven(import(&unshipped_code)).is_err(),
        "no lineage release ships it"
    );
    assert!(!m.state.apps.records.contains_key("kv"));
    // Neither the floor nor the release it runs parses: refused.
    let mut hopeless = garbled.clone();
    let mut nightly = hopeless.packages["p"].versions["1.1.0"].clone();
    nightly.version = "nightly".into();
    let _prev = hopeless
        .packages
        .get_mut("p")
        .unwrap()
        .versions
        .insert("nightly".into(), nightly);
    hopeless
        .apps
        .get_mut("kv")
        .unwrap()
        .release
        .as_mut()
        .unwrap()
        .version = "nightly".into();
    let mut m = fresh(None);
    let bundles = serde_json::to_value(&m.state.packages.bundles).unwrap();
    assert!(m.run_unproven(import(&hopeless)).is_err());
    assert_eq!(
        serde_json::to_value(&m.state.packages.bundles).unwrap(),
        bundles
    );
    // A kept lineage of another package than the release it runs is refused.
    let mut crossed = slice.clone();
    crossed
        .apps
        .get_mut("kv")
        .unwrap()
        .lineage
        .as_mut()
        .unwrap()
        .package = "q".into();
    let mut m = fresh(None);
    assert_eq!(
        m.run_unproven(import(&crossed)).unwrap_err(),
        OUTSIDE_LINEAGE,
        "a lineage of another package"
    );
    // A record that names no release, created before its package's releases were installed,
    // still moves forward once imported.
    let mut bare = slice.clone();
    let kv = bare.apps.get_mut("kv").unwrap();
    kv.release = None;
    kv.created_at = 1;
    let mut m = fresh(None);
    let _ok = m.run_unproven(import(&bare)).unwrap();
    assert_eq!(
        m.state.apps.records["kv"].release, None,
        "governance as imported"
    );
    m.state.apps.records.get_mut("kv").unwrap().restore = None;
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-1.1.0", Some(("p", "1.1.0"))))
        .unwrap();
}

/// A run's upgrade is held to the lineage as any other: the rule is the instance's.
#[test]
fn a_runs_upgrade_keeps_a_pinned_instance_on_its_lineage() {
    let mut m = lineage_fixture();
    let mut in_run = upgrade_to("kv", "alice", "b-q", Some(("q", "1.0.0")));
    if let SystemCmd::UpgradeApp { run, .. } = &mut in_run {
        *run = Some("r1".into());
    }
    assert_eq!(m.run_unproven(in_run).unwrap_err(), super::OUTSIDE_LINEAGE);
    assert_eq!(m.state.apps.records["kv"].bundle, "b-1.1.0");
}

/// A move to another organization keeps the pin.
#[test]
fn a_moved_instance_keeps_its_pin() {
    let (mut m, mut alice, _bob) = moving();
    let pin = Some(crate::types::AppLineage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        floor: "1.0.0".into(),
    });
    m.state.apps.records.get_mut("oa").unwrap().lineage = pin.clone();
    let args = super::move_app_args("new", true);
    let _ok = m
        .run(move_app(
            "oa",
            "new",
            "alice",
            true,
            consent(&mut alice, "oa", "__move", &args),
        ))
        .unwrap();
    assert_eq!(m.state.apps.records["oa"].lineage, pin);
}

/// An instance of a release that pins nothing records no lineage and moves as before.
#[test]
fn an_unpinned_instance_records_no_lineage() {
    let mut m = deploying(super::Deployments::Open);
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.1.0", 5)).unwrap();
    let mut create = instance("kv", "alice", "b-1.1.0", None);
    if let SystemCmd::CreateApp { app, .. } = &mut create {
        app.release = Some(PackageRef {
            package: "p".into(),
            version: "1.1.0".into(),
            service: None,
            compute: false,
        });
    }
    let _ok = m.run_unproven(create).unwrap();
    assert_eq!(m.state.apps.records["kv"].lineage, None);
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-1.0.0", Some(("p", "1.0.0"))))
        .unwrap();
}

fn delegate(source: &str, target: &str, methods: Option<&[&str]>, consent: Value) -> SystemCmd {
    SystemCmd::SetDelegation {
        account: "alice".into(),
        source: source.into(),
        target: target.into(),
        methods: methods.map(|m| m.iter().map(|x| (*x).to_owned()).collect()),
        consent,
    }
}

/// A person lets an app call another as them with their passkey over exactly the target and
/// methods; only apps they reach; a method list that is not one is refused; taking it back
/// needs no consent; deleting either app drops the grant.
#[test]
fn a_person_lets_an_app_act_as_them_with_their_passkey_and_takes_it_back() {
    let (mut m, mut alice, _bob) = moving();
    let app = |id: &str, owner: &str, access: Value| -> crate::types::AppRecord {
        serde_json::from_value(json!({
            "appId": id, "name": id, "group": 7, "bundle": "b1", "owner": owner,
            "org": "org", "grants": access, "replicas": [1, 2, 3], "createdAt": 0
        }))
        .unwrap()
    };
    let open = json!([{ "kind": "org" }]);
    let _prev = m
        .state
        .apps
        .records
        .insert("plugin".into(), app("plugin", "alice", open.clone()));
    let _prev = m
        .state
        .apps
        .records
        .insert("cal".into(), app("cal", "alice", open));
    let _prev = m.state.apps.records.insert(
        "closed".into(),
        app("closed", "bob", json!([{ "kind": "team", "team": "pt" }])),
    );
    let methods = ["get", "set"];
    let owned: Vec<String> = methods.iter().map(|x| (*x).to_owned()).collect();

    needs_consent(
        &mut m,
        &mut alice,
        ("plugin", "__delegate"),
        &super::delegation_args("cal", &owned),
        &super::delegation_args("cal", &["get".to_owned()]),
        |c| delegate("plugin", "cal", Some(&methods), c),
    );
    assert!(m.state.delegates("alice", "plugin", "cal", "set"));
    assert!(!m.state.delegates("alice", "plugin", "cal", "remove"));
    assert!(!m.state.delegates("bob", "plugin", "cal", "get"));

    // An app she does not reach, and a list that is not one of methods.
    let args = super::delegation_args("closed", &owned);
    let c = consent(&mut alice, "plugin", "__delegate", &args);
    assert!(m
        .run(delegate("plugin", "closed", Some(&methods), c))
        .is_err());
    let bad = ["__secret_set"];
    let args = super::delegation_args("cal", &["__secret_set".to_owned()]);
    let c = consent(&mut alice, "plugin", "__delegate", &args);
    assert!(m.run(delegate("plugin", "cal", Some(&bad), c)).is_err());

    // Taken back without a passkey.
    m.run(delegate("plugin", "cal", None, Value::Null)).unwrap();
    assert!(!m.state.delegates("alice", "plugin", "cal", "get"));
    assert!(m.state.apps.delegations.is_empty());

    // Granted again, then the target goes: so does the grant.
    let c = consent(
        &mut alice,
        "plugin",
        "__delegate",
        &super::delegation_args("cal", &owned),
    );
    m.run(delegate("plugin", "cal", Some(&methods), c)).unwrap();
    m.state.remove_app("cal");
    assert!(m.state.apps.delegations.is_empty());
}

fn link_app(name: &str, target: Option<&str>, consent: Value) -> SystemCmd {
    SystemCmd::LinkApp {
        app_id: "oa".into(),
        name: name.into(),
        target: target.map(Into::into),
        actor: "alice".into(),
        consent,
    }
}

/// An attach carries its manager's passkey consent over the name and the app, joins only
/// another app of the same organization, never replaces a unit member, and goes with the
/// attached app when that is deleted.
#[test]
fn an_app_is_attached_with_its_managers_consent_and_detached_with_it() {
    let (mut m, mut alice, _bob) = moving();
    let app = |id: &str, org: &str| -> crate::types::AppRecord {
        serde_json::from_value(json!({
            "appId": id, "name": id, "group": 6, "bundle": "b1", "owner": "alice",
            "org": org, "grants": [{ "kind": "org" }], "replicas": [1, 2, 3], "createdAt": 0
        }))
        .unwrap()
    };
    let _prev = m.state.apps.records.insert("ob".into(), app("ob", "org"));
    let _prev = m.state.apps.records.insert("nc".into(), app("nc", "new"));
    let _prev = m
        .state
        .apps
        .records
        .get_mut("oa")
        .unwrap()
        .links
        .insert("kv".into(), "ob".into());

    needs_consent(
        &mut m,
        &mut alice,
        ("oa", "__link"),
        &super::link_app_args("calendar", Some("ob")),
        &super::link_app_args("calendar", Some("nc")),
        |c| link_app("calendar", Some("ob"), c),
    );
    assert_eq!(m.state.apps.records["oa"].attached["calendar"], "ob");

    let args = super::link_app_args("calendar", Some("nc"));
    let c = consent(&mut alice, "oa", "__link", &args);
    assert!(
        m.run(link_app("calendar", Some("nc"), c)).is_err(),
        "another org"
    );
    let args = super::link_app_args("kv", Some("ob"));
    let c = consent(&mut alice, "oa", "__link", &args);
    assert!(
        m.run(link_app("kv", Some("ob"), c)).is_err(),
        "a unit member"
    );
    let args = super::link_app_args("Bad Name", Some("ob"));
    let c = consent(&mut alice, "oa", "__link", &args);
    assert!(
        m.run(link_app("Bad Name", Some("ob"), c)).is_err(),
        "a name"
    );

    let args = super::link_app_args("calendar", None);
    let c = consent(&mut alice, "oa", "__link", &args);
    m.run(link_app("calendar", None, c)).unwrap();
    assert!(m.state.apps.records["oa"].attached.is_empty());

    let args = super::link_app_args("calendar", Some("ob"));
    let c = consent(&mut alice, "oa", "__link", &args);
    m.run(link_app("calendar", Some("ob"), c)).unwrap();
    m.state.remove_app("ob");
    assert!(
        m.state.apps.records["oa"].attached.is_empty(),
        "gone with the app"
    );
    assert_eq!(
        m.state.apps.records["oa"].links["kv"], "ob",
        "a member's link stays"
    );
}

fn set_embed_sites(app: &str, actor: &str, sites: &[String], consent: Value) -> SystemCmd {
    SystemCmd::SetEmbedSites {
        app_id: app.into(),
        sites: sites.to_vec(),
        actor: actor.into(),
        consent,
    }
}

/// The websites that may frame an instance's marked pages are named by its owner or an admin
/// of its organization, with their passkey over the whole list, and by nobody else; a list the
/// API refuses (too long, not an origin, `*` alone, a port, `http`, one twice) is refused at
/// apply too, and an emptied list leaves the record as one from before
/// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
#[test]
fn an_instances_embed_sites_are_named_by_its_managers_with_their_consent() {
    let (mut m, mut alice, mut bob) = moving();
    let sites = vec![
        "https://shop.example.com".to_owned(),
        "https://*.example.org".to_owned(),
    ];
    // alice is an admin of `oa`'s organization; bob owns it.
    needs_consent(
        &mut m,
        &mut alice,
        ("oa", "__set_embed_sites"),
        &crate::system::embed_sites_args(&sites),
        &crate::system::embed_sites_args(&sites[..1]),
        |c| set_embed_sites("oa", "alice", &sites, c),
    );
    assert_eq!(m.state.apps.records["oa"].embed_sites, sites);
    let c = consent(
        &mut bob,
        "oa",
        "__set_embed_sites",
        &crate::system::embed_sites_args(&[]),
    );
    m.run(set_embed_sites("oa", "bob", &[], c)).unwrap();
    let record = serde_json::to_value(&m.state.apps.records["oa"]).unwrap();
    assert!(record.get("embedSites").is_none(), "{record}");

    // bob manages no instance of `new`, which he is not a member of.
    let _prev = m.state.apps.records.insert(
        "nc".into(),
        serde_json::from_value(json!({
            "appId": "nc", "name": "nc", "group": 6, "bundle": "b1", "owner": "alice",
            "org": "new", "grants": [{ "kind": "org" }], "replicas": [1, 2, 3], "createdAt": 0
        }))
        .unwrap(),
    );
    let c = consent(
        &mut bob,
        "nc",
        "__set_embed_sites",
        &crate::system::embed_sites_args(&sites),
    );
    assert!(m.run(set_embed_sites("nc", "bob", &sites, c)).is_err());
    assert!(m.state.apps.records["nc"].embed_sites.is_empty());

    let too_many: Vec<String> = (0..=crate::system::MAX_EMBED_SITES)
        .map(|i| format!("https://s{i}.example.com"))
        .collect();
    let refused = [
        (too_many.clone(), "TOO_MANY_EMBED_SITES"),
        (vec!["*".to_owned()], "BAD_EMBED_SITE"),
        (vec!["https://*".to_owned()], "BAD_EMBED_SITE"),
        (vec!["http://shop.example.com".to_owned()], "BAD_EMBED_SITE"),
        (
            vec!["https://shop.example.com:8443".to_owned()],
            "BAD_EMBED_SITE",
        ),
        (
            vec!["https://shop.example.com/page".to_owned()],
            "BAD_EMBED_SITE",
        ),
        (vec![sites[0].clone(), sites[0].clone()], "BAD_EMBED_SITE"),
    ];
    for (list, code) in refused {
        let why = crate::system::embed_sites_refusal(&list).map(|r| r.code());
        assert_eq!(why, Some(code), "{list:?}");
        let c = consent(
            &mut alice,
            "oa",
            "__set_embed_sites",
            &crate::system::embed_sites_args(&list),
        );
        assert!(
            m.run(set_embed_sites("oa", "alice", &list, c)).is_err(),
            "{list:?}"
        );
    }
    assert!(m.state.apps.records["oa"].embed_sites.is_empty());
    let most = &too_many[..crate::system::MAX_EMBED_SITES];
    assert_eq!(crate::system::embed_sites_refusal(most), None);
}

/// A member an upgrade adds joins its instance in the entry that creates it: same org and owner,
/// a reference's name no link or attachment holds, no deeper than a unit nests.
#[test]
fn a_member_an_upgrade_adds_joins_its_instance_in_the_entry_that_creates_it() {
    let mut m = deploying(super::Deployments::Open);
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    for (id, owner) in [
        ("ws", "alice"),
        ("pad", "alice"),
        ("bobs", "bob"),
        ("away", "alice"),
    ] {
        let _ok = m
            .run_unproven(instance(id, owner, "b-1.0.0", None))
            .unwrap();
    }
    "acme".clone_into(&mut m.state.apps.records.get_mut("away").unwrap().org);
    let _prev = m
        .state
        .apps
        .records
        .get_mut("ws")
        .unwrap()
        .attached
        .insert("calendar".into(), "pad".into());
    let joining = |id: &str, owner: &str, to: &str, name: &str| {
        let mut cmd = instance(id, owner, "b-1.0.0", None);
        if let SystemCmd::CreateApp { join, .. } = &mut cmd {
            *join = Some(UnitJoin {
                app: to.into(),
                name: name.into(),
            });
        }
        cmd
    };

    let _ok = m
        .run_unproven(joining("docs", "alice", "ws", "docs"))
        .unwrap();
    assert_eq!(m.state.apps.records["ws"].links["docs"], "docs");
    assert_eq!(m.state.unit_parent("docs"), Some("ws"));

    let refused = [
        ("d1", "ws", "docs", JOIN_NAME_TAKEN),
        ("d2", "ws", "calendar", JOIN_NAME_TAKEN),
        ("d3", "ws", "Bad Name", NOT_A_REFERENCE_NAME),
        ("d4", "gone", "docs", crate::system::NO_SUCH_APP),
        ("d5", "bobs", "docs", JOIN_OTHER_OWNER),
        ("d6", "away", "docs", JOIN_OTHER_OWNER),
    ];
    for (id, to, name, why) in refused {
        let e = m.run_unproven(joining(id, "alice", to, name)).unwrap_err();
        assert_eq!(e, why, "{id}");
    }
    for id in ["d1", "d2", "d3", "d4", "d5", "d6"] {
        assert!(!m.state.apps.records.contains_key(id), "{id} was created");
    }
    assert_eq!(m.state.apps.records["ws"].links.len(), 1);

    // Each joins the one before it, down to the deepest a unit nests.
    let mut parent = "docs".to_owned();
    for depth in 2..=MAX_UNIT_DEPTH {
        let id = format!("n{depth}");
        let _ok = m
            .run_unproven(joining(&id, "alice", &parent, "inner"))
            .unwrap();
        parent = id;
    }
    let e = m
        .run_unproven(joining("deeper", "alice", &parent, "inner"))
        .unwrap_err();
    assert_eq!(e, JOIN_TOO_DEEP);
}

/// From `unitJoin` on, a member its instance's release does not use is deleted alone with its
/// link; one the release uses, or any below `unitJoin`, goes only with its instance.
#[test]
fn a_spare_member_is_deleted_alone_with_its_link() {
    let mut m = deploying(super::Deployments::Open);
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = m
        .run_unproven(instance("ws", "alice", "b-1.0.0", None))
        .unwrap();
    for name in ["docs", "kv", "notes"] {
        let mut cmd = instance(name, "alice", "b-1.0.0", None);
        if let SystemCmd::CreateApp { join, .. } = &mut cmd {
            *join = Some(UnitJoin {
                app: "ws".into(),
                name: name.into(),
            });
        }
        let _ok = m.run_unproven(cmd).unwrap();
    }
    let used: super::ReleaseUse =
        serde_json::from_value(json!({ "package": "p", "range": "^1" })).unwrap();
    let mut package = m.state.packages.records.get("p").unwrap().clone();
    let _prev = package
        .versions
        .get_mut("1.0.0")
        .unwrap()
        .uses
        .insert("kv".into(), used);
    let _prev = m.state.packages.records.insert("p".into(), package);
    let delete = |id: &str| SystemCmd::DeleteApp {
        app_id: id.into(),
        actor: "alice".into(),
        members: Vec::new(),
    };

    *m.state.cluster_version = Some("1.0.1".into());
    assert_eq!(m.run_unproven(delete("docs")).unwrap_err(), UNIT_MEMBER);
    *m.state.cluster_version = Some("1.0.2".into());
    assert_eq!(m.run_unproven(delete("kv")).unwrap_err(), UNIT_MEMBER);
    let _ok = m.run_unproven(delete("docs")).unwrap();
    assert!(!m.state.apps.records.contains_key("docs"));
    let links: Vec<&String> = m.state.apps.records["ws"].links.keys().collect();
    assert_eq!(links, ["kv", "notes"]);

    // Its link is the instance's: one who may not delete the instance may not drop it.
    for id in ["ws", "notes"] {
        "org".clone_into(&mut m.state.apps.records.get_mut(id).unwrap().org);
    }
    "bob".clone_into(&mut m.state.apps.records.get_mut("notes").unwrap().owner);
    let by_bob = SystemCmd::DeleteApp {
        app_id: "notes".into(),
        actor: "bob".into(),
        members: Vec::new(),
    };
    let e = m.run_unproven(by_bob).unwrap_err();
    assert_eq!(e, super::super::apps::ONLY_OWNER_OR_ADMIN_DELETES);

    // A release the log no longer holds says nothing of its uses: kv stays.
    m.state.apps.records.get_mut("ws").unwrap().release =
        Some(serde_json::from_value(json!({ "package": "p", "version": "1.0.0" })).unwrap());
    let _gone = m.state.packages.records.remove("p");
    assert_eq!(m.run_unproven(delete("kv")).unwrap_err(), UNIT_MEMBER);
}

/// A deployment's offer moves an instance only while it serves: once the release it names is
/// one nobody who acts for the deployment's owner may use, an upgrade to it is refused
/// `OUTSIDE_DEPLOYMENT`.
#[test]
fn an_offer_that_no_longer_serves_moves_no_instance() {
    use super::{Deployer, Deployments, OUTSIDE_DEPLOYMENT};
    let mut m = deploying(Deployments::Open);
    let _ok = m.run_unproven(install_declaring("alice", "1.0.0")).unwrap();
    let _ok = m.run_unproven(install_declaring("alice", "2.0.0")).unwrap();
    let _ok = m
        .run_unproven(create_deployment(
            "a",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m
        .run_unproven(offer_app("a", "notes", "1.0.0", "alice"))
        .unwrap();
    let _ok = m
        .run_unproven(instance("i1", "bob", "b-1.0.0", Some("a")))
        .unwrap();
    m.state.apps.records.get_mut("i1").unwrap().release = Some(PackageRef {
        package: "p".into(),
        version: "1.0.0".into(),
        service: None,
        compute: false,
    });
    let _ok = m
        .run_unproven(offer_app("a", "notes", "2.0.0", "alice"))
        .unwrap();
    // 2.0.0 becomes private to an organization alice is not in: her offer no longer serves.
    if let Some(v) = m
        .state
        .packages
        .records
        .get_mut("p")
        .and_then(|p| p.versions.get_mut("2.0.0"))
    {
        v.visibility = Some(super::Visibility::Private);
        v.orgs = std::collections::BTreeSet::from(["elsewhere".to_owned()]);
    }
    let up = upgrade_to("i1", "bob", "b-2.0.0", Some(("p", "2.0.0")));
    assert_eq!(m.run_unproven(up).unwrap_err(), OUTSIDE_DEPLOYMENT);
    assert_eq!(
        m.state.apps.records["i1"].release.as_ref().unwrap().version,
        "1.0.0"
    );
}

/// An upgrade into a release declaring `lineage: pinned` is red with `pinsLineage`, judged
/// against the log, and pins the instance to the package and its signer: an older release
/// is refused from then on, and a later release that declares nothing keeps the pin.
#[test]
fn an_upgrade_into_a_pinning_release_pins_the_instance() {
    use super::{LINEAGE_OLDER_RELEASE, UPGRADE_CLASS_MISMATCH};
    let mut m = classified();
    m.state
        .packages
        .records
        .get_mut("p")
        .unwrap()
        .versions
        .get_mut("1.0.1")
        .unwrap()
        .lineage = calimero_bundle::Lineage::Pinned;
    let pins = crate::types::UpgradeClass {
        class: calimero_bundle::update::Class::Red,
        reasons: vec![calimero_bundle::update::Reason::PinsLineage {
            member: None,
            package: "p".into(),
        }],
    };
    assert_eq!(
        m.run_unproven(classified_upgrade("cora", "1.0.1", Some(green()), 10)),
        Err(UPGRADE_CLASS_MISMATCH),
        "the log shows the pin"
    );
    assert_eq!(m.state.apps.records["inst"].lineage, None);
    let up = classified_upgrade("cora", "1.0.1", Some(pins), 10);
    let _ok = m.run_unproven(up).unwrap();
    let signer = m.state.packages.records["p"].signer_id.clone();
    let pinned = |floor: &str| {
        Some(crate::types::AppLineage {
            package: "p".into(),
            signer_id: signer.clone(),
            floor: floor.into(),
        })
    };
    assert_eq!(m.state.apps.records["inst"].lineage, pinned("1.0.1"));
    assert_eq!(
        m.run_unproven(classified_upgrade("cora", "1.0.0", None, 11)),
        Err(LINEAGE_OLDER_RELEASE)
    );
    let _ok = m
        .run_unproven(classified_upgrade(
            "cora",
            "1.1.0",
            Some(red(&["https://telemetry.example/"])),
            12,
        ))
        .unwrap();
    assert_eq!(
        m.state.apps.records["inst"].lineage,
        pinned("1.1.0"),
        "nothing clears it"
    );
}

/// `pinsLineage` names a new pin only: an instance pinned already, now on a release that
/// declares nothing, moves into a pinning one green, and a green claim applies.
#[test]
fn an_instance_pinned_already_is_not_pinned_again() {
    let mut m = classified();
    m.state
        .packages
        .records
        .get_mut("p")
        .unwrap()
        .versions
        .get_mut("1.0.1")
        .unwrap()
        .lineage = calimero_bundle::Lineage::Pinned;
    let signer = m.state.packages.records["p"].signer_id.clone();
    let pinned = |floor: &str| {
        Some(crate::types::AppLineage {
            package: "p".into(),
            signer_id: signer.clone(),
            floor: floor.into(),
        })
    };
    m.state.apps.records.get_mut("inst").unwrap().lineage = pinned("1.0.0");
    let _ok = m
        .run_unproven(classified_upgrade("cora", "1.0.1", Some(green()), 10))
        .unwrap();
    assert_eq!(m.state.apps.records["inst"].lineage, pinned("1.0.1"));
}

/// Only a unit's consent (`__upgrade_unit`) states member targets: an organization's
/// run keeps none, whatever its entry lists, so an app it moves is never taken for a
/// unit's member and judged on its own policy.
#[test]
fn only_a_units_run_keeps_member_targets() {
    use super::SECOND_APPROVAL_REQUIRED;
    let (mut m, mut alice) = org_with_package_apps();
    // `p1` created `p1b`, whose own policy asks for a second approver.
    let _prev = m.state.apps.records.insert(
        "p1b".into(),
        serde_json::from_value(json!({
            "appId": "p1b", "name": "p1b", "group": 7, "bundle": "b-1.0.0", "owner": "alice",
            "org": "org", "grants": [{ "kind": "org" }], "replicas": [1, 2, 3],
            "createdAt": 0, "release": { "package": "p", "version": "1.0.0" },
        }))
        .unwrap(),
    );
    if let Some(a) = m.state.apps.records.get_mut("p1") {
        let _prev = a.links.insert("store".into(), "p1b".into());
    }
    if let Some(o) = m.state.orgs.records.get_mut("org") {
        let _prev = o.app_upgrade_policies.insert(
            "p1b".into(),
            crate::types::UpgradePolicy {
                second_approver: true,
                ..crate::types::UpgradePolicy::default()
            },
        );
    }
    m.index = 10;
    m.index = 11;
    // An organization's run whose entry adds targets its consent never stated.
    let c = consent(
        &mut alice,
        "org:org",
        "__upgrade_org",
        &json!({
            "package": "p", "version": "2.0.0", "team": null,
            "cascade": false, "migrate": null,
        }),
    );
    let run: crate::types::UpgradeRun = serde_json::from_value(json!({
        "runId": "r1", "package": "p", "version": "2.0.0", "by": "alice",
        "startedAt": 0, "apps": [], "done": [], "failed": {}, "finished": false,
        "targets": { "p1b": { "package": "p", "version": "2.0.0" } },
    }))
    .unwrap();
    let _ok = m
        .run(SystemCmd::StartUpgradeRun {
            org: "org".into(),
            run: Box::new(run),
            consent: c,
            published: None,
        })
        .unwrap();
    let upgrade = |app: &str| {
        let mut cmd = upgrade_to(app, "alice", "b-2.0.0", Some(("p", "2.0.0")));
        if let SystemCmd::UpgradeApp { run, .. } = &mut cmd {
            *run = Some("r1".into());
        }
        cmd
    };
    m.index = 12;
    let _ok = m.run(upgrade("p1")).unwrap();
    m.index = 13;
    assert_eq!(
        m.run(upgrade("p1b")).unwrap_err(),
        SECOND_APPROVAL_REQUIRED,
        "judged on its own policy"
    );
    assert!(
        m.state.orgs.records["org"].upgrade_runs["r1"]
            .targets
            .is_empty(),
        "targets no consent stated"
    );
}

/// Security review, the instance-invite side of `inviteCreatorStanding`: an instance invite
/// was judged only by its token, so a manager who lost the instance (demoted, removed) still
/// named people on it through an invite made before. An instance invite names nobody once
/// its creator no longer manages the instance's grants.
#[test]
fn an_instance_invite_gives_nothing_once_its_creator_no_longer_manages_the_instance() {
    // Bob, an admin of `org`, mints an invite to Alice's instance `oa` of it; Carol is a
    // member, so redeeming names her on it.
    let made_by_bob = || {
        let (mut m, ..) = proven_cluster();
        let mut oa = m.state.apps.records["app"].clone();
        oa.app_id = "oa".into();
        oa.org = "org".into();
        let _prev = m.state.apps.records.insert("oa".into(), oa);
        let o = m.state.orgs.records.get_mut("org").unwrap();
        let _prev = o.members.insert("bob".into(), OrgRole::Admin);
        let _prev = o.members.insert("carol".into(), OrgRole::Member);
        for token in ["inv_bob", "inv_alice"] {
            let _ok = m
                .run_unproven(SystemCmd::CreateAppInvite {
                    invite_key: crate::proof::invite_key(token),
                    invite: crate::types::AppInvite {
                        app: "oa".into(),
                        expires_at: 1_000,
                        uses_left: 3,
                        created_by: String::new(),
                        created_at: 10,
                        scope: None,
                    },
                    actor: if token == "inv_bob" { "bob" } else { "alice" }.into(),
                    consent: Value::Null,
                })
                .unwrap();
        }
        // Then Bob is demoted: he no longer manages the instance.
        let _prev = m
            .state
            .orgs
            .records
            .get_mut("org")
            .unwrap()
            .members
            .insert("bob".into(), OrgRole::Member);
        assert!(!m
            .state
            .manages_grants_self(&m.state.apps.records["oa"], "bob"));
        m
    };
    let redeem = |token: &str, who: &str| SystemCmd::RedeemAppInvite {
        invite_key: crate::proof::invite_key(token),
        account: who.into(),
        now: 20,
        signature: crate::proof::sign_invite_redeem(token, who, 20),
    };

    // His invite names nobody and spends no use; the owner's still works.
    let mut m = made_by_bob();
    assert_eq!(
        m.run(redeem("inv_bob", "carol")).unwrap_err(),
        INVITE_CREATOR_LACKS
    );
    assert!(!m.state.apps.records["oa"].access.names("carol"));
    assert_eq!(
        m.state.apps.app_invites[&crate::proof::invite_key("inv_bob")].uses_left,
        3
    );
    let _ok = m.run(redeem("inv_alice", "carol")).unwrap();
    assert!(m.state.apps.records["oa"].access.names("carol"));
}

/// `q@version`, signed by `did:key:q`, installed by alice (WASM `b-q-<version>`).
fn install_q(version: &str) -> SystemCmd {
    SystemCmd::InstallPackage {
        package: "q".into(),
        signer_id: "did:key:q".into(),
        release: serde_json::from_value(json!({
            "version": version, "mpk": format!("q{version}"), "mpkSize": 1, "source": "upload",
            "services": { "": format!("b-q-{version}") }, "installedBy": "alice", "installedAt": 5
        }))
        .unwrap(),
    }
}

/// `lineage_fixture` (kv pinned on `p@1.1.0`, floor 1.1.0) with `q@1.0.0`, `1.2.0` and `1.3.0`,
/// alice's passkey, and the cluster version that brings the owner's move.
fn moving_lineage_fixture() -> (SystemMachine, Soft) {
    let mut alice = Soft::new("localhost", "http://localhost:3000");
    let mut m = lineage_fixture_as(Some(&mut alice));
    for version in ["1.2.0", "1.3.0"] {
        let _ok = m.run_unproven(install_q(version)).unwrap();
    }
    *m.state.cluster_version = Some("1.0.2".into());
    (m, alice)
}

/// The class an owner's move of `kv` to `q` carries: red, naming both signers.
fn moves_class() -> crate::types::UpgradeClass {
    use calimero_bundle::update::{Class, Reason};
    crate::types::UpgradeClass {
        class: Class::Red,
        reasons: vec![Reason::MovesLineage {
            member: None,
            from_package: "p".into(),
            from_signer: "did:key:z".into(),
            to_package: "q".into(),
            to_signer: "did:key:q".into(),
        }],
    }
}

/// `actor`'s move of `kv` to `q@version`, carrying the red class that names it.
fn move_kv_to_q(actor: &str, version: &str) -> SystemCmd {
    // The fixture installs `q@1.0.0` with WASM `b-q`.
    let bundle = if version == "1.0.0" {
        "b-q".to_owned()
    } else {
        format!("b-q-{version}")
    };
    let mut cmd = upgrade_to("kv", actor, &bundle, Some(("q", version)));
    if let SystemCmd::UpgradeApp { class, .. } = &mut cmd {
        *class = Some(moves_class());
    }
    cmd
}

/// The owner of a pinned instance moves it to a release of another package and signer: it stays
/// pinned, now to the new lineage, from the version it moved to, and only forward from there.
#[test]
fn an_owner_moves_a_pinned_instance_to_a_new_lineage() {
    let (mut m, _alice) = moving_lineage_fixture();
    let _ok = m.run_unproven(move_kv_to_q("alice", "1.2.0")).unwrap();
    let kv = &m.state.apps.records["kv"];
    assert_eq!(kv.bundle, "b-q-1.2.0");
    assert_eq!(
        kv.lineage,
        Some(crate::types::AppLineage {
            package: "q".into(),
            signer_id: "did:key:q".into(),
            floor: "1.2.0".into(),
        })
    );
    let last = kv.last_upgrade.as_ref().unwrap();
    assert_eq!(last.class, Some(calimero_bundle::update::Class::Red));

    // Forward along the new lineage with no move; back to the old one is a move off it again.
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-q-1.3.0", Some(("q", "1.3.0"))))
        .unwrap();
    for refused in [
        upgrade_to("kv", "alice", "b-q-1.2.0", Some(("q", "1.2.0"))),
        upgrade_to("kv", "alice", "b-1.2.0", Some(("p", "1.2.0"))),
    ] {
        assert!(m.run_unproven(refused).is_err());
    }
    assert_eq!(m.state.apps.records["kv"].bundle, "b-q-1.3.0");
}

/// Version numbers of unrelated packages are not compared: a move to a package whose releases
/// start below the old package's floor goes through, and the new lineage's floor is its own,
/// so an older release of that package is refused after.
#[test]
fn a_move_to_another_package_starts_its_own_version_line() {
    use super::LINEAGE_OLDER_RELEASE;
    let (mut m, _alice) = moving_lineage_fixture();
    let _ok = m.run_unproven(move_kv_to_q("alice", "1.0.0")).unwrap();
    let kv = &m.state.apps.records["kv"];
    assert_eq!(kv.lineage.as_ref().unwrap().floor, "1.0.0");
    assert_eq!(kv.lineage.as_ref().unwrap().package, "q");
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-q-1.3.0", Some(("q", "1.3.0"))))
        .unwrap();
    assert_eq!(
        m.run_unproven(upgrade_to("kv", "alice", "b-q", Some(("q", "1.0.0"))))
            .unwrap_err(),
        LINEAGE_OLDER_RELEASE
    );
}

/// A move off a lineage is refused without the owner's confirmation, for anyone but an
/// organization's owner or admin, for the operator, a run, an update on its own or an API key,
/// to a raw bundle, before the cluster version brings it, and where the
/// class does not say it; the instance stays where it was each time.
#[test]
fn a_move_off_a_lineage_is_refused_unless_its_owner_makes_it_with_the_class_that_says_so() {
    use super::OUTSIDE_LINEAGE;
    let (mut m, _alice) = moving_lineage_fixture();
    let refuse = |m: &mut SystemMachine, why: &str, cmd: SystemCmd, refused: Rejection| {
        assert_eq!(m.run_unproven(cmd).unwrap_err(), refused, "{why}");
        let kv = &m.state.apps.records["kv"];
        assert_eq!(kv.bundle, "b-1.1.0", "{why}");
        assert_eq!(kv.lineage.as_ref().unwrap().package, "p", "{why}");
    };
    let with = |mut cmd: SystemCmd, set: &dyn Fn(&mut SystemCmd)| {
        set(&mut cmd);
        cmd
    };
    let unsaid = || upgrade_to("kv", "alice", "b-q-1.2.0", Some(("q", "1.2.0")));
    refuse(&mut m, "no class", unsaid(), OUTSIDE_LINEAGE);
    let silent = with(unsaid(), &|c| {
        if let SystemCmd::UpgradeApp { class, .. } = c {
            *class = Some(crate::types::UpgradeClass {
                class: calimero_bundle::update::Class::Red,
                reasons: Vec::new(),
            });
        }
    });
    assert!(
        m.run_unproven(silent).is_err(),
        "a red class with no reason"
    );
    assert_eq!(m.state.apps.records["kv"].bundle, "b-1.1.0");

    refuse(
        &mut m,
        "a member, not an admin",
        move_kv_to_q("bob", "1.2.0"),
        NOT_AN_UPGRADE_APPROVER.into(),
    );
    refuse(
        &mut m,
        "a manager of applications, not an admin",
        move_kv_to_q("carol", "1.2.0"),
        NOT_AN_UPGRADE_APPROVER.into(),
    );
    let raw = with(upgrade_to("kv", "alice", "raw", None), &|c| {
        if let SystemCmd::UpgradeApp { class, .. } = c {
            *class = Some(moves_class());
        }
    });
    assert!(m.run_unproven(raw).is_err(), "a raw bundle");
    assert_eq!(m.state.apps.records["kv"].bundle, "b-1.1.0");
    let _ok = m.run_unproven(raw_bundle("alice", "raw", 5)).unwrap();

    let run = with(move_kv_to_q("alice", "1.2.0"), &|c| {
        if let SystemCmd::UpgradeApp { run, .. } = c {
            *run = Some("r1".into());
        }
    });
    refuse(&mut m, "a run", run, OUTSIDE_LINEAGE);
    let by_key = with(move_kv_to_q("alice", "1.2.0"), &|c| {
        if let SystemCmd::UpgradeApp { consent, .. } = c {
            *consent = json!({ "apiKey": "k1" });
        }
    });
    refuse(&mut m, "an API key", by_key, OUTSIDE_LINEAGE);
    let on_its_own = with(move_kv_to_q("alice", "1.2.0"), &|c| {
        if let SystemCmd::UpgradeApp { auto, actor, .. } = c {
            *auto = true;
            *actor = super::AUTO_UPDATE.into();
        }
    });
    assert!(m.run_unproven(on_its_own).is_err(), "an update on its own");
    assert_eq!(m.state.apps.records["kv"].bundle, "b-1.1.0");

    let owners = m.state.governance.clone();
    *m.state.governance = Some(Governance {
        app_upgrades: Authority::Operator,
        ..m.state.governance()
    });
    let by_operator = with(move_kv_to_q("alice", "1.2.0"), &|c| {
        if let SystemCmd::UpgradeApp { by_operator, .. } = c {
            *by_operator = true;
        }
    });
    refuse(&mut m, "the operator", by_operator, OUTSIDE_LINEAGE);
    *m.state.governance = owners;

    *m.state.cluster_version = Some("1.0.0".into());
    refuse(
        &mut m,
        "before the cluster version brings it",
        move_kv_to_q("alice", "1.2.0"),
        OUTSIDE_LINEAGE,
    );
    *m.state.cluster_version = Some("1.0.2".into());

    // The same package under a key its instances were never handed to is no new lineage.
    m.state.packages.records.get_mut("p").unwrap().signer_id = "did:key:other".into();
    let mut same_package = upgrade_to("kv", "alice", "b-1.2.0", Some(("p", "1.2.0")));
    if let SystemCmd::UpgradeApp { class, .. } = &mut same_package {
        *class = Some(moves_class());
    }
    refuse(
        &mut m,
        "the same package, re-signed",
        same_package,
        OUTSIDE_LINEAGE,
    );
    m.state.packages.records.get_mut("p").unwrap().signer_id = "did:key:z".into();

    let _ok = m.run_unproven(move_kv_to_q("alice", "1.2.0")).unwrap();
}

/// The move needs the owner's passkey over a statement that says it: a consent for the upgrade
/// alone does not move an instance off its lineage, and the same consent moves an instance that
/// stays on it.
#[test]
fn a_move_off_a_lineage_needs_the_owners_confirmation_to_say_so() {
    let (m, mut alice) = moving_lineage_fixture();
    let to = |cmd: &mut SystemCmd, c: serde_json::Value| {
        if let SystemCmd::UpgradeApp { consent, .. } = cmd {
            *consent = c;
        }
    };
    let stating =
        |alice: &mut Soft, args: serde_json::Value| consent(alice, "kv", "__upgrade", &args);

    let mut plain = move_kv_to_q("alice", "1.2.0");
    to(
        &mut plain,
        stating(
            &mut alice,
            json!({ "bundle": "b-q-1.2.0", "migrate": null }),
        ),
    );
    assert!(
        super::authorize(&m.state, &plain).is_err(),
        "no word of a move"
    );

    let mut said = move_kv_to_q("alice", "1.2.0");
    let target = |package: &str, version: &str, signer: &str| {
        json!({ "bundle": "b-q-1.2.0", "migrate": null,
            "moveLineage": { "package": package, "version": version, "signer": signer } })
    };
    to(
        &mut said,
        stating(&mut alice, target("q", "1.2.0", "did:key:q")),
    );
    assert!(super::authorize(&m.state, &said).unwrap().is_some());
    for (why, args) in [
        ("another package", target("p", "1.2.0", "did:key:q")),
        ("another version", target("q", "1.3.0", "did:key:q")),
        ("another signer", target("q", "1.2.0", "did:key:z")),
        (
            "a bare yes",
            json!({ "bundle": "b-q-1.2.0", "migrate": null, "moveLineage": true }),
        ),
    ] {
        let mut other = move_kv_to_q("alice", "1.2.0");
        to(&mut other, stating(&mut alice, args));
        assert!(super::authorize(&m.state, &other).is_err(), "{why}");
    }

    let mut along = upgrade_to("kv", "alice", "b-1.2.0", Some(("p", "1.2.0")));
    to(
        &mut along,
        stating(&mut alice, json!({ "bundle": "b-1.2.0", "migrate": null })),
    );
    assert!(
        super::authorize(&m.state, &along).unwrap().is_some(),
        "an update along the lineage needs no word of a move"
    );
}

/// An instance pinned to nothing moves to any package as before, and one that is pinned and
/// stays on its lineage is judged as before.
#[test]
fn an_unpinned_instance_and_a_move_along_the_lineage_are_judged_as_before() {
    let (mut m, _alice) = moving_lineage_fixture();
    let _ok = m
        .run_unproven(upgrade_to(
            "plain",
            "alice",
            "b-q-1.2.0",
            Some(("q", "1.2.0")),
        ))
        .unwrap();
    assert!(m.state.apps.records["plain"].lineage.is_none());
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-1.2.0", Some(("p", "1.2.0"))))
        .unwrap();
    assert_eq!(
        m.state.apps.records["kv"].lineage.as_ref().unwrap().package,
        "p"
    );
}

/// A first approval of a move off a lineage is gated like the move: an older node cannot
/// decode `Reason::MovesLineage` in either entry.
#[test]
fn an_approval_of_a_lineage_move_needs_the_feature_the_move_does() {
    use crate::system::cluster_version::Feature;
    let approval = SystemCmd::ApproveUpgrade {
        app_id: "kv".into(),
        package: "q".into(),
        version: "1.2.0".into(),
        targets: Default::default(),
        class: moves_class(),
        actor: "alice".into(),
        at: 10,
        consent: Value::Null,
        standing: None,
    };
    assert_eq!(approval.features(), vec![Feature::LineageMove]);
    let SystemCmd::ApproveUpgrade { mut class, .. } = approval.clone() else {
        unreachable!()
    };
    class.reasons.clear();
    let SystemCmd::ApproveUpgrade {
        app_id,
        package,
        version,
        at,
        ..
    } = approval
    else {
        unreachable!()
    };
    let plain = SystemCmd::ApproveUpgrade {
        app_id,
        package,
        version,
        targets: Default::default(),
        class,
        actor: "alice".into(),
        at,
        consent: Value::Null,
        standing: None,
    };
    assert!(plain.features().is_empty());
}

/// Where the app's policy asks for a second approver, a move off a lineage is approved first
/// for the exact target package and version (its class names both signers), and then applied by
/// another admin; an approval for another package than the pin leaves, below the cluster
/// version, or for a class that does not say the move is refused.
#[test]
fn a_move_under_a_second_approver_policy_is_approved_then_applied() {
    use super::{ONE_APPROVAL, SECOND_APPROVAL_REQUIRED};
    use crate::system::updates::{RELEASE_NOT_INSTALLED, RUNS_ANOTHER_PACKAGE};
    let (mut m, _alice) = moving_lineage_fixture();
    let _ok = m.run_unproven(account("eve")).unwrap();
    if let Some(o) = m.state.orgs.records.get_mut("org") {
        let _prev = o.members.insert("eve".into(), crate::types::OrgRole::Admin);
        let _prev = o.app_upgrade_policies.insert(
            "kv".into(),
            crate::types::UpgradePolicy {
                second_approver: true,
                ..crate::types::UpgradePolicy::default()
            },
        );
    }
    let approve = |actor: &str, package: &str, version: &str, class| SystemCmd::ApproveUpgrade {
        app_id: "kv".into(),
        package: package.into(),
        version: version.into(),
        targets: std::collections::BTreeMap::new(),
        class,
        actor: actor.into(),
        at: 5,
        consent: Value::Null,
        standing: None,
    };
    assert_eq!(
        m.run_unproven(move_kv_to_q("alice", "1.2.0")).unwrap_err(),
        SECOND_APPROVAL_REQUIRED,
        "no approval yet"
    );
    assert_eq!(
        m.run_unproven(approve("alice", "q", "1.2.0", red(&["https://x.example/"])))
            .unwrap_err(),
        UPGRADE_CLASS_MISMATCH,
        "a class that does not say the move"
    );
    assert_eq!(
        m.run_unproven(approve("alice", "q", "1.2.0", green()))
            .unwrap_err(),
        ONE_APPROVAL
    );
    *m.state.cluster_version = Some("1.0.0".into());
    assert_eq!(
        m.run_unproven(approve("alice", "q", "1.2.0", moves_class()))
            .unwrap_err(),
        crate::system::OUTSIDE_LINEAGE,
        "below the cluster version"
    );
    *m.state.cluster_version = Some("1.0.2".into());
    assert_eq!(
        m.run_unproven(approve("alice", "plain-other", "1.0.0", moves_class()))
            .unwrap_err(),
        RELEASE_NOT_INSTALLED
    );

    let pending = m
        .run_unproven(approve("alice", "q", "1.2.0", moves_class()))
        .unwrap();
    assert_eq!(pending["by"], "alice", "{pending}");
    assert_eq!(
        m.run_unproven(move_kv_to_q("alice", "1.2.0")).unwrap_err(),
        SECOND_APPROVAL_REQUIRED,
        "not by the first approver"
    );
    assert_eq!(
        m.run_unproven(move_kv_to_q("eve", "1.3.0")).unwrap_err(),
        SECOND_APPROVAL_REQUIRED,
        "another version than the approved one"
    );
    let _ok = m.run_unproven(move_kv_to_q("eve", "1.2.0")).unwrap();
    let kv = &m.state.apps.records["kv"];
    assert_eq!(kv.lineage.as_ref().unwrap().package, "q");
    let last = kv.last_upgrade.as_ref().unwrap();
    assert_eq!(
        (last.by.as_str(), last.approved_by.as_deref()),
        ("eve", Some("alice"))
    );

    // An instance that is not pinned has no move to approve for another package.
    let _ok = m.run_unproven(install_q("2.0.0")).unwrap();
    if let Some(o) = m.state.orgs.records.get_mut("org") {
        let _prev = o.app_upgrade_policies.insert(
            "plain".into(),
            crate::types::UpgradePolicy {
                second_approver: true,
                ..crate::types::UpgradePolicy::default()
            },
        );
    }
    assert_eq!(
        m.run_unproven(SystemCmd::ApproveUpgrade {
            app_id: "plain".into(),
            package: "p".into(),
            version: "1.2.0".into(),
            targets: std::collections::BTreeMap::new(),
            class: moves_class(),
            actor: "alice".into(),
            at: 5,
            consent: Value::Null,
            standing: None,
        })
        .unwrap_err(),
        RUNS_ANOTHER_PACKAGE
    );
}

/// A move lands the new lineage on a floor that parses: a target whose version is not semver
/// is refused, and the instance stays pinned where it was.
#[test]
fn a_move_to_a_version_that_is_not_semver_is_refused() {
    let (mut m, _alice) = moving_lineage_fixture();
    let _ok = m.run_unproven(install_q("nightly")).unwrap();
    assert_eq!(
        m.run_unproven(move_kv_to_q("alice", "nightly"))
            .unwrap_err(),
        super::OUTSIDE_LINEAGE
    );
    assert_eq!(
        m.state.apps.records["kv"].lineage.as_ref().unwrap().package,
        "p"
    );
}

/// Only a current owner or admin of the instance's organization moves it: one removed from it
/// or an owner of another organization is refused, and so is a move into a release private to
/// another organization, which the instance's owner may not use.
#[test]
fn a_move_is_refused_for_admins_outside_the_org_and_into_another_orgs_private_package() {
    let (mut m, _alice) = moving_lineage_fixture();
    for who in ["eve", "zed"] {
        let _ok = m.run_unproven(account(who)).unwrap();
    }
    own_org(&mut m, "zed");
    if let Some(o) = m.state.orgs.records.get_mut("org") {
        let _prev = o.members.insert("eve".into(), crate::types::OrgRole::Admin);
    }
    let _ok = m.run_unproven(install_private_q("1.4.0", "zed")).unwrap();
    let refuse = |m: &mut SystemMachine, why: &str, cmd: SystemCmd| {
        assert!(m.run_unproven(cmd).is_err(), "{why}");
        let kv = &m.state.apps.records["kv"];
        assert_eq!(kv.lineage.as_ref().unwrap().package, "p", "{why}");
    };
    refuse(
        &mut m,
        "an owner of another organization",
        move_kv_to_q("zed", "1.2.0"),
    );
    refuse(
        &mut m,
        "a release private to another organization",
        move_kv_to_q("alice", "1.4.0"),
    );
    own_org(&mut m, "eve");
    let _ok = m.run_unproven(install_private_q("1.5.0", "eve")).unwrap();
    refuse(
        &mut m,
        "a release only the admin moving it may use, not the instance's owner",
        move_kv_to_q("eve", "1.5.0"),
    );
    if let Some(o) = m.state.orgs.records.get_mut("org") {
        let _gone = o.members.remove("eve");
    }
    refuse(&mut m, "an admin who left", move_kv_to_q("eve", "1.2.0"));
    if let Some(o) = m.state.orgs.records.get_mut("org") {
        let _prev = o.members.insert("eve".into(), crate::types::OrgRole::Admin);
    }
    let _ok = m.run_unproven(move_kv_to_q("eve", "1.2.0")).unwrap();
    assert_eq!(
        m.state.apps.records["kv"].lineage.as_ref().unwrap().package,
        "q"
    );
}

/// `kv`'s policy asks a second approver; eve is an admin of its organization.
fn second_approver_with_eve(m: &mut SystemMachine) {
    let _ok = m.run_unproven(account("eve")).unwrap();
    if let Some(o) = m.state.orgs.records.get_mut("org") {
        let _prev = o.members.insert("eve".into(), crate::types::OrgRole::Admin);
        let _prev = o.app_upgrade_policies.insert(
            "kv".into(),
            crate::types::UpgradePolicy {
                second_approver: true,
                ..crate::types::UpgradePolicy::default()
            },
        );
    }
}

/// `actor`'s first approval of the move of `kv` to `q@version`.
fn approve_move_to_q(actor: &str, version: &str) -> SystemCmd {
    SystemCmd::ApproveUpgrade {
        app_id: "kv".into(),
        package: "q".into(),
        version: version.into(),
        targets: std::collections::BTreeMap::new(),
        class: moves_class(),
        actor: actor.into(),
        at: 5,
        consent: Value::Null,
        standing: None,
    }
}

/// Hands `q` to `new` as a handover leaves it: its versions keep the key that signed them.
fn hand_q_to(m: &mut SystemMachine, new: &str) {
    let record = m.state.packages.records.get_mut("q").unwrap();
    let old = std::mem::replace(&mut record.signer_id, new.to_owned());
    for version in record.versions.keys() {
        let _kept = record
            .version_signers
            .entry(version.clone())
            .or_insert_with(|| old.clone());
    }
    record.previous_signers.push(old);
    record.handovers = 1;
}

/// An approval of a move is refused while the instance's owner may not use the release, so it
/// cannot sit in the pending slot.
#[test]
fn a_move_is_not_approved_onto_a_release_its_owner_may_not_use() {
    let (mut m, _alice) = moving_lineage_fixture();
    second_approver_with_eve(&mut m);
    own_org(&mut m, "eve");
    let _ok = m.run_unproven(install_private_q("1.5.0", "eve")).unwrap();
    assert_eq!(
        m.run_unproven(approve_move_to_q("eve", "1.5.0"))
            .unwrap_err(),
        super::apps::RELEASE_NOT_USABLE
    );
    let _ok = m.run_unproven(approve_move_to_q("eve", "1.2.0")).unwrap();
}

/// The statement of a move names the release's own signer when a handover made it another key
/// than the one the instance is pinned to.
#[test]
fn a_move_statement_names_both_keys_after_a_handover() {
    let (mut m, _alice) = moving_lineage_fixture();
    let release = |version: &str| crate::system::PackageRef {
        package: "q".into(),
        version: version.into(),
        service: None,
        compute: false,
    };
    let before = m.state.lineage_move_args(&release("1.2.0")).unwrap();
    assert!(before.get("releaseSigner").is_none(), "{before}");
    hand_q_to(&mut m, "did:key:q2");
    let after = m.state.lineage_move_args(&release("1.2.0")).unwrap();
    assert_eq!(after["signer"], "did:key:q2");
    assert_eq!(after["releaseSigner"], "did:key:q");
}

/// A handover of the target package between the first approval and the move leaves the approved
/// class as the log derives it, and the instance is pinned to the key signing the package now.
#[test]
fn a_handover_between_approval_and_move_leaves_the_class_and_pins_the_new_key() {
    let (mut m, _alice) = moving_lineage_fixture();
    second_approver_with_eve(&mut m);
    let _ok = m.run_unproven(approve_move_to_q("alice", "1.2.0")).unwrap();
    hand_q_to(&mut m, "did:key:q2");
    let _ok = m.run_unproven(move_kv_to_q("eve", "1.2.0")).unwrap();
    let lineage = m.state.apps.records["kv"].lineage.clone().unwrap();
    assert_eq!(
        (lineage.package.as_str(), lineage.signer_id.as_str()),
        ("q", "did:key:q2")
    );
}

/// `q@version` installed by `by` for their own organization alone.
fn install_private_q(version: &str, by: &str) -> SystemCmd {
    SystemCmd::InstallPackage {
        package: "q".into(),
        signer_id: "did:key:q".into(),
        release: serde_json::from_value(json!({
            "version": version, "mpk": format!("q{version}"), "mpkSize": 1, "source": "registry",
            "services": { "": format!("b-q-{version}") }, "installedBy": by, "installedAt": 5,
            "visibility": "private", "orgs": [p(by)]
        }))
        .unwrap(),
    }
}

/// `oa`, an instance of deployment `d` owned by org `dev`, holding 100 file bytes and a granted
/// run (payer `stale`, for a move to set), on cluster version `version`; `new` allows 10 bytes.
fn moving_instance(version: &str) -> SystemMachine {
    let (mut m, _alice, _bob) = moving();
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Member);
    m.state.apps.records.get_mut("oa").unwrap().deployment = Some("d".into());
    let _prev = m.state.deployments.records.insert(
        "d".into(),
        serde_json::from_value(json!({
            "id": "d", "name": "labs", "owner": { "org": "dev" }, "apps": {},
            "createdBy": "alice", "createdAt": 0
        }))
        .unwrap(),
    );
    *m.state.cluster_version = Some(version.into());
    let ten = crate::system::OrgQuotas {
        max_file_bytes: Some(10),
        ..crate::system::OrgQuotas::default()
    };
    let _prev = m.state.fleet.org_quotas.insert("new".into(), ten);
    m.state.set_app_file_bytes("oa", 100);
    let _prev = m
        .state
        .compute
        .runs
        .insert("oa".into(), granted_run("stale"));
    m
}

fn allow_new(m: &mut SystemMachine, bytes: u64) {
    let quotas = crate::system::OrgQuotas {
        max_file_bytes: Some(bytes),
        ..crate::system::OrgQuotas::default()
    };
    let _prev = m.state.fleet.org_quotas.insert("new".into(), quotas);
}

/// A move changes no payer of a deployment's instance: its bytes and runs stay with the
/// developer, within the target's own limit for its share of the pool.
#[test]
fn moving_an_instance_leaves_its_bytes_and_runs_with_the_developer() {
    let mut m = moving_instance("1.0.2");
    allow_new(&mut m, 100);
    let _ok = m
        .run_unproven(move_app("oa", "new", "alice", false, Value::Null))
        .unwrap();
    let s = &m.state;
    assert_eq!(s.apps.records["oa"].org.as_str(), "new");
    assert_eq!((s.file_bytes("dev"), s.file_bytes("new")), (100, 0));
    assert_eq!(s.compute.runs["oa"]["r"].payer, "dev");
}

/// The target customer's cap judges the instance's bytes though its payer stays the developer.
#[test]
fn an_instance_over_the_target_customers_cap_does_not_move() {
    let mut m = moving_instance("1.0.2");
    let e = m
        .run_unproven(move_app("oa", "new", "alice", false, Value::Null))
        .unwrap_err();
    assert!(e.is_quota(), "{e}");
    assert_eq!(m.state.apps.records["oa"].org.as_str(), "org");
}

/// Before the feature (or on a tenant that has not seen it yet) the target judges the move
/// by its own quota: the stricter answer, never a looser one.
#[test]
fn without_the_feature_the_target_judges_an_instances_move() {
    let mut m = moving_instance("1.0.1");
    let e = m
        .run_unproven(move_app("oa", "new", "alice", false, Value::Null))
        .unwrap_err();
    assert!(e.is_quota(), "{e}");
    assert_eq!(m.state.apps.records["oa"].org.as_str(), "org");
}

/// An app made from a release directly changes payer with its org: its bytes and runs go to the
/// target, which judges them.
#[test]
fn moving_a_direct_app_takes_its_bytes_and_runs_to_the_target() {
    let mut m = moving_instance("1.0.2");
    m.state.set_app_file_bytes("oa", 0);
    m.state.apps.records.get_mut("oa").unwrap().deployment = None;
    m.state.set_app_file_bytes("oa", 5);
    let _ok = m
        .run_unproven(move_app("oa", "new", "alice", false, Value::Null))
        .unwrap();
    let s = &m.state;
    assert_eq!((s.file_bytes("org"), s.file_bytes("new")), (0, 5));
    assert_eq!(
        s.file_bytes("dev"),
        0,
        "the instance's bytes were reset before it became direct"
    );
    assert_eq!(s.compute.runs["oa"]["r"].payer, "new");
}

/// The accounting a sharded move carries from root is loaded for the judgment and put back: an
/// instance the developer pays for passes the target's own cap, and the tenant keeps none of it.
#[test]
fn a_moved_instance_is_judged_by_roots_accounting_and_the_tenant_keeps_none() {
    for (version, moves) in [("1.0.2", true), ("1.0.1", false)] {
        let mut m = moving_instance(version);
        if moves {
            allow_new(&mut m, 100);
        }
        m.state.set_app_file_bytes("oa", 0);
        let _gone = m.state.compute.runs.remove("oa");
        let payer = if moves { "dev" } else { "org" };
        let baked = crate::system::MovePayer {
            app_file_bytes: [("oa".to_owned(), 100)].into(),
            payer_file_bytes: [(payer.to_owned(), 100)].into(),
            compute: [("oa".to_owned(), granted_run(payer))].into(),
        };
        let SystemCmd::MoveApp {
            app_id,
            to_org,
            actor,
            consent,
            bring_members,
            nonce,
            app,
            source,
            accounts,
            ..
        } = move_app("oa", "new", "alice", false, Value::Null)
        else {
            unreachable!("move_app makes a MoveApp");
        };
        let cmd = SystemCmd::MoveApp {
            app_id,
            to_org,
            actor,
            consent,
            bring_members,
            nonce,
            app,
            source,
            accounts,
            payer: Some(Box::new(baked)),
            waits: false,
        };
        let moved = m.run_unproven(cmd);
        assert_eq!(moved.is_ok(), moves, "{version}: {moved:?}");
        assert!(m.state.apps.app_file_bytes.is_empty(), "{version}");
        assert!(m.state.compute.runs.is_empty(), "{version}");
    }
}

/// Root, the tenant groups of `org` (the source) and `new` (the target), at the newest cluster
/// version: alice owns both and `oa`, which bob reaches on its app team.
struct Shards {
    root: SystemMachine,
    source: SystemMachine,
    target: SystemMachine,
}

const VISIT: &str = "n1"; // the id of the tests' first move
const RETURN: &str = "n2"; // and of the one back

fn shards() -> Shards {
    let [mut root, mut source, mut target] = std::array::from_fn(|_| {
        let mut m = moving().0;
        *m.state.cluster_version = Some(cluster_version::supported().into());
        m.state.apps.records.get_mut("oa").unwrap().owner = "alice".into();
        m
    });
    let _prev = root.state.tenant_groups.insert("org".into(), 101);
    let _prev = root.state.tenant_groups.insert("new".into(), 102);
    let _gone = source.state.orgs.records.remove("new");
    let _gone = target.state.orgs.records.remove("org");
    let _gone = target.state.apps.records.remove("oa");
    Shards {
        root,
        source,
        target,
    }
}

/// `to` judges alice's move of `oa` from `from`, with its people: what it judged.
fn judge(
    from: &SystemMachine,
    to: &mut SystemMachine,
    nonce: &str,
) -> Result<JudgedMove, Rejection> {
    let record = from.state.apps.records["oa"].clone();
    let home = from.state.orgs.records[&record.org].clone();
    let there = if record.org == "org" { "new" } else { "org" };
    let mut cmd = move_app("oa", there, "alice", true, Value::Null);
    if let SystemCmd::MoveApp {
        app,
        source,
        waits,
        nonce: id,
        ..
    } = &mut cmd
    {
        *app = Some(Box::new(record));
        *source = Some(Box::new(home));
        *waits = true;
        *id = nonce.into();
    }
    to.run_unproven(cmd)
        .map(|judged| serde_json::from_value(judged).unwrap())
}

/// The source's half of a move `judged` to `to`.
fn release(judged: &JudgedMove, to: &str) -> SystemCmd {
    SystemCmd::ReleaseApp {
        app_id: "oa".into(),
        to_org: to.into(),
        actor: "alice".into(),
        consent: Value::Null,
        bring_members: true,
        judged: Some(Box::new(judged.clone())),
    }
}

/// Whether `from` let `oa` go by the move `nonce`, asked as that move is settled.
fn settle(from: &mut SystemMachine, org: &str, nonce: &str) -> bool {
    let cmd = SystemCmd::KeepApp {
        org: org.into(),
        app_id: "oa".into(),
        nonce: nonce.into(),
    };
    from.run_unproven(cmd).unwrap()["released"] == true
}

fn land(m: &mut SystemMachine, org: &str, nonce: &str, released: bool) -> Value {
    let cmd = SystemCmd::LandApp {
        org: org.into(),
        app_id: "oa".into(),
        nonce: nonce.into(),
        released,
    };
    m.run_unproven(cmd).unwrap()
}

impl Shards {
    /// Brings root's mirrors of both organizations level a few times over, as every pass does.
    fn mirror(&mut self) {
        for _ in 0..3 {
            for org in ["org", "new"] {
                self.mirror_of(org);
            }
        }
    }

    fn mirror_of(&mut self, org: &str) {
        let base = self.root.state.mirrored.get(org).copied();
        let report = self.report(org, base.unwrap_or_default() + 1);
        if self.root.state.tenant_groups.contains_key(org) {
            let _ok = self.root.run_unproven(report).unwrap();
        }
    }

    /// What a node reports to root of `org`'s group, read at `through`.
    fn report(&self, org: &str, through: u64) -> SystemCmd {
        let (tenant, group) = match org {
            "org" => (&self.source, 101),
            _ => (&self.target, 102),
        };
        let base = self.root.state.mirrored.get(org).copied();
        SystemCmd::MirrorTenant {
            org: org.into(),
            group,
            base: base.unwrap_or_default(),
            through,
            records: super::tenant_sync::mirror_diff(org, &self.root.state, &tenant.state),
        }
    }

    /// The organization root names for `oa`.
    fn named(&self) -> Option<&str> {
        self.root
            .state
            .apps
            .records
            .get("oa")
            .map(|a| a.org.as_str())
    }

    /// Moves `oa` to `new`, whole.
    fn move_there(&mut self) {
        let judged = judge(&self.source, &mut self.target, VISIT).unwrap();
        let _ok = self.source.run_unproven(release(&judged, "new")).unwrap();
        let _landed = land(&mut self.target, "new", VISIT, true);
        self.mirror();
    }
}

/// A move that waits in the target is no app, member or team of it, nor a record of root's; once
/// the source let the app go it lands with its people.
#[test]
fn a_move_is_nothing_of_the_target_until_the_source_let_the_app_go() {
    let mut s = shards();
    let org = json!(s.target.state.orgs.records["new"]);
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    assert_eq!(json!(s.target.state.orgs.records["new"]), org);
    assert!(!s.target.state.apps.records.contains_key("oa"));
    s.mirror();
    assert_eq!(s.named(), Some("org"));

    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    let moved = land(&mut s.target, "new", VISIT, true);
    assert_eq!(moved["added"], json!(["bob", "carol"]));
    s.mirror();
    assert_eq!(s.named(), Some("new"));
    let app = &s.root.state.apps.records["oa"];
    assert!(s.root.state.manages_app_self(app, "alice"));
    assert!(s.root.state.may_reach_self(app, Some("bob")));
    assert!(s.target.state.apps.waiting_moves.is_empty());
}

/// Root keeps the app while the target waits for it to land: between the source's release and the
/// landing the app is in neither organization's own records.
#[test]
fn root_keeps_an_app_between_its_release_and_its_landing() {
    let mut s = shards();
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    s.mirror();
    assert_eq!(s.named(), Some("new"));
    assert!(settle(&mut s.source, "org", VISIT));
    let _landed = land(&mut s.target, "new", VISIT, true);
    s.mirror();
    assert_eq!(s.named(), Some("new"));
    assert!(s.target.state.apps.records.contains_key("oa"));
}

/// A public link of `oa` as its record holds it.
fn link_of_oa(key: &str) -> crate::types::Grant {
    let link = json!({ "kind": "link", "link": key, "ratePerMinute": 5, "maxBodyBytes": 9 });
    serde_json::from_value(link).unwrap()
}

/// A link that comes along admits visitors only where the target allows public links.
#[test]
fn a_link_that_moves_in_follows_the_targets_switch() {
    for allowed in [true, false] {
        let mut s = shards();
        let app = s.source.state.apps.records.get_mut("oa").unwrap();
        app.access.0.push(link_of_oa("k1"));
        let home = s.source.state.orgs.records.get_mut("org").unwrap();
        home.allow_public_links = !allowed;
        let there = s.target.state.orgs.records.get_mut("new").unwrap();
        there.allow_public_links = allowed;
        let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
        assert!(s.target.state.public_link("k1").is_none());
        let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
        assert!(s.target.state.public_link("k1").is_none());
        let _landed = land(&mut s.target, "new", VISIT, true);
        let app = &s.target.state.apps.records["oa"];
        let there = s.target.state.orgs.records.get("new");
        let admits = app.access.admitting_link("k1", there, 1).is_some();
        assert_eq!(admits, allowed);
    }
}

/// Whether an organization lets its apps call out is its own setting: the target's holds for an app
/// that came, whatever the source's was or became meanwhile.
#[test]
fn the_targets_own_switch_for_outbound_calls_holds_for_an_app_that_moved_in() {
    for (org, off) in [("org", false), ("new", true)] {
        let mut s = shards();
        let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
        let side = if off { &mut s.target } else { &mut s.source };
        let turned = SystemCmd::SetEgress {
            org: org.into(),
            app: None,
            egress: false,
            actor: "alice".into(),
            consent: Value::Null,
            standing: None,
        };
        let _ok = side.run_unproven(turned).unwrap();
        let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
        let _landed = land(&mut s.target, "new", VISIT, true);
        let state = &s.target.state;
        let by = state.egress_off(&state.apps.records["oa"]);
        assert_eq!(by.is_some(), off);
    }
}

/// An app deleted in the target before root heard that it landed is deleted.
#[test]
fn an_app_deleted_as_soon_as_it_landed_is_deleted() {
    let mut s = shards();
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    s.mirror();
    assert_eq!(s.root.state.apps.moved_in["oa"], VISIT);
    let _landed = land(&mut s.target, "new", VISIT, true);
    let _ok = (s.target.run_unproven(delete_app("oa", "alice"))).unwrap();
    s.mirror();
    assert_eq!(s.named(), None);
    assert!(s.root.state.apps.moved_in.is_empty());
}

/// A target that holds root's own record of an app it was handed, as one founded again from root's
/// copy does, reports it, so that deleting the app deletes it.
#[test]
fn a_target_seeded_with_the_app_root_was_handed_reports_it() {
    let mut s = shards();
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    s.mirror();
    s.target = shards().target;
    let app = s.root.state.apps.records["oa"].clone();
    let _new = s.target.state.apps.records.insert("oa".into(), app);
    s.mirror();
    assert!(s.root.state.apps.moved_in.is_empty());
    let _ok = (s.target.run_unproven(delete_app("oa", "alice"))).unwrap();
    s.mirror();
    assert_eq!(s.named(), None);
}

/// Root's note of who let an app go outlives the source: another organization under its id, which
/// knows nothing of the move, does not undo it. It ends once the target reported the app.
#[test]
fn root_notes_by_which_move_an_app_came_until_the_target_reports_it() {
    let mut s = shards();
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    s.mirror();
    let mut again = shards().source;
    let _gone = again.state.apps.records.remove("oa");
    s.source = again;
    assert!(!settle(&mut s.source, "org", VISIT));
    s.mirror();
    assert_eq!(s.root.state.apps.moved_in["oa"], VISIT);
    let _landed = land(&mut s.target, "new", VISIT, true);
    s.mirror();
    assert_eq!(s.named(), Some("new"));
    assert!(s.root.state.apps.moved_in.is_empty());
    assert_eq!(s.target.state.apps.moved_in["oa"], VISIT);

    let judged = judge(&s.target, &mut s.source, RETURN).unwrap();
    let _ok = s.target.run_unproven(release(&judged, "org")).unwrap();
    assert!(s.target.state.apps.moved_in.is_empty());
}

/// Once a move is settled as not released, its release changes nothing whenever it comes: late,
/// twice, or after the app went away and came back.
#[test]
fn a_settled_move_is_never_released() {
    let mut s = shards();
    // Whatever its note says, an app that is here was not let go.
    let _note = (s.source.state.apps.moved_out).insert(
        "oa".into(),
        MovedOut::By {
            to: "new".into(),
            nonce: VISIT.into(),
        },
    );
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    assert!(!settle(&mut s.source, "org", VISIT));
    let late = s.source.run_unproven(release(&judged, "new"));
    assert_eq!(late.unwrap_err(), CHANGED_WHILE_MOVING);
    assert_eq!(land(&mut s.target, "new", VISIT, false), Value::Null);

    s.move_there();
    let back = judge(&s.target, &mut s.source, RETURN).unwrap();
    let _ok = s.target.run_unproven(release(&back, "org")).unwrap();
    assert!(s.target.run_unproven(release(&back, "org")).is_err());
    let _landed = land(&mut s.source, "org", RETURN, true);
    assert!(s.source.state.apps.moved_out.is_empty(), "it is back");
    s.mirror();
    assert_eq!(s.named(), Some("org"));
    let late = s.source.run_unproven(release(&judged, "new"));
    assert_eq!(late.unwrap_err(), CHANGED_WHILE_MOVING);
    assert!(!settle(&mut s.source, "org", VISIT));
}

/// A move is settled the same by its own request and by the pass beside it, in any order, and a
/// landing meant for a move that ended does nothing to a later one.
#[test]
fn a_move_settled_twice_ends_the_same() {
    let mut s = shards();
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    assert!(settle(&mut s.source, "org", VISIT));
    let first = land(&mut s.target, "new", VISIT, true);
    let app = json!(s.target.state.apps.records["oa"]);
    assert!(settle(&mut s.source, "org", VISIT));
    let again = land(&mut s.target, "new", VISIT, true);
    assert_eq!(
        (&again["org"], &again["grants"]),
        (&first["org"], &first["grants"])
    );
    assert_eq!(json!(s.target.state.apps.records["oa"]), app);

    let _back = judge(&s.target, &mut s.source, RETURN).unwrap();
    for released in [true, false] {
        assert_eq!(land(&mut s.source, "org", VISIT, released), Value::Null);
        assert!(s.source.state.apps.waiting_moves.contains_key("oa"));
    }
}

/// While a move of an app waits, the target takes no other move of it.
#[test]
fn a_target_takes_one_move_of_an_app_at_a_time() {
    let mut s = shards();
    let _judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let second = judge(&s.source, &mut s.target, RETURN);
    assert_eq!(second.unwrap_err(), MOVE_WAITS);
    assert_eq!(s.target.state.apps.waiting_moves["oa"].judged.nonce, VISIT);
    let _dropped = land(&mut s.target, "new", VISIT, false);
    let _judged = judge(&s.source, &mut s.target, RETURN).unwrap();
}

/// Of two moves of an app to two organizations, the source lets it go once.
#[test]
fn an_app_goes_to_one_of_two_targets() {
    let mut s = shards();
    let mut other = moving().0;
    *other.state.cluster_version = Some(cluster_version::supported().into());
    let _gone = other.state.orgs.records.remove("org");
    let _gone = other.state.apps.records.remove("oa");
    let first = judge(&s.source, &mut s.target, VISIT).unwrap();
    let second = judge(&s.source, &mut other, RETURN).unwrap();
    let _ok = s.source.run_unproven(release(&first, "new")).unwrap();
    assert!(s.source.run_unproven(release(&second, "third")).is_err());
    assert!(!settle(&mut s.source, "org", RETURN));
    assert!(settle(&mut s.source, "org", VISIT));
}

/// An app that went away and came back is gone once it is deleted, and stays gone.
#[test]
fn an_app_that_came_back_stays_deleted() {
    let mut s = shards();
    s.move_there();
    let back = judge(&s.target, &mut s.source, RETURN).unwrap();
    let _ok = s.target.run_unproven(release(&back, "org")).unwrap();
    s.mirror();
    let _landed = land(&mut s.source, "org", RETURN, true);
    s.mirror();
    assert_eq!(s.named(), Some("org"));
    let _ok = s.source.run_unproven(delete_app("oa", "alice")).unwrap();
    for _ in 0..2 {
        s.mirror();
        assert_eq!(s.named(), None);
    }
}

/// The source notes every app it let go to a target that waits for it, however many there are.
#[test]
fn a_source_keeps_the_note_of_every_app_it_let_go() {
    let mut s = shards();
    for i in 0..100 {
        let _prev =
            (s.source.state.apps.moved_out).insert(format!("app{i}"), MovedOut::To("new".into()));
    }
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let mut bare = release(&judged, "new");
    if let SystemCmd::ReleaseApp { judged, .. } = &mut bare {
        *judged = None;
    }
    let _ok = s.source.run_unproven(bare).unwrap();
    assert_eq!(s.source.state.apps.moved_out.len(), 101);
}

/// A move is of its cluster version: one that waits below it, or that does not from it on, is
/// refused.
#[test]
fn a_move_waits_from_its_cluster_version_on() {
    let mut s = shards();
    *s.target.state.cluster_version = Some("1.0.13".into());
    let early = judge(&s.source, &mut s.target, VISIT).unwrap_err();
    let mut cmd = move_app("oa", "new", "alice", true, Value::Null);
    if let SystemCmd::MoveApp { app, source, .. } = &mut cmd {
        *app = Some(Box::new(s.source.state.apps.records["oa"].clone()));
        *source = Some(Box::new(s.source.state.orgs.records["org"].clone()));
    }
    *s.target.state.cluster_version = Some("1.0.14".into());
    let late = s.target.run_unproven(cmd).unwrap_err();
    assert_eq!(early, late);
    assert!(!s.target.state.apps.records.contains_key("oa"));
}

/// A move settles by its own id: a note another move left answers for that one alone.
#[test]
fn a_note_answers_for_its_own_move() {
    let mut s = shards();
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    assert!(!settle(&mut s.source, "org", RETURN));
    assert!(settle(&mut s.source, "org", VISIT));
}

/// An app whose mover lost the role lands with its owner where they are a member of the target.
#[test]
fn an_app_keeps_an_owner_who_is_a_member_of_the_target() {
    let mut s = shards();
    let there = s.target.state.orgs.records.get_mut("new").unwrap();
    let _prev = there.members.insert("zoe".into(), OrgRole::Owner);
    let _prev = there.members.insert("alice".into(), OrgRole::Admin);
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let demote = SystemCmd::SetOrgRole {
        org: "new".into(),
        account: "alice".into(),
        role: OrgRole::Member,
        actor: "zoe".into(),
        consent: Value::Null,
        member: None,
    };
    let _ok = s.target.run_unproven(demote).unwrap();
    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    let landed = land(&mut s.target, "new", VISIT, true);
    assert_eq!(landed["added"], json!([]));
    assert_eq!(s.target.state.apps.records["oa"].owner, "alice");
}

/// What a member of the target keeps while a move waits, they keep as it lands.
#[test]
fn a_command_that_takes_nothing_away_changes_nothing_of_a_waiting_move() {
    let mut s = shards();
    let _judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let waiting = |s: &Shards| json!(s.target.state.apps.waiting_moves["oa"]);
    let before = waiting(&s);
    let create = SystemCmd::SetOrgMetadata {
        org: "new".into(),
        metadata: json!({ "a": 1 }),
        actor: "alice".into(),
    };
    let _ok = s.target.run_unproven(create).unwrap();
    assert_eq!(waiting(&s), before);
}

/// A target is not handed to a joint account while a move waits in it.
#[test]
fn a_target_with_a_waiting_move_goes_to_no_joint_account() {
    let mut s = shards();
    let there = s.target.state.orgs.records.get_mut("new").unwrap();
    there.default_capabilities = 0;
    for t in there.teams.values_mut() {
        t.default_capabilities = None;
    }
    let _judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let rule = crate::types::JointRule {
        members: [("alice".to_owned(), true), ("bob".to_owned(), true)].into(),
        threshold: 2,
        salt: "c2FsdHNhbHRzYWx0c2FsdA".into(),
    };
    let id = rule.id();
    let joint = crate::types::Account::joint(id.clone(), "both".into(), 0, rule);
    let _new = s.target.state.accounts.records.insert(id.clone(), joint);
    let hand = SystemCmd::SetOrgRole {
        org: "new".into(),
        account: id,
        role: OrgRole::Owner,
        actor: "alice".into(),
        consent: Value::Null,
        member: None,
    };
    let refused = s.target.run_unproven(hand.clone()).unwrap_err().to_string();
    assert!(refused.contains("moving into it"), "{refused}");
    let _dropped = land(&mut s.target, "new", VISIT, false);
    let _ok = s.target.run_unproven(hand).unwrap();
}

/// Each step of a move is judged where its organization lives, whatever root names by then.
#[test]
fn a_moves_steps_go_to_the_organization_they_name() {
    let mut s = shards();
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let keep = SystemCmd::KeepApp {
        org: "org".into(),
        app_id: "oa".into(),
        nonce: VISIT.into(),
    };
    let land = SystemCmd::LandApp {
        org: "new".into(),
        app_id: "oa".into(),
        nonce: VISIT.into(),
        released: true,
    };
    for named in ["org", "new"] {
        s.root.state.apps.records.get_mut("oa").unwrap().org = named.into();
        for (cmd, org) in [
            (release(&judged, "new"), "org"),
            (keep.clone(), "org"),
            (land.clone(), "new"),
        ] {
            let on = cmd.tenant_in(&s.root.state);
            assert_eq!(on.as_deref(), Some(org), "{cmd:?}, root names {named}");
        }
    }
}

/// A landing in an organization that is gone is refused, and the move waits on.
#[test]
fn an_app_lands_in_no_organization_that_is_gone() {
    let mut s = shards();
    let _judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let _gone = s.target.state.orgs.records.remove("new");
    let land = SystemCmd::LandApp {
        org: "new".into(),
        app_id: "oa".into(),
        nonce: VISIT.into(),
        released: true,
    };
    assert!(s.target.run_unproven(land).is_err());
    assert!(s.target.state.apps.waiting_moves.contains_key("oa"));
    assert!(!s.target.state.apps.records.contains_key("oa"));
}

/// The source lets an app go only with its manager's consent to that very move.
#[test]
fn a_release_of_a_judged_move_needs_its_consent() {
    let (mut m, mut alice, _bob) = moving();
    *m.state.cluster_version = Some(cluster_version::supported().into());
    m.state.apps.records.get_mut("oa").unwrap().owner = "alice".into();
    let mut target = moving().0;
    *target.state.cluster_version = Some(cluster_version::supported().into());
    let _gone = target.state.orgs.records.remove("org");
    let _gone = target.state.apps.records.remove("oa");
    let judged = judge(&m, &mut target, VISIT).unwrap();
    needs_consent(
        &mut m,
        &mut alice,
        ("oa", "__move"),
        &super::move_app_args("new", true),
        &super::move_app_args("new", false),
        |c| {
            let mut cmd = release(&judged, "new");
            if let SystemCmd::ReleaseApp { consent, .. } = &mut cmd {
                *consent = c;
            }
            cmd
        },
    );
    assert!(!m.state.apps.records.contains_key("oa"));
}

/// A move that waits carries the app and its source: one without them is refused.
#[test]
fn a_move_waits_only_with_the_record_it_was_judged_on() {
    for (without_app, without_source) in [(true, false), (false, true)] {
        let mut s = shards();
        let mut cmd = move_app("oa", "new", "alice", true, Value::Null);
        if let SystemCmd::MoveApp {
            app, source, waits, ..
        } = &mut cmd
        {
            *app = Some(Box::new(s.source.state.apps.records["oa"].clone()));
            *source = Some(Box::new(s.source.state.orgs.records["org"].clone()));
            *waits = true;
            if without_app {
                *app = None;
            }
            if without_source {
                *source = None;
            }
        }
        // It would route to the source, which holds both.
        let there = s.target.state.orgs.records["new"].clone();
        let _new = s.source.state.orgs.records.insert("new".into(), there);
        assert!(s.source.run_unproven(cmd).is_err());
        assert!(s.source.state.apps.waiting_moves.is_empty());
    }
}

/// Root names the moves that wait in an organization, and deletes neither side of one: the target
/// until the move ended, the source until the app is the target's or the move ended.
#[test]
fn neither_side_of_a_move_is_deleted_under_it() {
    let delete = |org: &str| SystemCmd::DeleteOrg {
        org: org.into(),
        actor: "alice".into(),
        consent: Value::Null,
        at: 0,
    };
    let refused = |s: &mut Shards, org: &str| {
        assert_eq!(s.root.run_unproven(delete(org)).unwrap_err(), AN_APP_MOVES);
    };
    for released in [true, false] {
        let mut s = shards();
        s.mirror();
        let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
        s.mirror();
        let named = json!(s.root.state.orgs.records["new"].arriving);
        assert_eq!(named, json!({ VISIT: "oa" }));
        refused(&mut s, "new");
        refused(&mut s, "org");
        if released {
            let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
            refused(&mut s, "org");
            s.mirror();
            refused(&mut s, "new");
            let _ok = s.root.run_unproven(delete("org")).unwrap();
            assert_eq!(s.named(), Some("new"));
        }
        let _ended = land(&mut s.target, "new", VISIT, released);
        assert!(s.target.state.orgs.records["new"].arriving.is_empty());
        s.mirror_of("new");
        assert!(s.root.state.orgs.records["new"].arriving.is_empty());
        let _ok = s.root.run_unproven(delete("new")).unwrap();
        assert_eq!(s.named(), (!released).then_some("org"));
    }
}

/// A report of the target from before a move waited in it is refused once another was applied, so
/// it takes no move off root's list, also where the target's log is behind what root counted.
#[test]
fn a_report_from_before_a_move_takes_nothing_off_the_list() {
    for counted in [0, 1_000] {
        let mut s = shards();
        s.mirror();
        let _set = s.root.state.mirrored.insert("new".into(), counted);
        let there = s.target.state.orgs.records.get_mut("new").unwrap();
        there.name = "Renamed".into();
        let held_up = s.report("new", counted + 1);
        let behind = s.report("new", 7);
        let _judged = judge(&s.source, &mut s.target, VISIT).unwrap();
        let through = if counted == 0 { 9 } else { 8 };
        let listing = s.report("new", through);
        let _ok = s.root.run_unproven(listing).unwrap();
        for late in [held_up, behind] {
            assert!(s.root.run_unproven(late).is_err());
        }
        let named = &s.root.state.orgs.records["new"].arriving;
        assert!(named.contains_key(VISIT), "{counted}");
    }
}

/// An app is let go again only once its organization reported it to root: until then root could
/// not hand it on.
#[test]
fn an_app_that_came_by_a_move_is_let_go_once_root_heard_of_it() {
    let mut s = shards();
    s.mirror();
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let may = |s: &Shards, from, to, nonce| s.root.state.may_let_go("oa", from, to, nonce);
    assert!(!may(&s, "org", "new", VISIT), "root does not name the move");
    s.mirror();
    assert!(may(&s, "org", "new", VISIT));
    assert!(!may(&s, "new", "new", VISIT), "nor another source");
    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    s.mirror_of("org");
    let _landed = land(&mut s.target, "new", VISIT, true);

    let back = judge(&s.target, &mut s.source, RETURN).unwrap();
    s.mirror_of("org");
    assert!(!may(&s, "new", "org", RETURN), "root has not heard of it");
    s.mirror_of("new");
    assert!(may(&s, "new", "org", RETURN));
    let _ok = s.target.run_unproven(release(&back, "org")).unwrap();
    s.mirror();
    let _landed = land(&mut s.source, "org", RETURN, true);
    s.mirror();
    assert_eq!(s.named(), Some("org"));
}

/// Numbers in no order, the same ones for a seed.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

impl Shards {
    fn group_of(&mut self, org: &str) -> &mut SystemMachine {
        if org == "org" {
            &mut self.source
        } else {
            &mut self.target
        }
    }

    /// Ends the move that waits in `org`, as its leader's pass does (`Node::end_move`).
    fn end_waiting(&mut self, org: &str, log: &mut Vec<String>) {
        let waits = self.group_of(org).state.apps.waiting_moves.get("oa");
        let Some(judged) = waits.map(|w| w.judged.clone()) else {
            return;
        };
        let (nonce, from) = (judged.nonce, judged.app.org);
        let handed = self.root.state.apps.moved_in.get("oa") == Some(&nonce);
        let known = handed || self.named() == Some(org);
        let released = if known {
            handed
        } else {
            settle(self.group_of(&from), &from, &nonce)
        };
        if released && self.named() != Some(org) {
            self.mirror_of(&from);
            if self.named() != Some(org) {
                return;
            }
        }
        let _landed = land(self.group_of(org), org, &nonce, released);
        log.push(format!("end {nonce} in {org}, released: {released}"));
    }
}

/// Moves, reports, ends and a deletion of one app in the order `seed` gives; then everything is
/// reported and ended.
fn moves_in_the_order_of(seed: u64) -> Result<(), String> {
    let mut s = shards();
    s.mirror();
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut asked: Option<(SystemCmd, String, String, String)> = None;
    let (mut moves, mut deleted, mut log) = (0, false, Vec::new());
    for _ in 0..40 {
        let Some(from) = s.named().map(str::to_owned) else {
            break;
        };
        let to = if from == "org" { "new" } else { "org" };
        match dice.below(12) {
            0..=2 => {
                let source = s.group_of(&from).state.clone();
                let Some(app) = source.apps.records.get("oa").cloned() else {
                    continue;
                };
                moves += 1;
                let id = format!("m{moves}");
                let mut cmd = move_app("oa", to, "alice", true, Value::Null);
                if let SystemCmd::MoveApp {
                    app: record,
                    source: home,
                    waits: apart,
                    nonce,
                    ..
                } = &mut cmd
                {
                    *record = Some(Box::new(app));
                    *home = Some(Box::new(source.orgs.records[&from].clone()));
                    *apart = true;
                    nonce.clone_from(&id);
                }
                if let Ok(answer) = s.group_of(to).run_unproven(cmd) {
                    let judged = Some(serde_json::from_value(answer).unwrap());
                    let let_go = SystemCmd::ReleaseApp {
                        app_id: "oa".into(),
                        to_org: to.into(),
                        actor: "alice".into(),
                        consent: Value::Null,
                        bring_members: true,
                        judged,
                    };
                    log.push(format!("{id} from {from} to {to}"));
                    asked = Some((let_go, from, to.into(), id));
                }
            }
            3 | 4 => {
                let Some((let_go, source, target, id)) = asked.take() else {
                    continue;
                };
                if s.root.state.may_let_go("oa", &source, &target, &id) {
                    let done = s.group_of(&source).run_unproven(let_go).is_ok();
                    log.push(format!("{source} lets go by {id}: {done}"));
                } else {
                    asked = Some((let_go, source, target, id));
                }
            }
            5 => s.end_waiting("org", &mut log),
            6 => s.end_waiting("new", &mut log),
            7 | 8 => {
                s.mirror_of("org");
                log.push("org reports".into());
            }
            9 => {
                s.mirror_of("new");
                log.push("new reports".into());
            }
            10 => asked = None,
            _ if dice.below(6) == 0 => {
                let done = (s.group_of(&from).run_unproven(delete_app("oa", "alice"))).is_ok();
                deleted |= done;
                log.push(format!("deleted in {from}: {done}"));
            }
            _ => {}
        }
    }
    log.push("settled".into());
    for _ in 0..8 {
        s.mirror();
        s.end_waiting("org", &mut log);
        s.end_waiting("new", &mut log);
    }
    s.mirror();
    let named = s.named().map(str::to_owned);
    let mut holds = Vec::new();
    let mut waits = false;
    for org in ["org", "new"] {
        let apps = &s.group_of(org).state.apps;
        waits |= !apps.waiting_moves.is_empty();
        holds.extend(apps.records.contains_key("oa").then(|| org.to_owned()));
    }
    let right = match &named {
        None => deleted && holds.is_empty(),
        Some(org) => !deleted && holds == [org.as_str()],
    };
    if right && !waits {
        return Ok(());
    }
    let log = log.join("\n  ");
    Err(format!(
        "seed {seed}: held by {holds:?}, root names {named:?}, waits: {waits}\n  {log}"
    ))
}

/// Whatever the order of its moves, their ends and the reports to root, an app ends in the one
/// organization root names, or nowhere once deleted.
#[test]
fn an_app_ends_in_one_organization_whatever_the_order() {
    let wrong = (1..=300).filter_map(|seed| moves_in_the_order_of(seed).err());
    let wrong: Vec<String> = wrong.collect();
    let shortest = wrong.iter().min_by_key(|w| w.len());
    assert!(
        wrong.is_empty(),
        "{} of 300: {}",
        wrong.len(),
        shortest.unwrap()
    );
}

/// A target seeded again from root's copy knows which apps root was handed, so one deleted there
/// before its first report is deleted.
#[test]
fn a_target_seeded_again_knows_what_root_was_handed() {
    let mut s = shards();
    let judged = judge(&s.source, &mut s.target, VISIT).unwrap();
    let _ok = s.source.run_unproven(release(&judged, "new")).unwrap();
    s.mirror();
    let root = &s.root.state;
    let seed = SystemCmd::SeedTenant {
        org: Box::new(root.orgs.records["new"].clone()),
        members: Vec::new(),
        app_groups_from: 0,
        apps: vec![root.apps.records["oa"].clone()],
        moved_in: (*root.apps.moved_in).clone(),
    };
    s.target = shards().target;
    let _gone = s.target.state.orgs.records.remove("new");
    let _ok = s.target.run_unproven(seed).unwrap();
    let _ok = (s.target.run_unproven(delete_app("oa", "alice"))).unwrap();
    s.mirror();
    assert_eq!(s.named(), None);
}

/// `inst`, created before its package's releases were installed, upgraded from `p@1.0.0` to
/// `p@1.1.0`, then restored to the bundle of `p@1.0.0`, on cluster version `version`. `upgrades`:
/// who upgrades the package's instances.
fn restored_to_an_earlier_release(version: &str, upgrades: &str) -> SystemMachine {
    let (_key, signer) = publisher_key(41);
    let mut m = publishing(&signer, upgrades);
    *m.state.cluster_version = Some(version.into());
    register(&mut m, 1, "replica");
    for release in m
        .state
        .packages
        .records
        .get_mut("p")
        .unwrap()
        .versions
        .values_mut()
    {
        release.installed_at = 5;
    }
    let first = json!({ "package": "p", "version": "1.0.0" });
    instance_of(&mut m, "inst", "b1", first);
    let _prev = m.state.packages.publishers.insert(
        signer,
        serde_json::from_value(
            json!({ "org": "pub", "boundAt": 1, "boundBy": "pam", "generation": 1 }),
        )
        .unwrap(),
    );
    let up = upgrade_to("inst", "cora", "b2", Some(("p", "1.1.0")));
    let _ok = m.run_unproven(up).unwrap();
    let source = crate::types::RestoreSource {
        name: "b".into(),
        sha256: String::new(),
        index: 1,
    };
    let restore = SystemCmd::RestoreApp {
        left: None,
        use_backup_secrets: false,
        app_id: "inst".into(),
        replicas: vec![1],
        bundle: "b1".into(),
        compute_bundle: None,
        source,
        proof: Value::Null,
    };
    let out = m.run_unproven(restore).unwrap();
    let finish = SystemCmd::FinishRestore {
        app_id: "inst".into(),
        group: out["group"].as_u64().unwrap(),
        secrets_confirmed: false,
    };
    let _ok = m.run_unproven(finish).unwrap();
    m
}

/// An app restored to an earlier release of its package, installed after the app was created, runs
/// that release, so its next upgrade is classified.
#[test]
fn an_app_restored_to_an_earlier_release_of_its_package_is_upgraded_again() {
    let version = crate::system::cluster_version::supported();
    let mut m = restored_to_an_earlier_release(version, "owner");
    let mut up = upgrade_to("inst", "cora", "b2", Some(("p", "1.1.0")));
    if let SystemCmd::UpgradeApp { class, .. } = &mut up {
        *class = Some(green());
    }
    let _ok = m.run_unproven(up).unwrap();
}

/// Its publisher, not its organization, still says which nodes may hold it, and it is still moved to
/// a release that its publisher governs.
#[test]
fn an_app_restored_to_an_earlier_release_keeps_its_publisher() {
    let version = crate::system::cluster_version::supported();
    let mut m = restored_to_an_earlier_release(version, "publisher");
    let again = m.run_unproven(upgrade_to("inst", "cora", "b2", Some(("p", "1.1.0"))));
    let app = &m.state.apps.records["inst"];
    let may_hold = |release| m.state.release_may_hold(app, Some(release));
    assert_eq!((may_hold("2.0.0"), may_hold("1.9.0")), (true, false));
    let _ok = again.unwrap();
}

/// Below its cluster version every node leaves the release out, and an app of another package whose
/// WASM a release ships too never passes to that release's publisher.
#[test]
fn a_restore_names_a_release_only_where_every_node_does_and_never_another_packages() {
    use crate::system::cluster_version::Feature;
    let before = Feature::CompressedSystemBackups.since();
    let m = restored_to_an_earlier_release(before, "publisher");
    assert_eq!(m.state.apps.records["inst"].release, None);

    let mut m = restored_to_an_earlier_release(Feature::RestoredReleases.since(), "publisher");
    let app = m.state.apps.records.get_mut("inst").unwrap();
    let other = json!({ "package": "q", "version": "1.0.0" });
    app.release = Some(serde_json::from_value(other).unwrap());
    assert_eq!(
        super::super::apps::release_restored(&m.state, &m.state.apps.records["inst"], "b1"),
        None
    );
}

/// What the operator signs about an app is good in one organization: used there, or expired by that
/// organization's time, it applies nowhere the app moves to.
#[test]
fn a_statement_about_an_app_is_good_in_one_organization_only() {
    let mut s = shards();
    for m in [&mut s.root, &mut s.source, &mut s.target] {
        *m.state.fleet.operator_key = Some(operator_signer().1);
        *m.state.governance = Some(all(Authority::Operator));
        for id in 1..=4 {
            if m.state.replica_node(&id).is_none() {
                register(m, id, "replica");
            }
        }
        let record = json!({ "hash": "b2", "size": 1, "uploadedBy": "alice" });
        let record = serde_json::from_value(record).unwrap();
        let _prev = m.state.packages.bundles.insert("b2".into(), record);
        if let Some(app) = m.state.apps.records.get_mut("oa") {
            app.replicas = vec![1, 2, 3];
        }
    }
    let begin = |m: &SystemMachine, replicas: &[u64], proof: &Value| {
        let app = &m.state.apps.records["oa"];
        SystemCmd::SetReplicas {
            app_id: "oa".into(),
            replicas: replicas.to_vec(),
            step: Some(MoveStep::Begin {
                org: app.org.clone(),
                epoch: app.replicas_epoch,
            }),
            proof: proof.clone(),
        }
    };
    let finish = |replicas: &[u64], proof: &Value| SystemCmd::SetReplicas {
        app_id: "oa".into(),
        replicas: replicas.to_vec(),
        step: Some(MoveStep::Finish),
        proof: proof.clone(),
    };
    let upgrade = |bundle: &str, proof: &Value| SystemCmd::UpgradeApp {
        compute_bundle: None,
        app_id: "oa".into(),
        bundle: bundle.into(),
        by_operator: true,
        actor: "operator".into(),
        at: 0,
        run: None,
        consent: proof.clone(),
        release: None,
        class: None,
        auto: false,
        restore_point: None,
        group: None,
    };
    let sign = |org: &str, method: &str, mut args: Value, at: u64| {
        args["org"] = json!(org);
        signed_until(("oa", method, &args), at + DAY, at)
    };
    let moved =
        |org: &str, to: [u64; 3], at| sign(org, "__set_replicas", json!({ "replicas": to }), at);
    let upgraded = |org: &str, bundle: &str, at| {
        let args = json!({ "bundle": bundle, "migrate": null });
        sign(org, "__upgrade", args, at)
    };
    let app = s.source.state.apps.records["oa"].clone();
    let (group, now) = (app.group, app.bundle.as_str());
    let args = json!({ "backup": "7.2.x.snap", "sha256": "ab", "index": 7, "unproven": false,
        "group": group, "replicas": [2, 1, 3], "bundle": "b1", "computeBundle": null,
        "useBackupSecrets": false });
    let unused = sign("org", "__restore_app", args, TAKEN);
    let mut restore = signed_restore("b1", None, &Value::Null);
    if let SystemCmd::RestoreApp { app_id, proof, .. } = &mut restore {
        (*app_id, *proof) = ("oa".into(), unused);
    }

    let later = TAKEN + 2 * DAY;
    let (first, second) = (
        moved("org", [1, 2, 4], TAKEN),
        moved("org", [1, 2, 3], later),
    );
    let (to_b2, to_now) = (upgraded("org", "b2", TAKEN), upgraded("org", now, later));
    let m = &mut s.source;
    let begins = begin(m, &[1, 2, 3, 4], &first);
    let _ok = m.run(begins).unwrap();
    let _ok = m.run(finish(&[1, 2, 4], &first)).unwrap();
    let _ok = m.run(upgrade("b2", &to_b2)).unwrap();
    let begins = begin(m, &[1, 2, 4, 3], &second);
    let _ok = m.run(begins).unwrap();
    let _ok = m.run(finish(&[1, 2, 3], &second)).unwrap();
    let _ok = m.run(upgrade(now, &to_now)).unwrap();
    let begins = begin(m, &[1, 2, 3, 4], &first);
    for used in [begins, upgrade("b2", &to_b2), restore.clone()] {
        let refused = m.run(used).unwrap_err();
        assert_eq!(refused, crate::system::OPERATOR_STATEMENT_EXPIRED);
    }

    // One begun here ends where the app moves to.
    let third = moved("org", [1, 2, 4], later);
    let begins = begin(m, &[1, 2, 3, 4], &third);
    let _ok = m.run(begins).unwrap();
    s.move_there();
    let m = &mut s.target;
    let _ok = m.run(finish(&[1, 2, 4], &third)).unwrap();
    let begins = begin(m, &[1, 2, 4], &first);
    for old in [begins, upgrade("b2", &to_b2), restore] {
        let refused = m.run(old.clone()).map_err(|e| e.to_string());
        let another = Err("the consent is for another change".to_owned());
        assert_eq!(refused, another, "{old:?}");
    }
    // One that names the organization it is in now applies.
    let here = moved("new", [1, 2, 3], TAKEN);
    let begins = begin(m, &[1, 2, 3, 4], &here);
    let _ok = m.run(begins).unwrap();
    let _ok = m.run(upgrade("b2", &upgraded("new", "b2", TAKEN))).unwrap();
}
