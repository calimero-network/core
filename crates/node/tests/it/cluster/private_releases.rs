//! Private releases: used only in the organizations they serve, and never named
//! or used by an actor who may not use them.

use super::*;

/// A session bound to a package's frontend origin, opened by an account that
/// cannot see that package, must not see or use it either.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_bound_session_does_not_open_a_package_its_account_cannot_see() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.apps_domain = Some("localhost".into());
        cfg.allow_unsigned_bundles = false;
    })
    .await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, bob_pk) = signed_up(&c, 1, "bob").await;
    let _o = alice.orgs().create("Acme", None, None).await.unwrap();
    let _o = bob.orgs().create("Bobco", None, None).await.unwrap();
    // Alice's package has no frontend.
    let _ = alice
        .packages()
        .upload(
            mpk(
                "com.acme.secret",
                "1.0.0",
                &variant(&kv_wasm(), "s"),
                &publisher,
            ),
            None,
        )
        .await
        .unwrap();
    let alices_app = alice
        .apps()
        .create(typed(
            json!({ "name": "a", "package": "com.acme.secret", "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let not_visible = |what: &str, e: Error| {
        assert!(
            matches!(
                e,
                Error::Api {
                    status: 403 | 404,
                    ..
                }
            ),
            "{what}: {e}"
        );
    };
    let p = bob.packages();
    not_visible("control get", p.get("com.acme.secret").await.unwrap_err());
    not_visible(
        "control pipelines",
        p.pipelines("com.acme.secret", "1.0.0").await.unwrap_err(),
    );
    not_visible(
        "control capabilities",
        p.capabilities("com.acme.secret", "1.0.0", None)
            .await
            .unwrap_err(),
    );
    not_visible(
        "alice's app",
        bob.apps().get(&alices_app).await.unwrap_err(),
    );

    // Bob signs in with his own passkey, claiming the package's frontend origin.
    let site = on_frontend(&c, 1, &bob_pk, "com.acme.secret").await;

    // Every exposure is reported, not just the first.
    let mut leaks = Vec::new();
    let p = site.packages();
    let got = p.get("com.acme.secret").await.map(wire);
    let pipes = p.pipelines("com.acme.secret", "1.0.0").await.map(wire);
    let caps = p
        .capabilities("com.acme.secret", "1.0.0", None)
        .await
        .map(wire);
    for (what, r) in [("get", got), ("pipelines", pipes), ("capabilities", caps)] {
        match r {
            Ok(v) => leaks.push(format!("bound {what} answered 200: {v}")),
            Err(e) => not_visible(what, e),
        }
    }
    let made = site
        .apps()
        .create(typed(
            json!({ "name": "b", "package": "com.acme.secret", "version": "1.0.0" }),
        ))
        .await
        .map(wire);
    match made {
        Ok(app) => {
            let abi = site
                .apps()
                .abi(app["appId"].as_str().unwrap())
                .await
                .map(wire);
            leaks.push(format!("bound create made {app}; its ABI read: {abi:?}"));
        }
        // As for a release the cluster lacks.
        Err(Error::Api { status: 400, .. }) => {}
        Err(e) => not_visible("bound create", e),
    }
    not_visible(
        "bound read of alice's app",
        site.apps().get(&alices_app).await.unwrap_err(),
    );
    assert!(leaks.is_empty(), "{}", leaks.join("\n"));
}

/// A client of node `i` signed in with `key` on `package`'s frontend origin: a
/// session bound to that package.
async fn on_frontend(
    c: &Cluster,
    i: usize,
    key: &SoftAuthenticator,
    package: &str,
) -> calimero_client::Client {
    let label = calimero_node::app_host::label(package);
    let port = url::Url::parse(&c.urls[i]).unwrap().port().unwrap();
    let origin = format!("http://{label}.localhost:{port}");
    let site = c.client(i);
    let mut key = SoftAuthenticator::with_key(key, "localhost", &origin);
    let _s = site.sign_in(&mut key).await.unwrap();
    let me = site.auth().me().await.map(wire).unwrap();
    assert_eq!(me["app"], json!(package), "{me}");
    site
}

/// A private release is used only in the organizations it was installed for: Alice, in
/// Acme and Bobco, installs for Bobco (naming it, as she is in two), and Carol, who shares
/// only Acme with her, does not see it; an installer removed from Bobco loses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_private_release_is_used_only_in_the_organizations_it_was_installed_for() {
    let c = Cluster::start(3).await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[8; 32]);
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let acme = new_org(&alice, "Acme").await;
    let bobco = new_org(&bob, "Bobco").await;
    join((&alice, &mut a), &carol, &acme, "member").await;
    join((&bob, &mut b), &alice, &bobco, "member").await;
    let tool = || {
        mpk(
            "com.bob.tool",
            "1.0.0",
            &variant(&kv_wasm(), "tool"),
            &publisher,
        )
    };

    let e = alice.packages().upload(tool(), None).await.unwrap_err();
    assert_eq!(e.code(), Some("ORG_REQUIRED"), "{e}");
    let e = carol
        .packages()
        .upload(tool(), Some(&bobco))
        .await
        .unwrap_err();
    assert!(
        e.to_string().starts_with("404"),
        "not her organization: {e}"
    );
    let _ok = alice.packages().upload(tool(), Some(&bobco)).await.unwrap();
    let tool_listed = BTreeMap::from([("com.bob.tool".to_owned(), vec!["1.0.0".to_owned()])]);
    assert_eq!(listed(&alice).await, tool_listed);
    assert_eq!(listed(&bob).await, tool_listed, "a member of Bobco");
    assert_eq!(listed(&carol).await, BTreeMap::new(), "Acme is not Bobco");
    let e = carol
        .apps()
        .create(typed(
            json!({ "name": "t", "package": "com.bob.tool", "version": "1.0.0" }),
        ))
        .await
        .unwrap_err();
    // As for a release the cluster lacks: this cluster has no registry to install it from.
    assert_eq!(e.code(), Some("NO_REGISTRY"), "{e}");

    let alice_id = account_id(&alice).await;
    let _ok = bob
        .orgs()
        .remove_member(&bobco, &alice_id, Some(&mut b))
        .await
        .unwrap();
    assert_eq!(listed(&alice).await, BTreeMap::new(), "removed from Bobco");
    assert_eq!(listed(&bob).await, tool_listed);
    // Its WASM's hash is no way back in for its first installer.
    let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(variant(
        &kv_wasm(),
        "tool",
    )));
    let by_hash = alice
        .apps()
        .create(typed(json!({ "name": "t", "bundle": hash })))
        .await
        .unwrap_err();
    let unknown = alice
        .apps()
        .create(typed(json!({ "name": "t", "bundle": "00".repeat(32) })))
        .await
        .unwrap_err();
    assert_eq!(by_hash.to_string(), unknown.to_string());
}

/// Reaching an instance reads it and the release it runs, never uses that release: Bob,
/// through an `anyone` grant, reads Alice's instance and its release's name, and neither
/// lists the package nor creates an instance of his own from it; a public release is his
/// to create from.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn reaching_an_instance_reads_its_release_but_does_not_use_it() {
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(3, |cfg| cfg.registry = Some(url.clone())).await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let _acme = new_org(&alice, "Acme").await;
    let _bobco = new_org(&bob, "Bobco").await;
    let _ok = alice
        .packages()
        .upload(
            mpk(
                "com.acme.secret",
                "1.0.0",
                &variant(&kv_wasm(), "s"),
                &publisher,
            ),
            None,
        )
        .await
        .unwrap();
    let open = alice
        .apps()
        .create(typed(json!({ "name": "open", "package": "com.acme.secret",
            "version": "1.0.0", "grants": [{ "kind": "anyone" }] })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let read = bob.apps().get(&open).await.map(wire).unwrap();
    assert_eq!(
        read["release"]["package"],
        json!("com.acme.secret"),
        "{read}"
    );
    let update = bob.apps().update(&open).await.map(wire).unwrap();
    assert_eq!(
        update["running"],
        json!({ "package": "com.acme.secret", "version": "1.0.0" })
    );
    assert_eq!(listed(&bob).await, BTreeMap::new());
    let e = bob.packages().get("com.acme.secret").await.unwrap_err();
    assert!(e.to_string().starts_with("404"), "{e}");
    let e = bob
        .apps()
        .create(typed(
            json!({ "name": "mine", "package": "com.acme.secret", "version": "1.0.0" }),
        ))
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("404"), "{e}");

    registry.publish(
        "com.test.kv",
        "1.0.0",
        mpk("com.test.kv", "1.0.0", &kv_wasm(), &publisher),
    );
    let _ok = alice
        .packages()
        .install("com.test.kv", "1.0.0", None)
        .await
        .unwrap();
    let _mine = bob
        .apps()
        .create(typed(
            json!({ "name": "mine", "package": "com.test.kv", "version": "1.0.0" }),
        ))
        .await
        .unwrap();
}

/// An app created by its WASM's hash names no release: when two releases ship that WASM,
/// one who only reaches it is told neither, never the private sibling it was recorded from.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn reaching_an_app_by_its_bundle_never_names_a_private_sibling() {
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(3, |cfg| cfg.registry = Some(url.clone())).await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[14; 32]);
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let _acme = new_org(&alice, "Acme").await;
    let wasm = variant(&kv_wasm(), "shared");
    let _ok = alice
        .packages()
        .upload(mpk("com.acme.secret", "1.0.0", &wasm, &publisher), None)
        .await
        .unwrap();
    registry.publish(
        "com.test.open",
        "1.0.0",
        mpk("com.test.open", "1.0.0", &wasm, &publisher),
    );
    let _ok = alice
        .packages()
        .install("com.test.open", "1.0.0", None)
        .await
        .unwrap();
    let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&wasm));
    let app = alice
        .apps()
        .create(typed(json!({ "name": "open", "bundle": hash,
            "grants": [{ "kind": "anyone" }] })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let read = bob.apps().get(&app).await.map(wire).unwrap();
    assert!(!read.to_string().contains("com.acme.secret"), "{read}");
    let update = bob.apps().update(&app).await.map(wire).unwrap();
    assert_eq!(update["running"], Value::Null, "{update}");
    assert!(!update.to_string().contains("com.acme.secret"), "{update}");
}

/// An account in no organization installing again a private release that already has
/// organizations would get nothing it may use: it is refused before anything is logged, as
/// the registry answers an account it does not serve, and the release records nothing new.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_install_its_installer_could_not_use_is_refused_and_records_nothing() {
    let c = Cluster::start(3).await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[15; 32]);
    let (dev, _d) = signed_up(&c, 0, "dev").await;
    let (carol, _c) = signed_up(&c, 1, "carol").await;
    let _acme = new_org(&carol, "Acme").await;
    let tool = || {
        mpk(
            "com.acme.tool",
            "1.0.0",
            &variant(&kv_wasm(), "acme-tool"),
            &publisher,
        )
    };
    let _ok = carol.packages().upload(tool(), None).await.unwrap();
    let installers = || {
        c.nodes[0].as_ref().unwrap().node.sys(|s| {
            let v = &s.packages.records["com.acme.tool"].versions["1.0.0"];
            (v.installed_by.clone(), v.installers.clone(), v.orgs.clone())
        })
    };
    let before = installers();

    let e = dev.packages().upload(tool(), None).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    assert!(
        e.to_string()
            .contains("the registry has no com.acme.tool@1.0.0 for this account"),
        "{e}"
    );
    assert_eq!(installers(), before, "nothing recorded");
    assert_eq!(listed(&dev).await, BTreeMap::new());
}

/// An account in no organization uploads a release for none: it is private to its
/// installer, who lists and runs it, and nobody else sees it; once a member installs it for
/// an organization, that organization's members use it, and the first installer, in none
/// of them, no longer does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_private_release_for_no_organization_is_its_installers_alone() {
    let c = Cluster::start(3).await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[12; 32]);
    let (dev, _d) = signed_up(&c, 0, "dev").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let acme = new_org(&carol, "Acme").await;
    let tool = || {
        mpk(
            "com.dev.tool",
            "1.0.0",
            &variant(&kv_wasm(), "dev-tool"),
            &publisher,
        )
    };
    let _ok = dev.packages().upload(tool(), None).await.unwrap();
    let tool_listed = BTreeMap::from([("com.dev.tool".to_owned(), vec!["1.0.0".to_owned()])]);
    assert_eq!(listed(&dev).await, tool_listed);
    assert_eq!(listed(&bob).await, BTreeMap::new());
    assert_eq!(listed(&carol).await, BTreeMap::new());
    let _mine = dev
        .apps()
        .create(typed(
            json!({ "name": "t", "package": "com.dev.tool", "version": "1.0.0" }),
        ))
        .await
        .unwrap();
    let e = bob.packages().get("com.dev.tool").await.unwrap_err();
    assert!(e.to_string().starts_with("404"), "{e}");

    let _ok = carol.packages().upload(tool(), Some(&acme)).await.unwrap();
    assert_eq!(listed(&carol).await, tool_listed);
    assert_eq!(
        listed(&dev).await,
        BTreeMap::new(),
        "the organization's rule now"
    );
}

/// A package's first installer uninstalls only the releases it may use: Bob installed the
/// public 1.0.0 first, and Alice's private 2.0.0 for Acme answers him as a missing version,
/// so he neither removes it nor learns it exists; uninstalling the whole package takes only
/// his.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_first_installer_uninstalls_only_the_releases_it_may_use() {
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(3, |cfg| cfg.registry = Some(url.clone())).await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let _acme = new_org(&alice, "Acme").await;
    let _bobco = new_org(&bob, "Bobco").await;
    let mixed = "com.acme.mixed";
    let release = |version: &str| mpk(mixed, version, &variant(&kv_wasm(), version), &publisher);
    registry.publish(mixed, "1.0.0", release("1.0.0"));
    let _ok = bob.packages().install(mixed, "1.0.0", None).await.unwrap();
    let _ok = alice
        .packages()
        .upload(release("2.0.0"), None)
        .await
        .unwrap();

    let p = bob.packages();
    let hidden = p.version_uninstall(mixed, "2.0.0").await.unwrap_err();
    let missing = p.version_uninstall(mixed, "9.9.9").await.unwrap_err();
    assert_eq!(hidden.to_string(), missing.to_string());
    let removed = p.uninstall(mixed).await.map(wire).unwrap();
    assert_eq!(removed["removed"], json!(["1.0.0"]), "{removed}");
    let listed_alice = listed(&alice).await;
    assert_eq!(
        listed_alice,
        BTreeMap::from([(mixed.to_owned(), vec!["2.0.0".to_owned()])])
    );
}

/// An uninstall of releases its actor may not use is refused before anything is logged: Bob,
/// in none of Acme's organizations, removing Acme's private release (or its whole package)
/// is answered as for a package that is not installed, and the system log does not grow.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_uninstall_of_a_release_its_actor_may_not_use_logs_nothing() {
    let c = Cluster::start(3).await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[16; 32]);
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let acme = new_org(&alice, "Acme").await;
    let _bobco = new_org(&bob, "Bobco").await;
    let tool = "com.acme.unlisted";
    let _ok = alice
        .packages()
        .upload(
            mpk(tool, "1.0.0", &variant(&kv_wasm(), "unlisted"), &publisher),
            Some(&acme),
        )
        .await
        .unwrap();
    let logged = |c: &Cluster| -> Vec<u64> {
        c.nodes
            .iter()
            .flatten()
            .map(|r| r.node.system.status().last_log.unwrap_or(0))
            .collect()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while logged(&c).windows(2).any(|w| w[0] != w[1]) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let before = logged(&c);

    let p = bob.packages();
    let version = p.version_uninstall(tool, "1.0.0").await.unwrap_err();
    let whole = p.uninstall(tool).await.unwrap_err();
    let missing = p.uninstall("com.acme.nowhere").await.unwrap_err();
    assert_eq!(version.to_string(), missing.to_string());
    assert_eq!(whole.to_string(), missing.to_string());
    assert_eq!(logged(&c), before, "nothing logged");
}

/// A stranger's session on a public release's frontend creates an instance of it: another
/// organization installed it, and the stranger needs no install of their own. (Where
/// deployments are granted, a non-deployer creates only from an offer: `OffersOnly`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_strangers_frontend_session_creates_from_a_public_release_another_org_installed() {
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(3, |cfg| {
        cfg.apps_domain = Some("localhost".into());
        cfg.registry = Some(url.clone());
    })
    .await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[10; 32]);
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (_bob, bob_pk) = signed_up(&c, 1, "bob").await;
    let _acme = new_org(&alice, "Acme").await;
    registry.publish(
        "com.test.site",
        "1.0.0",
        mpk("com.test.site", "1.0.0", &kv_wasm(), &publisher),
    );
    let _ok = alice
        .packages()
        .install("com.test.site", "1.0.0", None)
        .await
        .unwrap();

    let site = on_frontend(&c, 1, &bob_pk, "com.test.site").await;
    let made = site
        .apps()
        .create(typed(
            json!({ "name": "b", "package": "com.test.site", "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    assert!(made["appId"].is_string(), "{made}");
}

/// An account in several organizations names one for an install only once the logged cluster
/// version brings `Feature::PrivateReleases`; below it the org is dropped anyway, so an
/// upload without `org` goes through and, once it is on, answers `ORG_REQUIRED`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_install_names_its_organization_only_once_private_releases_are_on() {
    let c = Cluster::start_with(3, |cfg| {
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.37"));
        }
    })
    .await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[8; 32]);
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let _acme = new_org(&alice, "Acme").await;
    let bobco = new_org(&bob, "Bobco").await;
    join((&bob, &mut b), &alice, &bobco, "member").await;
    let tool = |v: &str| mpk("com.bob.tool", v, &variant(&kv_wasm(), v), &publisher);

    let feature = calimero_node::system::cluster_version::Feature::PrivateReleases;
    let node = &c.nodes[0].as_ref().unwrap().node;
    assert!(!node.sys(|s| s.cluster_brings(feature)), "held below rc.38");
    let _ok = alice
        .packages()
        .upload(tool("1.0.0"), None)
        .await
        .unwrap_or_else(|e| panic!("below the feature: {e}"));

    calimero_node::testing::advertise_cluster_version(&c.urls[2], None);
    let deadline = tokio::time::Instant::now() + EVENTUALLY_DEADLINE;
    while !node.sys(|s| s.cluster_brings(feature)) {
        assert!(tokio::time::Instant::now() < deadline, "never raised");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let e = alice
        .packages()
        .upload(tool("2.0.0"), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("ORG_REQUIRED"), "{e}");
    let _ok = alice
        .packages()
        .upload(tool("2.0.0"), Some(&bobco))
        .await
        .unwrap();
}

/// `400 VERSION_REQUIRED` for a package named without a version says why
/// (<https://github.com/calimero-network/core/issues/5410>). A release recorded before
/// `Feature::PrivateReleases` is open to any session its package's frontend opened
/// (`SystemState::sees_release_from`), so for another account outside that frontend the
/// answer says it is installed and how to reach it (`details.reason` `notVisible`). A
/// release recorded private stays as a missing one: no release this account may use
/// (`notInstalled`), the same answer word for word, so nothing of it shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn version_required_says_whether_the_package_is_installed_but_not_visible() {
    let c = Cluster::start_with(3, |cfg| {
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.37"));
        }
    })
    .await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let _acme = new_org(&alice, "Acme").await;
    let _bobco = new_org(&bob, "Bobco").await;
    let dice = |p: &str, v: &str| mpk(p, v, &variant(&kv_wasm(), p), &publisher);
    let create = |package: &str| {
        bob.apps()
            .create(typed(json!({ "name": "x", "package": package })))
    };
    let refusal = |e: Error| match e {
        Error::Api {
            status,
            code,
            message,
            details,
        } => (status, code, message, details),
        other => panic!("not a refusal: {other}"),
    };

    // Below the feature: Alice's upload records no visibility.
    let feature = calimero_node::system::cluster_version::Feature::PrivateReleases;
    let node = &c.nodes[0].as_ref().unwrap().node;
    assert!(!node.sys(|s| s.cluster_brings(feature)), "held below rc.38");
    let _ = alice
        .packages()
        .upload(dice("com.example.dice", "1.0.0"), None)
        .await
        .unwrap();
    let (status, code, message, details) = refusal(create("com.example.dice").await.unwrap_err());
    assert_eq!(
        (status, code.as_str()),
        (400, "VERSION_REQUIRED"),
        "{message}"
    );
    assert_eq!(details, json!({ "reason": "notVisible" }), "{message}");
    assert!(
        message.contains("installed but not visible to this account")
            && message.contains("frontend")
            && message.contains("install it yourself"),
        "{message}"
    );

    // A package no one installed.
    let missing = refusal(create("com.never.installed").await.unwrap_err());
    assert_eq!((missing.0, missing.1.as_str()), (400, "VERSION_REQUIRED"));
    assert_eq!(
        missing.3,
        json!({ "reason": "notInstalled" }),
        "{}",
        missing.2
    );
    assert!(
        !missing.2.contains("is not installed"),
        "names no release it may not see: {}",
        missing.2
    );

    // Once releases are recorded private, Alice's next one is as missing to Bob.
    calimero_node::testing::advertise_cluster_version(&c.urls[2], None);
    let deadline = tokio::time::Instant::now() + EVENTUALLY_DEADLINE;
    while !node.sys(|s| s.cluster_brings(feature)) {
        assert!(tokio::time::Instant::now() < deadline, "never raised");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let _ = alice
        .packages()
        .upload(dice("com.acme.secret", "1.0.0"), None)
        .await
        .unwrap();
    let hidden = refusal(create("com.acme.secret").await.unwrap_err());
    let missing = refusal(create("com.never.installed").await.unwrap_err());
    assert_eq!(
        hidden,
        (
            missing.0,
            missing.1,
            missing.2.replace("com.never.installed", "com.acme.secret"),
            missing.3
        ),
        "a private release answers as a missing one"
    );
}
