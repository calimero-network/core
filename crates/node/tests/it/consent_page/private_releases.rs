//! Private releases on the page and the app list: a sheet, an approval, a session or a
//! list never names a release its reader may not read.

use super::*;

/// The prefix v1 of [`reached_v1_private_v2`] declares.
const OPEN_PREFIX: &str = "https://open.example/api/";

/// Alice's private v1 and v2 of `PACKAGE`, v1 declaring [`OPEN_PREFIX`] and v2
/// `secret_prefix`, and an instance of v1 that anyone reaches; Alice and Bob each in an
/// organization of their own.
async fn reached_v1_private_v2(
    c: &Cluster,
    secret_prefix: &str,
) -> (
    calimero_client::Client,
    calimero_client::Client,
    SoftAuthenticator,
) {
    let (alice, _a) = signed_up(c, 0, "alice").await;
    let (bob, bob_pk) = signed_up(c, 1, "bob").await;
    let _o = alice.orgs().create("Acme", None, None).await.unwrap();
    let _o = bob.orgs().create("Bobco", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[12; 32]);
    for (version, outbound) in [("1.0.0", OPEN_PREFIX), ("2.0.0", secret_prefix)] {
        let (mpk, _) = release(
            version,
            &kv_wasm(),
            &publisher,
            &Declares {
                outbound: &[outbound],
                ..Declares::default()
            },
        );
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let _ = alice
        .apps()
        .create(typed(
            json!({ "name": "open", "package": PACKAGE, "version": "1.0.0",
            "grants": [{ "kind": "anyone" }] }),
        ))
        .await
        .unwrap();
    (alice, bob, bob_pk)
}

/// Reaching an instance of v1 shows the outbound sheet of v1, the newest release Bob reads,
/// never the private v2: v2's prefix is answered as one no release declares.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_outbound_sheet_never_shows_a_release_its_asker_cannot_read() {
    const SECRET: &str = "https://internal.acme.example/secret-api/";
    let c = Cluster::start(3).await;
    let (_alice, bob, _b) = reached_v1_private_v2(&c, SECRET).await;
    let sheet = |subject: Value| {
        bob.consent().page_create(typed(json!({
            "kind": "outbound",
            "scope": "account",
            "subject": subject,
            "returnTo": format!("{ORIGIN}/settings"),
        })))
    };
    let made = sheet(json!({ "package": PACKAGE }))
        .await
        .map(wire)
        .unwrap();
    let model = Page::new(made["url"].as_str().unwrap()).model().await;
    assert_eq!(model["outbound"]["release"], "1.0.0", "{model}");
    assert_eq!(
        model["outbound"]["declared"],
        json!([OPEN_PREFIX]),
        "{model}"
    );
    assert!(!model.to_string().contains(SECRET), "{model}");
    for prefix in [SECRET, "https://guess.example/"] {
        let e = sheet(json!({ "package": PACKAGE, "prefixes": [prefix] }))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("NOT_DECLARED"), "{prefix}: {e}");
    }
}

/// Approving a package's outbound hosts approves the prefixes of the newest release its
/// approver reads: Bob, who reaches only an instance of v1, approves v1's and never learns
/// the private v2's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_outbound_approval_never_reads_a_release_its_approver_cannot_read() {
    const SECRET: &str = "https://internal.acme.example/secret-api/";
    let c = Cluster::start(3).await;
    let (_alice, bob, mut bob_pk) = reached_v1_private_v2(&c, SECRET).await;
    let bobs = home_org(&bob).await;
    let got = bob
        .orgs()
        .outbound_approval(
            &bobs,
            PACKAGE,
            Some(typed(json!("manifest"))),
            None,
            Some(&mut bob_pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(got["approval"]["prefixes"], json!([OPEN_PREFIX]), "{got}");
    assert!(!got.to_string().contains(SECRET), "{got}");
}

/// Reaching an instance of one package reads nothing of another package shipping the same
/// WASM at the same version: Bob runs the operator's `notes@1.0.0`, and approving outbound
/// hosts of Acme's private `secret@1.0.0` answers as for a package not installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_outbound_approval_never_reads_another_packages_release_of_the_same_wasm() {
    const SECRET: &str = "https://internal.acme.example/secret-api/";
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let _o = alice.orgs().create("Acme", None, None).await.unwrap();
    let _o = bob.orgs().create("Bobco", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[16; 32]);
    let secret = Declares {
        outbound: &[SECRET],
        ..Declares::default()
    };
    let (mpk, _) = release_of("com.test.secret", "1.0.0", &kv_wasm(), &publisher, &secret);
    let _ = alice.packages().upload(mpk, None).await.unwrap();
    let (mpk, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ = ops.ops().package_upload(mpk).await.unwrap();
    let _ = bob
        .apps()
        .create(typed(
            json!({ "name": "n", "package": PACKAGE, "version": "1.0.0" }),
        ))
        .await
        .unwrap();

    let bobs = home_org(&bob).await;
    let mut answers = Vec::new();
    for package in ["com.test.secret", "com.test.missing"] {
        let got = bob
            .orgs()
            .outbound_approval(
                &bobs,
                package,
                Some(typed(json!("manifest"))),
                None,
                Some(&mut bob_pk),
            )
            .await
            .map(wire)
            .map_err(|e| e.to_string());
        answers.push(got);
    }
    assert!(!format!("{answers:?}").contains(SECRET), "{answers:?}");
    assert_eq!(answers[0], answers[1]);
}

/// A session bound to a package learns nothing of a release its account may not read: Bob,
/// signed in on the origin of Alice's private package, asks for an organization, and the
/// page names neither the release's display name nor its author and offers no app team, as
/// for a package not installed; a sign-up begun on that origin names the package id alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_strangers_bound_session_never_shows_a_private_releases_name() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (_bob, bob_key) = signed_up(&c, 1, "bob").await;
    let _o = alice.orgs().create("Acme", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[13; 32]);
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let _ = alice.packages().upload(v1, None).await.unwrap();

    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let in_app = c.client(1);
    let mut bob_in_app = SoftAuthenticator::with_key(&bob_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut bob_in_app).await.unwrap();
    let made = post(
        &in_app,
        "consent/requests",
        json!({ "kind": "createOrg", "subject": { "name": "bobs" },
            "returnTo": format!("{app_origin}/1.0.0/") }),
    )
    .await
    .unwrap();
    let model = Page::new(made["url"].as_str().unwrap()).model().await;
    assert_eq!(model["requestedBy"]["name"], Value::Null, "{model}");
    assert_eq!(model["requestedBy"]["publisher"], Value::Null, "{model}");
    assert_eq!(model["appTeam"], Value::Null, "{model}");
    assert!(!model.to_string().contains("Notes"), "{model}");

    let begun = post(
        &c.client(2),
        "auth/passkey/register/begin",
        json!({ "name": "carol", "origin": app_origin }),
    )
    .await
    .unwrap();
    let shown = begun["options"]["user"]["name"].as_str().unwrap();
    assert!(!shown.contains("Notes"), "{shown}");
}

/// A sign-up on a package's origin names its newest release open to anyone: the operator's
/// 1.0.0, never the private 2.0.0 Acme installed since.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sign_up_names_the_newest_release_open_to_anyone() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let _o = alice.orgs().create("Acme", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[14; 32]);
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ = ops.ops().package_upload(v1).await.unwrap();
    let private = Declares {
        name: Some("Acme Internal"),
        ..Declares::default()
    };
    let (v2, _) = release("2.0.0", &variant(&kv_wasm(), "v2"), &publisher, &private);
    let _ = alice.packages().upload(v2, None).await.unwrap();

    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let begun = post(
        &c.client(2),
        "auth/passkey/register/begin",
        json!({ "name": "carol", "origin": app_origin }),
    )
    .await
    .unwrap();
    let shown = begun["options"]["user"]["name"].as_str().unwrap();
    assert!(shown.contains("Notes"), "{shown}");
    assert!(!shown.contains("Acme Internal"), "{shown}");
}

/// The app list names the release an instance runs, never a private sibling that shares its
/// WASM: Bob's instance of the operator's 1.0.0 lists as 1.0.0, though Acme's private 2.0.0
/// shipped that WASM first.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_app_list_never_names_a_private_sibling_sharing_the_wasm() {
    let c = Cluster::start(3).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let _o = alice.orgs().create("Acme", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[15; 32]);
    let (v2, _) = release("2.0.0", &kv_wasm(), &publisher, &Declares::default());
    let _ = alice.packages().upload(v2, None).await.unwrap();
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ = ops.ops().package_upload(v1).await.unwrap();
    let app = bob
        .apps()
        .create(typed(
            json!({ "name": "n", "package": PACKAGE, "version": "1.0.0" }),
        ))
        .await
        .unwrap()
        .app_id;

    let listed = bob
        .apps()
        .list(None, None, None, None)
        .await
        .map(wire)
        .unwrap();
    let row = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["appId"] == json!(app))
        .unwrap();
    assert_eq!(row["version"], json!("1.0.0"), "{listed}");
    assert!(!listed.to_string().contains("2.0.0"), "{listed}");
}

/// The app list filters by the package an instance runs, never by the package its WASM was
/// first recorded under: Bob's instance of the operator's `notes@1.0.0` shares its WASM with
/// Acme's private `secret@1.0.0`, installed first, and lists under notes only, to his account
/// and to a session bound to the notes frontend, in `GET /apps` and the account's report.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_app_list_filters_by_the_package_an_instance_runs() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, bob_key) = signed_up(&c, 1, "bob").await;
    let _o = alice.orgs().create("Acme", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[17; 32]);
    let (mpk, _) = release_of(
        "com.test.secret",
        "1.0.0",
        &kv_wasm(),
        &publisher,
        &Declares::default(),
    );
    let _ = alice.packages().upload(mpk, None).await.unwrap();
    let (mpk, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ = ops.ops().package_upload(mpk).await.unwrap();
    let app = bob
        .apps()
        .create(typed(
            json!({ "name": "n", "package": PACKAGE, "version": "1.0.0" }),
        ))
        .await
        .unwrap()
        .app_id;
    let ids = |listed: Value| -> Vec<Value> {
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["appId"].clone())
            .collect()
    };
    let list = |package| bob.apps().list(package, None, None, None);
    let secret = ids(list(Some("com.test.secret")).await.map(wire).unwrap());
    let missing = ids(list(Some("com.test.missing")).await.map(wire).unwrap());
    let notes = ids(list(Some(PACKAGE)).await.map(wire).unwrap());
    assert_eq!(secret, missing);
    assert_eq!(notes, vec![json!(app)]);

    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let in_app = c.client(1);
    let mut bob_in_app = SoftAuthenticator::with_key(&bob_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut bob_in_app).await.unwrap();
    let bound = ids(in_app
        .apps()
        .list(None, None, None, None)
        .await
        .map(wire)
        .unwrap());
    assert_eq!(bound, vec![json!(app)]);
    let report = in_app
        .auth()
        .account_apps(None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(report["items"][0]["app"], json!(app), "{report}");
    assert_eq!(report["items"].as_array().unwrap().len(), 1, "{report}");
}
