//! The account page: a passkey made there is held to no site, so it also approves on the
//! consent page, where one made on the app's own page is refused.

use calimero_client::Session;
use calimero_node::system::SystemCmd;
use ring::agreement;

use super::*;
use crate::refresh::{now, Holder};
use crate::sign_up::operator_invite;

/// The app's two keys: the non-extractable holder key its session is bound to, and the
/// one-time key the answer is sealed to.
struct HandoffKeys {
    holder: Holder,
    seal: Option<agreement::EphemeralPrivateKey>,
    seal_public: String,
}

impl HandoffKeys {
    fn new() -> Self {
        let rng = ring::rand::SystemRandom::new();
        let seal = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let seal_public = calimero_identity::b64url(seal.compute_public_key().unwrap().as_ref());
        Self {
            holder: Holder::new(),
            seal: Some(seal),
            seal_public,
        }
    }

    /// The holder's proof for refresh token `token`, now.
    fn proof(&self, token: &str) -> Value {
        self.holder.proof(token, now())
    }

    /// Open the answer in `redirect`'s fragment; `None` when this key does not open it.
    fn open(&mut self, redirect: &str) -> Option<Value> {
        let fragment = url::Url::parse(redirect).unwrap().fragment()?.to_owned();
        let pairs: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(fragment.as_bytes())
                .into_owned()
                .collect();
        let (state, sealed) = (pairs.get("state")?, pairs.get("box")?);
        let plain = calimero_node::account_page::open(self.seal.take()?, state, sealed)?;
        serde_json::from_slice(&plain).ok()
    }
}

/// `POST /account/requests` from the app's page, signed out: the answer or the refusal.
#[allow(
    clippy::result_large_err,
    reason = "the client's own error, passed through for the test to read its status"
)]
async fn request(
    c: &Cluster,
    keys: &HandoffKeys,
    back: &str,
    mode: &str,
    extra: Value,
) -> Result<Value, calimero_client::Error> {
    let mut body = json!({
        "package": PACKAGE,
        "returnTo": back,
        "holderKey": keys.holder.public,
        "sealKey": keys.seal_public,
        "mode": mode,
    });
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    post(&c.client(1), "account/requests", body).await
}

/// Sign up on the account page `url` with `pk` (made on the page's origin): the begin, the
/// registration, its `412` and the confirmation. Answers the last reply.
async fn sign_up_on_page(page: &Page, pk: &mut SoftAuthenticator) -> (u16, Value) {
    let (code, begun) = page.post("begin", json!({})).await;
    assert_eq!(code, 200, "{begun}");
    let challenge =
        calimero_identity::from_b64url(begun["options"]["challenge"].as_str().unwrap()).unwrap();
    let finish = json!({
        "challengeId": begun["challengeId"],
        "registration": pk.register(&challenge),
    });
    let (code, asked) = page.post("finish", finish.clone()).await;
    if code != 412 {
        return (code, asked);
    }
    assert_eq!(asked["error"], "CONFIRM_REQUIRED", "{asked}");
    let d = &asked["details"];
    let challenge = calimero_identity::from_b64url(d["challenge"].as_str().unwrap()).unwrap();
    let mut confirm = finish;
    confirm["confirm"] =
        json!({ "challengeId": d["challengeId"], "assertion": pk.assert(&challenge) });
    page.post("finish", confirm).await
}

/// Sign in on the account page with `pk`: the begin and the assertion.
async fn sign_in_on_page(page: &Page, pk: &mut SoftAuthenticator) -> (u16, Value) {
    let (code, begun) = page.post("begin", json!({})).await;
    assert_eq!(code, 200, "{begun}");
    let challenge =
        calimero_identity::from_b64url(begun["options"]["challenge"].as_str().unwrap()).unwrap();
    page.post(
        "finish",
        json!({ "challengeId": begun["challengeId"], "assertion": pk.assert(&challenge) }),
    )
    .await
}

/// A cluster serving `PACKAGE` under the apps domain, its publisher Alice: Alice's client and
/// passkey, the app's frontend origin and the `returnTo` its page names.
async fn served() -> (
    Cluster,
    calimero_client::Client,
    SoftAuthenticator,
    String,
    String,
) {
    let c = Cluster::start_with(3, |config| config.apps_domain = Some("localhost".into())).await;
    publish(c).await
}

/// [`served`] on `c`.
async fn publish(
    c: Cluster,
) -> (
    Cluster,
    calimero_client::Client,
    SoftAuthenticator,
    String,
    String,
) {
    let (alice, alice_pk) = signed_up_or_invited(&c).await;
    // In the operator's catalog, so anyone reads its name; its manifest names a frontend
    // the cluster neither serves nor registered.
    crate::package_origins::into_catalog(&c, notes_release("1.0.0")).await;
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    (c, alice, alice_pk, app_origin, back)
}

/// Release `version` of `PACKAGE`, by the one publisher, its manifest naming
/// [`NAMED_FRONTEND`].
fn notes_release(version: &str) -> Vec<u8> {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[41; 32]);
    let (mpk, _) = release(
        version,
        &variant(&kv_wasm(), version),
        &publisher,
        &Declares {
            frontend: Some(NAMED_FRONTEND),
            ..Declares::default()
        },
    );
    mpk
}

/// A frontend origin the release's manifest names, which the cluster neither serves nor
/// registered.
const NAMED_FRONTEND: &str = "https://notes.example";

/// Alice, signed up on the console with an operator's invite (so a closed cluster takes her).
async fn signed_up_or_invited(c: &Cluster) -> (calimero_client::Client, SoftAuthenticator) {
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _i = operator_invite(&ops, "sup_alice_00000000000", 1).await;
    let alice = c.client(0);
    let mut pk = SoftAuthenticator::new("localhost", ORIGIN);
    let _s = alice
        .sign_up_invited(&mut pk, "alice", Some("sup_alice_00000000000"))
        .await
        .unwrap();
    (alice, pk)
}

/// The session in an opened answer, as the client keeps one.
fn session_of(opened: &Value) -> Session {
    Session {
        account_id: opened["accountId"].as_str().unwrap().to_owned(),
        session_token: opened["sessionToken"].as_str().unwrap().to_owned(),
        expires_at: opened["expiresAt"].as_u64().unwrap(),
        refresh_token: opened["refreshToken"].as_str().unwrap().to_owned(),
    }
}

/// A sign-up on the account page hands the app a sealed, package-bound session (opened only by
/// its seal key, refreshed only by its holder key, used once); that passkey then approves on
/// the consent page, and an app-made one is refused on both pages.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_passkey_made_on_the_account_page_approves_on_the_consent_page() {
    // Dense: the consent page's install into a new organization runs on the page's node, which
    // a sparse cluster's client never reaches holding the new organization's copy.
    let c = Cluster::start_dense_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (c, alice, mut alice_pk, app_origin, back) = publish(c).await;
    let alice_id = account_of(&alice).await;
    let d = alice
        .deployments()
        .create(
            "notes",
            typed(json!({ "account": alice_id })),
            Some(&mut alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ok = alice
        .deployments()
        .offer(&d, "notes", PACKAGE, "1.0.0", Some(&mut alice_pk))
        .await
        .unwrap();
    // The person arrives from the deployment's own host.
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let dep_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::deployment_label(&d)
    );
    let dep_back = format!("{dep_origin}/");

    // A deployment's host speaks for that deployment alone; the package's host names one
    // that offers the package, never another's.
    let other_d = alice
        .deployments()
        .create(
            "other",
            typed(json!({ "account": alice_id })),
            Some(&mut alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let probe = HandoffKeys::new();
    for (to, named) in [(&dep_back, &other_d), (&back, &other_d)] {
        let e = request(&c, &probe, to, "signUp", json!({ "deployment": named }))
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("DEPLOYMENT_NOT_FOR_PACKAGE"), "{to}: {e}");
    }
    let e = request(
        &c,
        &probe,
        &back,
        "signUp",
        json!({ "deployment": "d".repeat(129) }),
    )
    .await
    .unwrap_err();
    assert!(
        e.to_string().contains("deployment id too long"),
        "an oversized id: {e}"
    );
    let named = request(&c, &probe, &back, "signUp", json!({ "deployment": d }))
        .await
        .unwrap();
    let named = Page::new(named["url"].as_str().unwrap()).model().await;
    assert_eq!(named["app"]["deployment"], json!(d), "{named}");

    let mut keys = HandoffKeys::new();
    let made = request(&c, &keys, &dep_back, "signUp", json!({ "name": "carol" }))
        .await
        .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let url = made["url"].as_str().unwrap().to_owned();
    assert_eq!(
        url,
        format!("{}account/{id}", c.urls[1]),
        "the node's own origin"
    );
    let page = Page::new(&url);
    let model = page.model().await;
    assert_eq!(model["mode"], "signUp", "{model}");
    assert_eq!(model["app"]["package"], PACKAGE, "{model}");
    assert_eq!(model["app"]["name"], "Notes", "{model}");
    assert_eq!(model["app"]["publisher"], "Example", "{model}");
    assert_eq!(model["app"]["returnOrigin"], dep_origin, "{model}");
    assert_eq!(
        model["app"]["deployment"],
        json!(d),
        "the host's deployment: {model}"
    );
    assert_eq!(model["name"], "carol", "{model}");

    let page_origin = origin(&url);
    let mut carol_pk = SoftAuthenticator::new("localhost", &page_origin);
    let (code, done) = sign_up_on_page(&page, &mut carol_pk).await;
    assert_eq!(code, 200, "{done}");
    assert!(
        done["setup"]["key"].is_string(),
        "a sign-up offers setup: {done}"
    );
    let redirect = done["redirect"].as_str().unwrap();
    assert!(
        redirect.starts_with(&format!("{dep_back}#state={id}&box=")),
        "{redirect}"
    );

    // Sealed to the app's key: another key does not open it, the app's does.
    let mut other = HandoffKeys::new();
    assert_eq!(other.open(redirect), None, "another key opens nothing");
    let opened = keys.open(redirect).expect("the app's key opens it");
    assert_eq!(opened["v"], 1, "{opened}");
    assert_eq!(opened["package"], PACKAGE, "{opened}");
    assert_eq!(
        opened["nodeUrl"],
        c.urls[1].trim_end_matches('/'),
        "{opened}"
    );
    let session = session_of(&opened);
    let claims = calimero_identity::peek_session(&session.session_token).unwrap();
    assert_eq!(
        (claims.app.as_deref(), claims.origin.as_deref()),
        (Some(PACKAGE), None),
        "bound to the package"
    );
    let in_app = c.client(1);
    in_app.use_session(session.clone()).await;
    let carol_id = account_of(&in_app).await;
    assert_eq!(carol_id, session.account_id);

    // Used once: the page and its ceremony are gone.
    let r = page.http.get(&url).send().await.unwrap();
    assert_eq!(r.status(), 404);
    let (code, _) = page.post("begin", json!({})).await;
    assert_eq!(code, 404, "a used request");

    // The refresh token is the holder key's: another key's proof does not refresh it.
    let token = session.refresh_token.clone();
    let thief = HandoffKeys::new();
    let e = post(
        &c.client(2),
        "auth/refresh",
        json!({ "refreshToken": token, "holderProof": thief.proof(&token) }),
    )
    .await
    .unwrap_err();
    assert!(e.to_string().starts_with("401 BAD_HOLDER_PROOF"), "{e}");
    let e = post(
        &c.client(2),
        "auth/refresh",
        json!({ "refreshToken": token }),
    )
    .await
    .unwrap_err();
    assert!(
        e.to_string().starts_with("401 HOLDER_PROOF_REQUIRED"),
        "{e}"
    );
    let fresh = post(
        &c.client(2),
        "auth/refresh",
        json!({ "refreshToken": token, "holderProof": keys.proof(&token) }),
    )
    .await
    .unwrap();
    assert!(fresh["sessionToken"].is_string(), "{fresh}");

    // The account passkey approves on the consent page: a new organization...
    let mut carol_page = SoftAuthenticator::with_key(&carol_pk, "localhost", &page_origin);
    let (_model, args, result) = approved(
        &c,
        &in_app,
        &dep_back,
        "createOrg",
        json!({ "name": "carol org" }),
        &mut carol_page,
    )
    .await;
    assert_eq!(args["__method"], "__create_org", "{args}");
    assert!(result["outcome"]["orgId"].is_string(), "{result}");
    // ...and an install from a deployment into a new organization.
    let (_model, args, result) = approved(
        &c,
        &in_app,
        &dep_back,
        "install",
        json!({ "package": PACKAGE, "deployment": d, "name": "notes", "newOrg": { "name": "Carol's" } }),
        &mut carol_page,
    )
    .await;
    assert_eq!(args["__method"], "__create_instance", "{args}");
    let inst = result["outcome"]["appId"].as_str().unwrap().to_owned();
    let at = |v: &Value| v["release"]["version"].clone();
    let made = get_until(&in_app, &format!("apps/{inst}"), |a| {
        a["deployment"] == json!(d)
    })
    .await;
    assert_eq!(at(&made), "1.0.0", "{made}");

    // ...and its update: the developer moves the deployment's offer to a new release, which
    // moves no instance; Carol, its owner, approves the update sheet, and only then it moves.
    crate::package_origins::into_catalog(&c, notes_release("2.0.0")).await;
    let _ok = alice
        .deployments()
        .offer(&d, "notes", PACKAGE, "2.0.0", Some(&mut alice_pk))
        .await
        .unwrap();
    let u = get_until(&in_app, &format!("apps/{inst}/update"), |u| {
        u["available"]["version"] == "2.0.0"
    })
    .await;
    assert_eq!(u["available"]["source"], "deployment", "{u}");
    assert_eq!(u["mayApprove"], json!(true), "{u}");
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let still = get(&in_app, &format!("apps/{inst}")).await.unwrap();
    assert_eq!(
        at(&still),
        "1.0.0",
        "not before its owner approves: {still}"
    );
    let (model, args, _) = approved(
        &c,
        &in_app,
        &dep_back,
        "upgrade",
        json!({ "app": inst }),
        &mut carol_page,
    )
    .await;
    assert_eq!(model["upgrade"]["to"]["version"], "2.0.0", "{model}");
    assert_eq!(args["__method"], "__upgrade", "{args}");
    let moved = get_until(&in_app, &format!("apps/{inst}"), |a| at(a) == "2.0.0").await;
    assert_eq!(moved["deployment"], json!(d), "{moved}");

    // The same passkey signs in on the account page, and on the app's own page.
    let mut keys = HandoffKeys::new();
    let made = request(&c, &keys, &back, "signIn", json!({}))
        .await
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    assert_eq!(page.model().await["mode"], "signIn");
    let (code, done) = sign_in_on_page(&page, &mut carol_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(done.get("setup"), None, "a sign-in has no setup: {done}");
    let opened = keys.open(done["redirect"].as_str().unwrap()).unwrap();
    assert_eq!(opened["accountId"], json!(carol_id), "{opened}");
    let mut on_app = SoftAuthenticator::with_key(&carol_page, "localhost", &app_origin);
    let again = c.client(2).sign_in(&mut on_app).await.unwrap();
    assert_eq!(again.account_id, carol_id);

    // A passkey made on the app's own page answers there alone.
    let dave_app = c.client(1);
    let mut dave_pk = SoftAuthenticator::new("localhost", &app_origin);
    let _s = dave_app
        .sign_up_at(&mut dave_pk, "dave", Some(&app_origin))
        .await
        .unwrap();
    let made = ask(&dave_app, &back, "createOrg", json!({ "name": "dave org" }))
        .await
        .unwrap();
    let consent = Page::new(made["url"].as_str().unwrap());
    let mut dave_page = SoftAuthenticator::with_key(&dave_pk, "localhost", &page_origin);
    let ((code, refused), _) = consent.approve(&c, &mut dave_page).await;
    assert_eq!(code, 403, "{refused}");
    assert_eq!(refused["error"], "ASSERTION_REFUSED", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("add a Calimero passkey"),
        "says what to do: {refused}"
    );
    let keys = HandoffKeys::new();
    let made = request(&c, &keys, &back, "signIn", json!({}))
        .await
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let (code, refused) = sign_in_on_page(&page, &mut dave_page).await;
    assert_eq!(code, 401, "a site's passkey on the account page: {refused}");
    assert_eq!(refused["details"]["reason"], "SITE_PASSKEY", "{refused}");
    let said = refused["message"].as_str().unwrap();
    assert!(
        said.contains("back to the app") && !said.contains("account page"),
        "{refused}"
    );
}

/// The account page refuses a bad `returnTo`, package, key or body before anything is held;
/// a request lapses, a cancelled one is gone, and posts must come from the node's origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_account_request_is_held_to_the_packages_own_origins() {
    let (c, alice, _alice_pk, app_origin, back) = served().await;
    let keys = HandoffKeys::new();
    let code = |e: calimero_client::Error| e.code().map(str::to_owned).unwrap_or_default();
    for bad in [
        "https://evil.example/".to_owned(),
        // Named by the manifest, but neither served nor registered: no session goes there.
        format!("{NAMED_FRONTEND}/"),
        // The cluster's own origin is not the app's.
        format!("{ORIGIN}/"),
        // Another package's host.
        back.replace(
            &calimero_node::app_host::label(PACKAGE),
            &calimero_node::app_host::label("com.test.other"),
        ),
        format!("{back}#frag"),
    ] {
        let e = request(&c, &keys, &bad, "signUp", json!({}))
            .await
            .unwrap_err();
        assert_eq!(code(e), "RETURN_TO_NOT_ALLOWED", "{bad}");
    }
    let e = request(
        &c,
        &keys,
        &back,
        "signUp",
        json!({ "package": "com.test.nothing" }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 404, "{e}");
    let e = request(
        &c,
        &keys,
        &back,
        "signUp",
        json!({ "sealKey": calimero_identity::b64url(&[4; 65]) }),
    )
    .await
    .unwrap_err();
    assert_eq!(code(e), "BAD_SEAL_KEY");
    let e = request(&c, &keys, &back, "signUp", json!({ "holderKey": "AAAA" }))
        .await
        .unwrap_err();
    assert_eq!(code(e), "BAD_HOLDER_KEY");
    let e = request(&c, &keys, &back, "signIn", json!({ "name": "x" }))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 400, "{e}");
    let e = request(&c, &keys, &back, "signUp", json!({ "extra": 1 }))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 400, "unknown fields: {e}");
    let long = "i".repeat(129);
    let e = request(&c, &keys, &back, "signUp", json!({ "invite": long }))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 400, "an invite past its bound: {e}");

    // A served path under the package's origin is its own.
    let made = request(
        &c,
        &keys,
        &format!("{app_origin}/1.0.0/?tab=2"),
        "signUp",
        json!({}),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    // The page: the node's static bytes under the consent page's policy, no app data.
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
        "form-action 'none'",
        "script-src 'sha256-",
        "style-src 'sha256-",
    ] {
        assert!(csp.contains(want), "{csp}");
    }
    assert!(!csp.contains("unsafe-inline"), "{csp}");
    for (h, want) in [
        ("x-frame-options", "DENY"),
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
    ] {
        assert_eq!(html.headers()[h], want, "{h}");
    }
    let body = html.text().await.unwrap();
    assert!(!body.contains(PACKAGE), "static, no data");
    // Only the node's own origins post to it.
    let r = page
        .http
        .post(format!("{url}/begin"))
        .header("origin", app_origin.as_str())
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "the app's script cannot drive the page");
    // A finish names the ceremony the page began.
    let mut pk = SoftAuthenticator::new("localhost", &origin(&url));
    let begun = alice
        .auth()
        .register_begin(Some("eve"), None, None, None)
        .await
        .unwrap();
    let challenge =
        calimero_identity::from_b64url(begun.options["challenge"].as_str().unwrap()).unwrap();
    let (code_, wrong) = page
        .post(
            "finish",
            json!({ "challengeId": begun.challenge_id, "registration": pk.register(&challenge) }),
        )
        .await;
    assert_eq!(
        (code_, wrong["error"].as_str()),
        (400, Some("WRONG_CHALLENGE")),
        "{wrong}"
    );

    // One ceremony at a time: a new begin supersedes the last, which the node forgets.
    let held = |id: &str| {
        c.nodes
            .iter()
            .flatten()
            .any(|n| n.node.challenges.lock().unwrap().get(id).is_some())
    };
    let (_, first) = page.post("begin", json!({})).await;
    let first = first["challengeId"].as_str().unwrap().to_owned();
    assert!(held(&first));
    let (_, second) = page.post("begin", json!({})).await;
    assert!(!held(&first), "the superseded ceremony is gone");
    let second = second["challengeId"].as_str().unwrap().to_owned();
    assert!(held(&second));

    // Cancelled: back to the app with nothing, and gone, its ceremony with it.
    let (code_, cancelled) = page.post("cancel", json!({})).await;
    assert_eq!(code_, 200, "{cancelled}");
    let id = made["requestId"].as_str().unwrap();
    assert_eq!(
        cancelled["redirect"],
        format!("{app_origin}/1.0.0/?tab=2#state={id}&cancelled=1")
    );
    let (code_, _) = page.post("begin", json!({})).await;
    assert_eq!(code_, 404);
    assert!(!held(&second), "a cancelled page's ceremony is gone");

    // Lapsed: refused, nothing to sign.
    let made = request(&c, &keys, &back, "signUp", json!({}))
        .await
        .unwrap();
    let id = made["requestId"].as_str().unwrap();
    for n in c.nodes.iter().flatten() {
        n.node.account_requests.lapse(id);
    }
    let page = Page::new(made["url"].as_str().unwrap());
    let (code_, _) = page.post("begin", json!({})).await;
    assert_eq!(code_, 404, "a lapsed request");
}

/// A closed cluster refuses an account request before any page, and takes it with an
/// operator's invite, which the page's sign-up spends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_account_page_follows_the_sign_up_policy() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.apps_domain = Some("localhost".into());
        cfg.governance.sign_up = calimero_node::system::SignUp::Closed;
    })
    .await;
    let (c, _alice, _pk, _app_origin, back) = publish(c).await;
    let keys = HandoffKeys::new();
    let e = request(&c, &keys, &back, "signUp", json!({}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("SIGN_UP_REFUSED"), "{e}");
    let e = request(
        &c,
        &keys,
        &back,
        "signUp",
        json!({ "invite": "sup_made_up_00000000" }),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Some("SIGN_UP_REFUSED"), "{e}");

    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _i = operator_invite(&ops, "sup_carol_00000000000", 1).await;
    let mut keys = HandoffKeys::new();
    let made = request(
        &c,
        &keys,
        &back,
        "signUp",
        json!({ "invite": "sup_carol_00000000000" }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    assert_eq!(page.model().await["invited"], true);
    let mut pk = SoftAuthenticator::new("localhost", &origin(&url));
    let (code, done) = sign_up_on_page(&page, &mut pk).await;
    assert_eq!(code, 200, "{done}");
    assert!(keys.open(done["redirect"].as_str().unwrap()).is_some());

    // The invite is spent: another request with it is refused.
    let e = request(
        &c,
        &HandoffKeys::new(),
        &back,
        "signUp",
        json!({ "invite": "sup_carol_00000000000" }),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Some("SIGN_UP_REFUSED"), "{e}");
}

/// After a sign-up the page offers a recovery code and a second passkey, approved with the new
/// one; only the page holds the setup key, and `done` ends the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_account_page_offers_a_recovery_code_and_a_second_passkey_after_sign_up() {
    let (c, _alice, _alice_pk, _app_origin, back) = served().await;
    let keys = HandoffKeys::new();
    let made = request(&c, &keys, &back, "signUp", json!({ "name": "erin" }))
        .await
        .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let page_origin = origin(&url);
    let mut pk = SoftAuthenticator::new("localhost", &page_origin);
    let (code, done) = sign_up_on_page(&page, &mut pk).await;
    assert_eq!(code, 200, "{done}");
    let key = done["setup"]["key"].as_str().unwrap().to_owned();
    let redirect = done["redirect"].as_str().unwrap().to_owned();

    // Only with the page's key; never a ceremony again.
    let (code, refused) = page
        .post(
            "setup/recovery",
            json!({ "setupKey": calimero_identity::b64url(&[7; 32]) }),
        )
        .await;
    assert_eq!(code, 403, "{refused}");
    let (code, _) = page.post("begin", json!({})).await;
    assert_eq!(code, 404, "the ceremony is over");
    // Only from the node's own origin.
    let r = page
        .http
        .post(format!("{url}/setup/recovery"))
        .header("origin", "https://evil.example")
        .json(&json!({ "setupKey": key }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);

    // A recovery code: 412, the new passkey approves, the code is answered once.
    let (code, asked) = page
        .post("setup/recovery", json!({ "setupKey": key }))
        .await;
    assert_eq!(code, 412, "{asked}");
    let d = &asked["details"];
    let challenge = calimero_identity::from_b64url(d["challenge"].as_str().unwrap()).unwrap();
    let (code, recovery) = page
        .post(
            "setup/recovery",
            json!({ "setupKey": key, "confirm": { "challengeId": d["challengeId"], "assertion": pk.assert(&challenge) } }),
        )
        .await;
    assert_eq!(code, 200, "{recovery}");
    assert!(
        recovery["code"].as_str().is_some_and(|c| !c.is_empty()),
        "{recovery}"
    );

    // A second passkey: made on the page's origin, approved with the first.
    let (code, begun) = page
        .post("setup/passkey/begin", json!({ "setupKey": key }))
        .await;
    assert_eq!(code, 200, "{begun}");
    assert_eq!(
        begun["options"]["excludeCredentials"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "{begun}"
    );
    let mut second = SoftAuthenticator::new("localhost", &page_origin);
    let challenge =
        calimero_identity::from_b64url(begun["options"]["challenge"].as_str().unwrap()).unwrap();
    let finish = json!({
        "setupKey": key,
        "challengeId": begun["challengeId"],
        "registration": second.register(&challenge),
    });
    let (code, asked) = page.post("setup/passkey/finish", finish.clone()).await;
    assert_eq!(code, 412, "{asked}");
    let d = &asked["details"];
    let challenge = calimero_identity::from_b64url(d["challenge"].as_str().unwrap()).unwrap();
    let mut confirm = finish;
    confirm["confirm"] =
        json!({ "challengeId": d["challengeId"], "assertion": pk.assert(&challenge) });
    let (code, added) = page.post("setup/passkey/finish", confirm).await;
    assert_eq!(code, 200, "{added}");
    assert!(added["credentialId"].is_string(), "{added}");

    // Done: back to the app with the session the finish sealed, and the request is gone.
    let (code, finished) = page.post("setup/done", json!({ "setupKey": key })).await;
    assert_eq!(code, 200, "{finished}");
    assert_eq!(finished["redirect"], json!(redirect));
    let (code, _) = page
        .post("setup/recovery", json!({ "setupKey": key }))
        .await;
    assert_eq!(code, 404, "used once");
    let mut keys = keys;
    let opened = keys.open(&redirect).unwrap();

    // Both passkeys are the account's, held to no site: each signs in on the cluster's own
    // origin, and the account holds the recovery code.
    for k in [&pk, &second] {
        let mut on_cluster = SoftAuthenticator::with_key(k, "localhost", ORIGIN);
        let console = c.client(0);
        let s = console.sign_in(&mut on_cluster).await.unwrap();
        assert_eq!(json!(s.account_id), opened["accountId"]);
        let me = console.auth().me().await.map(wire).unwrap();
        assert_eq!(me["recoveryCode"], true, "{me}");
        assert_eq!(me["passkeys"].as_array().map(Vec::len), Some(2), "{me}");
    }
}

/// The account page finishes only the sign-in ceremony it began: an assertion over a
/// challenge begun anywhere else is refused there, whatever else the finish names.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_account_page_finishes_only_the_sign_in_it_began() {
    let (c, _alice, _alice_pk, _app_origin, back) = served().await;
    let made = request(
        &c,
        &HandoffKeys::new(),
        &back,
        "signUp",
        json!({ "name": "frank" }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let mut pk = SoftAuthenticator::new("localhost", &origin(&url));
    let (code, done) = sign_up_on_page(&Page::new(&url), &mut pk).await;
    assert_eq!(code, 200, "{done}");

    let keys = HandoffKeys::new();
    let made = request(&c, &keys, &back, "signIn", json!({}))
        .await
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let (code, ours) = page.post("begin", json!({})).await;
    assert_eq!(code, 200, "{ours}");
    // A sign-in begun outside the page, stating the same holder key.
    let elsewhere = post(
        &c.client(1),
        "auth/passkey/login/begin",
        json!({ "holderKey": keys.holder.public }),
    )
    .await
    .unwrap();
    let challenge =
        calimero_identity::from_b64url(elsewhere["options"]["challenge"].as_str().unwrap())
            .unwrap();
    let (code, refused) = page
        .post(
            "finish",
            json!({
                "challengeId": elsewhere["challengeId"],
                "confirm": { "challengeId": ours["challengeId"] },
                "assertion": pk.assert(&challenge),
            }),
        )
        .await;
    assert_eq!(code, 400, "{refused}");
    assert_eq!(refused["error"], "WRONG_CHALLENGE", "{refused}");
}

/// A passkey removed from the account no longer signs in on the account page: the finish is
/// refused and the app is given no session.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_passkey_cannot_sign_in_on_the_account_page() {
    let (c, alice, mut alice_pk, _app_origin, back) = served().await;
    let mut extra = SoftAuthenticator::new("localhost", ORIGIN);
    let cred = alice.add_passkey(&mut extra, &mut alice_pk).await.unwrap();
    let _ok = alice
        .auth()
        .passkey_remove(&cred, Some(&mut alice_pk))
        .await
        .unwrap();

    let keys = HandoffKeys::new();
    let made = request(&c, &keys, &back, "signIn", json!({}))
        .await
        .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let mut removed = SoftAuthenticator::with_key(&extra, "localhost", &origin(&url));
    let (code, refused) = sign_in_on_page(&Page::new(&url), &mut removed).await;
    assert!(code >= 400, "{code} {refused}");
    assert!(refused.get("redirect").is_none(), "{refused}");
}

/// A client that is no browser may claim the node's own origin; without the account's passkey
/// it still signs no one in, and the account's own passkey still works after.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_forged_origin_with_another_key_signs_no_one_in() {
    let (c, _alice, alice_pk, _app_origin, back) = served().await;
    let keys = HandoffKeys::new();

    let made = request(&c, &keys, &back, "signIn", json!({}))
        .await
        .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let mut forged = SoftAuthenticator::new("localhost", &origin(&url));
    forged.set_credential_id(calimero_identity::from_b64url(&alice_pk.credential_id()).unwrap());
    let (code, refused) = sign_in_on_page(&Page::new(&url), &mut forged).await;
    assert!(code >= 400, "{code} {refused}");
    assert!(refused.get("redirect").is_none(), "{refused}");

    let made = request(&c, &keys, &back, "signIn", json!({}))
        .await
        .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let mut real = SoftAuthenticator::with_key(&alice_pk, "localhost", &origin(&url));
    let (code, ok) = sign_in_on_page(&Page::new(&url), &mut real).await;
    assert_eq!(code, 200, "{ok}");
}

/// The seed of the test gate's Ed25519 key.
const GATE_SEED: [u8; 32] = [9; 32];

/// An admission the test gate signs for request `id` of deployment `d`, lapsing at `expires`.
fn admission(d: &str, id: &str, expires: u64) -> Value {
    let (_key, signature) = calimero_node::proof::sign_admission(&GATE_SEED, d, id, expires);
    json!({ "expiresAt": expires, "signature": signature })
}

/// A sign-up through a deployment whose managers named a sign-up gate goes to the gate before
/// any passkey is made: the model names the gate's URL with the request bound in, a begin
/// without an admission is refused `403 ADMISSION_REQUIRED`, as is one signed for another
/// request, an expired one, or one lasting too long; the gate's admission for this request
/// lets the sign-up go on. A sign-in, and a sign-up through a deployment with no gate, never
/// see it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deployments_gate_admits_a_sign_up_before_its_passkey() {
    let (c, alice, mut alice_pk, _app_origin, back) = served().await;
    let alice_id = account_of(&alice).await;
    let d = alice
        .deployments()
        .create(
            "notes",
            typed(json!({ "account": alice_id })),
            Some(&mut alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ok = alice
        .deployments()
        .offer(&d, "notes", PACKAGE, "1.0.0", Some(&mut alice_pk))
        .await
        .unwrap();

    // The page is served by another node than the one that took the write.
    assert!(c.nodes[1].as_ref().unwrap().node.sys_fresh().await);
    // No gate yet: a sign-up through the deployment begins at once.
    let keys = HandoffKeys::new();
    let made = request(&c, &keys, &back, "signUp", json!({ "deployment": d }))
        .await
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    assert_eq!(page.model().await["gate"], Value::Null);
    let (code, _) = page.post("begin", json!({})).await;
    assert_eq!(code, 200);

    // A manager names the gate, with a passkey; anyone else cannot.
    let (gate_key, _) = calimero_node::proof::sign_admission(&GATE_SEED, "", "", 0);
    let gate_url = "http://localhost:1/gate";
    let set = |gate: Value| {
        Request::new(Method::PUT, format!("deployments/{d}/gate")).json(json!({ "gate": gate }))
    };
    let named = alice
        .transport()
        .confirmed(
            set(json!({ "url": gate_url, "key": gate_key })),
            &mut alice_pk,
        )
        .await
        .unwrap();
    assert_eq!(named["gate"]["url"], gate_url, "{named}");
    let bad = alice
        .transport()
        .confirmed(
            set(json!({ "url": "http://gate.example/", "key": gate_key })),
            &mut alice_pk,
        )
        .await
        .unwrap_err();
    assert!(bad.to_string().starts_with("400"), "{bad}");

    assert!(c.nodes[1].as_ref().unwrap().node.sys_fresh().await);
    let keys = HandoffKeys::new();
    let made = request(&c, &keys, &back, "signUp", json!({ "deployment": d }))
        .await
        .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    let to = url::Url::parse(model["gate"]["url"].as_str().unwrap()).unwrap();
    let q: std::collections::HashMap<String, String> = to.query_pairs().into_owned().collect();
    assert_eq!(
        (
            q["request"].as_str(),
            q["deployment"].as_str(),
            q["return"].as_str()
        ),
        (id.as_str(), d.as_str(), url.as_str()),
        "{to}"
    );
    assert_eq!(model["gate"]["admitted"], false, "{model}");

    // Without an admission: refused, naming the gate; nothing was begun.
    let (code, e) = page.post("begin", json!({})).await;
    assert_eq!(
        (code, e["error"].as_str()),
        (403, Some("ADMISSION_REQUIRED")),
        "{e}"
    );
    assert_eq!(e["details"]["gate"], model["gate"]["url"], "{e}");

    // Signed for another request, expired, or lasting past the limit: refused.
    let soon = now() + 60;
    let other = request(
        &c,
        &HandoffKeys::new(),
        &back,
        "signUp",
        json!({ "deployment": d }),
    )
    .await
    .unwrap();
    let other_id = other["requestId"].as_str().unwrap();
    let too_long = now() + calimero_node::account_page::MAX_ADMISSION_SECS + 3600;
    for (why, a) in [
        ("another request's", admission(&d, other_id, soon)),
        ("expired", admission(&d, &id, now() - 1)),
        ("too long", admission(&d, &id, too_long)),
        ("another deployment's", admission("other", &id, soon)),
        (
            "an oversized signature",
            json!({ "expiresAt": soon, "signature": "A".repeat(129) }),
        ),
    ] {
        let (code, e) = page.post("begin", json!({ "admission": a })).await;
        assert_eq!(
            (code, e["error"].as_str()),
            (403, Some("ADMISSION_REQUIRED")),
            "{why}: {e}"
        );
        if why == "an oversized signature" {
            assert!(
                e["message"]
                    .as_str()
                    .unwrap()
                    .contains("a malformed admission"),
                "{e}"
            );
        }
    }

    // This request's admission: the sign-up goes on, and the request keeps that it passed.
    let (code, begun) = page
        .post("begin", json!({ "admission": admission(&d, &id, soon) }))
        .await;
    assert_eq!(code, 200, "{begun}");
    assert_eq!(page.model().await["gate"]["admitted"], true);
    let mut pk = SoftAuthenticator::new("localhost", &origin(&url));
    let (code, done) = sign_up_on_page(&page, &mut pk).await;
    assert_eq!(code, 200, "{done}");
    assert!(done["redirect"].is_string(), "{done}");

    // A sign-in through the same deployment never goes to the gate.
    let made = request(
        &c,
        &HandoffKeys::new(),
        &back,
        "signIn",
        json!({ "deployment": d }),
    )
    .await
    .unwrap();
    let signin = Page::new(made["url"].as_str().unwrap());
    assert_eq!(signin.model().await["gate"], Value::Null);
    let (code, _) = signin.post("begin", json!({})).await;
    assert_eq!(code, 200);
}

/// Post `body` to the account screens' `step`, answer its `412` with `pk` over the node's
/// challenge, and post again: the second reply.
async fn approved_step(
    page: &Page,
    step: &str,
    body: Value,
    pk: &mut SoftAuthenticator,
) -> (u16, Value) {
    let (code, asked) = page.post(step, body.clone()).await;
    assert_eq!(code, 412, "{step}: {asked}");
    let d = &asked["details"];
    let challenge = calimero_identity::from_b64url(d["challenge"].as_str().unwrap()).unwrap();
    let mut confirm = body;
    confirm["confirm"] =
        json!({ "challengeId": d["challengeId"], "assertion": pk.assert(&challenge) });
    page.post(step, confirm).await
}

/// The account screens (`GET /account`): a person signs in with the account's passkey on the
/// node's own origin, sees their passkeys, recovery code, organizations and apps, and changes
/// them, each change approved with a passkey; the page's key is refused once signed out, and
/// the screens answer only the node's own page.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_account_screens_change_what_is_the_persons_with_a_passkey() {
    let (c, _alice, _alice_pk, _app_origin, back) = served().await;
    let made = request(
        &c,
        &HandoffKeys::new(),
        &back,
        "signUp",
        json!({ "name": "frank" }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let page_origin = origin(&url);
    let mut pk = SoftAuthenticator::new("localhost", &page_origin);
    let (code, done) = sign_up_on_page(&Page::new(&url), &mut pk).await;
    assert_eq!(code, 200, "{done}");

    // The screens: static, under the page's policy.
    let http = reqwest::Client::new();
    let r = http
        .get(format!("{}account", c.urls[1]))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let csp = r.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        csp.contains("frame-ancestors 'none'") && csp.contains("script-src 'sha256-"),
        "{csp}"
    );
    assert_eq!(r.headers()["cache-control"], "no-store");

    let screens = Page::new(&format!("{}account/manage", c.urls[1]));
    let (code, _) = screens
        .post(
            "model",
            json!({ "key": calimero_identity::b64url(&[1; 32]) }),
        )
        .await;
    assert_eq!(code, 401, "no sign-in, no model");
    let r = http
        .post(format!("{}account/manage/begin", c.urls[1]))
        .header("origin", "https://evil.example")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "only the node's own page");

    // Sign in: the account's passkey over the node's challenge, no session.
    let (code, begun) = screens.post("begin", json!({})).await;
    assert_eq!(code, 200, "{begun}");
    let challenge =
        calimero_identity::from_b64url(begun["options"]["challenge"].as_str().unwrap()).unwrap();
    let (code, signed) = screens
        .post(
            "finish",
            json!({ "challengeId": begun["challengeId"], "assertion": pk.assert(&challenge) }),
        )
        .await;
    assert_eq!(code, 200, "{signed}");
    let key = signed["key"].as_str().unwrap().to_owned();
    let k = |extra: Value| {
        let mut b = json!({ "key": key });
        for (f, v) in extra.as_object().unwrap() {
            b[f] = v.clone();
        }
        b
    };
    let (code, model) = screens.post("model", k(json!({}))).await;
    assert_eq!(code, 200, "{model}");
    assert_eq!(model["account"]["name"], "frank", "{model}");
    assert_eq!(
        model["passkeys"].as_array().map(Vec::len),
        Some(1),
        "{model}"
    );
    assert_eq!(model["recoveryCode"], false, "{model}");
    assert!(
        model["orgs"].is_array() && model["apps"].is_array(),
        "{model}"
    );

    // A recovery code, approved with the passkey: answered once.
    let (code, recovery) = approved_step(&screens, "recovery", k(json!({})), &mut pk).await;
    assert_eq!(code, 200, "{recovery}");
    assert!(recovery["code"].is_string(), "{recovery}");
    assert_eq!(
        screens.post("model", k(json!({}))).await.1["recoveryCode"],
        true
    );

    // A second passkey, made here and approved with the first; then removed.
    let (code, begun) = screens.post("passkey/begin", k(json!({}))).await;
    assert_eq!(code, 200, "{begun}");
    let mut second = SoftAuthenticator::new("localhost", &page_origin);
    let challenge =
        calimero_identity::from_b64url(begun["options"]["challenge"].as_str().unwrap()).unwrap();
    let finish = k(json!({
        "challengeId": begun["challengeId"],
        "registration": second.register(&challenge),
    }));
    let (code, added) = approved_step(&screens, "passkey/finish", finish, &mut pk).await;
    assert_eq!(code, 200, "{added}");
    let id = added["credentialId"].as_str().unwrap().to_owned();
    assert_eq!(
        screens.post("model", k(json!({}))).await.1["passkeys"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    // Signed in with the second passkey too: its removal ends that sign-in.
    let (code, begun) = screens.post("begin", json!({})).await;
    assert_eq!(code, 200, "{begun}");
    let challenge =
        calimero_identity::from_b64url(begun["options"]["challenge"].as_str().unwrap()).unwrap();
    let (code, signed) = screens
        .post(
            "finish",
            json!({ "challengeId": begun["challengeId"], "assertion": second.assert(&challenge) }),
        )
        .await;
    assert_eq!(code, 200, "{signed}");
    let second_key = json!({ "key": signed["key"] });
    assert_eq!(screens.post("model", second_key.clone()).await.0, 200);
    let (code, removed) = approved_step(
        &screens,
        "passkey/remove",
        k(json!({ "credentialId": id })),
        &mut pk,
    )
    .await;
    assert_eq!(code, 200, "{removed}");
    assert_eq!(
        screens.post("model", k(json!({}))).await.1["passkeys"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let (code, e) = screens.post("model", second_key).await;
    assert_eq!(code, 401, "the removed passkey's sign-in is over: {e}");

    // An export names an instance the person manages: none here.
    let (code, e) = screens
        .post("export", k(json!({ "app": "no-such-app" })))
        .await;
    assert_eq!(code, 404, "{e}");

    // Signed out: the key opens nothing.
    let (code, _) = screens.post("signout", k(json!({}))).await;
    assert_eq!(code, 200);
    let (code, _) = screens.post("model", k(json!({}))).await;
    assert_eq!(code, 401);
}

/// A node behind the system log answers `503` for a package or a page it does not know.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_the_system_log_calls_no_page_unknown() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (c, alice, mut alice_pk, _origin, back) = publish(c).await;
    let alice_id = account_of(&alice).await;
    let keys = HandoffKeys::new();
    let _known = request(&c, &keys, &back, "signUp", json!({}))
        .await
        .unwrap();
    let node = &c.nodes[1].as_ref().unwrap().node;
    let root = calimero_node::node::SYSTEM_GROUP;
    calimero_log::testing::hold_apply(&node.config.data_dir, root);
    let _unseen = alice
        .deployments()
        .create(
            "unseen",
            typed(json!({ "account": alice_id })),
            Some(&mut alice_pk),
        )
        .await
        .unwrap();
    let package = json!({ "package": "com.test.unknown" });
    let (package, page) = tokio::join!(
        request(&c, &keys, &back, "signUp", package),
        request(&c, &keys, "https://nowhere.example/", "signUp", json!({})),
    );
    calimero_log::testing::release_apply(&node.config.data_dir, root);
    for (what, answered) in [("package", package), ("page", page)] {
        let e = answered.unwrap_err();
        assert!(
            matches!(e, calimero_client::Error::Api { status: 503, .. }),
            "{what}: {e}"
        );
    }
}

/// Release `1.0.0` of `package`, signed with the key `seed`, into the operator's catalog.
async fn publish_as(c: &Cluster, package: &str, seed: u8) {
    let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    let wasm = variant(&kv_wasm(), package);
    let (mpk, _) = release_of(package, "1.0.0", &wasm, &key, &Declares::default());
    crate::package_origins::into_catalog(c, mpk).await;
}

/// The page of `package` under the cluster's apps domain, as node 1 serves it.
fn page_of(c: &Cluster, package: &str) -> String {
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let label = calimero_node::app_host::label(package);
    format!("http://{label}.localhost:{port}/1.0.0/")
}

/// The open of a new sign-in request of `package`'s page (node 1's), asked of node `at` with
/// `token` and the proof `proof` makes: the answer, or the refusal and the request's id.
async fn open(
    c: &Cluster,
    at: usize,
    package: &str,
    keys: &HandoffKeys,
    token: &str,
    proof: Option<&HandoffKeys>,
) -> Result<Value, (String, String)> {
    let id = sign_in_requested(c, package, keys).await;
    open_requested(c, at, id, token, proof).await
}

/// A new sign-in request of `package`'s page (node 1's): its id.
async fn sign_in_requested(c: &Cluster, package: &str, keys: &HandoffKeys) -> String {
    let back = page_of(c, package);
    let made = request(c, keys, &back, "signIn", json!({ "package": package }))
        .await
        .unwrap();
    made["requestId"].as_str().unwrap().to_owned()
}

/// [`open`] of the request `id`.
async fn open_requested(
    c: &Cluster,
    at: usize,
    id: String,
    token: &str,
    proof: Option<&HandoffKeys>,
) -> Result<Value, (String, String)> {
    let mut body = json!({ "refreshToken": token });
    if let Some(keys) = proof {
        body["holderProof"] = keys.proof(token);
    }
    post(&c.client(at), &format!("account/requests/{id}/open"), body)
        .await
        .map_err(|e| (e.to_string(), id))
}

/// A passkey's approval at sign-in opens the publisher's other apps in the same browser session
/// without asking again: each gets a session of its own, sealed to it. Nothing else opens them,
/// a sign-out of the first ends them, and the person can turn it off.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_approval_opens_the_publishers_other_apps() {
    const SISTER: &str = "com.example.sister";
    const UNNAMED: &str = "com.example.unnamed";
    const STRANGER: &str = "com.stranger.app";
    let (c, _alice, _alice_pk, _app_origin, back) = served().await;
    publish_as(&c, SISTER, 41).await;
    publish_as(&c, UNNAMED, 41).await;
    publish_as(&c, STRANGER, 42).await;

    let mut keys = HandoffKeys::new();
    let made = request(
        &c,
        &keys,
        &back,
        "signUp",
        json!({ "name": "carol", "opens": [SISTER, STRANGER] }),
    )
    .await
    .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let model = Page::new(&url).model().await;
    assert_eq!(
        model["opens"],
        json!([{ "package": SISTER, "name": "Notes" }, { "package": STRANGER, "name": "Notes" }]),
        "the person sees what the passkey approves: {model}"
    );
    let mut pk = SoftAuthenticator::new("localhost", &origin(&url));
    let (code, done) = sign_up_on_page(&Page::new(&url), &mut pk).await;
    assert_eq!(code, 200, "{done}");
    let first = session_of(&keys.open(done["redirect"].as_str().unwrap()).unwrap());
    let token = first.refresh_token.clone();

    // Through another node than the one that holds the request.
    let mut sister = HandoffKeys::new();
    let opened = open(&c, 2, SISTER, &sister, &token, Some(&keys))
        .await
        .unwrap();
    let redirect = opened["redirect"].as_str().unwrap();
    assert!(redirect.starts_with(&page_of(&c, SISTER)), "{redirect}");
    assert_eq!(
        HandoffKeys::new().open(redirect),
        None,
        "sealed to the app that asked"
    );
    let in_sister = session_of(&sister.open(redirect).unwrap());
    let claims = calimero_identity::peek_session(&in_sister.session_token).unwrap();
    assert_eq!(claims.app.as_deref(), Some(SISTER));
    assert_eq!(in_sister.account_id, first.account_id);
    let client = c.client(0);
    client.use_session(in_sister.clone()).await;
    assert_eq!(account_of(&client).await, first.account_id);

    // The holder's proof, the packages approved and one publisher: each is needed.
    let app = HandoffKeys::new();
    for (package, token, proof, why) in [
        (SISTER, &token, None, "401 HOLDER_PROOF_REQUIRED"),
        (SISTER, &token, Some(&app), "401 BAD_HOLDER_PROOF"),
        (UNNAMED, &token, Some(&keys), "403 APP_NOT_APPROVED"),
        (STRANGER, &token, Some(&keys), "403 APP_NOT_APPROVED"),
        // An opened app opens none in turn.
        (
            SISTER,
            &in_sister.refresh_token,
            Some(&sister),
            "403 APP_NOT_APPROVED",
        ),
    ] {
        let (e, id) = open(&c, 1, package, &app, token, proof).await.unwrap_err();
        assert!(e.starts_with(why), "{package}: {e}");
        // A session refused leaves the request for the retry; an app refused has used it up.
        let again = json!({ "refreshToken": first.refresh_token, "holderProof": keys.proof(&first.refresh_token) });
        let again = post(&c.client(1), &format!("account/requests/{id}/open"), again).await;
        if why.starts_with("401") {
            assert!(again.unwrap()["redirect"].is_string());
        } else {
            let e = again.unwrap_err().to_string();
            assert!(e.starts_with("404"), "{e}");
        }
    }

    // A list of apps to open: names, at most 32, for a session bound to a holder key.
    let many: Vec<String> = (0..33).map(|i| format!("com.example.app{i}")).collect();
    for opens in [json!(many), json!([""])] {
        let e = request(&c, &keys, &back, "signIn", json!({ "opens": opens }))
            .await
            .unwrap_err();
        assert!(e.to_string().starts_with("400 BAD_OPENS"), "{e}");
    }
    let unheld = json!({ "opens": [SISTER] });
    let e = post(&c.client(1), "auth/passkey/login/begin", unheld)
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("400 BAD_OPENS"), "{e}");

    // Turned off: the session goes on and opens nothing more, for good.
    let mut token = token;
    for opens in [json!([]), json!([SISTER])] {
        let kept = json!({
            "refreshToken": token, "holderProof": keys.proof(&token), "opens": opens,
        });
        let next = post(&c.client(2), "auth/refresh", kept).await.unwrap();
        token = next["refreshToken"].as_str().unwrap().to_owned();
        let (e, _) = open(&c, 1, SISTER, &app, &token, Some(&keys))
            .await
            .unwrap_err();
        assert!(e.starts_with("403 APP_NOT_APPROVED"), "{e}");
    }

    // The app opened before keeps its own session until the first signs out.
    let refresh =
        |token: &str| json!({ "refreshToken": token, "holderProof": sister.proof(token) });
    let next = post(
        &c.client(1),
        "auth/refresh",
        refresh(&in_sister.refresh_token),
    )
    .await
    .unwrap();
    let _ok = {
        let client = c.client(1);
        client.use_session(first).await;
        post(&client, "auth/logout", json!({})).await.unwrap()
    };
    let e = post(
        &c.client(2),
        "auth/refresh",
        refresh(next["refreshToken"].as_str().unwrap()),
    )
    .await
    .unwrap_err();
    assert!(e.to_string().starts_with("401"), "{e}");
}

/// A cluster on the production exchange age, the publisher's sister app beside `PACKAGE`, and a
/// session signed up there whose passkey approved opening the sister: its token and keys.
async fn opener_of_a_sister(sister: &str) -> (Cluster, String, HandoffKeys) {
    let c = Cluster::start_with(3, |config| {
        config.apps_domain = Some("localhost".into());
        config.refresh_rotate_after = calimero_node::api::REFRESH_ROTATE_AFTER;
    })
    .await;
    let (c, _alice, _alice_pk, _app_origin, back) = publish(c).await;
    publish_as(&c, sister, 41).await;
    let mut keys = HandoffKeys::new();
    let extra = json!({ "name": "carol", "opens": [sister] });
    let made = request(&c, &keys, &back, "signUp", extra).await.unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let mut pk = SoftAuthenticator::new("localhost", &origin(&url));
    let (code, done) = sign_up_on_page(&Page::new(&url), &mut pk).await;
    assert_eq!(code, 200, "{done}");
    let session = session_of(&keys.open(done["redirect"].as_str().unwrap()).unwrap());
    (c, session.refresh_token, keys)
}

/// Turning the opening off holds at once, for a token too young to be exchanged otherwise.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_gives_up_the_apps_it_opens_with_a_young_token() {
    const SISTER: &str = "com.example.sister";
    let (c, token, keys) = opener_of_a_sister(SISTER).await;
    let app = HandoffKeys::new();
    let _opened = open(&c, 0, SISTER, &app, &token, Some(&keys))
        .await
        .unwrap();
    let off = json!({ "refreshToken": token, "holderProof": keys.proof(&token), "opens": [] });
    let next = post(&c.client(2), "auth/refresh", off).await.unwrap();
    let next = next["refreshToken"].as_str().unwrap();
    let (e, _) = open(&c, 1, SISTER, &app, next, Some(&keys))
        .await
        .unwrap_err();
    assert!(e.starts_with("403 APP_NOT_APPROVED"), "{e}");
}

/// A node that has not caught up with root (the account's passkeys) or with the session's group
/// opens nothing, and calls no token unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_opens_no_other_app() {
    use calimero_node::system::shard::{refresh_shard, session_group};

    const SISTER: &str = "com.example.sister";
    let (c, token, keys) = opener_of_a_sister(SISTER).await;
    let app = HandoffKeys::new();
    let nodes: Vec<_> = c.nodes.iter().flatten().map(|r| r.node.clone()).collect();
    let k = refresh_shard(&token).unwrap();
    let root = calimero_node::node::SYSTEM_GROUP;
    for held in [root, session_group(k)] {
        // A follower, so the group goes on, and not the node the entry is written through.
        let leads = |i: usize| {
            if held == root {
                nodes[i].system.status().is_leader
            } else {
                nodes[i].session_status(k).unwrap().is_leader
            }
        };
        let at = if leads(1) { 2 } else { 1 };
        let id = sign_in_requested(&c, SISTER, &app).await;
        let dir = &nodes[at].config.data_dir;
        calimero_log::testing::hold_apply(dir, held);
        // An entry the node is behind by.
        if held == root {
            publish_as(&c, "com.example.unseen", 41).await;
        } else {
            let hash = calimero_identity::b64url(&calimero_identity::sha256(token.as_bytes()));
            let record = nodes[0]
                .refresh_sys(&token, |s| s.sessions.refresh.get(&hash))
                .unwrap();
            let put = SystemCmd::PutSession {
                hash: "unseen".into(),
                record,
                exchanged: false,
            };
            let _put = nodes[0].sys_write(&put).await.unwrap();
        }
        let behind = open_requested(&c, at, id, &token, Some(&keys)).await;
        calimero_log::testing::release_apply(dir, held);
        let (e, _) = behind.unwrap_err();
        assert!(e.starts_with("503"), "group {held}: {e}");
        assert!(e.contains("open the app again"), "group {held}: {e}");
    }
}

/// A passkey removed from the account opens no app any more: its removal ends the sessions it
/// opened, on every node, and one that a session group still holds is refused for its passkey.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_passkey_opens_no_other_app() {
    const SISTER: &str = "com.example.sister";
    let (c, alice, mut alice_pk, _app_origin, back) = served().await;
    publish_as(&c, SISTER, 41).await;
    let mut extra = SoftAuthenticator::new("localhost", ORIGIN);
    let cred = alice.add_passkey(&mut extra, &mut alice_pk).await.unwrap();

    let mut keys = HandoffKeys::new();
    let made = request(&c, &keys, &back, "signIn", json!({ "opens": [SISTER] }))
        .await
        .unwrap();
    let url = made["url"].as_str().unwrap().to_owned();
    let mut on_page = SoftAuthenticator::with_key(&extra, "localhost", &origin(&url));
    let (code, done) = sign_in_on_page(&Page::new(&url), &mut on_page).await;
    assert_eq!(code, 200, "{done}");
    let token = session_of(&keys.open(done["redirect"].as_str().unwrap()).unwrap()).refresh_token;
    let app = HandoffKeys::new();
    let _opened = open(&c, 0, SISTER, &app, &token, Some(&keys))
        .await
        .unwrap();

    let hash =
        |token: &str| calimero_identity::b64url(&calimero_identity::sha256(token.as_bytes()));
    let node = c.nodes[0].as_ref().unwrap().node.clone();
    let record = node
        .refresh_sys(&token, |s| s.sessions.refresh.get(&hash(&token)))
        .unwrap();
    let _ok = alice
        .auth()
        .passkey_remove(&cred, Some(&mut alice_pk))
        .await
        .unwrap();
    for at in 0..3 {
        let (e, _) = open(&c, at, SISTER, &app, &token, Some(&keys))
            .await
            .unwrap_err();
        assert!(e.starts_with("401"), "node {at}: {e}");
    }

    // A session of that passkey which its session group was not told to end.
    let session = "left-behind".to_owned();
    let shard = calimero_node::system::shard::session_shard(&session);
    let prefix = calimero_node::system::shard::refresh_prefix(shard);
    let token = format!("{prefix}left-behind");
    let left = SystemCmd::PutSession {
        hash: hash(&token),
        record: calimero_node::types::RefreshRecord {
            session,
            key: calimero_node::proof::refresh_key(&token),
            ..record
        },
        exchanged: false,
    };
    let _put = node.sys_write(&left).await.unwrap();
    let (e, _) = open(&c, 0, SISTER, &app, &token, Some(&keys))
        .await
        .unwrap_err();
    assert!(e.starts_with("401"), "{e}");
    assert!(e.contains("passkey this session used was removed"), "{e}");
}
