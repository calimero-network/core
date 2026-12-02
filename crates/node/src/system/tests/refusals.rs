//! Each area's refusals keep the wording, status and code they always had; the status comes from
//! the refusal's kind ([`super::super::rejection`]).

use super::*;

/// The status a client sees for a refusal comes from what the log refused it
/// for, never from its wording: a quota refusal worded otherwise is still
/// `429 QUOTA_EXCEEDED`, and a refusal of another kind whose wording happens
/// to start like a quota's is still `400 REJECTED`.
#[test]
fn a_refusals_status_comes_from_its_kind_not_its_wording() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let owned = m
        .state
        .orgs
        .values()
        .filter(|o| !o.personal && o.role("alice") == Some(OrgRole::Owner))
        .count();
    m.state.quotas.max_orgs_per_account = u32::try_from(owned + 1).unwrap();
    let create = |id: &str| SystemCmd::CreateOrg {
        org_id: id.into(),
        name: "Team".into(),
        actor: "alice".into(),
        release: None,
        recovery_key: None,
        at: 0,
        name_fits: true,
        personal: false,
        app_team: None,
        capabilities: None,
    };
    let _ok = m.run_unproven(create("team")).unwrap();
    // What `apply` answers, its message reworded, as the API reads it.
    let answer = |refused: &_, wording: &str| {
        let mut out: Value = serde_json::from_slice(&super::err(refused)).unwrap();
        out["err"] = wording.into();
        let e = super::output(out.to_string().as_bytes()).unwrap_err();
        let api = crate::node::rejected(&e);
        (api.status, api.code)
    };
    let quota = m.run_unproven(create("team2")).unwrap_err();
    assert_eq!(
        answer(&quota, "too many organizations for this account"),
        (429, "QUOTA_EXCEEDED".to_owned())
    );
    let other = m
        .run_unproven(SystemCmd::DeleteOrg {
            org: "no-such-org".into(),
            actor: "alice".into(),
            consent: Value::Null,
            at: 0,
        })
        .unwrap_err();
    assert_eq!(
        answer(&other, "quota exceeded: none, this organization is unknown"),
        (400, "REJECTED".to_owned())
    );
}

/// `CreateApp`'s own refusals reach a client with the wording, status and code
/// they always had: each check is named, none changed what it answers.
#[test]
fn a_create_apps_refusals_keep_their_wording_and_code() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let _prev = m.state.bundles.insert(
        "b1".into(),
        serde_json::from_value(json!({ "hash": "b1", "size": 1, "uploadedBy": "alice" })).unwrap(),
    );
    let create = |changes: Value, unit_offer: Option<PackageRef>| {
        let mut app = json!({
            "appId": "new", "name": "new", "group": 0, "bundle": "b1", "owner": "alice",
            "org": p("alice"), "replicas": [1], "createdAt": 10,
        });
        for (key, value) in changes.as_object().unwrap() {
            app[key] = value.clone();
        }
        SystemCmd::CreateApp {
            app: Box::new(serde_json::from_value(app).unwrap()),
            org: None,
            unit_offer,
            offers_only: false,
        }
    };
    let offer = PackageRef {
        package: "p".into(),
        version: "1.0.0".into(),
        service: None,
        compute: false,
    };
    let cases = [
        (create(json!({ "bundle": "nope" }), None), "unknown bundle"),
        (create(json!({ "appId": "app" }), None), "app exists"),
        (
            create(json!({ "deployment": "nope" }), None),
            "no such deployment",
        ),
        (
            create(json!({}), Some(offer)),
            "a unit's offer comes with the deployment that makes it",
        ),
        (
            create(json!({ "owner": "carol", "org": "org" }), None),
            "owner is not a member of the organization",
        ),
        (
            create(json!({ "owner": "bob", "org": "org" }), None),
            "creating apps here needs the CREATE_APP capability",
        ),
    ];
    for (cmd, message) in cases {
        let refused = m.run_unproven(cmd).unwrap_err();
        let api = crate::node::rejected(&refused);
        assert_eq!(
            (api.message.as_str(), api.status, api.code.as_str()),
            (message, 400, "REJECTED")
        );
    }
    m.state.quotas.max_apps_per_account = 1;
    let refused = m.run_unproven(create(json!({}), None)).unwrap_err();
    let api = crate::node::rejected(&refused);
    assert_eq!(
        (api.message.as_str(), api.status, api.code.as_str()),
        ("quota exceeded: apps", 429, "QUOTA_EXCEEDED")
    );
}

/// An organization command's refusals reach a client with the wording, status
/// and code they always had: each check is named, none changed what it answers.
#[test]
fn an_org_commands_refusals_keep_their_wording_and_code() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let update_team = |parent: Option<Option<String>>, team: &str| SystemCmd::UpdateTeam {
        org: "org".into(),
        team: team.into(),
        name: None,
        join: None,
        parent,
        metadata: None,
        actor: "alice".into(),
        all_apps_rows: true,
        close_drops_below: true,
    };
    let cases = [
        (
            SystemCmd::DeleteOrg {
                org: "nope".into(),
                actor: "alice".into(),
                consent: Value::Null,
                at: 0,
            },
            "no such organization",
        ),
        (
            SystemCmd::CreateOrg {
                org_id: "org".into(),
                name: "Docs".into(),
                actor: "alice".into(),
                release: None,
                recovery_key: None,
                at: 0,
                name_fits: true,
                personal: false,
                app_team: None,
                capabilities: None,
            },
            "organization exists",
        ),
        (
            SystemCmd::SetOrgRole {
                org: "org".into(),
                account: "carol".into(),
                role: OrgRole::Member,
                actor: "bob".into(),
                consent: Value::Null,
                member: None,
            },
            "only admins manage members",
        ),
        (
            SystemCmd::RemoveOrgMember {
                org: "org".into(),
                account: "alice".into(),
                actor: "alice".into(),
                consent: Value::Null,
            },
            "transfer ownership before removing the owner",
        ),
        (
            SystemCmd::CreateTeam {
                org: "org".into(),
                team_id: "t".into(),
                name: "T".into(),
                parent: None,
                join: crate::types::TeamJoin::Invite,
                actor: "alice".into(),
                member_child_teams: true,
            },
            "team exists",
        ),
        (update_team(None, "nope"), "no such team"),
        (
            update_team(Some(Some("t".into())), "t"),
            "a team cannot move under itself",
        ),
        (
            SystemCmd::SetOrgSettings {
                org: "org".into(),
                settings: super::OrgSettings::default(),
                actor: "alice".into(),
                consent: Value::Null,
            },
            "no setting to change",
        ),
    ];
    for (cmd, message) in cases {
        let refused = m.run_unproven(cmd).unwrap_err();
        let api = crate::node::rejected(&refused);
        assert_eq!(
            (api.message.as_str(), api.status, api.code.as_str()),
            (message, 400, "REJECTED")
        );
    }
}

/// Each logged command (its JSON, as the log keeps it) is refused with this
/// message as `400 REJECTED`, by its own rules on `m`'s state.
fn assert_rejected(m: &mut SystemMachine, cases: Vec<(Value, &str)>) {
    for (logged, message) in cases {
        let cmd = serde_json::from_value::<SystemCmd>(logged.clone()).unwrap();
        let refused = m.run_unproven(cmd).unwrap_err();
        let api = crate::node::rejected(&refused);
        assert_eq!(
            (api.message.as_str(), api.status, api.code.as_str()),
            (message, 400, "REJECTED"),
            "{logged}"
        );
    }
}

/// The sign-up area's refusals keep their wording and code.
#[test]
fn sign_up_refusals_keep_their_wording_and_code() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let invite =
        |by: &str| json!({ "expiresAt": 20, "usesLeft": 1, "createdBy": by, "createdAt": 10 });
    let key = "11".repeat(32);
    assert_rejected(
        &mut m,
        vec![
            (
                json!({ "op": "createSignUpInvite", "args": { "invite_key": key,
                        "invite": invite("alice"), "actor": OPERATOR } }),
                "a sign-up invite names who issued it",
            ),
            (
                json!({ "op": "createSignUpInvite", "args": { "invite_key": "zz",
                        "invite": invite(OPERATOR), "actor": OPERATOR } }),
                "an invite key is 32 bytes, hex",
            ),
            (
                json!({ "op": "revokeSignUpInvite", "args": { "invite_key": key, "actor": OPERATOR } }),
                "no such sign-up invite",
            ),
        ],
    );
}

/// The fleet's refusals keep their wording and code.
#[test]
fn fleet_refusals_keep_their_wording_and_code() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    assert_rejected(
        &mut m,
        vec![
            (
                json!({ "op": "removeNode", "args": { "id": 99 } }),
                "no such node",
            ),
            (
                json!({ "op": "setOrgQuotas", "args": { "payer": "", "quotas": {} } }),
                "a payer is named, in at most 128 bytes",
            ),
            (
                json!({ "op": "requireSessionProofs" }),
                "session proofs are required already",
            ),
        ],
    );
}

/// The approval area's refusals keep their wording and code.
#[test]
fn approval_refusals_keep_their_wording_and_code() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    assert_rejected(
        &mut m,
        vec![
            (
                json!({ "op": "setOperatorRelease", "args": { "version": "2.0.0", "approved": true } }),
                "this cluster's releases are approved by each app's owner",
            ),
            (
                json!({ "op": "setReleaseDeadline", "args": { "version": "soon", "after": null } }),
                "a deadline names a semver release of at most 64 bytes",
            ),
            (
                json!({ "op": "setEgress", "args": { "org": "org", "app": null, "egress": true,
                        "actor": "bob" } }),
                "only the organization's owner or an admin turns its egress off or on",
            ),
        ],
    );
}

/// The package area's refusals keep their wording and code.
#[test]
fn package_refusals_keep_their_wording_and_code() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let proof = json!({ "publicKey": "k", "signature": "s" });
    assert_rejected(
        &mut m,
        vec![
            (
                json!({ "op": "putBundle", "args": { "hash": "h", "size": 1, "actor": "nobody", "at": 0 } }),
                "unknown account",
            ),
            (
                json!({ "op": "uninstallPackage", "args": { "package": "nope", "version": null,
                        "actor": "alice" } }),
                "no such package",
            ),
            (
                json!({ "op": "bindPublisher", "args": { "signer_id": "s".repeat(129), "org": "org",
                        "cluster": "", "proof": proof, "actor": "alice" } }),
                "a signer id or cluster name is at most 128 bytes",
            ),
            (
                json!({ "op": "bindPublisher", "args": { "signer_id": "s", "org": "org",
                        "cluster": "elsewhere", "proof": proof, "actor": "alice" } }),
                "the binding names another cluster",
            ),
        ],
    );
}

/// The deployment area's refusals keep their wording and code.
#[test]
fn deployment_refusals_keep_their_wording_and_code() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    assert_rejected(
        &mut m,
        vec![
            (
                json!({ "op": "grantDeployer", "args": { "deployer": { "account": "nobody" },
                        "until": null, "at": 1, "actor": OPERATOR } }),
                "no such account or organization",
            ),
            (
                json!({ "op": "revokeDeployer", "args": { "deployer": { "account": "alice" },
                        "at": 1, "actor": OPERATOR } }),
                "no such deployer grant",
            ),
            (
                json!({ "op": "setClusterOwner", "args": { "owner": { "account": "alice" } } }),
                "this cluster's operator grants its deployers; it has no owner to name",
            ),
            (
                json!({ "op": "withdrawApp", "args": { "deployment": "nope", "app": "a",
                        "actor": "alice" } }),
                "no such deployment",
            ),
        ],
    );
}

/// The account area's refusals keep their wording and code.
#[test]
fn account_refusals_keep_their_wording_and_code() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    let passkey = m.state.accounts.get("alice").unwrap().passkeys[0]
        .id
        .clone();
    assert_rejected(
        &mut m,
        vec![
            (
                json!({ "op": "removePasskey", "args": { "account": "alice", "credential_id": passkey,
                        "now": 1 } }),
                "cannot remove the last passkey",
            ),
            (
                json!({ "op": "setPasskeyLabel", "args": { "account": "alice", "credential": passkey,
                        "label": "l".repeat(65) } }),
                "a passkey label is at most 64 characters",
            ),
            (
                json!({ "op": "revokeApiKey", "args": { "key_id": "nope", "actor": "alice" } }),
                "no such key",
            ),
            (
                json!({ "op": "setSignCount", "args": { "credential_id": "nope", "count": 1,
                        "assertion": null } }),
                "unknown credential",
            ),
        ],
    );
}

/// The recovery area's refusals keep their wording and code.
#[test]
fn recovery_refusals_keep_their_wording_and_code() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    assert_rejected(
        &mut m,
        vec![
            (
                json!({ "op": "setAccountRecoveryKey", "args": { "account": "nobody",
                        "recovery_key": "k", "consent": null } }),
                "unknown account",
            ),
            (
                json!({ "op": "removeAccountRecoveryKey", "args": { "account": "alice", "consent": null } }),
                "no recovery code is set",
            ),
            (
                json!({ "op": "startRecovery", "args": { "org": "org", "account": "alice",
                        "nonce": "n", "signature": "s", "at": 1 } }),
                "that account owns the organization already",
            ),
        ],
    );
}

/// The update area's refusals keep their wording and code.
#[test]
fn update_refusals_keep_their_wording_and_code() {
    let (mut m, _alice, _bob, _carol) = proven_cluster();
    assert_rejected(
        &mut m,
        vec![
            (
                json!({ "op": "setUpgradePolicy", "args": { "org": "nope", "app": null,
                        "policy": null, "actor": "alice" } }),
                "no such organization",
            ),
            (
                json!({ "op": "setUpgradePolicy", "args": { "org": "org", "app": "nope",
                        "policy": null, "actor": "alice" } }),
                "no such app in that organization",
            ),
            (
                json!({ "op": "undoUpgrade", "args": { "app_id": "nope", "apps": {},
                        "actor": "alice", "at": 1 } }),
                "no such app",
            ),
        ],
    );
}
