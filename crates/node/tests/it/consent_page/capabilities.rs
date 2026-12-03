//! Capabilities: a release's capability card, member capabilities set in one approval,
//! carried by an invite, and lost with the membership.

use super::*;

/// A package's capability card is readable before any app of it exists: by
/// an account that sees the release (the signed manifest's facts and the
/// service component's ABI, verbatim), and by a session bound to the package
/// even for an account that sees no release of it; any other account, and an
/// unknown version, are told there is no such version.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_versions_capabilities_are_readable_before_an_app_exists() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, _alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let (bob, bob_key) = signed_up(&c, 0, "bob").await;
    let (_carol, carol_key) = signed_up(&c, 0, "carol").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let wasm = kv_wasm();
    let (mpk, manifest_hash) = release(
        "1.0.0",
        &wasm,
        &publisher,
        &Declares {
            outbound: &["https://metrics.example/", "https://api.example/v1/"],
            ..Declares::default()
        },
    );
    let mpk_hash = hex::encode(calimero_identity::sha256(&mpk));
    let _ = alice.packages().upload(mpk, None).await.unwrap();
    let path = format!("packages/{PACKAGE}/1.0.0/capabilities");

    let card = get(&alice, &path).await.unwrap();
    let abi = calimero_node::component::embedded_abi(&wasm).expect("the fixture embeds an ABI");
    assert!(abi["methods"].as_object().is_some_and(|m| !m.is_empty()));
    assert_eq!(
        card,
        json!({
            "package": PACKAGE,
            "version": "1.0.0",
            "service": null,
            "bundle": hex::encode(calimero_identity::sha256(&wasm)),
            "mpk": mpk_hash,
            "manifestHash": manifest_hash,
            "signer": calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes()),
            "name": "Notes",
            "author": "Example",
            "outbound": ["https://api.example/v1/", "https://metrics.example/"],
            "secrets": {},
            "secretBindings": [],
            "uses": {},
            "abi": abi,
            "destinations": ["https://api.example/v1/", "https://metrics.example/"],
            "members": {},
        })
    );

    // Bob shares no organization with the installer: no such version.
    let e = get(&bob, &path).await.unwrap_err();
    assert_eq!(status(&e), 404, "{e}");
    assert!(e.to_string().contains("no such package version"), "{e}");
    let e = get(&alice, &format!("packages/{PACKAGE}/9.9.9/capabilities"))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 404, "{e}");
    assert!(e.to_string().contains("no such package version"), "{e}");

    // Bob in the package's own frontend: a session bound to it sees what Bob sees.
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let in_app = c.client(1);
    let mut in_app_passkey = SoftAuthenticator::with_key(&bob_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut in_app_passkey).await.unwrap();
    assert_eq!(status(&get(&in_app, &path).await.unwrap_err()), 404);

    // Carol, bound to another package's frontend, sees nothing of this one.
    let (other, _) = release_of(
        "com.test.other",
        "1.0.0",
        &wasm,
        &publisher,
        &Declares::default(),
    );
    let _ = alice.packages().upload(other, None).await.unwrap();
    let other_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label("com.test.other")
    );
    let elsewhere = c.client(1);
    let mut elsewhere_passkey = SoftAuthenticator::with_key(&carol_key, "localhost", &other_origin);
    let _s = elsewhere.sign_in(&mut elsewhere_passkey).await.unwrap();
    let e = get(&elsewhere, &path).await.unwrap_err();
    assert_eq!(status(&e), 404, "{e}");
    assert!(e.to_string().contains("no such package version"), "{e}");
}

/// A member who saw a release through the installer's organization stops
/// seeing it once removed from that organization.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_removed_from_the_org_loses_the_capability_card() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_key) = signed_up(&c, 0, "alice").await;
    let (amy, _amy_key) = signed_up(&c, 1, "amy").await;
    let org = alice
        .orgs()
        .create("acme", None, None)
        .await
        .unwrap()
        .org_id;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let (mpk, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let _ = alice.packages().upload(mpk, None).await.unwrap();
    let path = format!("packages/{PACKAGE}/1.0.0/capabilities");
    assert_eq!(status(&get(&amy, &path).await.unwrap_err()), 404);
    let invite = alice
        .orgs()
        .invite_create(
            &org,
            typed(json!({ "role": "member" })),
            Some(&mut alice_key),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _joined = amy.orgs().invite_redeem(&invite).await.unwrap();
    assert_eq!(get(&amy, &path).await.unwrap()["version"], "1.0.0");

    let _removed = alice
        .orgs()
        .remove_member(&org, &account_of(&amy).await, Some(&mut alice_key))
        .await
        .unwrap();
    let e = get(&amy, &path).await.unwrap_err();
    assert_eq!(status(&e), 404, "{e}");
    assert!(e.to_string().contains("no such package version"), "{e}");
}

/// An app's frontend sets its new organization's member defaults in the same
/// approval that creates it (`createOrg { capabilities }`): the page says in
/// words what members can do, the step-up commits to the bits, and the
/// organization exists with them. Absent, nothing changes; the plain
/// `POST /orgs` takes the same field.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_frontend_creates_an_organization_with_member_capabilities_in_one_approval() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let _ = alice.packages().upload(v1, None).await.unwrap();
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    let in_app = c.client(1);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();

    let create = |subject: Value| ask(&in_app, &back, "createOrg", subject);
    let wanted = 0b111; // create apps, invite people, join open teams
    assert_eq!(
        status_of(create(json!({ "name": "x", "capabilities": -1 })).await),
        400,
        "bits are an unsigned number"
    );
    assert_eq!(
        status_of(create(json!({ "name": "x", "capabilities": 1 << 20 })).await),
        400,
        "a bit no capability has"
    );
    let e = post(
        &alice,
        "orgs",
        json!({ "name": "x", "capabilities": 1 << 20 }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 400, "{e}");
    assert_eq!(e.code(), Some("UNKNOWN_CAPABILITIES"), "{e}");
    let made = create(json!({ "name": "calimero", "capabilities": wanted }))
        .await
        .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    assert_eq!(model["capabilities"]["bits"], wanted, "{model}");
    let points = model["points"].to_string();
    assert!(
        points.contains("Members can create apps, invite people and join open teams."),
        "{points}"
    );
    let mut alice_page = SoftAuthenticator::with_key(&alice_in_app, "localhost", &origin(&url));
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(
        args,
        json!({
            "name": "calimero", "appTeam": PACKAGE, "capabilities": wanted,
            "__method": "__create_org"
        })
    );
    let id = made["requestId"].as_str().unwrap();
    let result = get(&in_app, &format!("consent/{id}/result")).await.unwrap();
    let org = result["outcome"]["orgId"].as_str().unwrap().to_owned();
    let o = get_until(&alice, &format!("orgs/{org}"), |o| {
        o["defaultCapabilities"] == wanted
    })
    .await;
    assert_eq!(o["defaultCapabilities"], wanted, "{o}");

    // Absent: the page names no capabilities and the default is a new org's.
    let made = create(json!({ "name": "plain" })).await.unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    assert!(page.model().await.get("capabilities").is_none());
    let ((_, done), args) = page.approve(&c, &mut alice_page).await;
    assert!(args.get("capabilities").is_none(), "{args} {done}");
    let id = made["requestId"].as_str().unwrap();
    let result = get(&in_app, &format!("consent/{id}/result")).await.unwrap();
    let org = result["outcome"]["orgId"].as_str().unwrap();
    let o = get_until(&alice, &format!("orgs/{org}"), |o| o["name"] == "plain").await;
    assert_eq!(o["defaultCapabilities"], 4, "{o}");

    // The plain route, unbound session.
    let made = post(
        &alice,
        "orgs",
        json!({ "name": "direct", "capabilities": 3 }),
    )
    .await
    .unwrap();
    let direct = format!("orgs/{}", made["orgId"].as_str().unwrap());
    let o = get_until(&alice, &direct, |o| o["name"] == "direct").await;
    assert_eq!(o["defaultCapabilities"], 3, "{o}");
}

/// A refused request's status, from [`ask`]'s answer.
fn status_of(r: Result<Value, u16>) -> u16 {
    r.expect_err("the request is refused")
}

/// An invite made on the page carries capabilities: the page says in words
/// what whoever joins can do (the joiner's page too), the step-up commits to
/// the bits, and the member gets exactly them. Nobody below admin hands out
/// a capability they lack, on the page or on the plain route.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_invite_carries_capabilities_to_the_member_who_joins_with_it() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let (bob, bob_key) = signed_up(&c, 2, "bob").await;
    let (carol, carol_key) = signed_up(&c, 2, "carol").await;
    let carol_id = account_of(&carol).await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let _ = alice.packages().upload(v1, None).await.unwrap();
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    let in_app = c.client(1);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    let bob_in_app = c.client(1);
    let mut bob_in_app_passkey = SoftAuthenticator::with_key(&bob_key, "localhost", &app_origin);
    let _s = bob_in_app.sign_in(&mut bob_in_app_passkey).await.unwrap();

    let org = post(&alice, "orgs", json!({ "name": "acme" }))
        .await
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let granted = 0b11; // create apps, invite people

    let made = ask(
        &in_app,
        &back,
        "createInvite",
        json!({ "org": org, "role": "member", "capabilities": granted }),
    )
    .await
    .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    assert_eq!(model["invite"]["capabilities"], granted, "{model}");
    assert!(
        model["points"]
            .to_string()
            .contains("Whoever joins can create apps and invite people."),
        "{model}"
    );
    let mut alice_page = SoftAuthenticator::with_key(&alice_in_app, "localhost", &origin(&url));
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["capabilities"], granted, "{args}");
    let result = get(&in_app, &format!("consent/{id}/result")).await.unwrap();
    let token = result["outcome"]["token"].as_str().unwrap().to_owned();

    let made = ask(
        &bob_in_app,
        &back,
        "acceptInvite",
        json!({ "token": token }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    assert!(
        model["points"]
            .to_string()
            .contains("You can create apps and invite people."),
        "{model}"
    );
    let mut bob_page = SoftAuthenticator::with_key(&bob_in_app_passkey, "localhost", &origin(&url));
    let ((code, done), _) = page.approve(&c, &mut bob_page).await;
    assert_eq!(code, 200, "{done}");
    let o = get_until(&alice, &format!("orgs/{org}"), |o| {
        o["capabilities"].get(&bob_id).is_some()
    })
    .await;
    assert_eq!(o["capabilities"][&bob_id], granted, "{o}");

    // A bit no capability has is refused, on the page and on the route.
    let unknown = json!({ "role": "member", "capabilities": 1 << 20 });
    let e = post(&alice, &format!("orgs/{org}/invites"), unknown.clone())
        .await
        .unwrap_err();
    assert_eq!(status(&e), 400, "{e}");
    assert_eq!(e.code(), Some("UNKNOWN_CAPABILITIES"), "{e}");
    let e = post(
        &in_app,
        "consent/requests",
        json!({
            "kind": "createInvite",
            "subject": { "org": org, "role": "member", "capabilities": 1 << 20 },
            "returnTo": back,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 400, "{e}");
    assert_eq!(e.code(), Some("UNKNOWN_CAPABILITIES"), "{e}");

    // Bob holds create-apps and invite, nothing else: he grants no more.
    let over = granted | 0b1000; // and manage members
    let invites = format!("orgs/{org}/invites");
    let e = post(
        &bob,
        &invites,
        json!({ "role": "member", "capabilities": over }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    assert_eq!(e.code(), Some("CANNOT_GRANT_UNHELD"), "{e}");
    let e = post(
        &bob_in_app,
        "consent/requests",
        json!({
            "kind": "createInvite",
            "subject": { "org": org, "role": "member", "capabilities": over },
            "returnTo": back,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    assert_eq!(e.code(), Some("CANNOT_GRANT_UNHELD"), "{e}");
    let made = ask(
        &bob_in_app,
        &back,
        "createInvite",
        json!({ "org": org, "role": "member", "capabilities": 1 }),
    )
    .await
    .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let url = made["url"].as_str().unwrap().to_owned();
    let ((code, done), _) = Page::new(&url).approve(&c, &mut bob_page).await;
    assert_eq!(code, 200, "{done}");
    let token = get(&bob_in_app, &format!("consent/{id}/result"))
        .await
        .unwrap()["outcome"]["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Alice strips Bob's capabilities before anyone redeems his invite: it
    // grants no more than he could now, on the page and in the log.
    let _ = approved(
        &c,
        &in_app,
        &back,
        "setCapabilities",
        json!({ "org": org, "account": bob_id, "capabilities": 0 }),
        &mut alice_page,
    )
    .await;
    let _o = get_until(&alice, &format!("orgs/{org}"), |o| {
        o["capabilities"][&bob_id] == 0
    })
    .await;
    let carol_in_app = c.client(1);
    let mut carol_in_app_passkey =
        SoftAuthenticator::with_key(&carol_key, "localhost", &app_origin);
    let _s = carol_in_app
        .sign_in(&mut carol_in_app_passkey)
        .await
        .unwrap();
    let made = ask(
        &carol_in_app,
        &back,
        "acceptInvite",
        json!({ "token": token }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let mut carol_page =
        SoftAuthenticator::with_key(&carol_in_app_passkey, "localhost", &origin(&url));
    let ((code, done), _) = Page::new(&url).approve(&c, &mut carol_page).await;
    assert_eq!(code, 200, "{done}");
    let o = get_until(&alice, &format!("orgs/{org}"), |o| {
        o["members"].get(&carol_id).is_some()
    })
    .await;
    assert_eq!(o["capabilities"][&carol_id], 0, "clamped to Bob's: {o}");
}
