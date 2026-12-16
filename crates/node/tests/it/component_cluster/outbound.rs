//! Actions and outbound requests: approved hosts, the credentials a release binds,
//! and the owner's view of its requests.

use super::*;

/// An action runs on the app's leader outside the log, reads
/// through its app's `allow(action)` view, calls out over `wasi:http` only to a prefix the signed manifest
/// declares and the owner approved (with a secret its manifest binds to a header, which
/// the node attaches and redacts), and
/// writes through a keyed call to an `allow(action)` method no client can call. Its request
/// waits as long as the action's declared wall clock (10 s by default). One that
/// fails (a refused request, an app error) fails for good and `onActionFailed` hears
/// ([Actions](https://calimero-network.github.io/core/protocol/execution/#actions-component-apps)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn actions_run_on_the_leader_and_reach_only_declared_approved_hosts() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const PACKAGE: &str = "com.calimero.v2-kv";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes());
    let settings = calimero_outbound::OutboundSettings {
        enabled: true,
        hosts: vec!["echo.outbound.test".to_owned()],
        testing: Some(calimero_outbound::OutboundTestSettings {
            echo: true,
            turnstile: false,
            secrets: [(
                "ECHO_KEY".to_owned(),
                calimero_outbound::TestSecretSettings {
                    value: "s3cret-value".to_owned(),
                    packages: vec![PACKAGE.to_owned()],
                    signers: vec![signer],
                    hosts: vec!["echo.outbound.test".to_owned()],
                },
            )]
            .into(),
        }),
        ..calimero_outbound::OutboundSettings::default()
    };
    let service = calimero_outbound::OutboundService::from_settings(&settings).unwrap();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let _ = alice
        .packages()
        .upload(
            mpk_with_secrets(
                PACKAGE,
                "0.1.0",
                &kv_wasm(),
                &publisher,
                &[PREFIX],
                Some(&[("ECHO_KEY", "echo.outbound.test")]),
            ),
            None,
        )
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "package": PACKAGE })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "acme", "value": "acme.com" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();

    // Not approved yet: the request is refused, the action fails, onActionFailed hears.
    let started = alice
        .apps()
        .call(
            &app,
            "enrich",
            Some(json!({ "key": "acme" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let id = started.result["actionId"].as_str().unwrap().to_owned();
    let failures = eventually(&alice, &app, "actionFailures", json!({}), |f| {
        f["enrich"].is_string()
    })
    .await;
    let failure = failures["enrich"].as_str().unwrap();
    assert!(failure.starts_with(&id), "{failure}");
    assert!(failure.contains("NotApproved"), "{failure}");

    // Approved: the action calls out and writes what came back through its own call.
    let _ = alice
        .orgs()
        .outbound_approval(
            &home_org(&alice).await,
            PACKAGE,
            Some(typed(json!("manifest"))),
            Some(false),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap();
    let id = alice
        .apps()
        .call(
            &app,
            "startEnrich",
            Some(json!({ "key": "acme" })),
            None,
            None,
            None,
        )
        .await
        .unwrap()
        .result;
    assert!(id.as_str().unwrap().starts_with("a."), "{id}");
    let got = eventually(&alice, &app, "enrichment", json!({ "key": "acme" }), |v| {
        v.is_string()
    })
    .await;
    let got = got.as_str().unwrap();
    assert!(got.starts_with("200 "), "{got}");
    assert!(got.contains("/v1/enrich?v=acme.com"), "{got}");
    // The node attached the bound header; it came back redacted.
    assert!(!got.contains("s3cret-value"), "{got}");
    assert!(
        got.contains(r#""authorization":"Bearer [redacted]""#),
        "{got}"
    );
    assert!(got.contains(r#""timeoutMs":10000"#), "{got}");

    // `#[app::action(wall_secs = 120)]`: its request gets the 120 s too.
    let _r = alice
        .apps()
        .call(
            &app,
            "longEnrich",
            Some(json!({ "key": "long" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let got = eventually(&alice, &app, "enrichment", json!({ "key": "long" }), |v| {
        v.is_string()
    })
    .await;
    assert!(
        got.as_str().unwrap().contains(r#""timeoutMs":120000"#),
        "{got}"
    );

    // No client calls an `allow(action)` method, and a call or view never calls out.
    let e = alice
        .apps()
        .call(
            &app,
            "applyEnrichment",
            Some(json!({ "key": "acme", "value": "forged" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("APP_ERROR"), "{e}");

    // No client reads the `allow(action)` view `enrich` read, not even by naming an action
    // in the body of `/views` or `/intents`.
    let forbidden = |r: Result<Value, calimero_client::Error>| match r {
        Err(calimero_client::Error::Api { code, details, .. })
            if code == "APP_ERROR" && details["code"] == "Forbidden" => {}
        other => panic!("not refused as Forbidden: {other:?}"),
    };
    forbidden(
        alice
            .apps()
            .view(
                &app,
                "enrichSource",
                Some(json!({ "key": "acme" })),
                None,
                None,
            )
            .await
            .map(wire),
    );
    for route in ["views", "intents"] {
        let body = json!({ "method": "enrichSource", "args": { "key": "acme" }, "action": id });
        forbidden(
            alice
                .transport()
                .json(Request::new(Method::POST, format!("apps/{app}/{route}")).json(body))
                .await,
        );
    }

    // Another app's action does not read it either: `allow(action)` admits only the app's own.
    let other = alice
        .apps()
        .create(typed(json!({ "name": "kv-other", "package": PACKAGE })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = alice
        .apps()
        .call(
            &other,
            "enrichFrom",
            Some(json!({ "app": app, "key": "acme" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let failures = eventually(&alice, &other, "actionFailures", json!({}), |f| {
        f["enrichFrom"].is_string()
    })
    .await;
    let failure = failures["enrichFrom"].as_str().unwrap();
    assert!(failure.contains("Forbidden"), "{failure}");

    // An app error fails an action at once, without a retry.
    let _r = alice
        .apps()
        .call(&app, "explode", Some(json!({})), None, None, None)
        .await
        .unwrap();
    let failures = eventually(&alice, &app, "actionFailures", json!({}), |f| {
        f["explode"].is_string()
    })
    .await;
    assert!(
        failures["explode"].as_str().unwrap().contains("BeatFailed"),
        "{failures}"
    );
}

/// A release's credentials are attached by the node where its manifest binds them, and
/// only those: the same action reaches the echo host with `ECHO_KEY` in the bound
/// `Authorization` header (the app's request names no secret), and fails once the running
/// release binds another name, required, that nobody set, though the operator bound
/// `ECHO_KEY` to the package; a release whose secret names a host no outbound prefix
/// covers is refused at install.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_gets_only_the_credentials_it_binds_attached_by_the_node() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes());
    let packages = ["com.calimero.declares-echo", "com.calimero.declares-other"];
    let settings = calimero_outbound::OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        testing: Some(calimero_outbound::OutboundTestSettings {
            echo: true,
            turnstile: false,
            secrets: [(
                "ECHO_KEY".to_owned(),
                calimero_outbound::TestSecretSettings {
                    value: "s3cret-value".to_owned(),
                    packages: packages.iter().map(|p| (*p).to_owned()).collect(),
                    signers: vec![signer],
                    hosts: vec![HOST.to_owned()],
                },
            )]
            .into(),
        }),
        ..calimero_outbound::OutboundSettings::default()
    };
    let service = calimero_outbound::OutboundService::from_settings(&settings).unwrap();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();

    // Naming a host the release does not send to: refused before anything is recorded.
    let e = alice
        .packages()
        .upload(
            mpk_with_secrets(
                "com.calimero.declares-bad",
                "0.1.0",
                &kv_wasm(),
                &publisher,
                &[PREFIX],
                Some(&[("ECHO_KEY", "elsewhere.test")]),
            ),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_SECRETS"), "{e}");
    let mut apps = Vec::new();
    for (package, name) in packages.iter().zip(["ECHO_KEY", "OTHER_KEY"]) {
        let _ = alice
            .packages()
            .upload(
                mpk_with_secrets(
                    package,
                    "0.1.0",
                    &kv_wasm(),
                    &publisher,
                    &[PREFIX],
                    Some(&[(name, HOST)]),
                ),
                None,
            )
            .await
            .unwrap();
        let _ = alice
            .orgs()
            .outbound_approval(
                &home_org(&alice).await,
                package,
                Some(typed(json!("manifest"))),
                Some(false),
                Some(&mut pk),
            )
            .await
            .map(wire)
            .unwrap();
        let app = alice
            .apps()
            .create(typed(json!({ "name": package, "package": package })))
            .await
            .map(wire)
            .unwrap()["appId"]
            .as_str()
            .unwrap()
            .to_owned();
        let _r = alice
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "acme", "value": "acme.com" })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let _r = alice
            .apps()
            .call(
                &app,
                "startEnrich",
                Some(json!({ "key": "acme" })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        apps.push(app);
    }

    // Binds ECHO_KEY to the echo host's Authorization header: attached by the node, one
    // value of its length, and redacted on the way back.
    let got = eventually(
        &alice,
        &apps[0],
        "enrichment",
        json!({ "key": "acme" }),
        |v| v.is_string(),
    )
    .await;
    let got = got.as_str().unwrap();
    assert!(got.starts_with("200 "), "{got}");
    assert!(
        got.contains(r#""authorization":"Bearer [redacted]""#),
        "{got}"
    );
    assert!(got.contains(r#""secretBytes":[12]"#), "{got}");
    assert!(!got.contains("s3cret-value"), "{got}");
    // Binds only OTHER_KEY, required, which nobody set: the request never leaves.
    let failures = eventually(&alice, &apps[1], "actionFailures", json!({}), |f| {
        f["enrich"].is_string()
    })
    .await;
    let failure = failures["enrich"].as_str().unwrap();
    assert!(failure.contains("OTHER_KEY has no value"), "{failure}");
    assert_eq!(
        strong_view(&alice, &apps[1], "enrichment", json!({ "key": "acme" })).await,
        Value::Null
    );
}

/// An instance's outbound audit: its owner reads the requests its runs made, sent
/// and refused, with the host, the path without its query, the secret's name and the
/// sizes, never the secret's value, the query string or a header; a member of its
/// organization who is no admin is refused (403), an outsider learns nothing (404).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_instances_owner_reads_its_outbound_requests_without_values() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const PACKAGE: &str = "com.calimero.audited-echo";
    const VALUE: &str = "s3cret-audited-value";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[29; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes());
    let settings = calimero_outbound::OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        testing: Some(calimero_outbound::OutboundTestSettings {
            echo: true,
            turnstile: false,
            secrets: [(
                "ECHO_KEY".to_owned(),
                calimero_outbound::TestSecretSettings {
                    value: VALUE.to_owned(),
                    packages: vec![PACKAGE.to_owned()],
                    signers: vec![signer],
                    hosts: vec![HOST.to_owned()],
                },
            )]
            .into(),
        }),
        ..calimero_outbound::OutboundSettings::default()
    };
    let service = calimero_outbound::OutboundService::from_settings(&settings).unwrap();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let (carol, _c) = signed_up(&c, 1, "carol").await;
    let (eve, _e) = signed_up(&c, 2, "eve").await;
    let (dave, _d) = signed_up(&c, 2, "dave").await;
    let org = home_org(&alice).await;
    join_org(&alice, &mut pk, &carol, &org, "member").await;
    join_org(&alice, &mut pk, &dave, &org, "admin").await;
    let _ = alice
        .packages()
        .upload(
            mpk_with_secrets(
                PACKAGE,
                "0.1.0",
                &kv_wasm(),
                &publisher,
                &[PREFIX],
                Some(&[("ECHO_KEY", HOST)]),
            ),
            None,
        )
        .await
        .unwrap();
    let _ = alice
        .orgs()
        .outbound_approval(
            &org,
            PACKAGE,
            Some(typed(json!("manifest"))),
            Some(false),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "audited", "package": PACKAGE, "org": org }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    // The app sends `GET .../v1/enrich?v=acme.com`; the node attaches ECHO_KEY in
    // `Authorization: Bearer …` through the release's binding, so the audit lists it.
    let mut round = 0;
    let _sent = echoed_secret(&alice, &app, &mut round).await;

    // The approval revoked (replaced by none): the next request is refused, and recorded as such.
    let _ = alice
        .orgs()
        .outbound_approval(
            &org,
            PACKAGE,
            Some(typed(json!([]))),
            Some(true),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap();
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "late", "value": "acme.com" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let _r = alice
        .apps()
        .call(
            &app,
            "startEnrich",
            Some(json!({ "key": "late" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let failures = eventually(&alice, &app, "actionFailures", json!({}), |f| {
        f["enrich"].is_string()
    })
    .await;
    assert!(
        failures["enrich"].as_str().unwrap().contains("NotApproved"),
        "{failures}"
    );

    let log = alice
        .apps()
        .outbound_log(&app, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(log["partial"], json!(false), "{log}");
    let entries = log["items"].as_array().unwrap();
    let paged = crate::common::paging::check(|cursor, limit| {
        let (apps, app) = (alice.apps(), app.clone());
        async move {
            apps.outbound_log(&app, cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(&paged, entries, "newest first, page by page");
    assert_eq!(
        entries[0]["failure"],
        json!("notApproved"),
        "newest first: {log}"
    );
    let sent = entries
        .iter()
        .find(|e| e["status"] == json!(200))
        .unwrap_or_else(|| panic!("the sent request: {log}"));
    assert_eq!(sent["method"], json!("GET"), "{log}");
    assert_eq!(sent["host"], json!(HOST), "{log}");
    assert_eq!(sent["path"], json!("/v1/enrich"), "{log}");
    assert!(sent.get("failure").is_none(), "{log}");
    assert_eq!(sent["secrets"], json!(["ECHO_KEY"]), "{log}");
    assert_eq!(sent["requestBytes"], json!(0), "{log}");
    assert!(sent["responseBytes"].as_u64().unwrap() > 0, "{log}");
    let text = log.to_string();
    for leak in [
        VALUE,
        "acme.com",
        "v=",
        "?",
        "Bearer",
        "Idempotency",
        "redacted",
    ] {
        assert!(!text.contains(leak), "{leak:?} in {text}");
    }

    // An admin of its organization reads it, from another node; made a member, no
    // longer (judged fresh). A member who is no admin is refused; someone who doesn't
    // reach it learns nothing.
    let theirs = dave
        .apps()
        .outbound_log(&app, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(theirs["items"], log["items"], "{theirs}");
    let dave_id = dave.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = alice
        .orgs()
        .set_member(&org, &dave_id, OrgRole::Member, Some(&mut pk))
        .await
        .unwrap();
    for who in [&dave, &carol] {
        let err = who.apps().outbound_log(&app, None, None).await.unwrap_err();
        assert_eq!(err.code(), Some("FORBIDDEN"), "{err}");
    }
    let err = eve.apps().outbound_log(&app, None, None).await.unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "{err}");
}
