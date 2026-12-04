//! Public links an app's frontend asks for on the page (`createPublicLink`,
//! `revokePublicLink`): its package-bound session is refused
//! `/apps/{app}/public-links`, so the person makes and revokes them there.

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
        .settings(&org, None, Some(false), Some(&mut alice_here))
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
        .settings(&org, None, Some(true), Some(&mut alice_here))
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
        l["links"].as_array().is_some_and(|l| !l.is_empty())
    })
    .await;
    assert_eq!(listed["links"].as_array().unwrap().len(), 1, "{listed}");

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
        l["links"].as_array().is_some_and(Vec::is_empty)
    })
    .await;
}
