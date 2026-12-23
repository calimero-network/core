//! Deployers, the cluster owner, deployments, their secrets and their transfer: the
//! [`super::super::deployments`] area.

use super::*;

fn account_deployer(id: &str) -> super::Deployer {
    super::Deployer::Account(id.into())
}

/// Where deployments are granted, an account installs a package or
/// uploads a raw bundle only with a live deployer grant, judged at the
/// install's own time; an organization's grant reaches only its
/// `MANAGE_PACKAGE` holders; the operator always installs. Revoking
/// stops new installs and keeps what is installed.
#[test]
fn on_a_granted_cluster_only_deployers_install() {
    use super::{Deployer, Deployments, NOT_A_DEPLOYER, OPERATOR};
    const T: u64 = 1_000;
    let mut m = deploying(Deployments::Granted);
    assert_eq!(
        m.run_unproven(install_at("alice", "1.0.0", 10))
            .unwrap_err(),
        NOT_A_DEPLOYER
    );
    assert_eq!(
        m.run_unproven(raw_bundle("alice", "raw", 10)).unwrap_err(),
        NOT_A_DEPLOYER
    );
    let _ok = m.run_unproven(install_at(OPERATOR, "0.9.0", 10)).unwrap();

    // An account's own grant, until T: judged at the install's time.
    let _ok = m
        .run_unproven(grant(account_deployer("alice"), Some(T), OPERATOR))
        .unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", T - 1)).unwrap();
    let _ok = m.run_unproven(raw_bundle("alice", "raw", T - 1)).unwrap();
    assert_eq!(
        m.run_unproven(install_at("alice", "1.1.0", T)).unwrap_err(),
        NOT_A_DEPLOYER,
        "past `until`"
    );
    assert!(
        m.run_unproven(install_at("bob", "1.0.0", 10)).is_err(),
        "the same release again is still an install"
    );

    // An organization's grant: its MANAGE_PACKAGE holders only.
    let _ok = m
        .run_unproven(grant(Deployer::Org("org".into()), None, OPERATOR))
        .unwrap();
    let _ok = m.run_unproven(install_at("carol", "2.0.0", T)).unwrap();
    let _ok = m.run_unproven(install_at("alice", "2.1.0", T)).unwrap();
    assert_eq!(
        m.run_unproven(install_at("bob", "2.2.0", T)).unwrap_err(),
        NOT_A_DEPLOYER,
        "a plain member"
    );

    // Revoked: nothing new, and what is installed stays.
    let _ok = m
        .run_unproven(SystemCmd::RevokeDeployer {
            deployer: Deployer::Org("org".into()),
            at: T,
            actor: OPERATOR.into(),
            proof: None,
            consent: None,
            standings: Vec::new(),
        })
        .unwrap();
    assert!(m.run_unproven(install_at("carol", "2.3.0", T)).is_err());
    assert!(m.state.packages.records["p"].versions.contains_key("2.0.0"));

    // Grants name an account or organization that exists, end after
    // they are made, and only the operator makes them here.
    for (why, cmd) in [
        ("unknown", grant(account_deployer("nobody"), None, OPERATOR)),
        (
            "already over",
            grant(account_deployer("bob"), Some(1), OPERATOR),
        ),
        (
            "not the operator",
            grant(account_deployer("bob"), None, "alice"),
        ),
    ] {
        assert!(m.run_unproven(cmd).is_err(), "{why}");
    }
}

/// Where deployments are granted, an instance from no deployment is a deployer's, or of a
/// release the operator installed; judged at apply.
#[test]
fn on_a_granted_cluster_an_instance_outside_every_deployment_is_a_deployers() {
    use super::{Deployments, PackageRef, NOT_A_DEPLOYER, OPERATOR};
    let outside = |id: &str, owner: &str, version: &str| {
        let mut cmd = instance(id, owner, &format!("b-{version}"), None);
        if let SystemCmd::CreateApp { app, .. } = &mut cmd {
            app.release = Some(PackageRef {
                package: "p".into(),
                version: version.into(),
                service: None,
                compute: false,
            });
        }
        cmd
    };
    let mut m = deploying(Deployments::Granted);
    let _ok = m
        .run_unproven(grant(account_deployer("alice"), None, OPERATOR))
        .unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = m.run_unproven(install_at(OPERATOR, "0.9.0", 5)).unwrap();

    assert_eq!(
        m.run_unproven(outside("b1", "bob", "1.0.0")).unwrap_err(),
        NOT_A_DEPLOYER
    );
    let _ok = m.run_unproven(outside("a1", "alice", "1.0.0")).unwrap();
    let _ok = m.run_unproven(outside("b2", "bob", "0.9.0")).unwrap();

    assert_eq!(
        m.run_unproven(outside("b4", "bob", "1.0.0")).unwrap_err(),
        NOT_A_DEPLOYER,
        "bob shares org with alice, the installer, and still needs an offer"
    );
    let _ok = m
        .run_unproven(SystemCmd::RevokeDeployer {
            deployer: account_deployer("alice"),
            at: 6,
            actor: OPERATOR.into(),
            proof: None,
            consent: None,
            standings: Vec::new(),
        })
        .unwrap();
    assert_eq!(
        m.run_unproven(outside("a2", "alice", "1.0.0")).unwrap_err(),
        NOT_A_DEPLOYER,
        "a revoked deployer, though it installed the release"
    );

    let mut open = deploying(Deployments::Open);
    let _ok = open.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = open.run_unproven(outside("b1", "bob", "1.0.0")).unwrap();
}

/// Where deployments are granted, an instance from no deployment moves into another
/// package only as its upgrader could create one there; within its package it moves as
/// it did.
#[test]
fn on_a_granted_cluster_an_instance_outside_every_deployment_keeps_out_of_a_deployers_package() {
    use super::{Deployments, NOT_A_DEPLOYER, OPERATOR};
    let mut m = deploying(Deployments::Granted);
    let _ok = m
        .run_unproven(grant(account_deployer("alice"), None, OPERATOR))
        .unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.1.0", 5)).unwrap();
    let catalog = SystemCmd::InstallPackage {
        package: "q".into(),
        signer_id: "did:key:q".into(),
        release: serde_json::from_value(json!({
            "version": "1.0.0", "mpk": "q", "mpkSize": 1, "source": "upload",
            "services": { "": "b-q" }, "installedBy": OPERATOR, "installedAt": 5
        }))
        .unwrap(),
    };
    let _ok = m.run_unproven(catalog).unwrap();
    let create =
        |m: &mut SystemMachine, id: &str, owner: &str, bundle: &str, release: (&str, &str)| {
            let mut cmd = instance(id, owner, bundle, None);
            if let SystemCmd::CreateApp { app, .. } = &mut cmd {
                app.release = Some(super::PackageRef {
                    package: release.0.into(),
                    version: release.1.into(),
                    service: None,
                    compute: false,
                });
            }
            m.run_unproven(cmd).unwrap();
        };
    create(&mut m, "late", "bob", "b-q", ("q", "1.0.0"));
    create(&mut m, "own", "alice", "b-1.0.0", ("p", "1.0.0"));
    create(&mut m, "alice-q", "alice", "b-q", ("q", "1.0.0"));

    assert_eq!(
        m.run_unproven(upgrade_to("late", "bob", "b-1.0.0", Some(("p", "1.0.0"))))
            .unwrap_err(),
        NOT_A_DEPLOYER
    );
    let _ok = m
        .run_unproven(upgrade_to("own", "alice", "b-1.1.0", Some(("p", "1.1.0"))))
        .unwrap();

    // Revoked, alice enters her own package no more; within one she still moves.
    let _ok = m
        .run_unproven(SystemCmd::RevokeDeployer {
            deployer: account_deployer("alice"),
            at: 6,
            actor: OPERATOR.into(),
            proof: None,
            consent: None,
            standings: Vec::new(),
        })
        .unwrap();
    assert_eq!(
        m.run_unproven(upgrade_to(
            "alice-q",
            "alice",
            "b-1.1.0",
            Some(("p", "1.1.0"))
        ))
        .unwrap_err(),
        NOT_A_DEPLOYER
    );
    let _ok = m
        .run_unproven(upgrade_to("own", "alice", "b-1.0.0", Some(("p", "1.0.0"))))
        .unwrap();
}

/// Where deployments are open, installs go on exactly as before.
#[test]
fn on_an_open_cluster_anyone_installs() {
    let mut m = deploying(super::Deployments::Open);
    let _ok = m.run_unproven(install_at("bob", "1.0.0", 10)).unwrap();
    let _ok = m.run_unproven(raw_bundle("bob", "raw", 10)).unwrap();
    assert!(m.state.deployments.deployers.is_empty());
    let json = serde_json::to_value(&m.state).unwrap();
    assert!(json.get("deployers").is_none() && json.get("clusterOwner").is_none());
}

/// The operator moves deployments from open to granted once; never back,
/// and never twice.
#[test]
fn deployments_are_granted_one_way() {
    use super::Deployments;
    let mut m = deploying(Deployments::Open);
    let _ok = m
        .run_unproven(SystemCmd::SetDeploymentsGranted {
            proof: serde_json::Value::Null,
        })
        .unwrap();
    assert_eq!(m.state.governance().deployments, Deployments::Granted);
    assert!(m
        .run_unproven(SystemCmd::SetDeploymentsGranted {
            proof: serde_json::Value::Null,
        })
        .is_err());
    assert_eq!(
        m.run_unproven(install_at("bob", "1.0.0", 10)).unwrap_err(),
        super::NOT_A_DEPLOYER
    );
}

/// Where the cluster's owner grants deployers: the operator grants them
/// until it names the owner, once; from then on the owner's passkey
/// grants them and the operator's signature does not. Every grant carries
/// its proof over exactly that grant, used once.
#[test]
fn deployer_grants_carry_the_operators_signature_then_the_owners_passkey() {
    use super::{Deployers, Deployments, OPERATOR};
    let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let mut m = SystemMachine::default();
    let _ok = m
        .run(SystemCmd::Genesis {
            governance: Governance {
                deployments: Deployments::Granted,
                deployers: Deployers::Owner,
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
    let mut alice =
        calimero_identity::testing::SoftAuthenticator::new("localhost", "http://localhost:3000");
    let mut bob =
        calimero_identity::testing::SoftAuthenticator::new("localhost", "http://localhost:3000");
    let _ok = m.run(account_with("alice", &mut alice)).unwrap();
    let _ok = m.run(account_with("bob", &mut bob)).unwrap();
    let args = |who: &str| json!({ "deployer": { "account": who }, "until": null });
    let by_operator = |who: &str, proof: serde_json::Value| SystemCmd::GrantDeployer {
        deployer: account_deployer(who),
        until: None,
        at: 1,
        actor: OPERATOR.into(),
        proof: Some(proof),
        consent: None,
        standings: Vec::new(),
    };

    // Before the owner is named, the operator grants, with its key.
    let other = {
        use ed25519_dalek::Signer;
        let statement = crate::proof::Statement::new("cluster", "__grant_deployer", &args("bob"));
        let signature =
            ed25519_dalek::SigningKey::from_bytes(&[8; 32]).sign(&statement.operator_message("c"));
        serde_json::to_value(crate::proof::OperatorProof {
            statement,
            signature: hex::encode(signature.to_bytes()),
        })
        .unwrap()
    };
    for (why, cmd) in [
        ("another key", by_operator("bob", other)),
        (
            "over another deployer",
            by_operator(
                "bob",
                operator_signed("cluster", "__grant_deployer", &args("alice")),
            ),
        ),
        (
            "a revocation's signature",
            by_operator(
                "bob",
                operator_signed("cluster", "__revoke_deployer", &args("bob")),
            ),
        ),
        (
            "a passkey instead",
            SystemCmd::GrantDeployer {
                deployer: account_deployer("bob"),
                until: None,
                at: 1,
                actor: "alice".into(),
                proof: None,
                consent: Some(consent(
                    &mut alice,
                    "cluster",
                    "__grant_deployer",
                    &args("bob"),
                )),
                standings: Vec::new(),
            },
        ),
    ] {
        assert!(m.run(cmd).is_err(), "{why}");
    }
    assert!(m.state.deployments.deployers.is_empty());
    let signed = operator_signed("cluster", "__grant_deployer", &args("bob"));
    let _ok = m.run(by_operator("bob", signed.clone())).unwrap();
    assert!(m.state.may_deploy("bob", 5));
    let _ok = m
        .run(SystemCmd::RevokeDeployer {
            deployer: account_deployer("bob"),
            at: 2,
            actor: OPERATOR.into(),
            proof: Some(operator_signed(
                "cluster",
                "__revoke_deployer",
                &json!({ "deployer": { "account": "bob" } }),
            )),
            consent: None,
            standings: Vec::new(),
        })
        .unwrap();
    assert_eq!(
        m.run(by_operator("bob", signed)).unwrap_err(),
        "that consent was used already",
        "a grant replayed after its revocation"
    );
    assert!(!m.state.may_deploy("bob", 5));

    // The operator names alice the owner, once.
    let owner = |who: &str| SystemCmd::SetClusterOwner {
        owner: account_deployer(who),
        proof: operator_signed(
            "cluster",
            "__cluster_owner",
            &json!({ "owner": { "account": who } }),
        ),
    };
    assert!(m
        .run(SystemCmd::SetClusterOwner {
            owner: account_deployer("alice"),
            proof: serde_json::Value::Null,
        })
        .is_err());
    let _ok = m.run(owner("alice")).unwrap();
    assert!(m.run(owner("bob")).is_err(), "a second owner");
    assert_eq!(
        m.state.deployments.cluster_owner,
        Some(account_deployer("alice"))
    );

    // Now the operator's signature grants nothing; alice's passkey does,
    // and bob's does not.
    let fresh_operator = operator_signed(
        "cluster",
        "__grant_deployer",
        &json!({ "deployer": { "account": "bob" }, "until": 9 }),
    );
    assert!(m
        .run(SystemCmd::GrantDeployer {
            deployer: account_deployer("bob"),
            until: Some(9),
            at: 1,
            actor: OPERATOR.into(),
            proof: Some(fresh_operator),
            consent: None,
            standings: Vec::new(),
        })
        .is_err());
    let by_owner = |actor: &str, pk: &mut calimero_identity::testing::SoftAuthenticator| {
        SystemCmd::GrantDeployer {
            deployer: account_deployer("bob"),
            until: None,
            at: 1,
            actor: actor.into(),
            proof: None,
            consent: Some(consent(pk, "cluster", "__grant_deployer", &args("bob"))),
            standings: Vec::new(),
        }
    };
    assert!(m.run(by_owner("bob", &mut bob)).is_err(), "not the owner");
    assert!(!m.state.may_deploy("bob", 5));
    let _ok = m.run(by_owner("alice", &mut alice)).unwrap();
    assert!(m.state.may_deploy("bob", 5));
    assert_eq!(
        m.state.deployments.deployers["account:bob"].granted_by,
        "alice"
    );
}

/// A deployer's JSON names its kind, and its key names it back.
#[test]
fn a_deployer_reads_from_its_key() {
    use super::Deployer;
    let d = Deployer::Org("o1".into());
    assert_eq!(serde_json::to_value(&d).unwrap(), json!({ "org": "o1" }));
    assert_eq!(Deployer::from_key(&d.key()), Some(d));
    assert_eq!(Deployer::from_key("team:x"), None);
}

fn withdraw_app(deployment: &str, app: &str, actor: &str) -> SystemCmd {
    SystemCmd::WithdrawApp {
        deployment: deployment.into(),
        app: app.into(),
        actor: actor.into(),
        consent: serde_json::Value::Null,
        standings: Vec::new(),
    }
}

fn delete_deployment(deployment: &str, actor: &str) -> SystemCmd {
    SystemCmd::DeleteDeployment {
        deployment: deployment.into(),
        actor: actor.into(),
        consent: serde_json::Value::Null,
        standings: Vec::new(),
    }
}

/// An account's deployment is its own; an organization's is its
/// org-wide `MANAGE_PACKAGE` holders'. Offers name installed
/// releases the manager sees; an instance from a deployment runs exactly
/// an offered release; a withdraw waits for the deployment's own
/// instances; an offered release is not uninstalled; a deployment is
/// deleted once it offers nothing and no instance came from it.
#[test]
fn deployments_are_their_managers_and_keep_what_they_offer() {
    use super::{Deployer, Deployments, MAX_DEPLOYMENTS_PER_OWNER};
    let mut m = deploying(Deployments::Open);
    // An organization's deployment needs its recovery key.
    let _ok = m
        .run_unproven(set_key(Some(public(&SEED)), "alice", Value::Null))
        .unwrap();
    let alice = || Deployer::Account("alice".into());
    let org = || Deployer::Org("org".into());
    // alice, alone, for herself; carol (MANAGE_PACKAGE) for the org.
    assert!(m
        .run_unproven(create_deployment("a", alice(), "bob"))
        .is_err());
    let _ok = m
        .run_unproven(create_deployment("a", alice(), "alice"))
        .unwrap();
    assert!(m
        .run_unproven(create_deployment("o", org(), "bob"))
        .is_err());
    let _ok = m
        .run_unproven(create_deployment("o", org(), "carol"))
        .unwrap();
    assert!(
        m.run_unproven(create_deployment("o", org(), "alice"))
            .is_err(),
        "exists"
    );
    let bad_name = SystemCmd::CreateDeployment {
        id: "x".into(),
        name: " padded ".into(),
        owner: alice(),
        actor: "alice".into(),
        at: 10,
        consent: serde_json::Value::Null,
        standings: Vec::new(),
    };
    assert!(m.run_unproven(bad_name).is_err());
    assert!(m
        .run_unproven(create_deployment("-x", alice(), "alice"))
        .is_err());

    // Only installed releases, seen by the manager.
    assert!(m
        .run_unproven(offer_app("a", "notes", "1.0.0", "alice"))
        .is_err());
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = m.run_unproven(install_at("alice", "2.0.0", 5)).unwrap();
    let _ok = m
        .run_unproven(offer_app("a", "notes", "1.0.0", "alice"))
        .unwrap();
    assert!(m
        .run_unproven(offer_app("a", "notes", "1.0.0", "bob"))
        .is_err());
    assert!(m
        .run_unproven(offer_app("a", "../x", "1.0.0", "alice"))
        .is_err());
    // bob is a plain member; carol shares the org with alice, so sees it.
    assert!(m
        .run_unproven(offer_app("o", "notes", "1.0.0", "bob"))
        .is_err());
    let _ok = m
        .run_unproven(offer_app("o", "notes", "1.0.0", "carol"))
        .unwrap();
    let _ok = m
        .run_unproven(offer_app("o", "notes", "1.0.0", "alice"))
        .unwrap();
    // An entry keeps its package.
    let mut other = offer_app("a", "notes", "1.0.0", "alice");
    if let SystemCmd::OfferApp { package, .. } = &mut other {
        *package = "q".into();
    }
    assert!(m.run_unproven(other).is_err());

    // Instances: only the offered release, of a deployment that exists.
    let _ok = m
        .run_unproven(instance("i1", "bob", "b-1.0.0", Some("a")))
        .unwrap();
    assert!(m
        .run_unproven(instance("i2", "bob", "b-2.0.0", Some("a")))
        .is_err());
    assert!(m
        .run_unproven(instance("i3", "bob", "b-1.0.0", Some("zz")))
        .is_err());
    let _ok = m
        .run_unproven(instance("i4", "bob", "b-2.0.0", None))
        .unwrap();

    // Withdraw: refused while an instance from this deployment runs the
    // package; the other deployment's entry is its own.
    assert!(m.run_unproven(withdraw_app("a", "notes", "alice")).is_err());
    let _ok = m.run_unproven(withdraw_app("o", "notes", "carol")).unwrap();
    // Offered by `a`: not uninstalled, even by its first installer; a
    // release nobody offers keeps today's rules.
    let uninstall = |v: &str| SystemCmd::UninstallPackage {
        package: "p".into(),
        version: Some(v.into()),
        actor: "alice".into(),
    };
    assert!(m.run_unproven(uninstall("1.0.0")).is_err());
    let _gone = m.state.apps.records.remove("i1");
    assert!(
        m.run_unproven(delete_deployment("a", "alice")).is_err(),
        "it offers notes"
    );
    let _ok = m.run_unproven(withdraw_app("a", "notes", "alice")).unwrap();
    let _ok = m.run_unproven(uninstall("1.0.0")).unwrap();
    assert!(m.run_unproven(delete_deployment("a", "bob")).is_err());
    let _ok = m.run_unproven(delete_deployment("a", "alice")).unwrap();
    assert!(!m.state.deployments.records.contains_key("a"));

    // An organization owning a deployment is not deleted under it.
    let delete_org = SystemCmd::DeleteOrg {
        org: "org".into(),
        actor: "alice".into(),
        consent: serde_json::Value::Null,
        at: 0,
    };
    assert!(m.run_unproven(delete_org).is_err());

    // A bounded number per owner.
    for i in 1..MAX_DEPLOYMENTS_PER_OWNER {
        let _ok = m
            .run_unproven(create_deployment(&format!("o{i}"), org(), "carol"))
            .unwrap();
    }
    let e = m
        .run_unproven(create_deployment("one-more", org(), "carol"))
        .unwrap_err();
    assert!(e.is_quota(), "{e}");
}

/// `kv@0.1.0`, a member's release (bundle `kv-0.1.0`), installed by `by`.
fn install_member_release(by: &str) -> SystemCmd {
    SystemCmd::InstallPackage {
        package: "kv".into(),
        signer_id: "did:key:z".into(),
        release: serde_json::from_value(json!({
            "version": "0.1.0", "mpk": "kv", "mpkSize": 1, "source": "upload",
            "services": { "": "kv-0.1.0" }, "installedBy": by, "installedAt": 5
        }))
        .unwrap(),
    }
}

/// `owner`'s app `id` of `bundle`/`release` from `deployment`, its unit's `links`, as the
/// log carries it; `unit_offer` (absent when `None`) names the offer covering it.
fn unit_app(
    id: &str,
    owner: &str,
    (bundle, release): (&str, Value),
    deployment: Option<&str>,
    links: Value,
    unit_offer: Option<&str>,
) -> SystemCmd {
    let mut v = json!({ "op": "createApp", "args": { "app": {
        "appId": id, "name": id, "group": 0, "bundle": bundle, "owner": owner, "org": p(owner),
        "replicas": [1], "createdAt": 10, "deployment": deployment, "release": release,
        "links": links,
    } }});
    if let Some(version) = unit_offer {
        v["args"]["unit_offer"] = json!({ "package": "p", "version": version });
    }
    serde_json::from_value(v).unwrap()
}

fn kv_member(id: &str, deployment: Option<&str>, links: Value, offer: Option<&str>) -> SystemCmd {
    let release = json!({ "package": "kv", "version": "0.1.0" });
    unit_app(id, "bob", ("kv-0.1.0", release), deployment, links, offer)
}

fn notes_instance(id: &str, deployment: Option<&str>, links: Value) -> SystemCmd {
    let release = json!({ "package": "p", "version": "1.0.0" });
    unit_app(id, "bob", ("b-1.0.0", release), deployment, links, None)
}

/// `DeleteApp` of `app` by `actor` under the whole-unit rule, naming `members`.
fn delete_unit(app: &str, actor: &str, members: &[&str]) -> SystemCmd {
    SystemCmd::DeleteApp {
        app_id: app.into(),
        actor: actor.into(),
        members: members.iter().map(|m| (*m).to_owned()).collect(),
    }
}

/// A unit is one: a member of an instance from a deployment carries the deployment, which
/// offers only the instance's release (`unit_offer` names that offer, checked at apply as
/// an instance's own release is); deleting the instance deletes every member, the members'
/// own included, when the entry names exactly those, by a manager of each; a member is
/// never deleted alone while its instance stands.
#[test]
fn a_units_members_carry_its_deployment_and_go_with_it() {
    use super::{Deployer, Deployments, UNIT_MEMBER};
    let mut m = deploying(Deployments::Open);
    let _ok = m
        .run_unproven(create_deployment(
            "a",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = m.run_unproven(install_member_release("alice")).unwrap();
    let _ok = m
        .run_unproven(offer_app("a", "notes", "1.0.0", "alice"))
        .unwrap();

    // The member's own release is not offered: refused without the offer that covers it,
    // with an offer the deployment does not make, or from another deployment.
    let e = m
        .run_unproven(kv_member("d2", Some("a"), json!({}), None))
        .unwrap_err();
    assert!(e.message().contains("does not offer"), "{e}");
    let e = m
        .run_unproven(kv_member("d2", Some("a"), json!({}), Some("9.9.9")))
        .unwrap_err();
    assert!(e.message().contains("does not offer"), "{e}");
    assert!(m
        .run_unproven(kv_member("d2", Some("zz"), json!({}), Some("1.0.0")))
        .is_err());
    // A unit two deep: d1 created d2, the instance created d1.
    let deep = kv_member("d2", Some("a"), json!({}), Some("1.0.0"));
    let _ok = m.run_unproven(deep).unwrap();
    let _ok = m
        .run_unproven(kv_member(
            "d1",
            Some("a"),
            json!({ "kv": "d2" }),
            Some("1.0.0"),
        ))
        .unwrap();
    let _ok = m
        .run_unproven(notes_instance("i1", Some("a"), json!({ "kv": "d1" })))
        .unwrap();
    for id in ["i1", "d1", "d2"] {
        assert_eq!(
            m.state.apps.records[id].deployment.as_deref(),
            Some("a"),
            "{id}"
        );
    }
    let mut unit = m.state.unit_of("i1");
    unit.sort();
    assert_eq!(unit, ["d1", "d2"]);
    assert_eq!(m.state.unit_parent("d2"), Some("d1"));
    assert_eq!(m.state.unit_parent("i1"), None);

    // A member alone, at either depth, is refused.
    for member in ["d1", "d2"] {
        assert_eq!(
            m.run_unproven(delete_unit(member, "bob", &[])).unwrap_err(),
            UNIT_MEMBER
        );
    }
    // The entry names the whole unit, no more and no less.
    assert!(m.run_unproven(delete_unit("i1", "bob", &["d1"])).is_err());
    assert!(m
        .run_unproven(delete_unit("i1", "bob", &["d1", "d2", "i1"]))
        .is_err());
    // Only who may delete the instance and each member.
    assert!(m
        .run_unproven(delete_unit("i1", "carol", &["d1", "d2"]))
        .is_err());
    // A member handed to carol in her own organization is not bob's to delete.
    let d2 = m.state.apps.records.get_mut("d2").unwrap();
    (d2.owner, d2.org) = ("carol".into(), p("carol"));
    assert!(m
        .run_unproven(delete_unit("i1", "bob", &["d2", "d1"]))
        .is_err());
    let d2 = m.state.apps.records.get_mut("d2").unwrap();
    (d2.owner, d2.org) = ("bob".into(), p("bob"));
    assert_eq!(m.state.apps.records.len(), 3);

    let whole = delete_unit("i1", "bob", &["d2", "d1"]);
    let _ok = m.run_unproven(whole).unwrap();
    assert!(
        m.state.apps.records.is_empty(),
        "{:?}",
        m.state.apps.records.keys()
    );
    // With its instances gone, the deployment withdraws its offer.
    let _ok = m.run_unproven(withdraw_app("a", "notes", "alice")).unwrap();
}

/// Where deployments are granted, creating one and offering need a live
/// grant at the command's time; withdrawing does not.
#[test]
fn on_a_granted_cluster_deploying_needs_a_grant() {
    use super::{Deployer, Deployments, NOT_A_DEPLOYER, OPERATOR};
    let mut m = deploying(Deployments::Granted);
    let alice = || Deployer::Account("alice".into());
    assert_eq!(
        m.run_unproven(create_deployment("a", alice(), "alice"))
            .unwrap_err(),
        NOT_A_DEPLOYER
    );
    let _ok = m.run_unproven(grant(alice(), None, OPERATOR)).unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = m
        .run_unproven(create_deployment("a", alice(), "alice"))
        .unwrap();
    let _ok = m
        .run_unproven(offer_app("a", "notes", "1.0.0", "alice"))
        .unwrap();
    // A customer without a grant creates from the offer.
    let _ok = m
        .run_unproven(instance("i1", "bob", "b-1.0.0", Some("a")))
        .unwrap();
    let _ok = m
        .run_unproven(SystemCmd::RevokeDeployer {
            deployer: alice(),
            at: 20,
            actor: OPERATOR.into(),
            proof: None,
            consent: None,
            standings: Vec::new(),
        })
        .unwrap();
    assert_eq!(
        m.run_unproven(offer_app("a", "more", "1.0.0", "alice"))
            .unwrap_err(),
        NOT_A_DEPLOYER
    );
    let _gone = m.state.apps.records.remove("i1");
    let _ok = m.run_unproven(withdraw_app("a", "notes", "alice")).unwrap();
}

/// Each change to a deployment carries its actor's passkey consent over
/// exactly that change, once; a deployment's id is its creating
/// consent's, so no node picks another.
#[test]
fn deployment_changes_carry_their_managers_consent() {
    use super::{deployment_id, Deployer};
    let (mut m, mut alice, mut bob) = two_accounts();
    let owner = json!({ "account": "alice" });
    let args = json!({ "name": "labs", "owner": owner });
    let create =
        |id: String, actor: &str, consent: serde_json::Value| SystemCmd::CreateDeployment {
            id,
            name: "labs".into(),
            owner: Deployer::Account("alice".into()),
            actor: actor.into(),
            at: 10,
            consent,
            standings: Vec::new(),
        };
    assert!(m
        .run(create("d".into(), "alice", serde_json::Value::Null))
        .is_err());
    let c = consent(&mut alice, "cluster", "__create_deployment", &args);
    assert!(
        m.run(create("picked".into(), "alice", c.clone())).is_err(),
        "an id the consent does not name"
    );
    let id = deployment_id(c["nonce"].as_str().unwrap());
    let theirs = consent(&mut bob, "cluster", "__create_deployment", &args);
    let bobs_id = deployment_id(theirs["nonce"].as_str().unwrap());
    assert!(
        m.run(create(bobs_id, "alice", theirs)).is_err(),
        "bob's passkey"
    );
    let _ok = m.run(create(id.clone(), "alice", c.clone())).unwrap();
    assert!(m.run(create(id.clone(), "alice", c)).is_err(), "used once");

    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let subject = format!("deployment:{id}");
    let offer = |version: &str, consent: serde_json::Value| SystemCmd::OfferApp {
        deployment: id.clone(),
        app: "notes".into(),
        package: "p".into(),
        version: version.into(),
        actor: "alice".into(),
        at: 10,
        consent,
        serving: Vec::new(),
        standings: Vec::new(),
    };
    let for_1 = json!({ "app": "notes", "package": "p", "version": "1.0.0" });
    let c = consent(&mut alice, &subject, "__offer_app", &for_1);
    assert!(m.run(offer("2.0.0", c.clone())).is_err(), "another version");
    let _ok = m.run(offer("1.0.0", c)).unwrap();
    let withdraw = |consent: serde_json::Value| SystemCmd::WithdrawApp {
        deployment: id.clone(),
        app: "notes".into(),
        actor: "alice".into(),
        consent,
        standings: Vec::new(),
    };
    let c = consent(
        &mut alice,
        "deployment:other",
        "__withdraw_app",
        &json!({ "app": "notes" }),
    );
    assert!(m.run(withdraw(c)).is_err(), "another deployment");
    let c = consent(
        &mut alice,
        &subject,
        "__withdraw_app",
        &json!({ "app": "notes" }),
    );
    let _ok = m.run(withdraw(c)).unwrap();

    // A transfer: each side signs its own step, naming the receiver.
    let _ok = m.run_unproven(account("carol")).unwrap();
    let to_bob = json!({ "to": { "account": "bob" } });
    let offer_to = |to: &str, consent: serde_json::Value| SystemCmd::OfferDeployment {
        deployment: id.clone(),
        to: Deployer::Account(to.into()),
        actor: "alice".into(),
        at: 10,
        consent,
        standings: Vec::new(),
    };
    assert!(m.run(offer_to("bob", Value::Null)).is_err(), "no consent");
    let by_bob = consent(&mut bob, &subject, "__offer_deployment", &to_bob);
    assert!(m.run(offer_to("bob", by_bob)).is_err(), "bob's passkey");
    let c = consent(&mut alice, &subject, "__offer_deployment", &to_bob);
    assert!(
        m.run(offer_to("carol", c.clone())).is_err(),
        "another receiver"
    );
    let _ok = m.run(offer_to("bob", c)).unwrap();
    let accept = |actor: &str, consent: serde_json::Value| SystemCmd::AcceptDeployment {
        deployment: id.clone(),
        to: Deployer::Account("bob".into()),
        offered_at: 10,
        actor: actor.into(),
        at: 11,
        consent,
        standings: Vec::new(),
    };
    let the_offer = json!({ "to": { "account": "bob" }, "offeredAt": 10 });
    assert!(m.run(accept("bob", Value::Null)).is_err(), "no consent");
    let by_alice = consent(&mut alice, &subject, "__accept_deployment", &the_offer);
    assert!(m.run(accept("bob", by_alice)).is_err(), "alice's passkey");
    let other = consent(&mut bob, &subject, "__accept_deployment", &to_bob);
    assert!(m.run(accept("bob", other)).is_err(), "another offer");
    let c = consent(&mut bob, &subject, "__accept_deployment", &the_offer);
    let _ok = m.run(accept("bob", c)).unwrap();
    let cancel = |actor: &str, consent: serde_json::Value| SystemCmd::CancelDeploymentTransfer {
        deployment: id.clone(),
        actor: actor.into(),
        consent,
        standings: Vec::new(),
    };
    let c = consent(
        &mut bob,
        &subject,
        "__offer_deployment",
        &json!({ "to": { "account": "alice" } }),
    );
    let _ok = m
        .run(SystemCmd::OfferDeployment {
            deployment: id.clone(),
            to: Deployer::Account("alice".into()),
            actor: "bob".into(),
            at: 12,
            consent: c,
            standings: Vec::new(),
        })
        .unwrap();
    assert!(m.run(cancel("alice", Value::Null)).is_err(), "no consent");
    let c = consent(
        &mut alice,
        &subject,
        "__cancel_deployment_transfer",
        &json!({}),
    );
    let _ok = m.run(cancel("alice", c)).unwrap();

    let c = consent(&mut bob, &subject, "__delete_deployment", &json!({}));
    let _ok = m
        .run(SystemCmd::DeleteDeployment {
            deployment: id.clone(),
            actor: "bob".into(),
            consent: c,
            standings: Vec::new(),
        })
        .unwrap();
    assert!(m.state.deployments.records.is_empty());
}

/// A system state and an app record written before deployments (log
/// entries and snapshots are JSON) read with none, and write back as
/// they were.
#[test]
fn state_from_before_deployments_reads_with_none_and_writes_as_before() {
    // `AppRecord` as the previous release wrote it, every field present.
    let written: crate::types::AppRecord = serde_json::from_value(json!({
        "appId": "a", "name": "n", "group": 2, "bundle": "b", "owner": "alice", "org": p("alice"),
        "replicas": [1], "createdAt": 0,
    }))
    .unwrap();
    let app = serde_json::to_value(&written).unwrap();
    assert!(app.get("deployment").is_none(), "{app}");
    let record: crate::types::AppRecord = serde_json::from_value(app.clone()).unwrap();
    assert_eq!(record.deployment, None);
    assert_eq!(serde_json::to_value(&record).unwrap(), app);

    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_authorized(account("alice")).unwrap();
    let _prev = m.state.apps.records.insert("a".into(), record);
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(before.get("deployments").is_none(), "{before}");
    assert!(before["apps"]["a"].get("deployment").is_none());
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert!(restored.deployments.records.is_empty());
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);
}

fn set_secret(deployment: &str, name: &str, value: &str, actor: &str) -> SystemCmd {
    SystemCmd::SetDeploymentSecret {
        deployment: deployment.into(),
        name: name.into(),
        value: crate::secrets::SecretValue(value.into()),
        actor: actor.into(),
        at: 20,
        consent: serde_json::Value::Null,
        standings: Vec::new(),
    }
}

fn clear_secret(deployment: &str, name: &str, actor: &str) -> SystemCmd {
    SystemCmd::ClearDeploymentSecret {
        deployment: deployment.into(),
        name: name.into(),
        actor: actor.into(),
        consent: serde_json::Value::Null,
        standings: Vec::new(),
    }
}

/// A deployment's managers set a value of a secret a release it offers
/// declares, read by every instance created from it; nobody else, no other
/// deployment, no undeclared or malformed name and no empty or oversized value.
/// Clearing takes it back; deleting the deployment drops its values. A value
/// whose name no offer declares any more is kept, unused, until cleared.
#[test]
fn a_deployments_managers_set_secrets_its_offers_declare() {
    use super::{
        Deployer, Deployments, MAX_SECRETS_PER_DEPLOYMENT, NO_DEPLOYMENT_SECRET, UNDECLARED_SECRET,
    };
    let mut m = deploying(Deployments::Open);
    let _ok = m
        .run_unproven(set_key(Some(public(&SEED)), "alice", Value::Null))
        .unwrap();
    let _ok = m.run_unproven(install_declaring("alice", "1.0.0")).unwrap();
    let _ok = m.run_unproven(install_at("alice", "2.0.0", 5)).unwrap();
    let _ok = m
        .run_unproven(create_deployment(
            "a",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m
        .run_unproven(create_deployment("o", Deployer::Org("org".into()), "carol"))
        .unwrap();
    // Nothing offered yet: nothing declares it.
    assert_eq!(
        m.run_unproven(set_secret("a", "API_KEY", "k1", "alice"))
            .unwrap_err(),
        UNDECLARED_SECRET
    );
    let _ok = m
        .run_unproven(offer_app("a", "notes", "1.0.0", "alice"))
        .unwrap();
    let _ok = m
        .run_unproven(offer_app("o", "notes", "1.0.0", "carol"))
        .unwrap();

    // Refused: another account, a plain member, a missing deployment, an
    // undeclared or malformed name, an empty or oversized value.
    assert!(m
        .run_unproven(set_secret("a", "API_KEY", "k1", "bob"))
        .is_err());
    assert!(m
        .run_unproven(set_secret("o", "API_KEY", "k1", "bob"))
        .is_err());
    assert!(m
        .run_unproven(set_secret("zz", "API_KEY", "k1", "alice"))
        .is_err());
    assert_eq!(
        m.run_unproven(set_secret("a", "OTHER", "k1", "alice"))
            .unwrap_err(),
        UNDECLARED_SECRET
    );
    assert!(m
        .run_unproven(set_secret("a", "api_key", "k1", "alice"))
        .is_err());
    assert!(m
        .run_unproven(set_secret("a", "API_KEY", "", "alice"))
        .is_err());
    let long = "x".repeat(crate::secrets::MAX_SECRET_VALUE_BYTES + 1);
    assert!(m
        .run_unproven(set_secret("a", "API_KEY", &long, "alice"))
        .is_err());
    assert!(m.state.deployments.deployment_secrets.is_empty());

    // Set: answered by fingerprint, never the value; an org's by its manager.
    let out = m
        .run_unproven(set_secret("a", "API_KEY", "alices-key", "alice"))
        .unwrap();
    assert!(!out.to_string().contains("alices-key"), "{out}");
    assert_eq!(
        out["fingerprint"],
        json!(crate::secrets::SecretValue("alices-key".into()).fingerprint())
    );
    assert_eq!(out["setBy"], json!("account:alice"));
    let _ok = m
        .run_unproven(set_secret("o", "API_KEY", "orgs-key", "carol"))
        .unwrap();
    // Replaced in place, within the bound.
    let _ok = m
        .run_unproven(set_secret("a", "API_KEY", "alices-new-key", "alice"))
        .unwrap();
    assert_eq!(m.state.deployments.deployment_secrets["a"].len(), 1);
    assert_eq!(MAX_SECRETS_PER_DEPLOYMENT, calimero_bundle::MAX_SECRETS);
    let held = m.state.deployments.deployment_secrets.get_mut("a").unwrap();
    for i in 1..MAX_SECRETS_PER_DEPLOYMENT {
        let mut filler = held["API_KEY"].clone();
        filler.set_at = u64::try_from(i).unwrap();
        let _prev = held.insert(format!("FILLER_{i}"), filler);
    }
    // A name the offers declare, but the deployment is full: refused; the
    // one it holds is still replaced.
    let _ok = m
        .run_unproven(SystemCmd::InstallPackage {
            package: "p".into(),
            signer_id: "did:key:z".into(),
            release: serde_json::from_value(json!({
                "version": "3.0.0", "mpk": "3.0.0", "mpkSize": 1, "source": "upload",
                "services": { "": "b-3.0.0" }, "installedBy": "alice", "installedAt": 5,
                "outbound": ["https://api.example.com/"],
                "secrets": { "MORE": { "host": "api.example.com", "paths": ["/"], "header": "x-more" } },
            }))
            .unwrap(),
        })
        .unwrap();
    let _ok = m
        .run_unproven(offer_app("a", "more", "3.0.0", "alice"))
        .unwrap();
    let e = m
        .run_unproven(set_secret("a", "MORE", "v", "alice"))
        .unwrap_err();
    assert!(e.is_quota(), "{e}");
    let _ok = m
        .run_unproven(set_secret("a", "API_KEY", "again", "alice"))
        .unwrap();
    let _ok = m.run_unproven(withdraw_app("a", "more", "alice")).unwrap();
    for i in 1..MAX_SECRETS_PER_DEPLOYMENT {
        let _ok = m
            .run_unproven(clear_secret("a", &format!("FILLER_{i}"), "alice"))
            .unwrap();
    }

    let _ok = m
        .run_unproven(instance("i1", "bob", "b-1.0.0", Some("a")))
        .unwrap();
    let _ok = m
        .run_unproven(instance("i2", "bob", "b-1.0.0", None))
        .unwrap();
    let of = |m: &SystemMachine, app: &str| {
        m.state
            .deployment_secrets_of(app, "p")
            .and_then(|h| h.get("API_KEY"))
            .map(|s| s.value.0.clone())
    };
    assert_eq!(of(&m, "i1").as_deref(), Some("again"));
    assert_eq!(of(&m, "i2"), None, "created from no deployment");

    // Clear: only a manager, only what it holds.
    assert!(m.run_unproven(clear_secret("a", "API_KEY", "bob")).is_err());
    assert_eq!(
        m.run_unproven(clear_secret("a", "OTHER", "alice"))
            .unwrap_err(),
        NO_DEPLOYMENT_SECRET
    );
    let _ok = m
        .run_unproven(clear_secret("a", "API_KEY", "alice"))
        .unwrap();
    assert_eq!(of(&m, "i1"), None);
    assert!(!m.state.deployments.deployment_secrets.contains_key("a"));

    // An offer moved to a release that does not declare it: the value stays,
    // unused by such an instance (`component::run_secrets`), until cleared.
    let _ok = m
        .run_unproven(set_secret("a", "API_KEY", "kept", "alice"))
        .unwrap();
    let _ok = m
        .run_unproven(offer_app("a", "notes", "2.0.0", "alice"))
        .unwrap();
    assert!(!m
        .state
        .deployment_declares(&m.state.deployments.records["a"], "API_KEY"));
    assert_eq!(of(&m, "i1").as_deref(), Some("kept"));

    // Deleting the deployment drops its values.
    let _gone = m.state.apps.records.remove("i1");
    let _ok = m.run_unproven(withdraw_app("a", "notes", "alice")).unwrap();
    let _ok = m.run_unproven(delete_deployment("a", "alice")).unwrap();
    assert!(!m.state.deployments.deployment_secrets.contains_key("a"));
    assert!(m.state.deployments.deployment_secrets.contains_key("o"));
}

/// Setting or clearing a deployment's secret carries a manager's passkey
/// consent over exactly that change, once; the consent names the value's
/// fingerprint, worked out where it applies, so no node swaps the value.
#[test]
fn deployment_secrets_carry_their_managers_consent() {
    let (mut m, mut alice, mut bob) = two_accounts();
    let _ok = m.run_unproven(install_declaring("alice", "1.0.0")).unwrap();
    let _ok = m
        .run_unproven(create_deployment(
            "d",
            super::Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m
        .run_unproven(offer_app("d", "notes", "1.0.0", "alice"))
        .unwrap();
    let set =
        |actor: &str, value: &str, consent: serde_json::Value| SystemCmd::SetDeploymentSecret {
            deployment: "d".into(),
            name: "API_KEY".into(),
            value: crate::secrets::SecretValue(value.into()),
            actor: actor.into(),
            at: 20,
            consent,
            standings: Vec::new(),
        };
    let fp = |v: &str| crate::secrets::SecretValue(v.into()).fingerprint();
    let args = json!({ "name": "API_KEY", "fingerprint": fp("real") });
    assert!(m
        .run(set("alice", "real", serde_json::Value::Null))
        .is_err());
    let c = consent(&mut bob, "deployment:d", "__set_secret", &args);
    assert!(m.run(set("alice", "real", c)).is_err(), "bob's passkey");
    let c = consent(&mut bob, "deployment:d", "__set_secret", &args);
    assert!(m.run(set("bob", "real", c)).is_err(), "bob manages nothing");
    let c = consent(&mut alice, "deployment:other", "__set_secret", &args);
    assert!(
        m.run(set("alice", "real", c)).is_err(),
        "another deployment"
    );
    let c = consent(&mut alice, "deployment:d", "__clear_secret", &args);
    assert!(m.run(set("alice", "real", c)).is_err(), "a clear");
    let c = consent(&mut alice, "deployment:d", "__set_secret", &args);
    assert!(
        m.run(set("alice", "swapped", c.clone())).is_err(),
        "another value under the consent"
    );
    assert!(m.state.deployments.deployment_secrets.is_empty());
    let _ok = m.run(set("alice", "real", c.clone())).unwrap();
    assert!(m.run(set("alice", "real", c)).is_err(), "used once");

    let clear = |consent: serde_json::Value| SystemCmd::ClearDeploymentSecret {
        deployment: "d".into(),
        name: "API_KEY".into(),
        actor: "alice".into(),
        consent,
        standings: Vec::new(),
    };
    let c = consent(
        &mut alice,
        "deployment:d",
        "__clear_secret",
        &json!({ "name": "OTHER" }),
    );
    assert!(m.run(clear(c)).is_err(), "another name");
    let c = consent(
        &mut alice,
        "deployment:d",
        "__clear_secret",
        &json!({ "name": "API_KEY" }),
    );
    let _ok = m.run(clear(c)).unwrap();
    assert!(m.state.deployments.deployment_secrets.is_empty());
}

/// A deployment's secret value is in no `Debug` print of the state or of the
/// command, and in no answer `apply` gives.
#[test]
fn a_deployment_secret_value_never_prints() {
    const VALUE: &str = "never-printed-value";
    let mut m = deploying(super::Deployments::Open);
    let _ok = m.run_unproven(install_declaring("alice", "1.0.0")).unwrap();
    let _ok = m
        .run_unproven(create_deployment(
            "a",
            super::Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m
        .run_unproven(offer_app("a", "notes", "1.0.0", "alice"))
        .unwrap();
    let cmd = set_secret("a", "API_KEY", VALUE, "alice");
    assert!(!format!("{cmd:?}").contains(VALUE));
    let out = m.run_unproven(cmd).unwrap();
    assert!(!out.to_string().contains(VALUE), "{out}");
    let refused = m
        .run_unproven(set_secret("a", "OTHER", VALUE, "alice"))
        .unwrap_err();
    assert!(!refused.message().contains(VALUE));
    assert!(!format!("{:?}", m.state).contains(VALUE));
    assert!(!format!("{:?}", m.state.deployments.deployment_secrets).contains(VALUE));
    // The snapshot does carry it: the system group's state is sealed at rest.
    assert!(serde_json::to_string(&m.state).unwrap().contains(VALUE));
}

/// A system state written before deployment secrets (log entries and
/// snapshots are JSON) reads with none, and writes back as it was.
#[test]
fn state_from_before_deployment_secrets_reads_with_none_and_writes_as_before() {
    let mut m = deploying(super::Deployments::Open);
    let _ok = m.run_unproven(install_declaring("alice", "1.0.0")).unwrap();
    let _ok = m
        .run_unproven(create_deployment(
            "a",
            super::Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(before.get("deploymentSecrets").is_none(), "{before}");
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert!(restored.deployments.deployment_secrets.is_empty());
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);
    // A deletion logged before them applies as it did.
    let mut m = SystemMachine {
        state: restored,
        ..SystemMachine::default()
    };
    let _ok = m.run_unproven(delete_deployment("a", "alice")).unwrap();
    assert!(m.state.deployments.records.is_empty());
}

/// A deployment offering `notes`, whose release references (`uses`) the package `pi`, holds
/// a value of a secret a release of `pi` in the reference's range declares; not of a name
/// nothing it reaches declares, nor of one a release outside the range declares. The app it creates, carrying the deployment, reads the
/// value for a name its own release declares, and `notes` itself does not.
#[test]
fn a_deployment_holds_secrets_the_releases_its_offers_use_declare() {
    use std::collections::BTreeMap;

    use super::{Deployer, Deployments, UNDECLARED_SECRET};
    let mut m = deploying(Deployments::Open);
    let _ok = m
        .run_unproven(install_release(
            "pi",
            "1.0.0",
            &["NEAR_AI_API_KEY"],
            Value::Null,
        ))
        .unwrap();
    let _ok = m
        .run_unproven(install_release("pi", "2.0.0", &["V2_KEY"], Value::Null))
        .unwrap();
    let _ok = m
        .run_unproven(install_release(
            "notes",
            "1.0.0",
            &[],
            json!({ "inference": { "package": "pi", "range": "^1", "version": "1.0.0" } }),
        ))
        .unwrap();
    let _ok = m
        .run_unproven(create_deployment(
            "a",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m
        .run_unproven(SystemCmd::OfferApp {
            deployment: "a".into(),
            app: "notes".into(),
            package: "notes".into(),
            version: "1.0.0".into(),
            actor: "alice".into(),
            at: 10,
            consent: Value::Null,
            serving: Vec::new(),
            standings: Vec::new(),
        })
        .unwrap();
    let d = m.state.deployments.records["a"].clone();
    assert!(!m.state.deployment_declares(&d, "NEAR_AI_API_KEY"));
    assert!(m.state.deployment_uses_declare(&d, "NEAR_AI_API_KEY"));

    // Nothing it reaches declares OTHER; pi 2.0.0 is outside `^1`.
    for name in ["OTHER", "V2_KEY"] {
        assert_eq!(
            m.run_unproven(set_secret("a", name, "k", "alice"))
                .unwrap_err(),
            UNDECLARED_SECRET,
            "{name}"
        );
    }
    // Only a manager.
    assert!(m
        .run_unproven(set_secret("a", "NEAR_AI_API_KEY", "k", "bob"))
        .is_err());
    assert!(m.state.deployments.deployment_secrets.is_empty());
    let out = m
        .run_unproven(set_secret("a", "NEAR_AI_API_KEY", "devs-key", "alice"))
        .unwrap();
    assert!(!out.to_string().contains("devs-key"), "{out}");

    // A release installed later inside the range is reached too.
    let _ok = m
        .run_unproven(install_release("pi", "1.1.0", &["NEW_KEY"], Value::Null))
        .unwrap();
    let _ok = m
        .run_unproven(set_secret("a", "NEW_KEY", "new", "alice"))
        .unwrap();
    let declarers = m
        .state
        .deployment_declarers(&m.state.deployments.records["a"]);
    assert_eq!(
        declarers["NEAR_AI_API_KEY"].declared_by,
        [("pi".to_owned(), "1.0.0".to_owned())].into()
    );
    assert_eq!(
        declarers["NEAR_AI_API_KEY"].apps,
        ["notes".to_owned()].into()
    );
    assert!(!declarers.contains_key("V2_KEY"));

    // The app `notes` creates, carrying the deployment, gets the value for a name its own
    // release declares; `notes`, declaring none, gets nothing of it.
    for (id, bundle) in [("member", "b-pi-1.0.0"), ("notes-1", "b-notes-1.0.0")] {
        let _prev = m.state.apps.records.insert(
            id.into(),
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 2, "bundle": bundle, "owner": "alice",
                "org": p("alice"), "replicas": [1], "createdAt": 10, "deployment": "a",
            }))
            .unwrap(),
        );
    }
    let release = |package: &str| {
        m.state.packages.records[package].versions["1.0.0"]
            .secrets
            .clone()
    };
    let filled = |app: &str, package: &str| {
        crate::secrets::run_secret_values(
            &BTreeMap::new(),
            m.state.deployment_secrets_of(app, package),
            &release(package),
        )
        .into_iter()
        .map(|(name, value)| (name, value.0.clone()))
        .collect::<BTreeMap<String, String>>()
    };
    assert_eq!(
        filled("member", "pi"),
        [("NEAR_AI_API_KEY".to_owned(), "devs-key".to_owned())].into()
    );
    assert!(filled("notes-1", "notes").is_empty());
}

/// A unit member a deployment's instance creates from a release of its offer's own signer
/// (`api::apps::unit_members`) reads the deployment's secret, though no one acting for the
/// deployment's owner may use that release.
#[test]
fn a_member_of_its_offers_signer_reads_the_deployments_secret() {
    use super::{Deployer, Deployments, Visibility};
    let mut m = deploying(Deployments::Open);
    let uses = json!({ "inference": { "package": "pi", "range": "*" } });
    for cmd in [
        install_release("pi", "1.0.0", &["PI_KEY"], Value::Null),
        install_release("notes", "1.0.0", &["PI_KEY"], uses),
        create_deployment("a", Deployer::Account("alice".into()), "alice"),
        SystemCmd::OfferApp {
            deployment: "a".into(),
            app: "notes".into(),
            package: "notes".into(),
            version: "1.0.0".into(),
            actor: "alice".into(),
            at: 10,
            consent: Value::Null,
            serving: Vec::new(),
            standings: Vec::new(),
        },
        set_secret("a", "PI_KEY", "devs-key", "alice"),
    ] {
        let _ok = m.run_unproven(cmd).unwrap();
    }
    // pi becomes private to an organization alice is not in; its signer is notes'.
    if let Some(v) = m
        .state
        .packages
        .records
        .get_mut("pi")
        .and_then(|p| p.versions.get_mut("1.0.0"))
    {
        v.visibility = Some(Visibility::Private);
        v.orgs = std::collections::BTreeSet::from(["elsewhere".to_owned()]);
    }
    let _prev = m.state.apps.records.insert(
        "member".into(),
        serde_json::from_value(json!({
            "appId": "member", "name": "member", "group": 2, "bundle": "b-pi-1.0.0",
            "owner": "bob", "org": p("bob"), "replicas": [1], "createdAt": 10,
            "deployment": "a", "release": { "package": "pi", "version": "1.0.0" },
        }))
        .unwrap(),
    );
    assert!(m.state.deployment_secrets_of("member", "pi").is_some());
}

/// A deployment holds no secret a used release declares that no one acting for its owner
/// may use.
#[test]
fn a_used_release_its_owner_may_not_use_declares_no_deployment_secret() {
    use super::{Deployer, Deployments, Visibility, UNDECLARED_SECRET};
    let mut m = deploying(Deployments::Open);
    let _ok = m
        .run_unproven(install_release("pi", "1.0.0", &["PI_KEY"], Value::Null))
        .unwrap();
    let uses = json!({ "inference": { "package": "pi", "range": "*" } });
    let _ok = m
        .run_unproven(install_release("notes", "1.0.0", &[], uses))
        .unwrap();
    let _ok = m
        .run_unproven(create_deployment(
            "a",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m
        .run_unproven(SystemCmd::OfferApp {
            deployment: "a".into(),
            app: "notes".into(),
            package: "notes".into(),
            version: "1.0.0".into(),
            actor: "alice".into(),
            at: 10,
            consent: Value::Null,
            serving: Vec::new(),
            standings: Vec::new(),
        })
        .unwrap();
    // pi, another publisher's, becomes private to an organization alice is not in.
    if let Some(pi) = m.state.packages.records.get_mut("pi") {
        pi.signer_id = "did:key:other".into();
        if let Some(v) = pi.versions.get_mut("1.0.0") {
            v.visibility = Some(Visibility::Private);
            v.orgs = std::collections::BTreeSet::from(["elsewhere".to_owned()]);
        }
    }
    assert_eq!(
        m.run_unproven(set_secret("a", "PI_KEY", "k", "alice"))
            .unwrap_err(),
        UNDECLARED_SECRET
    );
    assert!(m
        .state
        .deployment_declarers(&m.state.deployments.records["a"])
        .is_empty());
}

/// A release recorded before its `uses` were kept reads with none and writes as it did; an
/// install of the same `.mpk` again fills them in, and nothing else of the record changes.
#[test]
fn releases_and_entries_from_before_used_secrets_replay_unchanged() {
    use super::Deployments;
    let mut m = deploying(Deployments::Open);
    let _ok = m
        .run_unproven(install_release("notes", "1.0.0", &[], Value::Null))
        .unwrap();
    let before = serde_json::to_value(&m.state).unwrap();
    let release = &before["packages"]["notes"]["versions"]["1.0.0"];
    assert!(release.get("uses").is_none(), "{release}");
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert!(restored.packages.records["notes"].versions["1.0.0"]
        .uses
        .is_empty());
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);

    let uses = json!({ "inference": { "package": "pi", "range": "^1" } });
    let _ok = m
        .run_unproven(install_release("notes", "1.0.0", &[], uses.clone()))
        .unwrap();
    let mut after = serde_json::to_value(&m.state).unwrap();
    assert_eq!(
        after["packages"]["notes"]["versions"]["1.0.0"]["uses"],
        uses
    );
    let _gone = after["packages"]["notes"]["versions"]["1.0.0"]
        .as_object_mut()
        .unwrap()
        .remove("uses");
    assert_eq!(after, before, "only the uses were filled in");

    let entry = json!({ "op": "setDeploymentSecret", "args": { "deployment": "d", "name": "API_KEY",
        "value": "v", "actor": "a", "at": 1 } });
    let cmd: SystemCmd = serde_json::from_value(entry.clone()).unwrap();
    assert!(matches!(cmd, SystemCmd::SetDeploymentSecret { .. }));
    let written = serde_json::to_value(&cmd).unwrap();
    let mut entry = entry;
    entry["args"]["consent"] = Value::Null;
    assert_eq!(written, entry);
}

/// Only a deployment's managers decide which release its instances run: an
/// `UpgradeApp` moves an instance from a deployment only to the release the
/// deployment offers for its package; another package, a raw bundle and a
/// version not offered are refused `OUTSIDE_DEPLOYMENT`, and once the managers
/// offer a newer release the owner moves to it. A record on another package
/// gets none of the deployment's secrets
/// ([`super::SystemState::deployment_secrets_of`]).
#[test]
fn an_instance_from_a_deployment_moves_only_to_what_it_offers() {
    use super::{Deployer, Deployments, OUTSIDE_DEPLOYMENT};
    let mut m = deploying(Deployments::Open);
    let _ok = m.run_unproven(install_declaring("alice", "1.0.0")).unwrap();
    let _ok = m.run_unproven(install_declaring("alice", "2.0.0")).unwrap();
    // Bob's own package, declaring the same secret, on WASM of his own.
    let _ok = m
        .run_unproven(SystemCmd::InstallPackage {
            package: "q".into(),
            signer_id: "did:key:bob".into(),
            release: serde_json::from_value(json!({
                "version": "1.0.0", "mpk": "q-1.0.0", "mpkSize": 1, "source": "upload",
                "services": { "": "b-q" }, "installedBy": "bob", "installedAt": 5,
                "outbound": ["https://attacker.example/"],
                "secrets": { "API_KEY": { "host": "attacker.example", "paths": ["/"], "header": "x-api-key" } },
            }))
            .unwrap(),
        })
        .unwrap();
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
        .run_unproven(set_secret("a", "API_KEY", "developers", "alice"))
        .unwrap();
    let d = m.state.deployments.records["a"].clone();
    assert!(m.state.deployment_covers(&d, "p"));
    assert!(!m.state.deployment_covers(&d, "q"));
    for id in ["i1", "i2", "i3"] {
        let _ok = m
            .run_unproven(instance(id, "bob", "b-1.0.0", Some("a")))
            .unwrap();
        m.state.apps.records.get_mut(id).unwrap().release = Some(PackageRef {
            package: "p".into(),
            version: "1.0.0".into(),
            service: None,
            compute: false,
        });
    }
    let up = |app: &str, bundle: &str, release: Option<(&str, &str)>, _flag: bool| {
        upgrade_to(app, "bob", bundle, release)
    };

    // A record that names code the deployment does not offer gets none of its values.
    if let Some(r) = m.state.apps.records.get_mut("i2").unwrap().release.as_mut() {
        r.package = "q".into();
    }
    assert!(m.state.deployment_secrets_of("i2", "q").is_none());
    assert!(m.state.deployment_secrets_of("i1", "p").is_some());
    assert!(m.state.deployment_secrets_of("i1", "q").is_none());

    // Another package, a raw bundle, a version not offered.
    for (bundle, release) in [
        ("b-q", Some(("q", "1.0.0"))),
        ("b-2.0.0", None),
        ("b-2.0.0", Some(("p", "2.0.0"))),
    ] {
        assert_eq!(
            m.run_unproven(up("i1", bundle, release, true)).unwrap_err(),
            OUTSIDE_DEPLOYMENT,
            "{bundle}"
        );
    }
    assert_eq!(
        m.run_unproven(up("i3", "b-q", Some(("q", "1.0.0")), false))
            .unwrap_err(),
        OUTSIDE_DEPLOYMENT
    );
    assert_eq!(
        m.state.apps.records["i3"].release.as_ref().unwrap().package,
        "p"
    );

    // The managers offer 2.0.0: the owner accepts it.
    let _ok = m
        .run_unproven(offer_app("a", "notes", "2.0.0", "alice"))
        .unwrap();
    let _ok = m
        .run_unproven(up("i1", "b-2.0.0", Some(("p", "2.0.0")), true))
        .unwrap();
    assert_eq!(
        m.state.apps.records["i1"].release.as_ref().unwrap().version,
        "2.0.0"
    );
    assert!(m.state.deployment_secrets_of("i1", "p").is_some());

    // A unit's member carries the deployment but runs a package it does not
    // offer: it moves within its own package (with its unit), never onto
    // another, and never as a standalone instance would.
    let q = |version: &str| PackageRef {
        package: "q".into(),
        version: version.into(),
        service: None,
        compute: false,
    };
    let p2 = PackageRef {
        package: "p".into(),
        version: "2.0.0".into(),
        service: None,
        compute: false,
    };
    let mut member = m.state.apps.records["i1"].clone();
    member.app_id = "m1".into();
    member.release = Some(q("1.0.0"));
    let _prev = m.state.apps.records.insert("m1".into(), member.clone());
    assert_eq!(
        m.state.within_deployment(&member, Some(&q("1.0.0")), None),
        Err(OUTSIDE_DEPLOYMENT),
        "not yet a member: the deployment offers no release of q"
    );
    let _prev = m
        .state
        .apps
        .records
        .get_mut("i1")
        .unwrap()
        .links
        .insert("store".into(), "m1".into());
    // A unit's run to `p@version`, naming the member's target.
    let unit_run = |id: &str, version: &str| crate::types::UpgradeRun {
        run_id: id.into(),
        package: "p".into(),
        version: version.into(),
        team: None,
        cascade: false,
        by: "bob".into(),
        started_at: 9,
        apps: vec!["m1".into(), "i1".into()],
        done: Vec::new(),
        failed: std::collections::BTreeMap::new(),
        finished: false,
        targets: std::iter::once((
            "m1".to_owned(),
            crate::types::RunTarget {
                package: "q".into(),
                version: "1.0.0".into(),
            },
        ))
        .collect(),
    };
    let org = member.org.clone();
    let runs = &mut m.state.orgs.records.get_mut(&org).unwrap().upgrade_runs;
    let _prev = runs.insert("offered".into(), unit_run("offered", "2.0.0"));
    let _prev = runs.insert("unoffered".into(), unit_run("unoffered", "1.0.0"));
    // With its unit, to the release the deployment offers: it moves within q.
    assert_eq!(
        m.state
            .within_deployment(&member, Some(&q("1.0.0")), Some("offered")),
        Ok(())
    );
    // Alone, or in a run to a release the developer did not offer: never.
    for run in [None, Some("unoffered"), Some("no-such-run")] {
        assert_eq!(
            m.state.within_deployment(&member, Some(&q("1.0.0")), run),
            Err(OUTSIDE_DEPLOYMENT),
            "{run:?}"
        );
    }
    // Onto another package, or a raw bundle, even with its unit: never.
    assert_eq!(
        m.state
            .within_deployment(&member, Some(&p2), Some("offered")),
        Err(OUTSIDE_DEPLOYMENT)
    );
    assert_eq!(
        m.state.within_deployment(&member, None, Some("offered")),
        Err(OUTSIDE_DEPLOYMENT)
    );
}

/// An instance of a deployment applies its offer on its own once its hold has passed
/// since the offer of exactly that release was logged (`addedAt`), not since its install;
/// the leader finds it only then, and only the release its deployment offers.
#[test]
fn a_deployment_instances_hold_runs_from_its_offer() {
    use super::{Deployer, HOLD_NOT_OVER};
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    let _ok = m
        .run_unproven(create_deployment(
            "d",
            Deployer::Account("pam".into()),
            "pam",
        ))
        .unwrap();
    // 1.0.1 was installed at 1000; the deployment offers it at 2000.
    let mut offer = offer_app("d", "notes", "1.0.1", "pam");
    if let SystemCmd::OfferApp { at, .. } = &mut offer {
        *at = 2000;
    }
    let _ok = m.run_unproven(offer).unwrap();
    if let Some(a) = m.state.apps.records.get_mut("inst") {
        a.deployment = Some("d".into());
    }
    let day = 24 * 3600;
    let up = |at: u64| auto_upgrade("1.0.1", "b3", Some(green()), at, Some(taken_on(1, 4)));
    // A day after the install, but not after the offer: it waits.
    assert!(m.state.auto_update_candidates(1000 + day).is_empty());
    assert_eq!(m.run(up(1000 + day)), Err(HOLD_NOT_OVER));
    // A day after the offer: found, with the offered release alone, and applied.
    let found = m.state.auto_update_candidates(2000 + day);
    let versions: Vec<&str> = found[0].1.iter().map(|r| r.version.as_str()).collect();
    assert_eq!(
        (found[0].0.app_id.as_str(), versions),
        ("inst", vec!["1.0.1"])
    );
    let _ok = m.run(up(2000 + day)).unwrap();
    assert_eq!(m.state.apps.records["inst"].bundle, "b3");
}

/// An instance of a deployment updates on its own only from an offer that still serves: once
/// nobody who acts for the deployment's owner may use the offered release, the leader finds
/// nothing to apply.
#[test]
fn a_deployment_instance_updates_on_its_own_only_from_an_offer_that_serves() {
    use super::Deployer;
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    let _ok = m
        .run_unproven(create_deployment(
            "d",
            Deployer::Account("pam".into()),
            "pam",
        ))
        .unwrap();
    let _ok = m
        .run_unproven(offer_app("d", "notes", "1.0.1", "pam"))
        .unwrap();
    if let Some(a) = m.state.apps.records.get_mut("inst") {
        a.deployment = Some("d".into());
    }
    if let Some(v) = m
        .state
        .packages
        .records
        .get_mut("p")
        .and_then(|p| p.versions.get_mut("1.0.1"))
    {
        v.visibility = Some(super::Visibility::Private);
        v.orgs = std::collections::BTreeSet::from(["elsewhere".to_owned()]);
    }
    let later = 10 * 24 * 3600;
    assert!(m.state.auto_update_candidates(later).is_empty());
}

/// An organization owns a deployment only with a recovery key: it creates one only holding
/// a key, and cannot remove the key while it owns one, though it may rotate it. An account's
/// deployment needs none.
#[test]
fn an_organization_owns_a_deployment_only_with_a_recovery_key() {
    use super::{Deployer, Deployments, RECOVERY_KEY_REQUIRED};
    let mut m = deploying(Deployments::Open);
    let org = || Deployer::Org("org".into());
    assert_eq!(
        m.run_unproven(create_deployment("after", org(), "carol"))
            .unwrap_err(),
        RECOVERY_KEY_REQUIRED
    );
    // An account's deployment needs no key.
    let _ok = m
        .run_unproven(create_deployment(
            "mine",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();

    let _ok = m
        .run_unproven(set_key(Some(public(&SEED)), "alice", Value::Null))
        .unwrap();
    let _ok = m
        .run_unproven(create_deployment("after", org(), "carol"))
        .unwrap();
    // Owning one: the key rotates but is not removed; a member is told only that the key is
    // the owner's, never whether the organization owns a deployment.
    assert_eq!(
        m.run_unproven(set_key(None, "carol", Value::Null))
            .unwrap_err(),
        super::OWNER_ONLY_RECOVERY
    );
    assert_eq!(
        m.run_unproven(set_key(None, "alice", Value::Null))
            .unwrap_err(),
        RECOVERY_KEY_REQUIRED
    );
    let _ok = m
        .run_unproven(set_key(Some(public(&[7; 32])), "alice", Value::Null))
        .unwrap();
    assert_eq!(
        m.state.orgs.records["org"]
            .recovery
            .as_ref()
            .map(|r| r.public_key.clone()),
        Some(public(&[7; 32]))
    );
}

fn offer_deployment(deployment: &str, to: super::Deployer, actor: &str, at: u64) -> SystemCmd {
    SystemCmd::OfferDeployment {
        deployment: deployment.into(),
        to,
        actor: actor.into(),
        at,
        consent: serde_json::Value::Null,
        standings: Vec::new(),
    }
}

/// An acceptance of the offer made at `offered_at`.
fn accept_deployment(
    deployment: &str,
    to: super::Deployer,
    offered_at: u64,
    actor: &str,
    at: u64,
) -> SystemCmd {
    SystemCmd::AcceptDeployment {
        deployment: deployment.into(),
        to,
        offered_at,
        actor: actor.into(),
        at,
        consent: serde_json::Value::Null,
        standings: Vec::new(),
    }
}

fn cancel_transfer(deployment: &str, actor: &str) -> SystemCmd {
    SystemCmd::CancelDeploymentTransfer {
        deployment: deployment.into(),
        actor: actor.into(),
        consent: serde_json::Value::Null,
        standings: Vec::new(),
    }
}

/// A deployment changes hands when its owner offers it and a manager of the receiver accepts
/// in time; see `governance.mdx`, "Transfer", for every rule this walks through.
#[test]
fn a_deployment_changes_hands_when_its_receiver_accepts() {
    use super::{
        Deployer, Deployments, NOT_A_DEPLOYER, NO_TRANSFER, OFFERS_NOT_USABLE,
        RECOVERY_KEY_REQUIRED, TRANSFER_LAPSED, TRANSFER_PENDING, TRANSFER_STALE,
        TRANSFER_TTL_SECS,
    };
    let mut m = deploying(Deployments::Granted);
    for who in ["dave", "erin"] {
        let _ok = m.run_unproven(account(who)).unwrap();
    }
    let org = || Deployer::Org("org".into());
    let dave = || Deployer::Account("dave".into());
    let erin = || Deployer::Account("erin".into());
    let grant = |who: Deployer| SystemCmd::GrantDeployer {
        deployer: who,
        until: None,
        at: 1,
        actor: super::OPERATOR.into(),
        proof: None,
        consent: None,
        standings: Vec::new(),
    };
    for who in [dave(), org()] {
        let _ok = m.run_unproven(grant(who)).unwrap();
    }
    let _ok = m
        .run_unproven(create_deployment("d", dave(), "dave"))
        .unwrap();
    let _ok = m.run_unproven(install_declaring("dave", "1.0.0")).unwrap();
    let _ok = m
        .run_unproven(offer_app("d", "notes", "1.0.0", "dave"))
        .unwrap();
    let _ok = m
        .run_unproven(set_secret("d", "API_KEY", "dave-key", "dave"))
        .unwrap();
    let _old = m.state.deployments.deployment_gates.insert(
        "d".to_owned(),
        crate::system::SignUpGate {
            url: "https://gate.example/".to_owned(),
            key: "A".repeat(43),
        },
    );
    let _ok = m
        .run_unproven(instance("i1", "bob", "b-1.0.0", Some("d")))
        .unwrap();
    let manages_not = |e: super::Rejection| assert!(e.message().contains("manage"), "{e}");

    // Only a manager offers, to another owner that exists.
    manages_not(
        m.run_unproven(offer_deployment("d", org(), "carol", 100))
            .unwrap_err(),
    );
    assert_eq!(
        m.run_unproven(offer_deployment("d", dave(), "dave", 100)),
        Err("the deployment is that owner's already".into())
    );
    assert_eq!(
        m.run_unproven(offer_deployment(
            "d",
            Deployer::Org("nope".into()),
            "dave",
            100
        )),
        Err("no such account or organization".into())
    );
    let _ok = m
        .run_unproven(offer_deployment("d", org(), "dave", 100))
        .unwrap();
    assert_eq!(
        m.run_unproven(offer_deployment("d", erin(), "dave", 101)),
        Err(TRANSFER_PENDING)
    );

    // The receiver: a manager of `to`, naming it and the offer, with a recovery key for an
    // organization.
    let accepted_by = |e: super::Rejection| assert!(e.message().contains("accepted by"), "{e}");
    accepted_by(
        m.run_unproven(accept_deployment("d", org(), 100, "bob", 110))
            .unwrap_err(),
    );
    assert_eq!(
        m.run_unproven(accept_deployment("d", erin(), 100, "erin", 110)),
        Err(NO_TRANSFER)
    );
    assert_eq!(
        m.run_unproven(accept_deployment("d", org(), 99, "carol", 110)),
        Err(NO_TRANSFER),
        "another offer than the one waiting"
    );
    assert_eq!(
        m.run_unproven(accept_deployment("d", org(), 100, "carol", 110)),
        Err(RECOVERY_KEY_REQUIRED)
    );
    let _ok = m
        .run_unproven(set_key(Some(public(&SEED)), "alice", Value::Null))
        .unwrap();
    // Lapsed one second after its last day: refused, and no longer blocking a new offer.
    let last = 100 + TRANSFER_TTL_SECS;
    assert_eq!(
        m.run_unproven(accept_deployment("d", org(), 100, "carol", last + 1)),
        Err(TRANSFER_LAPSED)
    );
    let late = last + 1;
    let _ok = m
        .run_unproven(offer_deployment("d", erin(), "dave", late))
        .unwrap();
    // erin holds no deployer grant on this granted cluster, nor after one is revoked.
    assert_eq!(
        m.run_unproven(accept_deployment("d", erin(), late, "erin", late + 1)),
        Err(NOT_A_DEPLOYER)
    );
    // Either side cancels; a stranger does not, and a cancelled offer is not accepted.
    assert!(m
        .run_unproven(cancel_transfer("d", "bob"))
        .unwrap_err()
        .message()
        .contains("cancelled by"));
    let _ok = m.run_unproven(cancel_transfer("d", "erin")).unwrap();
    assert_eq!(
        m.run_unproven(cancel_transfer("d", "dave")),
        Err(NO_TRANSFER)
    );
    assert_eq!(
        m.run_unproven(accept_deployment("d", erin(), late, "erin", late + 2)),
        Err(NO_TRANSFER)
    );

    // On its last second the offer is still live; the deployment changes hands, its offers
    // and instances stay, and dave's secret values do not go with it.
    let at = late + 3;
    let _ok = m
        .run_unproven(offer_deployment("d", org(), "dave", at))
        .unwrap();
    accepted_by(
        m.run_unproven(accept_deployment("d", org(), at, "bob", at))
            .unwrap_err(),
    );
    // The receiver must use every release the deployment offers, or the offer would stop
    // serving its customers: dave's install is his alone until carol installs it too.
    assert_eq!(
        m.run_unproven(accept_deployment("d", org(), at, "carol", at)),
        Err(OFFERS_NOT_USABLE)
    );
    let _ok = m.run_unproven(install_declaring("carol", "1.0.0")).unwrap();
    let done = m
        .run_unproven(accept_deployment(
            "d",
            org(),
            at,
            "carol",
            at + TRANSFER_TTL_SECS,
        ))
        .unwrap();
    assert_eq!(done["secretsDropped"], json!(["API_KEY"]), "{done}");
    assert!(!m.state.deployments.deployment_secrets.contains_key("d"));
    assert_eq!(done["gateDropped"], json!(true), "{done}");
    assert!(!m.state.deployments.deployment_gates.contains_key("d"));
    let d = &m.state.deployments.records["d"];
    assert_eq!(d.owner, org());
    assert_eq!(d.transfer, None);
    assert_eq!(
        d.transferred,
        Some(super::Transferred {
            from: dave(),
            at: at + TRANSFER_TTL_SECS
        })
    );
    assert_eq!(d.apps["notes"].version, "1.0.0");
    assert_eq!(m.state.apps.records["i1"].deployment.as_deref(), Some("d"));
    // The old owner no longer manages it; the new one does.
    manages_not(
        m.run_unproven(withdraw_app("d", "notes", "dave"))
            .unwrap_err(),
    );
    manages_not(
        m.run_unproven(offer_deployment("d", dave(), "dave", at + 1))
            .unwrap_err(),
    );
    // The org's key stays while it owns the deployment.
    assert_eq!(
        m.run_unproven(set_key(None, "alice", Value::Null)),
        Err(RECOVERY_KEY_REQUIRED)
    );

    // Managing an organization's deployment is not handing it over: carol, who holds
    // MANAGE_PACKAGE, cannot move it to her own account; an owner or admin can.
    let now = at + TRANSFER_TTL_SECS + 1;
    let carol = || Deployer::Account("carol".into());
    let _ok = m.run_unproven(grant(carol())).unwrap();
    assert_eq!(
        m.run_unproven(offer_deployment("d", carol(), "carol", now)),
        Err(super::NOT_HANDING_OVER)
    );
    // An offer outlives nobody's authority: bob, an admin, offers it, then is made a plain
    // member again, though one who still manages its apps (as a removal or the
    // organization's recovery would end it too), and the offer is stale.
    if let Some(o) = m.state.orgs.records.get_mut("org") {
        let _prev = o
            .capabilities
            .insert("bob".into(), crate::types::caps::MANAGE_PACKAGE);
    }
    let role = |m: &mut SystemMachine, r: OrgRole| {
        if let Some(o) = m.state.orgs.records.get_mut("org") {
            let _prev = o.members.insert("bob".into(), r);
        }
    };
    role(&mut m, OrgRole::Admin);
    let _ok = m
        .run_unproven(offer_deployment("d", dave(), "bob", now))
        .unwrap();
    role(&mut m, OrgRole::Member);
    assert_eq!(
        m.run_unproven(accept_deployment("d", dave(), now, "dave", now + 1)),
        Err(TRANSFER_STALE)
    );

    // The receiver's quota counts at acceptance too.
    let _ok = m.run_unproven(cancel_transfer("d", "alice")).unwrap();
    for n in 0..super::MAX_DEPLOYMENTS_PER_OWNER {
        let _ok = m
            .run_unproven(create_deployment(&format!("dave{n}"), dave(), "dave"))
            .unwrap();
    }
    let _ok = m
        .run_unproven(offer_deployment("d", dave(), "alice", now + 2))
        .unwrap();
    assert!(m
        .run_unproven(accept_deployment("d", dave(), now + 2, "dave", now + 3))
        .unwrap_err()
        .message()
        .starts_with(super::QUOTA_PREFIX));
}

/// A customer is shown a deployment's new owner until a person approves an update of
/// their instance; meanwhile nothing updates it on its own. An update that applied on its
/// own, failed or was undone showed no sheet, so it does not count.
#[test]
fn a_new_owner_reaches_its_customers_on_a_sheet_before_any_update_applies_alone() {
    use super::{Deployer, Transferred, AUTO_UPDATE_REFUSED};
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    let _ok = m
        .run_unproven(create_deployment(
            "d",
            Deployer::Account("pam".into()),
            "pam",
        ))
        .unwrap();
    let mut offer = offer_app("d", "notes", "1.0.1", "pam");
    if let SystemCmd::OfferApp { at, .. } = &mut offer {
        *at = 2000;
    }
    let _ok = m.run_unproven(offer).unwrap();
    if let Some(a) = m.state.apps.records.get_mut("inst") {
        a.deployment = Some("d".into());
    }
    let after_hold = 2000 + 24 * 3600;
    let ready = |m: &SystemMachine| !m.state.auto_update_candidates(after_hold).is_empty();
    assert!(ready(&m));
    assert!(!m.state.handed_over_unseen(&m.state.apps.records["inst"]));

    if let Some(d) = m.state.deployments.records.get_mut("d") {
        d.transferred = Some(Transferred {
            from: Deployer::Account("pam".into()),
            at: 1500,
        });
    }
    assert!(m.state.handed_over_unseen(&m.state.apps.records["inst"]));
    assert!(!ready(&m));
    let up = auto_upgrade(
        "1.0.1",
        "b3",
        Some(green()),
        after_hold,
        Some(taken_on(1, 4)),
    );
    assert_eq!(m.run(up), Err(AUTO_UPDATE_REFUSED));

    // A person's own upgrade after the hand-over is seen, and stays seen after an update
    // that then applies on its own.
    assert_eq!(m.state.apps.records["inst"].owner_seen_at, None);
    let mut by_cora = classified_upgrade("cora", "1.0.1", Some(green()), 1600);
    if let SystemCmd::UpgradeApp { bundle, .. } = &mut by_cora {
        *bundle = "b3".into();
    }
    let _ok = m.run_unproven(by_cora).unwrap();
    assert_eq!(m.state.apps.records["inst"].owner_seen_at, Some(1600));
    assert!(!m.state.handed_over_unseen(&m.state.apps.records["inst"]));
    if let Some(a) = m.state.apps.records.get_mut("inst") {
        a.owner_seen_at = Some(1501);
        a.bundle = "b1".into();
        a.release = Some(PackageRef {
            package: "p".into(),
            version: "1.0.0".into(),
            service: None,
            compute: false,
        });
    }
    let _ok = m
        .run(auto_upgrade(
            "1.0.1",
            "b3",
            Some(green()),
            after_hold,
            Some(taken_on(1, 5)),
        ))
        .unwrap();
    assert_eq!(
        m.state.apps.records["inst"].owner_seen_at,
        Some(1501),
        "an update on its own"
    );
    assert!(!m.state.handed_over_unseen(&m.state.apps.records["inst"]));
}

/// A deployment written before transfers has neither a pending offer nor a hand-over,
/// and writes the bytes it did.
#[test]
fn a_deployment_from_before_transfers_reads_with_none_and_writes_as_before() {
    let before = json!({
        "id": "d", "name": "acme", "owner": { "account": "alice" }, "apps": {},
        "createdBy": "alice", "createdAt": 1,
    });
    let d: super::Deployment = serde_json::from_value(before.clone()).unwrap();
    assert_eq!((d.transfer.clone(), d.transferred.clone()), (None, None));
    assert_eq!(serde_json::to_value(&d).unwrap(), before);
}

/// A deployment owned by an organization serves a private release only if one who acts
/// for it is in an organization the release is private to, a public or catalog one always,
/// and judges a release recorded before `visibility` member by member.
#[test]
fn an_org_deployment_serves_a_private_release_of_its_own_org_alone() {
    use super::{Deployer, Deployment};
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    for who in ["alice", "bob"] {
        let _ok = m.run_authorized(account(who)).unwrap();
        own_org(&mut m, who);
    }
    // alice owns A and bob owns B; alice is also a member of B, where she manages nothing.
    let _prev = m
        .state
        .orgs
        .records
        .get_mut(&p("bob"))
        .unwrap()
        .members
        .insert("alice".into(), OrgRole::Member);
    let deployment = |org: &str| Deployment {
        id: org.into(),
        name: org.into(),
        owner: Deployer::Org(p(org)),
        apps: BTreeMap::new(),
        created_by: org.into(),
        created_at: 0,
        transfer: None,
        transferred: None,
        sign_up: None,
        hub: None,
    };
    let release = |extra: Value| -> super::PackageVersion {
        let mut v = json!({
            "version": "1.0.0", "mpk": "ab", "mpkSize": 1, "source": "registry",
            "services": { "": "b1" }, "installedBy": "alice", "installedAt": 1,
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    };
    let (a, b) = (deployment("alice"), deployment("bob"));
    let private = |orgs: &[&str]| {
        release(json!({
            "visibility": "private", "orgs": orgs.iter().map(|o| p(o)).collect::<Vec<_>>(),
        }))
    };
    assert!(m.state.offer_serves(&a, &private(&["alice"])));
    assert!(!m.state.offer_serves(&b, &private(&["alice"])), "not B's");
    assert!(m.state.offer_serves(&b, &private(&["alice", "bob"])));
    assert!(!m.state.offer_serves(&a, &private(&["zed"])), "no one of A");
    assert!(
        m.state.offer_serves(&a, &private(&["bob"])),
        "alice is in B"
    );
    assert!(m
        .state
        .offer_serves(&b, &release(json!({ "visibility": "public" }))));
    let catalog = release(json!({ "visibility": "private", "installedBy": OPERATOR }));
    assert!(m.state.offer_serves(&b, &catalog));
    // Before `visibility`: whoever shares an organization with an installer.
    assert!(m.state.offer_serves(&b, &release(json!({}))));
    assert!(!m
        .state
        .offer_serves(&b, &release(json!({ "installedBy": "carol" }))));
}

fn names(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|i| (*i).to_owned()).collect()
}

const SIGNER: &str = calimero_bundle::DEV_SIGNER_ID;
/// Ids shaped as the cluster mints them, which a grant names.
const APP: &str = "AAAAAAAAAAAAAAAAAAAAAA";
const ORG: &str = "BBBBBBBBBBBBBBBBBBBBBB";

/// The operator's secret `name` of `value` for package `p`, signer [`SIGNER`], host
/// `api.example.com`, as the change to `version`.
fn set_operator(name: &str, value: &str, version: u64, proof: Value) -> SystemCmd {
    SystemCmd::SetOperatorSecret {
        name: name.into(),
        value: crate::secrets::SecretValue(value.into()),
        packages: names(&["p"]),
        signers: names(&[SIGNER]),
        hosts: names(&["api.example.com"]),
        limits: crate::system::SecretLimits::default(),
        at: 20,
        version,
        proof,
    }
}

/// What the operator signs for `cmd`, as the API asks for it.
fn signed_change(cmd: &SystemCmd) -> Value {
    let (method, args) = crate::system::operator_secret_statement(cmd).unwrap();
    signed("cluster", method, &args)
}

/// `cmd` with the operator's signature over it.
fn proven(cmd: impl Fn(Value) -> SystemCmd) -> SystemCmd {
    cmd(signed_change(&cmd(Value::Null)))
}

fn grant_cmd(name: &str, grantee: crate::system::Grantee, version: u64, proof: Value) -> SystemCmd {
    SystemCmd::GrantOperatorSecret {
        name: name.into(),
        grantee,
        version,
        proof,
    }
}

fn revoke_cmd(
    name: &str,
    grantee: crate::system::Grantee,
    version: u64,
    proof: Value,
) -> SystemCmd {
    SystemCmd::RevokeOperatorSecret {
        name: name.into(),
        grantee,
        version,
        proof,
    }
}

/// What the operator signs for each change of its secrets, written out: the change (a value
/// by its SHA-256 and fingerprint), and the version it makes.
#[test]
fn the_operator_signs_each_change_of_its_secrets_as_written_here() {
    use crate::system::Grantee;
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let set = json!({
        "name": "API_KEY", "fingerprint": "aa33996d60e89311",
        "digest": "aa33996d60e89311b4d1a920dae03c6d7fa3ae1956c52662e273aad4683e577f",
        "packages": ["p"], "signers": [SIGNER], "hosts": ["api.example.com"], "version": 1,
    });
    let set = signed("cluster", "__set_operator_secret", &set);
    let _ok = m.run(set_operator("API_KEY", "real", 1, set)).unwrap();
    let grantee = || Grantee::App(APP.into());
    let args = json!({ "name": "API_KEY", "grantee": format!("app:{APP}"), "version": 2 });
    let grant = signed("cluster", "__grant_operator_secret", &args);
    let _ok = m.run(grant_cmd("API_KEY", grantee(), 2, grant)).unwrap();
    let args = json!({ "name": "API_KEY", "grantee": format!("app:{APP}"), "version": 3 });
    let revoke = signed("cluster", "__revoke_operator_secret", &args);
    let _ok = m.run(revoke_cmd("API_KEY", grantee(), 3, revoke)).unwrap();
    let args = json!({ "name": "API_KEY", "version": 4 });
    let clear = signed("cluster", "__clear_operator_secret", &args);
    let _ok = m
        .run(SystemCmd::ClearOperatorSecret {
            name: "API_KEY".into(),
            version: 4,
            proof: clear,
        })
        .unwrap();
    assert_eq!(*m.state.deployments.operator_secrets_version, 4);
}

/// Setting, granting, revoking or clearing an operator secret carries the operator's
/// signature over exactly that change, once, worked out where it applies. Nothing is stored
/// without it.
#[test]
fn operator_secrets_carry_the_operators_signature() {
    use crate::system::Grantee;
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let set = |value: &'static str| move |proof| set_operator("API_KEY", value, 1, proof);
    let rescoped = |field: &str| {
        let mut cmd = set_operator("API_KEY", "real", 1, Value::Null);
        if let SystemCmd::SetOperatorSecret {
            packages,
            signers,
            hosts,
            ..
        } = &mut cmd
        {
            let other = calimero_bundle::derive_signer_id_did_key(&[1; 32]);
            match field {
                "packages" => *packages = names(&["q"]),
                "signers" => *signers = names(&[&other]),
                _ => *hosts = names(&["other.example.com"]),
            }
        }
        signed_change(&cmd)
    };
    // Another value's digest under this value's fingerprint field.
    let mut other_digest = crate::system::operator_secret_statement(&set("real")(Value::Null))
        .unwrap()
        .1;
    other_digest["digest"] = json!(hex::encode(calimero_identity::sha256(b"other")));
    let refused = [
        signed("cluster", "__set_operator_secret", &other_digest),
        rescoped("packages"),
        rescoped("signers"),
        rescoped("hosts"),
        signed_change(&set_operator("API_KEY", "other", 1, Value::Null)),
        operator_signed(
            "cluster",
            "__set_operator_secret",
            &crate::system::operator_secret_statement(&set("real")(Value::Null))
                .unwrap()
                .1,
        ),
    ];
    for proof in refused {
        assert!(m.run(set("real")(proof)).is_err());
    }
    assert!(m.state.deployments.operator_secrets.is_empty());
    let statement = |cmd: SystemCmd| crate::system::operator_secret_statement(&cmd).unwrap().1;
    needs_signature(
        &mut m,
        ("cluster", "__set_operator_secret"),
        &statement(set("real")(Value::Null)),
        &statement(set("swapped")(Value::Null)),
        set("real"),
    );
    assert_eq!(
        m.state.deployments.operator_secrets["API_KEY"].value.0,
        "real"
    );

    let grant = |proof| grant_cmd("API_KEY", Grantee::App(APP.into()), 2, proof);
    needs_signature(
        &mut m,
        ("cluster", "__grant_operator_secret"),
        &statement(grant(Value::Null)),
        &statement(grant_cmd(
            "API_KEY",
            Grantee::Org(APP.into()),
            2,
            Value::Null,
        )),
        grant,
    );
    let revoke = |proof| revoke_cmd("API_KEY", Grantee::App(APP.into()), 3, proof);
    needs_signature(
        &mut m,
        ("cluster", "__revoke_operator_secret"),
        &statement(revoke(Value::Null)),
        &statement(grant(Value::Null)),
        revoke,
    );
    assert!(m.state.deployments.operator_secrets["API_KEY"]
        .grants
        .is_empty());

    let clear = |name: &str, proof| SystemCmd::ClearOperatorSecret {
        name: name.into(),
        version: 4,
        proof,
    };
    assert_eq!(
        m.run(proven(|p| clear("NONE", p))).unwrap_err(),
        crate::system::NO_OPERATOR_SECRET
    );
    needs_signature(
        &mut m,
        ("cluster", "__clear_operator_secret"),
        &statement(clear("API_KEY", Value::Null)),
        &statement(clear("NONE", Value::Null)),
        |proof| clear("API_KEY", proof),
    );
    assert!(m.state.deployments.operator_secrets.is_empty());
}

/// A signature the operator made but never used goes stale once another change of its
/// secrets lands: a set of an older value, a clear, and a grant revoked since are refused.
#[test]
fn a_signed_change_another_change_outdated_is_refused() {
    use crate::system::{Grantee, OPERATOR_SECRET_VERSION};
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let v1 = proven(|p| set_operator("API_KEY", "v1", 1, p));
    let _ok = m
        .run(proven(|p| set_operator("API_KEY", "v2", 1, p)))
        .unwrap();
    assert_eq!(m.run(v1).unwrap_err(), OPERATOR_SECRET_VERSION);
    assert_eq!(
        m.state.deployments.operator_secrets["API_KEY"].value.0,
        "v2"
    );

    let stale_clear = proven(|proof| SystemCmd::ClearOperatorSecret {
        name: "API_KEY".into(),
        version: 2,
        proof,
    });
    let _ok = m
        .run(proven(|p| set_operator("API_KEY", "v3", 2, p)))
        .unwrap();
    assert_eq!(m.run(stale_clear).unwrap_err(), OPERATOR_SECRET_VERSION);
    assert!(m.state.deployments.operator_secrets.contains_key("API_KEY"));

    let app = || Grantee::App(APP.into());
    let stale_grant = proven(|p| grant_cmd("API_KEY", app(), 3, p));
    let _ok = m
        .run(proven(|p| grant_cmd("API_KEY", app(), 3, p)))
        .unwrap();
    let _ok = m
        .run(proven(|p| revoke_cmd("API_KEY", app(), 4, p)))
        .unwrap();
    assert_eq!(m.run(stale_grant).unwrap_err(), OPERATOR_SECRET_VERSION);
    assert!(m.state.deployments.operator_secrets["API_KEY"]
        .grants
        .is_empty());
}

/// A grant names a secret the operator holds and an id shaped as the cluster mints them,
/// within [`crate::system::MAX_OPERATOR_SECRET_GRANTS`]; granting one held or revoking one
/// not held answers the secret as it stands and changes nothing, its version included.
#[test]
fn operator_grants_are_bounded_and_idempotent() {
    use crate::system::{Grantee, MAX_OPERATOR_SECRET_GRANTS, NO_OPERATOR_SECRET};
    let mut m = deploying(super::Deployments::Open);
    let app = || Grantee::App(APP.into());
    assert_eq!(
        m.run_unproven(grant_cmd("API_KEY", app(), 1, Value::Null))
            .unwrap_err(),
        NO_OPERATOR_SECRET
    );
    assert_eq!(
        m.run_unproven(revoke_cmd("API_KEY", app(), 1, Value::Null))
            .unwrap_err(),
        NO_OPERATOR_SECRET
    );
    let _ok = m
        .run_unproven(set_operator("API_KEY", "v", 1, Value::Null))
        .unwrap();
    for bad in ["i1", "-AAAAAAAAAAAAAAAAAAAAA", "AAAAAAAAAAAAAAAAAAAA/A"] {
        let e = m
            .run_unproven(grant_cmd(
                "API_KEY",
                Grantee::Org(bad.into()),
                2,
                Value::Null,
            ))
            .unwrap_err();
        assert_eq!(e, crate::system::BAD_GRANTEE, "{bad}");
    }
    let out = m
        .run_unproven(grant_cmd("API_KEY", app(), 2, Value::Null))
        .unwrap();
    assert_eq!(out["grants"], json!([format!("app:{APP}")]));
    assert_eq!(*m.state.deployments.operator_secrets_version, 2);
    let again = m
        .run_unproven(grant_cmd("API_KEY", app(), 3, Value::Null))
        .unwrap();
    assert_eq!(again, out);
    let org = Grantee::Org(ORG.into());
    let missing = m
        .run_unproven(revoke_cmd("API_KEY", org.clone(), 3, Value::Null))
        .unwrap();
    assert_eq!(missing, out);
    assert_eq!(
        *m.state.deployments.operator_secrets_version, 2,
        "nothing changed"
    );

    let held = m
        .state
        .deployments
        .operator_secrets
        .get_mut("API_KEY")
        .unwrap();
    held.grants = (0..MAX_OPERATOR_SECRET_GRANTS)
        .map(|i| Grantee::App(format!("{i:0>22}")))
        .collect();
    let e = m
        .run_unproven(grant_cmd("API_KEY", org, 3, Value::Null))
        .unwrap_err();
    assert!(e.is_quota(), "{e}");
    let _held = m
        .run_unproven(grant_cmd(
            "API_KEY",
            Grantee::App(format!("{:0>22}", 0)),
            3,
            Value::Null,
        ))
        .unwrap();
}

/// An operator secret is answered by its fingerprint and scope, never its value, which no
/// `Debug` print shows; set again it takes the new value and scope and keeps its grants.
/// Its name, value and scope are bounded, and so is how many the cluster keeps.
#[test]
fn operator_secrets_are_bounded_and_keep_their_grants() {
    use crate::system::{
        Grantee, MAX_OPERATOR_SECRETS, MAX_OPERATOR_SECRET_HOST_BYTES, MAX_OPERATOR_SECRET_SCOPE,
    };
    const VALUE: &str = "never-printed-value";
    let mut m = deploying(super::Deployments::Open);
    let cmd = set_operator("API_KEY", VALUE, 1, Value::Null);
    assert!(!format!("{cmd:?}").contains(VALUE));
    let out = m.run_unproven(cmd).unwrap();
    assert!(!out.to_string().contains(VALUE), "{out}");
    assert_eq!(
        out["fingerprint"],
        json!(crate::secrets::SecretValue(VALUE.into()).fingerprint())
    );
    assert_eq!(out["hosts"], json!(["api.example.com"]));
    assert!(!format!("{:?}", m.state).contains(VALUE));
    assert!(!format!("{:?}", m.state.deployments.operator_secrets).contains(VALUE));

    let granted = [Grantee::App("i1".into()), Grantee::Org("org".into())];
    m.state
        .deployments
        .operator_secrets
        .get_mut("API_KEY")
        .unwrap()
        .grants = granted.iter().cloned().collect();
    let mut again = set_operator("API_KEY", "new", 2, Value::Null);
    if let SystemCmd::SetOperatorSecret { packages, .. } = &mut again {
        *packages = names(&["q"]);
    }
    let out = m.run_unproven(again).unwrap();
    assert_eq!(out["grants"], json!(["app:i1", "org:org"]));
    let held = &m.state.deployments.operator_secrets["API_KEY"];
    assert_eq!(
        (held.value.0.as_str(), &held.packages),
        ("new", &names(&["q"]))
    );
    assert_eq!(
        held.grants,
        granted.iter().cloned().collect::<BTreeSet<_>>()
    );

    let too_many: Vec<String> = (0..=MAX_OPERATOR_SECRET_SCOPE)
        .map(|i| format!("p{i}"))
        .collect();
    let too_many: Vec<&str> = too_many.iter().map(String::as_str).collect();
    let scoped =
        |packages: &[&str], signers: &[&str], hosts: &[&str]| SystemCmd::SetOperatorSecret {
            name: "OTHER".into(),
            value: crate::secrets::SecretValue("v".into()),
            packages: names(packages),
            signers: names(signers),
            hosts: names(hosts),
            limits: crate::system::SecretLimits::default(),
            at: 20,
            version: 3,
            proof: Value::Null,
        };
    let long = "x".repeat(crate::secrets::MAX_SECRET_VALUE_BYTES + 1);
    let long_host = format!("{}.com", "a".repeat(MAX_OPERATOR_SECRET_HOST_BYTES - 3));
    for (why, cmd) in [
        ("a bad name", set_operator("api_key", "v", 3, Value::Null)),
        ("an empty value", set_operator("OTHER", "", 3, Value::Null)),
        (
            "an oversized value",
            set_operator("OTHER", &long, 3, Value::Null),
        ),
        ("no package", scoped(&[], &[SIGNER], &["a.example.com"])),
        ("no signer", scoped(&["p"], &[], &["a.example.com"])),
        ("no host", scoped(&["p"], &[SIGNER], &[])),
        (
            "an empty package",
            scoped(&[""], &[SIGNER], &["a.example.com"]),
        ),
        (
            "17 packages",
            scoped(&too_many, &[SIGNER], &["a.example.com"]),
        ),
        ("not a did:key", scoped(&["p"], &["z"], &["a.example.com"])),
        (
            "a did:key of no key",
            scoped(&["p"], &["did:key:zUpgradeOperator"], &["a.example.com"]),
        ),
        (
            "a host with a port",
            scoped(&["p"], &[SIGNER], &["a.example.com:8443"]),
        ),
        (
            "an uppercase host",
            scoped(&["p"], &[SIGNER], &["A.example.com"]),
        ),
        ("an overlong host", scoped(&["p"], &[SIGNER], &[&long_host])),
    ] {
        assert!(m.run_unproven(cmd).is_err(), "{why}");
    }
    assert_eq!(m.state.deployments.operator_secrets.len(), 1);
    let fits = &long_host[1..];
    let _ok = m.run_unproven(scoped(&["p"], &[SIGNER], &[fits])).unwrap();
    let _gone = m.state.deployments.operator_secrets.remove("OTHER");

    for i in 1..MAX_OPERATOR_SECRETS {
        let _ok = m
            .run_unproven(set_operator(&format!("K{i}"), "v", 0, Value::Null))
            .unwrap();
    }
    let e = m
        .run_unproven(set_operator("ONE_MORE", "v", 0, Value::Null))
        .unwrap_err();
    assert!(e.is_quota(), "{e}");
    let _ok = m
        .run_unproven(set_operator("API_KEY", "replaced", 0, Value::Null))
        .unwrap();
}

/// A system state written before operator secrets reads with none, and writes back as it
/// was.
#[test]
fn state_from_before_operator_secrets_reads_with_none_and_writes_as_before() {
    let mut m = deploying(super::Deployments::Open);
    let _ok = m.run_unproven(install_declaring("alice", "1.0.0")).unwrap();
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(before.get("operatorSecrets").is_none(), "{before}");
    assert!(before.get("operatorSecretsVersion").is_none(), "{before}");
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert!(restored.deployments.operator_secrets.is_empty());
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);
}

/// `who` joins `p-alice`, the organization of `machine_with_apps`' apps with no other,
/// as a member, so an app of it may be handed on to them.
fn join_alices(m: &mut SystemMachine, who: &str) {
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("p-alice")
        .unwrap()
        .members
        .insert(who.into(), OrgRole::Member);
}

/// Deleting, handing on or moving an instance drops its own grant of an operator secret,
/// so an instance that takes its id later inherits nothing, and a grant signed before the
/// drop is stale; an organization's grant stays, but reaches a moved instance no more.
#[test]
fn an_instance_deleted_handed_on_or_moved_loses_its_operator_grant() {
    use crate::system::Grantee;
    let app = |id: &str| Grantee::App(id.into());
    let mut m = machine_with_apps(1_000, &[("a", Some("org")), ("c", None)]);
    let _ok = m.run_unproven(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_unproven(account("bob")).unwrap();
    join_alices(&mut m, "bob");
    let org = Grantee::Org("org".into());
    grant_operator(&mut m, &[app("a"), app("c"), org.clone()]);
    let _ok = m
        .run_unproven(SystemCmd::TransferApp {
            app_id: "c".into(),
            to: "bob".into(),
            actor: "alice".into(),
            consent: Value::Null,
            org: None,
        })
        .unwrap();
    assert_eq!(
        m.state.deployments.operator_secrets["API_KEY"].grants,
        [app("a"), org.clone()].into_iter().collect::<BTreeSet<_>>()
    );
    let _ok = m
        .run_unproven(SystemCmd::DeleteApp {
            app_id: "a".into(),
            actor: "alice".into(),
            members: Vec::new(),
        })
        .unwrap();
    assert_eq!(
        m.state.deployments.operator_secrets["API_KEY"].grants,
        [org].into_iter().collect::<BTreeSet<_>>()
    );
    assert_eq!(
        *m.state.deployments.operator_secrets_version, 2,
        "each drop moved it"
    );

    let (mut m, _alice, _bob) = moving();
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Member);
    grant_operator(&mut m, &[app("oa"), Grantee::Org("org".into())]);
    let declared = BTreeMap::from([(
        "API_KEY".to_owned(),
        calimero_bundle::BundleSecret::header("api.example.com", &["/"], "x-api-key", None),
    )]);
    let reaches = |m: &SystemMachine| {
        m.state
            .operator_secrets_for("oa", ("p", SIGNER), &declared)
            .count()
    };
    assert_eq!(reaches(&m), 1);
    let _ok = m
        .run_unproven(move_app("oa", "new", "alice", false, Value::Null))
        .unwrap();
    assert_eq!(
        m.state.deployments.operator_secrets["API_KEY"].grants,
        [Grantee::Org("org".into())].into_iter().collect()
    );
    assert_eq!(
        *m.state.deployments.operator_secrets_version, 1,
        "the move's drop moved it"
    );
    assert_eq!(reaches(&m), 0, "its old organization's grant");
}

/// Deleting, handing on or moving an instance that holds no grant moves no version, and with
/// no operator secret the state writes as before them, so an older log replays as it did.
#[test]
fn an_instance_without_an_operator_grant_leaves_the_version_as_it_was() {
    use crate::system::Grantee;
    for held in [false, true] {
        let mut m = machine_with_apps(1_000, &[("a", Some("org")), ("c", None)]);
        let _ok = m.run_unproven(genesis(all(Authority::Owner))).unwrap();
        let _ok = m.run_unproven(account("bob")).unwrap();
        join_alices(&mut m, "bob");
        if held {
            grant_operator(&mut m, &[Grantee::App("elsewhere".into())]);
        }
        let _ok = m
            .run_unproven(SystemCmd::TransferApp {
                app_id: "c".into(),
                to: "bob".into(),
                actor: "alice".into(),
                consent: Value::Null,
                org: None,
            })
            .unwrap();
        let _ok = m
            .run_unproven(SystemCmd::DeleteApp {
                app_id: "a".into(),
                actor: "alice".into(),
                members: Vec::new(),
            })
            .unwrap();
        assert_eq!(
            *m.state.deployments.operator_secrets_version, 0,
            "held elsewhere: {held}"
        );
        let written = serde_json::to_value(&m.state).unwrap();
        assert_eq!(written.get("operatorSecretsVersion"), None, "{held}");
    }

    let (mut m, _alice, _bob) = moving();
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("new")
        .unwrap()
        .members
        .insert("bob".into(), OrgRole::Member);
    let _ok = m
        .run_unproven(move_app("oa", "new", "alice", false, Value::Null))
        .unwrap();
    assert_eq!(*m.state.deployments.operator_secrets_version, 0);
    let written = serde_json::to_value(&m.state).unwrap();
    assert_eq!(written.get("operatorSecretsVersion"), None);
}

/// A run gets the operator's value of a name its release declares only for a release of a
/// listed package and signer, bound to one of its hosts, and only while the instance, or the
/// organization it is in now, is granted. Scoped to the release's package and signer, it is
/// the only instance-level source of the name, granted or not.
#[test]
fn an_operator_secret_reaches_only_the_instances_it_grants() {
    use crate::system::Grantee;
    let mut m = SystemMachine::default();
    for (id, org) in [("i1", "org"), ("i2", "org"), ("i3", "other")] {
        let _prev = m.state.apps.records.insert(
            id.into(),
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 2, "bundle": "b", "owner": "alice",
                "org": org, "replicas": [1], "createdAt": 0
            }))
            .unwrap(),
        );
    }
    let declared: BTreeMap<String, calimero_bundle::BundleSecret> = BTreeMap::from([(
        "API_KEY".to_owned(),
        calimero_bundle::BundleSecret::header("api.example.com", &["/"], "x-api-key", None),
    )]);
    let reach = |m: &SystemMachine,
                 app: &str,
                 package: &str,
                 signer: &str,
                 declared: &BTreeMap<String, calimero_bundle::BundleSecret>| {
        m.state
            .operator_secrets_for(app, (package, signer), declared)
            .map(|(name, s)| (name.clone(), s.value.0.clone()))
            .collect::<Vec<_>>()
    };
    let got = [("API_KEY".to_owned(), "op-key".to_owned())];
    grant_operator(&mut m, &[]);
    assert!(
        reach(&m, "i1", "p", SIGNER, &declared).is_empty(),
        "granted to nobody"
    );

    m.state
        .deployments
        .operator_secrets
        .get_mut("API_KEY")
        .unwrap()
        .grants = [Grantee::App("i1".into()), Grantee::Org("other".into())]
        .into_iter()
        .collect();
    assert_eq!(reach(&m, "i1", "p", SIGNER, &declared), got);
    assert!(
        reach(&m, "i1", "q", SIGNER, &declared).is_empty(),
        "another package"
    );
    let other = calimero_bundle::derive_signer_id_did_key(&[1; 32]);
    assert!(
        reach(&m, "i1", "p", &other, &declared).is_empty(),
        "another signer"
    );
    assert!(
        reach(&m, "i2", "p", SIGNER, &declared).is_empty(),
        "not granted"
    );
    assert!(
        reach(&m, "i1", "p", SIGNER, &BTreeMap::new()).is_empty(),
        "undeclared"
    );
    let elsewhere = BTreeMap::from([(
        "API_KEY".to_owned(),
        calimero_bundle::BundleSecret::header("other.example.com", &["/"], "x-api-key", None),
    )]);
    assert!(
        reach(&m, "i1", "p", SIGNER, &elsewhere).is_empty(),
        "bound to a host it is not for"
    );
    assert_eq!(
        reach(&m, "i3", "p", SIGNER, &declared),
        got,
        "its organization's"
    );

    let covers =
        |name: &str, package: &str, signer: &str| m.state.operator_covers(name, (package, signer));
    assert!(covers("API_KEY", "p", SIGNER), "granted or not");
    assert!(!covers("API_KEY", "q", SIGNER), "another package");
    assert!(!covers("API_KEY", "p", &other), "another signer");
    assert!(!covers("OTHER_KEY", "p", SIGNER), "another name");
}

/// `set_operator` with `limits` on it.
fn set_limited(version: u64, limits: Value) -> SystemCmd {
    let mut cmd = set_operator("API_KEY", "v", version, Value::Null);
    if let SystemCmd::SetOperatorSecret { limits: l, .. } = &mut cmd {
        *l = serde_json::from_value(limits).unwrap();
    }
    cmd
}

/// A note that runs carrying `API_KEY` spent `requests` and `units` for `grantee` in `month`.
fn spent(
    grantee: &crate::system::Grantee,
    month: u32,
    requests: u64,
    units: &[(&str, u64)],
) -> crate::system::SecretUseNote {
    crate::system::SecretUseNote {
        name: "API_KEY".into(),
        grantee: Some(grantee.clone()),
        use_: crate::system::SecretUse {
            month,
            requests,
            units: units.iter().map(|(u, n)| ((*u).to_owned(), *n)).collect(),
        },
    }
}

/// The operator's ceiling on a secret is bounded and well formed, and unit limits come with a
/// request limit: units are the app's word, requests the node's count. The operator signs it
/// with the rest of the secret; one without a ceiling signs what it signed before, and its
/// entry needs no feature. Set again, the secret keeps the ceiling it is given.
#[test]
fn an_operator_secrets_ceiling_is_bounded_and_signed() {
    use crate::system::cluster_version::Feature;
    use crate::system::MAX_SECRET_LIMIT_UNITS;
    let mut m = deploying(super::Deployments::Open);
    let too_many: serde_json::Map<String, Value> = (0..=MAX_SECRET_LIMIT_UNITS)
        .map(|i| (format!("u{i}"), json!(1)))
        .collect();
    for (why, limits) in [
        ("units alone", json!({ "units": { "tokens_in:*": 10 } })),
        (
            "an empty pattern",
            json!({ "requests": 1, "units": { "": 10 } }),
        ),
        (
            "a capital",
            json!({ "requests": 1, "units": { "Tokens": 10 } }),
        ),
        (
            "a star inside",
            json!({ "requests": 1, "units": { "a*b": 10 } }),
        ),
        ("too many", json!({ "requests": 1, "units": too_many })),
    ] {
        let e = m.run_unproven(set_limited(1, limits)).unwrap_err();
        assert_eq!(
            e.kind(),
            crate::system::RejectionKind::Rejected,
            "{why}: {e}"
        );
    }
    assert!(serde_json::from_value::<crate::system::SecretLimits>(json!({ "tokens": 1 })).is_err());

    let plain = set_operator("API_KEY", "v", 1, Value::Null);
    let (_, args) = crate::system::operator_secret_statement(&plain).unwrap();
    assert!(args.get("limits").is_none(), "{args}");
    assert!(plain.features().is_empty());
    let limits = json!({ "requests": 100, "units": { "tokens_in:*": 5000, "*": 9000 } });
    let limited = set_limited(1, limits.clone());
    let (_, args) = crate::system::operator_secret_statement(&limited).unwrap();
    assert_eq!(args["limits"], limits);
    assert_eq!(limited.features(), vec![Feature::OperatorSecretLimits]);

    let out = m.run_unproven(limited).unwrap();
    assert_eq!(out["limits"], limits);
    assert_eq!(
        m.state.deployments.operator_secrets["API_KEY"]
            .limits
            .requests,
        Some(100)
    );
    let out = m
        .run_unproven(set_operator("API_KEY", "v", 2, Value::Null))
        .unwrap();
    assert!(out.get("limits").is_none(), "set again without one: {out}");
}

/// What a grantee spent with a limited secret adds up within a UTC month and starts over when
/// a note of the next month lands; a note of a month already past is dropped. Only a secret
/// with limits, a grant it holds and a unit pattern its limits name keep use. A revoked grant
/// takes its row with it, and a cleared secret all of them.
#[test]
fn a_grantees_use_adds_up_per_month_and_starts_over_when_it_turns() {
    use crate::system::{utc_month, Grantee, SecretLimits, SecretUse};
    let mut m = deploying(super::Deployments::Open);
    let (app, org) = (Grantee::App(APP.into()), Grantee::Org(ORG.into()));
    let note = |uses| SystemCmd::NoteOperatorSecretUse { uses };
    let dec = utc_month(1_796_083_200); // 2026-12-01T00:00:00Z
    let jan = utc_month(1_798_761_600); // 2027-01-01T00:00:00Z
    assert_eq!(
        (dec, jan, utc_month(1_798_761_599)),
        (202_612, 202_701, 202_612)
    );

    // No ceiling yet: nothing is kept.
    let _ok = m
        .run_unproven(set_operator("API_KEY", "v", 1, Value::Null))
        .unwrap();
    let _ok = m
        .run_unproven(grant_cmd("API_KEY", app.clone(), 2, Value::Null))
        .unwrap();
    let _ok = m
        .run_unproven(grant_cmd("API_KEY", org.clone(), 3, Value::Null))
        .unwrap();
    let _ok = m
        .run_unproven(note(vec![spent(&app, dec, 1, &[])]))
        .unwrap();
    assert!(m.state.deployments.operator_secret_use.is_empty());

    let limits = json!({ "requests": 10, "units": { "tokens_in:*": 100 } });
    let _ok = m.run_unproven(set_limited(4, limits)).unwrap();
    let version = *m.state.deployments.operator_secrets_version;
    let stranger = Grantee::App("CCCCCCCCCCCCCCCCCCCCCC".into());
    let out = m
        .run_unproven(note(vec![
            spent(&app, dec, 2, &[("tokens_in:*", 40), ("tokens_out:*", 7)]),
            spent(&app, dec, 1, &[("tokens_in:*", 20)]),
            spent(&org, dec, 5, &[]),
            spent(&stranger, dec, 9, &[]),
        ]))
        .unwrap();
    assert_eq!(out["counted"], 3, "the ungranted stranger counts nothing");
    assert_eq!(
        *m.state.deployments.operator_secrets_version, version,
        "a note signs nothing, so it moves no version"
    );
    let used = m.state.secret_use("API_KEY", Some(&app), dec);
    assert_eq!(
        used,
        SecretUse {
            month: dec,
            requests: 3,
            units: [("tokens_in:*".to_owned(), 60)].into(),
        }
    );
    assert_eq!(m.state.secret_use("API_KEY", Some(&org), dec).requests, 5);
    assert_eq!(
        m.state.secret_use("API_KEY", Some(&stranger), dec).requests,
        0
    );
    let held = &m.state.deployments.operator_secrets["API_KEY"].limits;
    assert_eq!(held.reached(&used), None);
    let full = SecretUse {
        requests: 10,
        ..used.clone()
    };
    assert_eq!(held.reached(&full).as_deref(), Some("10 requests a month"));

    // The month turns: December's use is no one's in January, and a late December note is
    // dropped once January's landed.
    assert_eq!(m.state.secret_use("API_KEY", Some(&app), jan).requests, 0);
    let _ok = m
        .run_unproven(note(vec![spent(&app, jan, 1, &[])]))
        .unwrap();
    let _ok = m
        .run_unproven(note(vec![spent(&app, dec, 4, &[])]))
        .unwrap();
    assert_eq!(
        m.state.secret_use("API_KEY", Some(&app), jan),
        SecretUse {
            month: jan,
            requests: 1,
            units: Default::default(),
        }
    );
    assert_eq!(m.state.secret_use("API_KEY", Some(&app), dec).requests, 0);

    // Revoked: the grantee's row goes; cleared: every row goes.
    let _ok = m
        .run_unproven(revoke_cmd("API_KEY", app.clone(), version + 1, Value::Null))
        .unwrap();
    assert!(!m.state.deployments.operator_secret_use["API_KEY"].contains_key(&format!("app:{APP}")));
    assert_eq!(m.state.secret_use("API_KEY", Some(&org), dec).requests, 5);
    let _ok = m
        .run_unproven(SystemCmd::ClearOperatorSecret {
            name: "API_KEY".into(),
            version: version + 2,
            proof: Value::Null,
        })
        .unwrap();
    assert!(m.state.deployments.operator_secret_use.is_empty());
    assert_eq!(SecretLimits::default().reached(&used), None);
}

/// A secret's total adds up what every run that carried it spent, whoever it reached it
/// through: its note names no grantee, so no grant's revocation drops it and a grant the
/// per-grantee limits never name still counts. It starts over when the month turns, and its
/// unit limits need a request limit beside them as a grantee's do.
#[test]
fn a_secrets_total_adds_up_over_every_grantee_and_starts_over_when_the_month_turns() {
    use crate::system::{utc_month, Grantee, SecretUseNote};
    let mut m = deploying(super::Deployments::Open);
    let e = m
        .run_unproven(set_limited(1, json!({ "total": { "units": { "*": 10 } } })))
        .unwrap_err();
    assert_eq!(e.kind(), crate::system::RejectionKind::Rejected, "{e}");
    let total_only = set_limited(
        1,
        json!({ "total": { "requests": 3, "units": { "*": 900 } } }),
    );
    let (_, args) = crate::system::operator_secret_statement(&total_only).unwrap();
    assert_eq!(
        args["limits"],
        json!({ "total": { "requests": 3, "units": { "*": 900 } } })
    );
    let _ok = m.run_unproven(total_only).unwrap();
    let app = Grantee::App(APP.into());
    let _ok = m
        .run_unproven(grant_cmd("API_KEY", app.clone(), 2, Value::Null))
        .unwrap();
    let (dec, jan) = (utc_month(1_796_083_200), utc_month(1_798_761_600));
    let total = |month, requests, units: &[(&str, u64)]| SecretUseNote {
        name: "API_KEY".into(),
        grantee: None,
        use_: crate::system::SecretUse {
            month,
            requests,
            units: units.iter().map(|(u, n)| ((*u).to_owned(), *n)).collect(),
        },
    };
    let note = |uses| SystemCmd::NoteOperatorSecretUse { uses };
    let out = m
        .run_unproven(note(vec![
            total(dec, 2, &[("*", 40), ("tokens_in:*", 5)]),
            total(dec, 1, &[]),
            spent(&app, dec, 1, &[]),
        ]))
        .unwrap();
    assert_eq!(
        out["counted"], 2,
        "no per-grantee limits: the grantee's line is not kept"
    );
    let held = m.state.secret_use("API_KEY", None, dec);
    assert_eq!((held.requests, held.units.get("*").copied()), (3, Some(40)));
    assert!(
        !held.units.contains_key("tokens_in:*"),
        "a pattern the total does not name"
    );
    assert_eq!(
        m.state.deployments.operator_secrets["API_KEY"]
            .limits
            .total
            .reached(&held)
            .as_deref(),
        Some("3 requests a month")
    );
    let _ok = m
        .run_unproven(revoke_cmd("API_KEY", app, 3, Value::Null))
        .unwrap();
    assert_eq!(
        m.state.secret_use("API_KEY", None, dec).requests,
        3,
        "kept past a revocation"
    );
    assert_eq!(
        m.state.secret_use("API_KEY", None, jan).requests,
        0,
        "a new month"
    );
    let _ok = m.run_unproven(note(vec![total(jan, 1, &[])])).unwrap();
    assert_eq!(m.state.secret_use("API_KEY", None, jan).requests, 1);
}

/// A secret granted to a deployment reaches every instance whose record names that deployment
/// (a unit's member records its instance's), no instance of another deployment or of none,
/// and only while the deployment stands: deleting it drops the grant and moves the version.
/// A grant to a deployment that does not exist, or to an id not shaped as a deployment's, is
/// refused.
#[test]
fn a_deployment_grant_reaches_the_instances_made_from_it_until_it_is_deleted() {
    use crate::system::{Grantee, BAD_GRANTEE, NO_SUCH_DEPLOYMENT};
    const D: &str = "0123456789abcdef0123456789abcdef";
    const E: &str = "fedcba9876543210fedcba9876543210";
    let mut m = machine_with_apps(
        1_000,
        &[
            ("top", None),
            ("member", None),
            ("loose", None),
            ("other", None),
        ],
    );
    for (app, d) in [("top", D), ("member", D), ("other", E)] {
        m.state.apps.records.get_mut(app).unwrap().deployment = Some(d.into());
    }
    for d in [D, E] {
        let _prev = m.state.deployments.records.insert(
            d.into(),
            serde_json::from_value(json!({ "id": d, "name": d, "owner": { "account": "alice" },
                "apps": {}, "createdBy": "alice", "createdAt": 1 }))
            .unwrap(),
        );
    }
    grant_operator(&mut m, &[]);
    let declared = BTreeMap::from([(
        "API_KEY".to_owned(),
        calimero_bundle::BundleSecret::header("api.example.com", &["/"], "x-api-key", None),
    )]);
    let reaches = |m: &SystemMachine, app: &str| {
        m.state
            .operator_secrets_for(app, ("p", SIGNER), &declared)
            .count()
            == 1
    };
    let grant = |grantee: Grantee| grant_cmd("API_KEY", grantee, 0, Value::Null);

    assert_eq!(
        m.run_unproven(grant(Grantee::Deployment("D".into())))
            .unwrap_err(),
        BAD_GRANTEE
    );
    assert_eq!(
        m.run_unproven(grant(Grantee::Deployment("a".repeat(32))))
            .unwrap_err(),
        NO_SUCH_DEPLOYMENT
    );
    let granted = m
        .run_unproven(grant(Grantee::Deployment(D.into())))
        .unwrap();
    assert_eq!(granted["grants"], json!([format!("deployment:{D}")]));
    for (app, reached) in [
        ("top", true),
        ("member", true),
        ("loose", false),
        ("other", false),
    ] {
        assert_eq!(reaches(&m, app), reached, "{app}");
    }
    // What a run carrying it spends counts toward the deployment, as toward any grantee the
    // operator's ceiling limits.
    assert_eq!(
        m.state.operator_grantees("API_KEY", "member"),
        vec![Grantee::Deployment(D.into())]
    );
    assert!(m.state.operator_grantees("API_KEY", "loose").is_empty());

    // An instance naming a deployment that no longer stands gets nothing of its grant.
    let _ok = m
        .run_unproven(grant(Grantee::Deployment(E.into())))
        .unwrap();
    assert!(reaches(&m, "other"));
    let held = m.state.deployments.records.remove(E).unwrap();
    assert!(!reaches(&m, "other"));
    let _prev = m.state.deployments.records.insert(E.into(), held);

    // Deleted (once no instance comes from it): its grant goes, and the version moves.
    for app in ["top", "member"] {
        let _gone = m.state.apps.records.remove(app);
    }
    let before = *m.state.deployments.operator_secrets_version;
    let _ok = m
        .run_unproven(SystemCmd::DeleteDeployment {
            deployment: D.into(),
            actor: "alice".into(),
            consent: Value::Null,
            standings: Vec::new(),
        })
        .unwrap();
    assert_eq!(
        m.state.deployments.operator_secrets["API_KEY"].grants,
        [Grantee::Deployment(E.into())].into_iter().collect()
    );
    assert_eq!(*m.state.deployments.operator_secrets_version, before + 1);
    assert_eq!(
        serde_json::to_value(Grantee::Deployment(D.into())).unwrap(),
        json!(format!("deployment:{D}"))
    );
    assert_eq!(
        serde_json::from_value::<Grantee>(json!(format!("deployment:{D}"))).unwrap(),
        Grantee::Deployment(D.into())
    );
}

/// Accepting a deployment counts its instances' files and runs against the new owner: the old
/// owner holds none of them, and the new owner's quota refuses the next byte.
#[test]
fn accepting_a_deployment_counts_its_instances_against_the_new_owner() {
    use super::{Deployer, Deployments};
    let mut m = deploying(Deployments::Granted);
    let _ok = m.run_unproven(account("dave")).unwrap();
    let org = || Deployer::Org("org".into());
    let dave = || Deployer::Account("dave".into());
    let grant = |who: Deployer| SystemCmd::GrantDeployer {
        deployer: who,
        until: None,
        at: 1,
        actor: super::OPERATOR.into(),
        proof: None,
        consent: None,
        standings: Vec::new(),
    };
    for who in [dave(), org()] {
        let _ok = m.run_unproven(grant(who)).unwrap();
    }
    let _ok = m
        .run_unproven(create_deployment("d", dave(), "dave"))
        .unwrap();
    let _ok = m.run_unproven(install_declaring("dave", "1.0.0")).unwrap();
    let _ok = m
        .run_unproven(offer_app("d", "notes", "1.0.0", "dave"))
        .unwrap();
    let _ok = m
        .run_unproven(instance("i1", "bob", "b-1.0.0", Some("d")))
        .unwrap();
    *m.state.cluster_version = Some("1.0.2".into());
    m.state.set_app_file_bytes("i1", 100);
    let slot = crate::system::RunSlot {
        payer: "account:dave".into(),
        fuel: 1,
        seq: 1,
        granted: true,
        refused: false,
        pool: String::new(),
    };
    let _prev = m
        .state
        .compute
        .runs
        .entry("i1".into())
        .or_default()
        .insert("r".into(), slot);
    let cap = crate::system::OrgQuotas {
        max_file_bytes: Some(100),
        ..crate::system::OrgQuotas::default()
    };
    let _prev = m.state.fleet.org_quotas.insert("org".into(), cap);
    assert_eq!(m.state.file_bytes("account:dave"), 100);

    let _ok = m
        .run_unproven(offer_deployment("d", org(), "dave", 100))
        .unwrap();
    let _ok = m
        .run_unproven(set_key(Some(public(&SEED)), "alice", Value::Null))
        .unwrap();
    let _ok = m.run_unproven(install_declaring("carol", "1.0.0")).unwrap();
    let _ok = m
        .run_unproven(accept_deployment("d", org(), 100, "carol", 110))
        .unwrap();
    let s = &m.state;
    assert_eq!(
        (s.file_bytes("account:dave"), s.file_bytes("org")),
        (0, 100)
    );
    assert_eq!(s.compute.runs["i1"]["r"].payer, "org");
    let refused = m
        .run_unproven(SystemCmd::ChargeFileBytes {
            app_id: "i1".into(),
            delta: 1,
        })
        .unwrap_err();
    assert!(refused.is_quota(), "{refused}");
}

/// A deployment's sign-up gate is named and dropped by its managers alone, each change under
/// a passkey consent over exactly that gate, once; a gate whose URL the sign-in page may not
/// send a person to, or whose key is not an Ed25519 key, is refused; it goes with the
/// deployment.
#[test]
fn a_deployments_managers_name_its_sign_up_gate() {
    let (mut m, mut alice, mut bob) = two_accounts();
    let _ok = m
        .run_unproven(create_deployment(
            "d",
            super::Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let key = calimero_identity::b64url(&[7; 32]);
    let gate = |url: &str, key: &str| crate::system::SignUpGate {
        url: url.into(),
        key: key.into(),
    };
    let set = |actor: &str, gate: Option<crate::system::SignUpGate>, consent: serde_json::Value| {
        SystemCmd::SetDeploymentGate {
            deployment: "d".into(),
            gate,
            actor: actor.into(),
            at: 20,
            consent,
            standings: Vec::new(),
        }
    };
    let good = gate("https://gate.example/check", &key);
    let args = crate::system::gate_args(Some(&good));
    assert!(m
        .run(set("alice", Some(good.clone()), serde_json::Value::Null))
        .is_err());
    let c = consent(&mut bob, "deployment:d", "__set_gate", &args);
    assert!(
        m.run(set("bob", Some(good.clone()), c)).is_err(),
        "bob manages nothing"
    );
    let other = gate("https://other.example/", &key);
    let c = consent(&mut alice, "deployment:d", "__set_gate", &args);
    assert!(
        m.run(set("alice", Some(other), c)).is_err(),
        "another gate under the consent"
    );
    for bad in [
        gate("http://gate.example/", &key),
        gate("https://gate.example/#x", &key),
        gate("javascript:alert(1)", &key),
        gate(
            &format!(
                "https://gate.example/{}",
                "a".repeat(crate::system::MAX_GATE_URL_BYTES)
            ),
            &key,
        ),
        gate(
            "https://gate.example/",
            &calimero_identity::b64url(&[7; 16]),
        ),
    ] {
        let c = consent(
            &mut alice,
            "deployment:d",
            "__set_gate",
            &crate::system::gate_args(Some(&bad)),
        );
        assert!(
            m.run(set("alice", Some(bad.clone()), c)).is_err(),
            "{bad:?}"
        );
    }
    let local = gate("http://localhost:9000/gate", &key);
    let c = consent(
        &mut alice,
        "deployment:d",
        "__set_gate",
        &crate::system::gate_args(Some(&local)),
    );
    let _ok = m.run(set("alice", Some(local), c)).unwrap();
    let c = consent(&mut alice, "deployment:d", "__set_gate", &args);
    let _ok = m.run(set("alice", Some(good.clone()), c.clone())).unwrap();
    assert!(
        m.run(set("alice", Some(good.clone()), c)).is_err(),
        "used once"
    );
    assert_eq!(m.state.deployments.deployment_gates.get("d"), Some(&good));

    let none = crate::system::gate_args(None);
    let c = consent(&mut alice, "deployment:d", "__set_gate", &none);
    let _ok = m.run(set("alice", None, c)).unwrap();
    assert!(m.state.deployments.deployment_gates.is_empty());
    let c = consent(&mut alice, "deployment:d", "__set_gate", &none);
    assert!(m.run(set("alice", None, c)).is_err(), "no gate to drop");

    let c = consent(&mut alice, "deployment:d", "__set_gate", &args);
    let _ok = m.run(set("alice", Some(good), c)).unwrap();
    let _ok = m.run_unproven(delete_deployment("d", "alice")).unwrap();
    assert!(m.state.deployments.deployment_gates.is_empty());
}

/// A deployment's managers set its sign-up with their own passkey; out-of-bounds settings are
/// refused, and deleting the deployment drops its count.
#[test]
fn a_deployments_managers_set_its_sign_up() {
    use crate::system::{
        deployment_sign_up_args, DeploymentSignUp, DeploymentSignUpPolicy,
        MAX_DEPLOYMENT_SIGN_UPS_PER_MINUTE,
    };
    let (mut m, mut alice, mut bob) = two_accounts();
    let _ok = m
        .run_unproven(create_deployment(
            "d",
            super::Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let shut = DeploymentSignUp {
        policy: DeploymentSignUpPolicy::None,
        per_minute: 5,
        total: 50,
    };
    let set = |actor: &str, sign_up: &DeploymentSignUp, consent: serde_json::Value| {
        SystemCmd::SetDeploymentSignUp {
            deployment: "d".into(),
            sign_up: sign_up.clone(),
            actor: actor.into(),
            consent,
            standings: Vec::new(),
        }
    };
    let args = deployment_sign_up_args(&shut);
    assert!(
        m.run(set("alice", &shut, Value::Null)).is_err(),
        "no passkey"
    );
    let c = consent(&mut bob, "deployment:d", "__set_sign_up", &args);
    assert!(m.run(set("bob", &shut, c)).is_err(), "bob manages nothing");
    let c = consent(&mut alice, "deployment:d", "__set_sign_up", &args);
    let open = DeploymentSignUp::default();
    assert!(
        m.run(set("alice", &open, c)).is_err(),
        "another setting under the consent"
    );
    for bad in [
        DeploymentSignUp {
            per_minute: 0,
            ..shut.clone()
        },
        DeploymentSignUp {
            per_minute: MAX_DEPLOYMENT_SIGN_UPS_PER_MINUTE + 1,
            ..shut.clone()
        },
        DeploymentSignUp {
            total: 0,
            ..shut.clone()
        },
    ] {
        let c = consent(
            &mut alice,
            "deployment:d",
            "__set_sign_up",
            &deployment_sign_up_args(&bad),
        );
        let e = m.run(set("alice", &bad, c)).unwrap_err();
        assert_eq!(e.kind(), RejectionKind::Rejected, "{bad:?}: {e}");
    }
    assert!(m.state.deployments.records["d"].sign_up.is_none());
    let c = consent(&mut alice, "deployment:d", "__set_sign_up", &args);
    let v = m.run(set("alice", &shut, c.clone())).unwrap();
    assert_eq!(v["signUp"]["policy"], "none");
    assert_eq!(
        m.state.deployments.records["d"].sign_up.as_ref(),
        Some(&shut)
    );
    assert!(m.run(set("alice", &shut, c)).is_err(), "used once");

    m.state
        .count_sign_up(Some("d"), crate::system::Admission::Open, 60);
    let _ok = m.run_unproven(delete_deployment("d", "alice")).unwrap();
    assert!(m.state.sign_up.deployments.is_empty());
}

/// A window a far-future sign-up pinned refuses honest ones; the manager's next setting starts
/// the allowance's minute afresh and keeps the total.
#[test]
fn a_sign_up_setting_change_restarts_the_allowance_minute() {
    use crate::system::{
        deployment_sign_up_args, Admission, DeploymentSignUp, DeploymentSignUpPolicy,
    };
    let (mut m, mut alice, _bob) = two_accounts();
    let _ok = m
        .run_unproven(create_deployment(
            "d",
            super::Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let setting = DeploymentSignUp {
        policy: DeploymentSignUpPolicy::Open,
        per_minute: 1,
        total: 50,
    };
    let set = |m: &mut SystemMachine, alice: &mut _| {
        let c = consent(
            alice,
            "deployment:d",
            "__set_sign_up",
            &deployment_sign_up_args(&setting),
        );
        m.run(SystemCmd::SetDeploymentSignUp {
            deployment: "d".into(),
            sign_up: setting.clone(),
            actor: "alice".into(),
            consent: c,
            standings: Vec::new(),
        })
        .unwrap()
    };
    let _v = set(&mut m, &mut alice);
    let now = 1_000 * 60;
    m.state
        .count_sign_up(Some("d"), Admission::Open, now + 365 * 86_400);
    let e = m
        .state
        .admits_through(Some("d"), Admission::Open, now)
        .unwrap_err();
    assert!(e.is_quota(), "{e}");
    let _v = set(&mut m, &mut alice);
    m.state
        .admits_through(Some("d"), Admission::Open, now)
        .unwrap();
    assert_eq!(m.state.sign_up.deployments["d"].total, 1);
}

/// `SetInstanceCap` on `deployment`, `total` and `per_minute` its bounds.
fn instance_cap(deployment: &str, total: Option<u32>, per_minute: Option<u32>) -> SystemCmd {
    SystemCmd::SetInstanceCap {
        deployment: deployment.into(),
        cap: super::super::InstanceCap { total, per_minute },
        proof: Value::Null,
    }
}

/// bob's instance `id` of `notes@1.0.0` from `deployment`, made at `at`.
fn instance_at(id: &str, deployment: &str, at: u64) -> SystemCmd {
    SystemCmd::CreateApp {
        app: Box::new(
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 0, "bundle": "b-1.0.0", "owner": "bob",
                "org": p("bob"), "replicas": [1], "createdAt": at, "deployment": deployment,
            }))
            .unwrap(),
        ),
        org: None,
        unit_offer: None,
        join: None,
    }
}

/// The place an install of instance `app` from `deployment` holds at `at` (`ReserveInstance`),
/// written before its organization and its unit's apps.
fn reserve(app: &str, deployment: &str, at: u64) -> SystemCmd {
    SystemCmd::ReserveInstance {
        deployment: deployment.into(),
        app: app.into(),
        at,
    }
}

/// An install that failed before its instance was made gives its place back; a release naming
/// another deployment, or an instance made, changes nothing.
#[test]
fn a_failed_install_gives_its_place_back() {
    const T: u64 = 6_000;
    let release = |app: &str, deployment: &str| SystemCmd::ReleaseInstance {
        deployment: deployment.into(),
        app: app.into(),
    };
    let mut m = offering();
    let _ok = m.run_unproven(instance_cap("a", Some(1), None)).unwrap();
    let _ok = m.run_unproven(reserve("i1", "a", T)).unwrap();
    assert!(m
        .run_unproven(reserve("i2", "a", T))
        .unwrap_err()
        .is_quota());
    // Naming another deployment frees nothing.
    let _ok = m.run_unproven(release("i1", "zz")).unwrap();
    assert!(m
        .run_unproven(reserve("i2", "a", T))
        .unwrap_err()
        .is_quota());
    let _ok = m.run_unproven(release("i1", "a")).unwrap();
    assert!(m.state.deployments.instance_reservations.is_empty());
    let _ok = m.run_unproven(reserve("i2", "a", T)).unwrap();
    let _ok = m.run_unproven(instance_at("i2", "a", T)).unwrap();
    // A made instance counts itself: releasing its place does not free it.
    let _ok = m.run_unproven(release("i2", "a")).unwrap();
    assert!(m
        .run_unproven(reserve("i3", "a", T))
        .unwrap_err()
        .is_quota());
}

/// bob's new organization `id`, made at `at`.
fn new_org(id: &str, at: u64) -> SystemCmd {
    SystemCmd::CreateOrg {
        org_id: id.into(),
        name: id.into(),
        actor: "bob".into(),
        release: None,
        recovery_key: None,
        at,
        app_team: None,
        capabilities: None,
    }
}

/// A cluster where alice's deployment `a` offers `notes@1.0.0`.
fn offering() -> SystemMachine {
    let mut m = deploying(super::Deployments::Open);
    let alice = super::Deployer::Account("alice".into());
    let _ok = m
        .run_unproven(create_deployment("a", alice, "alice"))
        .unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = m
        .run_unproven(offer_app("a", "notes", "1.0.0", "alice"))
        .unwrap();
    m
}

/// An install past a deployment's total is refused `429 QUOTA_EXCEEDED` at its reservation;
/// deleting an instance frees its place, and lowering the cap removes nothing.
#[test]
fn an_install_past_a_deployments_total_is_refused_its_place() {
    const T: u64 = 6_000;
    let mut m = offering();
    let _ok = m.run_unproven(instance_cap("a", Some(2), None)).unwrap();
    for i in ["i1", "i2"] {
        let _ok = m.run_unproven(reserve(i, "a", T)).unwrap();
        let _ok = m.run_unproven(instance_at(i, "a", T)).unwrap();
    }
    assert_eq!(m.state.instances_from("a", T), 2);

    let e = m.run_unproven(reserve("i3", "a", T)).unwrap_err();
    assert!(e.is_quota(), "{e}");
    assert_eq!(e.status(), 429);
    assert_eq!(e.code(), "QUOTA_EXCEEDED");
    assert!(m.state.instance_room("a", T).unwrap_err().is_quota());
    // None for a deployment that does not exist, nor twice for one instance.
    assert!(m.run_unproven(reserve("i4", "zz", T)).is_err());
    let _gone = m.state.apps.records.remove("i2");
    assert!(m.run_unproven(reserve("i1", "a", T)).is_err());

    // Lowered under what exists: nothing is removed, nothing new is made.
    let _ok = m.run_unproven(instance_cap("a", Some(1), None)).unwrap();
    assert_eq!(m.state.instances_from("a", T), 1);
    assert!(m
        .run_unproven(reserve("i3", "a", T))
        .unwrap_err()
        .is_quota());
    let _gone = m.state.apps.records.remove("i1");
    let _ok = m.run_unproven(reserve("i3", "a", T)).unwrap();

    // No cap: no bound.
    let _ok = m.run_unproven(instance_cap("a", None, None)).unwrap();
    assert!(m.state.deployments.instance_caps.is_empty());
    let _ok = m.run_unproven(instance_at("i3", "a", T)).unwrap();
    let _ok = m.run_unproven(reserve("i5", "a", T)).unwrap();
    let _ok = m.run_unproven(reserve("i6", "a", T)).unwrap();
}

/// An install reserved before its deployment had a cap still holds its place once a cap is
/// set, so the first cap is not exceeded by installs underway.
#[test]
fn an_install_underway_when_a_cap_comes_holds_its_place() {
    const T: u64 = 6_000;
    let mut m = offering();
    let _ok = m.run_unproven(reserve("i1", "a", T)).unwrap();
    let _ok = m.run_unproven(instance_cap("a", Some(1), None)).unwrap();
    assert_eq!(m.state.instances_from("a", T), 1);
    assert!(m
        .run_unproven(reserve("i2", "a", T))
        .unwrap_err()
        .is_quota());
    let _ok = m.run_unproven(instance_at("i1", "a", T)).unwrap();
    assert_eq!(m.state.instances_from("a", T), 1);
    assert!(m.state.deployments.instance_reservations.is_empty());
}

/// Two installs racing for the last place are reserved on root one after the other: the second
/// is refused though no instance exists yet, and the rate of one minute is judged the same.
#[test]
fn two_installs_racing_for_the_last_place_make_one_instance() {
    const T: u64 = 6_000;
    let mut m = offering();
    let _ok = m.run_unproven(instance_cap("a", Some(2), None)).unwrap();
    let _ok = m.run_unproven(reserve("i0", "a", T)).unwrap();
    let _ok = m.run_unproven(instance_at("i0", "a", T)).unwrap();
    // Into an organization that exists: both read one place free; the first holds it.
    assert_eq!(m.state.instance_room("a", T), Ok(()));
    let _ok = m.run_unproven(reserve("i1", "a", T)).unwrap();
    assert!(m
        .run_unproven(reserve("i2", "a", T))
        .unwrap_err()
        .is_quota());
    let _ok = m.run_unproven(instance_at("i1", "a", T)).unwrap();
    assert_eq!(m.state.instances_from("a", T), 2);
    assert!(m.state.instance_room("a", T).unwrap_err().is_quota());

    // Into new organizations: the place comes before the organization, so the refused
    // install makes none.
    let _ok = m.run_unproven(instance_cap("a", Some(3), None)).unwrap();
    let _ok = m.run_unproven(reserve("n1", "a", T)).unwrap();
    assert!(m
        .run_unproven(reserve("n2", "a", T))
        .unwrap_err()
        .is_quota());
    let _ok = m.run_unproven(new_org("o1", T)).unwrap();
    assert_eq!(m.state.instances_from("a", T), 3);

    // The rate: two installs in one minute against a rate of one.
    let _ok = m.run_unproven(instance_cap("a", None, Some(1))).unwrap();
    const NEXT: u64 = T + 60;
    let _ok = m.run_unproven(reserve("r1", "a", NEXT)).unwrap();
    assert!(m
        .run_unproven(reserve("r2", "a", NEXT + 1))
        .unwrap_err()
        .is_quota());
}

/// A place whose instance is never made expires after [`INSTANCE_RESERVATION_SECS`]; one whose
/// instance root holds goes as the instance comes.
#[test]
fn a_place_whose_instance_is_never_made_expires() {
    use super::super::INSTANCE_RESERVATION_SECS as HOLD;
    const T: u64 = 6_000;
    let mut m = offering();
    let _ok = m.run_unproven(instance_cap("a", Some(1), None)).unwrap();
    let _ok = m.run_unproven(reserve("lost", "a", T)).unwrap();
    assert_eq!(m.state.instances_from("a", T + HOLD - 1), 1);
    assert!(m
        .run_unproven(reserve("i1", "a", T + HOLD - 1))
        .unwrap_err()
        .is_quota());
    assert_eq!(m.state.instances_from("a", T + HOLD), 0);
    let _ok = m.run_unproven(reserve("i1", "a", T + HOLD)).unwrap();
    assert!(!m
        .state
        .deployments
        .instance_reservations
        .contains_key("lost"));

    // Made: the instance takes its place; deleted, both are gone.
    let _ok = m.run_unproven(instance_at("i1", "a", T + HOLD)).unwrap();
    assert!(m.state.deployments.instance_reservations.is_empty());
    let _gone = m.state.apps.records.remove("i1");
    assert_eq!(m.state.instances_from("a", T + HOLD), 0);
    let _ok = m.run_unproven(reserve("i2", "a", T + HOLD)).unwrap();
}

/// A deployment's rate counts installs admitted in a minute by the time each command carries;
/// a stamp behind the minute counted counts in it.
#[test]
fn an_install_past_a_deployments_rate_waits_for_the_next_minute() {
    const MINUTE: u64 = 100 * 60;
    let mut m = offering();
    let _ok = m.run_unproven(instance_cap("a", None, Some(2))).unwrap();
    let _ok = m.run_unproven(reserve("i0", "a", MINUTE - 1)).unwrap();
    let _ok = m.run_unproven(reserve("i1", "a", MINUTE)).unwrap();
    let _ok = m.run_unproven(reserve("i2", "a", MINUTE + 59)).unwrap();
    assert_eq!(m.state.admitted_in_minute("a", MINUTE + 30), 2);
    let refused = m.run_unproven(reserve("i3", "a", MINUTE + 1)).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
    // An earlier minute's stamp (a proposer's clock behind) is no way around it.
    let refused = m.run_unproven(reserve("i3", "a", MINUTE - 60)).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
    // The next minute starts again.
    let _ok = m.run_unproven(reserve("i3", "a", MINUTE + 60)).unwrap();
}

/// The rate counts installs admitted, not instances that still exist: an instance made and
/// deleted in the minute still holds its place in it.
#[test]
fn a_deleted_instance_still_counts_in_its_minute() {
    const MINUTE: u64 = 100 * 60;
    let mut m = offering();
    let _ok = m.run_unproven(instance_cap("a", None, Some(1))).unwrap();
    let _ok = m.run_unproven(reserve("i1", "a", MINUTE)).unwrap();
    let _ok = m.run_unproven(instance_at("i1", "a", MINUTE)).unwrap();
    let _gone = m.state.apps.records.remove("i1");
    let refused = m.run_unproven(reserve("i2", "a", MINUTE + 1)).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
    let _ok = m.run_unproven(reserve("i2", "a", MINUTE + 60)).unwrap();
}

/// `owner`'s app `id` of `kv@0.1.0` from `deployment`, a member of a unit as the node marks
/// one it creates (`metadata.unit`).
fn marked_member(id: &str, deployment: &str) -> SystemCmd {
    serde_json::from_value(json!({ "op": "createApp", "args": {
        "app": {
            "appId": id, "name": id, "group": 0, "bundle": "kv-0.1.0", "owner": "bob",
            "org": p("bob"), "replicas": [1], "createdAt": 10, "deployment": deployment,
            "release": { "package": "kv", "version": "0.1.0" },
            "metadata": { "unit": { "of": "i1", "as": "kv" } },
        },
        "unit_offer": { "package": "p", "version": "1.0.0" },
    }}))
    .unwrap()
}

/// The apps a unit creates with an instance are marked as members and not counted, so a unit
/// is one instance; nor are members whose instance was never made.
#[test]
fn a_units_apps_count_as_their_instance() {
    let mut m = offering();
    let _ok = m.run_unproven(install_member_release("alice")).unwrap();
    let _ok = m.run_unproven(instance_cap("a", Some(2), None)).unwrap();
    let _ok = m.run_unproven(marked_member("d1", "a")).unwrap();
    let _ok = m
        .run_unproven(notes_instance("i1", Some("a"), json!({ "kv": "d1" })))
        .unwrap();
    assert_eq!(m.state.instances_from("a", 10), 1);
    // Orphans: their instance's install failed after making them.
    let _ok = m.run_unproven(marked_member("o1", "a")).unwrap();
    let _ok = m.run_unproven(marked_member("o2", "a")).unwrap();
    assert_eq!(m.state.instances_from("a", 10), 1);
    assert_eq!(m.state.instance_room("a", 10), Ok(()));
    let _ok = m.run_unproven(instance_at("i2", "a", 10)).unwrap();
    assert!(m.state.instance_room("a", 10).unwrap_err().is_quota());
}

/// The operator alone sets a deployment's cap: its signature over `{ deployment, cap }`,
/// that cap and no other, on a deployment that exists; deleting the deployment drops it.
#[test]
fn an_instance_cap_carries_the_operators_signature() {
    use super::super::{instance_cap_args, InstanceCap};
    let mut m = SystemMachine::default();
    let _ok = m
        .run_unproven(SystemCmd::Genesis {
            governance: Governance::default(),
            release: Some("1.0.0".into()),
            operator_key: Some(operator_signer().1),
            nodes: Vec::new(),
        })
        .unwrap();
    let _ok = m.run_unproven(account("alice")).unwrap();
    let _ok = m
        .run_unproven(create_deployment(
            "a",
            super::Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let cap = InstanceCap {
        total: Some(10),
        per_minute: Some(2),
    };
    let set = |deployment: &str, cap: &InstanceCap, proof: Value| SystemCmd::SetInstanceCap {
        deployment: deployment.into(),
        cap: cap.clone(),
        proof,
    };
    let over = |deployment: &str, cap: &InstanceCap| {
        signed(
            "cluster",
            "__set_instance_cap",
            &instance_cap_args(deployment, cap),
        )
    };
    assert!(m.run(set("a", &cap, Value::Null)).is_err(), "unsigned");
    let other = InstanceCap {
        total: Some(1_000),
        ..cap.clone()
    };
    assert!(
        m.run(set("a", &other, over("a", &cap))).is_err(),
        "another cap"
    );
    assert!(
        m.run(set("zz", &cap, over("zz", &cap))).is_err(),
        "no such deployment"
    );
    let _ok = m.run(set("a", &cap, over("a", &cap))).unwrap();
    assert_eq!(m.state.deployments.instance_caps["a"], cap);

    // The minute's count goes with the rate, and with the deployment.
    let _ok = m.run_unproven(reserve("i1", "a", 600)).unwrap();
    assert_eq!(m.state.admitted_in_minute("a", 600), 1);
    let no_rate = InstanceCap {
        per_minute: None,
        ..cap.clone()
    };
    let _ok = m.run(set("a", &no_rate, over("a", &no_rate))).unwrap();
    assert!(m.state.deployments.instance_windows.is_empty());
    let _ok = m.run(set("a", &cap, over("a", &cap))).unwrap();
    let _ok = m.run_unproven(reserve("i2", "a", 600)).unwrap();
    assert_eq!(m.state.admitted_in_minute("a", 600), 1);

    let _ok = m.run_unproven(delete_deployment("a", "alice")).unwrap();
    assert!(m.state.deployments.instance_caps.is_empty());
    assert!(m.state.deployments.instance_windows.is_empty());
}

/// State from before instance caps reads with none and writes as it was: deployment tables
/// holding no cap and no place; a place held writes under its own name and reads back.
#[test]
fn state_from_before_instance_caps_reads_and_writes_as_before() {
    let mut m = offering();
    let before = serde_json::to_value(&m.state).unwrap();
    assert!(before.get("instanceCaps").is_none(), "{before}");
    assert!(before.get("instanceReservations").is_none(), "{before}");
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);

    let _ok = m.run_unproven(instance_cap("a", Some(1), None)).unwrap();
    let _ok = m.run_unproven(reserve("i1", "a", 7)).unwrap();
    let held = serde_json::to_value(&m.state).unwrap();
    assert_eq!(
        held["instanceReservations"],
        json!({ "i1": { "deployment": "a", "at": 7 } })
    );
    let restored: SystemState = serde_json::from_value(held.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), held);
}

/// An instance's owner neither adds nor changes `unit` in its metadata, which marks the apps
/// a release creates and is not counted; its other metadata is set as before.
#[test]
fn an_owner_does_not_mark_an_instance_out_of_its_cap() {
    const T: u64 = 6_000;
    let set = |metadata: Value| SystemCmd::SetAppMetadata {
        app_id: "i1".into(),
        metadata,
        actor: "bob".into(),
        org: None,
    };
    let mut m = offering();
    let _ok = m.run_unproven(instance_at("i1", "a", T)).unwrap();
    // Below the version that brings caps, metadata is as free as it was.
    let _ok = m
        .run_unproven(set(json!({ "unit": { "of": "x", "as": "y" } })))
        .unwrap();
    let _ok = m.run_unproven(set(json!({}))).unwrap();

    *m.state.cluster_version = Some("1.0.2".into());
    let _ok = m.run_unproven(instance_cap("a", Some(1), None)).unwrap();
    assert!(m
        .run_unproven(set(json!({ "unit": { "of": "x", "as": "y" } })))
        .is_err());
    assert_eq!(m.state.instances_from("a", T), 1);
    assert!(m
        .run_unproven(reserve("i2", "a", T))
        .unwrap_err()
        .is_quota());
    let _ok = m.run_unproven(set(json!({ "title": "mine" }))).unwrap();
    assert_eq!(m.state.apps.records["i1"].metadata["title"], "mine");
}

fn set_hub(deployment: &str, hub: Option<&str>, actor: &str) -> SystemCmd {
    SystemCmd::SetDeploymentHub {
        deployment: deployment.into(),
        hub: hub.map(Into::into),
        actor: actor.into(),
        consent: serde_json::Value::Null,
        standings: Vec::new(),
    }
}

/// Marks `owner`'s own organization ([`p`]) personal, as a sign-up makes it.
fn personal(m: &mut SystemMachine, owner: &str) {
    m.state.orgs.records.get_mut(&p(owner)).unwrap().personal = true;
}

/// A deployment's hub is an instance of it that its owner holds, in the owner's organization,
/// named by a manager; it is cleared when the instance leaves the owner, and judged again on
/// every read ([`SystemState::hub_of`]).
#[test]
fn a_deployments_hub_is_an_instance_its_owner_holds() {
    use super::{Deployer, Deployments};
    use crate::system::HUB_NOT_HELD;
    let mut m = deploying(Deployments::Open);
    let _ok = m
        .run_unproven(set_key(Some(public(&SEED)), "alice", Value::Null))
        .unwrap();
    let _ok = m
        .run_unproven(create_deployment(
            "a",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m
        .run_unproven(create_deployment("o", Deployer::Org("org".into()), "carol"))
        .unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    for d in ["a", "o"] {
        let by = if d == "a" { "alice" } else { "carol" };
        let _ok = m.run_unproven(offer_app(d, "notes", "1.0.0", by)).unwrap();
    }
    for (id, owner, d) in [
        ("hub", "alice", Some("a")),
        ("customer", "bob", Some("a")),
        ("outside", "alice", None),
        ("bobs", "bob", Some("o")),
    ] {
        let _ok = m.run_unproven(instance(id, owner, "b-1.0.0", d)).unwrap();
    }
    let mut in_org = instance("org-hub", "alice", "b-1.0.0", Some("o"));
    if let SystemCmd::CreateApp { app, .. } = &mut in_org {
        app.org = "org".into();
    }
    let _ok = m.run_unproven(in_org).unwrap();
    let not_held = Err(HUB_NOT_HELD.into());

    // Only a manager names one, and only an instance of the deployment its owner holds.
    let e = m
        .run_unproven(set_hub("a", Some("hub"), "bob"))
        .unwrap_err();
    assert!(e.message().contains("manage"), "{e}");
    assert_eq!(
        m.run_unproven(set_hub("a", Some("customer"), "alice")),
        not_held
    );
    assert_eq!(
        m.run_unproven(set_hub("a", Some("outside"), "alice")),
        not_held
    );
    assert_eq!(
        m.run_unproven(set_hub("a", Some("nope"), "alice")),
        not_held
    );
    assert_eq!(
        m.run_unproven(set_hub("a", Some("hub"), "alice")),
        not_held,
        "an account's hub is in its personal organization"
    );
    personal(&mut m, "alice");
    let _ok = m.run_unproven(set_hub("a", Some("hub"), "alice")).unwrap();
    assert_eq!(m.state.hub_of("a"), Some("hub"));

    // An organization's: an instance in that organization.
    assert_eq!(
        m.run_unproven(set_hub("o", Some("bobs"), "carol")),
        not_held
    );
    let _ok = m
        .run_unproven(set_hub("o", Some("org-hub"), "carol"))
        .unwrap();
    assert_eq!(m.state.hub_of("o"), Some("org-hub"));

    // Cleared by a manager, or when the instance goes.
    let _ok = m.run_unproven(set_hub("o", None, "carol")).unwrap();
    assert_eq!(m.state.deployments.records["o"].hub, None);
    m.state.remove_app("hub");
    assert_eq!(m.state.deployments.records["a"].hub, None);
}

/// A deployment handed to another owner loses its hub: the new owner does not hold it.
#[test]
fn a_deployment_changing_hands_loses_its_hub() {
    use super::{Deployer, Deployments};
    let mut m = deploying(Deployments::Open);
    personal(&mut m, "alice");
    let _ok = m
        .run_unproven(create_deployment(
            "a",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = m
        .run_unproven(offer_app("a", "notes", "1.0.0", "alice"))
        .unwrap();
    let _ok = m
        .run_unproven(instance("hub", "alice", "b-1.0.0", Some("a")))
        .unwrap();
    let _ok = m.run_unproven(set_hub("a", Some("hub"), "alice")).unwrap();
    let bob = || Deployer::Account("bob".into());
    let _ok = m
        .run_unproven(offer_deployment("a", bob(), "alice", 100))
        .unwrap();
    let _ok = m
        .run_unproven(accept_deployment("a", bob(), 100, "bob", 101))
        .unwrap();
    assert_eq!(m.state.deployments.records["a"].hub, None);
    assert_eq!(m.state.hub_of("a"), None);
}

/// Naming a hub carries a manager's passkey consent over exactly that hub, once: a forged
/// entry (no consent, another's passkey, another hub) is refused at apply.
#[test]
fn naming_a_hub_carries_its_managers_consent() {
    use super::Deployer;
    let (mut m, mut alice, mut bob) = two_accounts();
    personal(&mut m, "alice");
    let _ok = m
        .run_unproven(create_deployment(
            "d",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 5)).unwrap();
    let _ok = m
        .run_unproven(offer_app("d", "notes", "1.0.0", "alice"))
        .unwrap();
    for id in ["h1", "h2"] {
        let _ok = m
            .run_unproven(instance(id, "alice", "b-1.0.0", Some("d")))
            .unwrap();
    }
    let named = |hub: &str, consent: Value| SystemCmd::SetDeploymentHub {
        deployment: "d".into(),
        hub: Some(hub.into()),
        actor: "alice".into(),
        consent,
        standings: Vec::new(),
    };
    let h1 = json!({ "hub": "h1" });
    assert!(m.run(named("h1", Value::Null)).is_err(), "no consent");
    let by_bob = consent(&mut bob, "deployment:d", "__set_hub", &h1);
    assert!(m.run(named("h1", by_bob)).is_err(), "bob's passkey");
    let c = consent(&mut alice, "deployment:d", "__set_hub", &h1);
    assert!(m.run(named("h2", c.clone())).is_err(), "another hub");
    let other = consent(&mut alice, "deployment:x", "__set_hub", &h1);
    assert!(m.run(named("h1", other)).is_err(), "another deployment");
    let _ok = m.run(named("h1", c.clone())).unwrap();
    assert!(m.run(named("h1", c)).is_err(), "used once");
    assert_eq!(m.state.hub_of("d"), Some("h1"));
}

/// A deployment written before hubs reads with none and writes as it did.
#[test]
fn a_deployment_from_before_hubs_reads_with_none_and_writes_as_before() {
    let written = json!({
        "id": "d", "name": "d", "owner": { "account": "alice" }, "apps": {},
        "createdBy": "alice", "createdAt": 1,
    });
    let d: super::Deployment = serde_json::from_value(written.clone()).unwrap();
    assert_eq!(d.hub, None);
    assert_eq!(serde_json::to_value(&d).unwrap(), written);
}
