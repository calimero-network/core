//! Public links an app's frontend asks for on the page (`createPublicLink`,
//! `revokePublicLink`): its package-bound session is refused
//! `/apps/{app}/public-links`, so the person makes and revokes them there.

use calimero_node::system::cluster_version::Feature;

use super::*;

/// The frontend asks the node; terms the route would refuse never get a page,
/// another package's instance answers nothing past `404`, the person sees the
/// label they sign, the token reaches the asking app through the sealed
/// `/result` only, once, and the frontend revokes the link the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_frontend_makes_and_revokes_a_public_link_on_the_page() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let _ = alice.packages().upload(v1, None).await.unwrap();
    let (o1, _) = release_of(
        "com.test.other",
        "1.0.0",
        &kv_wasm(),
        &publisher,
        &Declares::default(),
    );
    let _ = alice.packages().upload(o1, None).await.unwrap();
    let instance = |package: &'static str| {
        let alice = &alice;
        async move {
            alice
                .apps()
                .create(typed(
                    json!({ "name": "forms", "package": package, "version": "1.0.0" }),
                ))
                .await
                .map(wire)
                .unwrap()["appId"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let app = instance(PACKAGE).await;
    let other = instance("com.test.other").await;
    let org = alice.apps().get(&app).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();

    // Alice in the app's own frontend: a session bound to the package.
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    let in_app = c.client(1);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();

    // What the app hits: the route refuses its session.
    let e = post(&in_app, &format!("apps/{app}/public-links"), json!({}))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");

    // Terms the route refuses get no page.
    for bad in [
        json!({ "app": app, "ratePerMinute": 0 }),
        json!({ "app": app, "ratePerMinute": 601 }),
        json!({ "app": app, "label": "two\nlines" }),
        json!({ "app": app, "label": "x".repeat(65) }),
        json!({ "app": app, "expiresAt": 1 }),
    ] {
        assert_eq!(
            refused(&in_app, &back, "createPublicLink", bad.clone()).await,
            400,
            "{bad}"
        );
    }
    // Another package's instance is not there for this frontend, whatever the route's own
    // checks would answer about it (here: the organization's switch is off).
    let mut alice_here = SoftAuthenticator::with_key(&alice_in_app, "localhost", ORIGIN);
    let _off = alice
        .orgs()
        .settings(&org, None, Some(false), None, Some(&mut alice_here))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    while refused(&in_app, &back, "createPublicLink", json!({ "app": app })).await != 409 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the switch never held"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        refused(&in_app, &back, "createPublicLink", json!({ "app": other })).await,
        404
    );
    let _on = alice
        .orgs()
        .settings(&org, None, Some(true), None, Some(&mut alice_here))
        .await
        .unwrap();

    // Made on the page with the person's passkey; the label is on the sheet.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let made = loop {
        match ask(
            &in_app,
            &back,
            "createPublicLink",
            json!({ "app": app, "label": "Survey", "ratePerMinute": 5 }),
        )
        .await
        {
            Ok(made) => break made,
            Err(409) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Err(code) => panic!("{code}"),
        }
    };
    let id = made["requestId"].as_str().unwrap().to_owned();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(model["kind"], "createPublicLink", "{model}");
    assert!(model["points"].to_string().contains("Survey"), "{model}");
    let mut alice_page = SoftAuthenticator::with_key(
        &alice_here,
        "localhost",
        &origin(made["url"].as_str().unwrap()),
    );
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__create_public_link", "{args}");
    assert_eq!(args["label"], "Survey", "{args}");
    // A link that takes no bodies states what links always did.
    assert!(args.get("maxBodyBytes").is_none(), "{args}");
    assert!(model["publicLink"].get("maxBodyBytes").is_none(), "{model}");
    assert!(
        !done.to_string().contains("pl_"),
        "the page's clear answer carries no token: {done}"
    );
    let result = get(&in_app, &format!("consent/{id}/result")).await.unwrap();
    let token = result["outcome"]["token"].as_str().unwrap().to_owned();
    let link = result["outcome"]["link"].as_str().unwrap().to_owned();
    assert_eq!(calimero_client::visitor::link_key(&token), link);
    assert_eq!(args["linkKey"], json!(link), "{args}");
    // Decided once: no second link.
    let (code, again) = page.post("approve", json!({})).await;
    assert_eq!(code, 409, "{again}");
    let listed = get_until(&alice, &format!("apps/{app}/public-links"), |l| {
        l["items"].as_array().is_some_and(|l| !l.is_empty())
    })
    .await;
    assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{listed}");

    // Revoked the same way; a key the instance does not hold gets no page.
    assert_eq!(
        refused(
            &in_app,
            &back,
            "revokePublicLink",
            json!({ "app": other, "link": link })
        )
        .await,
        404
    );
    let (model, args, result) = approved(
        &c,
        &in_app,
        &back,
        "revokePublicLink",
        json!({ "app": app, "link": link }),
        &mut alice_page,
    )
    .await;
    assert_eq!(args["__method"], "__revoke_public_link", "{args}");
    assert!(model["points"][0].to_string().contains("Survey"), "{model}");
    assert_eq!(result["outcome"]["link"], json!(link), "{result}");
    let _ = get_until(&alice, &format!("apps/{app}/public-links"), |l| {
        l["items"].as_array().is_some_and(Vec::is_empty)
    })
    .await;
}

/// A link that takes visitors' bodies, made on the page: below the cluster version that brings
/// `visitorBodies` it gets no page (`409`), nor does a `maxBodyBytes` over 16 MiB (`400`); then
/// the sheet says in plain words how large a file a visitor may send, the passkey signs
/// `maxBodyBytes`, and a visitor of the link the app receives sends a body through it
/// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_frontend_makes_a_link_that_takes_visitors_bodies_on_the_page() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.apps_domain = Some("localhost".into());
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.2"));
    })
    .await;
    let (alice, mut alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let declares = Declares {
        visitor_bodies: true,
        ..Declares::default()
    };
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &declares);
    let _ = alice.packages().upload(v1, None).await.unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "forms", "package": PACKAGE, "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = alice.apps().get(&app).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let _on = alice
        .orgs()
        .settings(&org, None, Some(true), None, Some(&mut alice_key))
        .await
        .unwrap();

    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    let in_app = c.client(1);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    let ten_mib = 10u64 << 20;
    let with_bodies = json!({ "app": app, "label": "Intake", "maxBodyBytes": ten_mib });

    // Below the cluster version that brings `visitorBodies`: no page for a link with bodies,
    // while one without them still gets its page.
    assert_eq!(
        refused(&in_app, &back, "createPublicLink", with_bodies.clone()).await,
        409
    );
    let _plain = ask(&in_app, &back, "createPublicLink", json!({ "app": app }))
        .await
        .unwrap();
    for n in c.nodes.iter().flatten() {
        calimero_node::testing::advertise_cluster_version(&n.node.config.public_url, None);
    }
    crate::public_links::presence::activate(&c, Feature::VisitorBodies).await;

    // Over 16 MiB: the route's terms, so no page.
    assert_eq!(
        refused(
            &in_app,
            &back,
            "createPublicLink",
            json!({ "app": app, "maxBodyBytes": (16u64 << 20) + 1 })
        )
        .await,
        400
    );

    // The sheet names the limit; the passkey signs it.
    let made = ask(&in_app, &back, "createPublicLink", with_bodies)
        .await
        .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert!(
        model["points"]
            .to_string()
            .contains("Visitors may send files up to 10 MiB through this link"),
        "{model}"
    );
    assert_eq!(
        model["publicLink"]["maxBodyBytes"],
        json!(ten_mib),
        "{model}"
    );
    let mut alice_page = SoftAuthenticator::with_key(
        &alice_in_app,
        "localhost",
        &origin(made["url"].as_str().unwrap()),
    );
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__create_public_link", "{args}");
    assert_eq!(args["maxBodyBytes"], json!(ten_mib), "{args}");
    let result = get(&in_app, &format!("consent/{id}/result")).await.unwrap();
    let token = result["outcome"]["token"].as_str().unwrap().to_owned();

    // A visitor of that link sends a body through it.
    let visitor = c.client(2);
    visitor
        .use_visitor(calimero_client::visitor::Visitor::new(&token, [9; 32]))
        .await;
    let kept = visitor
        .call_with_body(
            &app,
            "putVisitorBody",
            &json!({ "keep": true }),
            None,
            vec![7; 1000],
        )
        .await
        .unwrap()
        .result;
    assert!(
        kept.as_str().is_some_and(|k| k.contains(" visitor:")),
        "{kept}"
    );
}

/// Who may not make or revoke the instance's links gets no page for them on its frontend:
/// a plain member (the instance reaches it, its grants are not theirs) and a member removed
/// or gone answer as the route would. A page made for an admin lowered to member before the
/// approval makes no link: approving judges again on fresh state.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn members_who_may_not_make_links_get_no_page_and_no_link() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, mut alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let _ = alice.packages().upload(v1, None).await.unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "forms", "package": PACKAGE, "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = alice.apps().get(&app).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let _on = alice
        .orgs()
        .settings(&org, None, Some(true), None, Some(&mut alice_key))
        .await
        .unwrap();
    let link = alice
        .apps()
        .public_link_create(&app, Some("Survey"), None, None, None, Some(&mut alice_key))
        .await
        .unwrap()
        .link;

    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    // Each joins as `role` and signs in on the app's frontend.
    let mut joined = Vec::new();
    for (i, (name, role)) in [
        ("bob", "member"),
        ("carol", "member"),
        ("dave", "member"),
        ("erin", "admin"),
    ]
    .into_iter()
    .enumerate()
    {
        let (who, key) = signed_up(&c, i % 3, name).await;
        let token = alice
            .orgs()
            .invite_create(&org, typed(json!({ "role": role })), Some(&mut alice_key))
            .await
            .map(wire)
            .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let _r = who.orgs().invite_redeem(&token).await.unwrap();
        let id = account_of(&who).await;
        let in_app = c.client(1);
        let mut on_app = SoftAuthenticator::with_key(&key, "localhost", &app_origin);
        let _s = in_app.sign_in(&mut on_app).await.unwrap();
        joined.push((who, key, id, in_app, on_app));
    }
    let [bob, carol, dave, erin]: [_; 4] = joined.try_into().ok().unwrap();
    let create = json!({ "app": app, "label": "Mine" });
    let revoke = json!({ "app": app, "link": link });

    // A plain member reaches the instance but does not manage its grants: refused, and a
    // link someone else made is not theirs to revoke.
    let _ = get_until(&bob.3, &format!("apps/{app}"), |a| a["appId"] == json!(app)).await;
    assert_eq!(
        refused(&bob.3, &back, "createPublicLink", create.clone()).await,
        403
    );
    assert_eq!(
        refused(&bob.3, &back, "revokePublicLink", revoke.clone()).await,
        404
    );

    // Removed, or gone of their own accord: the instance is not there for them.
    let _ = alice
        .orgs()
        .remove_member(&org, &carol.2, Some(&mut alice_key))
        .await
        .unwrap();
    // The passkey signed last on the frontend: its counter goes on from there.
    let mut dave_key = SoftAuthenticator::with_key(&dave.4, "localhost", ORIGIN);
    let _ = dave
        .0
        .orgs()
        .remove_member(&org, &dave.2, Some(&mut dave_key))
        .await
        .unwrap();
    for gone in [&carol.3, &dave.3] {
        assert_eq!(
            refused(gone, &back, "createPublicLink", create.clone()).await,
            404
        );
        assert_eq!(
            refused(gone, &back, "revokePublicLink", revoke.clone()).await,
            404
        );
    }

    // An admin's page, then the admin is lowered to member before approving.
    let (_, _, erin_id, erin_in_app, _) = erin;
    let made = ask(&erin_in_app, &back, "createPublicLink", create.clone())
        .await
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let _ = alice
        .orgs()
        .set_member(&org, &erin_id, typed(json!("member")), Some(&mut alice_key))
        .await
        .unwrap();
    // Refused before any passkey is asked for.
    let (code, done) = page.post("approve", json!({})).await;
    assert_eq!(code, 403, "{done}");
    let listed = alice
        .apps()
        .public_link_list(&app, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        listed["items"].as_array().map(Vec::len),
        Some(1),
        "only alice's link: {listed}"
    );
}
