//! Governance: the node's own commands, the log's entry limit, operator and
//! deployment upgrades, and proofs judged where they are made.

use super::*;

/// Who decides releases, app upgrades and outbound hosts is chosen per
/// deployment, each one either the operator's or the owner's, and a user
/// proves which: every replica binds the governance into its receipt-key
/// quote, and a replica claiming other rules is refused.
/// The node's own commands (`__upgrade`, `__blob`, `__blob_forget`, `__blob_revoke`) are not
/// methods anyone can call: through `/intents` they would switch an app's
/// bundle with no owner approval, or mark another app's blob as one's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_nodes_own_commands_cannot_be_called_as_methods() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let kv = kv_wasm();
    let (public, _) = deploy(
        &alice,
        "public",
        kv.clone(),
        json!({ "grants": [{ "kind": "anyone" }] }),
    )
    .await;
    let other = alice
        .packages()
        .bundle_put(variant(&kv, "other"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let before = alice.apps().get(&public).await.map(wire).unwrap()["bundle"].clone();

    for (who, caller) in [("bob", &bob), ("the owner", &alice)] {
        let r = caller
            .apps()
            .call(
                &public,
                "__upgrade",
                Some(json!({ "bundle": other })),
                None,
                None,
            )
            .await;
        assert!(r.is_err(), "{who} upgraded through /intents: {r:?}");
    }
    assert_eq!(
        alice.apps().get(&public).await.map(wire).unwrap()["bundle"],
        before,
        "the bundle is unchanged"
    );

    // Alice's private blob, and bob's own app.
    let (private, _) = deploy(&alice, "private", kv.clone(), json!({})).await;
    let up = alice
        .apps()
        .blob_upload(&private, b"alice's".to_vec(), None)
        .await
        .map(wire)
        .unwrap();
    let id = up["id"].as_str().unwrap().to_owned();
    let (mine, _) = deploy(&bob, "mine", kv.clone(), json!({})).await;
    for method in ["__blob", "__blob_forget", "__blob_revoke"] {
        let r = bob
            .apps()
            .call(
                &mine,
                method,
                Some(json!({ "id": id, "size": 7 })),
                None,
                None,
            )
            .await;
        assert!(r.is_err(), "{method} through /intents: {r:?}");
    }
    assert!(
        bob.apps().blob_download(&mine, &id, None).await.is_err(),
        "bob cannot read alice's blob through his app"
    );
    assert!(
        bob.apps()
            .view(
                &public,
                "__upgrade",
                Some(json!({})),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
            .is_err(),
        "nor as a view"
    );
}

/// A write too large for one log entry is refused at once, whichever node
/// takes it: a component's arguments past `MAX_ARGS_BYTES` are `413
/// ARGS_TOO_LARGE`, and the leader's own refusal is not a "no leader yet" to
/// retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_too_large_for_the_log_is_refused_at_once_on_every_node() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(
        &alice,
        "kv",
        kv_wasm(),
        json!({ "grants": [{ "kind": "anyone" }] }),
    )
    .await;
    // One past the arguments cap (a trapped entry if proposed), one past the log's.
    let sizes = [
        calimero_node::node::MAX_ARGS_BYTES + 1024,
        calimero_log::MAX_ENTRY_BYTES + 1024,
    ];
    let logs = |c: &Cluster| -> Vec<Option<u64>> {
        c.nodes
            .iter()
            .map(|r| {
                let g = r.as_ref().unwrap().node.hosted(&app)?;
                Some(g.status().last_log.unwrap_or(0))
            })
            .collect()
    };
    // Snapshot only once every replica holds the app's log as far as its
    // leader does: a follower still appending the deploy's entries would grow
    // between this snapshot and the check below with no write proposed.
    let settled = |logs: &[Option<u64>]| {
        let held: Vec<u64> = logs.iter().flatten().copied().collect();
        !held.is_empty() && held.iter().all(|n| *n == held[0])
    };
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the app's replicas agree on its log",
        || settled(&logs(&c)),
    )
    .await;
    let before = logs(&c);
    assert!(
        before.iter().any(Option::is_some),
        "some node hosts the app"
    );
    assert!(
        settled(&before),
        "the app's replicas agree on its log: {before:?}"
    );
    for i in 0..3 {
        let (cl, _) = signed_up(&c, i, &format!("user{i}")).await;
        for size in sizes {
            let started = std::time::Instant::now();
            let big = "x".repeat(size);
            let r = cl
                .apps()
                .call(
                    &app,
                    "set",
                    Some(json!({ "key": "big", "value": big })),
                    None,
                    None,
                )
                .await;
            let e = r.expect_err("an entry over the cap is refused");
            // A component's arguments are capped below the log's entry cap.
            assert_eq!(
                e.code(),
                Some("ARGS_TOO_LARGE"),
                "node {i}, {size} bytes: {e}"
            );
            // A node's first call prepares the bundle, which is slow on a loaded
            // machine; a forward that was retried would outlast this.
            assert!(
                started.elapsed() < calimero_node::node::SYSTEM_WRITE_TIMEOUT,
                "node {i} answered after {:?} ({size} bytes)",
                started.elapsed()
            );
        }
    }
    assert_eq!(logs(&c), before, "a refused write is never proposed");
}

/// Where the operator upgrades apps, the operator installs the releases it
/// upgrades to: from an uploaded `.mpk`, with its ops token, no account
/// needed. It uninstalls only what it installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_installs_the_releases_it_upgrades_to() {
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
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[4; 32]);
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;

    let first = ops
        .ops()
        .package_upload(mpk("com.test.ops", "1.0.0", &kv, &publisher))
        .await
        .map(wire)
        .unwrap_or_else(|e| panic!("the operator installs a release: {e}"));
    assert_eq!(first["version"], "1.0.0");
    let created = alice
        .apps()
        .create(typed(json!({ "name": "kv", "package": "com.test.ops" })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();

    let _ = ops
        .ops()
        .package_upload(mpk(
            "com.test.ops",
            "1.1.0",
            &variant(&kv, "next"),
            &publisher,
        ))
        .await
        .unwrap();
    let listed = ops.ops().package_list().await.map(wire).unwrap();
    assert!(listed.to_string().contains("1.1.0"), "{listed}");
    let _ = harness::ops_signed(
        &ops,
        &format!("ops/apps/{app}/upgrade"),
        json!({ "version": "1.1.0" }),
    )
    .await
    .unwrap_or_else(|e| panic!("the operator upgrades to its release: {e}"));
    let a = alice
        .apps()
        .list(Some("com.test.ops"), None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(a["apps"][0]["version"], "1.1.0", "{a}");

    // A release an account installed stays that account's.
    let _ = alice
        .packages()
        .upload(mpk("com.test.mine", "1.0.0", &kv, &publisher), None)
        .await
        .map(wire)
        .unwrap();
    assert!(ops.ops().package_uninstall("com.test.mine").await.is_err());
    // Its own, unused one goes.
    let _ = ops
        .ops()
        .package_version_uninstall("com.test.ops", "1.0.0")
        .await
        .map(wire)
        .unwrap();
    // Without the token, nothing.
    assert!(c
        .client(2)
        .ops()
        .package_upload(mpk("com.test.ops", "1.2.0", &kv, &publisher))
        .await
        .is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_deployment_decides_who_upgrades_and_users_can_prove_it() {
    use calimero_node::system::{Authority, Governance};
    let (owner, operator) = (Authority::Owner, Authority::Operator);
    let deployments = [
        Governance {
            releases: owner,
            app_upgrades: owner,
            outbound: owner,
            ..Governance::default()
        },
        Governance {
            releases: operator,
            app_upgrades: operator,
            outbound: operator,
            ..Governance::default()
        },
        // A managed cluster whose operator rolls out node releases, while
        // each app's owner keeps its code and its outbound hosts.
        Governance {
            releases: operator,
            app_upgrades: owner,
            outbound: owner,
            ..Governance::default()
        },
    ];
    for g in deployments {
        let op = |a: Authority| a == Authority::Operator;
        let configured = g.clone();
        let c = Cluster::start_with(3, move |cfg| cfg.governance = configured.clone()).await;
        let (alice, mut pk) = signed_up(&c, 0, "alice").await;
        let kv = kv_wasm();
        let (app, _ctx) = deploy(&alice, "kv", kv.clone(), json!({})).await;
        let next = alice
            .packages()
            .bundle_put(variant(&kv, "next"))
            .await
            .map(|b| b.hash)
            .unwrap();
        let publisher = ed25519_dalek::SigningKey::from_bytes(&[3; 32]);
        let _ = alice
            .packages()
            .upload(
                mpk_declaring(
                    "com.test.gov",
                    "0.1.0",
                    &variant(&kv, "pkg"),
                    &publisher,
                    &["https://api.example.com/v1/"],
                ),
                None,
            )
            .await
            .unwrap();

        // What the user proves.
        let proven = alice.verify_app_cluster(&app).await.unwrap();
        assert_eq!(proven.keys.len(), 3, "{g:?}");
        assert_eq!(proven.governance, g, "{g:?}");
        let nonce = calimero_identity::random::<32>();
        let docs = alice
            .apps()
            .attestation(&app, &hex::encode(nonce), None)
            .await
            .map(wire)
            .unwrap();
        let mut doc: calimero_client::attest::AttestationDoc =
            serde_json::from_value(docs["replicas"][0]["attestation"].clone()).unwrap();
        let mock = Policy {
            allow_mock: true,
            ..Policy::default()
        };
        let cluster = docs["cluster"].as_str().unwrap();
        let node = docs["replicas"][0]["node"].as_u64().unwrap();
        let other = docs["replicas"][1]["node"].as_u64().unwrap();
        assert!(
            calimero_client::attest::verify_receipt_key(&doc, &nonce, cluster, node, &mock)
                .await
                .is_ok()
        );
        // One replica's quote does not stand for another's, relabelled or
        // not, nor for a node of another cluster.
        let mut relabelled = doc.clone();
        relabelled.node = other;
        assert!(
            calimero_client::attest::verify_receipt_key(&relabelled, &nonce, cluster, other, &mock)
                .await
                .is_err(),
            "{g:?}: replica {node}'s quote verified as replica {other}'s"
        );
        assert!(
            calimero_client::attest::verify_receipt_key(&doc, &nonce, "elsewhere", node, &mock)
                .await
                .is_err(),
            "{g:?}: a quote verified for another cluster"
        );
        let mut forged = g.clone();
        forged.app_upgrades = if op(g.app_upgrades) { owner } else { operator };
        doc.governance = Some(forged);
        assert!(
            calimero_client::attest::verify_receipt_key(&doc, &nonce, cluster, node, &mock)
                .await
                .is_err(),
            "{g:?}: a forged governance verified"
        );

        let ops = c.client(1);
        ops.use_api_key("ops-secret").await;
        let status = ops.ops().status().await.map(wire).unwrap();
        assert_eq!(status["governance"], json!(g), "{g:?}");

        // App upgrades: exactly one of the two may.
        let by_operator = harness::ops_signed(
            &ops,
            &format!("ops/apps/{app}/upgrade"),
            json!({ "bundle": next }),
        )
        .await;
        assert_eq!(
            by_operator.is_ok(),
            op(g.app_upgrades),
            "{g:?}: {by_operator:?}"
        );
        let by_owner = alice
            .apps()
            .upgrade(&app, typed(json!({ "bundle": next })), Some(&mut pk))
            .await
            .map(wire);
        assert_eq!(by_owner.is_ok(), !op(g.app_upgrades), "{g:?}: {by_owner:?}");
        let a = alice.apps().get(&app).await.map(wire).unwrap();
        assert_eq!(
            a["bundle"],
            json!(next),
            "{g:?}: upgraded by whoever holds it"
        );
        let _ = alice
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "k", "value": "v" })),
                None,
                None,
            )
            .await
            .unwrap();

        // Release approvals.
        let ops_release =
            harness::ops_signed(&ops, "ops/releases", json!({ "version": "9.0.0" })).await;
        assert_eq!(
            ops_release.is_ok(),
            op(g.releases),
            "{g:?}: {ops_release:?}"
        );
        let owner_release = alice
            .orgs()
            .release_approval(&home_org(&alice).await, "9.0.0", None, Some(&mut pk))
            .await
            .map(wire);
        assert_eq!(
            owner_release.is_ok(),
            !op(g.releases),
            "{g:?}: {owner_release:?}"
        );

        // Outbound approvals.
        let ops_outbound =
            harness::ops_signed(&ops, "ops/outbound", json!({ "package": "com.test.gov" })).await;
        assert_eq!(
            ops_outbound.is_ok(),
            op(g.outbound),
            "{g:?}: {ops_outbound:?}"
        );
        let owner_outbound = alice
            .orgs()
            .outbound_approval(
                &home_org(&alice).await,
                "com.test.gov",
                Some(typed(json!("manifest"))),
                Some(false),
                Some(&mut pk),
            )
            .await
            .map(wire);
        assert_eq!(
            owner_outbound.is_ok(),
            !op(g.outbound),
            "{g:?}: {owner_outbound:?}"
        );
    }
}

/// Credentials, memberships and invites are a person's decisions: each
/// route answers `412 CONFIRM_REQUIRED` first and applies with the person's
/// passkey assertion (an existing passkey for a new one); the operator's
/// fleet and quota routes answer `428 OPERATOR_SIGNATURE_REQUIRED` first and
/// apply with the operator's signature.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn credentials_memberships_and_the_fleet_are_approved_where_they_are_made() {
    let c = Cluster::start(3).await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();

    // An API key: 412, then the passkey; the key works.
    let e = alice
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let (_id, key) = alice
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), Some(&mut apk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = c.client(2);
    agent.use_api_key(&key).await;
    assert_eq!(
        agent.auth().me().await.map(wire).unwrap()["via"],
        json!("apiKey")
    );
    // An API key cannot make another, nor approve a step-up.
    let e = agent
        .auth()
        .apikey_create(typed(json!({ "label": "more" })), Some(&mut apk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");

    // A passkey: approved by one the account has, not by itself.
    let mut phone = SoftAuthenticator::new("localhost", ORIGIN);
    let mut also_phone = SoftAuthenticator::with_key(&phone, "localhost", ORIGIN);
    let e = alice
        .add_passkey(&mut phone, &mut also_phone)
        .await
        .unwrap_err();
    assert!(e.code().is_some(), "{e}");
    let mut phone = SoftAuthenticator::new("localhost", ORIGIN);
    let phone_id = alice.add_passkey(&mut phone, &mut apk).await.unwrap();
    assert_eq!(
        alice.auth().me().await.map(wire).unwrap()["passkeys"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let e = alice
        .auth()
        .passkey_remove(&phone_id, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let _ok = alice
        .auth()
        .passkey_remove(&phone_id, Some(&mut apk))
        .await
        .unwrap();
    assert_eq!(
        alice.auth().me().await.map(wire).unwrap()["passkeys"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // An invite and a role: 412 first.
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let e = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut apk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _joined = bob.orgs().invite_redeem(&token).await.unwrap();
    let promote = json!({ "account": bob_id, "role": "admin" });
    let e = alice
        .transport()
        .json(Request::new(Method::POST, format!("orgs/{org}/members")).json(promote.clone()))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let _ok = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Admin, Some(&mut apk))
        .await
        .unwrap();
    let o = alice
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(o["members"][&bob_id], json!("admin"), "{o}");

    // The operator: 428 first, then signed.
    let ops = ops_at(&c, 0).await;
    let e = ops
        .ops()
        .quotas_set(typed(json!({ "maxAccounts": 9 })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    let d = e.details().unwrap();
    assert_eq!(d["method"], json!("__set_quotas"), "{d}");
    let _ok = ops
        .ops()
        .quotas_set(
            typed(json!({ "maxAccounts": 9 })),
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();
    assert_eq!(
        ops.ops().quotas_get().await.map(wire).unwrap()["maxAccounts"],
        json!(9)
    );
    let e = ops
        .ops()
        .register_node(9, "http://127.0.0.1:9/", None, None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    let e = ops.ops().remove_node("3", None).await.unwrap_err();
    assert!(
        matches!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED" | "NOT_LEADER")),
        "{e}"
    );
}
