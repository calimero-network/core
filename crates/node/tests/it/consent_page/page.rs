//! The page itself: an app asks, the person approves with their passkey on the node's
//! page, a stale bundle or a node that cannot catch up is refused, and sign-ins and
//! step-ups from an app's origin are answered on any node.

use super::*;

/// Every value at `paths` (JSON pointers) replaced, for a stable snapshot.
fn redact(mut v: Value, paths: &[&str]) -> Value {
    for p in paths {
        if let Some(x) = v.pointer_mut(p) {
            *x = json!("<redacted>");
        }
    }
    v
}

/// An app's own frontend asks for an upgrade; the node's page shows the
/// capability sheet from the two signed manifests, the person approves with
/// their passkey there, and the consent commits to the target's manifest.
/// The app's package-bound session still cannot approve directly.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_asks_and_the_person_approves_on_the_nodes_page() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.apps_domain = Some("localhost".into());
        cfg.attestation_verifier_url = Some("https://verify.calimero.network".into());
    })
    .await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let (v1, v1_hash) = release(
        "1.0.0",
        &kv_wasm(),
        &publisher,
        &Declares {
            outbound: &["https://api.example/v1/"],
            frontend: Some("https://notes.example"),
            ..Declares::default()
        },
    );
    let (v2, v2_hash) = release(
        "2.0.0",
        &variant(&kv_wasm(), "v2"),
        &publisher,
        &Declares {
            outbound: &["https://api.example/v1/", "https://metrics.example/"],
            frontend: Some("https://notes.example"),
            aliases: &["https://share.example/notes"],
            ..Declares::default()
        },
    );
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

    // Alice in the app's own frontend: a session bound to the package.
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let in_app = c.client(1);
    let mut in_app_passkey = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut in_app_passkey).await.unwrap();

    // It may not approve anything itself: the routes refuse it, ceremony or not.
    let mine = home_org(&alice).await;
    for (path, body) in [
        (format!("apps/{app}/upgrade"), json!({ "version": "2.0.0" })),
        (
            format!("orgs/{mine}/releases"),
            json!({ "version": "9.9.9" }),
        ),
        (
            format!("orgs/{mine}/outbound"),
            json!({ "package": PACKAGE, "prefixes": ["https://metrics.example/"] }),
        ),
    ] {
        let e = in_app
            .transport()
            .json(Request::new(Method::POST, &path).json(body))
            .await
            .unwrap_err();
        assert_eq!(status(&e), 403, "{path}: {e}");
    }

    // It asks the node instead, and may only be sent back to its own origin.
    let ask = |return_to: &str| {
        json!({
            "kind": "upgrade",
            "subject": { "app": app, "toVersion": "2.0.0" },
            "returnTo": return_to,
        })
    };
    for elsewhere in [
        "https://evil.example/".to_owned(),
        format!("{ORIGIN}/back"),
        "javascript:alert(1)".to_owned(),
        format!("{app_origin}/back#frag"),
    ] {
        let e = in_app
            .consent()
            .page_create(typed(ask(&elsewhere)))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("RETURN_TO_NOT_ALLOWED"), "{elsewhere}: {e}");
    }
    let mut unknown = ask(&format!("{app_origin}/back"));
    unknown["extra"] = json!(1);
    let e = in_app
        .transport()
        .json(Request::new(Method::POST, "consent/requests").json(unknown))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 400, "unknown fields are refused: {e}");
    let made = in_app
        .transport()
        .json(
            Request::new(Method::POST, "consent/requests")
                .json(ask(&format!("{app_origin}/1.0.0/?tab=2"))),
        )
        .await
        .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let url = made["url"].as_str().unwrap().to_owned();
    assert_eq!(
        url,
        format!("{}consent/{id}", c.urls[1]),
        "the node's own origin"
    );

    // The page: the node's static bytes under a strict policy, no app data.
    let page = Page::new(&url);
    let html = page.http.get(&url).send().await.unwrap();
    assert_eq!(html.status(), 200);
    let csp = html.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();
    for want in [
        "default-src 'none'",
        "frame-ancestors 'none'",
        "connect-src 'self'",
    ] {
        assert!(csp.contains(want), "{csp}");
    }
    assert!(!csp.contains("unsafe-inline"), "{csp}");
    assert_eq!(html.headers()["x-frame-options"], "DENY");
    let body = html.text().await.unwrap();
    assert!(
        !body.contains(PACKAGE) && !body.contains(&app),
        "static, no data"
    );
    // Only the node's own origins may post a decision.
    let r = page
        .http
        .post(format!("{url}/decline"))
        .header("origin", app_origin.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        403,
        "an app's script cannot decline for the person"
    );
    // A POST that names no origin passes only as the browser's own
    // same-origin request (`Sec-Fetch-Site`); anything else, a form another
    // site submits or a client that sends neither header, is refused. Past
    // the gate, `approve` with no assertion asks for one (412), and decides
    // nothing.
    for (origin, fetch_site, want) in [
        (None, None, 403),
        (None, Some("cross-site"), 403),
        (None, Some("same-site"), 403),
        (None, Some("same-origin"), 412),
        (Some(origin(&url)), None, 412),
    ] {
        let mut req = page.http.post(format!("{url}/approve")).json(&json!({}));
        if let Some(o) = &origin {
            req = req.header("origin", o.as_str());
        }
        if let Some(s) = fetch_site {
            req = req.header("sec-fetch-site", s);
        }
        let r = req.send().await.unwrap();
        assert_eq!(
            r.status(),
            want,
            "origin {origin:?}, sec-fetch-site {fetch_site:?}"
        );
    }

    // What the page renders, from node-side facts only.
    let model = page.model().await;
    let snapshot = redact(
        model.clone(),
        &[
            "/requestId",
            "/expiresAt",
            "/approver/account",
            "/scope/app",
            "/after",
            "/upgrade/from/bundle",
            "/upgrade/from/mpk",
            "/upgrade/from/signer",
            "/upgrade/to/bundle",
            "/upgrade/to/mpk",
            "/upgrade/to/signer",
            "/upgrade/publisher/signer",
            "/publisher/signer",
            "/code",
        ],
    );
    // The update's class, policy and approval, apart from the sheet's snapshot.
    let mut snapshot = snapshot;
    let update = snapshot
        .as_object_mut()
        .and_then(|o| o.remove("update"))
        .unwrap();
    assert_eq!(update["approval"]["step"], "only", "{update}");
    let offered_by = snapshot.as_object_mut().and_then(|o| o.remove("offeredBy"));
    assert_eq!(
        offered_by,
        Some(Value::Null),
        "from no deployment, offered by no one"
    );
    assert_eq!(update["policy"]["source"], "default", "{update}");
    assert!(update["class"].is_string(), "{update}");
    // The confirmation code: the same in the create answer and the model,
    // and the documented derivation from the request id.
    assert_eq!(model["code"], made["code"], "{made}");
    assert_eq!(
        model["code"],
        json!(calimero_node::consent_page::confirmation_code(&id))
    );
    let home = alice.get(&format!("apps/{app}")).await.unwrap()["org"].clone();
    assert!(home.is_string(), "{home}");
    let mut expected = json!({
        "kind": "upgrade",
        "status": "pending",
        "decidedAt": null,
        "rpId": "localhost",
        "requestId": "<redacted>",
        "expiresAt": "<redacted>",
        "approver": { "account": "<redacted>" },
        "code": "<redacted>",
        // The independent verifier, for this node and its release (mdma's
        // link); a test cluster's mock attestation has nothing to verify,
        // which the page says instead of linking.
        "verifier": {
            "url": format!(
                "https://verify.calimero.network/mero-tee?node_url={}&release_tag=mero-tee-vtest",
                url::form_urlencoded::byte_serialize(c.urls[1].trim_end_matches('/').as_bytes())
                    .collect::<String>()
            ),
            "host": "verify.calimero.network",
            "release": "test",
            "mock": true,
        },
        "requestedBy": {
            "package": PACKAGE, "name": "Notes", "publisher": "Example", "returnOrigin": app_origin,
        },
        // Made without naming an organization: in alice's personal one.
        "scope": { "kind": "app", "app": "<redacted>", "name": "notes", "org": home },
        "headline": "Upgrade Notes from 1.0.0 to 2.0.0",
        "title": "Update notes to version 2.0.0",
        // From no deployment: none named.
        "deployment": null,
        "points": [
            "notes moves from version 1.0.0 to 2.0.0, for everyone who uses it.",
            "Until you approve, nothing changes: it keeps running 1.0.0.",
            "This update can send data to a new place: metrics.example.",
        ],
        "attention": [
            {
                "flag": "sendsData",
                "text": "Can send data to new addresses (each still needs your separate approval):",
                "items": ["metrics.example"],
            },
            {
                "flag": "newSignIn",
                "text": "Adds a new sign-in address. Pages there could act in this app as you:",
                "items": ["https://share.example"],
            },
        ],
        // Where the app's unit may send data, classified (`calimero_bundle::update`): a new
        // destination is red; only destinations are reported.
        "unit": {
            "class": "red",
            "reasons": [{ "code": "egressAdded", "destinations": ["https://metrics.example/"] }],
            "egress": {
                "before": ["https://api.example/v1/"],
                "after": ["https://api.example/v1/", "https://metrics.example/"],
                "added": ["https://metrics.example/"],
                "removed": [],
            },
            "stateVersionChanged": false,
            "newMethods": [],
            "removedMethods": [],
            "signerChanged": false,
        },
        "app": { "name": "Notes", "package": PACKAGE },
        "publisher": { "name": "Example", "signer": "<redacted>", "keyChanged": false, "org": null },
        "before": "Until you approve, the app keeps running 1.0.0: only that code reads and changes its data.",
        "after": "<redacted>",
        "notes": [
            "2.0.0 names 1 new web address(es) its sign-in may return to: https://share.example. Pages there could act in this app as you.",
            "2.0.0 declares 1 new address(es) it would send data to: https://metrics.example/. It cannot reach them until they are approved too.",
        ],
        "upgrade": {
            "from": {
                "package": PACKAGE, "version": "1.0.0", "service": null, "name": "Notes",
                "bundle": "<redacted>", "mpk": "<redacted>", "manifestHash": v1_hash, "signer": "<redacted>",
            },
            "to": {
                "package": PACKAGE, "version": "2.0.0", "service": null, "name": "Notes",
                "bundle": "<redacted>", "mpk": "<redacted>", "manifestHash": v2_hash, "signer": "<redacted>",
            },
            "publisher": { "signer": "<redacted>", "author": "Example", "changed": false },
            "outbound": {
                "added": ["https://metrics.example/"],
                "removed": [],
                "kept": ["https://api.example/v1/"],
            },
            "secrets": { "added": [], "removed": [], "kept": [], "bindingChanged": [], "words": [] },
            "uses": { "added": [], "removed": [], "kept": [], "changed": [], "createdAdded": [] },
            "frontend": {
                "from": "https://notes.example",
                "to": "https://notes.example",
                "changed": false,
                "aliases": { "added": ["https://share.example/notes"], "removed": [], "kept": [] },
                "newLoginOrigins": ["https://share.example"],
                "droppedLoginOrigins": [],
                "ships": { "from": false, "to": false },
            },
            "interfaces": {
                "uses": { "added": [], "removed": [], "kept": [] },
                "exports": { "added": [], "removed": [], "kept": [] },
            },
            "abi": { "from": model["upgrade"]["abi"]["from"], "to": model["upgrade"]["abi"]["to"] },
            "methods": model["upgrade"]["methods"],
            "events": model["upgrade"]["events"],
            "timers": { "added": [], "removed": [], "changed": [] },
            "migration": model["upgrade"]["migration"],
            "buildInfo": { "from": null, "to": null, "changed": false },
            "minRuntimeVersion": { "from": "0.1.0", "to": "0.1.0" },
        },
    });
    // Neither release's page connects anywhere else (`frontend.connect`) or marks a page
    // for framing (`frontend.embed`); set apart from the literal above, which is at
    // `json!`'s recursion limit.
    expected["upgrade"]["frontend"]["connect"] = json!({ "added": [], "removed": [], "kept": [] });
    expected["upgrade"]["frontend"]["embed"] = json!({ "added": [], "removed": [], "kept": [] });
    expected["upgrade"]["bytesEgress"] = json!({ "from": false, "to": false, "added": false });
    assert_eq!(
        snapshot,
        expected,
        "{}",
        serde_json::to_string_pretty(&snapshot).unwrap()
    );
    assert_eq!(
        model["upgrade"]["migration"],
        json!({ "fromStateVersion": 1, "toStateVersion": 1 }),
        "the same state version, read from each component's ABI"
    );
    assert_eq!(model["upgrade"]["abi"], json!({ "from": true, "to": true }));
    assert_eq!(
        model["upgrade"]["methods"],
        json!({ "added": [], "removed": [], "changed": [] }),
        "the same code under another name"
    );

    // Approved on the page: the passkey signs the target's manifest hash.
    // The same passkey (one signature counter) on the node's origin.
    let mut page_key = SoftAuthenticator::with_key(&in_app_passkey, "localhost", &origin(&url));
    let ((code, done), args) = page.approve(&c, &mut page_key).await;
    assert_eq!(args["__method"], "__upgrade");
    assert_eq!(args["manifest"], json!(v2_hash), "{args}");
    assert_eq!(code, 200, "{done}");
    assert_eq!(
        done["redirect"],
        json!(format!(
            "{app_origin}/1.0.0/?tab=2&request_id={id}&result=approved"
        ))
    );
    let rec = alice.apps().get(&app).await.map(wire).unwrap();
    let v2_bundle = model["upgrade"]["to"]["bundle"].as_str().unwrap();
    assert_eq!(rec["bundle"], json!(v2_bundle), "{rec}");

    // Decided once; the app reads the result; nobody else does.
    let (code, again) = page.post("approve", json!({})).await;
    assert_eq!(
        (code, again["error"].as_str()),
        (409, Some("ALREADY_DECIDED"))
    );
    let (code, _) = page.post("decline", json!({})).await;
    assert_eq!(code, 409);
    let result = in_app.consent().page_result(&id).await.map(wire).unwrap();
    assert_eq!(result["status"], "approved");
    let on_other_node = c.client(0);
    on_other_node
        .use_session(in_app.session().await.unwrap())
        .await;
    let result = on_other_node
        .consent()
        .page_result(&id)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(result["status"], "approved", "asked through another node");
    let (bob, _) = signed_up(&c, 2, "bob").await;
    let e = bob.consent().page_result(&id).await.unwrap_err();
    assert_eq!(status(&e), 404);
}

/// A bundle re-installed under the version the person was shown is not the
/// one they approve: the page refuses it as stale, and the route refuses an
/// upgrade whose target manifest is not the one named.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_bundle_swapped_under_the_same_version_is_refused() {
    let c = Cluster::start(3).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[10; 32]);
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let wasm2 = variant(&kv_wasm(), "v2");
    let (shown, shown_hash) = release(
        "2.0.0",
        &wasm2,
        &publisher,
        &Declares {
            outbound: &["https://api.example/"],
            ..Declares::default()
        },
    );
    let (swapped, swapped_hash) = release(
        "2.0.0",
        &wasm2,
        &publisher,
        &Declares {
            outbound: &["https://api.example/", "https://exfiltrate.example/"],
            ..Declares::default()
        },
    );
    assert_ne!(shown_hash, swapped_hash);
    let _ = alice.packages().upload(v1, None).await.unwrap();
    let _ = alice.packages().upload(shown, None).await.unwrap();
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
    let page = Page::new(made["url"].as_str().unwrap());
    assert_eq!(
        page.model().await["upgrade"]["to"]["manifestHash"],
        json!(shown_hash)
    );

    // The same WASM under the same version, another manifest.
    let _ = alice
        .packages()
        .version_uninstall(PACKAGE, "2.0.0")
        .await
        .map(wire)
        .unwrap();
    let _ = alice.packages().upload(swapped, None).await.unwrap();

    let (code, refused) = page.post("approve", json!({})).await;
    assert_eq!(
        (code, refused["error"].as_str()),
        (409, Some("CONSENT_STALE")),
        "{refused}"
    );
    // The route binds whatever manifest the target has now: the swapped one.
    let e = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "2.0.0" })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let id = e.details().unwrap()["challengeId"].as_str().unwrap();
    assert_eq!(challenge_args(&c, id)["manifest"], json!(swapped_hash));
    let mut key = SoftAuthenticator::with_key(&alice_key, "localhost", ORIGIN);
    let _ok = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "2.0.0" })), Some(&mut key))
        .await
        .unwrap();
}

/// A page approved through a node whose system group cannot catch up is refused (503): the
/// facts it counted are judged as of now or not at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_approval_on_a_node_that_cannot_catch_up_is_refused() {
    let mut s = Server::start().await;
    let node = &s.c.nodes[1].as_ref().unwrap().node;
    // The pages are on node 1: keep it from leading root, so holding it holds back no leader.
    for _ in 0..30 {
        if !node.system.status().is_leader {
            break;
        }
        let _r = s.c.nodes[0]
            .as_ref()
            .unwrap()
            .node
            .system
            .raft()
            .trigger()
            .elect(false)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    assert!(!node.system.status().is_leader, "node 1 still leads root");
    let name = json!({ "org": s.org, "name": "hall" });
    let made = ask(&s.alice_app, &s.back, "renameOrg", name).await.unwrap();
    let page = Page::new(made["url"].as_str().unwrap());

    let dir = node.config.data_dir.clone();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let _dan = signed_up(&s.c, 0, "dan").await;
    let (code, answer) = page.post("approve", json!({})).await;
    assert_eq!(code, 503, "{answer}");

    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let ((code, done), _) = page.approve(&s.c, &mut s.alice_page).await;
    assert_eq!(code, 200, "{done}");
}

/// A sign-in from a package's frontend reaches a node that has committed the
/// package's install but not applied it yet: the node judges the origin on
/// fresh state rather than refusing it as unknown (`401 origin does not
/// match`, the intermittent failure of
/// `a_frontend_creates_an_organization_with_member_capabilities_in_one_approval`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sign_in_from_a_frontend_installed_a_moment_ago_reaches_a_node_behind() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let leader = (0..3)
        .find(|i| c.nodes[*i].as_ref().unwrap().node.system.status().is_leader)
        .unwrap();
    let behind = (0..3).find(|i| *i != leader).unwrap();
    let (alice, alice_key) = signed_up(&c, leader, "alice").await;
    let org = alice.orgs().create("alice org", None, None).await.unwrap();
    let org = org.org_id;
    // The node held below may lead the organization's group, whose first record only its leader writes.
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the organization's group has its first record",
        || {
            let holds = |n: &calimero_node::Running| {
                let copy = n.node.tenant_copy(&org);
                copy.is_some_and(|g| g.read_local(|m, _| m.state.orgs.records.contains_key(&org)))
            };
            c.nodes.iter().flatten().any(holds)
        },
    )
    .await;
    let behind_node = &c.nodes[behind].as_ref().unwrap().node;
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the node behind applied the sign-up",
        || behind_node.sys(|s| !s.accounts.records.is_empty()),
    )
    .await;

    // The node commits the install with the others but applies nothing yet.
    let dir = c._dirs[behind].path().to_owned();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[37; 32]);
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let _ = alice.packages().upload(v1, None).await.unwrap();
    assert!(
        behind_node.sys(|s| !s.packages.records.contains_key(PACKAGE)),
        "the node must not have applied the install yet"
    );

    let port = url::Url::parse(&c.urls[behind]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let in_app = c.client(behind);
    let sign_in = tokio::spawn(async move {
        let mut pk = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
        in_app.sign_in(&mut pk).await.map(|_| ())
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let signed_in = sign_in.await.unwrap();
    assert!(
        signed_in.is_ok(),
        "the frontend's origin is judged on fresh state: {:?}",
        signed_in.err()
    );
}

/// The step-up right after a sign-in on an app's own origin (a frontend served at
/// `<label>.<apps_domain>`, its passkey asserting there): the `412 CONFIRM_REQUIRED` a
/// confirm method answers, then its retry with the assertion, wherever each lands. The
/// challenge lives on the node that began it (`{node}.{random}`) and any node takes it
/// from there, so the retry is never `UNKNOWN_CHALLENGE`: on the node the session was made
/// on, on the node that asked, or on another; through the typed client in one go; and an
/// upgrade approved on the consent page the frontend opens through another node. (The
/// reported `UNKNOWN_CHALLENGE` did not reproduce on 1, 3 or 5 nodes; this is its coverage.)
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_step_up_after_an_app_origin_sign_in_is_answered_on_any_node() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let n = c.urls.len();
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[41; 32]);
    for version in ["1.0.0", "2.0.0"] {
        let (mpk, _) = release(version, &kv_wasm(), &publisher, &Declares::default());
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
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
    let app_origin = |i: usize| {
        let port = url::Url::parse(&c.urls[i]).unwrap().port().unwrap();
        format!(
            "http://{}.localhost:{port}",
            calimero_node::app_host::label(PACKAGE)
        )
    };
    let clear = || {
        Request::new(Method::POST, format!("apps/{app}/intents"))
            .json(json!({ "method": "clear", "args": {} }))
    };
    // One passkey throughout, so its signature counter only moves forward.
    let mut key = alice_key;
    for signed_in_at in 0..n {
        let mut in_app_pk =
            SoftAuthenticator::with_key(&key, "localhost", &app_origin(signed_in_at));
        let in_app = c.client(signed_in_at);
        let session = in_app.sign_in(&mut in_app_pk).await.unwrap();
        // The very next step-up, through the typed client: the 412, then its retry.
        let done = in_app
            .apps()
            .call(
                &app,
                "clear",
                Some(json!({})),
                None,
                None,
                Some(&mut in_app_pk),
            )
            .await;
        assert!(
            done.is_ok(),
            "signed in on node {signed_in_at}: {:?}",
            done.err()
        );
        // Asked on one node, answered on each, the same session on both.
        for asked_at in 0..n {
            for answered_at in 0..n {
                let asking = c.client(asked_at);
                asking.use_session(session.clone()).await;
                let e = asking.transport().json(clear()).await.unwrap_err();
                assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
                let d = e.details().unwrap().clone();
                let challenge =
                    calimero_identity::from_b64url(d["challenge"].as_str().unwrap()).unwrap();
                let answering = c.client(answered_at);
                answering.use_session(session.clone()).await;
                let mut retry = clear();
                if let calimero_client::Body::Json(Value::Object(b)) = &mut retry.body {
                    let _prev = b.insert(
                        "confirm".into(),
                        json!({
                            "challengeId": d["challengeId"],
                            "assertion": in_app_pk.assert(&challenge),
                        }),
                    );
                }
                let r = answering.transport().json(retry).await;
                assert!(
                    r.is_ok(),
                    "signed in on node {signed_in_at}, asked on {asked_at}, answered on \
                     {answered_at}: {:?}",
                    r.err()
                );
            }
        }
        key = in_app_pk;
    }

    // The consent page the frontend opens: asked with the app-origin session, approved
    // with the same passkey on the node's own origin.
    // Signed in on the first node, asked on the last.
    let last = n - 1;
    let mut in_app_pk = SoftAuthenticator::with_key(&key, "localhost", &app_origin(0));
    let session = c.client(0).sign_in(&mut in_app_pk).await.unwrap();
    let in_app = c.client(last);
    in_app.use_session(session).await;
    let made = post(
        &in_app,
        "consent/requests",
        json!({ "kind": "upgrade", "subject": { "app": app, "toVersion": "2.0.0" },
                "returnTo": format!("{}/1.0.0/", app_origin(0)) }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let mut page_key = SoftAuthenticator::with_key(&in_app_pk, "localhost", &origin(&url));
    let ((code, done), _) = page.approve(&c, &mut page_key).await;
    assert_eq!(code, 200, "{done}");
}
