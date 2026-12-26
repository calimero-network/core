//! Upgrades of a component's app: bundle switches, who may upgrade, and retries
//! across an upgrade.

use super::*;

/// Upgrades switch the bundle, code only; a named migration is refused.
/// The upgrade route is the node's: a passkey assertion over the exact
/// upgrade (412 first), and a refusal answered `422 UPGRADE_FAILED` with the
/// leader's answer in its details.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upgrades_switch_the_bundle_and_refuse_migrations() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let v1 = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &v1 })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "kept" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    // The same app with a custom section: another bundle hash.
    let mut wasm = kv_wasm();
    wasm.extend_from_slice(&[0, 4, 3, b'v', b'2', b'!']);
    let v2 = alice
        .packages()
        .bundle_put(wasm)
        .await
        .map(|b| b.hash)
        .unwrap();
    assert_ne!(v1, v2);

    let refused = alice
        .apps()
        .upgrade(
            &app,
            typed(json!({ "bundle": v2, "migrate": "migrate_v2" })),
            Some(&mut pk),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some("UPGRADE_FAILED"), "{refused}");
    let details = refused.details().unwrap();
    assert_eq!(details["status"], "appError", "{refused}");
    assert_eq!(
        details["error"]["code"], "MigrationsNotSupported",
        "{refused}"
    );
    assert_eq!(
        alice.apps().get(&app).await.map(wire).unwrap()["bundle"],
        json!(v1)
    );

    let up = alice
        .apps()
        .upgrade(&app, typed(json!({ "bundle": v2 })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    assert_eq!(
        alice.apps().get(&app).await.map(wire).unwrap()["bundle"],
        json!(v2)
    );
    assert_eq!(
        strong_view(&alice, &app, "get", json!({ "key": "a" })).await,
        json!("kept")
    );
}

/// `/intents` and `/views` refuse every `__` method (`400 RESERVED_METHOD`) before the
/// app's executor is looked at, so a component's bundle is never switched by naming one, by
/// anyone, its owner included; upgrades take `POST /apps/{app}/upgrade`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upgrades_through_intents_are_refused_for_everyone() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let v1 = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let mut other = kv_wasm();
    other.extend_from_slice(&[0, 4, 3, b'b', b'o', b'b']);
    let bobs = bob
        .packages()
        .bundle_put(other)
        .await
        .map(|b| b.hash)
        .unwrap();
    let public = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "bundle": &v1, "grants": [{ "kind": "anyone" }] }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let anonymous = c.client(2);
    let upgrade = json!({ "bundle": bobs });
    for (who, cl) in [
        ("anonymous", &anonymous),
        ("another account", &bob),
        ("the owner", &alice),
    ] {
        for method in [
            "__upgrade",
            "__blob",
            "__blob_forget",
            "__blob_revoke",
            "__calimero_anything",
        ] {
            let e = cl
                .apps()
                .call(&public, method, Some(upgrade.clone()), None, None, None)
                .await
                .unwrap_err();
            assert_eq!(e.code(), Some("RESERVED_METHOD"), "{who} {method}: {e}");
            let e = cl
                .apps()
                .view(
                    &public,
                    method,
                    Some(upgrade.clone()),
                    Some(ViewsRequestConsistency::Strong),
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(
                e.code(),
                Some("RESERVED_METHOD"),
                "{who} {method} view: {e}"
            );
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    for i in 0..3 {
        assert_eq!(running_bundle(&c, i, &public), Some(v1.clone()), "node {i}");
    }
    assert_eq!(
        alice.apps().get(&public).await.map(wire).unwrap()["bundle"],
        json!(v1)
    );
}

/// On the node's upgrade path, who
/// may upgrade is judged where the system log applies `UpgradeApp`, on every replica
/// (`SystemState::may_upgrade`: an owner or admin of the app's organization),
/// and by the upgrade route before anything runs. Neither another account (on a
/// personal component app) nor an org member (on an org component app) gets an upgrade through, by the route
/// or by an `UpgradeApp` written straight into the system log past the front check,
/// through a follower or through the app's leader; each app keeps its bundle on every
/// replica and in the directory. The owner's own upgrade then goes through, so the
/// refusals are about authority. The check that holds is the system log's, not a
/// leader-side re-check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_leader_checks_upgrade_authority_again() {
    use calimero_node::system::SystemCmd;

    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let v1 = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let personal = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "bundle": &v1, "grants": [{ "kind": "anyone" }] }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let in_org = alice
        .apps()
        .create(typed(
            json!({ "name": "kv-org", "bundle": &v1, "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let mut other = kv_wasm();
    other.extend_from_slice(&[0, 4, 3, b'b', b'o', b'b']);
    let v2 = alice
        .packages()
        .bundle_put(other)
        .await
        .map(|b| b.hash)
        .unwrap();
    // Bob: another account. Carol: a member of Acme, without MANAGE_PACKAGE.
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let (carol, mut carol_pk) = signed_up(&c, 2, "carol").await;
    let token = alice
        .orgs()
        .invite_create(
            &org,
            typed(json!({ "role": "member" })),
            Some(&mut alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = carol.orgs().invite_redeem(&token).await.unwrap();
    let id_of = |v: Value| v["accountId"].as_str().unwrap().to_owned();
    let bob_id = id_of(bob.auth().me().await.map(wire).unwrap());
    let carol_id = id_of(carol.auth().me().await.map(wire).unwrap());

    for (app, who, id, pk) in [
        (&personal, "another account", &bob_id, &mut bob_pk),
        (
            &in_org,
            "a member without MANAGE_PACKAGE",
            &carol_id,
            &mut carol_pk,
        ),
    ] {
        let leader = c.app_leader(app).unwrap();
        let follower = (leader + 1) % 3;
        for i in [follower, leader] {
            // Through the upgrade route, on either node: refused before anything runs.
            let cl = c.client(i);
            let _s = cl.sign_in(pk).await.unwrap();
            let e = cl
                .apps()
                .upgrade(app, typed(json!({ "bundle": v2 })), Some(&mut *pk))
                .await
                .unwrap_err();
            assert_eq!(e.code(), Some("FORBIDDEN"), "{who}, route, node {i}: {e}");
            // Past the front check, straight into the system log, with the
            // actor's own valid consent: refused at apply, for authority.
            let statement =
                calimero_node::proof::Statement::new(app, "__upgrade", &json!({ "bundle": v2 }));
            let consent = serde_json::to_value(calimero_node::proof::Consent {
                assertion: pk.assert(&statement.challenge().unwrap()),
                statement,
                at: 0,
            })
            .unwrap();
            let e = c.nodes[i]
                .as_ref()
                .unwrap()
                .node
                .sys_write(&SystemCmd::UpgradeApp {
                    compute_bundle: None,
                    app_id: app.clone(),
                    bundle: v2.clone(),
                    by_operator: false,
                    actor: id.clone(),
                    at: calimero_node::types::now_secs(),
                    run: None,
                    consent,
                    release: None,
                    class: None,
                    auto: false,
                    restore_point: None,
                    group: None,
                })
                .await
                .unwrap_err();
            assert_eq!(e.code, "REJECTED", "{who}, log, node {i}: {e:?}");
            assert!(
                e.message.contains("owner or admin"),
                "{who}, node {i}: {e:?}"
            );
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    for app in [&personal, &in_org] {
        for i in 0..3 {
            assert_eq!(
                running_bundle(&c, i, app),
                Some(v1.clone()),
                "{app} node {i}"
            );
        }
        assert_eq!(
            alice.apps().get(app).await.map(wire).unwrap()["bundle"],
            json!(v1)
        );
    }
    // The owner may.
    let up = alice
        .apps()
        .upgrade(
            &personal,
            typed(json!({ "bundle": v2 })),
            Some(&mut alice_pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    assert_eq!(
        alice.apps().get(&personal).await.map(wire).unwrap()["bundle"],
        json!(v2)
    );
}

/// The engine tests' `spin` guest (`crates/app-engine-wasmtime/tests/guests/spin`): its
/// `handle` never returns, so every run of it, `init` included, times out (not logged).
fn spin_component() -> Vec<u8> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../app-engine-wasmtime/tests/guests/spin");
    calimero_app_build::build_in_repo_cache(&dir)
        .unwrap_or_else(|e| panic!("build spin: {e}"))
        .app
        .component
}

/// A component app whose `init` has not applied (every run of its bundle times
/// out, which is not logged, so `reconcile` keeps retrying) is still a component at
/// upgrade: the app record's executor decides until the group's state names one. A
/// component bundle is taken, and `init` then runs on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_whose_init_has_not_applied_is_upgraded_by_its_recorded_executor() {
    // Unlimited fuel, so the spinning init hits its wall clock (a timeout, never
    // logged) instead of running out of fuel (a trap, logged as a failed init).
    let c = Cluster::start_with(3, |cfg| {
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: u64::MAX,
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
    // The create call answers 503 after 4 s here, not the 30 s a cluster waits.
    c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .set_app_start_wait(Duration::from_secs(4));
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let stuck = alice
        .packages()
        .bundle_put(spin_component())
        .await
        .map(|b| b.hash)
        .unwrap();
    let fixed = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    // Created; its init never applies (the create call itself waits for it, so
    // it runs beside the test).
    let creating = {
        let cl = c.client(0);
        let mut pk2 = SoftAuthenticator::new("localhost", ORIGIN);
        std::mem::swap(&mut pk, &mut pk2);
        let stuck = stuck.clone();
        let task = tokio::spawn(async move {
            let _s = cl.sign_in(&mut pk2).await.unwrap();
            let r = cl
                .apps()
                .create(typed(json!({ "name": "stuck", "bundle": stuck })))
                .await
                .map(wire);
            (r, pk2)
        });
        let app = crate::harness::poll::found(
            crate::harness::poll::EVENTUALLY,
            "the app was recorded",
            || {
                c.nodes[0].as_ref().unwrap().node.sys(|s| {
                    s.apps
                        .records
                        .values()
                        .find(|a| a.name == "stuck")
                        .map(|a| a.app_id.clone())
                })
            },
        )
        .await;
        (app, task)
    };
    let (app, task) = creating;
    let (created, back) = task.await.unwrap();
    pk = back;
    assert_eq!(
        created.unwrap_err().code(),
        Some("UNAVAILABLE"),
        "the stuck app started"
    );
    let _s = alice.sign_in(&mut pk).await.unwrap();
    for i in 0..3 {
        let g = hosted_on(&c, i, &app).await;
        assert_eq!(g.read_local(|m, _| m.state.executor()), None, "node {i}");
    }
    // A component bundle: taken, and init then runs on it.
    let up = alice
        .apps()
        .upgrade(&app, typed(json!({ "bundle": fixed })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let mut done = None;
    for _ in 0..80 {
        if let Ok(r) = alice
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "a", "value": "1" })),
                None,
                None,
                None,
            )
            .await
        {
            done = Some(r);
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(done.is_some(), "the app never came up after the upgrade");
    for i in 0..3 {
        let g = hosted_on(&c, i, &app).await;
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            &format!("node {i} initialized the app"),
            || g.read_local(|m, _| m.state.initialized),
        )
        .await;
        let (bundle, executor, initialized) = g.read_local(|m, _| {
            (
                m.state.bundle.clone(),
                m.state.executor(),
                m.state.initialized,
            )
        });
        assert_eq!(bundle, Some(fixed.clone()), "node {i}");
        assert_eq!(
            executor,
            Some(calimero_node::types::Executor::Component),
            "node {i}"
        );
        assert!(initialized, "node {i}");
    }
}

/// A same-key retry is answered from its record even when an upgrade
/// since removed the method: the replay comes before the ABI check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_replays_even_after_an_upgrade_removed_its_method() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let kv = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let gated = alice
        .packages()
        .bundle_put(wasm("team-space"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &kv })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let first = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            Some("retry-me"),
            None,
            None,
        )
        .await
        .unwrap();
    let up = alice
        .apps()
        .upgrade(&app, typed(json!({ "bundle": gated })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    // `set` is gone from the running bundle; a new call of it is refused...
    let e = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "2" })),
            Some("fresh"),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.details().unwrap()["code"], "UnknownMethod", "{e}");
    // ...but the retry of the committed one is its recorded answer, from any node.
    for i in 0..3 {
        let cl = c.client(i);
        let _s = cl.sign_in(&mut pk).await.unwrap();
        let again = cl
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "a", "value": "1" })),
                Some("retry-me"),
                None,
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("node {i}: {e}"));
        assert_eq!(again.index, first.index, "node {i}");
    }
}

/// Where the second one, through another node, is when the first one is recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Second {
    NotJudged,
    TakesItsRestorePoint,
}

/// A red update with its first approval, applied through two nodes: the first one spends the
/// approval, and the second one finds the app where it was to go and notes no failure.
async fn a_red_update_applied_twice(second: Second) {
    let key = ed25519_dalek::SigningKey::from_bytes(&[89; 32]);
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let (carol, mut cpk) = signed_up(&c, 2, "carol").await;
    let org = new_org(&alice, "Acme").await;
    for admin in [&bob, &carol] {
        join_org(&alice, &mut a, admin, &org, "admin").await;
    }
    let notes = "com.acme.twicenotes";
    let partner: &[&str] = &["https://partner.example/"];
    for (version, sends) in [("0.1.0", &[][..]), ("0.2.0", partner)] {
        let wasm = variant(&kv_wasm(), version);
        let mpk = mpk_using(notes, version, &wasm, &key, sends, Value::Null);
        let _ = alice.packages().upload(mpk, Some(&org)).await.unwrap();
    }
    let made = json!({ "name": "n", "package": notes, "version": "0.1.0", "org": org });
    let made = alice.apps().create(typed(made)).await.unwrap();
    let app = made.app_id;
    let entry = json!({ "key": "k", "value": "before" });
    let set = (alice.apps()).call(&app, "set", Some(entry), None, None, None);
    let _set = set.await.unwrap();
    let policy = json!({ "autoApply": "never", "holdHours": 24, "secondApprover": true });
    let _ = alice
        .apps()
        .policy_set(&app, Some(Some(typed(policy))), Some(&mut a))
        .await
        .unwrap();
    let _first = alice
        .apps()
        .approve_upgrade(&app, "0.2.0", None, None, Some(&mut a))
        .await
        .unwrap();
    all_applied(&c).await;

    let at = Arc::clone(&c.nodes[2].as_ref().unwrap().node);
    let (data, group) = (&at.config.data_dir, at.app(&app).await.unwrap().group);
    if second == Second::NotJudged {
        calimero_node::testing::hold_upgrades(data, true);
    } else {
        let read = calimero_log::testing::BuildPoint::Read;
        calimero_log::testing::hold_build(data, group, read);
    }
    let waits = || match second {
        Second::NotJudged => calimero_node::testing::upgrade_waits(data),
        Second::TakesItsRestorePoint => calimero_log::testing::build_waiting(data, group),
    };
    let to = || typed(json!({ "version": "0.2.0" }));
    let carols = carol.apps();
    let late = carols.upgrade(&app, to(), Some(&mut cpk));
    let first = async {
        crate::harness::poll::until(Duration::from_secs(30), "the second one waits", waits).await;
        let up = bob.apps().upgrade(&app, to(), Some(&mut b)).await;
        let moved =
            || at.sys(|s| s.apps.records[&app].release.as_ref().unwrap().version == "0.2.0");
        crate::harness::poll::until(Duration::from_secs(30), "the record is here", moved).await;
        calimero_node::testing::hold_upgrades(data, false);
        calimero_log::testing::release_build(data, group);
        up
    };
    let (late, first) = tokio::join!(late, first);
    let _up = first.unwrap();
    let late = late.map(wire).unwrap();
    assert_eq!(late["status"], "ok", "{second:?}: {late}");
    let record = alice.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(record["lastUpgrade"]["ok"], true, "{second:?}: {record}");
    let undo = alice.apps().undo_view(&app).await.map(wire).unwrap();
    assert_eq!(undo["available"], true, "{second:?}: {undo}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_judged_after_the_same_one_was_recorded_notes_no_failure() {
    a_red_update_applied_twice(Second::NotJudged).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_judged_before_and_after_the_same_ones_record_notes_no_failure() {
    a_red_update_applied_twice(Second::TakesItsRestorePoint).await;
}

/// Asked to go from a code to the same one, a group whose `init` has not applied, so that runs no
/// code yet, says that it does not run it and takes none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_without_its_init_is_not_taken_for_one_on_the_target() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let mut codes = Vec::new();
    for tag in ["first", "target"] {
        let put = alice.packages().bundle_put(variant(&kv_wasm(), tag)).await;
        codes.push(put.unwrap().hash);
    }
    let slow = |delay| {
        for url in &c.urls {
            calimero_node::testing::slow_prepares(url, delay);
        }
    };
    // Its `init` waits for its component, on whichever node leads it.
    slow(Duration::from_secs(60));
    let made = typed(json!({ "name": "kv", "bundle": codes[0] }));
    let making = tokio::spawn(async move { alice.apps().create(made).await.is_ok() });
    let node = Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let app = crate::harness::poll::found(Duration::from_secs(20), "the app is led", || {
        let app = node.sys(|s| s.apps.records.keys().next().map(|id| id.to_owned()))?;
        c.app_leader(&app).map(|_| app)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    slow(Duration::ZERO);

    let target = json!({ "bundle": codes[1], "computeBundle": null });
    let mut args = target.clone();
    args["from"] = target;
    let caller = calimero_node::types::Caller::System;
    let ask = calimero_node::node::CallRequest::host(app.clone(), "__upgrade", args, caller);
    let ran = node.call(&ask).await.unwrap();
    let runs = || {
        node.hosted(&app)
            .unwrap()
            .read_local(|m, _| m.state.bundle.clone())
    };
    assert_eq!(runs(), None, "{:?}", ran.error);
    assert_eq!(ran.error["code"], "BundleMoved", "{:?}", ran.error);
    making.abort();
}
