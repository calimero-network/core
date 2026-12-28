//! Release approvals, release deadlines and outbound approvals: the [`super::super::approvals`]
//! area.

use super::*;

/// An outbound approval approves the prefixes of the newest release its approver reads:
/// another organization's private newer release neither blocks it nor lends it its
/// prefixes; one with none it reads is a missing package.
#[test]
fn an_outbound_approval_takes_the_newest_release_its_approver_reads() {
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
            "services": { "": format!("b-{version}") }, "partSizes": { format!("b-{version}"): 1 }, "installedBy": "bob",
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
    v1.visibility = super::Visibility::Private;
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
        join: None,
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
        class: None,
        auto: false,
        restore_point: None,
    };
    let install = |by: &str, version: &str, at: u64| {
        SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: serde_json::from_value::<PackageVersion>(json!({
            "version": version, "mpk": version, "mpkSize": 1, "visibility": "public", "source": "upload",
            "services": { "": "b1" }, "partSizes": { "b1": 1 }, "installedBy": by, "installedAt": at
        }))
        .unwrap(),
    }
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

/// The operator manages a package as its pinned signer, with its signature over exactly that
/// change: from then on no organization approves the package (`403 OPERATOR_MANAGED`), though
/// owners hold outbound approvals, the operator approves it at the cluster's scope, and an
/// app of it in any organization reads the operator's approval alone, never its own
/// organization's. Another signer, an unknown package, an unsigned or replayed change are
/// refused; stopping hands the package back to its organizations' approvals.
#[test]
fn only_the_operator_approves_a_package_it_manages_for_every_organization() {
    let mut m = SystemMachine::default();
    let _ok = m
        .run(SystemCmd::Genesis {
            governance: all(Authority::Owner),
            release: Some("2.0.0".into()),
            operator_key: Some(operator_signer().1),
            nodes: Vec::new(),
        })
        .unwrap();
    let _ok = m.run_unproven(account("alice")).unwrap();
    for id in ["org", "other"] {
        let _prev = m
            .state
            .orgs
            .records
            .insert(id.into(), org(&[("alice", "owner")], &[], &[]));
    }
    let _prev = m.state.packages.records.insert(
        "p".into(),
        serde_json::from_value(json!({
            "name": "p", "signerId": "did:key:z", "owner": "alice", "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": "00", "mpkSize": 1, "visibility": "public", "source": "upload",
                "services": { "": "b1" }, "partSizes": { "b1": 1 }, "outbound": ["https://api.example.com/v1/"],
                "installedBy": "alice", "installedAt": 0
            } }
        }))
        .unwrap(),
    );
    let app = |org: &str| -> crate::types::AppRecord {
        serde_json::from_value(json!({
            "appId": org, "name": org, "group": 2, "bundle": "b1", "owner": "alice",
            "org": org, "replicas": [1], "createdAt": 0
        }))
        .unwrap()
    };
    let outbound = |scope: ReleaseScope| SystemCmd::SetOutboundApproval {
        scope,
        package: "p".into(),
        selection: calimero_primitives::outbound::OutboundSelection::Manifest,
        replace: false,
        actor: "alice".into(),
        consent: Value::Null,
        standings: Vec::new(),
        reads_version: None,
        at_sign_in: None,
    };
    let in_org = || ReleaseScope::Org { org: "org".into() };
    let manage = |signer: &str, managed: bool| {
        let args = crate::system::managed_package_args("p", signer, managed);
        SystemCmd::SetManagedPackage {
            package: "p".into(),
            signer: signer.into(),
            managed,
            proof: signed("cluster", "__manage_package", &args),
        }
    };
    let approved = |m: &SystemMachine, org: &str| {
        m.state
            .outbound_approval(&app(org), ("p", "did:key:z"))
            .map(|a| a.prefixes.clone())
    };
    let prefixes = Some(vec!["https://api.example.com/v1/".to_owned()]);

    // Unmanaged: the organization approves, the operator does not.
    let _ok = m.run_unproven(outbound(in_org())).unwrap();
    assert_eq!(approved(&m, "org"), prefixes);
    assert_eq!(
        m.run_unproven(outbound(ReleaseScope::Cluster)).unwrap_err(),
        "this cluster's outbound hosts are approved by each app's owner"
    );

    // Refused: another signer, an unknown package, no signature, a signature over another
    // change.
    assert_eq!(
        m.run(manage("did:key:other", true)).unwrap_err(),
        "the package's releases are signed by another signer"
    );
    let mut unknown = manage("did:key:z", true);
    if let SystemCmd::SetManagedPackage { package, .. } = &mut unknown {
        *package = "q".into();
    }
    assert!(m.run(unknown).is_err(), "signed for another package");
    let mut unsigned = manage("did:key:z", true);
    if let SystemCmd::SetManagedPackage { proof, .. } = &mut unsigned {
        *proof = Value::Null;
    }
    assert!(m.run(unsigned).is_err());
    let mut other_change = manage("did:key:z", true);
    if let SystemCmd::SetManagedPackage { managed, .. } = &mut other_change {
        *managed = false;
    }
    assert!(m.run(other_change).is_err(), "signed for managing it");
    assert!(m.state.approvals.managed_packages.is_empty());

    // Managed: the organization's approval no longer reaches its app, no organization
    // approves it, and the operator's approval covers an app of it in every organization.
    let set = manage("did:key:z", true);
    let got = m.run(set.clone()).unwrap();
    assert_eq!(got, json!({ "managedPackages": { "p": "did:key:z" } }));
    assert!(m.run(set).is_err(), "a signature applies once");
    assert!(m.state.operator_manages_package("p"));
    assert_eq!(approved(&m, "org"), None);
    let refused = m.run_unproven(outbound(in_org())).unwrap_err();
    assert_eq!(refused, crate::system::OPERATOR_MANAGED);
    assert_eq!(refused.answered().status, 403);
    let _ok = m.run_unproven(outbound(ReleaseScope::Cluster)).unwrap();
    assert_eq!(approved(&m, "org"), prefixes);
    assert_eq!(approved(&m, "other"), prefixes);

    // Its signer changed: no longer the package managed.
    m.state.packages.records.get_mut("p").unwrap().signer_id = "did:key:new".into();
    assert!(!m.state.operator_manages_package("p"));
    m.state.packages.records.get_mut("p").unwrap().signer_id = "did:key:z".into();

    // Stopped: the organizations' approvals again, and the operator's no longer applies.
    let got = m.run(manage("did:key:z", false)).unwrap();
    assert_eq!(got, json!({ "managedPackages": {} }));
    assert_eq!(approved(&m, "org"), prefixes);
    assert_eq!(approved(&m, "other"), None);
    assert_eq!(
        m.run_unproven(outbound(ReleaseScope::Cluster)).unwrap_err(),
        "this cluster's outbound hosts are approved by each app's owner"
    );
}

/// At most [`MAX_MANAGED_PACKAGES`](crate::system::MAX_MANAGED_PACKAGES) packages are managed
/// at once; managing one already managed again takes no room.
#[test]
fn the_operator_manages_a_bounded_number_of_packages() {
    let mut m = SystemMachine::default();
    let _ok = m.run_unproven(genesis(all(Authority::Owner))).unwrap();
    let max = crate::system::MAX_MANAGED_PACKAGES;
    for i in 0..=max {
        let _prev = m.state.packages.records.insert(
            format!("p{i}"),
            serde_json::from_value(
                json!({ "name": format!("p{i}"), "signerId": "did:key:z", "owner": "alice", "versions": {} }),
            )
            .unwrap(),
        );
    }
    let manage = |i: usize| SystemCmd::SetManagedPackage {
        package: format!("p{i}"),
        signer: "did:key:z".into(),
        managed: true,
        proof: Value::Null,
    };
    for i in 0..max {
        let _ok = m.run_unproven(manage(i)).unwrap();
    }
    assert_eq!(
        m.run_unproven(manage(max)).unwrap_err(),
        "too many managed packages; stop managing one first"
    );
    let _ok = m.run_unproven(manage(0)).unwrap();
}

/// The operator's signed names replace each other whole, and a name that is no plain label,
/// or as long as a generated host's, is refused with nothing changed.
#[test]
fn the_operator_names_apps_with_one_signed_map() {
    use crate::system::{HOST_LABEL_CHARS, MAX_APP_NAMES};
    let mut m = SystemMachine::default();
    let _ok = m
        .run(SystemCmd::Genesis {
            governance: all(Authority::Owner),
            release: Some("2.0.0".into()),
            operator_key: Some(operator_signer().1),
            nodes: Vec::new(),
        })
        .unwrap();
    let of = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, package)| ((*name).to_owned(), (*package).to_owned()))
            .collect()
    };
    let set = |names: &BTreeMap<String, String>| SystemCmd::SetAppNames {
        names: names.clone(),
        proof: signed("cluster", "__app_names", &json!({ "names": names })),
    };

    let both = of(&[("chat", "com.a.chat"), ("my-crm2", "com.a.crm")]);
    let first = set(&both);
    assert_eq!(m.run(first.clone()).unwrap(), json!({ "names": both }));
    assert!(m.run(first).is_err(), "a signature applies once");
    let one = of(&[("chat", "com.b.chat")]);
    let _ok = m.run(set(&one)).unwrap();
    assert_eq!(m.state.packages.app_names.clone().into_inner(), one);

    let mut other = set(&both);
    if let SystemCmd::SetAppNames { names, .. } = &mut other {
        let _evil = names.insert("sign".into(), "com.evil".into());
    }
    assert!(m.run(other).is_err(), "signed for other names");
    let unsigned = SystemCmd::SetAppNames {
        names: both,
        proof: Value::Null,
    };
    assert!(m.run(unsigned).is_err());

    let generated = "a".repeat(HOST_LABEL_CHARS);
    let long = "a".repeat(64);
    for name in ["", "Chat", "a.b", "-a", "a-", "a_b", &generated, &long] {
        assert!(m.run(set(&of(&[(name, "com.a")]))).is_err(), "{name:?}");
    }
    for package in ["", "com a"] {
        assert!(m.run(set(&of(&[("a", package)]))).is_err(), "{package:?}");
    }
    let names = |n: usize| -> BTreeMap<String, String> {
        (0..n)
            .map(|i| (format!("a{i}"), "com.a".to_owned()))
            .collect()
    };
    assert!(m.run(set(&names(MAX_APP_NAMES + 1))).is_err());
    assert_eq!(m.state.packages.app_names.clone().into_inner(), one);
    let _ok = m.run(set(&names(MAX_APP_NAMES))).unwrap();
}
