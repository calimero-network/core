//! Units, the apps a release uses, on the page: one approval upgrades the whole unit, its
//! destinations and class are judged over its members, and its policy moves it whole.

use super::*;

/// A unit upgrades on the page in one approval: an app's frontend asks `upgradeUnit`, the
/// page shows the instance's capability sheet and each member's that moves, and the one
/// passkey assertion moves them all (the consent of `__upgrade_unit`, member targets
/// included).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_unit_upgrades_on_the_page_in_one_approval() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[23; 32]);
    let kv = "com.test.unit-kv";
    let uses = |version: &str| Declares {
        uses: Some(json!({ "kv": { "package": kv, "range": "^0.1", "version": version } })),
        ..Declares::default()
    };
    for (package, version, d) in [
        (kv, "0.1.0", Declares::default()),
        (kv, "0.1.1", Declares::default()),
        (PACKAGE, "1.0.0", uses("0.1.0")),
        (PACKAGE, "2.0.0", uses("0.1.1")),
    ] {
        let (mpk, _) = release_of(package, version, &kv_wasm(), &publisher, &d);
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let member = made["links"]["kv"].as_str().unwrap().to_owned();

    // The app's frontend asks; the person approves on the node's page.
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    let in_app = c.client(1);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    let made = post(
        &in_app,
        "consent/requests",
        json!({ "kind": "upgradeUnit", "subject": { "app": notes, "toVersion": "2.0.0" }, "returnTo": back }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    assert_eq!(model["kind"], "upgradeUnit", "{model}");
    assert_eq!(
        model["title"], "Update notes and the apps it uses",
        "{model}"
    );
    let apps = model["apps"].as_array().unwrap();
    assert_eq!(apps.len(), 2, "{model}");
    assert_eq!(apps[1]["upgrade"]["to"]["version"], "0.1.1", "{model}");
    let mut alice_page = SoftAuthenticator::with_key(&alice_in_app, "localhost", &origin(&url));
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__upgrade_unit", "{args}");
    assert_eq!(args["targets"][&member]["version"], "0.1.1", "{args}");

    for (app, version) in [(&notes, "2.0.0"), (&member, "0.1.1")] {
        let _moved = get_until(&alice, &format!("apps/{app}"), |a| {
            a["release"]["version"] == version
        })
        .await;
    }
}

/// The page names every app an upgrade creates (red here: kv's index sends data out), refuses
/// when the owner lacks room, creates them on approval, and refuses a stale page.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_page_names_the_apps_its_upgrade_creates() {
    page_names_the_apps_its_upgrade_creates(true).await;
}

/// A plain upgrade's page (`upgrade`) names the apps it creates first in the same way, and
/// is stale the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrades_page_names_the_apps_it_creates() {
    page_names_the_apps_its_upgrade_creates(false).await;
}

/// Notes 2.0.0 uses kv and log, which notes 1.0.0 lacks: asked as `upgradeUnit` (`unit`) or
/// `upgrade`, the page names both, a route upgrade that creates kv alone makes it stale, and
/// a new page's approval creates log and moves notes.
async fn page_names_the_apps_its_upgrade_creates(unit: bool) {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[37; 32]);
    let (kv, index) = ("com.test.add-kv", "com.test.add-index");
    // Its own name per variant: `break_init` holds for every cluster in this process.
    let log = if unit {
        "com.test.add-log"
    } else {
        "com.test.plain-log"
    };
    let member = |package: &str| json!({ "package": package, "range": "^0.1", "version": "0.1.0" });
    let uses = Declares {
        uses: Some(json!({ "kv": member(kv), "log": member(log) })),
        ..Declares::default()
    };
    let kv_uses = Declares {
        uses: Some(json!({ "index": member(index) })),
        ..Declares::default()
    };
    let sends = Declares {
        outbound: &["https://api.example.com/"],
        ..Declares::default()
    };
    for (package, version, d) in [
        (index, "0.1.0", sends),
        (kv, "0.1.0", kv_uses),
        (log, "0.1.0", Declares::default()),
        (PACKAGE, "1.0.0", Declares::default()),
        (PACKAGE, "2.0.0", uses),
    ] {
        let (mpk, _) = release_of(package, version, &kv_wasm(), &publisher, &d);
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let notes = alice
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
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    let in_app = c.client(1);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    let ask = || {
        let (in_app, notes, back) = (&in_app, &notes, &back);
        async move {
            let made = post(
            in_app,
            "consent/requests",
            json!({ "kind": if unit { "upgradeUnit" } else { "upgrade" }, "subject": { "app": notes, "toVersion": "2.0.0" }, "returnTo": back }),
        )
        .await
        .unwrap();
            Page::new(made["url"].as_str().unwrap())
        }
    };
    let creates = |name: &str, package: &str| {
        format!("Creates {name} ({package} 0.1.0) for notes first, which it then uses.")
    };

    // No room for all of them: no page is made, so no passkey is asked for.
    let ops = c.client(2);
    ops.use_api_key("ops-secret").await;
    crate::common::set_app_cap(&ops, 2).await;
    let e = post(
        &in_app,
        "consent/requests",
        json!({ "kind": if unit { "upgradeUnit" } else { "upgrade" }, "subject": { "app": notes, "toVersion": "2.0.0" }, "returnTo": back }),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Some("QUOTA_EXCEEDED"), "{e}");
    crate::common::set_app_cap(&ops, 100).await;

    let page = ask().await;
    let model = page.model().await;
    if unit {
        assert_eq!(
            model["headline"], "Upgrade notes and create the 3 app(s) it now uses, in one approval",
            "{model}"
        );
    }
    for point in [
        creates("kv", kv),
        creates("kv.index", index),
        creates("log", log),
    ] {
        assert!(
            model["points"].as_array().unwrap().contains(&json!(point)),
            "{model}"
        );
    }
    // What kv creates in turn is judged with it: index sends data out.
    let class = &model["unit"];
    assert_eq!(class["class"], "red", "{model}");
    assert!(
        class["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["code"] == "memberAdded" && r["member"] == "kv/index"),
        "{model}"
    );

    // Meanwhile the route creates kv and log fails its `init`: the page is stale.
    let mut alice_route = SoftAuthenticator::with_key(&alice_in_app, "localhost", ORIGIN);
    calimero_node::testing::break_init(log, true);
    let e = if unit {
        alice
            .apps()
            .upgrade_unit(&notes, "2.0.0", Some(&mut alice_route))
            .await
            .map(drop)
    } else {
        alice
            .apps()
            .upgrade(
                &notes,
                typed(json!({ "version": "2.0.0" })),
                Some(&mut alice_route),
            )
            .await
            .map(drop)
    }
    .unwrap_err();
    calimero_node::testing::break_init(log, false);
    assert_eq!(e.code(), Some("INIT_FAILED"), "{e}");
    let (code, refused) = page.post("approve", json!({})).await;
    assert_eq!(
        (code, refused["error"].as_str()),
        (409, Some("CONSENT_STALE")),
        "{refused}"
    );

    // A new page names log alone; its approval creates it and moves notes.
    let page = ask().await;
    let model = page.model().await;
    let points = model["points"].as_array().unwrap();
    assert!(points.contains(&json!(creates("log", log))), "{model}");
    assert!(!points.contains(&json!(creates("kv", kv))), "{model}");
    let url = page.url.clone();
    let mut alice_page = SoftAuthenticator::with_key(&alice_route, "localhost", &origin(&url));
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(
        args["adds"],
        json!({ "log": { "package": log, "version": "0.1.0" } }),
        "{args}"
    );
    let moved = get_until(&alice, &format!("apps/{notes}"), |a| {
        a["release"]["version"] == "2.0.0"
    })
    .await;
    assert!(moved["links"]["log"].is_string(), "{moved}");
}

/// A unit's available update tells a reader who may not use the release a member would move
/// to nothing of it: the operator's notes 2.0.0 moves Alice's member to Acme's private kv
/// 0.1.1, which declares a secret host; Bob reaches the instance and sees the update without
/// that host, Acme's owner and members with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_update_never_shows_a_reader_a_member_release_it_may_not_use() {
    const SECRET: &str = "https://internal.acme.example/secret-api/";
    let c = Cluster::start(3).await;
    let (alice, mut alice_key) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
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
    let _joined = carol.orgs().invite_redeem(&token).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[42; 32]);
    let kv = "com.test.unit-kv";
    let uses = |version: &str| Declares {
        uses: Some(json!({ "kv": { "package": kv, "range": "^0.1", "version": version } })),
        ..Declares::default()
    };
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    for (package, version, d) in [
        (kv, "0.1.0", Declares::default()),
        (PACKAGE, "1.0.0", uses("0.1.0")),
        (PACKAGE, "2.0.0", uses("0.1.1")),
    ] {
        let (mpk, _) = release_of(package, version, &kv_wasm(), &publisher, &d);
        let _ = ops.ops().package_upload(mpk).await.unwrap();
    }
    let secret = Declares {
        outbound: &[SECRET],
        ..Declares::default()
    };
    let (mpk, _) = release_of(kv, "0.1.1", &kv_wasm(), &publisher, &secret);
    let _ = alice.packages().upload(mpk, None).await.unwrap();
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0",
            "grants": [{ "kind": "anyone" }] }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();

    for org_member in [&alice, &carol] {
        let got = get(org_member, &format!("apps/{notes}/update"))
            .await
            .unwrap();
        assert_eq!(got["available"]["version"], "2.0.0", "{got}");
        assert!(got.to_string().contains(SECRET), "{got}");
    }
    let bobs = get(&bob, &format!("apps/{notes}/update")).await.unwrap();
    assert_eq!(bobs["available"]["version"], "2.0.0", "{bobs}");
    assert!(!bobs.to_string().contains(SECRET), "{bobs}");
}

/// Where a unit may send data is computed over the app and every app it created, and
/// only destinations are reported: an empty list means no data leaves Calimero, and an
/// external endpoint, a TEE (here NEAR AI) included, is a destination like any other. The
/// capability card, `GET /apps/{app}/egress`, `GET /apps/{app}/update` (with the
/// classifier's verdict) and the unit's upgrade page all say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_units_destinations_are_judged_over_its_members() {
    const AI: &str = "https://inference.near.ai/v1/";
    const TELEMETRY: &str = "https://telemetry.example/";
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[29; 32]);
    let (kv, ai) = ("com.test.unit-kv", "com.test.unit-ai");
    let uses = |kv_version: &str| Declares {
        uses: Some(json!({
            "store": { "package": kv, "range": "^0.1", "version": kv_version },
            "ai": { "package": ai, "range": "^1", "version": "1.0.0" },
        })),
        ..Declares::default()
    };
    // 2.0.0 moves the store to a release that also reports to a telemetry host.
    for (package, version, d) in [
        (kv, "0.1.0", Declares::default()),
        (
            kv,
            "0.1.1",
            Declares {
                outbound: &[TELEMETRY],
                ..Declares::default()
            },
        ),
        (
            ai,
            "1.0.0",
            Declares {
                outbound: &[AI],
                ..Declares::default()
            },
        ),
        (PACKAGE, "1.0.0", uses("0.1.0")),
        (PACKAGE, "2.0.0", uses("0.1.1")),
    ] {
        let (mpk, _) = release_of(package, version, &kv_wasm(), &publisher, &d);
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }

    // A release that declares no destination keeps data in Calimero; NEAR AI is a
    // destination, of its own release and of the release that creates it.
    let store_card = get(&alice, &format!("packages/{kv}/0.1.0/capabilities"))
        .await
        .unwrap();
    assert_eq!(store_card["destinations"], json!([]), "{store_card}");
    assert!(store_card.get("sealed").is_none(), "{store_card}");
    let ai_card = get(&alice, &format!("packages/{ai}/1.0.0/capabilities"))
        .await
        .unwrap();
    assert_eq!(ai_card["destinations"], json!([AI]), "{ai_card}");
    let card = get(&alice, &format!("packages/{PACKAGE}/1.0.0/capabilities"))
        .await
        .unwrap();
    assert_eq!(card["outbound"], json!([]), "{card}");
    assert_eq!(card["destinations"], json!([AI]), "{card}");
    assert_eq!(card["members"]["ai"]["destinations"], json!([AI]), "{card}");
    assert_eq!(card["members"]["store"]["version"], "0.1.0", "{card}");

    // An instance and its unit: data can go to NEAR AI, through its AI member.
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let egress = get(&alice, &format!("apps/{notes}/egress")).await.unwrap();
    assert_eq!(egress["app"], json!(notes), "{egress}");
    assert_eq!(egress["destinations"], json!([AI]), "{egress}");
    assert!(egress.get("sealed").is_none(), "{egress}");
    assert_eq!(
        egress["members"]["ai"]["app"], made["links"]["ai"],
        "{egress}"
    );
    assert_eq!(
        egress["members"]["store"]["destinations"],
        json!([]),
        "{egress}"
    );
    let (stranger, _) = signed_up(&c, 1, "mallory").await;
    let e = get(&stranger, &format!("apps/{notes}/egress"))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 404, "{e}");

    // The update moves the store to a release that adds a destination: red.
    let update = get(&alice, &format!("apps/{notes}/update")).await.unwrap();
    // From no deployment: named as none, not left out.
    assert_eq!(update.get("deployment"), Some(&json!(null)), "{update}");
    let available = &update["available"];
    assert_eq!(available["version"], "2.0.0", "{update}");
    assert_eq!(available["class"], "red", "{update}");
    assert_eq!(available["reasons"][0]["code"], "egressAdded", "{update}");
    assert_eq!(available["egress"]["added"], json!([TELEMETRY]), "{update}");
    assert_eq!(available["egress"]["before"], json!([AI]), "{update}");
    assert!(available.get("sealedAfter").is_none(), "{update}");
    assert_eq!(available["signerChanged"], false, "{update}");

    // A store on its own keeps data in Calimero until its update adds the telemetry host.
    let store = alice
        .apps()
        .create(typed(
            json!({ "name": "store", "package": kv, "version": "0.1.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let store = store["appId"].as_str().unwrap().to_owned();
    let egress = get(&alice, &format!("apps/{store}/egress")).await.unwrap();
    assert_eq!(egress["destinations"], json!([]), "{egress}");
    let update = get(&alice, &format!("apps/{store}/update")).await.unwrap();
    let available = &update["available"];
    assert_eq!(available["class"], "red", "{update}");
    assert_eq!(
        (
            &available["egress"]["before"],
            &available["egress"]["after"]
        ),
        (&json!([]), &json!([TELEMETRY])),
        "{update}"
    );

    // The unit's page says so, before anything moves, naming the apps it created.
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
        json!({ "kind": "upgradeUnit", "subject": { "app": notes, "toVersion": "2.0.0" },
                "returnTo": format!("{app_origin}/1.0.0/") }),
    )
    .await
    .unwrap();
    let model = Page::new(made["url"].as_str().unwrap()).model().await;
    assert_eq!(model["unit"]["class"], "red", "{model}");
    assert_eq!(
        model["unit"]["egress"]["added"],
        json!([TELEMETRY]),
        "{model}"
    );
    let flags: Vec<&str> = model["attention"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["flag"].as_str())
        .collect();
    assert!(flags.contains(&"newDestinations"), "{model}");
    let points: Vec<&str> = model["points"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        points.contains(
            &"This update can send data to a new place: telemetry.example. That includes the apps it created."
        ),
        "{model}"
    );
    assert!(
        !points.iter().any(|p| p.to_lowercase().contains("sealed")),
        "{model}"
    );
}

/// A unit red only through its member: alice's organization holds `notes` on
/// `PACKAGE@1.0.0`, which created `store` on `com.test.c8-kv@0.1.0`. `PACKAGE@2.0.0` ships the same WASM and
/// destinations (its own move is green) but takes the store to `0.1.1`, which adds a
/// telemetry host: the unit's update is red only through its member. Answers the
/// organization, `notes` and `store`.
async fn unit_red_through_its_member(
    alice: &calimero_client::Client,
    seed: u8,
) -> (String, String, String) {
    const TELEMETRY: &str = "https://telemetry.example/";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    let kv = "com.test.c8-kv";
    let uses = |kv_version: &str| Declares {
        uses: Some(json!({ "store": { "package": kv, "range": "^0.1", "version": kv_version } })),
        ..Declares::default()
    };
    for (package, version, d) in [
        (kv, "0.1.0", Declares::default()),
        (
            kv,
            "0.1.1",
            Declares {
                outbound: &[TELEMETRY],
                ..Declares::default()
            },
        ),
        (PACKAGE, "1.0.0", uses("0.1.0")),
        (PACKAGE, "2.0.0", uses("0.1.1")),
    ] {
        let (mpk, _) = release_of(package, version, &kv_wasm(), &publisher, &d);
        let _ = alice
            .packages()
            .upload(mpk, Some(&home_org(alice).await))
            .await
            .unwrap();
    }
    let org = home_org(alice).await;
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0", "org": org }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let store = made["links"]["store"].as_str().unwrap().to_owned();
    let update = get(alice, &format!("apps/{notes}/update")).await.unwrap();
    assert_eq!(update["available"]["class"], "red", "{update}");
    (org, notes, store)
}

/// A unit's page is judged on the unit, not its instance alone. A unit red
/// only because a member adds a destination, in an organization whose policy asks for a
/// second approver, gets a page whose step is the first of two approvals, as `upgrade-unit`
/// needs one; the instance's own (green) move needs one approval.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_unit_red_through_a_member_is_approved_first_on_its_page() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (org, notes, _store) = unit_red_through_its_member(&alice, 37).await;
    let _set = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{org}/upgrade-policy").as_str())
                .json(json!({ "policy": { "secondApprover": true } })),
            &mut alice_pk,
        )
        .await
        .unwrap();
    let _seen = get_until(&alice, &format!("apps/{notes}/update"), |u| {
        u["policy"]["secondApprover"] == true
    })
    .await;
    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let in_app = c.client(0);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_pk, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    let ask = |kind: &str| {
        json!({ "kind": kind, "subject": { "app": notes, "toVersion": "2.0.0" },
                "returnTo": format!("{app_origin}/1.0.0/") })
    };
    // The instance alone: green, one approval, a page.
    let alone = post(&in_app, "consent/requests", ask("upgrade"))
        .await
        .unwrap();
    let model = Page::new(alone["url"].as_str().unwrap()).model().await;
    assert_eq!(model["unit"]["class"], "green", "{model}");
    assert_eq!(model["update"]["approval"]["step"], "only", "{model}");
    // The unit: red through its member, so its page asks for the first of two approvals.
    let unit = post(&in_app, "consent/requests", ask("upgradeUnit"))
        .await
        .unwrap();
    let model = Page::new(unit["url"].as_str().unwrap()).model().await;
    assert_eq!(model["update"]["class"], "red", "{model}");
    assert_eq!(model["update"]["approval"]["step"], "first", "{model}");
    assert_eq!(model["update"]["approval"]["needed"], 2, "{model}");
}

/// A unit whose member runs a release no longer installed (uninstalled while another
/// release ships its WASM) cannot be classified from the log, so its update is shown as
/// it is gated and logged: red, with the `unclassified` reason naming the member's
/// release, in `GET /apps/{app}/update` and on the unit's page, whose step under a
/// `secondApprover` policy is the first of two. Before, the shown verdict dropped the
/// member it could not read and said green while the upgrade waited for a second approver.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_unit_whose_members_release_is_uninstalled_is_shown_red_unclassified() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (_org, notes) = unit_with_an_uninstalled_member(&alice, &mut alice_pk, 47).await;
    let kv = "com.test.c8-kv";
    let unclassified =
        json!([{ "code": "unclassified", "member": "store", "package": kv, "version": "0.1.0" }]);
    let update = get_until(&alice, &format!("apps/{notes}/update"), |u| {
        u["policy"]["secondApprover"] == true
    })
    .await;
    assert_eq!(update["available"]["class"], "red", "{update}");
    assert_eq!(update["available"]["reasons"], unclassified, "{update}");
    assert_eq!(update["available"]["approvalsNeeded"], 2, "{update}");
    // What depends on the side the log lacks is unknown, never "unchanged".
    const UNKNOWN: [&str; 5] = [
        "egress",
        "stateVersionChanged",
        "newMethods",
        "removedMethods",
        "signerChanged",
    ];
    for fact in UNKNOWN {
        assert_eq!(
            update["available"].get(fact),
            Some(&Value::Null),
            "{fact}: {update}"
        );
    }

    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let in_app = c.client(0);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_pk, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    let unit = post(
        &in_app,
        "consent/requests",
        json!({ "kind": "upgradeUnit", "subject": { "app": notes, "toVersion": "2.0.0" },
                "returnTo": format!("{app_origin}/1.0.0/") }),
    )
    .await
    .unwrap();
    let model = Page::new(unit["url"].as_str().unwrap()).model().await;
    let shown = &model["update"];
    assert_eq!(shown["class"], "red", "{model}");
    assert_eq!(shown["approval"]["step"], "first", "{model}");
    assert_eq!(shown["approval"]["needed"], 2, "{model}");
    assert!(
        shown["reasons"][0]
            .as_str()
            .is_some_and(|r| r.contains("no longer installed")),
        "{model}"
    );
    assert_eq!(model["unit"]["reasons"], unclassified, "{model}");
    for fact in UNKNOWN {
        assert_eq!(
            model["unit"].get(fact),
            Some(&Value::Null),
            "{fact}: {model}"
        );
    }
    for fact in ["newMethods", "removedMethods", "destinations"] {
        assert_eq!(shown.get(fact), Some(&Value::Null), "{fact}: {model}");
    }
    for fact in ["signer", "stateVersion", "actsAs"] {
        let words = shown[fact].as_str().unwrap_or_default();
        assert!(
            words.starts_with("Unknown") && !words.contains("Same") && !words.contains("Unchanged"),
            "{fact}: {model}"
        );
    }
}

/// A unit's run is judged once, under its instance's policy, so it moves whole. A
/// member whose own policy asks for a second approver, in a unit whose instance's does
/// not, moves with the unit on its one approval and is never refused at apply after the
/// instance has moved, which would leave the unit half upgraded; upgraded alone, the
/// member's own policy still holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_unit_moves_whole_under_its_instances_policy() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (_org, notes, store) = unit_red_through_its_member(&alice, 43).await;
    let _set = alice
        .transport()
        .confirmed(
            Request::new(
                Method::POST,
                format!("apps/{store}/upgrade-policy").as_str(),
            )
            .json(json!({ "policy": { "secondApprover": true } })),
            &mut alice_pk,
        )
        .await
        .unwrap();
    let _seen = get_until(&alice, &format!("apps/{store}/update"), |u| {
        u["policy"]["secondApprover"] == true
    })
    .await;
    // Alone, the member waits for a second approver.
    let e = alice
        .apps()
        .upgrade(
            &store,
            typed(json!({ "version": "0.1.1" })),
            Some(&mut alice_pk),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("SECOND_APPROVAL_REQUIRED"), "{e}");
    // With its unit, it moves under the instance's policy: the whole unit or nothing.
    let _run = alice
        .apps()
        .upgrade_unit(&notes, "2.0.0", Some(&mut alice_pk))
        .await
        .unwrap();
    let member = get_until(&alice, &format!("apps/{store}"), |a| {
        a["lastUpgrade"].is_object()
    })
    .await;
    assert_eq!(member["lastUpgrade"]["ok"], true, "{member}");
    assert_eq!(member["release"]["version"], "0.1.1", "{member}");
    let instance = get(&alice, &format!("apps/{notes}")).await.unwrap();
    assert_eq!(instance["release"]["version"], "2.0.0", "{instance}");
    // The instance's record carries the unit's class: red, the member's destination.
    assert_eq!(instance["lastUpgrade"]["class"], "red", "{instance}");
}
