//! Release approvals, release deadlines and outbound approvals: the [`super::super::approvals`]
//! area.

use super::*;

/// An outbound approval approves the prefixes of the newest release its approver reads, from
/// the logged version that brings private releases: another organization's private newer
/// release neither blocks it nor lends it its prefixes; one with none it reads is a missing
/// package. An entry logged below that version approves the newest release's, as it did.
#[test]
fn an_outbound_approval_takes_the_newest_release_its_approver_reads() {
    use super::cluster_version::Feature;
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_authorized(account("alice")).unwrap();
    let _prev = m
        .state
        .orgs
        .records
        .insert("org".into(), org(&[("alice", "owner")], &[], &[]));
    let release = |version: &str, visibility: &str, prefix: &str| {
        json!({
            "version": version, "mpk": version, "mpkSize": 1, "source": "upload",
            "services": { "": format!("b-{version}") }, "installedBy": "bob",
            "installedAt": 1, "visibility": visibility, "orgs": ["elsewhere"],
            "outbound": [prefix]
        })
    };
    let _prev = m.state.packages.records.insert(
        "p".into(),
        serde_json::from_value(json!({
            "name": "p", "signerId": "did:key:z", "owner": "bob", "versions": {
                "1.0.0": release("1.0.0", "public", "https://open.example/"),
                "2.0.0": release("2.0.0", "private", "https://secret.example/"),
            }
        }))
        .unwrap(),
    );
    let outbound = SystemCmd::SetOutboundApproval {
        scope: ReleaseScope::Org { org: "org".into() },
        package: "p".into(),
        selection: calimero_primitives::outbound::OutboundSelection::Manifest,
        replace: false,
        actor: "alice".into(),
        consent: Value::Null,
        standings: Vec::new(),
        reads_version: None,
        at_sign_in: None,
    };
    let mut old = SystemMachine {
        state: m.state.clone(),
        ..Default::default()
    };
    let got = old.run_unproven(outbound.clone()).unwrap();
    assert_eq!(
        got["approval"]["prefixes"],
        json!(["https://secret.example/"]),
        "as it applied"
    );

    *m.state.cluster_version = Some(Feature::PrivateReleases.since().to_owned());
    let got = m.run_unproven(outbound.clone()).unwrap();
    assert_eq!(
        got["approval"]["prefixes"],
        json!(["https://open.example/"])
    );
    let v1 = m
        .state
        .packages
        .records
        .get_mut("p")
        .unwrap()
        .versions
        .get_mut("1.0.0")
        .unwrap();
    v1.visibility = Some(super::Visibility::Private);
    assert_eq!(m.run_unproven(outbound), Err("no such package".into()));
}

/// A decision applies only with its actor's passkey
/// consent over exactly that decision, and only once.
#[test]
fn a_decision_applies_with_its_makers_consent_once() {
    let (mut m, mut alice, mut bob) = two_accounts();
    let args = json!({ "version": "2.0.0" });
    for (why, c) in [
        ("none", serde_json::Value::Null),
        ("an assertion alone, as before", {
            let mut c = consent(&mut alice, "org:p-alice", "__approve_release", &args);
            c["assertion"].take()
        }),
        (
            "bob's passkey",
            consent(&mut bob, "org:p-alice", "__approve_release", &args),
        ),
        (
            "bob's subject",
            consent(&mut alice, "org:p-bob", "__approve_release", &args),
        ),
        (
            "a withdrawal",
            consent(&mut alice, "org:p-alice", "__withdraw_release", &args),
        ),
        (
            "another release",
            consent(
                &mut alice,
                "org:p-alice",
                "__approve_release",
                &json!({ "version": "3.0.0" }),
            ),
        ),
    ] {
        assert!(m.run(approve_with("alice", "2.0.0", c)).is_err(), "{why}");
    }
    assert_eq!(m.state.orgs.records[&p("alice")].approved_releases.len(), 1);

    let real = consent(&mut alice, "org:p-alice", "__approve_release", &args);
    let _ok = m.run(approve_with("alice", "2.0.0", real.clone())).unwrap();
    assert!(m.state.orgs.records[&p("alice")]
        .approved_releases
        .contains("2.0.0"));
    // Withdrawn, then the old consent logged again: refused.
    let w = consent(&mut alice, "org:p-alice", "__withdraw_release", &args);
    let _ok = m
        .run(SystemCmd::SetReleaseApproval {
            scope: ReleaseScope::Org { org: p("alice") },
            version: "2.0.0".into(),
            approved: false,
            actor: "alice".into(),
            consent: w,
            standing: None,
        })
        .unwrap();
    assert_eq!(
        m.run(approve_with("alice", "2.0.0", real)).unwrap_err(),
        "that consent was used already"
    );
    assert!(!m.state.orgs.records[&p("alice")]
        .approved_releases
        .contains("2.0.0"));
}

/// Past a release's deadline, a scope whose newest approved release is
/// older creates, upgrades and installs nothing; one that approved it is
/// untouched, and approving lifts the stop at once. Judged at the time
/// each command carries, so replicas and replays agree.
#[test]
fn a_release_deadline_stops_new_work_until_the_release_is_approved() {
    use super::{PackageVersion, OPERATOR};
    const T: u64 = 1_000;
    let mut m = SystemMachine::default();
    let _ok = m.run_unproven(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob"] {
        let _ok = m.run_unproven(account(who)).unwrap();
        if let Some(o) = m.state.orgs.records.get_mut(&p(who)) {
            let _new = o.approved_releases.insert("2.0.0".into());
        }
    }
    let mut a = org(&[("alice", "owner")], &[], &["2.0.0"]);
    a.org_id = "a".into();
    let mut b = org(&[("bob", "owner")], &[], &["2.0.0", "2.1.0"]);
    b.org_id = "b".into();
    let _prev = m.state.orgs.records.insert("a".into(), a);
    let _prev = m.state.orgs.records.insert("b".into(), b);
    for hash in ["b1", "b2"] {
        let _prev = m.state.packages.bundles.insert(
            hash.into(),
            serde_json::from_value(json!({ "hash": hash, "size": 1, "uploadedBy": "alice" }))
                .unwrap(),
        );
    }
    let app = |id: &str, org: &str, owner: &str, at: u64| SystemCmd::CreateApp {
        app: Box::new(
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 0, "bundle": "b1", "owner": owner,
                "org": org, "grants": [{ "kind": "org" }], "replicas": [1], "createdAt": at
            }))
            .unwrap(),
        ),
        org: None,
        unit_offer: None,
        offers_only: false,
    };
    let upgrade = |id: &str, actor: &str, at: u64| SystemCmd::UpgradeApp {
        compute_bundle: None,
        app_id: id.into(),
        bundle: "b2".into(),
        by_operator: false,
        actor: actor.into(),
        at,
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
    let install = |by: &str, version: &str, at: u64| SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: serde_json::from_value::<PackageVersion>(json!({
            "version": version, "mpk": version, "mpkSize": 1, "source": "upload",
            "services": { "": "b1" }, "installedBy": by, "installedAt": at
        }))
        .unwrap(),
    };
    let _ok = m.run_unproven(app("old", "a", "alice", 1)).unwrap();

    // The operator announces 2.1.0's deadline; closed input first.
    for bad in ["latest", "", &"9".repeat(80)] {
        assert!(m
            .run_unproven(SystemCmd::SetReleaseDeadline {
                version: bad.into(),
                after: Some(T),
                proof: serde_json::Value::Null,
            })
            .is_err());
    }
    let _ok = m
        .run_unproven(SystemCmd::SetReleaseDeadline {
            version: "2.1.0".into(),
            after: Some(T),
            proof: serde_json::Value::Null,
        })
        .unwrap();

    // Before it, everything goes on.
    let _ok = m.run_unproven(app("early", "a", "alice", T - 1)).unwrap();
    let _ok = m.run_unproven(upgrade("old", "alice", T - 1)).unwrap();
    let _ok = m.run_unproven(install("alice", "1.0.0", T - 1)).unwrap();
    assert!(!m.state.retired("2.0.0", T - 1));

    // From it, the organization that has not approved 2.1.0 starts nothing.
    let refused = |r: Result<serde_json::Value, super::Rejection>| {
        let e = r.unwrap_err();
        assert!(e.is_deadline() && e.message().contains("2.1.0"), "{e}");
    };
    refused(m.run_unproven(app("late", "a", "alice", T)));
    refused(m.run_unproven(upgrade("old", "alice", T)));
    refused(m.run_unproven(install("alice", "1.1.0", T)));
    assert!(m.state.apps.records.contains_key("old"), "its apps stay");
    assert_eq!(m.state.stalled_for("a", T).unwrap().release, "2.1.0");
    assert!(m.state.retired("2.0.0", T) && !m.state.retired("2.1.0", T));

    // The organization that approved it is unaffected.
    let _ok = m.run_unproven(app("theirs", "b", "bob", T)).unwrap();
    // So is the operator's install, and the approval itself.
    let _ok = m.run_unproven(install(OPERATOR, "1.2.0", T)).unwrap();

    // Approving 2.1.0 lifts it at once.
    let _ok = m.run_unproven(approve("a", "2.1.0", "alice")).unwrap();
    let _ok = m.run_unproven(app("late", "a", "alice", T)).unwrap();
    let _ok = m.run_unproven(upgrade("old", "alice", T)).unwrap();

    // A later deadline names the newest release not approved.
    let _ok = m
        .run_unproven(SystemCmd::SetReleaseDeadline {
            version: "2.2.0".into(),
            after: Some(T + 10),
            proof: serde_json::Value::Null,
        })
        .unwrap();
    assert!(m.state.stalled_for("a", T + 9).is_none());
    assert_eq!(m.state.stalled_for("b", T + 10).unwrap().release, "2.2.0");
    // Lifted by the operator: gone.
    let _ok = m
        .run_unproven(SystemCmd::SetReleaseDeadline {
            version: "2.2.0".into(),
            after: None,
            proof: serde_json::Value::Null,
        })
        .unwrap();
    assert!(m.state.stalled_for("b", T + 10).is_none());
}
