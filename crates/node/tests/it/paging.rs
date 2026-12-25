//! The one list convention (`?cursor=&limit=` in, `{ items, next }` out) on every list route:
//! each route reaches all its items a page at a time, and refuses a bad cursor or limit.

use calimero_client::Request;
use calimero_identity::testing::SoftAuthenticator;
use reqwest::Method;
use serde_json::json;

use crate::common::paging::{check, refuses_bad_input, refuses_unparsable_limits};
use crate::common::run_apps;
use crate::harness::poll::{eventually, EVENTUALLY};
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
    refuses_unparsable_limits(&laptop, "auth/sessions").await;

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
            .public_link_create(&apps[0], Some("link"), None, None, None, Some(&mut pk))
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
        async move {
            (ops.groups(cursor.as_deref(), limit).await)
                .map(wire)
                .map(group_ids)
        }
    })
    .await;
    assert!(groups.len() >= 2);
}

/// A page of groups with each group cut to what names it. Its Raft progress (`applied`, `lag`,
/// `lastLog`, `term`, `leader`) moves while the pages are read, so the paged and whole lists
/// are compared by which groups they hold.
fn group_ids(mut page: serde_json::Value) -> serde_json::Value {
    if let Some(items) = page["items"].as_array_mut() {
        for item in items {
            *item = json!({ "family": item["family"], "key": item["key"], "group": item["group"] });
        }
    }
    page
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

/// Three sessions of one account; the others are refreshed between two page calls.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refresh_between_session_pages_skips_and_repeats_nothing() {
    let c = Cluster::start(3).await;
    let (laptop, mut pk) = signed_up(&c, 0, "alice").await;
    let mut others = Vec::new();
    for _ in 0..2 {
        let other = c.client(0);
        let _s = other.sign_in(&mut pk).await.unwrap();
        others.push(other);
    }
    let clients: Vec<&_> = std::iter::once(&laptop).chain(&others).collect();
    let mut own = Vec::new();
    for client in &clients {
        let list = client
            .auth()
            .sessions_list(None, None)
            .await
            .map(wire)
            .unwrap();
        let mine = list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["current"] == true);
        own.push(mine.unwrap()["session"].as_str().unwrap().to_owned());
    }

    let first = laptop
        .auth()
        .sessions_list(None, Some(1))
        .await
        .map(wire)
        .unwrap();
    let seen = first["items"][0]["session"].as_str().unwrap().to_owned();
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    for (client, id) in clients.iter().zip(&own) {
        if *id != seen {
            let _s = client.refresh().await.unwrap();
        }
    }

    let mut ids = vec![seen];
    let mut cursor = first["next"].as_str().map(str::to_owned);
    while let Some(after) = cursor {
        let page = laptop
            .auth()
            .sessions_list(Some(&after), Some(1))
            .await
            .map(wire)
            .unwrap();
        ids.extend(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["session"].as_str().unwrap().to_owned()),
        );
        cursor = page["next"].as_str().map(str::to_owned);
    }
    let mut want = own.clone();
    want.sort();
    ids.sort();
    assert_eq!(ids, want, "every session once");
}

/// An organization-wide run over two apps, read a page of apps at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_runs_apps_page_by_cursor() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    for version in ["1.0.0", "1.1.0"] {
        let _ok = alice
            .packages()
            .upload(release("com.test.paged", version), None)
            .await
            .unwrap();
    }
    let mut made = Vec::new();
    for name in ["one", "two"] {
        let app = alice
            .apps()
            .create(typed(json!({
                "name": name, "package": "com.test.paged", "version": "1.0.0", "org": org
            })))
            .await
            .unwrap();
        made.push(app.app_id);
    }
    let run = alice
        .orgs()
        .upgrade(
            &org,
            typed(json!({ "package": "com.test.paged", "version": "1.1.0" })),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap();
    let run = run["runId"].as_str().unwrap().to_owned();
    let page = |cursor: Option<String>, limit: Option<u64>| {
        let mut req = Request::new(Method::GET, format!("orgs/{org}/upgrades/{run}"));
        if let Some(c) = cursor {
            req = req.query("cursor", c);
        }
        if let Some(l) = limit {
            req = req.query("limit", l.to_string());
        }
        let alice = &alice;
        async move { alice.transport().json(req).await }
    };
    eventually(EVENTUALLY, "the run finished", || async {
        let r = page(None, None).await.unwrap();
        (r["finished"] == json!(true)).then_some(()).ok_or(r)
    })
    .await;

    refuses_bad_input(&page).await;
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let r = page(cursor, Some(1)).await.unwrap();
        assert_eq!(run_apps(&r, "done").len(), 1, "{r}");
        seen.extend(
            run_apps(&r, "done")
                .iter()
                .map(|a| a.as_str().unwrap().to_owned()),
        );
        match r["next"].as_str() {
            Some(n) => cursor = Some(n.to_owned()),
            None => break,
        }
    }
    made.sort();
    seen.sort();
    assert_eq!(seen, made);
}

/// A package's releases page oldest first in version order, and the list carries the newest.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_packages_releases_page_by_version() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    for version in ["1.10.0", "1.0.0", "1.2.0"] {
        let _ok = alice
            .packages()
            .upload(release("com.test.many", version), None)
            .await
            .unwrap();
    }
    let versions = check(|cursor, limit| {
        let packages = alice.packages();
        async move {
            packages
                .get("com.test.many", cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    let order: Vec<_> = versions.iter().map(|v| v["version"].clone()).collect();
    assert_eq!(order, [json!("1.0.0"), json!("1.2.0"), json!("1.10.0")]);

    let listed = alice.packages().list(None, None).await.map(wire).unwrap();
    let item = &listed["items"][0];
    assert_eq!(item["latest"], "1.10.0", "{listed}");
    assert_eq!(item["latestRelease"]["version"], "1.10.0", "{listed}");
    assert_eq!(item["versionCount"], 3, "{listed}");
    assert!(item.get("versions").is_none(), "{listed}");
}

/// Keys added and revoked between two page calls, one of them already seen: the keys present
/// before and after are each seen once, and the revoked one is not seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn keys_added_and_revoked_between_pages_leave_the_rest_seen_once() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let mut ids = Vec::new();
    for label in ["a", "b", "c", "d"] {
        let made = alice
            .auth()
            .apikey_create(typed(json!({ "label": label })), Some(&mut pk))
            .await
            .unwrap();
        ids.push(made.key_id);
    }
    let first = alice
        .auth()
        .apikey_list(None, Some(1))
        .await
        .map(wire)
        .unwrap();
    let seen_first = first["items"][0]["keyId"].as_str().unwrap().to_owned();
    let unseen = ids.iter().find(|id| **id != seen_first).unwrap().clone();
    for gone in [&seen_first, &unseen] {
        alice
            .auth()
            .apikey_revoke(gone, Some(&mut pk))
            .await
            .unwrap();
    }
    let added = alice
        .auth()
        .apikey_create(typed(json!({ "label": "e" })), Some(&mut pk))
        .await
        .unwrap()
        .key_id;

    let mut seen = Vec::new();
    let mut cursor = first["next"].as_str().map(str::to_owned);
    while let Some(after) = cursor {
        let page = alice
            .auth()
            .apikey_list(Some(&after), Some(1))
            .await
            .map(wire)
            .unwrap();
        seen.extend(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| k["keyId"].as_str().unwrap().to_owned()),
        );
        cursor = page["next"].as_str().map(str::to_owned);
    }
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), seen.len(), "a repeat: {seen:?}");
    assert!(
        !seen.contains(&unseen),
        "the revoked key is listed: {seen:?}"
    );
    for id in ids.iter().filter(|id| **id != seen_first && **id != unseen) {
        assert!(seen.contains(id), "skipped {id}: {seen:?}");
    }
    // A key made after the cursor sorts either side of it by id: listed once or not at all.
    assert!(seen.iter().filter(|id| **id == added).count() <= 1);
}

/// A cursor taken from one account's key list, used on another's, lists only the second's keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cursor_from_another_accounts_list_shows_nothing_of_it() {
    let c = Cluster::start(3).await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bpk) = signed_up(&c, 1, "bob").await;
    let mut alices = Vec::new();
    for label in ["a1", "a2", "a3"] {
        let made = alice
            .auth()
            .apikey_create(typed(json!({ "label": label })), Some(&mut apk))
            .await
            .unwrap();
        alices.push(made.key_id);
    }
    let mut bobs = Vec::new();
    for label in ["b1", "b2"] {
        let made = bob
            .auth()
            .apikey_create(typed(json!({ "label": label })), Some(&mut bpk))
            .await
            .unwrap();
        bobs.push(made.key_id);
    }
    let theirs = alice
        .auth()
        .apikey_list(None, Some(1))
        .await
        .map(wire)
        .unwrap();
    let cursor = theirs["next"].as_str().unwrap();
    let page = bob
        .auth()
        .apikey_list(Some(cursor), None)
        .await
        .map(wire)
        .unwrap();
    for key in page["items"].as_array().unwrap() {
        let id = key["keyId"].as_str().unwrap().to_owned();
        assert!(bobs.contains(&id), "bob was shown {id}: {page}");
        assert!(!alices.contains(&id), "bob was shown alice's {id}: {page}");
    }
}
