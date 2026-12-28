//! Releases and who may use them, publishers, package and app origins, site grants: the
//! [`super::super::packages`] area.

use super::*;

/// A release recorded before `installers` existed (system log entries and
/// snapshots are JSON) reads with none and writes back byte for byte as
/// before; installing the same release again records the new installer,
/// who then sees it, and the record restores from a snapshot with them.
#[test]
fn a_release_from_before_installers_reads_and_records_who_installs_it_again() {
    use super::{PackageVersion, OPERATOR};

    // `PackageVersion` as the previous release wrote it.
    let old = json!({
        "version": "1.0.0", "mpk": "ab", "mpkSize": 3, "source": "upload",
        "services": { "": "cd" }, "metadata": null, "outbound": [],
        "installedBy": "alice", "installedAt": 7,
    });
    let release: PackageVersion = serde_json::from_value(old.clone()).unwrap();
    assert!(release.installers.is_empty());
    assert_eq!(serde_json::to_value(&release).unwrap(), old);

    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob", "carol"] {
        let _ok = m.run_authorized(account(who)).unwrap();
    }
    let install = |by: &str| SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: PackageVersion {
            installed_by: by.into(),
            ..release.clone()
        },
    };
    let _ok = m.run_authorized(install("alice")).unwrap();
    let snapshot = serde_json::to_value(&m.state).unwrap();
    assert_eq!(snapshot["packages"]["p"]["versions"]["1.0.0"], old);
    let seen = |s: &SystemState, who: &str| {
        s.sees_release(&s.packages.records["p"].versions["1.0.0"], who)
    };
    assert!(seen(&m.state, "alice"));
    assert!(!seen(&m.state, "bob"), "another account, no shared org");
    assert!(!seen(&m.state, OPERATOR));

    // Installed again: by Bob (twice), then by the operator, which puts
    // it in the cluster's catalog; Alice stays first.
    let _ok = m.run_authorized(install("bob")).unwrap();
    let _ok = m.run_authorized(install("bob")).unwrap();
    assert!(seen(&m.state, "bob"));
    assert!(!seen(&m.state, "carol") && !seen(&m.state, OPERATOR));
    let _ok = m.run_authorized(install(OPERATOR)).unwrap();
    let v = &m.state.packages.records["p"].versions["1.0.0"];
    assert_eq!(v.installed_by, "alice");
    assert_eq!(
        v.installers.iter().collect::<Vec<_>>(),
        vec!["bob", OPERATOR]
    );
    assert!(seen(&m.state, OPERATOR) && seen(&m.state, "carol"));

    // Other bytes under the same version are still refused.
    let other = SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: PackageVersion {
            mpk: "ef".into(),
            installed_by: "carol".into(),
            ..release.clone()
        },
    };
    assert!(m.run_authorized(other).is_err());

    // A snapshot carries the installers; an old one restores without.
    let restored: SystemState =
        serde_json::from_value(serde_json::to_value(&m.state).unwrap()).unwrap();
    assert!(seen(&restored, "bob"));
    let old_state: SystemState = serde_json::from_value(snapshot).unwrap();
    assert!(old_state.packages.records["p"].versions["1.0.0"]
        .installers
        .is_empty());
    assert!(seen(&old_state, "alice") && !seen(&old_state, "bob"));
}

/// A private release is used by the members of the organizations it was installed for,
/// each install for another adding it, and by no one else, an installer or a reader of an
/// instance running it included; a public one by everyone, never private again.
#[test]
fn a_private_release_is_used_only_in_the_organizations_it_was_installed_for() {
    use super::{Visibility, NOT_AN_ORG_MEMBER};
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob", "carol", "dave"] {
        let _ok = m.run_authorized(account(who)).unwrap();
        own_org(&mut m, who);
    }
    // A (alice's) holds carol and dave as a guest; B (bob's) holds alice.
    let join = |m: &mut SystemMachine, org: &str, who: &str, role: OrgRole| {
        let _prev = m
            .state
            .orgs
            .records
            .get_mut(&p(org))
            .unwrap()
            .members
            .insert(who.into(), role);
    };
    join(&mut m, "alice", "carol", OrgRole::Member);
    join(&mut m, "alice", "dave", OrgRole::Guest);
    join(&mut m, "bob", "alice", OrgRole::Member);
    let install = |by: &str, orgs: &[&str], visibility: &str| SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: serde_json::from_value(json!({
            "version": "1.0.0", "mpk": "ab", "mpkSize": 1, "source": "registry",
            "services": { "": "b1" }, "installedBy": by, "installedAt": 1,
            "visibility": visibility, "orgs": orgs.iter().map(|o| p(o)).collect::<Vec<_>>(),
        }))
        .unwrap(),
    };
    assert_eq!(
        m.run_authorized(install("carol", &["bob"], "private")),
        Err(NOT_AN_ORG_MEMBER.into())
    );
    let _ok = m
        .run_authorized(install("alice", &["bob"], "private"))
        .unwrap();
    let seen = |m: &SystemMachine, who: &str| {
        m.state
            .sees_release(&m.state.packages.records["p"].versions["1.0.0"], who)
    };
    assert!(seen(&m, "alice") && seen(&m, "bob"));
    assert!(!seen(&m, "carol"), "sharing A with its installer is not B");
    assert!(!seen(&m, "dave") && !seen(&m, OPERATOR));

    // Carol reaches an instance of it: she reads the release it runs, never uses it.
    let app: crate::types::AppRecord = serde_json::from_value(json!({
        "appId": "x", "name": "x", "group": 2, "bundle": "b1", "owner": "bob",
        "org": p("bob"), "replicas": [1], "createdAt": 0, "grants": [{ "kind": "anyone" }],
        "release": { "package": "p", "version": "1.0.0" },
    }))
    .unwrap();
    let _prev = m.state.apps.records.insert("x".into(), app);
    let v = m.state.packages.records["p"].versions["1.0.0"].clone();
    assert!(m
        .state
        .may_reach_self(&m.state.apps.records["x"], Some("carol")));
    assert!(m.state.reads_release("p", &v, "carol") && !m.state.sees_release(&v, "carol"));
    assert!(!m.state.reads_release("p", &v, OPERATOR));

    // Installed again for A: A's members use it too, a guest does not.
    let _ok = m
        .run_authorized(install("alice", &["alice"], "private"))
        .unwrap();
    assert!(seen(&m, "carol") && !seen(&m, "dave"));
    // An installer who leaves loses it with the rest of the organization.
    for org in ["alice", "bob"] {
        let _gone = m
            .state
            .orgs
            .records
            .get_mut(&p(org))
            .unwrap()
            .members
            .remove("alice");
    }
    assert!(!seen(&m, "alice") && seen(&m, "carol") && seen(&m, "bob"));
    assert!(
        !m.state.sees_bundle("b1", "alice"),
        "its first installer, by hash"
    );

    // Served to anyone, it is public, and a private install never takes that back.
    let _ok = m.run_authorized(install("dave", &[], "public")).unwrap();
    let _ok = m
        .run_authorized(install("bob", &["bob"], "private"))
        .unwrap();
    let v = &m.state.packages.records["p"].versions["1.0.0"];
    assert_eq!(v.visibility, Some(Visibility::Public));
    assert!(seen(&m, "dave") && seen(&m, "alice"));
}

/// Reaching an instance of one package reads nothing of another package's release that
/// ships the same WASM at the same version: Bob runs public `notes@1.0.0`, never reads
/// Alice's private `secret@1.0.0`.
#[test]
fn reaching_an_instance_never_reads_another_packages_release_of_its_wasm() {
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob"] {
        let _ok = m.run_authorized(account(who)).unwrap();
        own_org(&mut m, who);
    }
    for (package, by, visibility) in [("secret", "alice", "private"), ("notes", "bob", "public")] {
        let _ok = m
            .run_authorized(SystemCmd::InstallPackage {
                package: package.into(),
                signer_id: "did:key:z".into(),
                release: serde_json::from_value(json!({
                    "version": "1.0.0", "mpk": package, "mpkSize": 1, "source": "registry",
                    "services": { "": "b1" }, "installedBy": by, "installedAt": 1,
                    "visibility": visibility, "orgs": [p(by)],
                }))
                .unwrap(),
            })
            .unwrap();
    }
    let app: crate::types::AppRecord = serde_json::from_value(json!({
        "appId": "x", "name": "x", "group": 2, "bundle": "b1", "owner": "bob",
        "org": p("bob"), "replicas": [1], "createdAt": 0,
        "release": { "package": "notes", "version": "1.0.0" },
    }))
    .unwrap();
    let _prev = m.state.apps.records.insert("x".into(), app);
    assert!(m.state.newest_read("notes", "bob", false).is_some());
    assert!(m.state.newest_read("secret", "bob", false).is_none());
}

/// A private release installed for no organization (its installer is in none) is its
/// installing accounts' alone; an install for an organization adds it, and from then on
/// the organization's members use it, an installer only while one.
#[test]
fn a_private_release_for_no_organization_is_its_installers_alone() {
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob", "carol"] {
        let _ok = m.run_authorized(account(who)).unwrap();
    }
    let install = |by: &str, orgs: &[String]| SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: serde_json::from_value(json!({
            "version": "1.0.0", "mpk": "ab", "mpkSize": 1, "source": "upload",
            "services": { "": "b1" }, "installedBy": by, "installedAt": 1,
            "visibility": "private", "orgs": orgs,
        }))
        .unwrap(),
    };
    let seen = |m: &SystemMachine, who: &str| {
        m.state
            .sees_release(&m.state.packages.records["p"].versions["1.0.0"], who)
    };
    let _ok = m.run_authorized(install("alice", &[])).unwrap();
    assert!(seen(&m, "alice"));
    assert!(!seen(&m, "bob") && !seen(&m, "carol") && !seen(&m, OPERATOR));
    let _ok = m.run_authorized(install("bob", &[])).unwrap();
    assert!(seen(&m, "bob") && !seen(&m, "carol"));

    own_org(&mut m, "carol");
    let _ok = m.run_authorized(install("carol", &[p("carol")])).unwrap();
    assert!(seen(&m, "carol"));
    assert!(
        !seen(&m, "alice") && !seen(&m, "bob"),
        "the organization's rule now"
    );
}

/// A package's first installer uninstalls (and manages the origins of) only the releases it
/// may use.
#[test]
fn an_uninstall_takes_only_the_releases_its_actor_may_use() {
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob"] {
        let _ok = m.run_authorized(account(who)).unwrap();
        own_org(&mut m, who);
    }
    let install =
        |by: &str, version: &str, visibility: &str, orgs: &[String]| SystemCmd::InstallPackage {
            package: "p".into(),
            signer_id: "did:key:z".into(),
            release: serde_json::from_value(json!({
                "version": version, "mpk": version, "mpkSize": 1, "source": "registry",
                "services": { "": format!("b-{version}") }, "installedBy": by,
                "installedAt": 1, "visibility": visibility, "orgs": orgs,
            }))
            .unwrap(),
        };
    let _ok = m
        .run_authorized(install("bob", "1.0.0", "public", &[]))
        .unwrap();
    let _ok = m
        .run_authorized(install("alice", "2.0.0", "private", &[p("alice")]))
        .unwrap();
    let uninstall = |version: Option<&str>| SystemCmd::UninstallPackage {
        package: "p".into(),
        version: version.map(str::to_owned),
        actor: "bob".into(),
    };

    assert_eq!(
        m.run_authorized(uninstall(Some("2.0.0"))),
        m.run_authorized(uninstall(Some("9.9.9")))
    );
    let gone = m.run_authorized(uninstall(None)).unwrap();
    assert_eq!(gone["removed"], json!(["1.0.0"]));
    assert!(m.state.packages.records["p"].versions.contains_key("2.0.0"));
    assert_eq!(
        m.run_authorized(uninstall(None)),
        Err("no such package".into())
    );
    // Nor does the first installer manage the origins of releases it may not use.
    assert!(!m.state.manages_package("p", "bob", None));
}

/// An app team is named, and a package named outright is found, only from the releases its
/// actor may use: a package with none answers as a missing one, and a team (by a scope or a
/// move) is named after the newest release the actor may use.
#[test]
fn an_app_team_reads_only_the_releases_its_actor_may_use() {
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_authorized(account("alice")).unwrap();
    for id in ["org", "dst"] {
        let mut o = org(&[("alice", "owner")], &[], &["2.0.0"]);
        id.clone_into(&mut o.org_id);
        let _prev = m.state.orgs.records.insert(id.into(), o);
    }
    let release = |version: &str, visibility: &str, name: &str| {
        json!({
            "version": version, "mpk": version, "mpkSize": 1, "source": "upload",
            "services": { "": format!("b-{version}") }, "installedBy": "bob",
            "installedAt": 1, "visibility": visibility, "orgs": ["elsewhere"],
            "metadata": { "name": name }
        })
    };
    for (package, versions) in [
        (
            "p",
            json!({ "1.0.0": release("1.0.0", "public", "Open"),
                    "2.0.0": release("2.0.0", "private", "Secret") }),
        ),
        (
            "q",
            json!({ "1.0.0": release("1.0.0", "private", "Hidden") }),
        ),
        ("r", json!({ "1.0.0": release("1.0.0", "public", "Other") })),
    ] {
        let _prev = m.state.packages.records.insert(
            package.into(),
            serde_json::from_value(json!({
                "name": package, "signerId": "did:key:z", "owner": "bob", "versions": versions
            }))
            .unwrap(),
        );
    }
    let _prev = m.state.packages.bundles.insert(
        "b-1.0.0".into(),
        serde_json::from_value(json!({
            "hash": "b-1.0.0", "size": 1, "uploadedBy": "bob",
            "package": { "package": "p", "version": "1.0.0" }
        }))
        .unwrap(),
    );
    let _prev = m.state.apps.records.insert(
        "a".into(),
        serde_json::from_value(json!({
            "appId": "a", "name": "a", "group": 5, "bundle": "b-1.0.0", "owner": "alice",
            "org": "org", "grants": [{ "kind": "org" }], "replicas": [1], "createdAt": 0,
            "release": { "package": "p", "version": "1.0.0" }
        }))
        .unwrap(),
    );
    let scope_in = |org: &str, package: &str| SystemCmd::ScopeApps {
        org: org.into(),
        apps: Some(vec![super::ScopeApp {
            package: package.into(),
            name: None,
            instances: Some(Vec::new()),
            join: None,
            keep: None,
            child_teams: None,
        }]),
        shared: None,
        nonce: package.into(),
        actor: "alice".into(),
        consent: Value::Null,
    };
    let scope = |package: &str| scope_in("org", package);
    // A target with an app team gives a moved app one of its own.
    let _ok = m.run_unproven(scope_in("dst", "r")).unwrap();
    let team_name = |m: &SystemMachine, org: &str, package: &str| {
        m.state.orgs.records[org]
            .app_team(package)
            .map(|t| t.name.clone())
    };

    assert_eq!(m.run_unproven(scope("q")), m.run_unproven(scope("missing")));
    assert_eq!(team_name(&m, "org", "q"), None);
    let _ok = m.run_unproven(scope("p")).unwrap();
    assert_eq!(team_name(&m, "org", "p").as_deref(), Some("Open"));
    let _ok = m
        .run_unproven(move_app("a", "dst", "alice", false, Value::Null))
        .unwrap();
    assert_eq!(team_name(&m, "dst", "p").as_deref(), Some("Open"));
}

/// A release recorded before `visibility` keeps the rule from before: whoever shares an
/// organization with an installer, or reaches an app of it, uses it. Its entry writes back
/// byte for byte; a private install of it again leaves that rule, a public one replaces it.
#[test]
fn a_release_recorded_before_visibility_keeps_the_rule_from_before() {
    use super::{PackageVersion, Visibility};
    let old = json!({
        "version": "1.0.0", "mpk": "ab", "mpkSize": 1, "source": "registry",
        "services": { "": "b1" }, "metadata": null, "outbound": [],
        "installedBy": "alice", "installedAt": 1,
    });
    let release: PackageVersion = serde_json::from_value(old.clone()).unwrap();
    assert!(release.visibility.is_none() && release.orgs.is_empty());
    assert_eq!(serde_json::to_value(&release).unwrap(), old);
    let entry = SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: release.clone(),
    };
    assert!(entry.features().is_empty());

    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob", "carol"] {
        let _ok = m.run_authorized(account(who)).unwrap();
        own_org(&mut m, who);
    }
    let _prev = m
        .state
        .orgs
        .records
        .get_mut(&p("alice"))
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Member);
    let _ok = m.run_authorized(raw_bundle("carol", "b1", 1)).unwrap();
    let _ok = m.run_authorized(entry).unwrap();
    assert_eq!(
        serde_json::to_value(&m.state.packages.records["p"].versions["1.0.0"]).unwrap(),
        old
    );
    assert!(
        m.state.sees_bundle("b1", "carol"),
        "its raw uploader, as before"
    );
    let seen = |m: &SystemMachine, who: &str| {
        m.state
            .sees_release(&m.state.packages.records["p"].versions["1.0.0"], who)
    };
    assert!(seen(&m, "alice") && seen(&m, "bob") && !seen(&m, "carol"));
    let pins = |m: &SystemMachine, signer: &str| {
        let module = &m.state.packages.records["p"];
        let orgs = BTreeSet::new();
        m.state.may_pin(
            module,
            &module.versions["1.0.0"],
            "bob",
            signer,
            Some(&orgs),
        )
    };
    assert!(
        !pins(&m, "did:key:other"),
        "bob sees it, but another signer's release never pins it"
    );
    assert!(pins(&m, "did:key:z"), "its own signer's does");
    assert!(m.state.sees_release_from(
        &m.state.packages.records["p"].versions["1.0.0"],
        "carol",
        true
    ));

    let again = |visibility: Visibility| SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: PackageVersion {
            installed_by: "bob".into(),
            visibility: Some(visibility),
            orgs: [p("bob")].into(),
            ..release.clone()
        },
    };
    let _ok = m.run_authorized(again(Visibility::Private)).unwrap();
    let v = &m.state.packages.records["p"].versions["1.0.0"];
    assert!(v.visibility.is_none() && seen(&m, "bob"));
    let _ok = m.run_authorized(again(Visibility::Public)).unwrap();
    assert!(seen(&m, "carol"));
    assert!(!m.state.sees_release_from(
        &PackageVersion {
            visibility: Some(Visibility::Private),
            ..release
        },
        "carol",
        true
    ));
}

/// A release's compute component is recorded as the compute part of its service: no app
/// runs it, the app's record carries it next to `bundle` on create and upgrade, and
/// uninstalling the release takes it with the service.
#[test]
fn a_compute_component_is_recorded_beside_its_service_and_never_run_as_an_app() {
    use super::{BundleSource, PackageVersion};
    use calimero_bundle::UpgradeAuthority;
    use serde_json::Value;
    use std::collections::{BTreeMap, BTreeSet};
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_authorized(account("alice")).unwrap();
    own_org(&mut m, "alice");
    let release = |version: &str, main: &str, job: Option<&str>| SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: PackageVersion {
            components: Default::default(),
            version: version.into(),
            mpk: format!("mpk{version}"),
            mpk_size: 1,
            source: BundleSource::Upload,
            services: BTreeMap::from([(String::new(), main.to_owned())]),
            compute: job
                .map(|j| BTreeMap::from([(String::new(), j.to_owned())]))
                .unwrap_or_default(),
            compute_methods: BTreeMap::new(),
            part_sizes: BTreeMap::new(),
            metadata: Value::Null,
            outbound: Vec::new(),
            secrets: BTreeMap::new(),
            uses: BTreeMap::new(),
            installed_by: "alice".into(),
            installed_at: 0,
            installers: BTreeSet::new(),
            upgrades: UpgradeAuthority::Owner,
            lineage: calimero_bundle::Lineage::Free,
            frontend_connect: Vec::new(),
            frontend_embed: Vec::new(),
            bytes_egress: false,
            min_runtime_version: None,
            instance_org: None,
            guests: None,
            visibility: None,
            orgs: BTreeSet::new(),
        },
    };
    let _ok = m
        .run_authorized(release("1.0.0", "m1", Some("j1")))
        .unwrap();
    let _ok = m.run_authorized(release("1.1.0", "m2", None)).unwrap();
    let s = &m.state;
    assert!(s.packages.bundles["j1"].package.as_ref().unwrap().compute);
    assert!(!s.packages.bundles["m1"].package.as_ref().unwrap().compute);
    assert!(s.is_compute_bundle("j1") && !s.is_compute_bundle("m1"));
    assert!(!s.sees_bundle("j1", "alice") && s.sees_bundle("m1", "alice"));
    assert!(s.ships_compute("m1", Some("j1")) && s.ships_compute("m1", None));
    assert!(!s.ships_compute("m2", Some("j1")) && !s.ships_compute("m1", Some("m1")));

    let e = m
        .run_unproven(instance("bad", "alice", "j1", None))
        .unwrap_err();
    assert!(e.message().contains("compute component"), "{e}");
    let with_compute = |id: &str, compute: &str| {
        SystemCmd::CreateApp {
        app: Box::new(
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 0, "bundle": "m1", "owner": "alice", "org": p("alice"),
                "replicas": [1], "createdAt": 10, "computeBundle": compute,
            }))
            .unwrap(),
        ),
        org: None,
        unit_offer: None,
        join: None,
    }
    };
    let e = m.run_unproven(with_compute("bad", "j2")).unwrap_err();
    assert!(e.message().contains("not shipped"), "{e}");
    let _ok = m.run_unproven(with_compute("app", "j1")).unwrap();
    assert_eq!(
        m.state.apps.records["app"].compute_bundle.as_deref(),
        Some("j1")
    );

    let upgrade = |bundle: &str, compute: Option<&str>| SystemCmd::UpgradeApp {
        compute_bundle: compute.map(str::to_owned),
        app_id: "app".into(),
        bundle: bundle.into(),
        by_operator: false,
        actor: "alice".into(),
        at: 0,
        run: None,
        consent: Value::Null,
        release: None,
        class: None,
        auto: false,
        restore_point: None,
        group: None,
    };
    let e = m.run_unproven(upgrade("j1", None)).unwrap_err();
    assert!(e.message().contains("compute component"), "{e}");
    let e = m.run_unproven(upgrade("m2", Some("j1"))).unwrap_err();
    assert!(e.message().contains("not shipped"), "{e}");
    assert_eq!(m.state.apps.records["app"].bundle, "m1");
    let _ok = m.run_unproven(upgrade("m2", None)).unwrap();
    assert_eq!(m.state.apps.records["app"].compute_bundle, None);

    let uninstall = |version: &str| SystemCmd::UninstallPackage {
        package: "p".into(),
        version: Some(version.into()),
        actor: "alice".into(),
    };
    let _ok = m.run_unproven(uninstall("1.0.0")).unwrap();
    assert!(
        !m.state.packages.bundles.contains_key("m1")
            && !m.state.packages.bundles.contains_key("j1")
    );
}

/// A release with a compute component counts each part's own size against the bundle
/// quota, not the whole `.mpk` once per part.
#[test]
fn a_compute_release_is_charged_each_parts_own_size() {
    use super::{BundleSource, PackageVersion};
    use calimero_bundle::UpgradeAuthority;
    use serde_json::Value;
    use std::collections::{BTreeMap, BTreeSet};
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_authorized(account("alice")).unwrap();
    own_org(&mut m, "alice");
    m.state.fleet.quotas.max_bundle_bytes_per_account = 37;
    let release = |version: &str, main: &str, job: &str| SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: PackageVersion {
            components: Default::default(),
            version: version.into(),
            mpk: format!("mpk{version}"),
            mpk_size: 40,
            source: BundleSource::Upload,
            services: BTreeMap::from([(String::new(), main.to_owned())]),
            compute: BTreeMap::from([(String::new(), job.to_owned())]),
            compute_methods: BTreeMap::new(),
            part_sizes: BTreeMap::from([(main.to_owned(), 30), (job.to_owned(), 7)]),
            metadata: Value::Null,
            outbound: Vec::new(),
            secrets: BTreeMap::new(),
            uses: BTreeMap::new(),
            installed_by: "alice".into(),
            installed_at: 0,
            installers: BTreeSet::new(),
            upgrades: UpgradeAuthority::Owner,
            lineage: calimero_bundle::Lineage::Free,
            frontend_connect: Vec::new(),
            frontend_embed: Vec::new(),
            bytes_egress: false,
            min_runtime_version: None,
            instance_org: None,
            guests: None,
            visibility: None,
            orgs: BTreeSet::new(),
        },
    };
    let _ok = m.run_authorized(release("1.0.0", "m1", "j1")).unwrap();
    assert_eq!(m.state.packages.bundles["m1"].size, 30);
    assert_eq!(m.state.packages.bundles["j1"].size, 7);
    let e = m.run_authorized(release("1.1.0", "m2", "j2")).unwrap_err();
    assert!(e.message().contains("quota exceeded"), "{e}");
}

/// An uninstall that would remove a compute component an app still runs is refused, like
/// one that would remove its main component.
#[test]
fn a_release_whose_compute_component_an_app_still_uses_is_not_uninstalled() {
    use super::{BundleSource, PackageVersion};
    use calimero_bundle::UpgradeAuthority;
    use serde_json::Value;
    use std::collections::{BTreeMap, BTreeSet};
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_authorized(account("alice")).unwrap();
    own_org(&mut m, "alice");
    let install = |version: &str, main: &str, job: &str| SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: PackageVersion {
            components: Default::default(),
            version: version.into(),
            mpk: format!("mpk{version}"),
            mpk_size: 1,
            source: BundleSource::Upload,
            services: BTreeMap::from([(String::new(), main.to_owned())]),
            compute: BTreeMap::from([(String::new(), job.to_owned())]),
            compute_methods: BTreeMap::new(),
            part_sizes: BTreeMap::new(),
            metadata: Value::Null,
            outbound: Vec::new(),
            secrets: BTreeMap::new(),
            uses: BTreeMap::new(),
            installed_by: "alice".into(),
            installed_at: 0,
            installers: BTreeSet::new(),
            upgrades: UpgradeAuthority::Owner,
            lineage: calimero_bundle::Lineage::Free,
            frontend_connect: Vec::new(),
            frontend_embed: Vec::new(),
            bytes_egress: false,
            min_runtime_version: None,
            instance_org: None,
            guests: None,
            visibility: None,
            orgs: BTreeSet::new(),
        },
    };
    let _ok = m.run_authorized(install("1.0.0", "m1", "j1")).unwrap();
    let _ok = m.run_authorized(install("1.1.0", "m1", "j2")).unwrap();
    // The app runs the main component both releases share, and the first one's compute.
    let app = SystemCmd::CreateApp {
        app: Box::new(
            serde_json::from_value(json!({
                "appId": "app", "name": "app", "group": 0, "bundle": "m1", "owner": "alice", "org": p("alice"),
                "replicas": [1], "createdAt": 10, "computeBundle": "j1",
            }))
            .unwrap(),
        ),
        org: None,
        unit_offer: None,
        join: None,
    };
    let _ok = m.run_unproven(app).unwrap();
    let uninstall = |version: &str| SystemCmd::UninstallPackage {
        package: "p".into(),
        version: Some(version.into()),
        actor: "alice".into(),
    };
    let e = m.run_unproven(uninstall("1.0.0")).unwrap_err();
    assert!(e.message().contains("still runs"), "{e}");
    assert!(m.state.packages.bundles.contains_key("j1"));
    let _ok = m.run_unproven(uninstall("1.1.0")).unwrap();
    assert!(
        m.state.packages.bundles.contains_key("m1") && !m.state.packages.bundles.contains_key("j2")
    );
}

/// A package signing key bound to an organization makes it the
/// publisher: its approved releases then govern every instance of the
/// key's packages, its customers' included (a raw bundle stays its
/// owner's). The binding is the key's own signature over this cluster,
/// the organization and the key's generation, checked at apply, proposed
/// by an `APPROVE_RELEASES` holder there; binding again takes a new
/// signature, and an old one is never replayed.
#[test]
fn a_publisher_approves_the_releases_of_every_instance_of_its_packages() {
    use crate::types::caps::APPROVE_RELEASES;
    let (key, signer) = publisher_key(7);
    let (other, _) = publisher_key(8);
    let mut m = publishing(&signer, "owner");
    *m.state.cluster_version = Some("1.0.2".into());
    let inst = |m: &SystemMachine| m.state.apps.records["inst"].clone();
    let rawapp = |m: &SystemMachine| m.state.apps.records["rawapp"].clone();
    assert_eq!(
        m.state.approved_releases(&inst(&m)),
        Some(&m.state.orgs.records["cust"].approved_releases),
        "unbound: the owner's set"
    );

    // Forged or misplaced bindings are refused at apply.
    for (cmd, why) in [
        (
            bind(&other, &signer, ("pub", "pub"), 0, "pam"),
            "another key",
        ),
        (
            bind(&key, &signer, ("pub", "cust"), 0, "pam"),
            "signed for another org",
        ),
        (
            bind(&key, &signer, ("pub", "pub"), 1, "pam"),
            "a generation ahead",
        ),
        (
            bind(&key, &signer, ("pub", "pub"), 0, "bob"),
            "a member without the capability",
        ),
        (
            bind(&key, &signer, ("pub", "pub"), 0, "cora"),
            "an outsider",
        ),
    ] {
        assert!(m.run_unproven(cmd).is_err(), "{why}");
    }
    let mut cluster = bind(&key, &signer, ("pub", "pub"), 0, "pam");
    if let SystemCmd::BindPublisher { cluster: c, .. } = &mut cluster {
        *c = "another".into();
    }
    assert!(
        m.run_unproven(cluster).is_err(),
        "signed for another cluster"
    );
    assert!(m.state.packages.publishers.is_empty());

    // A member granted APPROVE_RELEASES binds it.
    if let Some(o) = m.state.orgs.records.get_mut("pub") {
        let _prev = o.capabilities.insert("bob".into(), APPROVE_RELEASES);
    }
    let _ok = m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 0, "bob"))
        .unwrap();
    assert_eq!(
        m.state.publisher_of(m.state.governing_release(&inst(&m))),
        Some(&"pub".to_owned())
    );
    assert_eq!(m.state.binding_generation(&signer), 1);
    assert_eq!(
        m.state.approved_releases(&inst(&m)),
        Some(&m.state.orgs.records["pub"].approved_releases)
    );
    assert_eq!(
        m.state.approved_releases(&rawapp(&m)),
        Some(&m.state.orgs.records["cust"].approved_releases),
        "a raw bundle stays its owner's"
    );

    // The customer approving a release changes nothing for the instance;
    // the publisher approving it does.
    let _ok = m.run_unproven(approve("cust", "2.1.0", "cora")).unwrap();
    assert!(!m.state.release_may_hold(&inst(&m), Some("2.1.0")));
    assert!(m.state.release_may_hold(&rawapp(&m), Some("2.1.0")));
    let _ok = m.run_unproven(approve("pub", "2.1.0", "pam")).unwrap();
    assert!(m.state.release_may_hold(&inst(&m), Some("2.1.0")));

    // Deadlines judge the instance on its publisher's set.
    let _ok = m
        .run_unproven(SystemCmd::SetReleaseDeadline {
            version: "2.2.0".into(),
            after: Some(10),
            proof: serde_json::Value::Null,
        })
        .unwrap();
    let _ok = m.run_unproven(approve("cust", "2.2.0", "cora")).unwrap();
    let create = |id: &str, bundle: &str| SystemCmd::CreateApp {
        app: Box::new(
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 0, "bundle": bundle, "owner": "cora",
                "org": "cust", "grants": [{ "kind": "org" }], "replicas": [1], "createdAt": 10
            }))
            .unwrap(),
        ),
        org: None,
        unit_offer: None,
        join: None,
    };
    let e = m.run_unproven(create("second", "b1")).unwrap_err();
    assert!(e.is_deadline(), "{e}");
    let _ok = m.run_unproven(create("raw2", "raw")).unwrap();
    let _ok = m.run_unproven(approve("pub", "2.2.0", "pam")).unwrap();
    let _ok = m.run_unproven(create("second", "b1")).unwrap();

    // Rebinding: the old signature is spent; the key signs the next generation, and only
    // for the organization it is bound to.
    assert!(m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 0, "pam"))
        .is_err());
    assert!(m
        .run_unproven(bind(&key, &signer, ("cust", "cust"), 0, "cora"))
        .is_err());
    assert!(m
        .run_unproven(bind(&key, &signer, ("cust", "cust"), 1, "cora"))
        .is_err());
    assert_eq!(
        m.state.publisher_of(m.state.governing_release(&inst(&m))),
        Some(&"pub".to_owned())
    );
    let _ok = m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 1, "pam"))
        .unwrap();
    assert_eq!(m.state.binding_generation(&signer), 2);
}

/// A binding is checked against this cluster's own name, never the one
/// the command names: a key's genuine signature for another cluster
/// binds nothing here.
#[test]
fn a_binding_signed_for_another_cluster_binds_nothing_here() {
    let (key, signer) = publisher_key(7);
    let mut m = publishing(&signer, "owner");
    let elsewhere = bind_on("another", &key, &signer, ("pub", "pub"), 0, "pam");
    assert!(m.run_unproven(elsewhere).is_err());
    assert!(m.state.packages.publishers.is_empty());
    assert_eq!(m.state.binding_generation(&signer), 0);
    let _ok = m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 0, "pam"))
        .unwrap();
    assert_eq!(
        m.state.publisher_of_signer(&signer),
        Some(&"pub".to_owned())
    );
}

/// A package's manifest says `publisher` or `owner` upgrades its
/// instances; either way an instance's upgrades are its organization's
/// owner's and admins', the customer's, never the publisher's. The
/// declaration only loosens toward owners, at install and at upgrade.
#[test]
fn a_packages_instances_are_upgraded_by_their_organization_whatever_it_declares() {
    use super::PackageVersion;
    let (key, signer) = publisher_key(9);
    let mut m = publishing(&signer, "publisher");
    let inst = |m: &SystemMachine| m.state.apps.records["inst"].clone();
    let may = |m: &SystemMachine, who: &str| m.state.may_upgrade(&inst(m), who);
    let expected = [
        ("pam", false),
        ("bob", false),
        ("cora", true),
        ("dan", false),
    ];
    for (who, may_it) in expected {
        assert_eq!(may(&m, who), may_it, "{who}");
    }
    let _ok = m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 0, "pam"))
        .unwrap();
    for (who, may_it) in expected {
        assert_eq!(may(&m, who), may_it, "{who}, its key bound");
    }
    let upgrade = |actor: &str, bundle: &str| SystemCmd::UpgradeApp {
        compute_bundle: None,
        app_id: "inst".into(),
        bundle: bundle.into(),
        by_operator: false,
        actor: actor.into(),
        at: 0,
        run: None,
        consent: serde_json::Value::Null,
        release: None,
        class: None,
        auto: false,
        restore_point: None,
        group: None,
    };
    assert!(
        m.run_unproven(upgrade("pam", "b2")).is_err(),
        "the publisher may not"
    );
    let _ok = m.run_unproven(upgrade("cora", "b2")).unwrap();

    // Releases: publisher first, then owner, never back.
    let install = |version: &str, upgrades: &str| SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: signer.clone(),
        release: serde_json::from_value::<PackageVersion>(json!({
            "version": version, "mpk": version, "mpkSize": 1, "source": "upload",
            "services": { "": format!("h{version}") }, "installedBy": "pam",
            "installedAt": 0, "upgrades": upgrades
        }))
        .unwrap(),
    };
    let _ok = m.run_unproven(install("1.2.0", "owner")).unwrap();
    assert!(
        m.run_unproven(install("1.3.0", "publisher")).is_err(),
        "back to the publisher"
    );
    assert!(
        m.run_unproven(install("1.1.5", "owner")).is_ok(),
        "owner between them"
    );
    assert!(
        m.run_unproven(install("0.9.0", "owner")).is_err(),
        "owner below a publisher release"
    );
    let _ok = m.run_unproven(install("0.8.0", "publisher")).unwrap();

    // The instance moves to the owner release; it never goes back.
    let _prev = m.state.packages.bundles.insert(
        "h1.2.0".into(),
        serde_json::from_value(json!({
            "hash": "h1.2.0", "size": 1, "uploadedBy": "pam",
            "package": { "package": "p", "version": "1.2.0" }
        }))
        .unwrap(),
    );
    let _ok = m.run_unproven(upgrade("cora", "h1.2.0")).unwrap();
    assert!(may(&m, "cora") && !may(&m, "pam"));
    assert!(
        m.run_unproven(upgrade("cora", "b1")).is_err(),
        "never back to the publisher"
    );
}

/// A WASM belongs to one signer: a release of another signer's package
/// that ships it is refused, so that signer never gains
/// the upgrades or the release approvals of the instances that run it.
/// A release installed after an instance took a raw upload of the same
/// WASM does not take it over.
#[test]
fn a_wasm_of_one_package_gives_another_no_authority() {
    use crate::types::caps::MANAGE_PACKAGE;
    let (key, signer) = publisher_key(11);
    let (evil_key, evil_signer) = publisher_key(12);
    let mut m = publishing(&signer, "owner");
    let _ok = m.run_unproven(account("eve")).unwrap();
    let mut o = org(&[("eve", "owner")], &[("eve", MANAGE_PACKAGE)], &["0.1.0"]);
    o.org_id = "evil".into();
    let _prev = m.state.orgs.records.insert("evil".into(), o);
    let _ok = m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 0, "pam"))
        .unwrap();
    let _ok = m
        .run_unproven(bind(&evil_key, &evil_signer, ("evil", "evil"), 0, "eve"))
        .unwrap();
    instance_of(
        &mut m,
        "victim",
        "b1",
        json!({ "package": "p", "version": "1.0.0" }),
    );
    let q = |version: &str, wasm: &str, at: u64| SystemCmd::InstallPackage {
        package: "q".into(),
        signer_id: evil_signer.clone(),
        release: serde_json::from_value(json!({
            "version": version, "mpk": version, "mpkSize": 1, "source": "upload",
            "services": { "": wasm }, "installedBy": "eve", "installedAt": at,
            "upgrades": "publisher"
        }))
        .unwrap(),
    };
    let e = m.run_unproven(q("1.0.0", "b1", 0)).unwrap_err();
    assert_eq!(e, SHIPS_IN_OTHER_PACKAGE);
    assert!(!m.state.packages.records.contains_key("q"));
    let victim = |m: &SystemMachine| m.state.apps.records["victim"].clone();

    // A raw upload's instance: a release installed later that ships the
    // same WASM takes nothing from its owner.
    let _ok = m.run_unproven(q("1.0.0", "raw", 5)).unwrap();
    let rawapp = m.state.apps.records["rawapp"].clone();
    assert_eq!(
        m.state.packages.bundles["raw"]
            .package
            .as_ref()
            .map(|r| r.package.as_str()),
        Some("q")
    );
    assert!(!m.state.may_upgrade(&rawapp, "eve"));
    assert!(m.state.may_upgrade(&rawapp, "cora"));
    assert_eq!(
        m.state.approved_releases(&rawapp),
        m.state
            .orgs
            .records
            .get("cust")
            .map(|o| &o.approved_releases)
    );

    // The same signer may ship the WASM in another package of its own:
    // each instance's upgrades are still its organization's.
    let _ok = m
        .run_unproven(SystemCmd::InstallPackage {
            package: "p2".into(),
            signer_id: signer.clone(),
            release: serde_json::from_value(json!({
                "version": "1.0.0", "mpk": "p2-1", "mpkSize": 1, "source": "upload",
                "services": { "": "b1" }, "installedBy": "pam", "installedAt": 6,
                "upgrades": "publisher"
            }))
            .unwrap(),
        })
        .unwrap();
    instance_of(
        &mut m,
        "twin",
        "b1",
        json!({ "package": "p2", "version": "1.0.0" }),
    );
    let twin = m.state.apps.records["twin"].clone();
    assert!(m.state.may_upgrade(&victim(&m), "cora"));
    assert!(!m.state.may_upgrade(&victim(&m), "pam"));
    assert!(m.state.may_upgrade(&twin, "cora"), "p2 says publisher");
    assert!(!m.state.may_upgrade(&twin, "pam"));
}

/// A pinning release names a semver version, so its instances can move forward; a release
/// that pins nothing may name any version, as before.
#[test]
fn a_pinning_release_names_a_semver_version() {
    let mut m = deploying(super::Deployments::Open);
    let refused = m
        .run_unproven(install_pinned("alice", "nightly"))
        .unwrap_err();
    assert!(refused.message().contains("semver"), "{refused}");
    let _ok = m.run_unproven(install_at("alice", "nightly", 5)).unwrap();
}

/// A release's instance mode (`PackageVersion::instance_org`, the manifest's `instanceOrg`)
/// is kept on its record, and left out of a record without it, which reads and writes as it
/// did; installing the same release again with it fills it in and changes nothing else.
#[test]
fn a_releases_instance_mode_is_kept_and_filled_in_on_a_record_from_before() {
    use super::Deployments;
    let mut m = deploying(Deployments::Open);
    let plain = install_release("notes", "1.0.0", &[], Value::Null);
    assert!(plain.features().is_empty());
    let _ok = m.run_unproven(plain).unwrap();
    let before = serde_json::to_value(&m.state).unwrap();
    let release = &before["packages"]["notes"]["versions"]["1.0.0"];
    assert!(release.get("instanceOrg").is_none(), "{release}");
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(
        restored.packages.records["notes"].versions["1.0.0"].instance_org,
        None
    );
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);

    let mut again = install_release("notes", "1.0.0", &[], Value::Null);
    if let SystemCmd::InstallPackage { release, .. } = &mut again {
        release.instance_org = Some(calimero_bundle::InstanceOrg::Standalone);
    }
    let _ok = m.run_unproven(again).unwrap();
    let mut after = serde_json::to_value(&m.state).unwrap();
    assert_eq!(
        after["packages"]["notes"]["versions"]["1.0.0"]["instanceOrg"],
        "standalone"
    );
    let _gone = after["packages"]["notes"]["versions"]["1.0.0"]
        .as_object_mut()
        .unwrap()
        .remove("instanceOrg");
    assert_eq!(after, before, "only the mode was filled in");
}

fn add_origin(actor: &str, package: &str, origin: &str, rp_id: &str, consent: Value) -> SystemCmd {
    SystemCmd::AddPackageOrigin {
        package: package.into(),
        origin: origin.into(),
        rp_id: rp_id.into(),
        served: false,
        registration: "r".into(),
        actor: actor.into(),
        at: 1,
        consent,
        standing: None,
    }
}

fn add_served(actor: &str, origin: &str, rp_id: &str, consent: Value) -> SystemCmd {
    SystemCmd::AddPackageOrigin {
        package: "p".into(),
        origin: origin.into(),
        rp_id: rp_id.into(),
        served: true,
        registration: "r".into(),
        actor: actor.into(),
        at: 1,
        consent,
        standing: None,
    }
}

fn remove_origin(actor: &str, origin: &str, consent: Value) -> SystemCmd {
    SystemCmd::RemovePackageOrigin {
        package: "p".into(),
        origin: origin.into(),
        actor: actor.into(),
        consent,
        standing: None,
    }
}

/// Package `q`, its first release installed by `by`.
fn install_q(by: &str) -> SystemCmd {
    SystemCmd::InstallPackage {
        package: "q".into(),
        signer_id: "did:key:q".into(),
        release: serde_json::from_value(json!({
            "version": "1.0.0", "mpk": "q1", "mpkSize": 1, "source": "upload",
            "services": { "": "b-q" }, "installedBy": by, "installedAt": 1
        }))
        .unwrap(),
    }
}

/// Registering and removing a package's origin applies only with its
/// manager's passkey consent over exactly that change, once; anyone
/// else's, however valid, is refused where it applies.
#[test]
fn package_origins_carry_their_managers_consent() {
    let (mut m, mut alice, mut bob) = two_accounts();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 1)).unwrap();
    let args = json!({ "origin": NOTES, "rpId": "notes.example.com" });
    let by_bob = consent(&mut bob, "package:p", "__add_origin", &args);
    assert!(
        m.run(add_origin("bob", "p", NOTES, "notes.example.com", by_bob))
            .unwrap_err()
            .message()
            .contains("manager"),
        "not the package's manager"
    );
    for (why, rp_id, c) in [
        ("no consent", "notes.example.com", Value::Null),
        (
            "over another rpId",
            "example.com",
            consent(&mut alice, "package:p", "__add_origin", &args),
        ),
        (
            "over another package",
            "notes.example.com",
            consent(&mut alice, "package:q", "__add_origin", &args),
        ),
    ] {
        assert!(
            m.run(add_origin("alice", "p", NOTES, rp_id, c)).is_err(),
            "{why}"
        );
    }
    assert!(m.state.packages.package_origins.is_empty());
    let c = consent(&mut alice, "package:p", "__add_origin", &args);
    let _ok = m
        .run(add_origin(
            "alice",
            "p",
            NOTES,
            "notes.example.com",
            c.clone(),
        ))
        .unwrap();
    assert_eq!(m.state.packages.package_origins[NOTES].package, "p");
    assert_eq!(
        m.state.packages.package_origins[NOTES].rp_id,
        "notes.example.com"
    );
    assert!(
        m.run(add_origin("alice", "p", NOTES, "notes.example.com", c))
            .unwrap_err()
            .message()
            .contains("used already"),
        "a consent is spent once"
    );

    let gone = json!({ "origin": NOTES });
    let by_bob = consent(&mut bob, "package:p", "__remove_origin", &gone);
    assert!(m.run(remove_origin("bob", NOTES, by_bob)).is_err());
    let wrong = consent(
        &mut alice,
        "package:p",
        "__remove_origin",
        &json!({ "origin": "https://x.example.com" }),
    );
    assert!(m.run(remove_origin("alice", NOTES, wrong)).is_err());
    assert!(m.state.packages.package_origins.contains_key(NOTES));
    let c = consent(&mut alice, "package:p", "__remove_origin", &gone);
    let _ok = m.run(remove_origin("alice", NOTES, c)).unwrap();
    assert!(m.state.packages.package_origins.is_empty());
}

/// A package's publisher manages its origins once its key is bound: the
/// first installer no longer does; the operator never does.
#[test]
fn a_bound_publisher_manages_its_packages_origins() {
    let (mut m, _alice, _bob) = two_accounts();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 1)).unwrap();
    assert!(m.state.manages_package("p", "alice", None));
    assert!(!m.state.manages_package("p", "bob", None));
    assert!(!m.state.manages_package("p", OPERATOR, None));
    assert!(!m.state.manages_package("nope", "alice", None));
    let _ok = m
        .run_unproven(SystemCmd::CreateOrg {
            org_id: "o".into(),
            name: "o".into(),
            actor: "bob".into(),
            release: None,
            recovery_key: None,
            at: 0,
            app_team: None,
            capabilities: None,
        })
        .unwrap();
    let _prev = m.state.packages.publishers.insert(
        "did:key:z".into(),
        super::PublisherBinding {
            org: "o".into(),
            generation: 1,
        },
    );
    assert!(m.state.manages_package("p", "bob", None));
    assert!(!m.state.manages_package("p", "alice", None));
}

/// One package per origin; at most `MAX_ORIGINS_PER_PACKAGE` per
/// package; an origin or rp-id that does not fit is refused at apply too;
/// a package uninstalled takes its origins with it.
#[test]
fn package_origins_are_unique_bounded_and_go_with_their_package() {
    use crate::origins::MAX_ORIGINS_PER_PACKAGE;
    let (mut m, _alice, _bob) = two_accounts();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 1)).unwrap();
    let _ok = m.run_unproven(install_q("bob")).unwrap();
    let add = |m: &mut SystemMachine, who: &str, pkg: &str, origin: &str, rp: &str| {
        m.run_unproven(add_origin(who, pkg, origin, rp, Value::Null))
    };
    let _ok = add(&mut m, "alice", "p", NOTES, "example.com").unwrap();
    // Again, the same: answered as it stands.
    let _ok = add(&mut m, "alice", "p", NOTES, "example.com").unwrap();
    assert!(
        add(&mut m, "alice", "p", NOTES, "notes.example.com").is_err(),
        "another rpId"
    );
    assert!(
        add(&mut m, "bob", "q", NOTES, "notes.example.com")
            .unwrap_err()
            .message()
            .contains("another package"),
        "first come"
    );
    for (origin, rp) in [
        ("http://notes.example.com", "notes.example.com"),
        ("https://notes.example.com/", "notes.example.com"),
        ("https://x.example.com", "other.com"),
        ("https://x.example.com", "com"),
    ] {
        assert!(
            add(&mut m, "alice", "p", origin, rp).is_err(),
            "{origin} {rp}"
        );
    }
    for i in 1..MAX_ORIGINS_PER_PACKAGE {
        let _ok = add(
            &mut m,
            "alice",
            "p",
            &format!("https://n{i}.example.com"),
            "example.com",
        )
        .unwrap();
    }
    assert!(add(
        &mut m,
        "alice",
        "p",
        "https://more.example.com",
        "example.com"
    )
    .unwrap_err()
    .is_quota());
    let _ok = add(&mut m, "bob", "q", "https://q.example.org", "q.example.org").unwrap();

    let _ok = m
        .run_unproven(SystemCmd::UninstallPackage {
            package: "p".into(),
            version: None,
            actor: "alice".into(),
        })
        .unwrap();
    assert_eq!(
        m.state.packages.package_origins.keys().collect::<Vec<_>>(),
        ["https://q.example.org"],
        "p's origins went with it"
    );
}

/// A served origin (a custom domain) applies only with its manager's
/// consent naming it served: the consent to the same origin unserved,
/// as a client from before signs it, does not make it served. One
/// registration holds an origin either way, at most
/// `MAX_SERVED_ORIGINS_PER_PACKAGE` of a package's are served, and one
/// with a port is refused where it applies.
#[test]
fn served_origins_carry_their_own_consent_and_limit() {
    use crate::origins::{add_args, MAX_SERVED_ORIGINS, MAX_SERVED_ORIGINS_PER_PACKAGE};
    const KV: &str = "https://kv.example.com";
    let (mut m, mut alice, mut bob) = two_accounts();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 1)).unwrap();
    let plain = consent(
        &mut alice,
        "package:p",
        "__add_origin",
        &add_args(KV, "kv.example.com", false),
    );
    assert!(
        m.run(add_served("alice", KV, "kv.example.com", plain))
            .is_err(),
        "a consent to an unserved origin"
    );
    let args = add_args(KV, "kv.example.com", true);
    let by_bob = consent(&mut bob, "package:p", "__add_origin", &args);
    assert!(m
        .run(add_served("bob", KV, "kv.example.com", by_bob))
        .unwrap_err()
        .message()
        .contains("manager"));
    assert!(m.state.packages.package_origins.is_empty());
    let c = consent(&mut alice, "package:p", "__add_origin", &args);
    let out = m.run(add_served("alice", KV, "kv.example.com", c)).unwrap();
    assert_eq!(out["served"], true, "{out}");
    assert!(m.state.served_origin(KV).is_some());
    // The served consent does not register it unserved either.
    let c = consent(&mut alice, "package:p", "__add_origin", &args);
    assert!(m
        .run(add_origin("alice", "p", KV, "kv.example.com", c))
        .is_err());

    let add = |m: &mut SystemMachine, origin: &str, served: bool| {
        let mut cmd = add_origin("alice", "p", origin, "example.com", Value::Null);
        if let SystemCmd::AddPackageOrigin { served: s, .. } = &mut cmd {
            *s = served;
        }
        m.run_unproven(cmd)
    };
    assert!(
        add(&mut m, KV, false).is_err(),
        "held served, under another rpId too"
    );
    assert!(
        add(&mut m, "https://kv.example.com:8443", true).is_err(),
        "a port"
    );
    for i in 1..MAX_SERVED_ORIGINS_PER_PACKAGE {
        let _ok = add(&mut m, &format!("https://s{i}.example.com"), true).unwrap();
    }
    assert!(add(&mut m, "https://more.example.com", true)
        .unwrap_err()
        .is_quota());
    let _ok = add(&mut m, "https://plain.example.com", false).unwrap();
    assert!(m.state.served_origin("https://plain.example.com").is_none());

    // The cluster's own bound, whoever holds the rest.
    let _ok = m.run_unproven(install_q("bob")).unwrap();
    let held = m
        .state
        .packages
        .package_origins
        .values()
        .filter(|o| o.served)
        .count();
    for i in held..MAX_SERVED_ORIGINS {
        let mut o = m.state.packages.package_origins[KV].clone();
        o.package = "elsewhere".into();
        let _prev = m
            .state
            .packages
            .package_origins
            .insert(format!("https://e{i}.example.org"), o);
    }
    let mut cmd = add_origin(
        "bob",
        "q",
        "https://q.example.org",
        "q.example.org",
        Value::Null,
    );
    if let SystemCmd::AddPackageOrigin { served, .. } = &mut cmd {
        *served = true;
    }
    assert_eq!(
        m.run_unproven(cmd).unwrap_err(),
        "quota exceeded: served origins"
    );
}

/// A registration and an `AddPackageOrigin` from before served origins
/// read as unserved and write the bytes they did.
#[test]
fn origins_from_before_served_ones_read_unserved_and_write_as_before() {
    let record = json!({
        "package": "p", "rpId": "notes.example.com", "addedBy": "alice", "addedAt": 1
    });
    let o: crate::origins::PackageOrigin = serde_json::from_value(record.clone()).unwrap();
    assert!(!o.served);
    assert_eq!(serde_json::to_value(&o).unwrap(), record);
    let cmd = json!({
        "op": "addPackageOrigin", "args": { "package": "p", "origin": NOTES,
        "rp_id": "notes.example.com", "actor": "alice", "at": 1, "consent": null }
    });
    let read: SystemCmd = serde_json::from_value(cmd.clone()).unwrap();
    assert!(matches!(
        read,
        SystemCmd::AddPackageOrigin { served: false, .. }
    ));
    assert_eq!(serde_json::to_value(&read).unwrap(), cmd);
}

/// State, refresh records and session claims from before package origins
/// read with none and write the bytes they did.
#[test]
fn state_from_before_package_origins_reads_with_none_and_writes_as_before() {
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_authorized(account("alice")).unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 1)).unwrap();
    let refresh: RefreshRecord = serde_json::from_value(json!({
        "account": "alice", "session": "s", "expiresAt": 9, "passkey": "c", "app": "p"
    }))
    .unwrap();
    assert_eq!(refresh.origin, None);
    let _prev = m.state.sessions.refresh.insert("h".into(), refresh);
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(before.get("packageOrigins").is_none(), "{before}");
    assert!(before["refresh"]["h"].get("origin").is_none(), "{before}");
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert!(restored.packages.package_origins.is_empty());
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);

    // A token minted before names no origin, and verifies as it did.
    let claims: calimero_identity::SessionClaims = serde_json::from_value(json!({
        "account": "alice", "session": "s", "expires_at": 9, "app": "p", "node": 1, "key": "k"
    }))
    .unwrap();
    assert_eq!(claims.origin, None);
    assert!(serde_json::to_value(&claims)
        .unwrap()
        .get("origin")
        .is_none());
}

/// The account that uploaded a raw bundle still names it after an organization installs a
/// private release shipping the same WASM; no one else gains it.
#[test]
fn an_uploader_keeps_a_raw_bundle_a_private_release_later_ships() {
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob"] {
        let _ok = m.run_authorized(account(who)).unwrap();
        own_org(&mut m, who);
    }
    let _prev = m.state.packages.bundles.insert(
        "b9".into(),
        serde_json::from_value(json!({ "hash": "b9", "size": 1, "uploadedBy": "alice" })).unwrap(),
    );
    assert!(m.state.sees_bundle("b9", "alice") && m.state.sees_bundle("b9", "bob"));
    let _ok = m
        .run_authorized(SystemCmd::InstallPackage {
            package: "p".into(),
            signer_id: "did:key:z".into(),
            release: serde_json::from_value(json!({
                "version": "1.0.0", "mpk": "ab", "mpkSize": 1, "source": "registry",
                "services": { "": "b9" }, "installedBy": "bob", "installedAt": 1,
                "visibility": "private", "orgs": [p("bob")],
            }))
            .unwrap(),
        })
        .unwrap();
    assert!(m.state.sees_bundle("b9", "bob"));
    assert!(m.state.sees_bundle("b9", "alice"), "she uploaded it");
    assert!(!m.state.sees_bundle("b9", OPERATOR));
}

fn add_app_origin() -> SystemCmd {
    SystemCmd::AddAppOrigin {
        app_id: "a".into(),
        origin: NOTES.into(),
        rp_id: "notes.example.com".into(),
        registration: "r".into(),
        actor: "alice".into(),
        at: 1,
        consent: Value::Null,
        standing: None,
    }
}

/// An instance's origin binds its sessions to the package of the release the
/// instance runs, which `Principal::within` checks: not the first package
/// recorded for its shared component bundle.
#[test]
fn an_app_origin_records_the_package_its_instance_runs() {
    let mut m = instance_of_a_shared_bundle();
    assert_eq!(m.state.package_of(&m.state.apps.records["a"]), Some("p"));
    let _ok = m.run_unproven(add_app_origin()).unwrap();
    assert_eq!(m.state.packages.package_origins[NOTES].package, "q");
}

/// An instance whose release was uninstalled (its bundle kept by another
/// package) registers no origin: none of its sessions would reach it.
#[test]
fn an_app_origin_needs_its_instances_release_installed() {
    let mut m = instance_of_a_shared_bundle();
    let _ok = m
        .run_unproven(SystemCmd::UninstallPackage {
            package: "q".into(),
            version: None,
            actor: "alice".into(),
        })
        .unwrap();
    let refused = m.run_unproven(add_app_origin()).unwrap_err();
    assert!(
        refused.message().contains("no installed release"),
        "{refused}"
    );
}

/// A bound publisher's manager takes back an origin an instance of the package
/// holds, under a new registration; a first installer without a bound publisher
/// does not, and an instance of another package keeps it.
#[test]
fn a_packages_manager_takes_back_its_instances_origin() {
    let mut m = instance_of_a_shared_bundle();
    let _ok = m.run_unproven(add_app_origin()).unwrap();
    let unbound = m
        .run_unproven(add_origin(
            "alice",
            "q",
            NOTES,
            "notes.example.com",
            Value::Null,
        ))
        .unwrap_err();
    assert!(unbound.message().contains("publisher"), "{unbound}");
    assert_eq!(m.state.origins_of_app("a").count(), 1);
    // `q` ships under `p`'s signer, whose publisher is bound now.
    let _prev = m.state.packages.publishers.insert(
        "did:key:z".into(),
        super::PublisherBinding {
            org: "acme".into(),
            generation: 1,
        },
    );
    let refused = m
        .run_unproven(add_origin(
            "alice",
            "p",
            NOTES,
            "notes.example.com",
            Value::Null,
        ))
        .unwrap_err();
    assert!(refused.message().contains("another"), "{refused}");
    let mut reclaim = add_origin("alice", "q", NOTES, "notes.example.com", Value::Null);
    if let SystemCmd::AddPackageOrigin { registration, .. } = &mut reclaim {
        *registration = "r2".into();
    }
    let _ok = m.run_unproven(reclaim).unwrap();
    let held = &m.state.packages.package_origins[NOTES];
    assert_eq!(
        (held.app.as_deref(), held.registration.as_str()),
        (None, "r2")
    );
    assert_eq!(m.state.origins_of_app("a").count(), 0);
}

/// An upgrade into another package forgets the instance's origins: each was
/// bound to the package it was added under, which no longer reaches the instance.
#[test]
fn an_upgrade_into_another_package_forgets_the_instances_origins() {
    let mut m = instance_of_a_shared_bundle();
    let _ok = m.run_unproven(add_app_origin()).unwrap();
    let _ok = m
        .run_unproven(upgrade_to("a", "alice", "b-1.0.0", Some(("q", "1.0.0"))))
        .unwrap();
    assert_eq!(m.state.origins_of_app("a").count(), 1);
    let _ok = m
        .run_unproven(upgrade_to("a", "alice", "b-1.0.0", Some(("p", "1.0.0"))))
        .unwrap();
    assert_eq!(m.state.origins_of_app("a").count(), 0);
    let mut fresh = add_origin("alice", "q", NOTES, "notes.example.com", Value::Null);
    if let SystemCmd::AddPackageOrigin { registration, .. } = &mut fresh {
        *registration = "r2".into();
    }
    let _ok = m.run_unproven(fresh).unwrap();
    assert_eq!(m.state.packages.package_origins[NOTES].app, None);
}

/// An undo or a restore that leaves the instance on another package forgets
/// its origins as an upgrade does.
#[test]
fn an_undo_or_restore_into_another_package_forgets_the_instances_origins() {
    let mut m = instance_of_a_shared_bundle();
    let mut up = upgrade_to("a", "alice", "b-1.0.0", Some(("p", "1.0.0")));
    if let SystemCmd::UpgradeApp { restore_point, .. } = &mut up {
        *restore_point = Some(crate::types::TakenRestorePoint::default());
    }
    let _ok = m.run_unproven(up).unwrap();
    let _ok = m.run_unproven(add_app_origin()).unwrap();
    let _ok = m
        .run_unproven(SystemCmd::UndoUpgrade {
            left: std::collections::BTreeMap::new(),
            use_backup_secrets: false,
            app_id: "a".into(),
            apps: serde_json::from_value(json!({ "a": [] })).unwrap(),
            actor: "alice".into(),
            at: 20,
            consent: Value::Null,
            standing: None,
        })
        .unwrap();
    assert_eq!(m.state.origins_of_app("a").count(), 0);

    let _ok = m.run_unproven(add_app_origin()).unwrap();
    register(&mut m, 1, "replica");
    let _prev = m.state.packages.bundles.insert(
        "b-other".into(),
        serde_json::from_value(json!({ "hash": "b-other", "size": 1, "uploadedBy": "alice" }))
            .unwrap(),
    );
    let _ok = m
        .run_unproven(SystemCmd::RestoreApp {
            left: None,
            use_backup_secrets: false,
            app_id: "a".into(),
            replicas: vec![1],
            bundle: "b-other".into(),
            compute_bundle: None,
            source: crate::types::RestoreSource {
                name: "a.snap".into(),
                sha256: "ab".into(),
                index: 1,
            },
            proof: Value::Null,
        })
        .unwrap();
    assert_eq!(m.state.origins_of_app("a").count(), 0);
}

/// Instances' origins have a cluster-wide budget of their own: filled, it
/// leaves packages' origins room.
#[test]
fn instance_origins_filling_their_cap_leave_packages_room() {
    let mut m = instance_of_a_shared_bundle();
    let _ok = m.run_unproven(add_app_origin()).unwrap();
    let held = m.state.packages.package_origins[NOTES].clone();
    for i in 0..crate::origins::MAX_APP_ORIGINS {
        let site = crate::origins::PackageOrigin {
            app: Some(format!("app{i}")),
            ..held.clone()
        };
        let _prev = m
            .state
            .packages
            .package_origins
            .insert(format!("https://s{i}.example.com"), site);
    }
    let _ok = m
        .run_unproven(add_origin(
            "alice",
            "q",
            "https://q.example.com",
            "q.example.com",
            Value::Null,
        ))
        .unwrap();
    let _gone = m.state.packages.package_origins.remove(NOTES);
    let refused = m.run_unproven(add_app_origin()).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
}

/// A registration a session names is never empty: an instance's or a
/// package's.
#[test]
fn an_origin_without_a_registration_is_refused() {
    let mut m = instance_of_a_shared_bundle();
    let mut unnamed = add_app_origin();
    if let SystemCmd::AddAppOrigin { registration, .. } = &mut unnamed {
        registration.clear();
    }
    let refused = m.run_unproven(unnamed).unwrap_err();
    assert!(refused.message().contains("registration"), "{refused}");
    let mut package = add_origin("alice", "q", NOTES, "notes.example.com", Value::Null);
    if let SystemCmd::AddPackageOrigin { registration, .. } = &mut package {
        registration.clear();
    }
    let refused = m.run_unproven(package).unwrap_err();
    assert!(refused.message().contains("registration"), "{refused}");
}

/// One organization's instances register a share of the cluster's instance origins, not all
/// of them: filled, its next instance is refused, and another organization's still fit.
#[test]
fn one_orgs_instances_fill_only_their_share_of_origins() {
    const _: () =
        assert!(crate::origins::MAX_APP_ORIGINS_PER_ORG < crate::origins::MAX_APP_ORIGINS);
    let mut m = instance_of_a_shared_bundle();
    let _ok = m.run_unproven(add_app_origin()).unwrap();
    let held = m.state.packages.package_origins.remove(NOTES).unwrap();
    let instance = m.state.apps.records["a"].clone();
    for i in 0..crate::origins::MAX_APP_ORIGINS_PER_ORG {
        let _prev = m
            .state
            .apps
            .records
            .insert(format!("app{i}"), instance.clone());
        let _prev = m.state.packages.package_origins.insert(
            format!("https://s{i}.example.com"),
            crate::origins::PackageOrigin {
                app: Some(format!("app{i}")),
                ..held.clone()
            },
        );
    }
    let refused = m.run_unproven(add_app_origin()).unwrap_err();
    assert!(refused.is_quota(), "{refused}");

    for i in 0..crate::origins::MAX_APP_ORIGINS_PER_ORG {
        m.state
            .apps
            .records
            .get_mut(&format!("app{i}"))
            .unwrap()
            .org = "elsewhere".into();
    }
    let _ok = m.run_unproven(add_app_origin()).unwrap();
}

/// A site grant admits the sessions opened under one of its own instance's origin
/// registrations while it holds: no account, no package's own origin, no other instance's.
#[test]
fn a_site_grant_admits_its_own_instances_site_sessions_only() {
    use crate::origins::SiteSession;
    use crate::types::{Access, Grant};

    let mut m = instance_of_a_shared_bundle();
    let _ok = m.run_unproven(add_app_origin()).unwrap();
    let mut other = m.state.apps.records["a"].clone();
    other.app_id = "b".into();
    other.access = Access::new(vec![Grant::Site]);
    let _prev = m.state.apps.records.insert("b".into(), other);
    let site = SiteSession {
        origin: NOTES.into(),
        package: Some("q".into()),
        registration: "r".into(),
    };
    let reaches = |m: &SystemMachine, site: &SiteSession| {
        m.state.site_reaches(&m.state.apps.records["a"], site)
    };
    assert!(!reaches(&m, &site), "not granted yet");

    m.state.apps.records.get_mut("a").unwrap().access = Access::new(vec![Grant::Site]);
    assert!(reaches(&m, &site));
    assert!(
        !m.state
            .may_reach_self(&m.state.apps.records["a"], Some("bob")),
        "no account"
    );
    assert!(
        !m.state.site_reaches(&m.state.apps.records["b"], &site),
        "another instance's"
    );
    for stale in [
        SiteSession {
            registration: "r2".into(),
            ..site.clone()
        },
        SiteSession {
            package: Some("p".into()),
            ..site.clone()
        },
        SiteSession {
            package: None,
            ..site.clone()
        },
    ] {
        assert!(!reaches(&m, &stale), "{stale:?}");
    }

    let _ok = m
        .run_unproven(SystemCmd::RemoveAppOrigin {
            app_id: "a".into(),
            origin: NOTES.into(),
            actor: "alice".into(),
            consent: Value::Null,
            standing: None,
        })
        .unwrap();
    assert!(!reaches(&m, &site), "the origin removed");
}

/// A grant list names its site grant once, as it does `anyone`.
#[test]
fn a_site_grant_is_listed_once() {
    use crate::types::Grant;

    let m = instance_of_a_shared_bundle();
    let org = m.state.apps.records["a"].org.clone();
    assert!(m.state.check_grants(&org, None, &[Grant::Site]).is_ok());
    let refused = m
        .state
        .check_grants(&org, None, &[Grant::Site, Grant::Site])
        .unwrap_err();
    assert!(refused.message().contains("twice"), "{refused}");
}

/// A signing key for a test, from one byte.
fn key(n: u8) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[n; 32])
}

/// The `did:key` of `key`.
fn did(key: &ed25519_dalek::SigningKey) -> String {
    calimero_bundle::derive_signer_id_did_key(&key.verifying_key().to_bytes())
}

/// A handover of `package` from `from` to `to` at `generation`, signed by `signer` over those
/// terms for `cluster`, and by the test key `to` names, carried by `actor`.
fn handover(
    cluster: &str,
    (package, from, to, generation): (&str, &str, &str, u64),
    signer: &ed25519_dalek::SigningKey,
    actor: &str,
) -> SystemCmd {
    use ed25519_dalek::Signer as _;
    let message = crate::system::package_handover_message(cluster, package, from, to, generation);
    let proof = |k: &ed25519_dalek::SigningKey| crate::system::PublisherProof {
        public_key: calimero_identity::b64url(&k.verifying_key().to_bytes()),
        signature: calimero_identity::b64url(&k.sign(&message).to_bytes()),
    };
    let taker = (0..=255_u8).map(key).find(|k| did(k) == to);
    SystemCmd::HandOverPackage {
        package: package.into(),
        from: from.into(),
        to: to.into(),
        cluster: cluster.into(),
        proof: proof(signer),
        to_proof: proof(taker.as_ref().unwrap_or(signer)),
        actor: actor.into(),
        standing: None,
    }
}

/// `lineage_fixture` with package `p` and the pinned instance `kv` signed by key 1.
fn handover_fixture() -> SystemMachine {
    let mut m = lineage_fixture();
    *m.state.cluster_version = Some("1.0.2".into());
    let a = did(&key(1));
    m.state.packages.records.get_mut("p").unwrap().signer_id = a.clone();
    m.state
        .apps
        .records
        .get_mut("kv")
        .unwrap()
        .lineage
        .as_mut()
        .unwrap()
        .signer_id = a;
    m
}

/// `p@version` signed by `signer`, installed by alice.
fn install_signed(signer: &ed25519_dalek::SigningKey, version: &str) -> SystemCmd {
    let mut cmd = install_pinned("alice", version);
    if let SystemCmd::InstallPackage { signer_id, .. } = &mut cmd {
        *signer_id = did(signer);
    }
    cmd
}

/// A pinned instance follows its package to the key it was handed to, with no owner action
/// beyond the upgrade it was going to make, and the old key's releases are no longer accepted.
#[test]
fn a_handover_moves_a_package_and_its_pinned_instances_to_the_new_key() {
    use crate::system::packages::OTHER_PUBLISHER_KEY;
    let mut m = handover_fixture();
    let (a, b) = (key(1), key(2));
    let to_1_3_0 = || upgrade_to("kv", "alice", "b-1.3.0", Some(("p", "1.3.0")));

    assert_eq!(
        m.run_unproven(install_signed(&b, "1.3.0")).unwrap_err(),
        OTHER_PUBLISHER_KEY,
        "before the handover"
    );
    let here = m.cluster.clone();
    let _ok = m
        .run_unproven(handover(&here, ("p", &did(&a), &did(&b), 0), &a, "alice"))
        .unwrap();
    let p = &m.state.packages.records["p"];
    assert_eq!(
        (p.signer_id.clone(), p.previous_signers.clone()),
        (did(&b), vec![did(&a)])
    );

    assert_eq!(
        m.run_unproven(install_signed(&a, "1.4.0")).unwrap_err(),
        OTHER_PUBLISHER_KEY,
        "the old key is no longer accepted"
    );
    let _ok = m.run_unproven(install_signed(&b, "1.3.0")).unwrap();
    let _ok = m.run_unproven(to_1_3_0()).unwrap();
    let kv = &m.state.apps.records["kv"];
    assert_eq!(kv.bundle, "b-1.3.0");
    assert_eq!(kv.lineage.as_ref().unwrap().signer_id, did(&b));
    assert_eq!(kv.lineage.as_ref().unwrap().floor, "1.3.0");
}

/// A handover is refused below the cluster version that brings it, and from the development key.
#[test]
fn a_handover_is_refused_below_its_version_and_from_the_dev_key() {
    let (ka, a) = publisher_key(7);
    let (_kb, b) = publisher_key(8);
    let mut m = publishing(&a, "publisher");
    assert_eq!(
        m.run_unproven(handover("test", ("p", &a, &b, 0), &ka, "pam"))
            .unwrap_err(),
        super::super::packages::HANDOVER_NOT_ACTIVE,
        "below the cluster version"
    );
    assert_eq!(m.state.packages.records["p"].generation(), 0);

    let mut m = handover_fixture();
    let dev = calimero_bundle::DEV_SIGNER_ID;
    let seed: [u8; 32] = calimero_identity::sha256(b"calimero-dev-signing-key-v1");
    let dev_key = ed25519_dalek::SigningKey::from_bytes(&seed);
    assert_eq!(did(&dev_key), dev, "the well-known development key");
    m.state.packages.records.get_mut("p").unwrap().signer_id = dev.into();
    let here = m.cluster.clone();
    assert_eq!(
        m.run_unproven(handover(&here, ("p", dev, &b, 0), &dev_key, "alice"))
            .unwrap_err(),
        super::super::packages::HANDOVER_FROM_DEV
    );
}

/// A chain A to B, then B to C, leaves C signing and an instance pinned to A following it.
#[test]
fn handovers_chain() {
    let mut m = handover_fixture();
    let (a, b, c) = (key(1), key(2), key(3));
    let here = m.cluster.clone();
    for (signer, from, to, generation) in [(&a, &a, &b, 0), (&b, &b, &c, 1)] {
        let _ok = m
            .run_unproven(handover(
                &here,
                ("p", &did(from), &did(to), generation),
                signer,
                "alice",
            ))
            .unwrap();
    }
    let p = &m.state.packages.records["p"];
    assert_eq!(p.signer_id, did(&c));
    assert_eq!(p.previous_signers, vec![did(&a), did(&b)]);
    let _ok = m.run_unproven(install_signed(&c, "1.3.0")).unwrap();
    let _ok = m
        .run_unproven(upgrade_to("kv", "alice", "b-1.3.0", Some(("p", "1.3.0"))))
        .unwrap();
    assert_eq!(m.state.apps.records["kv"].bundle, "b-1.3.0");
}

/// A handover that is not the package's current key's, names the same key, is replayed, or
/// is for another package or cluster changes nothing.
#[test]
fn a_handover_is_refused_unless_the_current_key_signs_it_once_for_this_package() {
    let mut m = handover_fixture();
    let (a, b, c) = (key(1), key(2), key(3));
    let here = m.cluster.clone();
    let (ia, ib, ic) = (did(&a), did(&b), did(&c));
    let _ok = m.run_unproven(install_package_of("q2", &a)).unwrap();
    let refuse = |m: &mut SystemMachine, why: &str, cmd: SystemCmd| {
        let before = serde_json::to_value(&m.state.packages.records["p"]).unwrap();
        assert!(m.run_unproven(cmd).is_err(), "{why}");
        assert_eq!(
            serde_json::to_value(&m.state.packages.records["p"]).unwrap(),
            before,
            "{why}"
        );
    };
    refuse(
        &mut m,
        "a stranger's key",
        handover(&here, ("p", &ia, &ic, 0), &c, "alice"),
    );
    refuse(
        &mut m,
        "the new key signing for the old",
        handover(&here, ("p", &ia, &ib, 0), &b, "alice"),
    );
    refuse(
        &mut m,
        "the same key",
        handover(&here, ("p", &ia, &ia, 0), &a, "alice"),
    );
    refuse(
        &mut m,
        "a wrong generation",
        handover(&here, ("p", &ia, &ib, 1), &a, "alice"),
    );
    refuse(
        &mut m,
        "another cluster",
        handover("elsewhere", ("p", &ia, &ib, 0), &a, "alice"),
    );
    let mut other_package = handover(&here, ("p", &ia, &ib, 0), &a, "alice");
    if let SystemCmd::HandOverPackage { package, .. } = &mut other_package {
        *package = "q2".into();
    }
    refuse(
        &mut m,
        "p's statement applied to q2, which the same key signs",
        other_package,
    );
    assert_eq!(m.state.packages.records["q2"].signer_id, ia);
    refuse(
        &mut m,
        "no account",
        handover(&here, ("p", &ia, &ib, 0), &a, "nobody"),
    );
    let mut lying = handover(&here, ("p", &ia, &ib, 0), &a, "alice");
    if let SystemCmd::HandOverPackage { to, .. } = &mut lying {
        *to = ic.clone();
    }
    refuse(&mut m, "a signature over another successor", lying);
    refuse(
        &mut m,
        "an unknown package",
        handover(&here, ("nope", &ia, &ib, 0), &a, "alice"),
    );

    // Replay: A to B again once the package went on to C, or back to A.
    let a_to_b = handover(&here, ("p", &ia, &ib, 0), &a, "alice");
    let _ok = m.run_unproven(a_to_b.clone()).unwrap();
    let _ok = m
        .run_unproven(handover(&here, ("p", &ib, &ic, 1), &b, "alice"))
        .unwrap();
    refuse(&mut m, "A to B replayed after B to C", a_to_b.clone());
    let _ok = m
        .run_unproven(handover(&here, ("p", &ic, &ia, 2), &c, "alice"))
        .unwrap();
    refuse(
        &mut m,
        "A to B replayed once the package came back to A",
        a_to_b,
    );
}

/// Package `name` of key `signer`, one release.
fn install_package_of(name: &str, signer: &ed25519_dalek::SigningKey) -> SystemCmd {
    SystemCmd::InstallPackage {
        package: name.into(),
        signer_id: did(signer),
        release: serde_json::from_value(json!({
            "version": "1.0.0", "mpk": name, "mpkSize": 1, "source": "upload",
            "services": { "": format!("b-{name}") }, "installedBy": "alice", "installedAt": 5
        }))
        .unwrap(),
    }
}

/// A handover applies alike on every replica, and survives the rows a snapshot carries: a
/// replica restored from them still follows the chain and refuses the old key.
#[test]
fn a_handover_replays_the_same_and_survives_a_snapshot() {
    use crate::system::packages::OTHER_PUBLISHER_KEY;
    let (a, b) = (key(1), key(2));
    let run = || {
        let mut m = handover_fixture();
        let here = m.cluster.clone();
        let _ok = m
            .run_unproven(handover(&here, ("p", &did(&a), &did(&b), 0), &a, "alice"))
            .unwrap();
        m
    };
    let (x, y) = (run(), run());
    let rows = x.state.to_rows().unwrap();
    assert_eq!(rows, y.state.to_rows().unwrap());

    let restored =
        SystemState::from_rows(rows.iter().map(|(k, v)| (k.as_slice(), v.as_slice()))).unwrap();
    let p = &restored.packages.records["p"];
    assert_eq!(
        (&p.signer_id, &p.previous_signers),
        (&did(&b), &vec![did(&a)])
    );
    let kv = &restored.apps.records["kv"];
    let to = PackageRef {
        package: "p".into(),
        version: "1.3.0".into(),
        service: None,
        compute: false,
    };
    assert_eq!(restored.within_lineage(kv, Some(&to)), Ok(()));
    let mut y = y;
    assert_eq!(
        y.run_unproven(install_signed(&a, "1.3.0")).unwrap_err(),
        OTHER_PUBLISHER_KEY
    );
}

/// A package is handed only to the `did:key` of an Ed25519 key that signs the statement too:
/// never the development key, a point no signature verifies under, or a key whose holder did
/// not take it.
#[test]
fn a_handover_target_must_be_a_signing_key_that_takes_it() {
    use ed25519_dalek::Signer as _;
    let mut m = handover_fixture();
    let (a, b) = (key(1), key(2));
    let here = m.cluster.clone();
    let refuse = |m: &mut SystemMachine, why: &str, cmd: SystemCmd| {
        assert!(m.run_unproven(cmd).is_err(), "{why}");
        assert_eq!(m.state.packages.records["p"].signer_id, did(&a), "{why}");
    };
    for (why, to) in [
        ("not a did:key", "did:key:z".to_owned()),
        (
            "the development key",
            calimero_bundle::DEV_SIGNER_ID.to_owned(),
        ),
    ] {
        refuse(
            &mut m,
            why,
            handover(&here, ("p", &did(&a), &to, 0), &a, "alice"),
        );
    }

    // A small-order point is a did:key no signature is made under.
    let mut identity = [0_u8; 32];
    identity[0] = 1;
    let weak = calimero_bundle::derive_signer_id_did_key(&identity);
    let mut cmd = handover(&here, ("p", &did(&a), &weak, 0), &a, "alice");
    if let SystemCmd::HandOverPackage { to_proof, .. } = &mut cmd {
        to_proof.public_key = calimero_identity::b64url(&identity);
    }
    refuse(&mut m, "a small-order key", cmd);

    // A key nobody asked: the old key signs for it, or a third key does.
    let message = crate::system::package_handover_message(&here, "p", &did(&a), &did(&b), 0);
    for (why, by) in [
        ("the old key signs for it", key(1)),
        ("a third key signs", key(7)),
    ] {
        let mut cmd = handover(&here, ("p", &did(&a), &did(&b), 0), &a, "alice");
        if let SystemCmd::HandOverPackage { to_proof, .. } = &mut cmd {
            to_proof.public_key = calimero_identity::b64url(&by.verifying_key().to_bytes());
            to_proof.signature = calimero_identity::b64url(&by.sign(&message).to_bytes());
        }
        refuse(&mut m, why, cmd);
    }
    let mut cmd = handover(&here, ("p", &did(&a), &did(&b), 0), &a, "alice");
    if let SystemCmd::HandOverPackage { to_proof, .. } = &mut cmd {
        to_proof.signature = calimero_identity::b64url(&[0_u8; 64]);
    }
    refuse(&mut m, "a signature that is not the key's", cmd);

    let _ok = m
        .run_unproven(handover(&here, ("p", &did(&a), &did(&b), 0), &a, "alice"))
        .unwrap();
    assert_eq!(m.state.packages.records["p"].signer_id, did(&b));
}

/// A package is handed over as often as its keys rotate: only the history kept for pinned
/// instances is bounded, never the count, and an old statement stays spent.
#[test]
fn a_package_is_handed_over_past_the_history_it_keeps() {
    let mut m = handover_fixture();
    let here = m.cluster.clone();
    let first = handover(
        &here,
        ("p", &did(&key(1)), &did(&key(10)), 0),
        &key(1),
        "alice",
    );
    let mut keys = vec![key(1)];
    for n in 0..20_u8 {
        let (from, to) = (keys[usize::from(n)].clone(), key(10 + n));
        let _ok = m
            .run_unproven(handover(
                &here,
                ("p", &did(&from), &did(&to), u64::from(n)),
                &from,
                "alice",
            ))
            .unwrap_or_else(|e| panic!("handover {n}: {e:?}"));
        keys.push(to);
    }
    let p = &m.state.packages.records["p"];
    assert_eq!((p.handovers, p.generation()), (20, 20));
    assert_eq!(p.signer_id, did(&keys[20]));
    assert!(p.previous_signers.len() < 20, "the history is bounded");
    assert_eq!(p.previous_signers.last(), Some(&did(&keys[19])));
    assert!(
        m.run_unproven(first).is_err(),
        "the first statement stays spent"
    );
}

/// A package removed at its last uninstall keeps its handover count: the key that left it
/// cannot install it again and replay an old statement.
#[test]
fn a_handover_statement_stays_spent_after_the_package_is_removed() {
    let (a, b) = (key(1), key(2));
    let mut m = handover_fixture();
    let here = m.cluster.clone();
    let _ok = m.run_unproven(install_package_of("q2", &a)).unwrap();
    let a_to_b = handover(&here, ("q2", &did(&a), &did(&b), 0), &a, "alice");
    let _ok = m.run_unproven(a_to_b.clone()).unwrap();
    let _ok = m
        .run_unproven(SystemCmd::UninstallPackage {
            package: "q2".into(),
            version: None,
            actor: "alice".into(),
        })
        .unwrap();
    assert!(!m.state.packages.records.contains_key("q2"));
    let _ok = m.run_unproven(install_package_of("q2", &a)).unwrap();
    assert_eq!(m.state.packages.records["q2"].handovers, 1);
    assert!(
        m.run_unproven(a_to_b).is_err(),
        "the statement signed before the removal is not valid again"
    );
}

/// `publishing` with `p` signed by key 7, bound to `pub`, and handed to key 8, the new key unbound.
fn handed_over_in_a_window() -> (SystemMachine, ed25519_dalek::SigningKey, String) {
    let (ka, a) = publisher_key(7);
    let (kb, b) = publisher_key(8);
    let mut m = publishing(&a, "publisher");
    *m.state.cluster_version = Some("1.0.2".into());
    let _ok = m
        .run_unproven(bind(&ka, &a, ("pub", "pub"), 0, "pam"))
        .unwrap();
    let _ok = m
        .run_unproven(handover("test", ("p", &a, &b, 0), &ka, "pam"))
        .unwrap();
    (m, kb, b)
}

/// The organization that governs package `p` now.
fn governs_p(m: &SystemMachine) -> Option<String> {
    let release = PackageRef {
        package: "p".into(),
        version: "1.0.0".into(),
        service: None,
        compute: false,
    };
    m.state.publisher_of(Some(&release)).cloned()
}

/// Until the previous key's organization binds the new key, it keeps governing the package:
/// no other organization binds the new key, and the old key's bindings change nothing.
#[test]
fn a_handed_over_key_is_bound_by_the_previous_organization_only() {
    let (mut m, kb, b) = handed_over_in_a_window();
    assert_eq!(governs_p(&m).as_deref(), Some("pub"));
    assert!(
        m.run_unproven(bind(&kb, &b, ("cust", "cust"), 0, "cora"))
            .is_err(),
        "another organization cannot take the handed-over key"
    );
    assert_eq!(governs_p(&m).as_deref(), Some("pub"));
    let _ok = m
        .run_unproven(bind(&kb, &b, ("pub", "pub"), 0, "pam"))
        .unwrap();
    assert_eq!(m.state.packages.records["p"].governing_org, None);
    assert_eq!(governs_p(&m).as_deref(), Some("pub"));
    assert!(
        m.run_unproven(bind(&kb, &b, ("cust", "cust"), 1, "cora"))
            .is_err(),
        "nor can it be moved after the binding"
    );
}

/// The holder of the old key cannot move the governance by rebinding that key elsewhere.
#[test]
fn the_old_key_cannot_be_rebound_to_steer_the_governance() {
    let (ka, a) = publisher_key(7);
    let (mut m, kb, b) = handed_over_in_a_window();
    assert!(
        m.run_unproven(bind(&ka, &a, ("cust", "cust"), 1, "cora"))
            .is_err(),
        "a bound key is not rebound to another organization"
    );
    assert_eq!(governs_p(&m).as_deref(), Some("pub"));
    assert!(m
        .run_unproven(bind(&kb, &b, ("cust", "cust"), 0, "cora"))
        .is_err());
    // The same organization may bind it again.
    let _ok = m
        .run_unproven(bind(&ka, &a, ("pub", "pub"), 1, "pam"))
        .unwrap();
}

/// Governance survives a chain of handovers through keys that were never bound, and binding
/// an intermediate key elsewhere changes nothing.
#[test]
fn a_chain_of_handovers_keeps_the_governing_organization() {
    let (mut m, kb, b) = handed_over_in_a_window();
    let (kc, c) = publisher_key(9);
    let _ok = m
        .run_unproven(bind(&kb, &b, ("cust", "cust"), 0, "cora"))
        .unwrap_err();
    let _ok = m
        .run_unproven(handover("test", ("p", &b, &c, 1), &kb, "pam"))
        .unwrap();
    // B signs nothing now: binding it elsewhere moves nothing.
    let _moved = m.run_unproven(bind(&kb, &b, ("cust", "cust"), 0, "cora"));
    assert_eq!(governs_p(&m).as_deref(), Some("pub"));
    assert!(m
        .run_unproven(bind(&kc, &c, ("cust", "cust"), 0, "cora"))
        .is_err());
    let _ok = m
        .run_unproven(bind(&kc, &c, ("pub", "pub"), 0, "pam"))
        .unwrap();
    assert_eq!(governs_p(&m).as_deref(), Some("pub"));
}

/// A key that signs another package does not decide the governance of the handed-over one.
#[test]
fn another_package_of_the_new_key_does_not_steer_the_governance() {
    let (ka, a) = publisher_key(7);
    let (kb, b) = publisher_key(8);
    let (kq, q) = publisher_key(30);
    let mut m = publishing(&a, "publisher");
    *m.state.cluster_version = Some("1.0.2".into());
    let _ok = m
        .run_unproven(bind(&ka, &a, ("pub", "pub"), 0, "pam"))
        .unwrap();
    let mut other = m.state.packages.records["p"].clone();
    other.name = "a".into();
    other.signer_id = q.clone();
    let _prev = m.state.packages.records.insert("a".into(), other);
    let _ok = m
        .run_unproven(handover("test", ("a", &q, &b, 0), &kq, "pam"))
        .unwrap();
    let _ok = m
        .run_unproven(handover("test", ("p", &a, &b, 0), &ka, "pam"))
        .unwrap();
    let _ok = m
        .run_unproven(bind(&kq, &q, ("cust", "cust"), 0, "cora"))
        .unwrap();
    assert_eq!(governs_p(&m).as_deref(), Some("pub"));
    assert!(m
        .run_unproven(bind(&kb, &b, ("cust", "cust"), 0, "cora"))
        .is_err());
}

/// The governance outlives the history `previous_signers` keeps.
#[test]
fn the_governance_outlives_the_trimmed_signer_history() {
    let (mut m, _kb, b) = handed_over_in_a_window();
    let mut from = (publisher_key(8).0, b);
    for seed in 40..60_u8 {
        let (k, d) = publisher_key(seed);
        let generation = m.state.packages.records["p"].generation();
        let _ok = m
            .run_unproven(handover(
                "test",
                ("p", &from.1, &d, generation),
                &from.0,
                "pam",
            ))
            .unwrap();
        from = (k, d);
    }
    m.state.packages.records.get_mut("p").unwrap().owner = "dan".into();
    assert_eq!(governs_p(&m).as_deref(), Some("pub"));
    assert!(m.state.manages_package("p", "pam", None));
    assert!(!m.state.manages_package("p", "dan", None));
}

/// An organization that governs a package, or is the publisher of one, is not deleted.
#[test]
fn an_organization_governing_a_package_is_not_deleted() {
    let delete = |org: &str, actor: &str| SystemCmd::DeleteOrg {
        org: org.into(),
        actor: actor.into(),
        consent: Value::Null,
        at: 0,
    };
    let (mut m, kb, b) = handed_over_in_a_window();
    assert!(
        m.run_unproven(delete("pub", "pam")).is_err(),
        "in the window"
    );
    let _ok = m
        .run_unproven(bind(&kb, &b, ("pub", "pub"), 0, "pam"))
        .unwrap();
    assert!(
        m.run_unproven(delete("pub", "pam")).is_err(),
        "as its publisher"
    );
    assert!(m.state.orgs.records.contains_key("pub"));
    let _ok = m.run_unproven(delete("cust", "cora")).unwrap();
}

/// Below the cluster version that brings handovers the log replays as it always did: a bound
/// key moves to another organization, and one that publishes a package is deleted.
#[test]
fn a_key_rebinds_and_its_organization_is_deleted_below_the_handover_version() {
    let (key, signer) = publisher_key(7);
    let mut m = publishing(&signer, "owner");
    let _ok = m
        .run_unproven(bind(&key, &signer, ("pub", "pub"), 0, "pam"))
        .unwrap();
    let _ok = m
        .run_unproven(bind(&key, &signer, ("cust", "cust"), 1, "cora"))
        .unwrap();
    let _ok = m
        .run_unproven(SystemCmd::DeleteOrg {
            org: "cust".into(),
            actor: "cora".into(),
            consent: Value::Null,
            at: 0,
        })
        .unwrap();
}

/// A package is not handed to a key already bound to an organization other than the one
/// governing it.
#[test]
fn a_handover_to_a_key_bound_elsewhere_is_refused() {
    let (ka, a) = publisher_key(7);
    let (kb, b) = publisher_key(8);
    let mut m = publishing(&a, "publisher");
    *m.state.cluster_version = Some("1.0.2".into());
    let _ok = m
        .run_unproven(bind(&ka, &a, ("pub", "pub"), 0, "pam"))
        .unwrap();
    let _ok = m
        .run_unproven(bind(&kb, &b, ("cust", "cust"), 0, "cora"))
        .unwrap();
    assert!(m
        .run_unproven(handover("test", ("p", &a, &b, 0), &ka, "pam"))
        .is_err());
    assert_eq!(m.state.packages.records["p"].signer_id, a);
}

/// A handover to a key already bound to the organization governing the package goes through.
#[test]
fn a_handover_to_a_key_bound_to_the_same_organization_is_allowed() {
    let (ka, a) = publisher_key(7);
    let (kb, b) = publisher_key(8);
    let mut m = publishing(&a, "publisher");
    *m.state.cluster_version = Some("1.0.2".into());
    for (k, s) in [(&ka, &a), (&kb, &b)] {
        let _ok = m
            .run_unproven(bind(k, s, ("pub", "pub"), 0, "pam"))
            .unwrap();
    }
    let _ok = m
        .run_unproven(handover("test", ("p", &a, &b, 0), &ka, "pam"))
        .unwrap();
    assert_eq!(m.state.packages.records["p"].signer_id, b);
}

/// In the window after a handover the previous organization manages the package's origins and
/// the first installer does not.
#[test]
fn the_previous_organization_manages_origins_in_the_window() {
    let (mut m, _kb, _b) = handed_over_in_a_window();
    m.state.packages.records.get_mut("p").unwrap().owner = "dan".into();
    assert!(m.state.manages_package("p", "pam", None));
    assert!(!m.state.manages_package("p", "dan", None));
    assert!(m.state.reclaims_instance_origins("p"));
}

/// In the window after a handover the previous organization's approvals still gate the
/// package's instances.
#[test]
fn the_previous_organizations_approvals_gate_installs_in_the_window() {
    let (m, _kb, _b) = handed_over_in_a_window();
    let publisher = m.state.orgs.records["pub"].approved_releases.clone();
    assert_ne!(publisher, m.state.orgs.records["cust"].approved_releases);
    assert_eq!(
        m.state.approved_releases(&m.state.apps.records["inst"]),
        Some(&publisher)
    );
}

/// A package the operator manages is not handed over: the management is keyed by the signer.
#[test]
fn a_package_the_operator_manages_is_not_handed_over() {
    let mut m = handover_fixture();
    let (a, b) = (key(1), key(2));
    let _prev = m
        .state
        .approvals
        .managed_packages
        .insert("p".into(), did(&a));
    let here = m.cluster.clone();
    assert!(m
        .run_unproven(handover(&here, ("p", &did(&a), &did(&b), 0), &a, "alice"))
        .is_err());
    assert!(m.state.operator_manages("p", &did(&a)));
}

/// A handover's proof of the taking key is bounded like the other fields.
#[test]
fn an_oversized_taker_proof_is_refused_as_too_long() {
    let mut m = handover_fixture();
    let (a, b) = (key(1), key(2));
    let here = m.cluster.clone();
    let mut cmd = handover(&here, ("p", &did(&a), &did(&b), 0), &a, "alice");
    if let SystemCmd::HandOverPackage { to_proof, .. } = &mut cmd {
        to_proof.signature = "A".repeat(crate::system::MAX_BINDING_FIELD_BYTES + 1);
    }
    let refused = m.run_unproven(cmd).unwrap_err();
    assert!(refused.message().contains("128 bytes"), "{refused}");
}

/// A release signed by the key a handover brought in is a signer change for an instance on
/// an older release: the log alone classifies the crossing red, so a green claim for it
/// (a proposer logging the rotation as a quiet update) is refused at apply.
#[test]
fn crossing_a_handover_is_red_in_the_log() {
    use crate::system::UPGRADE_CLASS_MISMATCH;
    use calimero_bundle::update::{Class, Reason};
    let (a, b) = (key(1), key(2));
    let mut m = handover_fixture();
    let here = m.cluster.clone();
    let _ok = m
        .run_unproven(handover(&here, ("p", &did(&a), &did(&b), 0), &a, "alice"))
        .unwrap();
    let _ok = m.run_unproven(install_signed(&b, "1.3.0")).unwrap();
    let to = |class| {
        let mut cmd = upgrade_to("kv", "alice", "b-1.3.0", Some(("p", "1.3.0")));
        if let SystemCmd::UpgradeApp { class: c, .. } = &mut cmd {
            *c = Some(class);
        }
        cmd
    };
    assert_eq!(
        m.run_unproven(to(green())).unwrap_err(),
        UPGRADE_CLASS_MISMATCH,
        "a green claim for the crossing"
    );
    let red = crate::types::UpgradeClass {
        class: Class::Red,
        reasons: vec![Reason::SignerChanged {
            member: None,
            from: did(&a),
            to: did(&b),
        }],
    };
    let _ok = m.run_unproven(to(red)).unwrap();
    assert_eq!(m.state.apps.records["kv"].bundle, "b-1.3.0");
}

/// The names a package's host had under the keys it was handed over from, for a passkey made
/// under one to answer under the next, and no name for a package no key handed on.
#[test]
fn a_package_host_keeps_its_names_under_earlier_keys() {
    let (a, b, c) = (key(1), key(2), key(3));
    let mut m = handover_fixture();
    let here = m.cluster.clone();
    let site = crate::origins::Site {
        package: "p".into(),
        deployment: None,
    };
    assert!(m.state.served_sites_before(&site).is_empty());
    for (from, to, generation) in [(&a, &b, 0), (&b, &c, 1)] {
        let _ok = m
            .run_unproven(handover(
                &here,
                ("p", &did(from), &did(to), generation),
                from,
                "alice",
            ))
            .unwrap();
    }
    assert_eq!(
        m.state.served_site(&site),
        Some(format!("package:p:{}", did(&c)))
    );
    assert_eq!(
        m.state.served_sites_before(&site),
        vec![
            format!("package:p:{}", did(&a)),
            format!("package:p:{}", did(&b))
        ]
    );
    assert!(m
        .state
        .live_sites()
        .contains(&format!("package:p:{}", did(&a))));
}

/// A release recorded without the methods it calls as the person (`uses.<ref>.methods`) takes
/// them when it is installed again, and a record that has them keeps them.
#[test]
fn installing_a_release_again_fills_the_methods_its_record_did_not_keep() {
    let with = |methods: Value| -> super::PackageVersion {
        serde_json::from_value(json!({
            "version": "1.0.0", "mpk": "ab", "mpkSize": 3, "source": "upload",
            "services": { "": "cd" }, "installedBy": "alice", "installedAt": 7,
            "uses": { "cal": { "package": "q", "range": "^1", "methods": methods } },
        }))
        .unwrap()
    };
    let mut bare = with(json!(["m"]));
    bare.uses.get_mut("cal").unwrap().methods = None;
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_authorized(account("alice")).unwrap();
    let install = |release: super::PackageVersion| SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release,
    };
    let methods = |m: &SystemMachine| {
        m.state.packages.records["p"].versions["1.0.0"].uses["cal"]
            .methods
            .clone()
    };
    let _ok = m.run_authorized(install(bare)).unwrap();
    assert_eq!(methods(&m), None);
    let _ok = m.run_authorized(install(with(json!(["m"])))).unwrap();
    assert_eq!(methods(&m), Some(vec!["m".to_owned()]));
    let _ok = m.run_authorized(install(with(json!(["other"])))).unwrap();
    assert_eq!(methods(&m), Some(vec!["m".to_owned()]));
}

/// `publishing` with `p` signed by key 7, bound to `pub`, on a cluster that brings handovers.
fn governed_by_pub() -> (SystemMachine, ed25519_dalek::SigningKey, String) {
    let (ka, a) = publisher_key(7);
    let mut m = publishing(&a, "publisher");
    *m.state.cluster_version = Some("1.0.2".into());
    let _ok = m
        .run_unproven(bind(&ka, &a, ("pub", "pub"), 0, "pam"))
        .unwrap();
    (m, ka, a)
}

/// Holding the old key is not enough to move an organization's package: the carrier must hold
/// `APPROVE_RELEASES` there, so a departed member or one without the capability is refused.
#[test]
fn a_governed_package_is_handed_over_only_by_an_approve_releases_holder() {
    use crate::system::packages::HANDOVER_NEEDS_APPROVE_RELEASES;
    use crate::types::caps::APPROVE_RELEASES;
    let (mut m, ka, a) = governed_by_pub();
    let (_kb, b) = publisher_key(8);
    for (who, why) in [
        ("cora", "an account outside the organization"),
        ("bob", "a member without the capability"),
    ] {
        let refused = m
            .run_unproven(handover("test", ("p", &a, &b, 0), &ka, who))
            .unwrap_err();
        assert_eq!(refused, HANDOVER_NEEDS_APPROVE_RELEASES, "{why}");
    }
    assert_eq!(m.state.packages.records["p"].signer_id, a, "nothing moved");

    let _prev = m
        .state
        .orgs
        .records
        .get_mut("pub")
        .unwrap()
        .capabilities
        .insert("bob".into(), APPROVE_RELEASES);
    let _ok = m
        .run_unproven(handover("test", ("p", &a, &b, 0), &ka, "bob"))
        .unwrap();
    assert_eq!(m.state.packages.records["p"].signer_id, b);
    assert_eq!(governs_p(&m).as_deref(), Some("pub"));
}

/// A package no organization governs is handed over on the old key's statement alone.
#[test]
fn an_ungoverned_package_is_handed_over_on_the_statement_alone() {
    let (ka, a) = publisher_key(7);
    let (_kb, b) = publisher_key(8);
    let mut m = publishing(&a, "publisher");
    *m.state.cluster_version = Some("1.0.2".into());
    let _ok = m
        .run_unproven(handover("test", ("p", &a, &b, 0), &ka, "cora"))
        .unwrap();
    assert_eq!(m.state.packages.records["p"].signer_id, b);
}

/// A change to a package's or an instance's origins, or to the organization's backup key, is
/// judged on the standing it carries, whatever root's copy of the organization says.
#[test]
fn origins_and_backup_keys_are_judged_on_the_standing_a_command_carries() {
    use crate::types::{Org, OrgRole};

    let mut m = instance_of_a_shared_bundle();
    let org = m.state.apps.records["a"].org.clone();
    let _prev = m.state.packages.publishers.insert(
        "did:key:z".into(),
        super::PublisherBinding {
            org: org.clone(),
            generation: 1,
        },
    );
    let _ok = m.run_authorized(account("dan")).unwrap();
    let as_role = |role: OrgRole| -> Org {
        serde_json::from_value(json!({
            "orgId": org, "name": org, "members": { "dan": role }, "teams": {},
        }))
        .unwrap()
    };
    let on = json!({ "origin": NOTES, "rp_id": "notes.example.com", "registration": "r" });
    let holder = super::BackupHolder::Org(org.clone());
    let changes = [
        ("addAppOrigin", json!({ "app_id": "a" })),
        ("removeAppOrigin", json!({ "app_id": "a" })),
        ("addPackageOrigin", json!({ "package": "q" })),
        ("removePackageOrigin", json!({ "package": "q" })),
        (
            "setBackupKey",
            json!({ "holder": holder, "public_key": "ab".repeat(32), "proof": null }),
        ),
    ];
    for (roots, carried, allowed) in [
        (OrgRole::Admin, Some(OrgRole::Member), false),
        (OrgRole::Member, Some(OrgRole::Admin), true),
        (OrgRole::Member, None, false),
        (OrgRole::Admin, None, true),
    ] {
        let _prev = m
            .state
            .orgs
            .records
            .get_mut(&org)
            .unwrap()
            .members
            .insert("dan".into(), roots);
        for (op, of) in &changes {
            let mut args = on.clone();
            let fields = args.as_object_mut().unwrap();
            fields.extend(of.as_object().unwrap().clone());
            fields.extend([("actor".into(), json!("dan")), ("at".into(), json!(1))]);
            if let Some(role) = carried {
                let _none = fields.insert("standing".into(), json!(as_role(role)));
            }
            let cmd = serde_json::from_value(json!({ "op": op, "args": args })).unwrap();
            let done = m.run_unproven(cmd);
            assert_eq!(done.is_ok(), allowed, "{op}, {roots:?} on root: {done:?}");
        }
    }
}

/// The owner of an app on a team, no admin, is judged on their place in that team, or in an
/// open team under one they are in: the standing for such an app carries both.
#[test]
fn an_owner_on_a_team_manages_the_origins_their_carried_team_says() {
    use crate::types::Org;

    let mut m = instance_of_a_shared_bundle();
    let org = m.state.apps.records["a"].org.clone();
    let _ok = m.run_authorized(account("dan")).unwrap();
    let app = m.state.apps.records.get_mut("a").unwrap();
    app.owner = "dan".into();
    app.access = serde_json::from_value(json!([{ "kind": "team", "team": "sub" }])).unwrap();
    let teams = app.access.teams().into_iter().cloned().collect::<Vec<_>>();
    let record = |rows: serde_json::Value| -> Org {
        serde_json::from_value(json!({
            "orgId": org, "name": org, "members": { "dan": "member", "kim": "member" },
            "teams": {
                "top": { "teamId": "top", "name": "top", "join": "invite", "members": rows },
                "sub": { "teamId": "sub", "name": "sub", "join": "everyone", "parent": "top" },
                "far": { "teamId": "far", "name": "far", "join": "invite" },
            },
            "defaultCapabilities": crate::types::caps::JOIN_OPEN_TEAMS,
        }))
        .unwrap()
    };
    for (rows, allowed) in [
        (json!({ "dan": false, "kim": false }), true),
        (json!({ "kim": false }), false),
    ] {
        let whole = record(rows);
        let carried = whole.standing_on("dan", teams.iter().map(String::as_str));
        assert_eq!(carried.teams.keys().collect::<Vec<_>>(), ["sub", "top"]);
        assert!(!json!(carried).to_string().contains("kim"), "{carried:?}");
        let mut cmd = add_app_origin();
        if let SystemCmd::AddAppOrigin {
            actor, standing, ..
        } = &mut cmd
        {
            *actor = "dan".into();
            *standing = Some(Box::new(carried));
        }
        let done = m.run_unproven(cmd);
        assert_eq!(done.is_ok(), allowed, "{done:?}");
    }
}

/// Binding a publisher's key and handing over a package an organization governs are judged on
/// the standing they carry, whichever way root's copy of the organization differs from it.
#[test]
fn a_binding_and_a_handover_are_judged_on_the_standing_they_carry() {
    use crate::types::caps::APPROVE_RELEASES;

    for (roots, carried, allowed) in [
        (APPROVE_RELEASES, Some(0), false),
        (0, Some(APPROVE_RELEASES), true),
        (0, None, false),
        (APPROVE_RELEASES, None, true),
    ] {
        let (mut m, ka, a) = governed_by_pub();
        let (kb, b) = publisher_key(8);
        let (_kc, c) = publisher_key(9);
        let pub_org = m.state.orgs.records.get_mut("pub").unwrap();
        let _prev = pub_org
            .capabilities
            .insert("bob".into(), carried.unwrap_or(0));
        let carries = carried.map(|_| Box::new(pub_org.standing_of(["bob"])));
        let _prev = pub_org.capabilities.insert("bob".into(), roots);
        let mut hand = handover("test", ("p", &a, &c, 0), &ka, "bob");
        if let SystemCmd::HandOverPackage { standing, .. } = &mut hand {
            standing.clone_from(&carries);
        }
        let mut bound = bind(&kb, &b, ("pub", "pub"), 0, "bob");
        if let SystemCmd::BindPublisher { standing, .. } = &mut bound {
            *standing = carries;
        }
        for (what, cmd) in [("bind", bound), ("hand over", hand)] {
            let done = m.run_unproven(cmd);
            assert_eq!(done.is_ok(), allowed, "{what}: {done:?}");
        }
    }
}

/// A standing read just before its organization was deleted binds no key to it and sets it no
/// backup key: the key stays free for another organization.
#[test]
fn a_standing_does_not_outlive_its_organization() {
    let (mut m, ..) = governed_by_pub();
    let (kb, b) = publisher_key(8);
    let _prev = m.state.packages.records.remove("p");
    let read = Some(Box::new(m.state.orgs.records["pub"].standing_of(["pam"])));
    let _ok = m
        .run_unproven(SystemCmd::DeleteOrg {
            org: "pub".into(),
            actor: "pam".into(),
            consent: Value::Null,
            at: 0,
        })
        .unwrap();

    let mut bound = bind(&kb, &b, ("pub", "pub"), 0, "pam");
    if let SystemCmd::BindPublisher { standing, .. } = &mut bound {
        standing.clone_from(&read);
    }
    let backup_key = SystemCmd::SetBackupKey {
        holder: BackupHolder::Org("pub".into()),
        public_key: "ab".repeat(32),
        actor: "pam".into(),
        at: 5,
        proof: Value::Null,
        standing: read,
    };
    for cmd in [bound, backup_key] {
        assert_eq!(m.run_unproven(cmd).unwrap_err(), crate::system::NO_SUCH_ORG);
    }
    assert!(!m.state.packages.publishers.contains_key(&b));
    assert!(m.state.recovery.backup_keys.is_empty());
}

/// Every node must know the handover, and one that carries a standing must apply that too.
#[test]
fn a_handover_with_a_standing_asks_for_both_features() {
    use crate::system::cluster_version::Feature;

    let ((ka, a), (_kb, b)) = (publisher_key(7), publisher_key(8));
    let (m, ..) = governed_by_pub();
    let mut hand = handover("test", ("p", &a, &b, 0), &ka, "pam");
    assert_eq!(hand.features(), [Feature::PackageHandover]);
    if let SystemCmd::HandOverPackage { standing, .. } = &mut hand {
        *standing = Some(Box::new(m.state.orgs.records["pub"].standing_of(["pam"])));
    }
    let both = [Feature::PackageHandover, Feature::CarriedStandings];
    assert_eq!(hand.features(), both);
}
