//! The bytes egress switch from an app's own page: the frontend reads it (`canChange` says
//! whether to offer the change) and asks for it on the page (`setBytesEgress`), because its
//! package-bound session is refused `POST /apps/{app}/egress/bytes`.

use super::*;

/// An org with alice as owner, a bytes-egress instance of `PACKAGE`, and one instance of
/// another package, with a member, an admin and an outsider-to-be.
struct World {
    c: Cluster,
    alice: calimero_client::Client,
    alice_key: SoftAuthenticator,
    org: String,
    app: String,
    other: String,
    origin: String,
}

async fn world(declared: bool) -> World {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let d = Declares {
        bytes_egress: declared,
        ..Declares::default()
    };
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &d);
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
                    json!({ "name": "design", "package": package, "version": "1.0.0" }),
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
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    World {
        c,
        alice,
        alice_key,
        org,
        app,
        other,
        origin,
    }
}

impl World {
    fn back(&self) -> String {
        format!("{}/1.0.0/", self.origin)
    }

    /// A session of `key` on the app's own page (node 1), and the passkey it signed with.
    async fn on_page(
        &self,
        key: &SoftAuthenticator,
    ) -> (calimero_client::Client, SoftAuthenticator) {
        let client = self.c.client(1);
        let mut there = SoftAuthenticator::with_key(key, "localhost", &self.origin);
        let _s = client.sign_in(&mut there).await.unwrap();
        (client, there)
    }

    /// A new account joined at `role`: its console client, passkey, account id, and session on
    /// the app's page with that session's passkey.
    async fn member(&mut self, name: &str, role: &str) -> Who {
        let (console, key) = signed_up(&self.c, 2, name).await;
        let token = self
            .alice
            .orgs()
            .invite_create(
                &self.org,
                typed(json!({ "role": role })),
                Some(&mut self.alice_key),
            )
            .await
            .map(wire)
            .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let _r = console.orgs().invite_redeem(&token).await.unwrap();
        let id = account_of(&console).await;
        let (page, page_key) = self.on_page(&key).await;
        let _ = get_until(&page, &format!("apps/{}", self.app), |a| {
            a["appId"] == json!(self.app)
        })
        .await;
        Who {
            id,
            console,
            page,
            page_key,
        }
    }
}

struct Who {
    id: String,
    console: calimero_client::Client,
    page: calimero_client::Client,
    page_key: SoftAuthenticator,
}

/// The package-bound session reads its package's instances' switch with `canChange` set for who
/// manages the app (owner, admin) and not for a member; the console session says the same; a
/// session of another package gets nothing of this instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_page_reads_its_switch_and_whether_it_may_ask_to_change_it() {
    let mut w = world(true).await;
    let erin = w.member("erin", "admin").await;
    let bob = w.member("bob", "member").await;
    let (alice_page, alice_page_key) = w.on_page(&w.alice_key).await;
    let path = format!("apps/{}/egress/bytes", w.app);

    for (who, client, can_change) in [
        ("owner on the page", &alice_page, true),
        ("admin on the page", &erin.page, true),
        ("member on the page", &bob.page, false),
        ("owner on the console", &w.alice, true),
        ("admin on the console", &erin.console, true),
        ("member on the console", &bob.console, false),
    ] {
        let read = get_until(client, &path, |_| true).await;
        assert_eq!(read["canChange"], json!(can_change), "{who}: {read}");
        assert_eq!(read["declared"], json!(true), "{who}: {read}");
        assert_eq!(read["on"], json!(false), "{who}: {read}");
        assert_eq!(read["switch"], Value::Null, "{who}: {read}");
    }

    // Another package's page does not see this instance at all.
    let other_origin = format!(
        "http://{}.localhost:{}",
        calimero_node::app_host::label("com.test.other"),
        url::Url::parse(&w.c.urls[1]).unwrap().port().unwrap()
    );
    let other_page = w.c.client(1);
    let mut there = SoftAuthenticator::with_key(&alice_page_key, "localhost", &other_origin);
    let _s = other_page.sign_in(&mut there).await.unwrap();
    let e = get(&other_page, &path).await.unwrap_err();
    assert_eq!(status(&e), 404, "{e}");
}

/// A page cannot write the switch itself: `POST` stays refused to a package-bound session,
/// whoever it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_page_cannot_post_the_switch() {
    let w = world(true).await;
    let (page, _) = w.on_page(&w.alice_key).await;
    let e = post(
        &page,
        &format!("apps/{}/egress/bytes", w.app),
        json!({ "on": true }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
}

/// What the page may ask: a member is refused at request time and so is another package's
/// instance; the owner's request shows what changes, approving turns the switch on (the page
/// then reads it on), and the same way off; an admin lowered before approving changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_page_asks_the_owner_or_an_admin_to_turn_public_links_on_and_off() {
    let mut w = world(true).await;
    let erin = w.member("erin", "admin").await;
    let bob = w.member("bob", "member").await;
    let (alice_page, alice_page_key) = w.on_page(&w.alice_key).await;
    let back = w.back();
    let on = json!({ "app": w.app, "on": true });
    let path = format!("apps/{}/egress/bytes", w.app);

    assert_eq!(
        refused(&bob.page, &back, "setBytesEgress", on.clone()).await,
        403
    );
    assert_eq!(
        refused(
            &alice_page,
            &back,
            "setBytesEgress",
            json!({ "app": w.other, "on": true })
        )
        .await,
        404
    );

    let made = ask(&alice_page, &back, "setBytesEgress", on.clone())
        .await
        .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(model["kind"], "setBytesEgress", "{model}");
    let sheet = format!("{} {} {}", model["points"], model["before"], model["after"]);
    for phrase in [
        "views design marks as public, without signing in",
        "without access to the workspace can download its files",
        "code can read the contents of files",
    ] {
        assert!(sheet.contains(phrase), "{phrase}: {model}");
    }
    let mut here = SoftAuthenticator::with_key(
        &alice_page_key,
        "localhost",
        &origin(made["url"].as_str().unwrap()),
    );
    let ((code, done), args) = page.approve(&w.c, &mut here).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__bytes_egress", "{args}");
    assert_eq!(args["on"], json!(true), "{args}");
    let read = get_until(&alice_page, &path, |r| r["on"] == json!(true)).await;
    assert_eq!(read["switch"]["on"], json!(true), "{read}");

    let (model, args, _) = approved(
        &w.c,
        &alice_page,
        &back,
        "setBytesEgress",
        json!({ "app": w.app, "on": false }),
        &mut here,
    )
    .await;
    let sheet = format!("{} {} {}", model["points"], model["before"], model["after"]);
    for phrase in [
        "public views of design stop answering",
        "can no longer download its files",
        "code can no longer read the contents of files",
        "members and callers an access grant admits keep streaming files",
    ] {
        assert!(sheet.contains(phrase), "{phrase}: {model}");
    }
    assert_eq!(args["on"], json!(false), "{args}");
    let _ = get_until(&alice_page, &path, |r| r["on"] == json!(false)).await;

    // An admin's page, then the admin is lowered before approving: judged again.
    let made = ask(&erin.page, &back, "setBytesEgress", on.clone())
        .await
        .unwrap();
    // Alice's passkey signed last on the page: the console copy goes on from there.
    let mut console_key = SoftAuthenticator::with_key(&here, "localhost", ORIGIN);
    let _ = w
        .alice
        .orgs()
        .set_member(
            &w.org,
            &erin.id,
            typed(json!("member")),
            Some(&mut console_key),
        )
        .await
        .unwrap();
    let (code, done) = Page::new(made["url"].as_str().unwrap())
        .post("approve", json!({}))
        .await;
    assert_eq!(code, 403, "{done}");
    let read = get(&alice_page, &path).await.unwrap();
    assert_eq!(read["on"], json!(false), "{read}");
}

/// A release that does not declare `bytes.egress` cannot be asked to turn public links on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_page_cannot_ask_for_public_links_its_release_does_not_declare() {
    let w = world(false).await;
    let (page, _) = w.on_page(&w.alice_key).await;
    assert_eq!(
        refused(
            &page,
            &w.back(),
            "setBytesEgress",
            json!({ "app": w.app, "on": true })
        )
        .await,
        409
    );
}

/// An admin who is removed from the organization, or leaves it, between asking and approving
/// is refused, as a lowered admin is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_admin_who_was_removed_or_left_before_approving_is_refused() {
    let mut w = world(true).await;
    let erin = w.member("erin", "admin").await;
    let gus = w.member("gus", "admin").await;
    let on = json!({ "app": w.app, "on": true });
    let back = w.back();
    let kicked = ask(&erin.page, &back, "setBytesEgress", on.clone())
        .await
        .unwrap();
    let left = ask(&gus.page, &back, "setBytesEgress", on).await.unwrap();

    let _ = w
        .alice
        .orgs()
        .remove_member(&w.org, &erin.id, Some(&mut w.alice_key))
        .await
        .unwrap();
    let mut gus_key = SoftAuthenticator::with_key(&gus.page_key, "localhost", ORIGIN);
    let _ = gus
        .console
        .orgs()
        .remove_member(&w.org, &gus.id, Some(&mut gus_key))
        .await
        .unwrap();

    for (who, made) in [("removed", kicked), ("left", left)] {
        let (code, done) = Page::new(made["url"].as_str().unwrap())
            .post("approve", json!({}))
            .await;
        assert_eq!(code, 404, "{who}: {done}");
    }
    let (alice_page, _) = w.on_page(&w.alice_key).await;
    let read = get(&alice_page, &format!("apps/{}/egress/bytes", w.app))
        .await
        .unwrap();
    assert_eq!(read["on"], json!(false), "{read}");
}

/// A request is refused with 400 for an empty `app`, one over 128 bytes and a key the subject
/// does not have.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_malformed_set_bytes_egress_subject_is_refused() {
    let w = world(true).await;
    let (page, _) = w.on_page(&w.alice_key).await;
    for (what, subject) in [
        ("empty app", json!({ "app": "", "on": true })),
        ("long app", json!({ "app": "a".repeat(129), "on": true })),
        (
            "unknown key",
            json!({ "app": w.app, "on": true, "extra": 1 }),
        ),
    ] {
        assert_eq!(
            refused(&page, &w.back(), "setBytesEgress", subject).await,
            400,
            "{what}"
        );
    }
}

/// An instance that moved to another organization since the request is not approved on the
/// sheet that named the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_moved_instance_is_not_approved_on_the_old_organizations_sheet() {
    let w = world(true).await;
    let (page, page_key) = w.on_page(&w.alice_key).await;
    let mut console_key = SoftAuthenticator::with_key(&page_key, "localhost", ORIGIN);
    let made = ask(
        &page,
        &w.back(),
        "setBytesEgress",
        json!({ "app": w.app, "on": true }),
    )
    .await
    .unwrap();
    let target = w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = w
        .alice
        .apps()
        .app_move(&w.app, &target, Some(false), Some(&mut console_key))
        .await
        .unwrap();
    let (code, done) = Page::new(made["url"].as_str().unwrap())
        .post("approve", json!({}))
        .await;
    assert_eq!(
        (code, done["error"].as_str()),
        (409, Some("CONSENT_STALE")),
        "{done}"
    );
}

/// Turning off needs no declaration, and the declaration is judged again at approval: a
/// request to turn on made while the release declared egress is refused once a release that
/// does not takes over, while a request to turn off then still goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_that_stops_declaring_egress_refuses_turning_on_and_allows_turning_off() {
    let w = world(true).await;
    let (page, page_key) = w.on_page(&w.alice_key).await;
    let mut console_key = SoftAuthenticator::with_key(&page_key, "localhost", ORIGIN);
    let back = w.back();
    let made_on = ask(
        &page,
        &back,
        "setBytesEgress",
        json!({ "app": w.app, "on": true }),
    )
    .await
    .unwrap();

    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let (v2, _) = release("2.0.0", &kv_wasm(), &publisher, &Declares::default());
    let _ = w.alice.packages().upload(v2, None).await.unwrap();
    let up = w
        .alice
        .apps()
        .upgrade(
            &w.app,
            typed(json!({ "version": "2.0.0" })),
            Some(&mut console_key),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");

    let (code, done) = Page::new(made_on["url"].as_str().unwrap())
        .post("approve", json!({}))
        .await;
    assert_eq!(
        (code, done["error"].as_str()),
        (409, Some("BYTES_EGRESS_NOT_DECLARED")),
        "{done}"
    );

    let mut here = SoftAuthenticator::with_key(
        &console_key,
        "localhost",
        &origin(made_on["url"].as_str().unwrap()),
    );
    let (_, args, _) = approved(
        &w.c,
        &page,
        &back,
        "setBytesEgress",
        json!({ "app": w.app, "on": false }),
        &mut here,
    )
    .await;
    assert_eq!(args["on"], json!(false), "{args}");
}
