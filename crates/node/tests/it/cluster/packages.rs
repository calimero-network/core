//! Packages: installs from a registry and uploads, each verified by every node,
//! and who a private package is listed to.

use super::*;

/// A three-node production cluster (no raw WASM, no uploads) installing from a fake
/// registry, alice signed up, `com.test.kv@1.0.0` published by `publisher`, installed and
/// run as the app `kv` with `k` = `v1`. The registry tests below share it, each short
/// enough for CI's 15 s rule on a loaded runner: every release they install is compiled
/// on each node that runs it.
struct RegistryRig {
    registry: FakeRegistry,
    c: Cluster,
    alice: Client,
    alice_key: SoftAuthenticator,
    publisher: ed25519_dalek::SigningKey,
    kv: Vec<u8>,
    app: String,
}

async fn registry_rig() -> RegistryRig {
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(3, |cfg| {
        cfg.registry = Some(url.clone());
        cfg.allow_unsigned_bundles = false;
        cfg.allow_package_uploads = false;
    })
    .await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let kv = kv_wasm();
    registry.publish(
        "com.test.kv",
        "1.0.0",
        mpk("com.test.kv", "1.0.0", &kv, &publisher),
    );
    // Install by name; the node that installs it verifies it first.
    let installed = alice
        .packages()
        .install("com.test.kv", "1.0.0", None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(installed["version"], json!("1.0.0"));
    assert_eq!(
        installed["signerId"],
        json!(calimero_bundle::derive_signer_id_did_key(
            publisher.verifying_key().as_bytes()
        ))
    );
    let created = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "package": "com.test.kv", "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "v1" })),
            None,
            None,
        )
        .await
        .unwrap();

    RegistryRig {
        registry,
        c,
        alice,
        alice_key,
        publisher,
        kv,
        app,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn packages_install_from_the_registry_and_every_node_verifies_its_own_copy() {
    let RegistryRig {
        registry,
        c,
        alice,
        publisher,
        kv,
        app,
        ..
    } = registry_rig().await;

    // Production nodes take no raw WASM: it carries no publisher signature.
    let e = alice
        .packages()
        .bundle_put(kv.clone())
        .await
        .map(|b| b.hash)
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "{e}");
    // Nor an uploaded package, signed or not, from an account or the
    // operator: every release comes from the registry, so any node that lacks
    // it fetches it there, and none lives only where it was uploaded.
    let signed = mpk("com.test.kv", "1.0.0", &kv, &publisher);
    let e = alice
        .packages()
        .upload(signed.clone(), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UPLOADS_DISABLED"), "{e}");
    let e = ops_at(&c, 0)
        .await
        .ops()
        .package_upload(signed)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UPLOADS_DISABLED"), "{e}");

    // Each node runs the app from its own copy, fetched from the registry
    // (never pushed by a peer) and verified again: one fetch per node.
    let session = alice.session().await.unwrap();
    for i in 0..3 {
        let cl = c.client(i);
        cl.use_session(session.clone()).await;
        let v = cl
            .apps()
            .view(
                &app,
                "get",
                Some(json!({ "key": "k" })),
                Some(ViewsRequestConsistency::Stale),
                Some(0),
            )
            .await
            .unwrap();
        assert_eq!(v.result, json!("v1"), "node {i}");
    }
    assert_eq!(registry.hits("com.test.kv@1.0.0"), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_registry_release_is_pinned_to_its_publisher_and_its_signed_bytes() {
    let RegistryRig {
        registry,
        c,
        alice,
        publisher,
        kv,
        ..
    } = registry_rig().await;
    let session = alice.session().await.unwrap();

    // The package is pinned to its publisher: another key cannot release it.
    let intruder = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    registry.publish(
        "com.test.kv",
        "1.1.0",
        mpk("com.test.kv", "1.1.0", &kv, &intruder),
    );
    let e = alice
        .packages()
        .install("com.test.kv", "1.1.0", None)
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "{e}");

    // Bytes that do not match the signed manifest are refused.
    let mut tampered = mpk("com.test.kv", "1.2.0", &kv, &publisher);
    let manifest_and_bad_wasm = {
        let good = mpk("com.test.kv", "1.2.0", &kv, &publisher);
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(&good[..]));
        let mut entries = Vec::new();
        for e in archive.entries().unwrap() {
            let mut e = e.unwrap();
            let name = e.path().unwrap().to_string_lossy().into_owned();
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut e, &mut bytes).unwrap();
            if name == "app.wasm" {
                bytes = variant(&bytes, "evil");
            }
            entries.push((name, bytes));
        }
        entries
    };
    tampered.clear();
    tampered.extend(pack(
        &manifest_and_bad_wasm
            .iter()
            .map(|(n, b)| (n.as_str(), b.clone()))
            .collect::<Vec<_>>(),
    ));
    registry.publish("com.test.kv", "1.2.0", tampered);
    let e = alice
        .packages()
        .install("com.test.kv", "1.2.0", None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_PACKAGE"), "{e}");

    // A release some node fetches later must be the one the fleet installed:
    // a registry that swaps the bytes is refused, never run.
    let v2 = variant(&kv, "two");
    registry.publish(
        "com.test.kv",
        "2.0.0",
        mpk("com.test.kv", "2.0.0", &v2, &publisher),
    );
    let _ = alice
        .packages()
        .install("com.test.kv", "2.0.0", None)
        .await
        .unwrap();
    let created = alice
        .apps()
        .create(typed(
            json!({ "name": "kv2", "package": "com.test.kv", "version": "2.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let app2 = created["appId"].as_str().unwrap().to_owned();
    let swapped = variant(&kv, "swap");
    registry.publish(
        "com.test.kv",
        "2.0.0",
        mpk("com.test.kv", "2.0.0", &swapped, &publisher),
    );
    let mut refused = 0;
    for i in 0..3 {
        let cl = c.client(i);
        cl.use_session(session.clone()).await;
        // Sent once: the client sends a view again while the node answers `503`, and
        // a refused release answers the same every time.
        match cl
            .transport()
            .json(
                Request::new(Method::POST, format!("apps/{app2}/views")).json(json!({
                    "method": "get",
                    "args": { "key": "k" },
                    "consistency": "stale",
                    "minIndex": 0,
                })),
            )
            .await
        {
            Ok(_) => {}
            Err(e) => {
                assert!(e.to_string().contains("differs"), "node {i}: {e}");
                refused += 1;
            }
        }
    }
    assert!(
        refused >= 1,
        "a node without a copy must refuse the swapped release"
    );
}

/// `mpk` with its manifest's hybrid signature taken out: what an attacker who can forge
/// Ed25519 alone would publish. The Ed25519 signature still verifies.
fn strip_hybrid(mpk: &[u8]) -> Vec<u8> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(mpk));
    let mut entries = Vec::new();
    for e in archive.entries().unwrap() {
        let mut e = e.unwrap();
        let name = e.path().unwrap().to_string_lossy().into_owned();
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut e, &mut bytes).unwrap();
        if name == "manifest.json" {
            let mut m: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(m["signature"]
                .as_object_mut()
                .unwrap()
                .remove("hybrid")
                .is_some());
            bytes = serde_json::to_vec(&m).unwrap();
        }
        entries.push((name, bytes));
    }
    pack(
        &entries
            .iter()
            .map(|(n, b)| (n.as_str(), b.clone()))
            .collect::<Vec<_>>(),
    )
}

/// Once a publisher's hybrid-signed release is installed, its later releases must carry
/// a hybrid signature under the same key: one with the hybrid signature stripped is
/// refused, though its Ed25519 signature verifies, for its package and any other it
/// signs. A publisher that never signed hybrid here still ships Ed25519-only releases.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_publisher_that_signed_hybrid_is_held_to_it() {
    let RegistryRig {
        registry,
        c: _c,
        alice,
        publisher,
        kv,
        ..
    } = registry_rig().await;

    // The rig installed 1.0.0 signed hybrid: the publisher is pinned.
    let stripped = strip_hybrid(&mpk("com.test.kv", "1.1.0", &variant(&kv, "s"), &publisher));
    registry.publish("com.test.kv", "1.1.0", stripped);
    let e = alice
        .packages()
        .install("com.test.kv", "1.1.0", None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("HYBRID_SIGNATURE_REQUIRED"), "{e}");
    let other = strip_hybrid(&mpk(
        "com.test.other",
        "1.0.0",
        &variant(&kv, "o"),
        &publisher,
    ));
    registry.publish("com.test.other", "1.0.0", other);
    let e = alice
        .packages()
        .install("com.test.other", "1.0.0", None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("HYBRID_SIGNATURE_REQUIRED"), "{e}");

    // Signed hybrid, the next release installs.
    registry.publish(
        "com.test.kv",
        "1.2.0",
        mpk("com.test.kv", "1.2.0", &variant(&kv, "h"), &publisher),
    );
    let _ = alice
        .packages()
        .install("com.test.kv", "1.2.0", None)
        .await
        .unwrap();

    // A publisher with no hybrid key here: its Ed25519-only releases install as before.
    let old = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    for v in ["1.0.0", "1.1.0"] {
        let bytes = strip_hybrid(&mpk("com.test.old", v, &variant(&kv, v), &old));
        registry.publish("com.test.old", v, bytes);
        let _ = alice
            .packages()
            .install("com.test.old", v, None)
            .await
            .unwrap();
    }
}

/// A post-quantum-only node installs no release signed with Ed25519 alone, by a
/// publisher it never pinned (`403 HYBRID_SIGNATURE_REQUIRED` before anything is
/// logged); the same release signed hybrid installs
/// ([Post-quantum only](https://calimero-network.github.io/core/operate/deployment/#post-quantum-only)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_post_quantum_only_node_installs_only_hybrid_signed_releases() {
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(3, |cfg| {
        cfg.registry = Some(url.clone());
        cfg.allow_unsigned_bundles = false;
        cfg.allow_package_uploads = false;
        cfg.post_quantum_only = true;
    })
    .await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let kv = kv_wasm();
    let classic = strip_hybrid(&mpk("com.test.kv", "1.0.0", &kv, &publisher));
    registry.publish("com.test.kv", "1.0.0", classic);
    let e = alice
        .packages()
        .install("com.test.kv", "1.0.0", None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("HYBRID_SIGNATURE_REQUIRED"), "{e}");

    registry.publish(
        "com.test.kv",
        "1.1.0",
        mpk("com.test.kv", "1.1.0", &kv, &publisher),
    );
    let _ = alice
        .packages()
        .install("com.test.kv", "1.1.0", None)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_registry_release_upgrades_in_place_and_uninstalls_once_nothing_runs_it() {
    let RegistryRig {
        // Kept, not dropped with `..`: the nodes run while it lives.
        c: _cluster,
        registry,
        alice,
        mut alice_key,
        publisher,
        kv,
        app,
        ..
    } = registry_rig().await;

    // Upgrade by version, within the package.
    let v101 = variant(&kv, "v101");
    registry.publish(
        "com.test.kv",
        "1.0.1",
        mpk("com.test.kv", "1.0.1", &v101, &publisher),
    );
    let up = alice
        .apps()
        .upgrade(
            &app,
            typed(json!({ "version": "1.0.1" })),
            Some(&mut alice_key),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], json!("ok"), "{up}");
    let listed = alice
        .apps()
        .list(Some("com.test.kv"), None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(listed["apps"][0]["version"], json!("1.0.1"), "{listed}");
    let v = alice
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("v1"), "state survives the upgrade");

    // Uninstall: refused while an app runs the release, done once none does.
    let e = alice
        .packages()
        .version_uninstall("com.test.kv", "1.0.1")
        .await
        .unwrap_err();
    assert!(e.to_string().contains("still runs"), "{e}");
    let _ = alice
        .packages()
        .version_uninstall("com.test.kv", "1.0.0")
        .await
        .unwrap();
    let _ = alice.apps().delete(&app).await.unwrap();
    let e = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "x" })),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("404"), "{e}");
    let _ = alice.packages().uninstall("com.test.kv").await.unwrap();
    assert!(alice.packages().list().await.unwrap().packages.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_uploaded_package_is_verified_and_reaches_the_other_nodes() {
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("Alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let kv = kv_wasm();

    // An unsigned archive is refused.
    let unsigned = pack(&[("app.wasm", kv.clone())]);
    let e = alice.packages().upload(unsigned, None).await.unwrap_err();
    assert_eq!(e.code(), Some("BAD_PACKAGE"), "{e}");

    let installed = alice
        .packages()
        .upload(mpk("com.test.up", "0.1.0", &kv, &publisher), None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(installed["package"], json!("com.test.up"));
    let created = alice
        .apps()
        .create(typed(json!({ "name": "up", "package": "com.test.up" })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "b" })),
            None,
            None,
        )
        .await
        .unwrap();
    let session = alice.session().await.unwrap();
    for i in 0..3 {
        let cl = c.client(i);
        cl.use_session(session.clone()).await;
        let v = cl
            .apps()
            .view(
                &app,
                "get",
                Some(json!({ "key": "a" })),
                Some(ViewsRequestConsistency::Stale),
                Some(0),
            )
            .await
            .unwrap();
        assert_eq!(v.result, json!("b"), "node {i}");
    }
    let p = alice.packages().get("com.test.up").await.map(wire).unwrap();
    assert_eq!(p["latest"], json!("0.1.0"));
    assert_eq!(p["versions"][0]["source"], json!("upload"));
}

/// The development key (`meroctl app sign --dev`) has a public seed, so a release it signed proves
/// nothing about its publisher: only a development node takes one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_dev_signed_package_is_refused_outside_development() {
    let dev = ed25519_dalek::SigningKey::from_bytes(&calimero_identity::sha256(
        b"calimero-dev-signing-key-v1",
    ));
    let kv = kv_wasm();

    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("Alice org", None, None).await.unwrap();
    let e = alice
        .packages()
        .upload(mpk("com.test.dev", "0.1.0", &kv, &dev), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("DEV_SIGNED_PACKAGE"), "{e}");
    assert!(alice.packages().list().await.unwrap().packages.is_empty());
    drop(c);

    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("Alice org", None, None).await.unwrap();
    let installed = alice
        .packages()
        .upload(mpk("com.test.dev", "0.1.0", &kv, &dev), None)
        .await
        .unwrap();
    assert_eq!(installed.signer_id, calimero_bundle::DEV_SIGNER_ID);
}

/// On a cluster many organizations share, a release is listed only to who may
/// use it: the account that installed it, members of an organization it is
/// in, accounts that reach an app running it; the operator lists only its own
/// installs, which every account sees. For anyone else it is as if it were not installed: not listed,
/// `404` by name, and creating an app from it (by release or by its WASM's
/// hash) answers what a release the cluster lacks answers. Before, every
/// signed-in account listed every package the cluster held.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_private_package_is_listed_only_to_accounts_that_may_use_it() {
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(3, |cfg| {
        cfg.registry = Some(url.clone());
        cfg.allow_unsigned_bundles = false;
    })
    .await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let kv = kv_wasm();
    // Alice's organization (Acme, with Amy) and Bob, outside it, in his own.
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (amy, mut m) = signed_up(&c, 1, "amy").await;
    let (bob, _b) = signed_up(&c, 2, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let acme = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let invite = alice
        .orgs()
        .invite_create(&acme, typed(json!({ "role": "member" })), Some(&mut a))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = amy.orgs().invite_redeem(&invite).await.unwrap();
    let _o = bob.orgs().create("Bobco", None, None).await.unwrap();

    // Alice uploads a private package (no registry has it).
    let secret = variant(&kv, "secret");
    let _ = alice
        .packages()
        .upload(mpk("com.acme.secret", "1.0.0", &secret, &publisher), None)
        .await
        .unwrap();
    let only_secret = BTreeMap::from([("com.acme.secret".to_owned(), vec!["1.0.0".to_owned()])]);
    assert_eq!(listed(&alice).await, only_secret);
    assert_eq!(listed(&amy).await, only_secret, "a member of Alice's org");

    // Bob, in another organization, sees nothing of it.
    assert_eq!(listed(&bob).await, BTreeMap::new());
    let e = bob.packages().get("com.acme.secret").await.unwrap_err();
    assert!(e.to_string().starts_with("404"), "{e}");
    // Approving its outbound hosts answers as for a missing package, before
    // any passkey ceremony.
    let bobs = home_org(&bob).await;
    for package in ["com.acme.secret", "com.never.installed"] {
        let e = bob
            .orgs()
            .outbound_approval(&bobs, package, None, None, None)
            .await
            .unwrap_err();
        assert!(e.to_string().starts_with("404"), "{package}: {e}");
    }
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let ops_listed = ops.ops().package_list().await.map(wire).unwrap()["packages"].clone();
    assert_eq!(ops_listed, json!([]), "the operator installed none");

    // Creating from it answers as for a release the cluster lacks.
    let named = |package: &str, version: Option<&str>| AppCreateRequest {
        name: Some("x".to_owned()),
        package: Some(package.to_owned()),
        version: version.map(str::to_owned),
        ..AppCreateRequest::default()
    };
    let hidden = bob
        .apps()
        .create(named("com.acme.secret", Some("1.0.0")))
        .await
        .unwrap_err();
    let missing = bob
        .apps()
        .create(named("com.never.installed", Some("1.0.0")))
        .await
        .unwrap_err();
    assert!(hidden.to_string().starts_with("404"), "{hidden}");
    assert_eq!(hidden.code(), missing.code(), "{hidden} / {missing}");
    let hidden = bob
        .apps()
        .create(named("com.acme.secret", None))
        .await
        .unwrap_err();
    let missing = bob
        .apps()
        .create(named("com.never.installed", None))
        .await
        .unwrap_err();
    assert_eq!(hidden.code(), Some("VERSION_REQUIRED"), "{hidden}");
    assert_eq!(hidden.code(), missing.code(), "{hidden} / {missing}");
    // Its WASM's hash is no way in either.
    let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&secret));
    let by_hash = bob
        .apps()
        .create(typed(json!({ "name": "x", "bundle": hash })))
        .await
        .unwrap_err();
    let unknown = bob
        .apps()
        .create(typed(json!({ "name": "x", "bundle": "00".repeat(32) })))
        .await
        .unwrap_err();
    assert_eq!(by_hash.to_string(), unknown.to_string());
    // A failed attempt installed nothing that Bob now lists.
    assert_eq!(listed(&bob).await, BTreeMap::new());

    // Alice and Amy create apps from it.
    let _ = alice
        .apps()
        .create(named("com.acme.secret", Some("1.0.0")))
        .await
        .map(wire)
        .unwrap();
    // Amy's in an organization of her own (Alice installed it, Amy is not an
    // installer), listing Bob, a guest-role member there.
    let shared = amy
        .apps().create(typed(json!({ "name": "shared", "package": "com.acme.secret", "newOrg": { "name": "Amy's" }, "grants": [{ "kind": "account", "account": bob_id }] })))
        .await.map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let amys = amy.apps().get(&shared).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = amy
        .orgs()
        .invite_create(&amys, typed(json!({ "role": "guest" })), Some(&mut m))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    // Reaching an app running it is not using it: Bob still lists nothing.
    assert_eq!(listed(&bob).await, BTreeMap::new(), "Bob reaches {shared}");
    let _ = amy.apps().delete(&shared).await.unwrap();
    assert_eq!(listed(&bob).await, BTreeMap::new());

    // A release the registry serves to anyone is public: once Alice installed it,
    // Bob lists it and creates from it without installing it himself.
    registry.publish(
        "com.test.kv",
        "1.0.0",
        mpk("com.test.kv", "1.0.0", &kv, &publisher),
    );
    let _ = alice
        .packages()
        .install("com.test.kv", "1.0.0", None)
        .await
        .unwrap();
    assert_eq!(
        listed(&bob).await,
        BTreeMap::from([("com.test.kv".to_owned(), vec!["1.0.0".to_owned()])])
    );
    let _ = bob
        .apps()
        .create(named("com.test.kv", Some("1.0.0")))
        .await
        .map(wire)
        .unwrap();

    // The operator lists only the releases it installed; those are the
    // cluster's own catalog, which every account sees and may run.
    let ops_kv = variant(&kv, "ops");
    registry.publish(
        "com.test.ops",
        "1.0.0",
        mpk("com.test.ops", "1.0.0", &ops_kv, &publisher),
    );
    let _ = ops
        .ops()
        .package_install("com.test.ops", "1.0.0")
        .await
        .unwrap();
    let ops_listed = ops.ops().package_list().await.map(wire).unwrap()["packages"].clone();
    let names: Vec<&str> = ops_listed
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["package"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["com.test.ops"], "{ops_listed}");
    assert!(listed(&alice).await.contains_key("com.test.ops"));
    assert!(listed(&bob).await.contains_key("com.test.ops"));
}
