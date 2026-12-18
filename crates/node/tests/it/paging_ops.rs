//! The operator's list routes of secrets, grants, usage, sign-up invites, deployers, managed
//! packages and served origins, on the list convention (`?cursor=&limit=` in, `{ items, next }` out).

use calimero_client::{Client, Request};
use calimero_node::system::{Deployers, Deployments};
use reqwest::Method;
use serde_json::{json, Value};

use crate::common::paging::check;
use crate::common::{operator_sign, ops_signed};
use crate::harness::{home_org, signed_up, wire, Cluster};
use crate::package_origins::release;
use crate::sign_up::operator_invite;

const HOST: &str = "api.example.com";

/// A client holding the ops token.
async fn ops_client(c: &Cluster) -> Client {
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    ops
}

async fn ops_put(ops: &Client, path: &str, body: Value) {
    let _ok = ops
        .transport()
        .approved(
            Request::new(Method::PUT, path).json(body),
            None,
            Some(&operator_sign),
        )
        .await
        .unwrap();
}

async fn account_of(client: &Client) -> String {
    client.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Two secrets, each granted twice, and the sign-up invites of an operator.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_ops_secret_and_invite_lists_page_by_cursor() {
    let c = Cluster::start(3).await;
    let ops = ops_client(&c).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let mut orgs = Vec::new();
    for name in ["one", "two"] {
        let org = alice
            .orgs()
            .create(name, None, None)
            .await
            .map(wire)
            .unwrap();
        orgs.push(format!("org:{}", org["orgId"].as_str().unwrap()));
    }
    orgs.sort();
    let signer = calimero_bundle::derive_signer_id_did_key(
        ed25519_dalek::SigningKey::from_bytes(&[25; 32])
            .verifying_key()
            .as_bytes(),
    );
    for name in ["ONE_KEY", "TWO_KEY"] {
        let scope = json!({ "value": "v", "packages": ["com.test.pkg"], "signers": [signer], "hosts": [HOST] });
        ops_put(&ops, &format!("ops/secrets/{name}"), scope).await;
    }
    for grantee in &orgs {
        ops_put(
            &ops,
            &format!("ops/secrets/ONE_KEY/grants/{grantee}"),
            json!({}),
        )
        .await;
    }

    let secrets = check(|cursor, limit| {
        let ops = ops.ops();
        async move { ops.secrets(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(secrets[0]["name"], "ONE_KEY", "{secrets:?}");
    let grants = check(|cursor, limit| {
        let ops = ops.ops();
        async move {
            ops.secret_grants("ONE_KEY", cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(grants, [json!(orgs[0]), json!(orgs[1])]);
    let usage = check(|cursor, limit| {
        let ops = ops.ops();
        async move {
            ops.secret_usage("ONE_KEY", cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(usage[1]["grantee"], orgs[1].as_str(), "{usage:?}");

    for token in ["sup_one_00000000000", "sup_two_00000000000"] {
        let _i = operator_invite(&ops, token, 1).await;
    }
    let invites = check(|cursor, limit| {
        let ops = ops.ops();
        async move {
            ops.sign_up_invite_list(cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert!(
        !json!(invites).to_string().contains("sup_one"),
        "{invites:?}"
    );
}

/// Two deployer grants on a cluster that grants them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_deployer_list_pages_by_cursor() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.governance.deployments = Deployments::Granted;
        cfg.governance.deployers = Deployers::Operator;
    })
    .await;
    let ops = ops_client(&c).await;
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    for who in [&alice, &bob] {
        let _ok = ops_signed(
            &ops,
            "ops/deployers",
            json!({ "deployer": { "account": account_of(who).await } }),
        )
        .await
        .unwrap();
    }
    let grants = check(|cursor, limit| {
        let deployments = ops.deployments();
        async move {
            deployments
                .deployer_list(cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert!(grants[0]["key"].as_str().unwrap().starts_with("account:"));
}

/// Two packages the operator manages, and two origins a cluster serves frontends on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_managed_package_and_served_origin_lists_page_by_cursor() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("apps.localhost".into())).await;
    let ops = ops_client(&c).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let signer = calimero_bundle::derive_signer_id_did_key(
        ed25519_dalek::SigningKey::from_bytes(&[5; 32])
            .verifying_key()
            .as_bytes(),
    );
    let home = home_org(&alice).await;
    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    for (package, host) in [
        ("com.test.one", "one.localhost"),
        ("com.test.two", "two.localhost"),
    ] {
        let _ok = alice
            .packages()
            .upload(release(package, "1.0.0"), Some(&home))
            .await
            .unwrap();
        let _ok = ops_signed(
            &ops,
            "ops/managed-packages",
            json!({ "package": package, "signer": signer }),
        )
        .await
        .unwrap();
        let origin = format!("http://{host}:{port}");
        let _ok = alice
            .packages()
            .origins_add(package, &origin, None, Some(true), Some(&mut pk))
            .await
            .unwrap();
    }

    let managed = check(|cursor, limit| {
        let ops = ops.ops();
        async move {
            ops.managed_packages(cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    assert_eq!(managed[0]["signer"], signer.as_str(), "{managed:?}");
    let served = check(|cursor, limit| {
        let ops = ops.ops();
        async move { ops.served(cursor.as_deref(), limit).await.map(wire) }
    })
    .await;
    assert_eq!(served.len(), 2, "{served:?}");
}

/// The app groups a node hosts, in `GET /ops/status`, a page of apps at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_ops_status_pages_its_hosted_groups_by_cursor() {
    let c = Cluster::start_dense(3).await;
    let ops = ops_client(&c).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(crate::harness::kv_wasm())
        .await
        .unwrap()
        .hash;
    for name in ["one", "two"] {
        let _app = alice
            .apps()
            .create(crate::harness::typed(
                json!({ "name": name, "bundle": &bundle }),
            ))
            .await
            .unwrap();
    }
    let status = |cursor: Option<String>, limit: Option<u64>| {
        let mut req = Request::new(Method::GET, "ops/status");
        if let Some(c) = cursor {
            req = req.query("cursor", c);
        }
        if let Some(l) = limit {
            req = req.query("limit", l.to_string());
        }
        let ops = &ops;
        async move { ops.transport().json(req).await }
    };
    crate::common::paging::refuses_bad_input(&status).await;
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = status(cursor, Some(1)).await.unwrap();
        let groups = page["items"].as_array().unwrap();
        assert!(groups.len() <= 1, "{page}");
        seen.extend(groups.iter().map(|g| g["app"].as_str().unwrap().to_owned()));
        match page["next"].as_str() {
            Some(n) => cursor = Some(n.to_owned()),
            None => break,
        }
    }
    let whole = status(None, None).await.unwrap();
    let all: Vec<String> = whole["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["app"].as_str().unwrap().to_owned())
        .collect();
    assert!(all.len() >= 2, "{whole}");
    assert_eq!(seen, all);
}

/// The operator follows its organization run a page of apps at a time, without being a member.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_follows_its_upgrade_run_page_by_page() {
    use calimero_node::system::{Authority, Governance};
    let c = Cluster::start_with(3, |cfg| {
        cfg.governance = Governance {
            app_upgrades: Authority::Operator,
            ..Governance::default()
        };
    })
    .await;
    let ops = ops_client(&c).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    for version in ["1.0.0", "1.1.0"] {
        let _ok = alice
            .packages()
            .upload(release("com.test.opsrun", version), None)
            .await
            .unwrap();
    }
    let mut made = Vec::new();
    for name in ["one", "two", "three"] {
        let app = alice
            .apps()
            .create(crate::harness::typed(json!({
                "name": name, "package": "com.test.opsrun", "version": "1.0.0", "org": org
            })))
            .await
            .unwrap();
        made.push(app.app_id);
    }
    let run = crate::common::ops_signed(
        &ops,
        &format!("ops/orgs/{org}/upgrade"),
        json!({ "package": "com.test.opsrun", "version": "1.1.0" }),
    )
    .await
    .unwrap();
    let path = format!("ops/orgs/{org}/upgrades/{}", run["runId"].as_str().unwrap());
    let page = |cursor: Option<String>, limit: Option<u64>| {
        let mut req = Request::new(Method::GET, path.clone());
        if let Some(c) = cursor {
            req = req.query("cursor", c);
        }
        if let Some(l) = limit {
            req = req.query("limit", l.to_string());
        }
        let ops = &ops;
        async move { ops.transport().json(req).await }
    };
    crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "the run finished",
        || async {
            let r = page(None, None).await.unwrap();
            (r["finished"] == json!(true)).then_some(()).ok_or(r)
        },
    )
    .await;
    crate::common::paging::refuses_bad_input(&page).await;

    let (mut seen, mut cursor) = (Vec::new(), None);
    loop {
        let r = page(cursor, Some(1)).await.unwrap();
        seen.extend(
            crate::common::run_apps(&r, "done")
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

/// The operator pages a package's releases oldest first, an older release with the outbound
/// prefixes it declares; a package it installed none of is `404`, and only the ops token reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_pages_a_packages_releases_with_their_outbound() {
    const PACKAGE: &str = "com.test.pinned";
    const OLD_PREFIX: &str = "https://old.outbound.test/v1/";
    const NEW_PREFIX: &str = "https://new.outbound.test/v2/";
    let c = Cluster::start(3).await;
    let ops = ops_client(&c).await;
    let key = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
    for (version, prefix) in [
        ("1.10.0", NEW_PREFIX),
        ("1.0.0", OLD_PREFIX),
        ("1.2.0", NEW_PREFIX),
    ] {
        let _ok = ops
            .ops()
            .package_upload(crate::component_cluster::mpk_declaring(
                PACKAGE,
                version,
                &crate::harness::kv_wasm(),
                &key,
                &[prefix],
            ))
            .await
            .unwrap();
    }

    let versions = check(|cursor, limit| {
        let ops = ops.ops();
        async move {
            ops.package_get(PACKAGE, cursor.as_deref(), limit)
                .await
                .map(wire)
        }
    })
    .await;
    let order: Vec<_> = versions.iter().map(|v| v["version"].clone()).collect();
    assert_eq!(order, [json!("1.0.0"), json!("1.2.0"), json!("1.10.0")]);
    assert_eq!(versions[0]["outbound"], json!([OLD_PREFIX]), "{versions:?}");
    assert_eq!(versions[2]["outbound"], json!([NEW_PREFIX]), "{versions:?}");
    assert_eq!(
        versions[0]["installedBy"],
        calimero_node::system::OPERATOR,
        "{versions:?}"
    );

    let whole = ops
        .ops()
        .package_get(PACKAGE, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(whole["latest"], "1.10.0", "{whole}");

    let missing = ops
        .ops()
        .package_get("com.test.absent", None, None)
        .await
        .unwrap_err();
    assert_eq!(missing.code(), Some("NOT_FOUND"), "{missing:?}");

    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let refused = alice
        .ops()
        .package_get(PACKAGE, None, None)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some("FORBIDDEN"), "{refused:?}");
}
