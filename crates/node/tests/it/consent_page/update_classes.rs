//! An update's class and the approvals it takes: red updates wait for a second approver,
//! and an update no node can classify waits for every node or is approved red.

use super::*;

/// An organization's owner sets a policy that asks for a second approver, with a
/// passkey; a red update (a release adding a destination) then waits: the owner's upgrade
/// is refused before any passkey (`409 SECOND_APPROVAL_REQUIRED`), the owner logs the first
/// approval with their own passkey, `GET /apps/{app}/update` and `GET /orgs/{org}/updates`
/// show it waiting, and an admin's upgrade applies it, recorded red with both approvers. A
/// hold outside a day to a week is refused before the passkey; the app page refuses the
/// owner's upgrade before a page exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_red_update_waits_for_a_second_approver() {
    const TELEMETRY: &str = "https://telemetry.example/";
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[31; 32]);
    for (version, outbound) in [("1.0.0", &[][..]), ("2.0.0", &[TELEMETRY][..])] {
        let d = Declares {
            outbound,
            ..Declares::default()
        };
        let (mpk, _) = release(version, &kv_wasm(), &publisher, &d);
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let org = home_org(&alice).await;
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "admin" })), Some(&mut alice_pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _joined = bob.orgs().invite_redeem(&token).await.unwrap();
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0", "org": org }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let alice_id = account_of(&alice).await;
    let bob_id = account_of(&bob).await;

    // Nothing updates on its own by default: one approval, the defaults.
    let policy = get(&alice, &format!("apps/{notes}/upgrade-policy"))
        .await
        .unwrap();
    assert_eq!(policy["source"], "default", "{policy}");
    assert_eq!(
        policy["policy"],
        json!({ "autoApply": "never", "holdHours": 24, "secondApprover": false })
    );
    let path = format!("orgs/{org}/upgrade-policy");
    let bad = post(
        &alice,
        &path,
        json!({ "policy": { "secondApprover": true, "holdHours": 23 } }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&bad), 400, "{bad}");
    assert!(bad.to_string().contains("BAD_UPGRADE_POLICY"), "{bad}");
    let set = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, path.as_str())
                .json(json!({ "policy": { "secondApprover": true } })),
            &mut alice_pk,
        )
        .await
        .unwrap();
    assert_eq!(set["source"], "org", "{set}");
    let update = get_until(&alice, &format!("apps/{notes}/update"), |u| {
        u["policy"]["secondApprover"] == true
    })
    .await;
    let available = &update["available"];
    assert_eq!(available["version"], "2.0.0", "{update}");
    assert_eq!(available["class"], "red", "{update}");
    assert_eq!(available["approvalsNeeded"], 2, "{update}");
    assert_eq!(update["pendingApprovals"], json!([]), "{update}");

    // The owner approves first, with their own passkey; the update shows it waiting. The
    // answer is the shape `pendingApprovals` lists, read through the typed client.
    let approvals = format!("apps/{notes}/upgrade-approvals");
    let first = alice
        .apps()
        .approve_upgrade(&notes, "2.0.0", None, Some(&mut alice_pk))
        .await
        .unwrap();
    let approval = &first.approval;
    assert_eq!(
        (approval.app.as_str(), approval.by.as_str()),
        (notes.as_str(), alice_id.as_str()),
        "{first:?}"
    );
    assert_eq!(
        approval.class,
        calimero_client::types::PendingApprovalClass::Red,
        "{first:?}"
    );
    assert_eq!(
        approval.reasons.len(),
        1,
        "the destination it adds: {first:?}"
    );
    assert!(approval.targets.is_empty(), "{first:?}");
    assert_eq!(
        approval.expires_at,
        approval.at + calimero_node::types::MAX_APPROVAL_AGE_SECS,
        "{first:?}"
    );
    assert!(
        approval.extra.is_empty(),
        "nothing the schema leaves out: {first:?}"
    );
    // The owner alone: refused before any passkey, here and on the app's page.
    let e = alice
        .apps()
        .upgrade(
            &notes,
            typed(json!({ "version": "2.0.0" })),
            Some(&mut alice_pk),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("SECOND_APPROVAL_REQUIRED"), "{e}");
    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let in_app = c.client(0);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_pk, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    let refused = post(
        &in_app,
        "consent/requests",
        json!({ "kind": "upgrade", "subject": { "app": notes, "toVersion": "2.0.0" },
                "returnTo": format!("{app_origin}/1.0.0/") }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&refused), 409, "{refused}");
    assert!(
        refused.to_string().contains("SECOND_APPROVAL_REQUIRED"),
        "{refused}"
    );

    let again = post(&bob, &approvals, json!({ "version": "2.0.0" }))
        .await
        .unwrap_err();
    assert!(again.to_string().contains("APPROVAL_PENDING"), "{again}");
    let update = get_until(&bob, &format!("apps/{notes}/update"), |u| {
        u["pendingApprovals"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
    })
    .await;
    assert_eq!(update["pendingApprovals"][0]["by"], json!(alice_id));
    assert_eq!(update["available"]["approvedBy"], json!(alice_id));
    let listed = get(&bob, &format!("orgs/{org}/updates")).await.unwrap();
    assert_eq!(listed["updates"][0]["app"], json!(notes), "{listed}");
    assert_eq!(listed["updates"][0]["name"], "notes", "{listed}");
    let e = alice
        .apps()
        .upgrade(
            &notes,
            typed(json!({ "version": "2.0.0" })),
            Some(&mut alice_pk),
        )
        .await
        .unwrap_err();
    assert_eq!(
        e.code(),
        Some("SECOND_APPROVAL_REQUIRED"),
        "not the same person twice: {e}"
    );

    // The admin applies it: recorded red, with the first approver.
    let _done = bob
        .apps()
        .upgrade(
            &notes,
            typed(json!({ "version": "2.0.0" })),
            Some(&mut bob_pk),
        )
        .await
        .unwrap();
    let moved = get_until(&alice, &format!("apps/{notes}"), |a| {
        a["release"]["version"] == "2.0.0"
    })
    .await;
    let last = &moved["lastUpgrade"];
    assert_eq!(last["class"], "red", "{moved}");
    assert_eq!(last["reasons"][0]["code"], "egressAdded", "{moved}");
    assert_eq!(last["by"], json!(bob_id), "{moved}");
    assert_eq!(last["approvedBy"], json!(alice_id), "{moved}");
    let update = get(&alice, &format!("apps/{notes}/update")).await.unwrap();
    assert_eq!(update["pendingApprovals"], json!([]), "spent: {update}");
}

/// The update sheets: an update's sheet says its class in plain words. A green one
/// (nothing changes where data goes) is "Update with passkey" / "Not now"; a red one adding a
/// destination names it and leads with keeping the current version. Once the organization's
/// policy (set on the page) asks for a second approver, the owner's red sheet is "Approve (1 of
/// 2)" and logs the first approval; an admin unlocks the node's updates page with a passkey,
/// sees the update waiting with its class and the policy, opens its sheet from there, and
/// "Approve and update (2 of 2)" applies it. The updates page lists nothing before it is
/// unlocked, and stays open while the sheets it opens come and go.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_shows_its_class_and_takes_two_approvers_on_the_pages() {
    const TELEMETRY: &str = "https://telemetry.example/";
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let (bob, bob_key) = signed_up(&c, 1, "bob").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[41; 32]);
    for (version, outbound) in [
        ("1.0.0", &[][..]),
        ("1.0.1", &[][..]),
        ("2.0.0", &[TELEMETRY][..]),
    ] {
        let d = Declares {
            outbound,
            ..Declares::default()
        };
        let (mpk, _) = release(version, &kv_wasm(), &publisher, &d);
        let _ = alice
            .packages()
            .upload(mpk, Some(&home_org(&alice).await))
            .await
            .unwrap();
    }
    let org = home_org(&alice).await;
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "admin" })), Some(&mut alice_pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _joined = bob.orgs().invite_redeem(&token).await.unwrap();
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0", "org": org }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = made["appId"].as_str().unwrap().to_owned();
    let alice_id = account_of(&alice).await;
    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    let in_app = c.client(0);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_pk, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    // One authenticator per person on the node's page, so its counter moves on.
    let node_origin = origin(&c.urls[0]);
    let mut alice_page = SoftAuthenticator::with_key(&alice_in_app, "localhost", &node_origin);

    // The banner's line: `GET /apps/{app}/update` says it in the page's words.
    let update = get(&in_app, &format!("apps/{notes}/update")).await.unwrap();
    assert_eq!(
        update["available"]["summary"],
        "This update can send data to a new place: telemetry.example",
        "{update}"
    );

    // Green: nothing changes where data goes.
    let made = ask(
        &in_app,
        &back,
        "upgrade",
        json!({ "app": notes, "toVersion": "1.0.1" }),
    )
    .await
    .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let u = page.model().await["update"].clone();
    assert_eq!(u["class"], "green", "{u}");
    assert_eq!(u["summary"], "Nothing changes where your data goes", "{u}");
    assert_eq!(
        u["destinations"]["words"], "Unchanged: your data stays in Calimero",
        "{u}"
    );
    assert_eq!(u["approveLabel"], "Update with passkey", "{u}");
    assert_eq!(u["keepLabel"], "Not now", "{u}");
    assert_eq!(u["keepByDefault"], false, "{u}");
    assert_eq!(u["approval"]["step"], "only", "{u}");
    let (code, _) = page.post("decline", json!({})).await;
    assert_eq!(code, 200);

    // Red: a new destination, named, and keeping the current version leads.
    let made = ask(
        &in_app,
        &back,
        "upgrade",
        json!({ "app": notes, "toVersion": "2.0.0" }),
    )
    .await
    .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let u = page.model().await["update"].clone();
    assert_eq!(u["class"], "red", "{u}");
    assert_eq!(
        u["reasons"][0], "This update can send data to a new place: telemetry.example.",
        "{u}"
    );
    assert_eq!(
        u["destinations"]["added"],
        json!(["telemetry.example"]),
        "{u}"
    );
    assert_eq!(u["keepByDefault"], true, "{u}");
    assert_eq!(u["keepLabel"], "Keep 1.0.0", "{u}");
    assert_eq!(u["approveLabel"], "Approve with passkey", "{u}");
    assert_eq!(
        u["policy"]["words"][0], "You approve each update. Nothing changes until you do.",
        "{u}"
    );
    let (code, _) = page.post("decline", json!({})).await;
    assert_eq!(code, 200);

    // The organization's policy, changed on the page: a second approver for red updates.
    let made = ask(
        &in_app,
        &back,
        "updatePolicy",
        json!({ "org": org, "policy": { "secondApprover": true } }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    assert_eq!(model["kind"], "updatePolicy", "{model}");
    assert!(
        model["policy"]["afterWords"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("two owners or admins")),
        "{model}"
    );
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__set_upgrade_policy", "{args}");
    let _set = get_until(&alice, &format!("apps/{notes}/update"), |u| {
        u["policy"]["secondApprover"] == true
    })
    .await;

    // The owner's red sheet is now the first of two approvals.
    let made = ask(
        &in_app,
        &back,
        "upgrade",
        json!({ "app": notes, "toVersion": "2.0.0" }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let u = page.model().await["update"].clone();
    assert_eq!(u["approval"]["step"], "first", "{u}");
    assert_eq!(u["approveLabel"], "Approve (1 of 2)", "{u}");
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__approve_upgrade", "{args}");
    let _first = get_until(&alice, &format!("apps/{notes}/update"), |u| {
        u["available"]["approvedBy"] == json!(alice_id)
    })
    .await;
    // Not the same person twice.
    let again = refused(
        &in_app,
        &back,
        "upgrade",
        json!({ "app": notes, "toVersion": "2.0.0" }),
    )
    .await;
    assert_eq!(again, 409);

    // The admin's updates page: locked until their passkey, then the update waits there.
    let bob_in_app = c.client(0);
    let mut bob_in_app_passkey = SoftAuthenticator::with_key(&bob_key, "localhost", &app_origin);
    let _s = bob_in_app.sign_in(&mut bob_in_app_passkey).await.unwrap();
    let made = ask(&bob_in_app, &back, "updates", json!({})).await.unwrap();
    let hub_url = made["url"].as_str().unwrap().to_owned();
    assert!(hub_url.contains("/updates/"), "{made}");
    let served = reqwest::get(&hub_url).await.unwrap();
    assert_eq!(served.status(), 200);
    let hub = Page::new(&hub_url.replace("/updates/", "/consent/"));
    let locked = hub.model().await;
    assert_eq!(locked["kind"], "updates", "{locked}");
    assert_eq!(locked["locked"], true, "{locked}");
    assert!(locked.get("updates").is_none(), "{locked}");
    let (code, early) = hub
        .post(
            "open",
            json!({ "kind": "upgrade", "subject": { "app": notes, "toVersion": "2.0.0" } }),
        )
        .await;
    assert_eq!(code, 409, "{early}");
    let mut bob_page = SoftAuthenticator::with_key(&bob_in_app_passkey, "localhost", &node_origin);
    let ((code, done), args) = hub.approve(&c, &mut bob_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__view_updates", "{args}");
    let open = hub.model().await;
    assert_eq!(open["locked"], false, "{open}");
    let row = &open["updates"]["pending"][0];
    assert_eq!(row["app"], json!(notes), "{open}");
    assert_eq!(row["class"], "red", "{open}");
    assert_eq!(
        (&row["from"], &row["to"]),
        (&json!("1.0.0"), &json!("2.0.0"))
    );
    assert_eq!(row["approvedBy"], json!(alice_id), "{open}");
    assert_eq!(
        row["summary"], "This update can send data to a new place: telemetry.example",
        "{open}"
    );
    assert_eq!(
        open["updates"]["policies"][0]["policy"]["secondApprover"], true,
        "{open}"
    );

    // From the updates page, the update's sheet: the second approval applies it.
    let (code, child) = hub
        .post(
            "open",
            json!({ "kind": "upgrade", "subject": { "app": notes, "toVersion": "2.0.0" } }),
        )
        .await;
    assert_eq!(code, 200, "{child}");
    let url = child["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    let u = &model["update"];
    assert_eq!(u["approval"]["step"], "second", "{u}");
    assert_eq!(u["approveLabel"], "Approve and update (2 of 2)", "{u}");
    assert_eq!(
        model["requestedBy"]["returnOrigin"],
        json!(origin(&hub_url)),
        "{model}"
    );
    let ((code, done), _args) = page.approve(&c, &mut bob_page).await;
    assert_eq!(code, 200, "{done}");
    assert!(
        done["redirect"].as_str().unwrap().contains("/updates/"),
        "{done}"
    );
    let moved = get_until(&alice, &format!("apps/{notes}"), |a| {
        a["release"]["version"] == "2.0.0"
    })
    .await;
    assert_eq!(
        moved["lastUpgrade"]["approvedBy"],
        json!(alice_id),
        "{moved}"
    );
    // The updates page outlived the sheet it opened, and has nothing left to show.
    let after = hub.model().await;
    assert_eq!(after["updates"]["pending"], json!([]), "{after}");
}

/// An update the log cannot classify is approved and logged with its `unclassified`
/// reason only from `Feature::UnclassifiedUpdates` (1.0.0-rc.35): a node on rc.34 cannot
/// decode it and would stop its system group on it. While one node still advertises
/// rc.34, its first approval, its upgrade and its consent page are refused `409
/// FEATURE_NOT_ACTIVE` before any passkey (the client sent none), saying every node must
/// run rc.35 first; the update itself still shows red. Once every node runs rc.35 the
/// same approval and upgrade go through.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_unclassified_update_waits_for_every_node_on_the_release_that_decodes_it() {
    const RC34: &str = "1.0.0-rc.34";
    const RC35: &str = "1.0.0-rc.35";
    // Node 3 advertises rc.34, as a node not yet rolled onto this release does.
    let c = Cluster::start_with(3, |cfg| {
        cfg.apps_domain = Some("localhost".into());
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(RC34));
        }
    })
    .await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let (org, notes) = unit_with_an_uninstalled_member(&alice, &mut alice_pk, 53).await;
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "admin" })), Some(&mut alice_pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _joined = bob.orgs().invite_redeem(&token).await.unwrap();
    let update = get_until(&bob, &format!("apps/{notes}/update"), |u| {
        u["policy"]["secondApprover"] == true
    })
    .await;
    assert_eq!(update["available"]["class"], "red", "{update}");
    assert_eq!(
        update["available"]["reasons"][0]["code"], "unclassified",
        "shown red while it cannot be approved yet: {update}"
    );

    // Below rc.35: refused before any passkey (none is sent, so a step-up would answer 412).
    let not_active = |e: &calimero_client::Error, what: &str| {
        assert_eq!(e.code(), Some("FEATURE_NOT_ACTIVE"), "{what}: {e}");
        let d = e.details().unwrap();
        assert_eq!(d["feature"], "unclassifiedUpdates", "{what}: {e}");
        assert_eq!(d["needs"], RC35, "{what}: {e}");
        assert!(
            e.to_string()
                .contains(&format!("every node must run {RC35} or newer first")),
            "{what}: {e}"
        );
    };
    let e = alice
        .apps()
        .approve_upgrade(&notes, "2.0.0", None, None)
        .await
        .unwrap_err();
    not_active(&e, "the first approval");
    let e = bob
        .apps()
        .upgrade(&notes, typed(json!({ "version": "2.0.0" })), None)
        .await
        .unwrap_err();
    not_active(&e, "the upgrade");
    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let in_app = c.client(0);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_pk, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    let e = post(
        &in_app,
        "consent/requests",
        json!({ "kind": "upgrade", "subject": { "app": notes, "toVersion": "2.0.0" },
                "returnTo": format!("{app_origin}/1.0.0/") }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 409, "the consent page: {e}");
    assert!(e.to_string().contains("FEATURE_NOT_ACTIVE"), "{e}");
    let logged = c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .sys(|s| s.cluster_version.clone());
    assert_eq!(logged.as_deref(), Some(RC34), "held below rc.35");

    // Node 3 runs rc.35 now: the same approval and upgrade go through, logged red.
    calimero_node::testing::advertise_cluster_version(&c.urls[2], None);
    let mut alice_key = SoftAuthenticator::with_key(&alice_in_app, "localhost", ORIGIN);
    let first = alice
        .apps()
        .approve_upgrade(&notes, "2.0.0", None, Some(&mut alice_key))
        .await
        .unwrap();
    assert_eq!(
        wire(&first.approval.reasons)[0]["code"],
        "unclassified",
        "{first:?}"
    );
    let _done = bob
        .apps()
        .upgrade(
            &notes,
            typed(json!({ "version": "2.0.0" })),
            Some(&mut bob_pk),
        )
        .await
        .unwrap();
    let moved = get_until(&alice, &format!("apps/{notes}"), |a| {
        a["release"]["version"] == "2.0.0"
    })
    .await;
    assert_eq!(moved["lastUpgrade"]["class"], "red", "{moved}");
    assert_eq!(
        moved["lastUpgrade"]["reasons"][0]["code"], "unclassified",
        "{moved}"
    );
}

/// A red update of an app whose running release was uninstalled (allowed while another
/// release still ships its WASM) cannot be classified: the log no longer holds the side it
/// moves from. Under a `secondApprover` policy it still gets its first approval, recorded
/// red with the reason (`unclassified`, naming the release that is gone), and another
/// owner or admin applies it with that approval, the upgrade recorded red too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_red_update_from_an_uninstalled_release_is_approved_first_and_applied_second() {
    const TELEMETRY: &str = "https://telemetry.example/";
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[43; 32]);
    for (version, outbound) in [("1.0.0", &[][..]), ("2.0.0", &[TELEMETRY][..])] {
        let d = Declares {
            outbound,
            ..Declares::default()
        };
        let (mpk, _) = release(version, &kv_wasm(), &publisher, &d);
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let org = home_org(&alice).await;
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "admin" })), Some(&mut alice_pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _joined = bob.orgs().invite_redeem(&token).await.unwrap();
    let notes = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0", "org": org }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let alice_id = account_of(&alice).await;
    let bob_id = account_of(&bob).await;
    let _set = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{org}/upgrade-policy"))
                .json(json!({ "policy": { "secondApprover": true } })),
            &mut alice_pk,
        )
        .await
        .unwrap();
    // 2.0.0 ships the same WASM, so the release the app runs may go.
    let _gone = alice
        .packages()
        .version_uninstall(PACKAGE, "1.0.0")
        .await
        .unwrap();
    let _ = get_until(&bob, &format!("apps/{notes}/upgrade-policy"), |p| {
        p["policy"]["secondApprover"] == true
    })
    .await;

    // The first approval: red, the reason naming the release that is gone.
    let first = alice
        .apps()
        .approve_upgrade(&notes, "2.0.0", None, Some(&mut alice_pk))
        .await
        .unwrap();
    let approval = &first.approval;
    assert_eq!(approval.by, alice_id, "{first:?}");
    assert_eq!(
        approval.class,
        calimero_client::types::PendingApprovalClass::Red,
        "{first:?}"
    );
    assert_eq!(
        wire(&approval.reasons),
        json!([{ "code": "unclassified", "member": null, "package": PACKAGE, "version": "1.0.0" }]),
        "{first:?}"
    );
    // Alone, still the second approver's to apply.
    let e = alice
        .apps()
        .upgrade(
            &notes,
            typed(json!({ "version": "2.0.0" })),
            Some(&mut alice_pk),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("SECOND_APPROVAL_REQUIRED"), "{e}");

    // The admin applies it: the update shows the approval waiting, and the upgrade takes
    // it as the approval of this move.
    let update = get_until(&bob, &format!("apps/{notes}/update"), |u| {
        u["pendingApprovals"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
    })
    .await;
    assert_eq!(
        update["pendingApprovals"][0]["by"],
        json!(alice_id),
        "{update}"
    );
    let _done = bob
        .apps()
        .upgrade(
            &notes,
            typed(json!({ "version": "2.0.0" })),
            Some(&mut bob_pk),
        )
        .await
        .unwrap();
    let moved = get_until(&alice, &format!("apps/{notes}"), |a| {
        a["release"]["version"] == "2.0.0"
    })
    .await;
    let last = &moved["lastUpgrade"];
    assert_eq!(last["class"], "red", "{moved}");
    assert_eq!(last["by"], json!(bob_id), "{moved}");
    assert_eq!(last["approvedBy"], json!(alice_id), "{moved}");
    assert_eq!(last["reasons"][0]["code"], "unclassified", "{moved}");
}
