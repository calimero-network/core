//! Upgrades on the page: what the components' ABIs change, attached apps outside the new
//! range, and a deployment's offer a customer accepts.

use super::*;

/// An upgrade between two components: the page reads what changes from the
/// `calimero:abi` section each one embeds (methods added, removed and changed,
/// events, timers, the state version), not from an SDK 0.12 schema neither has.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrades_page_names_what_the_components_abis_change() {
    let c = Cluster::start(3).await;
    let (alice, _) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let d = Declares::default();
    let (v1, _) = release("1.0.0", &fixture("apps/fixture-notes-v1"), &publisher, &d);
    let (v2, _) = release("2.0.0", &fixture("apps/fixture-notes-v2"), &publisher, &d);
    let _ = alice.packages().upload(v1, None).await.unwrap();
    let _ = alice.packages().upload(v2, None).await.unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let made = alice
        .consent()
        .page_create(typed(json!({
            "kind": "upgrade",
            "subject": { "app": app, "toVersion": "2.0.0" },
            "returnTo": format!("{ORIGIN}/done"),
        })))
        .await
        .map(wire)
        .unwrap();
    let model = Page::new(made["url"].as_str().unwrap()).model().await;
    let u = &model["upgrade"];
    assert_eq!(u["abi"], json!({ "from": true, "to": true }), "{u}");

    let names = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap_or_else(|| panic!("not a list: {v}"))
            .iter()
            .map(|m| m["name"].as_str().or(m.as_str()).unwrap().to_owned())
            .collect()
    };
    let methods = &u["methods"];
    assert_eq!(
        names(&methods["added"]),
        ["exists", "tidy", "wipe"],
        "{methods}"
    );
    assert_eq!(names(&methods["removed"]), ["remove"], "{methods}");
    assert_eq!(names(&methods["changed"]), ["set"], "{methods}");
    let set = &methods["changed"][0];
    assert_eq!(
        (&set["from"]["confirm"], &set["to"]["confirm"]),
        (&json!(false), &json!(true)),
        "{set}"
    );
    assert_eq!(
        set["to"]["params"],
        json!([["id", "string"], ["title", "string"], ["text", "string"]]),
        "{set}"
    );
    let exists = &methods["added"][0];
    assert_eq!(
        (&exists["kind"], &exists["public"]),
        (&json!("view"), &json!(true)),
        "{exists}"
    );
    assert_eq!(
        methods["added"][2],
        json!({
            "name": "wipe", "kind": "call", "confirm": true, "public": false,
            "publicView": false, "rate": null,
            "allowSystem": false, "allowApps": [], "allowAction": false,
            "params": [["id", "string"]], "returns": null,
        })
    );

    assert_eq!(
        u["events"],
        json!({ "added": ["Wiped"], "removed": [], "kept": ["Changed"] })
    );
    assert_eq!(
        u["timers"],
        json!({ "added": [{ "name": "tidy", "everySecs": 3600 }], "removed": [], "changed": [] })
    );
    assert_eq!(
        u["migration"],
        json!({ "fromStateVersion": 1, "toStateVersion": 2 }),
        "an upgrade is code only: no migration runs"
    );

    // What the person is told first.
    let flags: Vec<&str> = model["attention"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["flag"].as_str().unwrap())
        .collect();
    assert_eq!(
        flags,
        ["newPublic", "stateVersion", "removesFeatures"],
        "{model}"
    );
    assert_eq!(model["attention"][0]["items"], json!(["exists"]));
    assert_eq!(model["attention"][2]["items"], json!(["remove"]));
}

/// An upgrade whose new release takes an attached app in another range warns on the page: an
/// attached app lives on its own, so the approval does not move it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_warns_when_an_attached_app_falls_outside_its_range() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, mut alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[29; 32]);
    let cal = "com.test.attached-cal";
    let uses = |range: &str| Declares {
        uses: Some(json!({ "calendar": { "package": cal, "range": range, "mode": "attach" } })),
        ..Declares::default()
    };
    for (package, version, d) in [
        (cal, "2.0.0", Declares::default()),
        (PACKAGE, "1.0.0", uses("^2")),
        (PACKAGE, "2.0.0", uses("^3")),
    ] {
        let (mpk, _) = release_of(package, version, &kv_wasm(), &publisher, &d);
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let create = |name: &str, package: &str, version: &str| {
        typed(json!({ "name": name, "package": package, "version": version }))
    };
    let notes = alice
        .apps()
        .create(create("notes", PACKAGE, "1.0.0"))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let calendar = alice
        .apps()
        .create(create("calendar", cal, "2.0.0"))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let body: calimero_client::types::AppLinkRequest =
        serde_json::from_value(json!({ "app": calendar })).unwrap();
    let got = alice
        .apps()
        .link(&notes, "calendar", body, Some(&mut alice_key))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(got["inRange"], json!(true), "{got}");

    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let in_app = c.client(1);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    let made = post(
        &in_app,
        "consent/requests",
        json!({ "kind": "upgrade", "subject": { "app": notes, "toVersion": "2.0.0" },
                "returnTo": format!("{app_origin}/1.0.0/") }),
    )
    .await
    .unwrap();
    let model = Page::new(made["url"].as_str().unwrap()).model().await;
    assert_eq!(
        model["upgrade"]["attachedOutOfRange"],
        json!([{ "name": "calendar", "app": calendar, "package": cal,
                 "version": "2.0.0", "range": "^3" }]),
        "{model}"
    );
    let flagged = model["attention"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["flag"] == "attachedOutOfRange")
        .cloned()
        .unwrap_or_else(|| panic!("no warning: {model}"));
    assert_eq!(
        flagged["items"],
        json!([format!("calendar runs {cal} 2.0.0, outside ^3")]),
        "{flagged}"
    );
}

/// An instance from a deployment, upgraded from inside its app: its frontend asks for the
/// release the developer now offers (naming no version, or naming that one), and the
/// customer's owner approves it on the node's page, though they never installed or saw
/// that release. Another version is refused `409 OUTSIDE_DEPLOYMENT`, and a member of the
/// customer's organization, who created the instance, is refused `403` before any page.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_customer_accepts_its_deployments_offer_on_the_page() {
    const CREATE_APP: u64 = 1 << 0;
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (dev, mut dev_pk) = signed_up(&c, 0, "dev").await;
    let _org = dev.orgs().create("dev org", None, None).await.unwrap();
    let (carol, mut carol_key) = signed_up(&c, 1, "carol").await;
    let (bob, bob_key) = signed_up(&c, 2, "bob").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[29; 32]);
    let mut mpks = Vec::new();
    for (version, tag) in [("1.0.0", "v1"), ("1.5.0", "v15"), ("2.0.0", "v2")] {
        let (mpk, _) = release_of(
            PACKAGE,
            version,
            &variant(&kv_wasm(), tag),
            &publisher,
            &Declares::default(),
        );
        let _ = dev.packages().upload(mpk.clone(), None).await.unwrap();
        mpks.push(mpk);
    }
    let dev_id = account_of(&dev).await;
    let d = dev
        .deployments()
        .create(
            "acme",
            typed(json!({ "account": dev_id })),
            Some(&mut dev_pk),
        )
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ok = dev
        .deployments()
        .offer(&d, "notes", PACKAGE, "1.0.0", Some(&mut dev_pk))
        .await
        .unwrap();

    // Carol's organization; bob, a member who may create apps, creates the instance.
    let globex = carol
        .orgs()
        .create("Globex", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    // Globex may own a deployment: it holds a recovery key.
    let key = calimero_identity::recovery::recovery_public(&[8; 32]);
    let _ok = carol
        .orgs()
        .recovery_set(&globex, Some(Some(&key)), Some(&mut carol_key))
        .await
        .unwrap();
    let token = carol
        .orgs()
        .invite_create(
            &globex,
            typed(json!({ "role": "member" })),
            Some(&mut carol_key),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let bob_id = account_of(&bob).await;
    let _ok = carol
        .orgs()
        .capabilities(
            &globex,
            CREATE_APP,
            Some(&bob_id),
            None,
            Some(&mut carol_key),
        )
        .await
        .unwrap();
    let inst = bob
        .apps()
        .create(typed(json!({
            "name": "notes", "deployment": d, "package": PACKAGE, "org": globex,
        })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _ok = dev
        .deployments()
        .offer(&d, "notes", PACKAGE, "2.0.0", Some(&mut dev_pk))
        .await
        .unwrap();

    // The developer hands the deployment to Globex, the customer's own organization: the
    // update sheet tells its owner who now chooses its updates, and whom it came from.
    let to_globex = || typed(json!({ "org": globex }));
    let _ok = dev
        .deployments()
        .transfer_offer(&d, to_globex(), Some(&mut dev_pk))
        .await
        .unwrap();
    // The developer's releases are private to it: Globex accepts only once it may use what
    // the deployment offers, else the offer would stop serving its customers.
    let unusable = carol
        .deployments()
        .transfer_accept(&d, to_globex(), Some(&mut carol_key))
        .await
        .unwrap_err();
    assert!(
        matches!(&unusable, calimero_client::Error::Api { status: 409, code, .. } if code == "OFFERS_NOT_USABLE"),
        "{unusable:?}"
    );
    for mpk in mpks {
        let _ = carol.packages().upload(mpk, Some(&globex)).await.unwrap();
    }
    let _ok = carol
        .deployments()
        .transfer_accept(&d, to_globex(), Some(&mut carol_key))
        .await
        .unwrap();

    // In the app: each person signs in on the package's frontend.
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/");
    let carol_app = c.client(1);
    let mut carol_in_app = SoftAuthenticator::with_key(&carol_key, "localhost", &app_origin);
    let _s = carol_app.sign_in(&mut carol_in_app).await.unwrap();
    let bob_app = c.client(2);
    let mut bob_in_app = SoftAuthenticator::with_key(&bob_key, "localhost", &app_origin);
    let _s = bob_app.sign_in(&mut bob_in_app).await.unwrap();

    // The frontend learns there is an update, and who may approve it.
    let u = carol_app
        .transport()
        .json(Request::new(Method::GET, format!("apps/{inst}/update")))
        .await
        .unwrap();
    assert_eq!(u["available"]["version"], "2.0.0", "{u}");
    assert_eq!(u["available"]["source"], "deployment", "{u}");
    assert_eq!(u["mayApprove"], json!(true), "{u}");
    // Names are not unique: the deployment comes with its id and its owner, and whom it
    // came from.
    let named = u["deployment"].clone();
    assert_eq!(
        (&named["id"], &named["name"], &named["owner"]),
        (
            &json!(d),
            &json!("acme"),
            &json!({ "kind": "org", "name": "Globex" })
        ),
        "{u}"
    );
    assert_eq!(
        named["transferred"]["from"],
        json!({ "kind": "account", "name": "dev" }),
        "{u}"
    );

    // A second instance from the offer: the install sheet names the deployment the same way.
    let made = ask(
        &carol_app,
        &back,
        "install",
        json!({ "package": PACKAGE, "name": "notes-2", "deployment": d, "org": globex }),
    )
    .await
    .unwrap();
    let model = Page::new(made["url"].as_str().unwrap()).model().await;
    assert_eq!(model["kind"], "install", "{model}");
    assert_eq!(model["deployment"], named, "{model}");
    let offered_by = json!({
        "title": "Offered by acme, run by the organization Globex.",
        "detail": format!("Deployment {d}"),
    });
    assert_eq!(model["offeredBy"], offered_by, "{model}");
    let u = bob_app
        .transport()
        .json(Request::new(Method::GET, format!("apps/{inst}/update")))
        .await
        .unwrap();
    assert_eq!(u["mayApprove"], json!(false), "{u}");

    // A version the deployment does not offer, and a member, are refused.
    assert_eq!(
        refused(
            &carol_app,
            &back,
            "upgrade",
            json!({ "app": inst, "toVersion": "1.5.0" })
        )
        .await,
        409
    );
    assert_eq!(
        refused(&bob_app, &back, "upgrade", json!({ "app": inst })).await,
        403
    );

    // The offer, named or not: the owner approves it on the node's page.
    let made = ask(
        &carol_app,
        &back,
        "upgrade",
        json!({ "app": inst, "toVersion": "2.0.0" }),
    )
    .await
    .unwrap();
    assert!(made["url"].is_string(), "{made}");
    let made = ask(&carol_app, &back, "upgrade", json!({ "app": inst }))
        .await
        .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    assert_eq!(model["kind"], "upgrade", "{model}");
    assert_eq!(model["upgrade"]["to"]["version"], "2.0.0", "{model}");
    assert_eq!(
        model["deployment"]["owner"],
        json!({ "kind": "org", "name": "Globex" }),
        "{model}"
    );
    assert_eq!(model["offeredBy"], offered_by, "{model}");
    assert_eq!(
        model["takenOver"]["title"], "acme has a new owner",
        "{model}"
    );
    let taken = "Now run by the organization Globex, who took it over from the account dev. They choose this app's updates from now on.";
    assert_eq!(model["takenOver"]["detail"], taken, "{model}");
    let mut carol_page = SoftAuthenticator::with_key(&carol_in_app, "localhost", &origin(&url));
    let ((code, done), args) = page.approve(&c, &mut carol_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__upgrade", "{args}");
    let moved = get_until(&carol, &format!("apps/{inst}"), |a| {
        a["release"]["version"] == "2.0.0"
    })
    .await;
    assert_eq!(moved["deployment"], json!(d), "{moved}");
}

/// After a handover to a key no organization has bound, the upgrade page still names the
/// organization that governs the package, not `null`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_after_a_handover_names_the_governing_organization() {
    use ed25519_dalek::Signer as _;
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let old = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let new = ed25519_dalek::SigningKey::from_bytes(&[12; 32]);
    let did = |k: &ed25519_dalek::SigningKey| {
        calimero_bundle::derive_signer_id_did_key(k.verifying_key().as_bytes())
    };
    let d = Declares::default();
    let (v1, _) = release("1.0.0", &fixture("apps/fixture-notes-v1"), &old, &d);
    let _ = alice.packages().upload(v1, None).await.unwrap();
    let binding = crate::cluster::publisher_binding(&alice, &old, &org).await;
    let _ok = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{org}/publishers")).json(binding),
            &mut pk,
        )
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let state = alice
        .packages()
        .handover_state(PACKAGE)
        .await
        .map(wire)
        .unwrap();
    let message = calimero_node::system::package_handover_message(
        &c.name,
        PACKAGE,
        &did(&old),
        &did(&new),
        state["generation"].as_u64().unwrap(),
    );
    let b64 = |b: &[u8]| calimero_identity::b64url(b);
    let _ok = alice
        .packages()
        .handover(
            PACKAGE,
            &did(&new),
            &b64(&old.verifying_key().to_bytes()),
            &b64(&old.sign(&message).to_bytes()),
            &b64(&new.verifying_key().to_bytes()),
            &b64(&new.sign(&message).to_bytes()),
        )
        .await
        .unwrap();
    let (v2, _) = release("2.0.0", &fixture("apps/fixture-notes-v2"), &new, &d);
    let _ = alice.packages().upload(v2, None).await.unwrap();

    let made = alice
        .consent()
        .page_create(typed(json!({
            "kind": "upgrade",
            "subject": { "app": app, "toVersion": "2.0.0" },
            "returnTo": format!("{ORIGIN}/done"),
        })))
        .await
        .map(wire)
        .unwrap();
    let model = Page::new(made["url"].as_str().unwrap()).model().await;
    assert_eq!(model["publisher"]["keyChanged"], json!(true), "{model}");
    assert_eq!(model["publisher"]["org"]["id"], json!(org), "{model}");
    assert_eq!(model["publisher"]["org"]["name"], json!("Acme"), "{model}");
}
