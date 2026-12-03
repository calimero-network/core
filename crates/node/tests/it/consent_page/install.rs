//! The install sheet: what an instance creates, where its data can go, and the
//! organizations a release is for.

use super::*;

/// The install sheet: an app's frontend asks to create an instance of its release, and the node's
/// install sheet shows what gets created (the app and the apps its release creates, with their
/// versions), where data can go over the whole unit, and that updates wait for an approval.
/// The person's passkey on the page creates it as `POST /apps` does, and the app reads the new
/// instance from `/result`. A frontend may not ask for another package's instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_install_sheet_shows_what_gets_created_and_where_data_can_go() {
    const AI: &str = "https://inference.near.ai/v1/";
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[37; 32]);
    let (kv, ai) = ("com.test.unit-kv", "com.test.unit-ai");
    for (package, version, d) in [
        (kv, "0.1.0", Declares::default()),
        (
            ai,
            "1.0.0",
            Declares {
                outbound: &[AI],
                ..Declares::default()
            },
        ),
        (
            PACKAGE,
            "1.0.0",
            Declares {
                uses: Some(json!({
                    "store": { "package": kv, "range": "^0.1", "version": "0.1.0" },
                    "ai": { "package": ai, "range": "^1", "version": "1.0.0" },
                })),
                ..Declares::default()
            },
        ),
    ] {
        let (mpk, _) = release_of(package, version, &kv_wasm(), &publisher, &d);
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let org = home_org(&alice).await;
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    let in_app = c.client(1);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();

    // Another package's instance: not this frontend's to ask for.
    let other = refused(
        &in_app,
        &back,
        "install",
        json!({ "package": kv, "version": "0.1.0", "name": "store" }),
    )
    .await;
    assert_eq!(other, 403);

    let made = ask(
        &in_app,
        &back,
        "install",
        json!({ "package": PACKAGE, "version": "1.0.0", "name": "notes", "org": org }),
    )
    .await
    .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    assert_eq!(model["kind"], "install", "{model}");
    assert_eq!(model["title"], "Start using Notes", "{model}");
    let install = &model["install"];
    let creates: Vec<(&str, &str)> = install["creates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["package"].as_str().unwrap(),
                c["version"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        creates,
        vec![(PACKAGE, "1.0.0"), (ai, "1.0.0"), (kv, "0.1.0")],
        "{model}"
    );
    assert_eq!(
        install["destinations"],
        json!(["inference.near.ai"]),
        "{model}"
    );
    assert_eq!(
        install["where"], "This app can send data to: inference.near.ai.",
        "{model}"
    );
    assert_eq!(
        install["updates"][0], "You approve each update. Nothing changes until you do.",
        "{model}"
    );
    assert_eq!(install["policy"]["source"], "default", "{model}");
    let text = model.to_string().to_lowercase();
    assert!(!text.contains("sealed"), "{model}");

    let mut alice_page = SoftAuthenticator::with_key(&alice_in_app, "localhost", &origin(&url));
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__create_instance", "{args}");
    assert_eq!(args["package"], PACKAGE, "{args}");
    assert_eq!(args["version"], "1.0.0", "{args}");
    let result = in_app.get(&format!("consent/{id}/result")).await.unwrap();
    assert_eq!(result["status"], "approved", "{result}");
    assert_eq!(result["kind"], "install", "{result}");
    let notes = result["outcome"]["appId"].as_str().unwrap().to_owned();
    assert!(result["outcome"]["links"]["store"].is_string(), "{result}");
    let made = get_until(&alice, &format!("apps/{notes}"), |a| {
        a["release"]["version"] == "1.0.0"
    })
    .await;
    assert_eq!(made["org"], json!(org), "{made}");
    let egress = get(&alice, &format!("apps/{notes}/egress")).await.unwrap();
    assert_eq!(egress["destinations"], json!([AI]), "{egress}");
}

/// A person in Acme and Globex installs from a frontend that names no organization. A release
/// private to Acme alone is created in Acme with no choice, as a named `org`; one private to
/// both, or the operator's catalog, offers both by name, and the choice reaches the install as
/// `org` under the passkey; no choice, or one they are not in, is refused before the passkey.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_install_sheet_offers_the_organizations_a_release_is_for() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let org = |v: Value| v["orgId"].as_str().unwrap().to_owned();
    let acme = org(alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap());
    let globex = org(alice
        .orgs()
        .create("Globex", None, None)
        .await
        .map(wire)
        .unwrap());
    let bobco = org(bob
        .orgs()
        .create("Bobco", None, None)
        .await
        .map(wire)
        .unwrap());
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[38; 32]);
    let release = |package: &str| {
        release_of(
            package,
            "1.0.0",
            &kv_wasm(),
            &publisher,
            &Declares::default(),
        )
        .0
    };
    let (acme_only, both, catalog) = ("com.test.acme", "com.test.both", "com.test.catalog");
    let _ = alice
        .packages()
        .upload(release(acme_only), Some(acme.as_str()))
        .await
        .unwrap();
    for o in [&acme, &globex] {
        let _ = alice
            .packages()
            .upload(release(both), Some(o.as_str()))
            .await
            .unwrap();
    }
    let _ = ops.ops().package_upload(release(catalog)).await.unwrap();

    // Each sheet's passkey goes on from the last one's counter.
    let (page, mut key) = install_sheet_naming_no_org(&c, &alice_key, acme_only).await;
    let model = page.model().await;
    let install = &model["install"];
    assert_eq!(install["org"], json!(acme), "{model}");
    assert_eq!(install["orgName"], "Acme", "{model}");
    assert!(install["chooseOrg"].is_null(), "{model}");
    assert_eq!(install["privateTo"], "Private to Acme", "{model}");
    assert_eq!(
        model["points"][0], "notes is created for you in Acme: Notes 1.0.0.",
        "{model}"
    );
    let (code, refused) = page.post("approve", json!({ "org": globex })).await;
    assert_eq!(code, 400, "nothing to choose: {refused}");
    let ((code, done), args) = page.approve(&c, &mut key).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["org"], json!(acme), "{args}");
    let app = done["result"]["appId"].as_str().unwrap();
    let made = get(&alice, &format!("apps/{app}")).await.unwrap();
    assert_eq!(made["org"], json!(acme), "{made}");

    let offered = json!([
        { "orgId": acme, "name": "Acme", "point": "notes is created for you in Acme: Notes 1.0.0." },
        { "orgId": globex, "name": "Globex", "point": "notes is created for you in Globex: Notes 1.0.0." },
    ]);
    for (package, private_to) in [
        (both, json!("Private to Acme and Globex")),
        (catalog, Value::Null),
    ] {
        let (page, next) = install_sheet_naming_no_org(&c, &key, package).await;
        key = next;
        let model = page.model().await;
        assert_eq!(model["install"]["chooseOrg"], offered, "{package}: {model}");
        assert!(model["install"]["org"].is_null(), "{package}: {model}");
        assert_eq!(
            model["install"]["privateTo"], private_to,
            "{package}: {model}"
        );
        for (body, code) in [
            (json!({}), "ORG_REQUIRED"),
            (json!({ "org": bobco }), "NOT_FOUND"),
        ] {
            let (status, refused) = page.post("approve", body.clone()).await;
            assert_eq!(
                refused["error"], code,
                "{package} {body}: {status} {refused}"
            );
        }
        let ((code, done), args) = page
            .approve_with(&c, &mut key, json!({ "org": globex }))
            .await;
        assert_eq!(code, 200, "{package}: {done}");
        assert_eq!(
            args["org"],
            json!(globex),
            "the passkey signs the choice: {args}"
        );
        let app = done["result"]["appId"].as_str().unwrap();
        let made = get(&alice, &format!("apps/{app}")).await.unwrap();
        assert_eq!(made["org"], json!(globex), "{package}: {made}");
    }
}

/// An install sheet for `package`, asked for by its frontend signed in as `key`'s account
/// and naming no organization; with the passkey on the page's origin.
async fn install_sheet_naming_no_org(
    c: &Cluster,
    key: &SoftAuthenticator,
    package: &str,
) -> (Page, SoftAuthenticator) {
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(package)
    );
    let in_app = c.client(1);
    let mut in_app_passkey = SoftAuthenticator::with_key(key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut in_app_passkey).await.unwrap();
    let made = ask(
        &in_app,
        &format!("{app_origin}/1.0.0/"),
        "install",
        json!({ "package": package, "version": "1.0.0", "name": "notes" }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page_key = SoftAuthenticator::with_key(&in_app_passkey, "localhost", &origin(&url));
    (Page::new(&url), page_key)
}
