//! The one list convention (`?cursor=&limit=` in, `{ items, next }` out) on every list route:
//! each route reaches all its items a page at a time, and refuses a bad cursor or limit.

use calimero_identity::testing::SoftAuthenticator;
use serde_json::json;

use crate::common::paging::check;
use crate::harness::{home_org, kv_wasm, signed_up, typed, wire, Cluster, ORIGIN};
use crate::package_origins::release;

/// A second passkey sign-in, so the account has two sessions and two activity entries.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_account_lists_page_by_cursor() {
    let c = Cluster::start(3).await;
    let (laptop, mut pk) = signed_up(&c, 0, "alice").await;
    let _second = c.client(0).sign_in(&mut pk).await.unwrap();
    for label in ["one", "two"] {
        laptop
            .auth()
            .apikey_create(typed(json!({ "label": label })), Some(&mut pk))
            .await
            .unwrap();
    }

    let sessions = check(|cursor, limit| {
        let auth = laptop.auth();
        async move { auth.sessions_list(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert!(sessions.len() >= 2);

    let activity = check(|cursor, limit| {
        let auth = laptop.auth();
        async move { auth.activity_list(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert!(activity.len() >= 3);

    let keys = check(|cursor, limit| {
        let auth = laptop.auth();
        async move { auth.apikey_list(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(keys.len(), 2);
    let _ = (SoftAuthenticator::new("localhost", ORIGIN),);
}

/// Two instances of one account, with two public links, invites and aliases on the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_app_lists_page_by_cursor() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let mut apps = Vec::new();
    for name in ["one", "two"] {
        let made = alice
            .apps()
            .create(typed(json!({ "name": name, "bundle": &bundle })))
            .await
            .unwrap();
        apps.push(made.app_id);
    }
    for n in 0..2 {
        let _link = alice
            .apps()
            .public_link_create(&apps[0], Some("link"), None, None, Some(&mut pk))
            .await
            .unwrap();
        let _invite = alice
            .apps()
            .invite_create(&apps[0], None, None, None, Some(&mut pk))
            .await
            .unwrap();
        alice
            .auth()
            .alias_set(&format!("alias{n}"), &apps[0])
            .await
            .unwrap();
    }

    let own = check(|cursor, limit| {
        let auth = alice.auth();
        async move { auth.account_apps(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(own.len(), 2);
    let in_org = check(|cursor, limit| {
        let (orgs, org) = (alice.orgs(), org.clone());
        async move { orgs.apps(&org, cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(in_org.len(), 2);
    let listed = check(|cursor, limit| {
        let apps = alice.apps();
        async move {
            apps.list(None, None, cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(listed.len(), 2);
    let aliases = check(|cursor, limit| {
        let auth = alice.auth();
        async move { auth.alias_list(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(aliases.len(), 2);
    let links = check(|cursor, limit| {
        let (apps_api, app) = (alice.apps(), apps[0].clone());
        async move {
            apps_api
                .public_link_list(&app, cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(links.len(), 2);
    let invites = check(|cursor, limit| {
        let (apps_api, app) = (alice.apps(), apps[0].clone());
        async move {
            apps_api
                .invite_list(&app, cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(invites.len(), 2);
}

/// Two organization invites, and two apps of an organization each with an update waiting.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_organization_lists_page_by_cursor() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    for _ in 0..2 {
        let _invite = alice
            .orgs()
            .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut pk))
            .await
            .unwrap();
    }
    for version in ["1.0.0", "1.1.0"] {
        let _ok = alice
            .packages()
            .upload(release("com.test.paged", version), None)
            .await
            .unwrap();
    }
    for name in ["one", "two"] {
        let _app = alice
            .apps()
            .create(typed(json!({
                "name": name, "package": "com.test.paged", "version": "1.0.0", "org": org
            })))
            .await
            .unwrap();
    }

    let invites = check(|cursor, limit| {
        let (orgs, org) = (alice.orgs(), org.clone());
        async move {
            orgs.invite_list(&org, cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(invites.len(), 2);
    let updates = check(|cursor, limit| {
        let (orgs, org) = (alice.orgs(), org.clone());
        async move { orgs.updates(&org, cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(updates.len(), 2);
}

/// Two installed releases for the account and two in the operator's catalog.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_package_lists_page_by_cursor() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    for package in ["com.test.one", "com.test.two"] {
        let _ok = alice
            .packages()
            .upload(release(package, "1.0.0"), None)
            .await
            .unwrap();
        let _ok = ops
            .ops()
            .package_upload(release(package, "1.0.0"))
            .await
            .unwrap();
    }

    let own = check(|cursor, limit| {
        let packages = alice.packages();
        async move { packages.list(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert!(own.len() >= 2);
    let catalog = check(|cursor, limit| {
        let ops = ops.ops();
        async move { ops.package_list(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert!(catalog.len() >= 2);
}

/// Two deployments of one account.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_deployment_list_pages_by_cursor() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let id = alice.auth().me().await.map(wire).unwrap()["accountId"].clone();
    for name in ["one", "two"] {
        let _made = alice
            .deployments()
            .create(name, typed(json!({ "account": id })), Some(&mut pk))
            .await
            .unwrap();
    }

    let listed = check(|cursor, limit| {
        let deployments = alice.deployments();
        async move { deployments.list(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(listed.len(), 2);
}

/// The operator's lists of apps, organizations and groups, each with two or more.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_ops_lists_page_by_cursor() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    for name in ["one", "two"] {
        let _app = alice
            .apps()
            .create(typed(json!({ "name": name, "bundle": &bundle })))
            .await
            .unwrap();
    }
    for name in ["one", "two"] {
        let _org = alice.orgs().create(name, None, None).await.unwrap();
    }
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;

    let apps = check(|cursor, limit| {
        let ops = ops.ops();
        async move { ops.apps(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert!(apps.len() >= 2);
    let orgs = check(|cursor, limit| {
        let ops = ops.ops();
        async move { ops.orgs(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert!(orgs.len() >= 2);
    let groups = check(|cursor, limit| {
        let ops = ops.ops();
        async move { ops.groups(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert!(groups.len() >= 2);
}

/// Two origins registered for an instance and two for its package.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_origin_lists_page_by_cursor() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    let _ok = alice
        .packages()
        .upload(release("com.test.origins", "1.0.0"), None)
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({
            "name": "site", "package": "com.test.origins", "version": "1.0.0", "org": org
        })))
        .await
        .unwrap()
        .app_id;
    for n in ["one", "two"] {
        let _ok = alice
            .apps()
            .origin_add(
                &app,
                &format!("https://{n}.example.com"),
                None,
                Some(&mut pk),
            )
            .await
            .unwrap();
        let _ok = alice
            .packages()
            .origins_add(
                "com.test.origins",
                &format!("https://package-{n}.example.com"),
                None,
                None,
                Some(&mut pk),
            )
            .await
            .unwrap();
    }

    let own = check(|cursor, limit| {
        let (apps, app) = (alice.apps(), app.clone());
        async move { apps.origins(&app, cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(own.len(), 2);
    let package = check(|cursor, limit| {
        let packages = alice.packages();
        async move {
            packages
                .origins_list("com.test.origins", cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(package.len(), 2);
}

/// An organization of two members with two app teams.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_member_and_app_team_lists_page_by_cursor() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let (bob, _bob_pk) = signed_up(&c, 1, "bob").await;
    let org = home_org(&alice).await;
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    let _r = bob
        .orgs()
        .invite_redeem(token["token"].as_str().unwrap())
        .await
        .unwrap();
    let mut packages = Vec::new();
    for package in ["com.test.team-a", "com.test.team-b"] {
        let _ok = alice
            .packages()
            .upload(release(package, "1.0.0"), None)
            .await
            .unwrap();
        let _app = alice
            .apps()
            .create(typed(json!({
                "name": package, "package": package, "version": "1.0.0", "org": org
            })))
            .await
            .unwrap();
        packages.push(json!({ "package": package, "name": package }));
    }
    let _scoped = alice
        .orgs()
        .app_teams_scope(&org, Some(typed(json!(packages))), None, Some(&mut pk))
        .await
        .unwrap();

    let members = check(|cursor, limit| {
        let orgs = alice.orgs();
        let org = org.clone();
        async move {
            orgs.members(
                &org,
                Some(calimero_client::types::OrgMembersDetail::Security),
                cursor.as_deref(),
                limit,
            )
            .await
            .map(wire)
        }
    })
    .await;
    assert_eq!(members.len(), 2);
    let teams = check(|cursor, limit| {
        let (orgs, org) = (alice.orgs(), org.clone());
        async move {
            orgs.app_team_list(&org, cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(teams.len(), 2);
}
