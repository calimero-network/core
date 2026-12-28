//! Organizations and teams as apps see them, and removals that end an owner's or
//! a member's access.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn apps_see_the_callers_organization_role_and_teams() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let str_of = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = str_of(
        alice
            .orgs()
            .create("Acme", None, None)
            .await
            .map(wire)
            .unwrap(),
        "orgId",
    );
    let team = str_of(
        alice
            .orgs()
            .team_create(&org, "eng", TeamJoin::Invite, None)
            .await
            .map(wire)
            .unwrap(),
        "teamId",
    );
    let invite = str_of(
        alice
            .orgs()
            .invite_create(
                &org,
                typed(json!({ "role": "member", "teams": [team] })),
                Some(&mut a),
            )
            .await
            .map(wire)
            .unwrap(),
        "token",
    );
    let _r = bob.orgs().invite_redeem(&invite).await.unwrap();

    let bundle = alice
        .packages()
        .bundle_put(wasm("team-space"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "bundle": &bundle, "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();

    // The app reads each caller's standing from the node.
    let me = strong_view(&alice, &app, "whoami", json!({})).await;
    assert_eq!(me["role"], "owner");
    assert_eq!(me["org"], json!(org));
    let me = strong_view(&bob, &app, "whoami", json!({ "candidates": [team] })).await;
    assert_eq!(me["role"], "member");
    assert_eq!(me["teams"], json!([team]));

    // Admins write the pinned note; members read it but cannot write it.
    let _ok = alice
        .apps()
        .call(
            &app,
            "setPinned",
            Some(json!({ "text": "hello" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(strong_view(&bob, &app, "pinned", json!({})).await, "hello");
    let err = bob
        .apps()
        .call(
            &app,
            "setPinned",
            Some(json!({ "text": "mine" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("APP_ERROR"), "{err}");

    // Team members write their team's note; alice (owner, who left the team
    // she created and led) cannot.
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ok = alice
        .orgs()
        .team_remove_member(&org, &team, &alice_id, Some(&mut a))
        .await
        .unwrap();
    let _ok = bob
        .apps()
        .call(
            &app,
            "setTeamNote",
            Some(json!({ "team": team, "text": "ship it" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let err = alice
        .apps()
        .call(
            &app,
            "setTeamNote",
            Some(json!({ "team": team, "text": "x" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("APP_ERROR"), "{err}");

    // Made in an organization of her own, the app sees her standing there alone.
    let solo = alice
        .apps()
        .create(typed(
            json!({ "name": "solo", "bundle": &bundle, "newOrg": { "name": "Solo" } }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let home = alice.apps().get(&solo).await.map(wire).unwrap()["org"].clone();
    assert_ne!(home, json!(org));
    let me = alice
        .apps()
        .view(
            &solo,
            "whoami",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result;
    assert_eq!((&me["role"], &me["org"]), (&json!("owner"), &home), "{me}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn teams_work_like_v1_subgroups() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = s(
        alice
            .orgs()
            .create("Docs", None, None)
            .await
            .map(wire)
            .unwrap(),
        "orgId",
    );
    let token = s(
        alice
            .orgs()
            .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
            .await
            .map(wire)
            .unwrap(),
        "token",
    );
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let bob_id = s(bob.auth().me().await.map(wire).unwrap(), "accountId");
    let team = |name: &str, join: &str, parent: Option<&str>| {
        let (name, join, parent) = (name.to_owned(), join.to_owned(), parent.map(str::to_owned));
        let (alice, org) = (&alice, &org);
        async move {
            s(
                alice
                    .orgs()
                    .team_create(org, &name, typed(json!(join)), parent.as_deref())
                    .await
                    .map(wire)
                    .unwrap(),
                "teamId",
            )
        }
    };
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app_in = |team: String| {
        let (alice, org, bundle) = (&alice, &org, &bundle);
        async move {
            alice
                .apps().create(typed(json!({ "name": "folder", "bundle": bundle, "org": org, "grants": [{ "kind": "team", "team": team }] })))
                .await.map(|a| a.app_id)
                .unwrap()
        }
    };

    // An open folder: Bob reaches it through the organization and writes.
    let open = team("Open", "everyone", None).await;
    let open_app = app_in(open.clone()).await;
    set(&bob, &open_app, "bob").await.unwrap();

    // Removed from an open folder, Bob does not come back by inheritance;
    // added again, he is back.
    let _ok = alice
        .orgs()
        .team_remove_member(&org, &open, &bob_id, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    let err = set(&bob, &open_app, "x").await.unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "{err}");
    let _ok = alice
        .orgs()
        .team_set_member(&org, &open, &bob_id, None, None, Some(&mut a))
        .await
        .unwrap();
    set(&bob, &open_app, "back").await.unwrap();

    // The old `lead` flag is refused, not read as a member row.
    let err = alice
        .transport()
        .json(
            Request::new(Method::POST, format!("orgs/{org}/teams/{open}/members"))
                .json(json!({ "account": bob_id, "lead": true })),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("BAD_REQUEST"), "{err}");

    // A restricted folder is a wall, invisible to Bob until he is added.
    let secret = team("Secret", "invite", None).await;
    let secret_app = app_in(secret.clone()).await;
    let err = set(&bob, &secret_app, "x").await.unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "{err}");
    assert!(bob.orgs().team_get(&org, &secret).await.is_err());
    let listed = bob.orgs().get(&org, None, None).await.map(wire).unwrap();
    assert!(listed["teams"].get(&secret).is_none(), "{listed}");
    assert!(listed["teams"].get(&open).is_some(), "{listed}");
    let _ok = alice
        .orgs()
        .team_set_member(
            &org,
            &secret,
            &bob_id,
            Some(TeamRole::Member),
            None,
            Some(&mut a),
        )
        .await
        .unwrap();
    set(&bob, &secret_app, "in").await.unwrap();

    // Nested open teams inherit through their parent; a direct read-only row
    // refuses writes there and nowhere else.
    let child = team("Child", "everyone", Some(&secret)).await;
    let child_app = app_in(child.clone()).await;
    set(&bob, &child_app, "inherited").await.unwrap();
    let _ok = alice
        .orgs()
        .team_set_member(
            &org,
            &child,
            &bob_id,
            Some(TeamRole::ReadOnly),
            None,
            Some(&mut a),
        )
        .await
        .unwrap();
    let err = set(&bob, &child_app, "ro").await.unwrap_err();
    assert_eq!(err.code(), Some("FORBIDDEN"), "{err}");
    // Leaving does not shed the role: he does not come back by inheritance.
    let _ok = bob
        .orgs()
        .team_remove_member(&org, &child, &bob_id, Some(&mut b))
        .await
        .map(wire)
        .unwrap();
    assert!(bob
        .apps()
        .view(
            &child_app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None
        )
        .await
        .is_err());
    let _ok = alice
        .orgs()
        .team_set_member(
            &org,
            &child,
            &bob_id,
            Some(TeamRole::ReadOnly),
            None,
            Some(&mut a),
        )
        .await
        .unwrap();
    // A call that writes nothing still runs for him.
    let read = bob
        .apps()
        .call(&child_app, "len", Some(json!({})), None, None, None)
        .await
        .unwrap();
    assert_eq!(read.result, json!(1));
    set(&bob, &secret_app, "still writes the parent")
        .await
        .unwrap();
    let v = bob
        .apps()
        .view(
            &child_app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await;
    assert_eq!(v.unwrap().result, json!("inherited"));

    // Metadata and visibility belong to the team; moving it under a team Bob
    // is not in hides it from him.
    let _ok = alice
        .orgs()
        .team_update(
            &org,
            &child,
            None,
            None,
            None,
            Some(json!({ "name": "Child", "color": "#f00" })),
        )
        .await
        .map(wire)
        .unwrap();
    let seen = bob.orgs().team_get(&org, &child).await.map(wire).unwrap();
    assert_eq!(seen["metadata"]["color"], "#f00");
    assert_eq!(seen["myRole"], "readOnly");
    let board = team("Board", "invite", None).await;
    let _ok = alice
        .orgs()
        .team_update(
            &org,
            &child,
            None,
            Some(TeamJoin::Invite),
            Some(Some(&board)),
            None,
        )
        .await
        .unwrap();
    // Still a direct member of Child, Bob sees it but not Board above it.
    assert!(bob.orgs().team_get(&org, &child).await.is_ok());
    assert!(bob.orgs().team_get(&org, &board).await.is_err());
    let err = alice
        .orgs()
        .team_update(&org, &board, None, None, Some(Some(&child)), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("REJECTED"), "{err}");

    // A member creates top-level teams only with the capability.
    let err = bob
        .orgs()
        .team_create(&org, "Mine", TeamJoin::Everyone, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("REJECTED"), "{err}");
    let _ok = alice
        .orgs()
        .capabilities(&org, 37, None, None, Some(&mut a))
        .await
        .unwrap();
    let mine = s(
        bob.orgs()
            .team_create(&org, "Mine", TeamJoin::Everyone, None)
            .await
            .map(wire)
            .unwrap(),
        "teamId",
    );
    assert_eq!(
        bob.orgs().team_get(&org, &mine).await.map(wire).unwrap()["myRole"],
        "lead"
    );

    // Deleting a team deletes what is under it, apps included (with the
    // deleter's passkey, since it holds an app).
    let gone = alice
        .orgs()
        .team_delete(&org, &board, None, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(gone["teams"].as_array().unwrap().len(), 2, "{gone}");
    assert_eq!(gone["apps"], json!([child_app]));
    assert!(alice.apps().get(&child_app).await.is_err());
}

/// An organization with `alice` as owner and the others as members (redeemed
/// invites); answers the org id and each member's account id.
async fn org_with(
    alice: &Client,
    a: &mut SoftAuthenticator,
    members: &[&Client],
) -> (String, Vec<String>) {
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = s(
        alice
            .orgs()
            .create("Acme", None, None)
            .await
            .map(wire)
            .unwrap(),
        "orgId",
    );
    let mut ids = Vec::new();
    for m in members {
        let token = s(
            alice
                .orgs()
                .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut *a))
                .await
                .map(wire)
                .unwrap(),
            "token",
        );
        let _r = m.orgs().invite_redeem(&token).await.unwrap();
        ids.push(s(m.auth().me().await.map(wire).unwrap(), "accountId"));
    }
    (org, ids)
}

/// Removed from an organization, a person reaches none of its apps: not one
/// that lists their account (a private channel, a DM), not one they created,
/// and they receive none of its events.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn removal_from_an_organization_ends_account_listed_access() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (org, ids) = org_with(&alice, &mut a, &[&bob]).await;
    let bob_id = ids[0].clone();
    // Bob may create apps here (CREATE_APP | JOIN_OPEN_TEAMS).
    let _ok = alice
        .orgs()
        .capabilities(&org, 5, Some(&bob_id), None, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let listed = alice
        .apps().create(typed(json!({ "name": "dm", "bundle": &bundle, "org": org, "grants": [{ "kind": "account", "account": bob_id }] })))
        .await.map(|a| a.app_id)
        .unwrap();
    let bundle_b = bob
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let own = bob
        .apps()
        .create(typed(
            json!({ "name": "mine", "bundle": &bundle_b, "org": org, "grants": [] }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    set(&bob, &listed, "in").await.unwrap();
    set(&bob, &own, "in").await.unwrap();
    let mut bob_events = bob.events(&listed, 0).await.unwrap();

    let _ok = alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut a))
        .await
        .unwrap();
    all_applied(&c).await;

    for app in [&listed, &own] {
        let err = set(&bob, app, "after").await.unwrap_err();
        assert_eq!(err.code(), Some("NOT_FOUND"), "{app}: {err}");
    }
    set(&alice, &listed, "alice").await.unwrap();
    let mut got = Vec::new();
    while let Ok(Some(e)) = tokio::time::timeout(Duration::from_secs(2), bob_events.next()).await {
        got.push(e);
    }
    // The stream may still hold the event of Bob's own write before the removal.
    assert!(
        got.iter()
            .all(|(_id, _kind, data)| data["value"] != "alice"),
        "a removed member still received {got:?}"
    );
}

/// Removing someone from a team removes their direct rows in the teams below
/// it too (a private channel under an app's team).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn removal_from_a_team_reaches_its_sub_teams() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (org, ids) = org_with(&alice, &mut a, &[&bob]).await;
    let bob_id = ids[0].clone();
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let team = |name: &str, parent: Option<&str>| {
        let (name, parent) = (name.to_owned(), parent.map(str::to_owned));
        let (alice, org) = (&alice, &org);
        async move {
            s(
                alice
                    .orgs()
                    .team_create(org, &name, TeamJoin::Invite, parent.as_deref())
                    .await
                    .map(wire)
                    .unwrap(),
                "teamId",
            )
        }
    };
    let chat = team("Chat", None).await;
    let private = team("design", Some(&chat)).await;
    for t in [&chat, &private] {
        let _ok = alice
            .orgs()
            .team_set_member(&org, t, &bob_id, Some(TeamRole::Member), None, Some(&mut a))
            .await
            .unwrap();
    }
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let channel = alice
        .apps().create(typed(json!({ "name": "design", "bundle": &bundle, "org": org, "grants": [{ "kind": "team", "team": private }] })))
        .await.map(|a| a.app_id)
        .unwrap();
    set(&bob, &channel, "in").await.unwrap();

    let _ok = alice
        .orgs()
        .team_remove_member(&org, &chat, &bob_id, Some(&mut a))
        .await
        .unwrap();
    let err = set(&bob, &channel, "after").await.unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "{err}");
    let view = alice
        .orgs()
        .team_get(&org, &private)
        .await
        .map(wire)
        .unwrap();
    assert!(
        !view.to_string().contains(&bob_id),
        "a row is left below: {view}"
    );
}

/// An inviter below admin names only teams they see: holding INVITE_MEMBERS
/// organization-wide does not open a restricted team they are not in.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_invite_names_only_teams_the_inviter_sees() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let (org, ids) = org_with(&alice, &mut a, &[&bob]).await;
    let bob_id = ids[0].clone();
    // INVITE_MEMBERS | JOIN_OPEN_TEAMS, organization-wide.
    let _ok = alice
        .orgs()
        .capabilities(&org, 6, Some(&bob_id), None, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let team = |name: &str, join: &str| {
        let (name, join) = (name.to_owned(), join.to_owned());
        let (alice, org) = (&alice, &org);
        async move {
            s(
                alice
                    .orgs()
                    .team_create(org, &name, typed(json!(join)), None)
                    .await
                    .map(wire)
                    .unwrap(),
                "teamId",
            )
        }
    };
    let open = team("Open", "everyone").await;
    let secret = team("Secret", "invite").await;
    let _ok = invite(&bob, &org, json!([]), &mut b).await.unwrap();
    let _ok = invite(&bob, &org, json!([open]), &mut b).await.unwrap();
    let err = invite(&bob, &org, json!([secret]), &mut b)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("REJECTED"), "{err}");
    let err = invite(&bob, &org, json!([open, secret]), &mut b)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("REJECTED"), "{err}");
}

/// Deleting a team that holds apps takes the deleter's passkey, and the
/// request names the apps that go with it; an empty team goes without one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn deleting_a_team_with_apps_takes_a_passkey_and_names_them() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let s = |v: Value, k: &str| v[k].as_str().unwrap().to_owned();
    let org = s(
        alice
            .orgs()
            .create("Acme", None, None)
            .await
            .map(wire)
            .unwrap(),
        "orgId",
    );
    let team = |name: &str, parent: Option<&str>| {
        let (name, parent) = (name.to_owned(), parent.map(str::to_owned));
        let (alice, org) = (&alice, &org);
        async move {
            s(
                alice
                    .orgs()
                    .team_create(org, &name, TeamJoin::Invite, parent.as_deref())
                    .await
                    .map(wire)
                    .unwrap(),
                "teamId",
            )
        }
    };
    let empty = team("Empty", None).await;
    let gone = alice
        .orgs()
        .team_delete(&org, &empty, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(gone["apps"], json!([]), "{gone}");

    let chat = team("Chat", None).await;
    let private = team("design", Some(&chat)).await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let channel = alice
        .apps().create(typed(json!({ "name": "design", "bundle": &bundle, "org": org, "grants": [{ "kind": "team", "team": private }] })))
        .await.map(|a| a.app_id)
        .unwrap();
    let err = alice
        .orgs()
        .team_delete(&org, &chat, None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("CONFIRM_REQUIRED"), "{err}");
    assert_eq!(err.details().unwrap()["apps"], json!([channel]), "{err}");
    assert!(alice.apps().get(&channel).await.is_ok());

    let gone = alice
        .orgs()
        .team_delete(&org, &chat, None, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(gone["apps"], json!([channel]), "{gone}");
    assert!(alice.apps().get(&channel).await.is_err());
}

/// `who` changes `app`'s access to `access`.
async fn set_access(
    who: &Client,
    app: &str,
    grants: Value,
) -> Result<Value, Box<calimero_client::Error>> {
    who.apps()
        .access(app, typed(grants))
        .await
        .map(wire)
        .map_err(Box::new)
}

/// `who` sets `app`'s metadata.
async fn set_metadata(
    who: &Client,
    app: &str,
    metadata: Value,
) -> Result<Value, Box<calimero_client::Error>> {
    who.apps()
        .metadata(app, json!(metadata))
        .await
        .map(wire)
        .map_err(Box::new)
}

/// Removed from an organization, the owner of one of its apps manages it no
/// more: they cannot open it to the public (and so reach it again), transfer
/// it, delete it or set its metadata. The organization's admins still can,
/// so they clean it up: transfer one to a member, delete another.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_owner_removed_from_the_organization_no_longer_manages_its_app() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let (org, ids) = org_with(&alice, &mut a, &[&bob, &carol]).await;
    let (bob_id, carol_id) = (ids[0].clone(), ids[1].clone());
    // Bob may create apps here (CREATE_APP | JOIN_OPEN_TEAMS).
    let _ok = alice
        .orgs()
        .capabilities(&org, 5, Some(&bob_id), None, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    let bundle = bob
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let mut apps = Vec::new();
    for name in ["kept", "dropped"] {
        let app = bob
            .apps()
            .create(typed(
                json!({ "name": name, "bundle": &bundle, "org": org, "grants": [{ "kind": "org" }] }),
            ))
            .await
            .map(|a| a.app_id)
            .unwrap();
        set(&bob, &app, "in").await.unwrap();
        apps.push(app);
    }
    let (kept, dropped) = (apps[0].clone(), apps[1].clone());

    let _ok = alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut a))
        .await
        .unwrap();
    all_applied(&c).await;

    for app in [&kept, &dropped] {
        let err = set_access(&bob, app, json!([{ "kind": "anyone" }]))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Some("NOT_FOUND"), "{app}: access: {err}");
        let err = set(&bob, app, "back").await.unwrap_err();
        assert_eq!(err.code(), Some("NOT_FOUND"), "{app}: reached: {err}");
        let err = set_metadata(&bob, app, json!({ "pinned": true }))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Some("NOT_FOUND"), "{app}: metadata: {err}");
        let err = bob
            .apps()
            .transfer(app, &bob_id, None, Some(&mut b))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Some("NOT_FOUND"), "{app}: transfer: {err}");
        let err = bob.apps().delete(app).await.unwrap_err();
        assert_eq!(err.code(), Some("NOT_FOUND"), "{app}: delete: {err}");
    }
    let record = alice.apps().get(&kept).await.map(wire).unwrap();
    assert_eq!(record["grants"], json!([{ "kind": "org" }]), "{record}");
    assert_eq!(record["metadata"], Value::Null, "{record}");

    // The organization's owner hands one to a member and deletes the other.
    let _ok = alice
        .apps()
        .transfer(&kept, &carol_id, None, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    all_applied(&c).await;
    let record = carol.apps().get(&kept).await.map(wire).unwrap();
    assert_eq!(record["owner"], json!(carol_id), "{record}");
    set(&carol, &kept, "carol's").await.unwrap();
    let _ok = alice.apps().delete(&dropped).await.unwrap();
    assert!(alice.apps().get(&dropped).await.is_err());
}

/// An owner who is a member of the app's organization manages it as before,
/// and so does the owner of an app in an organization of their own (made with it),
/// which is handed only to a member of that organization.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_owner_and_a_personal_owner_still_manage_their_apps() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let (carol, mut cpk) = signed_up(&c, 2, "carol").await;
    let (org, ids) = org_with(&alice, &mut a, &[&bob, &carol]).await;
    let (bob_id, carol_id) = (ids[0].clone(), ids[1].clone());
    let _ok = alice
        .orgs()
        .capabilities(&org, 5, Some(&bob_id), None, Some(&mut a))
        .await
        .unwrap();
    let bundle = bob
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let in_org = bob
        .apps()
        .create(typed(
            json!({ "name": "team-app", "bundle": &bundle, "org": org, "grants": [] }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let personal = bob
        .apps()
        .create(typed(
            json!({ "name": "mine", "bundle": &bundle, "newOrg": { "name": "Bob's" } }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    for app in [&in_org, &personal] {
        let _ok = set_access(&bob, app, json!([{ "kind": "anyone" }]))
            .await
            .unwrap();
        let _ok = set_metadata(&bob, app, json!({ "pinned": true }))
            .await
            .unwrap();
    }
    bob.apps()
        .transfer(&in_org, &carol_id, None, Some(&mut b))
        .await
        .unwrap();
    // Carol is not a member of Bob's own organization: refused before the passkey.
    let err = bob
        .apps()
        .transfer(&personal, &carol_id, None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("REJECTED"), "{err}");
    all_applied(&c).await;
    let record = carol.apps().get(&in_org).await.map(wire).unwrap();
    assert_eq!(record["owner"], json!(carol_id), "{record}");
    assert_eq!(record["metadata"], json!({ "pinned": true }), "{record}");
    let _ok = carol.apps().delete(&in_org).await.unwrap();
    let record = bob.apps().get(&personal).await.map(wire).unwrap();
    assert_eq!(record["metadata"], json!({ "pinned": true }), "{record}");
    assert_ne!(record["org"], json!(org), "{record}");
    let _ok = bob.apps().delete(&personal).await.unwrap();
    let _unused = &mut cpk;
}

/// An app on a team is its team's, its owner's only while they are in it:
/// an owner removed from the team, who left it, or who lost it when an open
/// team closed reaches the app no more and manages it no more (no access
/// change, metadata, transfer or deletion), and nobody outside the
/// organization reaches it. The organization's admins transfer it; back in
/// the team, an owner has it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_owner_out_of_the_apps_team_no_longer_reaches_or_manages_it() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut b) = signed_up(&c, 1, "bob").await;
    let (carol, mut cpk) = signed_up(&c, 2, "carol").await;
    let (dave, _d) = signed_up(&c, 0, "dave").await;
    let (erin, _e) = signed_up(&c, 1, "erin").await;
    let (org, ids) = org_with(&alice, &mut a, &[&bob, &carol, &dave]).await;
    let (bob_id, carol_id, dave_id) = (ids[0].clone(), ids[1].clone(), ids[2].clone());
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let team = |name: &str, join: &str| {
        let (name, join) = (name.to_owned(), join.to_owned());
        let (alice, org) = (&alice, &org);
        async move {
            alice
                .orgs()
                .team_create(org, &name, typed(json!(join)), None)
                .await
                .map(wire)
                .unwrap()["teamId"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    // Chat is restricted, Blocks open to the organization.
    let chat = team("Chat", "invite").await;
    let blocks = team("Blocks", "everyone").await;
    for who in [&bob_id, &carol_id, &dave_id] {
        // CREATE_APP | JOIN_OPEN_TEAMS
        let _ok = alice
            .orgs()
            .capabilities(&org, 5, Some(who), None, Some(&mut a))
            .await
            .map(wire)
            .unwrap();
    }
    for who in [&bob_id, &carol_id] {
        let _ok = alice
            .orgs()
            .team_set_member(&org, &chat, who, Some(TeamRole::Member), None, Some(&mut a))
            .await
            .unwrap();
    }
    let on = |t: &str| json!({ "org": org, "grants": [{ "kind": "team", "team": t }] });
    let mut apps = Vec::new();
    for (who, t) in [(&bob, &chat), (&carol, &chat), (&dave, &blocks)] {
        let bundle = who
            .packages()
            .bundle_put(kv_wasm())
            .await
            .map(|b| b.hash)
            .unwrap();
        let app = who
            .apps()
            .create(AppCreateRequest {
                name: Some("channel".to_owned()),
                bundle: Some(bundle),
                ..typed(on(t))
            })
            .await
            .map(|a| a.app_id)
            .unwrap();
        set(who, &app, "in").await.unwrap();
        apps.push(app);
    }
    let (bobs, carols, daves) = (apps[0].clone(), apps[1].clone(), apps[2].clone());

    // Kicked from Chat, Bob neither reaches nor manages his channel.
    let _ok = alice
        .orgs()
        .team_remove_member(&org, &chat, &bob_id, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    // Carol leaves Chat.
    let _ok = carol
        .orgs()
        .team_remove_member(&org, &chat, &carol_id, Some(&mut cpk))
        .await
        .map(wire)
        .unwrap();
    // Blocks closes: Dave, in it by inheritance only, is out.
    let _ok = alice
        .orgs()
        .team_update(&org, &blocks, None, Some(TeamJoin::Invite), None, None)
        .await
        .map(wire)
        .unwrap();
    all_applied(&c).await;
    for (who, app) in [(&bob, &bobs), (&carol, &carols), (&dave, &daves)] {
        let err = set(who, app, "after").await.unwrap_err();
        assert_eq!(err.code(), Some("NOT_FOUND"), "{app}: reached: {err}");
        assert!(who.apps().get(app).await.is_err(), "{app}");
    }
    let err = set(&erin, &bobs, "outside").await.unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "{err}");
    let err = set_access(&bob, &bobs, json!([{ "kind": "anyone" }]))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "access: {err}");
    let err = set_metadata(&bob, &bobs, json!({ "pinned": true }))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "metadata: {err}");
    let err = bob
        .apps()
        .transfer(&bobs, &bob_id, None, Some(&mut b))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "transfer: {err}");
    let err = bob.apps().delete(&bobs).await.unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "delete: {err}");

    // The organization's owner takes Bob's channel; Dave, added back to
    // Blocks, has his again.
    let _ok = alice
        .apps()
        .transfer(&bobs, &alice_id, None, Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    let _ok = alice
        .orgs()
        .team_set_member(
            &org,
            &blocks,
            &dave_id,
            Some(TeamRole::Member),
            None,
            Some(&mut a),
        )
        .await
        .unwrap();
    all_applied(&c).await;
    set(&alice, &bobs, "alice's").await.unwrap();
    set(&dave, &daves, "back").await.unwrap();
    let _ok = set_metadata(&dave, &daves, json!({ "pinned": true }))
        .await
        .unwrap();
}

/// `orgs-of` answers only the app's own organization.
/// Carol is a member of the app's org and the owner of another; a component in the
/// app's org learns only her role there, and an app in an organization of Alice's own
/// (made with it, `newOrg`) learns only that one: Alice's role, nothing of Carol's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_component_sees_no_organization_but_its_own() {
    use calimero_app_host::{Directory as _, OrgRole};
    use calimero_node::component::SysDirectory;

    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (carol, _c) = signed_up(&c, 1, "carol").await;
    let carol_id = carol.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let acme = alice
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
        .invite_create(&acme, typed(json!({ "role": "member" })), Some(&mut a))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = carol.orgs().invite_redeem(&token).await.unwrap();
    let other = carol
        .orgs()
        .create("Other", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let in_org = alice
        .apps()
        .create(typed(
            json!({ "name": "kv-org", "bundle": &bundle, "org": acme }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let personal = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "bundle": &bundle, "newOrg": { "name": "Mine" } }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let node = &c.nodes[0].as_ref().unwrap().node;
    // The node's replica has every org now.
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "node 1 applied every org and app",
        || {
            node.sys(|s| {
                s.orgs.records.contains_key(&other) && s.apps.records.contains_key(&personal)
            })
        },
    )
    .await;
    let dir = SysDirectory::new(Arc::downgrade(node), in_org.clone());
    assert_eq!(
        dir.orgs_of(&carol_id),
        vec![(acme.clone(), OrgRole::Member)],
        "a component saw an organization other than its own"
    );
    let dir = SysDirectory::new(Arc::downgrade(node), personal.clone());
    assert_eq!(
        dir.orgs_of(&carol_id),
        Vec::new(),
        "an app in its own organization saw its caller's orgs"
    );
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mine = node.sys(|s| s.apps.records[&personal].org.clone());
    assert_eq!(
        dir.orgs_of(&alice_id),
        vec![(mine, OrgRole::Owner)],
        "an app in its own organization saw more than its own"
    );
}
