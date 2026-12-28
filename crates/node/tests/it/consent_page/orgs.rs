//! Organizations an app's frontend manages through the page: creating one, inviting and
//! joining, moderating, changing and deleting its server.

use super::*;

/// An app's frontend manages organizations only through the node's page: its
/// package-bound session is refused `POST /orgs`, invites and redemption
/// (the chat app's "Create workspace"), and asks the node instead. The
/// person approves each with their passkey on the node's page; what was made
/// (the organization's id, the invite's token, the organization joined)
/// reaches the asking app through the sealed `/result` only.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_frontend_creates_an_organization_invites_and_joins_on_the_page() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, alice_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let (bob, bob_key) = signed_up(&c, 2, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[11; 32]);
    let (v1, _) = release("1.0.0", &kv_wasm(), &publisher, &Declares::default());
    let _ = alice.packages().upload(v1, None).await.unwrap();

    // Alice and Bob in the app's own frontend: sessions bound to the package.
    let port = url::Url::parse(&c.urls[1]).unwrap().port().unwrap();
    let app_origin = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let back = format!("{app_origin}/1.0.0/");
    let in_app = c.client(1);
    let mut alice_in_app = SoftAuthenticator::with_key(&alice_key, "localhost", &app_origin);
    let _s = in_app.sign_in(&mut alice_in_app).await.unwrap();
    let bob_in_app = c.client(1);
    let mut bob_in_app_passkey = SoftAuthenticator::with_key(&bob_key, "localhost", &app_origin);
    let _s = bob_in_app.sign_in(&mut bob_in_app_passkey).await.unwrap();

    // What the chat app hit: the frontend may not create an organization.
    let e = post(&in_app, "orgs", json!({ "name": "calimero" }))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");

    // It asks the node; a name the log would refuse never gets a page.
    let ask =
        |kind: &str, subject: Value| json!({ "kind": kind, "subject": subject, "returnTo": back });
    let e = post(
        &in_app,
        "consent/requests",
        ask("createOrg", json!({ "name": " " })),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 400, "{e}");
    let made = post(
        &in_app,
        "consent/requests",
        ask("createOrg", json!({ "name": "calimero" })),
    )
    .await
    .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    assert_eq!(model["kind"], "createOrg", "{model}");
    assert_eq!(model["title"], "Create the organization calimero");
    assert_eq!(model["requestedBy"]["package"], PACKAGE);
    // Asked from the app's frontend, the organization comes with the app's
    // own team, and the page says so.
    assert_eq!(model["appTeam"]["package"], PACKAGE, "{model}");
    let result = get(&in_app, &format!("consent/{id}/result")).await.unwrap();
    assert_eq!(result["status"], "pending");
    assert!(result.get("outcome").is_none(), "{result}");

    // The same passkey (one signature counter) on the node's origin.
    let mut alice_page = SoftAuthenticator::with_key(&alice_in_app, "localhost", &origin(&url));
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(
        args,
        json!({ "name": "calimero", "appTeam": PACKAGE, "__method": "__create_org" })
    );
    assert_eq!(
        done["redirect"],
        json!(format!("{back}?request_id={id}&result=approved"))
    );
    let result = get(&in_app, &format!("consent/{id}/result")).await.unwrap();
    assert_eq!(result["status"], "approved", "{result}");
    assert_eq!(result["kind"], "createOrg");
    let org = result["outcome"]["orgId"].as_str().unwrap().to_owned();
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let o = get_until(&alice, &format!("orgs/{org}"), |o| o["name"] == "calimero").await;
    assert_eq!(o["name"], "calimero");
    assert_eq!(o["members"][&alice_id], "owner", "{o}");
    // Decided once.
    let (code, again) = page.post("approve", json!({})).await;
    assert_eq!(code, 409, "{again}");
    // One approval made the app's team too, open, with Alice its lead; the
    // frontend runs its channels below it without another page.
    let team = result["outcome"]["teamId"].as_str().unwrap().to_owned();
    let t = &o["teams"][&team];
    assert_eq!(t["metadata"]["app"]["package"], PACKAGE, "{o}");
    assert_eq!(t["join"], "everyone", "{t}");
    assert_eq!(t["members"][&alice_id], true, "{t}");
    let channel = post(
        &in_app,
        &format!("orgs/{org}/teams"),
        json!({ "name": "general", "join": "invite", "parent": team }),
    )
    .await
    .unwrap();
    assert!(channel["teamId"].is_string(), "{channel}");
    let e = post(
        &in_app,
        &format!("orgs/{org}/teams"),
        json!({ "name": "ops", "join": "invite" }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 403, "not an org-wide team: {e}");

    // An invite: refused directly, made on the page, its token to the app only.
    let e = post(
        &in_app,
        &format!("orgs/{org}/invites"),
        json!({ "role": "member" }),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    let e = post(
        &in_app,
        "consent/requests",
        ask("createInvite", json!({ "org": org, "role": "owner" })),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 403, "never an owner invite: {e}");
    let e = post(
        &bob_in_app,
        "consent/requests",
        ask("createInvite", json!({ "org": org, "role": "member" })),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 404, "not a member of it: {e}");
    let made = post(
        &in_app,
        "consent/requests",
        ask(
            "createInvite",
            json!({ "org": org, "role": "member", "uses": 2 }),
        ),
    )
    .await
    .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let page = Page::new(made["url"].as_str().unwrap());
    let model = page.model().await;
    assert_eq!(model["kind"], "createInvite", "{model}");
    assert_eq!(model["title"], "Invite people to calimero");
    assert_eq!(model["invite"]["uses"], 2);
    let ((code, done), args) = page.approve(&c, &mut alice_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__create_invite", "{args}");
    assert!(
        !done.to_string().contains("inv_"),
        "the page's clear answer carries no token: {done}"
    );
    let result = get(&in_app, &format!("consent/{id}/result")).await.unwrap();
    let token = result["outcome"]["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("inv_"), "{result}");
    // Another account's app does not read it.
    let e = get(&bob_in_app, &format!("consent/{id}/result"))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 404, "{e}");

    // Bob joins with it: refused directly, approved on the page.
    let e = post(&bob_in_app, &format!("invites/{token}/redeem"), json!({}))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    let e = post(
        &bob_in_app,
        "consent/requests",
        ask("acceptInvite", json!({ "token": "inv_unknown" })),
    )
    .await
    .unwrap_err();
    assert_eq!(status(&e), 404, "{e}");
    let made = post(
        &bob_in_app,
        "consent/requests",
        ask("acceptInvite", json!({ "token": token })),
    )
    .await
    .unwrap();
    let id = made["requestId"].as_str().unwrap().to_owned();
    let url = made["url"].as_str().unwrap().to_owned();
    let page = Page::new(&url);
    let model = page.model().await;
    assert_eq!(model["kind"], "acceptInvite", "{model}");
    assert_eq!(model["title"], "Join calimero");
    assert!(!model.to_string().contains(&token), "{model}");
    // Alice's passkey is not Bob's: the page refuses it.
    let mut wrong = SoftAuthenticator::with_key(&alice_page, "localhost", &origin(&url));
    let ((code, refused), _) = page.approve(&c, &mut wrong).await;
    assert_ne!(code, 200, "{refused}");
    let mut bob_page = SoftAuthenticator::with_key(&bob_in_app_passkey, "localhost", &origin(&url));
    let ((code, done), args) = page.approve(&c, &mut bob_page).await;
    assert_eq!(code, 200, "{done}");
    assert_eq!(args["__method"], "__accept_invite", "{args}");
    let result = get(&bob_in_app, &format!("consent/{id}/result"))
        .await
        .unwrap();
    assert_eq!(result["outcome"]["org"], json!(org), "{result}");
    let o = get_until(&alice, &format!("orgs/{org}"), |o| {
        o["members"][&bob_id] == "member"
    })
    .await;
    assert_eq!(o["members"][&bob_id], "member", "{o}");
}

/// A chat app's moderation, from its own frontend (package-bound sessions,
/// refused every organization route): roles, teams, invites, removing a
/// member and leaving, each asked of the node and approved on its page with
/// the person's passkey, after the same checks the log applies.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_frontend_moderates_its_server_on_the_page() {
    let mut s = Server::start().await;
    let (org, team, back) = (s.org.clone(), s.team.clone(), s.back.clone());
    let (bob, carol) = (s.bob_id.clone(), s.carol_id.clone());
    let alice_app = &s.alice_app;

    // setMemberRole: Bob becomes an admin.
    let e = alice_app
        .post(
            &format!("orgs/{org}/members"),
            json!({ "account": bob, "role": "admin" }),
        )
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    let role = |role: &str| json!({ "org": org, "account": bob, "role": role });
    assert_eq!(
        refused(&s.carol_app, &back, "setMemberRole", role("admin")).await,
        403,
        "a member manages nobody"
    );
    assert_eq!(
        refused(&s.bob_app, &back, "setMemberRole", role("owner")).await,
        403,
        "only the owner hands ownership over"
    );
    assert_eq!(
        refused(alice_app, &back, "setMemberRole", role("member")).await,
        409,
        "nothing would change"
    );
    let (model, args, result) = approved(
        &s.c,
        alice_app,
        &back,
        "setMemberRole",
        role("admin"),
        &mut s.alice_page,
    )
    .await;
    assert_eq!(model["title"], "Make Bobby an admin of guild", "{model}");
    // The organization kinds carry the verifier link like every kind.
    assert_eq!(
        model["verifier"]["host"], "verify.calimero.network",
        "{model}"
    );
    assert_eq!(model["verifier"]["mock"], true, "{model}");
    assert_eq!(
        args,
        json!({ "account": bob, "role": "admin", "__method": "__set_org_role" })
    );
    assert!(result.get("outcome").is_none(), "{result}");
    let _o = s.org_until(|o| o["members"][&bob] == "admin").await;

    // setMemberTeams: Carol in #general.
    let teams = json!({ "org": org, "account": carol, "teams": [{ "team": team }] });
    let e = alice_app
        .post(
            &format!("orgs/{org}/members/{carol}/teams"),
            json!({ "teams": [{ "team": team }] }),
        )
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    assert_eq!(
        refused(&s.carol_app, &back, "setMemberTeams", teams.clone()).await,
        403,
        "a member manages no team"
    );
    assert_eq!(
        refused(
            alice_app,
            &back,
            "setMemberTeams",
            json!({ "org": org, "account": carol, "teams": [] })
        )
        .await,
        400
    );
    let (model, args, _) = approved(
        &s.c,
        alice_app,
        &back,
        "setMemberTeams",
        teams,
        &mut s.alice_page,
    )
    .await;
    assert_eq!(model["title"], "Put carol in general", "{model}");
    assert_eq!(args["__method"], "__set_team_members", "{args}");
    assert_eq!(args["teams"], json!([{ "team": team }]));
    let o = s
        .org_until(|o| o["teams"][&team]["members"].get(&carol).is_some())
        .await;
    assert_eq!(
        o["teams"][&team]["members"][&carol], false,
        "a row, not a lead"
    );

    // removeMemberTeams: Carol out of #general again.
    let out = json!({ "org": org, "account": carol, "teams": [team] });
    let e = alice_app
        .delete_with_body(
            &format!("orgs/{org}/members/{carol}/teams"),
            json!({ "teams": [team] }),
        )
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    assert_eq!(
        refused(
            &s.carol_app,
            &back,
            "removeMemberTeams",
            json!({ "org": org, "account": bob, "teams": [team] })
        )
        .await,
        403,
        "a member takes nobody else out of a team"
    );
    let (model, args, _) = approved(
        &s.c,
        alice_app,
        &back,
        "removeMemberTeams",
        out,
        &mut s.alice_page,
    )
    .await;
    assert_eq!(model["title"], "Take carol out of general", "{model}");
    assert_eq!(args["__method"], "__remove_team_members", "{args}");
    let _o = s
        .org_until(|o| o["teams"][&team]["members"].get(&carol).is_none())
        .await;

    // revokeInvite: an invite made earlier stops working.
    let invites = s.invites_until(|i| i["items"] == json!([])).await;
    assert_eq!(invites["items"], json!([]), "both were used: {invites}");
    let made = ask(
        alice_app,
        &back,
        "createInvite",
        json!({ "org": org, "role": "guest" }),
    )
    .await
    .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let ((code, done), _) = page.approve(&s.c, &mut s.alice_page).await;
    assert_eq!(code, 200, "{done}");
    let invites = s.invites_until(|i| i["items"][0].is_object()).await;
    let key = invites["items"][0]["inviteKey"]
        .as_str()
        .unwrap()
        .to_owned();
    let e = alice_app
        .delete(&format!("orgs/{org}/invites/{key}"))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    assert_eq!(
        refused(
            alice_app,
            &back,
            "revokeInvite",
            json!({ "org": org, "inviteKey": "0".repeat(64) })
        )
        .await,
        404
    );
    assert_eq!(
        refused(
            &s.carol_app,
            &back,
            "revokeInvite",
            json!({ "org": org, "inviteKey": key })
        )
        .await,
        404,
        "a member does not see an admin's invite"
    );
    let (model, args, _) = approved(
        &s.c,
        alice_app,
        &back,
        "revokeInvite",
        json!({ "org": org, "inviteKey": key }),
        &mut s.alice_page,
    )
    .await;
    assert_eq!(model["title"], "Revoke an invite to guild", "{model}");
    assert_eq!(model["invite"]["createdBy"], "you", "{model}");
    assert_eq!(
        args,
        json!({ "inviteKey": key, "__method": "__revoke_invite" })
    );
    let invites = s.invites_until(|i| i["items"] == json!([])).await;
    assert_eq!(invites["items"], json!([]), "{invites}");

    // removeMember: Carol is kicked.
    let e = alice_app
        .delete(&format!("orgs/{org}/members/{carol}"))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    let kick = |who: &str| json!({ "org": org, "account": who });
    assert_eq!(
        refused(&s.carol_app, &back, "removeMember", kick(&bob)).await,
        403,
        "a member removes nobody"
    );
    assert_eq!(
        refused(&s.bob_app, &back, "removeMember", kick(&s.alice_id)).await,
        403,
        "never the owner"
    );
    assert_eq!(
        refused(alice_app, &back, "removeMember", kick("nobody")).await,
        404
    );
    let (model, args, _) = approved(
        &s.c,
        alice_app,
        &back,
        "removeMember",
        kick(&carol),
        &mut s.alice_page,
    )
    .await;
    assert_eq!(model["title"], "Remove carol from guild", "{model}");
    assert_eq!(
        args,
        json!({ "account": carol, "__method": "__remove_member" })
    );
    let _o = s.org_until(|o| o["members"].get(&carol).is_none()).await;

    // leaveOrg: Bob leaves; the owner cannot.
    let e = s
        .bob_app
        .delete(&format!("orgs/{org}/members/{bob}"))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    assert_eq!(
        refused(alice_app, &back, "leaveOrg", json!({ "org": org })).await,
        409,
        "the owner hands ownership over first"
    );
    assert_eq!(
        refused(&s.carol_app, &back, "leaveOrg", json!({ "org": org })).await,
        404,
        "not in it any more"
    );
    let bob_app = &s.bob_app;
    let (model, args, _) = approved(
        &s.c,
        bob_app,
        &back,
        "leaveOrg",
        json!({ "org": org }),
        &mut s.bob_page,
    )
    .await;
    assert_eq!(model["title"], "Leave guild", "{model}");
    assert_eq!(model["member"]["role"], "admin", "{model}");
    assert_eq!(
        args,
        json!({ "account": bob, "__method": "__remove_member" })
    );
    let _o = s.org_until(|o| o["members"].get(&bob).is_none()).await;
}

/// A chat app's server settings, from its own frontend: rename, what members
/// and teams may do, every app added later, and deleting it (the page counts
/// what goes with it).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_frontend_changes_and_deletes_its_server_on_the_page() {
    let mut s = Server::start().await;
    let (org, team, back) = (s.org.clone(), s.team.clone(), s.back.clone());
    let bob = s.bob_id.clone();
    let alice_app = &s.alice_app;

    // renameOrg.
    let e = alice_app
        .post(&format!("orgs/{org}/name"), json!({ "name": "hall" }))
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    let name = |n: &str| json!({ "org": org, "name": n });
    assert_eq!(
        refused(&s.bob_app, &back, "renameOrg", name("hall")).await,
        403,
        "a member renames nothing"
    );
    assert_eq!(refused(alice_app, &back, "renameOrg", name(" ")).await, 400);
    let (model, args, result) = approved(
        &s.c,
        alice_app,
        &back,
        "renameOrg",
        name("hall"),
        &mut s.alice_page,
    )
    .await;
    assert_eq!(model["title"], "Rename guild to hall", "{model}");
    assert_eq!(args, json!({ "name": "hall", "__method": "__rename_org" }));
    assert_eq!(
        result["outcome"],
        json!({ "orgId": org, "name": "hall" }),
        "{result}"
    );
    let _o = s.org_until(|o| o["name"] == "hall").await;

    // setCapabilities, a member's: Bob may create apps and invite people.
    let e = alice_app
        .post(
            &format!("orgs/{org}/capabilities"),
            json!({ "account": bob, "capabilities": 3 }),
        )
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    let caps = json!({ "org": org, "account": bob, "capabilities": 3 });
    assert_eq!(
        refused(&s.bob_app, &back, "setCapabilities", caps.clone()).await,
        403
    );
    let (model, args, _) = approved(
        &s.c,
        alice_app,
        &back,
        "setCapabilities",
        caps,
        &mut s.alice_page,
    )
    .await;
    assert_eq!(
        model["title"], "Change what Bobby across hall can do",
        "{model}"
    );
    assert_eq!(
        args,
        json!({ "team": null, "account": bob, "capabilities": 3, "__method": "__set_capabilities" })
    );
    let _o = s.org_until(|o| o["capabilities"][&bob] == 3).await;
    // ... and a team's default.
    let default = json!({ "org": org, "team": team, "capabilities": 1 });
    assert_eq!(
        refused(&s.carol_app, &back, "setCapabilities", default.clone()).await,
        404,
        "a team she does not see"
    );
    let (model, args, _) = approved(
        &s.c,
        alice_app,
        &back,
        "setCapabilities",
        default,
        &mut s.alice_page,
    )
    .await;
    assert_eq!(
        model["title"], "Change what everyone in general can do by default",
        "{model}"
    );
    assert_eq!(args["__method"], "__set_default_capabilities", "{args}");
    let _o = s
        .org_until(|o| o["teams"][&team]["defaultCapabilities"] == 1)
        .await;

    // setAllApps.
    let e = alice_app
        .post(
            &format!("orgs/{org}/all-apps"),
            json!({ "account": bob, "allApps": true }),
        )
        .await
        .unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    let all = |on: bool| json!({ "org": org, "account": bob, "allApps": on });
    assert_eq!(
        refused(&s.bob_app, &back, "setAllApps", all(true)).await,
        403
    );
    assert_eq!(
        refused(alice_app, &back, "setAllApps", all(false)).await,
        409,
        "nothing would change"
    );
    let (model, args, _) = approved(
        &s.c,
        alice_app,
        &back,
        "setAllApps",
        all(true),
        &mut s.alice_page,
    )
    .await;
    assert_eq!(
        model["title"], "Give Bobby every app added to hall",
        "{model}"
    );
    assert_eq!(args["__method"], "__set_all_apps", "{args}");
    let _o = s.org_until(|o| o["allApps"] == json!([bob])).await;

    // deleteOrg: a stale page is refused, then the page counts what goes.
    let e = alice_app.delete(&format!("orgs/{org}")).await.unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    let gone = json!({ "org": org });
    assert_eq!(
        refused(&s.bob_app, &back, "deleteOrg", gone.clone()).await,
        403,
        "only the owner deletes it"
    );
    let made = ask(alice_app, &back, "deleteOrg", gone.clone())
        .await
        .unwrap();
    let stale = Page::new(made["url"].as_str().unwrap());
    // An invite made after the page counted them, by Bob (who may invite
    // now): a request of Alice's own would replace hers, as one account
    // holds one undecided request per node.
    let made = ask(
        &s.bob_app,
        &back,
        "createInvite",
        json!({ "org": org, "role": "member" }),
    )
    .await
    .unwrap();
    let page = Page::new(made["url"].as_str().unwrap());
    let ((code, done), _) = page.approve(&s.c, &mut s.bob_page).await;
    assert_eq!(code, 200, "{done}");
    let (code, answer) = stale.post("approve", json!({})).await;
    assert_eq!(code, 409, "{answer}");
    assert_eq!(answer["error"], "CONSENT_STALE", "{answer}");
    let (model, args, result) =
        approved(&s.c, alice_app, &back, "deleteOrg", gone, &mut s.alice_page).await;
    assert_eq!(
        model["title"], "Delete hall and everything in it",
        "{model}"
    );
    assert_eq!(
        model["delete"],
        json!({
            "org": org, "members": 3, "teams": 1, "invites": 1, "apps": 0, "appNames": [],
        })
    );
    assert_eq!(model["attention"][0]["flag"], "deletes", "{model}");
    assert_eq!(
        model["attention"][0]["text"],
        "Deleting hall deletes its 1 team, 1 invite and 0 apps, for good."
    );
    assert_eq!(args, json!({ "org": org, "__method": "__delete_org" }));
    assert_eq!(result["outcome"], json!({ "apps": [] }), "{result}");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let e = loop {
        match s.alice.get(&format!("orgs/{org}")).await {
            Err(e) => break e,
            Ok(_) => assert!(
                tokio::time::Instant::now() < deadline,
                "the org is still there"
            ),
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    assert_eq!(status(&e), 404, "{e}");
}

/// One app's page asks for others in an organization: one approval gives each package its app
/// team, and that package's own page then works there. The asking app gains nothing in them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_frontend_adds_other_apps_on_the_page() {
    let mut s = Server::start().await;
    let (alice_app, back) = (&s.alice_app, s.back.clone());
    let (mail, tasks) = ("com.test.mail", "com.test.tasks");
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[12; 32]);
    for (package, name) in [(mail, "Mail"), (tasks, "Tasks")] {
        let d = Declares {
            name: Some(name),
            ..Declares::default()
        };
        let (mpk, _) = release_of(package, "1.0.0", &kv_wasm(), &publisher, &d);
        let _r = s.alice.packages().upload(mpk, Some(&s.org)).await.unwrap();
    }
    let add = |org: &str, packages: &[&str]| json!({ "org": org, "packages": packages });

    // An organization that keeps no list of its apps, and one who is no admin.
    assert_eq!(
        refused(alice_app, &back, "addApps", add(&s.org, &[mail])).await,
        409
    );
    assert_eq!(
        refused(&s.bob_app, &back, "addApps", add(&s.org, &[mail])).await,
        403
    );

    let (_, _, made) = approved(
        &s.c,
        alice_app,
        &back,
        "createOrg",
        json!({ "name": "Acme" }),
        &mut s.alice_page,
    )
    .await;
    let org = made["outcome"]["orgId"].as_str().unwrap().to_owned();
    let _o = get_until(&s.alice, &format!("orgs/{org}"), |o| o["name"] == "Acme").await;
    for (packages, code) in [
        (vec![], 400),
        (vec![mail, mail], 400),
        (vec!["com.test.none"], 404),
        (vec![PACKAGE], 409),
    ] {
        assert_eq!(
            refused(alice_app, &back, "addApps", add(&org, &packages)).await,
            code,
            "{packages:?}"
        );
    }
    assert_eq!(
        refused(&s.bob_app, &back, "addApps", add(&org, &[mail])).await,
        404,
        "not his organization"
    );

    // The one it has already is left out.
    let (model, args, result) = approved(
        &s.c,
        alice_app,
        &back,
        "addApps",
        add(&org, &[PACKAGE, mail, tasks]),
        &mut s.alice_page,
    )
    .await;
    assert_eq!(model["title"], "Add 2 apps to Acme", "{model}");
    assert_eq!(
        model["points"][0], "Acme gets Mail (com.test.mail), Tasks (com.test.tasks).",
        "every app is in the line the main view shows: {model}"
    );
    assert_eq!(
        model["points"][1], "Everyone in Acme can use them, except its guests.",
        "{model}"
    );
    assert_eq!(args["__method"], "__scope_apps", "{args}");
    assert_eq!(args["shared"], false, "every team stays open: {args}");
    let teams = result["outcome"]["teams"].as_array().unwrap();
    assert_eq!(teams.len(), 2, "{result}");
    assert_eq!(result["outcome"]["mode"], "standalone", "{result}");
    let team = teams[0]["teamId"].as_str().unwrap();
    assert_eq!(teams[0]["package"], mail, "{result}");

    // Mail's own page makes its instance there; the page that asked may not.
    let port = url::Url::parse(&s.c.urls[1]).unwrap().port().unwrap();
    let at = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(mail)
    );
    let in_mail = s.c.client(1);
    let mut key = SoftAuthenticator::with_key(&s.alice_page, "localhost", &at);
    let _s = in_mail.sign_in(&mut key).await.unwrap();
    let inbox = json!({
        "name": "Inbox", "package": mail, "org": org,
        "grants": [{ "kind": "team", "team": team }],
    });
    let e = alice_app.post("apps", inbox.clone()).await.unwrap_err();
    assert_eq!(status(&e), 403, "{e}");
    let made = in_mail.post("apps", inbox).await.unwrap();
    assert!(made["appId"].is_string(), "{made}");
}

/// Where one app is only its own people's, an app added is too: nobody else gets it, and the
/// apps open to everyone stay open.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_added_beside_a_closed_one_is_its_own_peoples_and_closes_no_other() {
    let mut s = Server::start().await;
    let org = s.org.clone();
    let (crm, mail) = ("com.test.crm", "com.test.mail");
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[12; 32]);
    for package in [crm, mail] {
        let (mpk, _) = release_of(
            package,
            "1.0.0",
            &kv_wasm(),
            &publisher,
            &Declares::default(),
        );
        let _r = s.alice.packages().upload(mpk, Some(&org)).await.unwrap();
    }
    let mut key = SoftAuthenticator::with_key(&s.alice_page, "localhost", ORIGIN);
    let apps = json!([
        { "package": PACKAGE, "join": "invite", "keep": [] },
        { "package": crm, "join": "everyone" },
    ]);
    let made = s
        .alice
        .post_confirmed(
            &format!("orgs/{org}/app-teams"),
            json!({ "apps": apps }),
            &mut key,
        )
        .await
        .unwrap();
    assert_eq!(made["mode"], "shared", "{made}");
    let open = made["teams"][1]["teamId"].as_str().unwrap().to_owned();

    s.alice_page = SoftAuthenticator::with_key(&key, "localhost", &origin(&s.c.urls[1]));
    let (model, _, result) = approved(
        &s.c,
        &s.alice_app,
        &s.back,
        "addApps",
        json!({ "org": org, "packages": [mail] }),
        &mut s.alice_page,
    )
    .await;
    assert_eq!(result["outcome"]["mode"], "shared", "{result}");
    let added = result["outcome"]["teams"][0]["teamId"].as_str().unwrap();
    let o = s.org_until(|o| o["teams"].get(added).is_some()).await;
    assert_eq!(o["teams"][&open]["join"], "everyone", "{o}");
    let team = &o["teams"][added];
    assert_eq!(team["join"], "invite", "{o}");
    assert_eq!(team["members"], json!({ &s.alice_id: true }), "{o}");
    assert_eq!(
        model["points"][1],
        "You can use each one, and so can whoever gets every app added later. You choose who else does.",
        "{model}"
    );
}
