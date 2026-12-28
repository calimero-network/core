//! Upgrade runs, aliases, and the version and approval reports.

use super::*;
use crate::common::{finished_run, run_apps};

/// Org upgrade runs (with cascade), their status and retry, and each app's
/// last upgrade; and aliases.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn org_upgrades_run_report_and_retry_and_aliases_name_apps() {
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = true).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[4; 32]);
    let kv = kv_wasm();
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .packages()
        .upload(mpk("com.test.kv", "0.1.0", &kv, &publisher), None)
        .await
        .unwrap();
    let team = |name: &str, parent: Option<&str>| {
        let alice = &alice;
        let org = org.clone();
        let (name, parent) = (name.to_owned(), parent.map(str::to_owned));
        async move {
            alice
                .orgs()
                .team_create(&org, &name, TeamJoin::Invite, parent.as_deref())
                .await
                .map(wire)
                .unwrap()["teamId"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let eng = team("eng", None).await;
    let web = team("web", Some(&eng)).await;
    let ops = team("ops", None).await;
    let mut apps = BTreeMap::new();
    for (name, t) in [("top", &eng), ("below", &web), ("elsewhere", &ops)] {
        let app = alice
            .apps().create(typed(json!({ "name": name, "package": "com.test.kv", "org": org, "grants": [{ "kind": "team", "team": t }] })))
            .await.map(wire)
            .unwrap()["appId"]
            .as_str()
            .unwrap()
            .to_owned();
        let _prev = apps.insert(name, app);
    }
    let _ = alice
        .packages()
        .upload(
            mpk("com.test.kv", "0.2.0", &variant(&kv, "v2"), &publisher),
            None,
        )
        .await
        .map(wire)
        .unwrap();

    // Eng and the teams below it, not ops.
    let run = alice
        .orgs().upgrade(&org, typed(json!({ "package": "com.test.kv", "version": "0.2.0", "team": eng, "cascade": true })), Some(&mut pk))
        .await.map(wire)
        .unwrap();
    let run_id = run["runId"].as_str().unwrap().to_owned();
    assert_eq!(run["items"].as_array().unwrap().len(), 2, "{run}");
    let done = finished_run(&alice, &org, &run_id).await;
    assert_eq!(run_apps(&done, "done").len(), 2, "{done}");
    assert!(run_apps(&done, "failed").is_empty(), "{done}");
    for name in ["top", "below"] {
        let a = alice.apps().get(&apps[name]).await.map(wire).unwrap();
        assert_eq!(a["lastUpgrade"]["ok"], json!(true), "{name}: {a}");
        assert_eq!(a["lastUpgrade"]["run"], json!(run_id));
    }
    let untouched = alice
        .apps()
        .get(&apps["elsewhere"])
        .await
        .map(wire)
        .unwrap();
    assert!(untouched.get("lastUpgrade").is_none(), "{untouched}");
    // Still serving after the run.
    let _ = alice
        .apps()
        .call(
            &apps["below"],
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();

    // A failed upgrade is recorded with its reason, and a retry runs it again: a
    // component's upgrade that names a migration is refused.
    let _ = alice
        // A bundle of its own: an app's package is the first release naming its bundle.
        .packages().upload(mpk(
            "com.test.checked",
            "1.0.0",
            &variant(&kv, "checked-v1"),
            &publisher,
        ), None)
        .await.map(wire)
        .unwrap();
    let checked = alice
        .apps()
        .create(typed(
            json!({ "name": "checked", "package": "com.test.checked", "org": org }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    for k in ["x", "y"] {
        let _ = alice
            .apps()
            .call(
                &checked,
                "set",
                Some(json!({ "key": k, "value": k })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
    }
    let _ = alice
        .packages()
        .upload(
            mpk(
                "com.test.checked",
                "2.0.0",
                &variant(&kv, "checked-v2"),
                &publisher,
            ),
            None,
        )
        .await
        .map(wire)
        .unwrap();
    let run = alice
        .orgs().upgrade(&org, typed(json!({ "package": "com.test.checked", "version": "2.0.0", "migrate": "migrate_v1" })), Some(&mut pk))
        .await.map(wire)
        .unwrap();
    let failed = finished_run(&alice, &org, run["runId"].as_str().unwrap()).await;
    assert!(
        run_apps(&failed, "failed").contains(&json!(checked)),
        "{failed}"
    );
    let a = alice.apps().get(&checked).await.map(wire).unwrap();
    assert_eq!(a["lastUpgrade"]["ok"], json!(false), "{a}");
    assert_ne!(a["lastUpgrade"]["error"], Value::Null, "{a}");
    let retry = alice
        .orgs()
        .upgrade_retry(&org, run["runId"].as_str().unwrap(), Some(&mut pk), None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(retry["items"][0]["app"], json!(checked), "{retry}");
    assert_eq!(retry["items"].as_array().unwrap().len(), 1, "{retry}");
    let again = finished_run(&alice, &org, retry["runId"].as_str().unwrap()).await;
    // A run keeps no migration name, so its retry is the code-only upgrade, which a
    // component takes.
    assert_eq!(run_apps(&again, "done"), [json!(checked)], "{again}");

    // Aliases: this account's names for apps.
    let _ = alice
        .auth()
        .alias_set("main", &apps["top"])
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        alice.auth().alias_get("main").await.map(wire).unwrap()["appId"],
        json!(apps["top"])
    );
    let aliases = alice.auth().alias_list(None, None).await.map(wire).unwrap();
    let main = aliases["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["alias"] == "main")
        .unwrap();
    assert_eq!(main["appId"], json!(apps["top"]));
    // An alias is a path segment a client may build a URL from unescaped: one that
    // starts with `.` (`.main`, `../x`) would read as a relative path, so it is refused.
    for alias in [".main", "../x", "a/b", "my app"] {
        let e = alice
            .auth()
            .alias_set(alias, &apps["top"])
            .await
            .expect_err(alias)
            .to_string();
        assert!(
            e.starts_with("400") && e.contains("REJECTED"),
            "{alias:?}: {e}"
        );
    }
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    assert!(
        bob.auth().alias_get("main").await.is_err(),
        "aliases are per account"
    );
    assert!(
        bob.auth().alias_set("x", &apps["top"]).await.is_err(),
        "an app bob cannot reach"
    );
    let _ = alice.auth().alias_delete("main").await.unwrap();
    assert!(alice.auth().alias_get("main").await.is_err());
}

/// The report that holds `app` for its owner: its organization's
/// (`orgs/{org}/apps`; an instance made without naming one is in its owner's
/// only organization, or one made with it), else the account's own (`auth/apps`).
async fn own_report(cl: &Client, app: &str) -> String {
    format!("orgs/{}/apps", org_of(cl, app).await)
}

/// What runs where, as the operator and an organization's members read it:
/// each app's package release (to the operator only for a release it can see,
/// else its bundle digest alone), its last upgrade with the kind of actor (an
/// account id or name never reaches the operator), the releases that may hold
/// its data and, per replica, whether that node's release is one of them. A
/// member reads its organization's apps with the upgrader's account; a
/// non-member reads nothing; an account reads its own apps with the releases
/// it has not approved yet and the newer releases it could upgrade to.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn app_versions_and_release_approvals_are_reported_without_names() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it gives its nodes releases by id and counts
    // the replicas on them.
    let c = Cluster::start_dense_with(3, |cfg| {
        // The operator rolled node 3 onto a new release.
        cfg.tee_release = Some(if cfg.node_id == 3 { "2.0.0" } else { "1.0.0" }.into());
    })
    .await;
    let (alice, mut apk) = signed_up(&c, 0, "alice-the-owner").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob-the-member").await;
    let (carol, _cpk) = signed_up(&c, 1, "carol-the-outsider").await;
    let alice_id = account_id(&alice).await;
    let bob_id = account_id(&bob).await;
    let org = alice
        .orgs()
        .create("Acme Secret Org", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Member, Some(&mut apk))
        .await
        .unwrap();
    let kv = kv_wasm();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let _ = alice
        .packages()
        .upload(mpk("com.test.track", "1.0.0", &kv, &publisher), None)
        .await
        .unwrap();
    let _ = alice
        .packages()
        .upload(
            mpk("com.test.track", "1.1.0", &variant(&kv, "next"), &publisher),
            None,
        )
        .await
        .unwrap();
    let created = alice
        .apps().create(typed(json!({ "name": "tracked-secret-name", "package": "com.test.track", "version": "1.0.0", "org": org, "grants": [{ "kind": "org" }] })))
        .await.map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    let _ = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.1.0" })), Some(&mut apk))
        .await
        .unwrap();

    // The operator: ids, digests and kinds, never a name or an account.
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let a = reported_app(&ops, "ops/apps", &app).await;
    assert_eq!(a["scope"], json!({ "kind": "org", "org": org }), "{a}");
    assert_eq!(
        a["package"],
        Value::Null,
        "a release the operator did not install stays unnamed: {a}"
    );
    assert_eq!(a["publisher"], Value::Null, "{a}");
    assert!(a["bundle"].as_str().is_some_and(|b| b.len() == 64), "{a}");
    assert_eq!(a["upgradesHeldBy"], json!("owner"), "{a}");
    assert_eq!(a["lastUpgrade"]["actorKind"], json!("owner"), "{a}");
    assert_eq!(a["lastUpgrade"]["ok"], json!(true), "{a}");
    assert_eq!(a["lastUpgrade"]["to"]["bundle"], a["bundle"], "{a}");
    assert!(a["lastUpgrade"].get("actor").is_none(), "{a}");
    assert_eq!(a["approvedReleases"], json!(["1.0.0"]), "{a}");
    let replicas = a["replicas"].as_array().unwrap();
    assert_eq!(replicas.len(), 2, "{a}");
    for r in replicas {
        assert_eq!(r["release"], json!("1.0.0"), "{a}");
        assert_eq!(r["approved"], json!(true), "{a}");
    }
    let report = ops.ops().apps(None, None).await.map(wire).unwrap();
    assert_eq!(
        report["governance"]["appUpgrades"],
        json!("owner"),
        "{report}"
    );
    let orgs = ops.ops().orgs(None, None).await.map(wire).unwrap();
    let o = orgs["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["org"] == json!(org))
        .unwrap_or_else(|| panic!("{org} in {orgs}"));
    assert_eq!(o["approvedReleases"], json!(["1.0.0"]), "{orgs}");
    for secret in [
        alice_id.as_str(),
        bob_id.as_str(),
        "alice-the-owner",
        "tracked-secret-name",
        "Acme Secret Org",
        "com.test.track",
    ] {
        assert!(
            !report.to_string().contains(secret) && !orgs.to_string().contains(secret),
            "{secret} reached the operator"
        );
    }
    // The placement read keeps its shape.
    let p = ops.ops().placement().await.map(wire).unwrap();
    assert!(p["apps"][0].get("replicas").is_some(), "{p}");
    assert!(p["nodes"][0].get("release").is_some(), "{p}");

    // A member: the package, who upgraded it, and the release not approved yet.
    let route = format!("orgs/{org}/apps");
    let m = bob.orgs().apps(&org, None, None).await.map(wire).unwrap();
    assert_eq!(m["scope"], json!({ "kind": "org", "org": org }), "{m}");
    assert_eq!(m["approvedReleases"], json!(["1.0.0"]), "{m}");
    assert_eq!(m["governance"]["releases"], json!("owner"), "{m}");
    let cluster: Vec<(String, bool)> = m["clusterReleases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["release"].as_str().unwrap().to_owned(),
                r["approved"].as_bool().unwrap(),
            )
        })
        .collect();
    assert!(cluster.contains(&("2.0.0".into(), false)), "{m}");
    assert!(cluster.contains(&("1.0.0".into(), true)), "{m}");
    let a = reported_app(&bob, &route, &app).await;
    assert_eq!(a["name"], json!("tracked-secret-name"), "{a}");
    assert_eq!(a["package"]["package"], json!("com.test.track"), "{a}");
    assert_eq!(a["package"]["version"], json!("1.1.0"), "{a}");
    assert!(
        a["publisher"]["signer"]
            .as_str()
            .is_some_and(|k| k.starts_with("did:key:")),
        "{a}"
    );
    assert_eq!(a["lastUpgrade"]["from"]["version"], json!("1.0.0"), "{a}");
    assert_eq!(a["lastUpgrade"]["to"]["version"], json!("1.1.0"), "{a}");
    assert_eq!(a["lastUpgrade"]["actorKind"], json!("owner"), "{a}");
    assert_eq!(a["lastUpgrade"]["actor"], json!(alice_id), "{a}");
    // Someone outside the organization reads nothing of it.
    let e = carol.orgs().apps(&org, None, None).await.unwrap_err();
    assert!(e.to_string().starts_with("404"), "{e}");
    let e = ops.orgs().apps(&org, None, None).await.unwrap_err();
    assert!(
        e.to_string().starts_with("401") || e.to_string().starts_with("404"),
        "{e}"
    );

    // The owner approves 2.0.0: both views show it.
    let _ = alice
        .orgs()
        .release_approval(&org, "2.0.0", None, Some(&mut apk))
        .await
        .map(wire)
        .unwrap();
    let m = bob.orgs().apps(&org, None, None).await.map(wire).unwrap();
    assert_eq!(m["approvedReleases"], json!(["1.0.0", "2.0.0"]), "{m}");
    let orgs = ops.ops().orgs(None, None).await.map(wire).unwrap();
    assert!(
        orgs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["org"] == json!(org) && o["approvedReleases"] == json!(["1.0.0", "2.0.0"])),
        "{orgs}"
    );

    // An account's own app (in an organization of its own, made with it): its
    // approvals, the releases it has not approved, and the newer release it could
    // upgrade to.
    let mine = alice
        .apps()
        .create(typed(json!({
            "name": "mine", "package": "com.test.track", "version": "1.0.0",
            "newOrg": { "name": "Mine" },
        })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let own = alice
        .auth()
        .account_apps(None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(own["scope"], json!({ "kind": "account" }), "{own}");
    // In two organizations, the account has no one set of its own: each app's is in
    // its entry.
    assert_eq!(own["approvedReleases"], Value::Null, "{own}");
    let entry = own["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["app"] == json!(mine))
        .cloned()
        .unwrap();
    assert_eq!(entry["approvedReleases"], json!(["1.0.0"]), "{entry}");
    let m = alice
        .orgs()
        .apps(&org_of(&alice, &mine).await, None, None)
        .await
        .map(wire)
        .unwrap();
    assert!(
        m["clusterReleases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["release"] == json!("2.0.0") && r["approved"] == json!(false)),
        "{m}"
    );
    let a = reported_app(&alice, &own_report(&alice, &mine).await, &mine).await;
    assert_eq!(a["package"]["version"], json!("1.0.0"), "{a}");
    assert_eq!(a["availableVersions"], json!(["1.1.0"]), "{a}");
    assert_eq!(a["lastUpgrade"], Value::Null, "{a}");
    // The account's own apps are those it owns in any organization.
    assert!(
        own.to_string().contains(&app),
        "an app the account owns in an organization is its own: {own}"
    );
    // Another account sees none of alice's.
    let theirs = carol
        .auth()
        .account_apps(None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(theirs["items"], json!([]), "{theirs}");
    // The page size is bounded.
    let e = alice
        .auth()
        .account_apps(None, Some(100_000))
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("400"), "{e}");
}

/// Where the operator upgrades apps, the reports name the release it
/// installed and the actor kind `operator`, to the operator and to the owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_operator_upgrade_is_reported_as_the_operators() {
    use calimero_node::system::{Authority, Governance};
    let c = Cluster::start_with(3, |cfg| {
        cfg.governance = Governance {
            app_upgrades: Authority::Operator,
            ..Governance::default()
        };
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let kv = kv_wasm();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[8; 32]);
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let _ = ops
        .ops()
        .package_upload(mpk("com.test.opsup", "1.0.0", &kv, &publisher))
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "package": "com.test.opsup" })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = ops
        .ops()
        .package_upload(mpk(
            "com.test.opsup",
            "1.1.0",
            &variant(&kv, "next"),
            &publisher,
        ))
        .await
        .unwrap();
    let _ = harness::ops_signed(
        &ops,
        &format!("ops/apps/{app}/upgrade"),
        json!({ "version": "1.1.0" }),
    )
    .await
    .unwrap();

    let a = reported_app(&ops, "ops/apps", &app).await;
    let home = org_of(&alice, &app).await;
    assert_eq!(a["scope"], json!({ "kind": "org", "org": home }), "{a}");
    assert_eq!(a["upgradesHeldBy"], json!("operator"), "{a}");
    assert_eq!(
        a["package"],
        json!({ "package": "com.test.opsup", "version": "1.1.0" }),
        "a release the operator installed is named: {a}"
    );
    assert!(
        a["publisher"]["signer"]
            .as_str()
            .is_some_and(|k| k.starts_with("did:key:")),
        "{a}"
    );
    assert_eq!(a["lastUpgrade"]["actorKind"], json!("operator"), "{a}");
    assert_eq!(a["lastUpgrade"]["from"]["version"], json!("1.0.0"), "{a}");

    let a = reported_app(&alice, &own_report(&alice, &app).await, &app).await;
    assert_eq!(a["lastUpgrade"]["actorKind"], json!("operator"), "{a}");
    assert_eq!(a["lastUpgrade"]["actor"], json!("operator"), "{a}");
    assert_eq!(a["availableVersions"], json!([]), "{a}");
    let own = alice
        .auth()
        .account_apps(None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(own["governance"]["appUpgrades"], json!("operator"), "{own}");
}

/// A release that changes only the frontend (the same WASM) is a release of
/// its own: an instance runs the release it was created at or upgraded to,
/// the reports name that release and the newer ones (same WASM included),
/// and moving to one is an upgrade like any other: approved with a passkey
/// by whoever holds the app's upgrades, one app at a time or in an org run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_frontend_only_release_is_an_upgrade_of_its_own() {
    let c = Cluster::start(3).await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let bob_id = account_id(&bob).await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Member, Some(&mut apk))
        .await
        .unwrap();
    // One WASM, three releases whose frontends differ.
    let wasm = variant(&kv_wasm(), "fe");
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        let page = format!("<p>{version}");
        let _ = alice
            .packages()
            .upload(
                mpk_full(
                    "com.test.fe",
                    version,
                    &wasm,
                    &publisher,
                    &[],
                    &[("frontend/index.html", page.as_bytes())],
                    None,
                ),
                None,
            )
            .await
            .unwrap();
    }

    // Created at 1.1.0: it runs 1.1.0, not the first release shipping its WASM.
    let mine = alice
        .apps()
        .create(typed(
            json!({ "name": "mine", "package": "com.test.fe", "version": "1.1.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let a = reported_app(&alice, &own_report(&alice, &mine).await, &mine).await;
    assert_eq!(a["package"]["version"], json!("1.1.0"), "{a}");
    assert_eq!(a["availableVersions"], json!(["1.2.0"]), "{a}");
    let record = alice.apps().get(&mine).await.map(wire).unwrap();
    assert_eq!(
        record["release"],
        json!({ "package": "com.test.fe", "version": "1.1.0" }),
        "{record}"
    );

    // Moving to 1.2.0 (same WASM) needs the owner's passkey, as any upgrade.
    let e = alice
        .apps()
        .upgrade(&mine, typed(json!({ "version": "1.2.0" })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let _ = alice
        .apps()
        .upgrade(&mine, typed(json!({ "version": "1.2.0" })), Some(&mut apk))
        .await
        .unwrap();
    let a = reported_app(&alice, &own_report(&alice, &mine).await, &mine).await;
    assert_eq!(a["package"]["version"], json!("1.2.0"), "{a}");
    assert_eq!(a["availableVersions"], json!([]), "{a}");
    assert_eq!(a["lastUpgrade"]["ok"], json!(true), "{a}");
    assert_eq!(a["lastUpgrade"]["from"]["version"], json!("1.1.0"), "{a}");
    assert_eq!(a["lastUpgrade"]["to"]["version"], json!("1.2.0"), "{a}");
    assert_eq!(
        a["lastUpgrade"]["from"]["bundle"], a["lastUpgrade"]["to"]["bundle"],
        "{a}"
    );
    // Still serving.
    let _ = alice
        .apps()
        .call(
            &mine,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();

    // An org app: a member without MANAGE_PACKAGE may not move it, even
    // to a release with the same WASM; the owner's org run does.
    let shared = alice
        .apps().create(typed(json!({ "name": "shared", "package": "com.test.fe", "version": "1.0.0", "org": org, "grants": [{ "kind": "org" }] })))
        .await.map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let route = format!("orgs/{org}/apps");
    let a = reported_app(&bob, &route, &shared).await;
    assert_eq!(a["package"]["version"], json!("1.0.0"), "{a}");
    let e = bob
        .apps()
        .upgrade(&shared, typed(json!({ "version": "1.1.0" })), None)
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "{e}");
    let run = alice
        .orgs()
        .upgrade(
            &org,
            typed(json!({ "package": "com.test.fe", "version": "1.1.0" })),
            Some(&mut apk),
        )
        .await
        .map(wire)
        .unwrap();
    let run_id = run["runId"].as_str().unwrap().to_owned();
    let done = finished_run(&alice, &org, &run_id).await;
    assert_eq!(run_apps(&done, "done"), [json!(shared)], "{done}");
    let a = reported_app(&bob, &route, &shared).await;
    assert_eq!(a["package"]["version"], json!("1.1.0"), "{a}");
    assert_eq!(a["lastUpgrade"]["run"], json!(run_id), "{a}");
    assert_eq!(a["lastUpgrade"]["from"]["version"], json!("1.0.0"), "{a}");
    assert_eq!(a["lastUpgrade"]["to"]["version"], json!("1.1.0"), "{a}");
}

/// `GET /apps` names the release an instance's record names, not the first
/// package or version recorded as shipping its WASM.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_instance_list_names_the_release_each_instance_runs() {
    let c = Cluster::start(3).await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let wasm = variant(&kv_wasm(), "list-release");
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    for (package, version) in [
        ("com.test.a", "1.0.0"),
        ("com.test.b", "1.0.0"),
        ("com.test.p", "1.0.0"),
        ("com.test.p", "2.0.0"),
    ] {
        let _ = alice
            .packages()
            .upload(
                mpk_full(package, version, &wasm, &publisher, &[], &[], None),
                None,
            )
            .await
            .unwrap();
    }
    let mut ids = Vec::new();
    for (package, version) in [("com.test.b", "1.0.0"), ("com.test.p", "1.0.0")] {
        ids.push(
            alice
                .apps()
                .create(typed(
                    json!({ "name": package, "package": package, "version": version }),
                ))
                .await
                .map(wire)
                .unwrap()["appId"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let (from_b, on_p1) = (ids[0].clone(), ids[1].clone());
    let _ = alice
        .packages()
        .version_uninstall("com.test.p", "1.0.0")
        .await
        .unwrap();

    let listed = alice
        .apps()
        .list(None, None, None, None)
        .await
        .map(wire)
        .unwrap();
    let row = |id: &str| {
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["appId"] == json!(id))
            .unwrap_or_else(|| panic!("{id} not listed: {listed}"))
            .clone()
    };
    assert_eq!(row(&from_b)["package"], json!("com.test.b"), "{listed}");
    assert_eq!(row(&on_p1)["package"], json!("com.test.p"), "{listed}");
    assert_eq!(row(&on_p1)["version"], json!("1.0.0"), "{listed}");
    let by_package = alice
        .apps()
        .list(Some("com.test.b"), None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        by_package["items"].as_array().unwrap().len(),
        1,
        "{by_package}"
    );
}
