//! Secrets: a deployment's and an instance's own, and where each may go.

use super::*;

/// A deployment's managers set a value of a secret the release it offers declares: every
/// instance created from it sends that value, only to the secret's declared host, until the
/// instance sets its own, which wins; clearing either falls back (the deployment's, then the
/// operator's). Which value went out is told by its length in the echo (`secretBytes`), never
/// the value. A non-manager, a manager of another deployment, an undeclared name and a
/// malformed one or value are refused, and no answer of any route here carries a value.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deployments_secret_reaches_its_instances_unless_they_set_their_own() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const PACKAGE: &str = "com.calimero.deployed-echo";
    const OPERATORS: &str = "operators-value";
    const DEPLOYMENTS: &str = "the-deployments-value";
    const OWN: &str = "own-value";
    const CLUSTER_OPERATORS: &str = "the-cluster-operators-value";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[23; 32]);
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
                    value: OPERATORS.to_owned(),
                    packages: vec![PACKAGE.to_owned()],
                    signers: vec![signer.clone()],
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
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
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
            &home_org(&alice).await,
            PACKAGE,
            Some(typed(json!("manifest"))),
            Some(false),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap();
    let d = alice
        .deployments()
        .create("labs", typed(json!({ "account": alice_id })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let theirs = bob
        .deployments()
        .create(
            "bobs",
            typed(json!({ "account": bob_id })),
            Some(&mut bob_pk),
        )
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut answers: Vec<Value> = Vec::new();

    // Nothing offered yet: no release of it declares the name.
    let e = alice
        .deployments()
        .secret_set(&d, "ECHO_KEY", DEPLOYMENTS, Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UNDECLARED_SECRET"), "{e}");
    answers.push(
        alice
            .deployments()
            .offer(&d, "echo", PACKAGE, "0.1.0", Some(&mut pk))
            .await
            .map(wire)
            .unwrap(),
    );
    let app = alice
        .apps()
        .create(AppCreateRequest {
            name: Some("deployed".to_owned()),
            deployment: Some(d.clone()),
            package: Some(PACKAGE.to_owned()),
            ..AppCreateRequest::default()
        })
        .await
        .unwrap()
        .app_id;
    let mut round = 0;
    let source = |listed: &Value| listed["secrets"]["ECHO_KEY"]["source"].clone();

    // No value set anywhere but the operator's.
    assert_eq!(
        echoed_secret(&alice, &app, &mut round).await,
        json!([OPERATORS.len()])
    );

    // Refused: a stranger, a manager of another deployment, an undeclared or
    // malformed name, an empty or oversized value.
    let e = bob
        .deployments()
        .secret_set(&d, "ECHO_KEY", "bobs", Some(&mut bob_pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let e = alice
        .deployments()
        .secret_set(&theirs, "ECHO_KEY", "x", Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let e = alice
        .deployments()
        .secret_set(&d, "OTHER", "x", Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UNDECLARED_SECRET"), "{e}");
    let e = alice
        .deployments()
        .secret_set(&d, "echo_key", "x", Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_SECRET"), "{e}");
    let e = alice
        .deployments()
        .secret_set(&d, "ECHO_KEY", "", Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_SECRET"), "{e}");
    let e = alice
        .deployments()
        .secret_set(&d, "ECHO_KEY", &"x".repeat(4097), Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_SECRET"), "{e}");
    assert!(bob.deployments().secrets(&d).await.is_err());

    // Set by the deployment's manager: answered by fingerprint, and sent.
    let set = alice
        .deployments()
        .secret_set(&d, "ECHO_KEY", DEPLOYMENTS, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(set["setBy"], json!(format!("account:{alice_id}")), "{set}");
    let listed = alice.deployments().secrets(&d).await.map(wire).unwrap();
    let row = &listed["secrets"]["ECHO_KEY"];
    assert_eq!(row["set"], json!(true), "{listed}");
    assert_eq!(row["apps"], json!(["echo"]), "{listed}");
    assert_eq!(row["fingerprint"], set["fingerprint"]);
    let instance = alice.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(source(&instance), json!("deployment"), "{instance}");
    assert!(
        instance["secrets"]["ECHO_KEY"].get("fingerprint").is_none(),
        "{instance}"
    );
    answers.extend([set, listed, instance]);
    assert_eq!(
        echoed_secret(&alice, &app, &mut round).await,
        json!([DEPLOYMENTS.len()])
    );

    // The instance's own value wins; cleared, the deployment's is back.
    answers.push(
        alice
            .apps()
            .secret_set(&app, "ECHO_KEY", OWN, Some(&mut pk))
            .await
            .map(wire)
            .unwrap(),
    );
    let instance = alice.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(source(&instance), json!("app"), "{instance}");
    answers.push(instance);
    assert_eq!(
        echoed_secret(&alice, &app, &mut round).await,
        json!([OWN.len()])
    );
    let _ = alice
        .apps()
        .secret_clear(&app, "ECHO_KEY", Some(&mut pk))
        .await
        .unwrap();
    assert_eq!(
        echoed_secret(&alice, &app, &mut round).await,
        json!([DEPLOYMENTS.len()])
    );

    // Cleared by the manager (not by a stranger): the operator's again.
    let e = bob
        .deployments()
        .secret_clear(&d, "ECHO_KEY", Some(&mut bob_pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    answers.push(
        alice
            .deployments()
            .secret_clear(&d, "ECHO_KEY", Some(&mut pk))
            .await
            .map(wire)
            .unwrap(),
    );
    let e = alice
        .deployments()
        .secret_clear(&d, "ECHO_KEY", Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let instance = alice.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(source(&instance), json!("cluster"), "{instance}");
    let listed = alice.deployments().secrets(&d).await.map(wire).unwrap();
    assert_eq!(
        listed["secrets"]["ECHO_KEY"]["set"],
        json!(false),
        "{listed}"
    );
    answers.extend([instance, listed]);
    assert_eq!(
        echoed_secret(&alice, &app, &mut round).await,
        json!([OPERATORS.len()])
    );

    // Set again: no read anywhere answers the value.
    let _ = alice
        .deployments()
        .secret_set(&d, "ECHO_KEY", DEPLOYMENTS, Some(&mut pk))
        .await
        .unwrap();
    answers.extend([
        alice.deployments().secrets(&d).await.map(wire).unwrap(),
        alice.deployments().get(&d).await.map(wire).unwrap(),
        alice.deployments().list().await.map(wire).unwrap(),
        alice.deployments().orgs(&d).await.map(wire).unwrap(),
        alice.apps().secrets(&app).await.map(wire).unwrap(),
        alice.apps().get(&app).await.map(wire).unwrap(),
    ]);

    // A secret of the cluster operator's covering the release is the only instance-level
    // source of the name: the own and the deployment's values are kept but unused, granted
    // or not, and the node's value is the fallback.
    let _ = alice
        .apps()
        .secret_set(&app, "ECHO_KEY", OWN, Some(&mut pk))
        .await
        .unwrap();
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let put = async |path: &str, body: Value| {
        ops.transport()
            .approved(
                Request::new(Method::PUT, path).json(body),
                None,
                Some(&common::operator_sign),
            )
            .await
            .unwrap()
    };
    let scope = json!({ "value": CLUSTER_OPERATORS, "packages": [PACKAGE],
        "signers": [signer], "hosts": [HOST] });
    let _ = put("ops/secrets/ECHO_KEY", scope).await;
    let instance = alice.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(source(&instance), json!("cluster"), "{instance}");
    assert_eq!(
        instance["secrets"]["ECHO_KEY"]["managed"], true,
        "{instance}"
    );
    assert_eq!(
        echoed_secret(&alice, &app, &mut round).await,
        json!([OPERATORS.len()])
    );
    let _ = put(&format!("ops/secrets/ECHO_KEY/grants/app:{app}"), json!({})).await;
    let instance = alice.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(source(&instance), json!("operator"), "{instance}");
    assert_eq!(
        echoed_secret(&alice, &app, &mut round).await,
        json!([CLUSTER_OPERATORS.len()])
    );
    let _ = common::ops_signed_delete(&ops, "ops/secrets/ECHO_KEY")
        .await
        .unwrap();
    let instance = alice.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(source(&instance), json!("app"), "{instance}");
    assert_eq!(
        echoed_secret(&alice, &app, &mut round).await,
        json!([OWN.len()])
    );
    answers.push(instance);
    for answer in &answers {
        let text = answer.to_string();
        assert!(
            !text.contains(DEPLOYMENTS) && !text.contains(OWN) && !text.contains(CLUSTER_OPERATORS),
            "{text}"
        );
    }
}

/// `wasm` with a custom section `name` holding `payload` appended: another WASM (another
/// hash) that runs the same.
fn with_custom_section(wasm: &[u8], name: &str, payload: &[u8]) -> Vec<u8> {
    fn leb(mut n: usize, out: &mut Vec<u8>) {
        loop {
            let byte = u8::try_from(n & 0x7f).unwrap();
            n >>= 7;
            if n == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }
    let mut body = Vec::new();
    leb(name.len(), &mut body);
    body.extend_from_slice(name.as_bytes());
    body.extend_from_slice(payload);
    let mut out = wasm.to_vec();
    out.push(0);
    leb(body.len(), &mut out);
    out.extend_from_slice(&body);
    out
}

/// A deployment's secrets reach only the code it offers, because only its developer decides
/// which release its instances run. A customer whose instance came from a deployment installs
/// a package of their own (their own signer) declaring the same secret name for a host of its
/// choosing, approves it in their own organization and tries to move the instance onto it:
/// refused `409 OUTSIDE_DEPLOYMENT` before any passkey is asked for, as are a raw bundle and
/// a release of the offered package the deployment does not offer. Once the developer offers
/// a newer release, the owner moves to it, and the instance keeps sending the deployment's
/// value from the code the developer shipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deployments_secret_never_reaches_a_package_it_does_not_offer() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const PACKAGE: &str = "com.calimero.offered-echo";
    const THEIRS: &str = "com.example.customers-echo";
    const DEPLOYMENTS: &str = "the-developers-value";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[29; 32]);
    let customer_key = ed25519_dalek::SigningKey::from_bytes(&[31; 32]);
    let settings = calimero_outbound::OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        testing: Some(calimero_outbound::OutboundTestSettings {
            echo: true,
            turnstile: false,
            secrets: std::collections::BTreeMap::new(),
        }),
        ..calimero_outbound::OutboundSettings::default()
    };
    let service = calimero_outbound::OutboundService::from_settings(&settings).unwrap();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();

    // The developer installs a release of PACKAGE declaring ECHO_KEY, offers it and sets
    // the secret's value; two more releases follow once the customer approved its outbound
    // (an approval reads the latest release, which the customer must read).
    let release_echo = |version: &'static str| {
        alice.packages().upload(
            mpk_with_secrets(
                PACKAGE,
                version,
                &kv_wasm(),
                &publisher,
                &[PREFIX],
                Some(&[("ECHO_KEY", HOST)]),
            ),
            None,
        )
    };
    let _ = release_echo("0.1.0").await.unwrap();
    let d = alice
        .deployments()
        .create("labs", typed(json!({ "account": alice_id })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .deployments()
        .offer(&d, "echo", PACKAGE, "0.1.0", Some(&mut pk))
        .await
        .unwrap();
    let _ = alice
        .deployments()
        .secret_set(&d, "ECHO_KEY", DEPLOYMENTS, Some(&mut pk))
        .await
        .unwrap();

    // The customer's instance from the deployment, its outbound approved in their org.
    let bobs_org = home_org(&bob).await;
    let app = bob
        .apps()
        .create(AppCreateRequest {
            name: Some("from-labs".to_owned()),
            deployment: Some(d.clone()),
            package: Some(PACKAGE.to_owned()),
            ..AppCreateRequest::default()
        })
        .await
        .unwrap()
        .app_id;
    for package in [PACKAGE, THEIRS] {
        if package == THEIRS {
            // The customer's own package, signed by their own key, declaring the same
            // name (for a host of its choosing: the echo answers any `.test` host). Its
            // WASM is their own (a WASM belongs to one signer): here the fixture with a
            // custom section of theirs, which changes its hash and nothing it does.
            let _ = bob
                .packages()
                .upload(
                    mpk_with_secrets(
                        THEIRS,
                        "0.1.0",
                        &with_custom_section(&kv_wasm(), "customer", b"theirs"),
                        &customer_key,
                        &[PREFIX],
                        Some(&[("ECHO_KEY", HOST)]),
                    ),
                    None,
                )
                .await
                .unwrap();
        }
        let _ = bob
            .orgs()
            .outbound_approval(
                &bobs_org,
                package,
                Some(typed(json!("manifest"))),
                Some(false),
                Some(&mut bob_pk),
            )
            .await
            .unwrap();
    }
    for version in ["0.2.0", "0.3.0"] {
        let _ = release_echo(version).await.unwrap();
    }
    let mut round = 0;
    assert_eq!(
        echoed_secret(&bob, &app, &mut round).await,
        json!([DEPLOYMENTS.len()])
    );

    // Onto the customer's own package: refused, so the developer's value never reaches it.
    match bob
        .apps()
        .upgrade(
            &app,
            typed(json!({ "package": THEIRS, "version": "0.1.0" })),
            Some(&mut bob_pk),
        )
        .await
    {
        Err(e) => assert_eq!(e.code(), Some("OUTSIDE_DEPLOYMENT"), "{e}"),
        Ok(up) => {
            let sent = echoed_secret(&bob, &app, &mut round).await;
            panic!(
                "the instance moved to {THEIRS} ({up:?}), and its request carried the deployment's value: secretBytes {sent}"
            );
        }
    }
    // A raw bundle names no release the deployment offers.
    let bundle = bob.apps().get(&app).await.map(wire).unwrap()["bundle"]
        .as_str()
        .unwrap()
        .to_owned();
    let e = bob
        .apps()
        .upgrade(&app, typed(json!({ "bundle": bundle })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OUTSIDE_DEPLOYMENT"), "{e}");
    // Nor does a release of the offered package the developer has not offered.
    let e = bob
        .apps()
        .upgrade(&app, typed(json!({ "version": "0.2.0" })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OUTSIDE_DEPLOYMENT"), "{e}");

    // The developer offers 0.2.0: the owner accepts it, and 0.3.0 stays out of reach.
    let _ = alice
        .deployments()
        .offer(&d, "echo", PACKAGE, "0.2.0", Some(&mut pk))
        .await
        .unwrap();
    let up = bob
        .apps()
        .upgrade(
            &app,
            typed(json!({ "version": "0.2.0" })),
            Some(&mut bob_pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let e = bob
        .apps()
        .upgrade(&app, typed(json!({ "version": "0.3.0" })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OUTSIDE_DEPLOYMENT"), "{e}");
    let got = bob.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(got["release"]["version"], json!("0.2.0"), "{got}");
    assert_eq!(
        echoed_secret(&bob, &app, &mut round).await,
        json!([DEPLOYMENTS.len()])
    );
}

/// A deployment offering an app whose release references (`uses`) a package that declares a
/// secret holds a value of it, though it does not offer that package: the console lists the
/// release that declares it and the offered app that reaches it, and a name nothing it
/// reaches declares is refused. An app the instance creates, carrying the deployment, sends
/// the deployment's value to the host its own release declares.
///
/// Members do not carry their instance's deployment on this tree yet, and `CreateApp` takes
/// a deployment's instance only on a bundle it offers: the member is recorded here as such a
/// member would be, on the WASM both releases ship (installed first in the used package, so
/// its runs are that release's).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deployment_sets_a_secret_its_offers_use_and_their_apps_send_it() {
    use calimero_node::system::SystemCmd;
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const USED: &str = "com.calimero.used-echo";
    const NOTES: &str = "com.calimero.used-notes";
    const OPERATORS: &str = "operators-value";
    const DEPLOYMENTS: &str = "the-deployments-own-value";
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
                    value: OPERATORS.to_owned(),
                    packages: vec![USED.to_owned()],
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
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .packages()
        .upload(
            mpk_with_secrets(
                USED,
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
        .packages()
        .upload(
            mpk_using(
                NOTES,
                "0.1.0",
                &kv_wasm(),
                &publisher,
                &[],
                json!({ "echo": { "package": USED, "range": "^0.1", "version": "0.1.0" } }),
            ),
            None,
        )
        .await
        .unwrap();
    let _ = alice
        .orgs()
        .outbound_approval(
            &home_org(&alice).await,
            USED,
            Some(typed(json!("manifest"))),
            Some(false),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap();
    let d = alice
        .deployments()
        .create("labs", typed(json!({ "account": alice_id })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .deployments()
        .offer(&d, "notes", NOTES, "0.1.0", Some(&mut pk))
        .await
        .unwrap();

    // Declared by the release `notes` uses, not by one the deployment offers.
    let set = alice
        .deployments()
        .secret_set(&d, "ECHO_KEY", DEPLOYMENTS, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert!(!set.to_string().contains(DEPLOYMENTS), "{set}");
    let e = alice
        .deployments()
        .secret_set(&d, "OTHER", "x", Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UNDECLARED_SECRET"), "{e}");
    let listed = alice.deployments().secrets(&d).await.map(wire).unwrap();
    let row = &listed["secrets"]["ECHO_KEY"];
    assert_eq!(row["set"], json!(true), "{listed}");
    assert_eq!(row["apps"], json!(["notes"]), "{listed}");
    assert_eq!(
        row["declaredBy"],
        json!([{ "package": USED, "version": "0.1.0" }]),
        "{listed}"
    );
    assert_eq!(row["fingerprint"], set["fingerprint"], "{listed}");
    assert!(!listed.to_string().contains(DEPLOYMENTS), "{listed}");

    // An instance from the deployment creates the app its release uses.
    let made = alice
        .apps()
        .create(AppCreateRequest {
            name: Some("notes".to_owned()),
            deployment: Some(d.clone()),
            package: Some(NOTES.to_owned()),
            ..AppCreateRequest::default()
        })
        .await
        .map(wire)
        .unwrap();
    let member_id = made["links"]["echo"].as_str().unwrap().to_owned();
    let node = &c.nodes[0].as_ref().unwrap().node;
    let mut member = node
        .sys(|s| s.apps.records.get(&member_id).cloned())
        .expect("the member's record");
    member.app_id = format!("{member_id}-carried");
    member.name = "notes.echo-carried".to_owned();
    member.group = 0;
    member.deployment = Some(d.clone());
    member.release = None;
    let carried = member.app_id.clone();
    let baked_org = node.org_of(&member.org).map(Box::new);
    let _ = node
        .sys_write(&SystemCmd::CreateApp {
            app: Box::new(member),
            org: baked_org,
            unit_offer: None,
        })
        .await
        .unwrap();
    let mut round = 0;
    assert_eq!(
        echoed_secret(&alice, &carried, &mut round).await,
        json!([DEPLOYMENTS.len()])
    );
}

/// A deployment's secrets read nothing of a release its owner may not use: Mallory's own
/// package `uses` Acme's private vault, and her deployment of it lists and takes the vault's
/// secret exactly as it would were the vault not installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deployments_secrets_never_name_a_used_release_its_owner_may_not_use() {
    const HOST: &str = "echo.outbound.test";
    let acme_key = ed25519_dalek::SigningKey::from_bytes(&[95; 32]);
    let evil_key = ed25519_dalek::SigningKey::from_bytes(&[96; 32]);
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (mallory, mut m) = signed_up(&c, 1, "mallory").await;
    let _acme = new_org(&alice, "Acme").await;
    let _evil = new_org(&mallory, "Evil").await;
    let vault = "com.acme.secretvault";
    let _ = alice
        .packages()
        .upload(
            mpk_with_secrets(
                vault,
                "2.3.4",
                &variant(&kv_wasm(), vault),
                &acme_key,
                &["https://echo.outbound.test/v1/"],
                Some(&[("VAULT_TOKEN", HOST)]),
            ),
            None,
        )
        .await
        .unwrap();
    let probe = "com.evil.probe";
    let _ = mallory
        .packages()
        .upload(
            mpk_using(
                probe,
                "0.1.0",
                &variant(&kv_wasm(), probe),
                &evil_key,
                &[],
                json!({ "probe": { "package": vault, "range": "*" } }),
            ),
            None,
        )
        .await
        .unwrap();
    let d = own_deployment(&mallory, &mut m).await;
    let _ = mallory
        .deployments()
        .offer(&d, "probe", probe, "0.1.0", Some(&mut m))
        .await
        .unwrap();
    all_applied(&c).await;

    let listed = mallory.deployments().secrets(&d).await.map(wire).unwrap();
    assert_eq!(listed["secrets"], json!({}), "{listed}");
    let used = mallory
        .deployments()
        .secret_set(&d, "VAULT_TOKEN", "x", Some(&mut m))
        .await
        .unwrap_err();
    let unknown = mallory
        .deployments()
        .secret_set(&d, "NO_SUCH_NAME", "x", Some(&mut m))
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), Some("UNDECLARED_SECRET"), "{unknown}");
    assert_eq!(
        used.to_string().replace("VAULT_TOKEN", "NO_SUCH_NAME"),
        unknown.to_string()
    );
}

/// An instance's owner sets its own value of a secret its release declares: no operator
/// bound one here, so the action that names it fails until the owner sets it, then reaches
/// the echo host with it (redacted in what comes back). The value is never answered, only
/// its fingerprint; a name the release does not declare, an empty value and a stranger are
/// refused; clearing it goes back to the operator's (none).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_owner_sets_its_instances_own_secret_and_it_goes_only_where_declared() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const PACKAGE: &str = "com.calimero.owns-echo";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[19; 32]);
    let settings = calimero_outbound::OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        testing: Some(calimero_outbound::OutboundTestSettings {
            echo: true,
            turnstile: false,
            secrets: std::collections::BTreeMap::new(),
        }),
        ..calimero_outbound::OutboundSettings::default()
    };
    let service = calimero_outbound::OutboundService::from_settings(&settings).unwrap();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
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
            &home_org(&alice).await,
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
        .create(typed(json!({ "name": "owned", "package": PACKAGE })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let enrich = || async {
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
    };

    // Nothing set, nothing bound by the operator: the request never leaves.
    let listed = alice.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(
        listed["secrets"]["ECHO_KEY"]["source"],
        json!("cluster"),
        "{listed}"
    );
    enrich().await;
    let failures = eventually(&alice, &app, "actionFailures", json!({}), |f| {
        f["enrich"].is_string()
    })
    .await;
    assert!(
        failures["enrich"].as_str().unwrap().contains("ECHO_KEY"),
        "{failures}"
    );

    // Refused: an undeclared name, an empty value, a stranger.
    let e = alice
        .apps()
        .secret_set(&app, "OTHER", "x", Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let e = alice
        .apps()
        .secret_set(&app, "ECHO_KEY", "", Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_SECRET"), "{e}");
    assert!(bob
        .apps()
        .secret_set(&app, "ECHO_KEY", "bobs", Some(&mut bob_pk))
        .await
        .is_err());

    // Set with the owner's passkey: answered by fingerprint only, and used.
    let set = alice
        .apps()
        .secret_set(&app, "ECHO_KEY", "owners-own-key", Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    let listed = alice.apps().secrets(&app).await.map(wire).unwrap();
    let row = &listed["secrets"]["ECHO_KEY"];
    assert_eq!(row["source"], json!("app"), "{listed}");
    assert_eq!(row["fingerprint"], set["fingerprint"]);
    assert!(!listed.to_string().contains("owners-own-key"), "{listed}");
    enrich().await;
    let got = eventually(&alice, &app, "enrichment", json!({ "key": "acme" }), |v| {
        v.is_string()
    })
    .await;
    let got = got.as_str().unwrap();
    assert!(got.starts_with("200 "), "{got}");
    assert!(
        got.contains("[redacted]") && !got.contains("owners-own-key"),
        "{got}"
    );

    // Cleared: the operator's again.
    let _ = alice
        .apps()
        .secret_clear(&app, "ECHO_KEY", Some(&mut pk))
        .await
        .unwrap();
    let listed = alice.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(
        listed["secrets"]["ECHO_KEY"]["source"],
        json!("cluster"),
        "{listed}"
    );
}

/// The cluster operator's secret is set, read and cleared only over the Ops API, with the ops
/// token and the operator's signature: no token, an account's session, or the token alone
/// (`428`) sets nothing. Its answers carry a fingerprint, never the value, and an instance it
/// is not granted to gets no value from it: the request still never leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_operator_secret_needs_the_operator_and_reaches_no_instance_it_does_not_grant() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const PACKAGE: &str = "com.calimero.operator-echo";
    const VALUE: &str = "the-operators-cluster-value";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[25; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes());
    let settings = calimero_outbound::OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        testing: Some(calimero_outbound::OutboundTestSettings {
            echo: true,
            ..calimero_outbound::OutboundTestSettings::default()
        }),
        ..calimero_outbound::OutboundSettings::default()
    };
    let service = calimero_outbound::OutboundService::from_settings(&settings).unwrap();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let path = "ops/secrets/ECHO_KEY";
    let body =
        json!({ "value": VALUE, "packages": [PACKAGE], "signers": [signer], "hosts": [HOST] });
    let put = || Request::new(Method::PUT, path).json(body.clone());

    let e = c.client(0).transport().json(put()).await.unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let e = alice.transport().json(put()).await.unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let e = ops.transport().json(put()).await.unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    let e = ops
        .transport()
        .json(Request::new(Method::GET, path))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");

    let set = ops
        .transport()
        .approved(put(), None, Some(&common::operator_sign))
        .await
        .unwrap();
    assert_eq!(set["fingerprint"].as_str().map(str::len), Some(16), "{set}");
    assert_eq!(set["grants"], json!([]), "{set}");
    let one = ops
        .transport()
        .json(Request::new(Method::GET, path))
        .await
        .unwrap();
    let all = ops
        .transport()
        .json(Request::new(Method::GET, "ops/secrets"))
        .await
        .unwrap();
    assert_eq!(all["secrets"]["ECHO_KEY"], one, "{all}");
    for answer in [&set, &one, &all] {
        assert!(!answer.to_string().contains(VALUE), "{answer}");
    }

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
            &home_org(&alice).await,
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
        .create(typed(json!({ "name": "ungranted", "package": PACKAGE })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let listed = alice.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(
        listed["secrets"]["ECHO_KEY"]["source"],
        json!("cluster"),
        "{listed}"
    );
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
    let failures = eventually(&alice, &app, "actionFailures", json!({}), |f| {
        f["enrich"].is_string()
    })
    .await;
    assert!(
        failures["enrich"].as_str().unwrap().contains("ECHO_KEY"),
        "{failures}"
    );

    let e = alice
        .transport()
        .json(Request::new(Method::DELETE, path).json(json!({})))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let cleared = common::ops_signed_delete(&ops, path).await.unwrap();
    assert_eq!(cleared, json!({ "name": "ECHO_KEY" }));
    let e = ops
        .transport()
        .json(Request::new(Method::GET, path))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
}

/// Granted over the Ops API, the cluster operator's value goes out with the requests of the
/// instances it grants: an organization's every instance, or one instance alone. Revoked, out
/// of the binding's host, or in another organization, the node's own value goes instead and
/// the listing says `cluster`. Scoped to a release, it is the only instance-level source of
/// the name, granted or not: the instance's own value is kept but unused (`managed`), and
/// setting one is refused until the operator clears its secret. A release out of its scope
/// keeps its own value. No answer here, nor what the app kept of its requests, carries a value.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_operator_secret_reaches_the_instances_its_grants_name() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const PACKAGE: &str = "com.calimero.granted-echo";
    const LOOSE: &str = "com.calimero.ungoverned-echo";
    const OWN: &str = "the-owners-own";
    const OPERATORS: &str = "the-operators-granted-value";
    const NODES: &str = "nodes-value";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[26; 32]);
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
                    value: NODES.to_owned(),
                    packages: vec![PACKAGE.to_owned(), LOOSE.to_owned()],
                    signers: vec![signer.clone()],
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
    let home = home_org(&alice).await;
    let other = alice
        .orgs()
        .create("other org", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let packages = [
        mpk_with_secrets(
            PACKAGE,
            "0.1.0",
            &kv_wasm(),
            &publisher,
            &[PREFIX],
            Some(&[("ECHO_KEY", HOST)]),
        ),
        mpk_with_secrets(
            LOOSE,
            "0.1.0",
            &kv_wasm(),
            &publisher,
            &[PREFIX],
            Some(&[("ECHO_KEY", HOST)]),
        ),
    ];
    for mpk in packages {
        let _ = alice.packages().upload(mpk, Some(&home)).await.unwrap();
    }
    for (org, package) in [(&home, PACKAGE), (&other, PACKAGE), (&home, LOOSE)] {
        let _ = alice
            .orgs()
            .outbound_approval(
                org,
                package,
                Some(typed(json!("manifest"))),
                Some(false),
                Some(&mut pk),
            )
            .await
            .map(wire)
            .unwrap();
    }
    let create = |name: &str, package: &str, org: &str| AppCreateRequest {
        name: Some(name.to_owned()),
        package: Some(package.to_owned()),
        org: Some(org.to_owned()),
        ..AppCreateRequest::default()
    };
    let mut apps = Vec::new();
    for request in [
        create("granted", PACKAGE, &home),
        create("elsewhere", PACKAGE, &other),
        create("loose", LOOSE, &home),
    ] {
        apps.push(alice.apps().create(request).await.unwrap().app_id);
    }
    let [app, elsewhere, loose] = &apps[..] else {
        unreachable!()
    };
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let mut answers: Vec<Value> = Vec::new();
    let mut put = async |path: &str, body: Value| {
        let answer = ops
            .transport()
            .approved(
                Request::new(Method::PUT, path).json(body),
                None,
                Some(&common::operator_sign),
            )
            .await
            .unwrap();
        answers.push(answer.clone());
        answer
    };
    let scoped = |hosts: &[&str]| json!({ "value": OPERATORS, "packages": [PACKAGE], "signers": [signer], "hosts": hosts });
    let mut round = 0;
    let source = async |app: &str| {
        let listed = alice.apps().secrets(app).await.map(wire).unwrap();
        listed["secrets"]["ECHO_KEY"]["source"].clone()
    };

    // Each owner's own value, set before the operator's secret.
    for instance in [app, loose] {
        let _ = alice
            .apps()
            .secret_set(instance, "ECHO_KEY", OWN, Some(&mut pk))
            .await
            .unwrap();
        assert_eq!(
            echoed_secret(&alice, instance, &mut round).await,
            json!([OWN.len()])
        );
    }

    // Set and granted to nobody: the node's value, the own one kept but unused, and out of
    // its scope the own value as before.
    let _ = put("ops/secrets/ECHO_KEY", scoped(&[HOST])).await;
    let listed = alice.apps().secrets(app).await.map(wire).unwrap();
    assert_eq!(
        listed["secrets"]["ECHO_KEY"]["source"], "cluster",
        "{listed}"
    );
    assert_eq!(listed["secrets"]["ECHO_KEY"]["managed"], true, "{listed}");
    assert!(
        listed["secrets"]["ECHO_KEY"].get("fingerprint").is_none(),
        "{listed}"
    );
    let listed = alice.apps().secrets(loose).await.map(wire).unwrap();
    assert_eq!(listed["secrets"]["ECHO_KEY"]["source"], "app", "{listed}");
    assert!(
        listed["secrets"]["ECHO_KEY"].get("managed").is_none(),
        "{listed}"
    );
    assert_eq!(
        echoed_secret(&alice, loose, &mut round).await,
        json!([OWN.len()])
    );
    let e = alice
        .apps()
        .secret_set(app, "ECHO_KEY", OWN, None)
        .await
        .unwrap_err();
    assert_eq!(
        e.code(),
        Some("SECRET_MANAGED"),
        "refused before a step-up: {e}"
    );
    assert_eq!(
        echoed_secret(&alice, app, &mut round).await,
        json!([NODES.len()])
    );

    // Granted to its organization: every instance there, the managed one too, never another
    // organization's.
    let grant_org = format!("ops/secrets/ECHO_KEY/grants/org:{home}");
    let granted = put(&grant_org, json!({})).await;
    assert_eq!(
        granted["grants"],
        json!([format!("org:{home}")]),
        "{granted}"
    );
    assert_eq!(put(&grant_org, json!({})).await, granted, "granted again");
    assert_eq!(source(app).await, json!("operator"));
    assert_eq!(
        echoed_secret(&alice, app, &mut round).await,
        json!([OPERATORS.len()])
    );
    assert_eq!(source(loose).await, json!("app"));
    assert_eq!(source(elsewhere).await, json!("cluster"));
    assert_eq!(
        echoed_secret(&alice, elsewhere, &mut round).await,
        json!([NODES.len()])
    );

    // Revoked: the next request carries the node's value.
    let revoked = common::ops_signed_delete(&ops, &grant_org).await.unwrap();
    assert_eq!(revoked["grants"], json!([]), "{revoked}");
    assert_eq!(source(app).await, json!("cluster"));
    assert_eq!(
        echoed_secret(&alice, app, &mut round).await,
        json!([NODES.len()])
    );

    // Granted to the one instance alone.
    let _ = put(&format!("ops/secrets/ECHO_KEY/grants/app:{app}"), json!({})).await;
    assert_eq!(
        echoed_secret(&alice, app, &mut round).await,
        json!([OPERATORS.len()])
    );
    let grants = ops
        .transport()
        .json(Request::new(Method::GET, "ops/secrets/ECHO_KEY/grants"))
        .await
        .unwrap();
    assert_eq!(grants, json!({ "grants": [format!("app:{app}")] }));

    // Scoped to another host than the binding's: not the run's, so the node's goes.
    let _ = put("ops/secrets/ECHO_KEY", scoped(&["other.example.com"])).await;
    assert_eq!(source(app).await, json!("cluster"));
    assert_eq!(
        echoed_secret(&alice, app, &mut round).await,
        json!([NODES.len()])
    );
    let _ = put("ops/secrets/ECHO_KEY", scoped(&[HOST])).await;
    let kept = echo_answer(&alice, app, &mut round).await;

    let e = ops
        .transport()
        .json(Request::new(Method::PUT, "ops/secrets/ECHO_KEY/grants/app:nope").json(json!({})))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("REJECTED"), "{e}");
    let e = ops
        .transport()
        .json(
            Request::new(Method::PUT, format!("ops/secrets/NONE/grants/app:{app}")).json(json!({})),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let e = ops
        .transport()
        .json(Request::new(Method::PUT, "ops/secrets/echo_key").json(scoped(&[HOST])))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_SECRET"), "{e}");

    answers.extend([
        ops.transport()
            .json(Request::new(Method::GET, "ops/secrets/ECHO_KEY"))
            .await
            .unwrap(),
        ops.transport()
            .json(Request::new(Method::GET, "ops/secrets"))
            .await
            .unwrap(),
        grants,
        revoked,
        alice.apps().secrets(app).await.map(wire).unwrap(),
        json!(kept),
    ]);

    // Cleared: the instance's own value is the run's again.
    let _ = common::ops_signed_delete(&ops, "ops/secrets/ECHO_KEY")
        .await
        .unwrap();
    let listed = alice.apps().secrets(app).await.map(wire).unwrap();
    assert_eq!(listed["secrets"]["ECHO_KEY"]["source"], "app", "{listed}");
    assert!(
        listed["secrets"]["ECHO_KEY"].get("managed").is_none(),
        "{listed}"
    );
    assert_eq!(
        echoed_secret(&alice, app, &mut round).await,
        json!([OWN.len()])
    );
    answers.push(listed);
    for answer in &answers {
        let text = answer.to_string();
        assert!(!text.contains(OPERATORS) && !text.contains(OWN), "{text}");
    }
}

/// A signed change names the version its `428` named: when another change landed since, it
/// is refused `409 OPERATOR_SECRET_VERSION` before its signature is judged, and the next
/// `428` names the version to sign.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_operator_secret_change_signed_for_an_outdated_version_is_refused_as_stale() {
    let c = Cluster::start(3).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let signer = calimero_bundle::derive_signer_id_did_key(&[27; 32]);
    let body = |value: &str| {
        json!({ "value": value, "packages": ["com.calimero.stale"], "signers": [signer],
            "hosts": ["echo.outbound.test"] })
    };
    let put = |name: &str, body: Value| {
        Request::new(Method::PUT, format!("ops/secrets/{name}")).json(body)
    };

    let asked = ops
        .transport()
        .json(put("FIRST_KEY", body("first-value")))
        .await
        .unwrap_err();
    assert_eq!(asked.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{asked}");
    let details = asked.details().unwrap().clone();
    let args: Value = serde_json::from_str(details["args"].as_str().unwrap()).unwrap();
    let version = args["version"].clone();
    assert_eq!(version, json!(1), "{details}");
    let _landed = ops
        .transport()
        .approved(
            put("OTHER_KEY", body("other-value")),
            None,
            Some(&common::operator_sign),
        )
        .await
        .unwrap();

    let message = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        details["message"].as_str().unwrap(),
    )
    .unwrap();
    let mut stale = body("first-value");
    stale["version"] = version;
    stale["operatorProof"] = json!({ "nonce": details["nonce"],
        "signature": hex::encode(common::operator_sign(&message)) });
    let e = ops
        .transport()
        .json(put("FIRST_KEY", stale.clone()))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SECRET_VERSION"), "{e}");
    let _version = stale.as_object_mut().unwrap().remove("version");
    let e = ops
        .transport()
        .json(put("FIRST_KEY", stale))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_REQUEST"), "{e}");

    let set = ops
        .transport()
        .approved(
            put("FIRST_KEY", body("first-value")),
            None,
            Some(&common::operator_sign),
        )
        .await
        .unwrap();
    assert_eq!(set["name"], json!("FIRST_KEY"), "{set}");
}

/// Runs action `method` of `app` (`enrich`, or `enrichMetered` reporting `amount` of
/// `tokens_in:m`) on a fresh key: `Ok(the echo's secretBytes)` once its enrichment is written,
/// `Err(reason)` once its failure is.
async fn enrich_spending(
    cl: &Client,
    app: &str,
    method: &str,
    amount: u64,
    round: &mut u32,
) -> Result<Value, String> {
    *round += 1;
    let key = format!("spend{round}");
    let _set = cl
        .apps()
        .call(
            app,
            "set",
            Some(json!({ "key": key, "value": "acme.com" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let failures = |v: &Value| v[method].clone();
    let before = failures(&eventually(cl, app, "actionFailures", json!({}), |_| true).await);
    let args = if method == "enrich" {
        json!({ "key": key })
    } else {
        json!({ "key": key, "unit": "tokens_in:m", "amount": amount.to_string() })
    };
    let _started = cl
        .apps()
        .call(app, method, Some(args), None, None, None)
        .await
        .unwrap();
    let (got, failed) = crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the action ends",
        || async {
            let got = eventually(cl, app, "enrichment", json!({ "key": key }), |_| true).await;
            let failed =
                failures(&eventually(cl, app, "actionFailures", json!({}), |_| true).await);
            if got.is_string() || failed != before {
                Ok((got, failed))
            } else {
                Err((got, failed))
            }
        },
    )
    .await;
    match got {
        Value::String(got) => {
            let echo: Value = serde_json::from_str(&got[4..]).unwrap();
            Ok(echo["secretBytes"].clone())
        }
        _ => Err(failed.as_str().unwrap().to_owned()),
    }
}

/// The operator's ceiling on a granted secret: an organization whose instance's action
/// reported past a unit limit gets its next request refused `SecretLimitReached`, naming the
/// limit and never the value, and nothing goes out; another organization is unaffected, and
/// its instance, whose app reports no usage at all, is stopped by the node's own count of the
/// requests it sent. The ops route answers what each grantee spent this month once the nodes
/// logged it, and no answer carries the value.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_operator_secret_stops_at_its_ceiling_for_the_grantee_that_reached_it() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const PACKAGE: &str = "com.calimero.ceiling-echo";
    const OPERATORS: &str = "the-operators-metered-value";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[28; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes());
    let settings = calimero_outbound::OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        testing: Some(calimero_outbound::OutboundTestSettings {
            echo: true,
            turnstile: false,
            secrets: std::collections::BTreeMap::new(),
        }),
        ..calimero_outbound::OutboundSettings::default()
    };
    let service = calimero_outbound::OutboundService::from_settings(&settings).unwrap();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let home = home_org(&alice).await;
    let other = alice
        .orgs()
        .create("other org", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mpk = mpk_with_secrets(
        PACKAGE,
        "0.1.0",
        &kv_wasm(),
        &publisher,
        &[PREFIX],
        Some(&[("ECHO_KEY", HOST)]),
    );
    let _ = alice.packages().upload(mpk, Some(&home)).await.unwrap();
    let mut apps = Vec::new();
    for org in [&home, &other] {
        let _ = alice
            .orgs()
            .outbound_approval(
                org,
                PACKAGE,
                Some(typed(json!("manifest"))),
                Some(false),
                Some(&mut pk),
            )
            .await
            .map(wire)
            .unwrap();
        let request = AppCreateRequest {
            name: Some("ceiling".to_owned()),
            package: Some(PACKAGE.to_owned()),
            org: Some(org.clone()),
            ..AppCreateRequest::default()
        };
        apps.push(alice.apps().create(request).await.unwrap().app_id);
    }
    let [metered, quiet] = &apps[..] else {
        unreachable!()
    };
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let mut answers: Vec<Value> = Vec::new();
    let mut put = async |path: &str, body: Value| {
        let answer = ops
            .transport()
            .approved(
                Request::new(Method::PUT, path).json(body),
                None,
                Some(&common::operator_sign),
            )
            .await
            .unwrap();
        answers.push(answer.clone());
        answer
    };
    let limits = json!({ "requests": 2, "units": { "tokens_in:*": 100 } });
    let set = put(
        "ops/secrets/ECHO_KEY",
        json!({ "value": OPERATORS, "packages": [PACKAGE], "signers": [signer],
            "hosts": [HOST], "limits": limits }),
    )
    .await;
    assert_eq!(set["limits"], limits, "{set}");
    for org in [&home, &other] {
        let _ = put(&format!("ops/secrets/ECHO_KEY/grants/org:{org}"), json!({})).await;
    }
    let mut round = 0;

    // Under the ceiling the operator's value goes out; the action reports 150 units after it.
    let sent = enrich_spending(&alice, metered, "enrichMetered", 150, &mut round).await;
    assert_eq!(sent, Ok(json!([OPERATORS.len()])));
    // Past the unit limit: refused before anything is attached or sent.
    let refused = enrich_spending(&alice, metered, "enrichMetered", 0, &mut round)
        .await
        .unwrap_err();
    assert!(refused.contains("SecretLimitReached"), "{refused}");
    assert!(
        refused.contains("100 of tokens_in:* a month for its organization"),
        "{refused}"
    );
    assert!(!refused.contains(OPERATORS), "{refused}");

    // Another organization is unaffected; its app reports nothing, and the node's count of the
    // requests it sent stops it at two.
    for _ in 0..2 {
        let sent = enrich_spending(&alice, quiet, "enrich", 0, &mut round).await;
        assert_eq!(sent, Ok(json!([OPERATORS.len()])));
    }
    let refused = enrich_spending(&alice, quiet, "enrich", 0, &mut round)
        .await
        .unwrap_err();
    assert!(
        refused.contains("SecretLimitReached") && refused.contains("2 requests a month"),
        "{refused}"
    );
    assert!(!refused.contains(OPERATORS), "{refused}");

    // Logged within a flush, the operator reads each grantee's month.
    let usage = crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the nodes logged what was spent",
        || async {
            let usage = ops
                .transport()
                .json(Request::new(Method::GET, "ops/secrets/ECHO_KEY/usage"))
                .await
                .unwrap();
            let theirs = &usage["grantees"][format!("org:{other}")];
            if theirs["requests"] == json!(2) {
                Ok(usage)
            } else {
                Err(usage)
            }
        },
    )
    .await;
    let ours = &usage["grantees"][format!("org:{home}")];
    assert_eq!(ours["requests"], json!(1), "{usage}");
    assert_eq!(ours["units"]["tokens_in:*"], json!(150), "{usage}");
    assert_eq!(usage["limits"], limits, "{usage}");
    answers.push(usage);
    for answer in &answers {
        assert!(!answer.to_string().contains(OPERATORS), "{answer}");
    }
}

/// A secret's total over everything it reached: three organizations each well under their own
/// limit reach it together, and from then on every one of them is refused
/// `SecretLimitReached` "for this secret", the one that never spent too; the ops route
/// answers the total beside each grantee's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_operator_secrets_total_stops_every_grantee_once_they_reach_it_together() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const PACKAGE: &str = "com.calimero.total-echo";
    const OPERATORS: &str = "the-operators-totalled-value";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[29; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes());
    let settings = calimero_outbound::OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        testing: Some(calimero_outbound::OutboundTestSettings {
            echo: true,
            turnstile: false,
            secrets: std::collections::BTreeMap::new(),
        }),
        ..calimero_outbound::OutboundSettings::default()
    };
    let service = calimero_outbound::OutboundService::from_settings(&settings).unwrap();
    let c = Cluster::start_with(3, |cfg| cfg.outbound.clone_from(&service)).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let mut orgs = vec![home_org(&alice).await];
    for name in ["second org", "third org"] {
        let org = alice
            .orgs()
            .create(name, None, None)
            .await
            .map(wire)
            .unwrap()["orgId"]
            .as_str()
            .unwrap()
            .to_owned();
        orgs.push(org);
    }
    let mpk = mpk_with_secrets(
        PACKAGE,
        "0.1.0",
        &kv_wasm(),
        &publisher,
        &[PREFIX],
        Some(&[("ECHO_KEY", HOST)]),
    );
    let _ = alice.packages().upload(mpk, Some(&orgs[0])).await.unwrap();
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let put = async |path: &str, body: Value| {
        ops.transport()
            .approved(
                Request::new(Method::PUT, path).json(body),
                None,
                Some(&common::operator_sign),
            )
            .await
            .unwrap()
    };
    let limits = json!({ "requests": 10, "total": { "requests": 3 } });
    let _ = put(
        "ops/secrets/ECHO_KEY",
        json!({ "value": OPERATORS, "packages": [PACKAGE], "signers": [signer],
            "hosts": [HOST], "limits": limits }),
    )
    .await;
    let mut apps = Vec::new();
    for org in &orgs {
        let _ = alice
            .orgs()
            .outbound_approval(
                org,
                PACKAGE,
                Some(typed(json!("manifest"))),
                Some(false),
                Some(&mut pk),
            )
            .await
            .map(wire)
            .unwrap();
        let request = AppCreateRequest {
            name: Some("total".to_owned()),
            package: Some(PACKAGE.to_owned()),
            org: Some(org.clone()),
            ..AppCreateRequest::default()
        };
        apps.push(alice.apps().create(request).await.unwrap().app_id);
        let _ = put(&format!("ops/secrets/ECHO_KEY/grants/org:{org}"), json!({})).await;
    }
    let mut round = 0;

    // Two requests from the first organization and one from the second: each far under its
    // own ten, together the total of three.
    for app in [&apps[0], &apps[0], &apps[1]] {
        let sent = enrich_spending(&alice, app, "enrich", 0, &mut round).await;
        assert_eq!(sent, Ok(json!([OPERATORS.len()])));
    }
    // The instances may run on different nodes: once every node logged what it sent, each
    // reads the same total.
    let usage = crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the nodes logged the total",
        || async {
            let usage = ops
                .transport()
                .json(Request::new(Method::GET, "ops/secrets/ECHO_KEY/usage"))
                .await
                .unwrap();
            if usage["total"]["requests"] == json!(3) {
                Ok(usage)
            } else {
                Err(usage)
            }
        },
    )
    .await;
    for app in &apps {
        let refused = enrich_spending(&alice, app, "enrich", 0, &mut round)
            .await
            .unwrap_err();
        assert!(
            refused.contains("SecretLimitReached")
                && refused.contains("3 requests a month for this secret"),
            "{refused}"
        );
        assert!(!refused.contains(OPERATORS), "{refused}");
    }

    assert_eq!(
        usage["grantees"][format!("org:{}", orgs[0])]["requests"],
        json!(2),
        "{usage}"
    );
    assert_eq!(usage["limits"], limits, "{usage}");
    assert!(!usage.to_string().contains(OPERATORS), "{usage}");
}

/// The operator grants its secret to a deployment: every instance created from it gets the
/// value, the members its unit creates with it too, and no instance of the same package
/// created otherwise, whose run falls back to the node's value. A grant to a deployment that
/// does not exist is refused, and deleting the deployment drops its grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_operator_secret_granted_to_a_deployment_reaches_the_instances_made_from_it() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const TOP: &str = "com.calimero.deployment-granted";
    const MEMBER: &str = "com.calimero.deployment-granted-member";
    const OPERATORS: &str = "the-deployments-granted-value";
    const NODES: &str = "nodes-value";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[28; 32]);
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
                    value: NODES.to_owned(),
                    packages: vec![TOP.to_owned(), MEMBER.to_owned()],
                    signers: vec![signer.clone()],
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
    let home = home_org(&alice).await;
    let secrets: &[(&str, &str)] = &[("ECHO_KEY", HOST)];
    let releases = [
        mpk_full(
            MEMBER,
            "0.1.0",
            &variant(&kv_wasm(), "member"),
            &publisher,
            &[PREFIX],
            Some(secrets),
            Value::Null,
        ),
        mpk_full(
            TOP,
            "0.1.0",
            &kv_wasm(),
            &publisher,
            &[PREFIX],
            Some(secrets),
            json!({ "vault": { "package": MEMBER, "range": "^0.1" } }),
        ),
    ];
    for mpk in releases {
        let _ = alice.packages().upload(mpk, Some(&home)).await.unwrap();
    }
    for package in [TOP, MEMBER] {
        let _ = alice
            .orgs()
            .outbound_approval(
                &home,
                package,
                Some(typed(json!("manifest"))),
                Some(false),
                Some(&mut pk),
            )
            .await
            .map(wire)
            .unwrap();
    }
    let d = own_deployment(&alice, &mut pk).await;
    let _ = alice
        .deployments()
        .offer(&d, "top", TOP, "0.1.0", Some(&mut pk))
        .await
        .unwrap();
    let made = from_offer(&alice, &d, TOP).await.unwrap();
    let deployed = made["appId"].as_str().unwrap().to_owned();
    let member = made["links"]["vault"].as_str().unwrap().to_owned();
    let direct = alice
        .apps()
        .create(AppCreateRequest {
            name: Some("direct".to_owned()),
            package: Some(TOP.to_owned()),
            org: Some(home.clone()),
            ..AppCreateRequest::default()
        })
        .await
        .map(wire)
        .unwrap();
    let direct_member = direct["links"]["vault"].as_str().unwrap().to_owned();
    let direct = direct["appId"].as_str().unwrap().to_owned();
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let put = async |path: &str, body: Value| {
        ops.transport()
            .approved(
                Request::new(Method::PUT, path).json(body),
                None,
                Some(&common::operator_sign),
            )
            .await
    };
    let _ = put(
        "ops/secrets/ECHO_KEY",
        json!({ "value": OPERATORS, "packages": [TOP, MEMBER], "signers": [signer],
            "hosts": [HOST] }),
    )
    .await
    .unwrap();
    let mut round = 0;

    // A deployment that does not exist is no grantee.
    let e = put(
        &format!("ops/secrets/ECHO_KEY/grants/deployment:{}", "0".repeat(32)),
        json!({}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Some("REJECTED"), "{e}");

    // Granted to the deployment: its instance and the member its unit made, nothing else.
    let grant = format!("ops/secrets/ECHO_KEY/grants/deployment:{d}");
    let granted = put(&grant, json!({})).await.unwrap();
    assert_eq!(
        granted["grants"],
        json!([format!("deployment:{d}")]),
        "{granted}"
    );
    for (app, value) in [
        (&deployed, OPERATORS),
        (&member, OPERATORS),
        (&direct, NODES),
        (&direct_member, NODES),
    ] {
        assert_eq!(
            echoed_secret(&alice, app, &mut round).await,
            json!([value.len()]),
            "{app}"
        );
    }

    // Deleted once nothing comes from it: its grant goes.
    let _ = alice.apps().delete(&deployed).await.unwrap();
    let _ = alice
        .deployments()
        .withdraw(&d, "top", Some(&mut pk))
        .await
        .unwrap();
    let _ = alice.deployments().delete(&d, Some(&mut pk)).await.unwrap();
    let grants = ops
        .transport()
        .json(Request::new(Method::GET, "ops/secrets/ECHO_KEY/grants"))
        .await
        .unwrap();
    assert_eq!(grants, json!({ "grants": [] }));
}

/// A binding that takes its value only from the deployment (`from: "deployment"`): a
/// customer's instance created from a developer's deployment never sends a value of its own
/// for it. Its owner's value, set while the release bound it without `from`, goes out until
/// the instance moves to the release that says `from`; from then on the deployment's goes,
/// and with none the node operator's, while the owner's is kept, unused and unlisted. Setting
/// one again is refused before any step-up (`SECRET_FROM_DEPLOYMENT`); clearing it is not.
/// The capability card says where the value comes from.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_binding_from_the_deployment_never_sends_the_instances_own_value() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const PACKAGE: &str = "com.calimero.deployment-only-echo";
    const OPERATORS: &str = "operators-value";
    const DEPLOYMENTS: &str = "the-developers-own-value";
    const OWN: &str = "own";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[37; 32]);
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
                    value: OPERATORS.to_owned(),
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
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let release_echo = |version: &'static str, from: Option<calimero_bundle::SecretFrom>| {
        let binding = calimero_bundle::BundleSecret {
            required: true,
            from,
            ..calimero_bundle::BundleSecret::header(
                HOST,
                &["/v1/"],
                "authorization",
                Some("Bearer {}"),
            )
        };
        alice.packages().upload(
            mpk_bound(
                PACKAGE,
                version,
                (&kv_wasm(), None),
                &publisher,
                &[PREFIX],
                Some([("ECHO_KEY".to_owned(), binding)].into()),
                Value::Null,
                (None, None),
            ),
            None,
        )
    };

    // The developer offers 0.1.0 (no `from`) and sets the deployment's value; the customer
    // creates an instance from it in their own organization and sets their own value.
    let _ = release_echo("0.1.0", None).await.unwrap();
    let d = alice
        .deployments()
        .create("labs", typed(json!({ "account": alice_id })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .deployments()
        .offer(&d, "echo", PACKAGE, "0.1.0", Some(&mut pk))
        .await
        .unwrap();
    let _ = alice
        .deployments()
        .secret_set(&d, "ECHO_KEY", DEPLOYMENTS, Some(&mut pk))
        .await
        .unwrap();
    let app = bob
        .apps()
        .create(AppCreateRequest {
            name: Some("from-labs".to_owned()),
            deployment: Some(d.clone()),
            package: Some(PACKAGE.to_owned()),
            ..AppCreateRequest::default()
        })
        .await
        .unwrap()
        .app_id;
    let _ = bob
        .orgs()
        .outbound_approval(
            &home_org(&bob).await,
            PACKAGE,
            Some(typed(json!("manifest"))),
            Some(false),
            Some(&mut bob_pk),
        )
        .await
        .unwrap();
    let _ = bob
        .apps()
        .secret_set(&app, "ECHO_KEY", OWN, Some(&mut bob_pk))
        .await
        .unwrap();
    let mut round = 0;
    assert_eq!(
        echoed_secret(&bob, &app, &mut round).await,
        json!([OWN.len()]),
        "without `from`, the instance's own value wins"
    );

    // 0.2.0 takes the value only from the deployment, and says so on its card.
    let _ = release_echo("0.2.0", Some(calimero_bundle::SecretFrom::Deployment))
        .await
        .unwrap();
    let card = alice
        .packages()
        .capabilities(PACKAGE, "0.2.0", None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        card["secretBindings"],
        json!([
            "sends ECHO_KEY as the Authorization header (Bearer …) to echo.outbound.test \
                under /v1/, its value from the deployment or an operator, never the \
                instance's own"
        ]),
        "{card}"
    );
    assert_eq!(card["secrets"]["ECHO_KEY"]["from"], "deployment", "{card}");
    let _ = alice
        .deployments()
        .offer(&d, "echo", PACKAGE, "0.2.0", Some(&mut pk))
        .await
        .unwrap();
    let up = bob
        .apps()
        .upgrade(
            &app,
            typed(json!({ "version": "0.2.0" })),
            Some(&mut bob_pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");

    // The owner's value is kept but never sent nor listed: the deployment's goes.
    let row = |listed: &Value| listed["secrets"]["ECHO_KEY"].clone();
    let listed = bob.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(row(&listed)["source"], "deployment", "{listed}");
    assert_eq!(row(&listed)["from"], "deployment", "{listed}");
    assert!(row(&listed).get("fingerprint").is_none(), "{listed}");
    assert_eq!(
        echoed_secret(&bob, &app, &mut round).await,
        json!([DEPLOYMENTS.len()])
    );

    // Setting one again is refused before any step-up.
    let e = bob
        .apps()
        .secret_set(&app, "ECHO_KEY", OWN, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("SECRET_FROM_DEPLOYMENT"), "{e}");

    // The deployment's cleared: the node operator's value, never the owner's.
    let _ = alice
        .deployments()
        .secret_clear(&d, "ECHO_KEY", Some(&mut pk))
        .await
        .unwrap();
    let listed = bob.apps().secrets(&app).await.map(wire).unwrap();
    assert_eq!(row(&listed)["source"], "cluster", "{listed}");
    assert_eq!(
        echoed_secret(&bob, &app, &mut round).await,
        json!([OPERATORS.len()])
    );

    // The kept value can still be removed.
    let _ = bob
        .apps()
        .secret_clear(&app, "ECHO_KEY", Some(&mut bob_pk))
        .await
        .unwrap();
    assert_eq!(
        echoed_secret(&bob, &app, &mut round).await,
        json!([OPERATORS.len()])
    );
}
