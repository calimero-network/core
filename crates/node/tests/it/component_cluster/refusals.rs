//! What the node refuses before or around the app: system callers, platform codes,
//! unknown and reserved methods, the ABI gate, read-only members and bad bundles.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_system_caller_is_refused_where_the_abi_does_not_allow_it() {
    use calimero_node::node::CallRequest;
    use calimero_node::types::Caller;

    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let node = &c.nodes[1].as_ref().unwrap().node;
    let e = node
        .call_component(&CallRequest::new(
            app.clone(),
            "set".into(),
            json!({ "key": "s", "value": "v" }),
            Caller::System,
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code, "APP_ERROR", "{e}");
    assert_eq!(e.details["code"], "Forbidden", "{e}");
    let v = alice
        .apps()
        .view(
            &app,
            "len",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!(0));
}

/// Refusals before the app runs carry the platform's codes: an anonymous
/// caller of a method that is not public is `401 UNAUTHENTICATED`, also on a public app
/// (where the caller reaches the app and the ABI refuses), and an account the app does not
/// let in is `404 NOT_FOUND`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refusals_before_the_app_carry_the_platforms_codes() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let open = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "bundle": &bundle, "grants": [{ "kind": "anyone" }] }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let closed = alice
        .apps()
        .create(typed(json!({ "name": "kv2", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let anonymous = c.client(2);
    let set = json!({ "key": "a", "value": "1" });
    for app in [&open, &closed] {
        let e = anonymous
            .apps()
            .call(app, "set", Some(set.clone()), None, None, None)
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{app}: {e}");
        let e = anonymous
            .apps()
            .view(
                app,
                "len",
                Some(json!({})),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{app}: {e}");
    }
    let e = bob
        .apps()
        .call(&closed, "set", Some(set), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
}

/// The node refuses what the ABI does not offer: an unknown method,
/// and `init` through `/intents` or `/views`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_methods_and_init_are_refused_by_the_node() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let applied = || {
        c.nodes[leader]
            .as_ref()
            .unwrap()
            .node
            .hosted(&app)
            .unwrap()
            .applied()
    };
    let at = applied();
    let e = alice
        .apps()
        .call(&app, "nope", Some(json!({})), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("APP_ERROR"), "{e}");
    assert_eq!(e.details().unwrap()["code"], "UnknownMethod", "{e}");
    let e = alice
        .apps()
        .call(&app, "init", Some(json!({})), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.details().unwrap()["code"], "WrongKind", "{e}");
    let e = alice
        .apps()
        .view(
            &app,
            "init",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.details().unwrap()["code"], "WrongKind", "{e}");
    assert_eq!(applied(), at, "a refused call was logged");
}

/// A compute method, its result method and the job delivery method are the node's: no client can
/// call one through `/intents` or `/views`, and a refused call leaves no log entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compute_result_and_job_delivery_methods_are_refused_to_clients() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(wasm("fixture-compute"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "compute", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let applied = || {
        c.nodes[leader]
            .as_ref()
            .unwrap()
            .node
            .hosted(&app)
            .unwrap()
            .applied()
    };
    let at = applied();
    for method in ["digest", "onDone", "onDelivered"] {
        let e = alice
            .apps()
            .call(&app, method, Some(json!({})), None, None, None)
            .await
            .unwrap_err();
        assert_eq!(e.details().unwrap()["code"], "WrongKind", "{method}: {e}");
        let e = alice
            .apps()
            .view(
                &app,
                method,
                Some(json!({})),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(e.details().unwrap()["code"], "WrongKind", "{method}: {e}");
    }
    assert_eq!(applied(), at, "a refused call was logged");
    let v = alice
        .apps()
        .view(
            &app,
            "done",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("0"));
}

/// The ABI checks read the bundle the app group runs, not the directory's
/// record of it. Here the two disagree (the directory's second write of an upgrade has
/// not happened): the directory says team-space, the group runs kv.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_abi_gate_reads_the_bundle_the_app_runs() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let gated = alice
        .packages()
        .bundle_put(wasm("team-space"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let kv = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "app", "bundle": &gated })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let g = c.nodes[leader].as_ref().unwrap().node.hosted(&app).unwrap();
    let _p = g
        .propose(
            |m, _| {
                calimero_log::Proposal::Append(calimero_node::component::encode_entry(
                    &calimero_node::component::ComponentCmd::Upgrade {
                        bundle: kv.clone(),
                        compute_bundle: None,
                        job_delivery: None,
                        base_index: m.state.last_index,
                        restore_point: None,
                        ts_ms: 0,
                    },
                ))
            },
            calimero_log::testing::soon(),
        )
        .await
        .unwrap();
    for i in 0..3 {
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            &format!("node {i} runs the gated bundle"),
            || running_bundle(&c, i, &app).as_deref() == Some(kv.as_str()),
        )
        .await;
        assert_eq!(running_bundle(&c, i, &app), Some(kv.clone()), "node {i}");
    }
    assert_eq!(
        alice.apps().get(&app).await.map(wire).unwrap()["bundle"],
        json!(gated)
    );

    // `wipe` is a confirm method of the running bundle: it needs a consent.
    let e = alice
        .apps()
        .call(&app, "wipe", Some(json!({})), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    // Straight to the node (no challenge flow): the leader refuses it too.
    let account = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let e = c.nodes[2]
        .as_ref()
        .unwrap()
        .node
        .call_component(&calimero_node::node::CallRequest::new(
            app.clone(),
            "wipe".into(),
            json!({}),
            calimero_node::types::Caller::Account { account },
        ))
        .await
        .unwrap_err();
    assert_eq!(e.details["code"], "ConfirmRequired", "{e:?}");
    // Methods only the running bundle has are reached.
    let _r = alice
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
        .unwrap();
    assert_eq!(
        strong_view(&alice, &app, "get", json!({ "key": "a" })).await,
        json!("1")
    );
}

/// A read-only team member's call that only emits events is refused, like
/// one that writes keys; nothing is logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_only_members_emit_only_call_is_refused() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = s(
        alice
            .orgs()
            .create("Docs", None, None)
            .await
            .map(wire)
            .unwrap(),
        "orgId",
    );
    let token = s(
        alice
            .orgs()
            .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
            .await
            .map(wire)
            .unwrap(),
        "token",
    );
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let bob_id = s(bob.auth().me().await.map(wire).unwrap(), "accountId");
    let team = s(
        alice
            .orgs()
            .team_create(&org, "Team", TeamJoin::Everyone, None)
            .await
            .map(wire)
            .unwrap(),
        "teamId",
    );
    let _ok = alice
        .orgs()
        .team_set_member(
            &org,
            &team,
            typed(json!({ "account": bob_id, "role": "readOnly" })),
            Some(&mut a),
        )
        .await
        .unwrap();
    let bundle = alice
        .packages()
        .bundle_put(wasm("team-space"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps().create(typed(json!({ "name": "notes", "bundle": &bundle, "org": org, "grants": [{ "kind": "team", "team": team }] })))
        .await.map(|a| a.app_id)
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let before = c.applied_on(leader, &app);
    let e = bob
        .apps()
        .call(
            &app,
            "announce",
            Some(json!({ "text": "hi" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    assert_eq!(
        c.applied_on(leader, &app),
        before,
        "the refused call was logged"
    );
    // Alice (no read-only row) announces as before.
    let _r = alice
        .apps()
        .call(
            &app,
            "announce",
            Some(json!({ "text": "hi" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
}

/// No new SDK 0.12 app: a core module (no `calimero:app` component) is refused as a
/// bundle (`400 UNSUPPORTED_BUNDLE`), whether uploaded raw or as a signed package's
/// service, so no app is created from one and no app is upgraded to one; the
/// refusal says to rebuild with calimero-sdk.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_core_module_bundle_is_refused_as_an_sdk_0_12_app() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    // `(module (memory (export "memory") 1))`: a valid core module, as SDK 0.12 built.
    let core = b"\0asm\x01\0\0\0\x05\x03\x01\x00\x01\x07\x0a\x01\x06memory\x02\x00".to_vec();
    let refused = |e: calimero_client::Error| {
        let status = match &e {
            calimero_client::Error::Api { status, .. } => *status,
            other => panic!("{other:?}"),
        };
        assert_eq!((status, e.code()), (400, Some("UNSUPPORTED_BUNDLE")), "{e}");
        assert!(e.to_string().contains("calimero-sdk"), "{e}");
    };
    refused(
        alice
            .packages()
            .bundle_put(core.clone())
            .await
            .map(|b| b.hash)
            .unwrap_err(),
    );
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[4; 32]);
    refused(
        alice
            .packages()
            .upload(
                mpk_declaring("com.test.core", "0.1.0", &core, &publisher, &[]),
                Some(&home_org(&alice).await),
            )
            .await
            .unwrap_err(),
    );
    assert!(
        alice
            .packages()
            .list(None, None)
            .await
            .map(wire)
            .unwrap()
            .to_string()
            .find("com.test.core")
            .is_none(),
        "no package was recorded"
    );
    // The same node takes the component.
    let ok = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let _app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &ok })))
        .await
        .map(|a| a.app_id)
        .unwrap();
}

/// A component the engine refuses at `POST /bundles` is a
/// `400 BAD_BUNDLE` (a core module is `400 UNSUPPORTED_BUNDLE`,
/// [`a_core_module_bundle_is_refused_as_an_sdk_0_12_app`]).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_component_upload_is_a_400() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    // A component's header (layer 1) and nothing a component needs after it.
    let mut broken = b"\0asm\x0d\0\x01\0".to_vec();
    broken.extend_from_slice(&[0; 16]);
    let e = alice
        .packages()
        .bundle_put(broken)
        .await
        .map(|b| b.hash)
        .unwrap_err();
    let status = match &e {
        calimero_client::Error::Api { status, .. } => *status,
        other => panic!("{other:?}"),
    };
    assert_eq!((status, e.code()), (400, Some("BAD_BUNDLE")), "{e}");
}

/// A read-only member's call to any method but a view is refused
/// before it runs, so it burns no fuel uncounted; a view still answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_read_only_members_call_is_refused_before_it_runs() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = new_org(&alice, "Docs").await;
    join_org(&alice, &mut a, &bob, &org, "member").await;
    let bob_id = s(bob.auth().me().await.map(wire).unwrap(), "accountId");
    let team = s(
        alice
            .orgs()
            .team_create(&org, "Team", TeamJoin::Everyone, None)
            .await
            .map(wire)
            .unwrap(),
        "teamId",
    );
    let _ok = alice
        .orgs()
        .team_set_member(
            &org,
            &team,
            typed(json!({ "account": bob_id, "role": "readOnly" })),
            Some(&mut a),
        )
        .await
        .unwrap();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps().create(typed(json!({ "name": "kv", "bundle": &bundle, "org": org, "grants": [{ "kind": "team", "team": team }] })))
        .await.map(|a| a.app_id)
        .unwrap();
    let runs = |u: &Value| usage_totals(u).0;
    let before = runs(&app_usage(&alice, &app).await);

    // `stamp` writes nothing, but it is not a view: it does not run for him.
    let err = bob
        .apps()
        .call(&app, "stamp", Some(json!({})), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("FORBIDDEN"), "{err}");
    // A view called through /intents still answers.
    let len = bob
        .apps()
        .call(&app, "len", Some(json!({})), None, None, None)
        .await
        .unwrap();
    assert_eq!(len.result, json!(0));
    assert_eq!(runs(&app_usage(&alice, &app).await), before);
    // Alice (no read-only row) runs it.
    let _r = alice
        .apps()
        .call(&app, "stamp", Some(json!({})), None, None, None)
        .await
        .unwrap();
}
