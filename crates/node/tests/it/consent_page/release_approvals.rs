//! mero-tee releases and outbound prefixes approved, and withdrawn, on the page, for an
//! account or an organization, and a publisher's upgraded package.

use super::*;

/// Release and outbound requests through the page, a person's own account
/// as the scope; the bounds a request is held to.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn releases_and_outbound_prefixes_are_approved_on_the_page_within_bounds() {
    let c = Cluster::start(3).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    // The account's own scope is its only organization.
    let _home = home_org(&alice).await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let (v1, _) = release(
        "1.0.0",
        &kv_wasm(),
        &publisher,
        &Declares {
            outbound: &["https://api.example/", "https://other.example/"],
            ..Declares::default()
        },
    );
    let _ = alice.packages().upload(v1, None).await.unwrap();
    let back = format!("{ORIGIN}/settings");

    // A release: the model says what changes before and after.
    let made = alice
        .consent()
        .page_create(typed(json!({
            "kind": "release",
            "scope": "account",
            "subject": { "version": "2.0.0" },
            "returnTo": back,
        })))
        .await
        .map(wire)
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(model["kind"], "release");
    assert_eq!(
        model["verifier"],
        Value::Null,
        "no verifier configured, no link"
    );
    assert!(
        model["before"].as_str().unwrap().starts_with(
            "Until you approve, nodes running mero-tee 2.0.0 receive none of the data"
        ),
        "{model}"
    );
    assert_eq!(model["release"]["alreadyApproved"], false);
    assert_eq!(
        model["title"],
        "Allow a new secure server version (2.0.0) to hold your data"
    );
    assert_eq!(model["points"][0], "Cluster servers running version 2.0.0 will be allowed to receive, store and run your apps.");
    assert_eq!(model["attention"], json!([]));
    // Mock attestation: no node checks measurements; the digest is over none.
    let measurements = &model["release"]["measurements"];
    assert_eq!(measurements["profiles"], json!({}));
    assert!(measurements["mock"].is_string(), "{measurements}");
    let digest = hex::encode(calimero_identity::sha256(
        json!({ "profiles": {}, "version": "2.0.0" })
            .to_string()
            .as_bytes(),
    ));
    assert_eq!(measurements["policyDigest"], json!(digest));
    // One passkey, one signature counter, on node 1's origin.
    let mut page_key = SoftAuthenticator::with_key(&alice_key, "localhost", &origin(&c.urls[0]));
    let ((code, done), args) = page.approve(&c, &mut page_key).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(
        args,
        json!({ "version": "2.0.0", "policyDigest": digest, "__method": "__approve_release" })
    );
    let mine = home_org(&alice).await;
    let me = get_until(&alice, &format!("orgs/{mine}"), |o| {
        o["approvedReleases"]
            .as_array()
            .is_some_and(|a| a.contains(&json!("2.0.0")))
    })
    .await;
    assert!(
        me["approvedReleases"]
            .as_array()
            .unwrap()
            .contains(&json!("2.0.0")),
        "{me}"
    );

    // Outbound: exactly the prefixes listed, never "whatever is declared".
    let made = alice
        .consent()
        .page_create(typed(json!({
            "kind": "outbound",
            "scope": "account",
            "subject": { "package": PACKAGE, "prefixes": ["https://api.example/"] },
            "returnTo": back,
        })))
        .await
        .map(wire)
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(model["outbound"]["new"], json!(["https://api.example/"]));
    assert_eq!(model["title"], "Allow Notes to send data to api.example");
    assert_eq!(model["app"], json!({ "name": "Notes", "package": PACKAGE }));
    assert_eq!(model["publisher"]["name"], "Example");
    let ((code, done), args) = page.approve(&c, &mut page_key).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["prefixes"], json!(["https://api.example/"]));
    let e = alice
        .consent()
        .page_create(typed(json!({
            "kind": "outbound",
            "scope": "account",
            "subject": { "package": PACKAGE, "prefixes": ["https://undeclared.example/"] },
            "returnTo": back,
        })))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_DECLARED"), "{e}");

    // Declined: the app is sent back with the result, and nothing is approved.
    let made = alice
        .consent()
        .page_create(typed(json!({
            "kind": "release",
            "scope": "account",
            "subject": { "version": "3.0.0" },
            "returnTo": back,
        })))
        .await
        .map(wire)
        .unwrap();
    let id = made["requestId"].as_str().unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let (code, declined) = page.post("decline", json!({})).await;
    assert_eq!(code, 200);
    assert_eq!(
        declined["redirect"],
        json!(format!("{back}?request_id={id}&result=declined"))
    );
    let result = alice.consent().page_result(id).await.map(wire).unwrap();
    assert_eq!(result["status"], "declined");

    // One undecided request per account and node: a new one replaces it, so
    // a page swapped for an older request has nothing to approve, and the app
    // that asked first finds its request gone.
    let ask = json!({
        "kind": "release",
        "scope": "account",
        "subject": { "version": "4.0.0" },
        "returnTo": back,
    });
    let older = alice
        .consent()
        .page_create(typed(ask.clone()))
        .await
        .map(wire)
        .unwrap();
    let older_id = older["requestId"].as_str().unwrap().to_owned();
    let newer = alice
        .consent()
        .page_create(typed(ask))
        .await
        .map(wire)
        .unwrap();
    let e = alice.consent().page_result(&older_id).await.unwrap_err();
    assert_eq!(status(&e), 404, "{e}");
    let r = reqwest::get(format!("{}/model", older["url"].as_str().unwrap()))
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "the replaced request has no page");
    let newer_page = Page::new(newer["url"].as_str().unwrap());
    assert_eq!(newer_page.model().await["status"], "pending");

    // An id this node never issued has no page.
    let r = reqwest::get(format!(
        "{}consent/1.AAAAAAAAAAAAAAAAAAAAAA/model",
        c.urls[0]
    ))
    .await
    .unwrap();
    assert_eq!(r.status(), 404);
}

/// A console asks the page to withdraw a release approval: the page says what
/// stops and what stays, shows no measurements (withdrawing never waits on
/// fetching them), and the consent binds the version alone. The node still
/// refuses to withdraw the last approved release.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_approval_is_withdrawn_on_the_page() {
    let c = Cluster::start(3).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let back = format!("{ORIGIN}/settings");
    let ask = |version: &str, withdraw: bool| {
        json!({
            "kind": "release",
            "scope": "account",
            "subject": { "version": version, "withdraw": withdraw },
            "returnTo": back,
        })
    };
    // A request with no organization (`account`) is her personal one's.
    let mine = home_org(&alice).await;
    let approved = || async {
        alice
            .orgs()
            .get(&mine, None, None, None)
            .await
            .map(wire)
            .unwrap()["approvedReleases"]
            .as_array()
            .unwrap()
            .clone()
    };
    let (alice_ref, mine_ref) = (&alice, &mine);
    let approved_until = |want: Vec<Value>| async move {
        let o = get_until(alice_ref, &format!("orgs/{mine_ref}"), |o| {
            o["approvedReleases"].as_array() == Some(&want)
        })
        .await;
        o["approvedReleases"].as_array().unwrap().clone()
    };
    let first = approved().await;
    assert_eq!(first.len(), 1, "the sign-up node's release: {first:?}");
    let first = first[0].as_str().unwrap().to_owned();
    let mut page_key = SoftAuthenticator::with_key(&alice_key, "localhost", &origin(&c.urls[0]));

    // A second release, approved on the page.
    let made = alice
        .consent()
        .page_create(typed(ask("2.0.0", false)))
        .await
        .map(wire)
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let ((code, done), _) = page.approve(&c, &mut page_key).await;
    assert_eq!(code, 200, "{done}");
    let o = get_until(&alice, &format!("orgs/{mine}"), |o| {
        o["approvedReleases"]
            .as_array()
            .is_some_and(|a| a.contains(&json!("2.0.0")))
    })
    .await;
    assert!(o["approvedReleases"]
        .as_array()
        .unwrap()
        .contains(&json!("2.0.0")));

    // Withdrawn on the page: no measurements, the version alone is bound.
    let made = alice
        .consent()
        .page_create(typed(ask("2.0.0", true)))
        .await
        .map(wire)
        .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(model["kind"], "release");
    assert_eq!(model["release"]["change"], "withdraw", "{model}");
    assert_eq!(
        model["title"],
        "Stop server version 2.0.0 from receiving your data"
    );
    assert_eq!(model["attention"], json!([]), "not the last approved");
    assert!(
        model["headline"]
            .as_str()
            .unwrap()
            .starts_with("Stop nodes running mero-tee 2.0.0 from receiving the data of"),
        "{model}"
    );
    assert!(model["release"].get("measurements").is_none(), "{model}");
    assert_eq!(model["release"]["currentlyApproved"], true);
    assert_eq!(model["release"]["lastApproved"], false);
    let ((code, done), args) = page.approve(&c, &mut page_key).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(
        args,
        json!({ "version": "2.0.0", "__method": "__withdraw_release" })
    );
    assert_eq!(
        done["redirect"],
        json!(format!("{back}?request_id={id}&result=approved"))
    );
    assert_eq!(approved_until(vec![json!(first)]).await, vec![json!(first)]);

    // A release that is not approved: the page says withdrawing changes nothing.
    let made = alice
        .consent()
        .page_create(typed(ask("5.0.0", true)))
        .await
        .map(wire)
        .unwrap();
    let model = Page::new(made["url"].as_str().unwrap()).model().await;
    assert_eq!(model["release"]["currentlyApproved"], false, "{model}");
    assert!(
        model["notes"][0]
            .as_str()
            .unwrap()
            .contains("is not approved"),
        "{model}"
    );

    // The last approved release: the page warns, and the node refuses it.
    let made = alice
        .consent()
        .page_create(typed(ask(&first, true)))
        .await
        .map(wire)
        .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(model["release"]["lastApproved"], true, "{model}");
    assert_eq!(model["attention"][0]["flag"], "lastApproved", "{model}");
    let ((code, refused), _) = page.approve(&c, &mut page_key).await;
    assert_eq!(code, 400, "{refused}");
    assert_eq!(refused["error"], "REJECTED");
    assert_eq!(
        refused["message"],
        "the last approved release cannot be withdrawn"
    );
    assert_eq!(approved_until(vec![json!(first)]).await, vec![json!(first)]);
    let result = alice.consent().page_result(&id).await.map(wire).unwrap();
    assert_eq!(result["status"], "pending");

    // The subject is still closed.
    let mut unknown = ask("2.0.0", true);
    unknown["subject"]["approved"] = json!(false);
    let e = alice
        .transport()
        .json(Request::new(Method::POST, "consent/requests").json(unknown))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 400, "{e}");
}

/// An organization's release on the page: approving is `APPROVE_RELEASES`,
/// judged when the request is made (a member without it is refused before
/// any page exists) and again on the page (a capability revoked meanwhile is
/// refused before the passkey); the owner approves; the operator's deadline
/// for the release is in the model and its plain words.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organizations_release_is_approved_on_the_page_by_whoever_approves_releases() {
    const APPROVE_RELEASES: u32 = 1 << 10;
    let c = Cluster::start(3).await;
    let (alice, mut alice_key) = signed_up(&c, 0, "alice").await;
    let (bob, _) = signed_up(&c, 0, "bob").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice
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
    let _joined = bob.orgs().invite_redeem(&token).await.unwrap();
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ok = harness::ops_signed(
        &ops,
        "ops/releases/3.0.0/deadline",
        json!({ "after": "2999-01-01T00:00:00Z" }),
    )
    .await
    .unwrap();
    let ask = json!({
        "kind": "release",
        "scope": { "org": org },
        "subject": { "version": "3.0.0" },
        "returnTo": format!("{ORIGIN}/settings"),
    });

    // A member without the capability: no page at all.
    let e = bob
        .consent()
        .page_create(typed(ask.clone()))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    assert!(e.to_string().contains("APPROVE_RELEASES"), "{e}");

    // Granted, then revoked while the page is open: refused before the passkey.
    let _ok = alice
        .orgs()
        .capabilities(
            &org,
            u64::from(APPROVE_RELEASES),
            Some(&bob_id),
            None,
            Some(&mut alice_key),
        )
        .await
        .unwrap();
    let made = bob
        .consent()
        .page_create(typed(ask.clone()))
        .await
        .map(wire)
        .unwrap();
    let _ok = alice
        .orgs()
        .capabilities(&org, 0, Some(&bob_id), None, Some(&mut alice_key))
        .await
        .unwrap();
    let (code, refused) = Page::new(made["url"].as_str().unwrap())
        .post("approve", json!({}))
        .await;
    assert_eq!(code, 403, "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("APPROVE_RELEASES"),
        "{refused}"
    );

    // The owner: the deadline in the model and in plain words; approved.
    let made = alice
        .consent()
        .page_create(typed(json!({
            "kind": "release",
            "scope": { "org": org },
            "subject": { "version": "3.0.0" },
            "returnTo": format!("{ORIGIN}/settings"),
        })))
        .await
        .map(wire)
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(
        model["title"],
        "Allow a new secure server version (3.0.0) to hold Acme's data"
    );
    assert_eq!(
        model["release"]["deadline"],
        json!({ "after": "2999-01-01T00:00:00Z", "afterSecs": 32_472_144_000_u64, "passed": false }),
        "{model}"
    );
    let points: Vec<&str> = model["points"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        points.iter().any(|p| p.starts_with(
            "After Jan 1, 2999 (UTC), new apps, installs and updates for Acme's apps pause"
        )),
        "{points:?}"
    );
    let mut page_key = SoftAuthenticator::with_key(&alice_key, "localhost", &origin(&c.urls[0]));
    let ((code, done), args) = page.approve(&c, &mut page_key).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["version"], "3.0.0");
    let view = get_until(&alice, &format!("orgs/{org}"), |o| {
        o["approvedReleases"]
            .as_array()
            .is_some_and(|a| a.contains(&json!("3.0.0")))
    })
    .await;
    assert!(
        view["approvedReleases"]
            .as_array()
            .unwrap()
            .contains(&json!("3.0.0")),
        "{view}"
    );
}

/// A package its publisher upgrades is its organization's owner's and admins' to
/// upgrade on the page as on the route, its key
/// bound or not; an owner-upgraded app is never moved back to a publisher release,
/// refused before any page exists (403).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_publisher_upgraded_package_is_upgraded_on_its_organizations_page() {
    let c = Cluster::start(3).await;
    let (alice, _) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[12; 32]);
    let (v1, _) = release(
        "1.0.0",
        &kv_wasm(),
        &publisher,
        &Declares {
            publisher_upgrades: true,
            ..Declares::default()
        },
    );
    let (v2, _) = release(
        "2.0.0",
        &variant(&kv_wasm(), "v2"),
        &publisher,
        &Declares::default(),
    );
    let _ = alice.packages().upload(v1, None).await.unwrap();
    let _ = alice.packages().upload(v2, None).await.unwrap();
    let create =
        |name: &str, version: &str| json!({ "name": name, "package": PACKAGE, "version": version });
    let app_of = |v: Value| v["appId"].as_str().unwrap().to_owned();
    let held = app_of(
        alice
            .transport()
            .json(Request::new(Method::POST, "apps").json(create("held", "1.0.0")))
            .await
            .unwrap(),
    );
    let owned = app_of(
        alice
            .transport()
            .json(Request::new(Method::POST, "apps").json(create("owned", "2.0.0")))
            .await
            .unwrap(),
    );
    let ask = |app: &str, to: &str| {
        json!({
            "kind": "upgrade",
            "subject": { "app": app, "toVersion": to },
            "returnTo": format!("{ORIGIN}/settings"),
        })
    };

    // The key is bound to no organization: the instance's own organization decides.
    let _page = alice
        .consent()
        .page_create(typed(ask(&held, "2.0.0")))
        .await
        .unwrap();

    let e = alice
        .consent()
        .page_create(typed(ask(&owned, "1.0.0")))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    assert!(e.to_string().contains("its publisher upgrades"), "{e}");
}

/// An app's frontend asks about the outbound hosts of an app its release creates with
/// `uses` (the member is often the only part that calls out), and approving records the
/// member's prefixes for the organization; it still may not ask about an unrelated
/// package.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_frontend_asks_about_the_outbound_hosts_of_an_app_its_release_creates() {
    const AI: &str = "https://ai.example/v1/";
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[13; 32]);
    let inference = "com.test.inference";
    let other = "com.test.other";
    for (package, d) in [
        (
            inference,
            Declares {
                outbound: &[AI],
                name: Some("Inference"),
                ..Declares::default()
            },
        ),
        (
            PACKAGE,
            Declares {
                uses: Some(json!({
                    "ai": { "package": inference, "range": "^1", "mode": "create" }
                })),
                ..Declares::default()
            },
        ),
        (
            other,
            Declares {
                outbound: &[AI],
                ..Declares::default()
            },
        ),
    ] {
        let (mpk, _) = release_of(package, "1.0.0", &kv_wasm(), &publisher, &d);
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }

    // Alice in the frontend of `PACKAGE`: a session bound to it.
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    let in_app = c.client(1);
    let mut in_app_passkey = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut in_app_passkey).await.unwrap();
    let ask = |package: &str| {
        json!({
            "kind": "outbound",
            "scope": { "org": org },
            "subject": { "package": package },
            "returnTo": back,
        })
    };

    let made = in_app
        .post("consent/requests", ask(inference))
        .await
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(
        model["app"],
        json!({ "name": "Inference", "package": inference })
    );
    assert_eq!(model["outbound"]["new"], json!([AI]), "{model}");
    let signer = model["publisher"]["signer"].as_str().unwrap().to_owned();
    let mut page_key =
        SoftAuthenticator::with_key(&in_app_passkey, "localhost", &origin(&c.urls[1]));
    let ((code, done), args) = page.approve(&c, &mut page_key).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["package"], inference, "{args}");
    let o = get_until(&alice, &format!("orgs/{org}"), |o| {
        o["outboundApprovals"][&signer]["prefixes"] == json!([AI])
    })
    .await;
    assert_eq!(
        o["outboundApprovals"][&signer]["prefixes"],
        json!([AI]),
        "{o}"
    );

    // A package its release does not create stays out of reach.
    let e = in_app
        .post("consent/requests", ask(other))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
}
