//! Who reaches a node and an app: attested clients, allowed origins, and API keys'
//! scopes.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn organizations_gate_apps_and_api_keys_are_scoped() {
    let c = Cluster::start(3).await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let (carol, _cpk) = signed_up(&c, 2, "carol").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();

    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let team = alice
        .orgs()
        .team_create(&org, "eng", TeamJoin::Invite, None)
        .await
        .map(wire)
        .unwrap()["teamId"]
        .as_str()
        .unwrap()
        .to_owned();
    let invite = alice
        .orgs()
        .invite_create(
            &org,
            typed(json!({ "role": "member", "teams": [team] })),
            Some(&mut apk),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = bob.orgs().invite_redeem(&invite).await.unwrap();
    // The invite was single-use.
    let e = carol.orgs().invite_redeem(&invite).await.unwrap_err();
    assert!(e.code().is_some());

    let o: Value = bob
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(o["members"][&bob_id], json!("member"));
    assert_eq!(o["teams"][&team]["members"][&bob_id], json!(false));

    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "team-kv", "bundle": &bundle, "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _r = bob
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "from", "value": "bob" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let e = carol
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "from", "value": "carol" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"));

    // Removing bob from the org cuts him off at once.
    let _r = alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut apk))
        .await
        .map(wire)
        .unwrap();
    for _ in 0..20 {
        if bob
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "x", "value": "y" })),
                None,
                None,
                None,
            )
            .await
            .is_err()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let e = bob
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "x", "value": "y" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NOT_FOUND"));

    // A read-only API key reads but does not write.
    let (_id, key) = alice
        .auth()
        .apikey_create(
            typed(json!({ "readOnly": true, "apps": [app] })),
            Some(&mut apk),
        )
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = c.client(2);
    agent.use_api_key(&key).await;
    let v = agent
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "from" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("bob"));
    let e = agent
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "b" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clients_refuse_unattested_nodes_and_plain_requests() {
    let c = Cluster::start(3).await;
    // A client that trusts only real TEEs refuses a mock quote before sending anything.
    let strict = Client::connect(
        &c.urls[0],
        Policy {
            allow_mock: false,
            ..Policy::default()
        },
    )
    .unwrap();
    let e = strict
        .auth()
        .login_begin(None, None, None)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("mock quote refused"), "{e}");

    // A plain (unsealed) request is refused; attestation and health are served.
    let plain = reqwest::Client::new();
    let r = plain
        .post(format!("{}auth/passkey/login/begin", c.urls[0]))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let r = plain
        .get(format!("{}health", c.urls[0]))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    // A peer route without the cluster secret is refused, even sealed.
    let client = c.client(0);
    let e =
        client
            .transport()
            .json(Request::new(Method::POST, "internal/system").json(
                json!({ "op": "registerNode", "args": { "node": { "id": 9, "addr": "x" } } }),
            ))
            .await
            .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"));

    // The Ops API needs the operator credential and returns counts only.
    let e = client.ops().status().await.unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browsers_on_allowed_origins_may_call_the_node() {
    let c = Cluster::start(3).await;
    let http = reqwest::Client::new();
    let preflight = |origin: &'static str| {
        http.request(reqwest::Method::OPTIONS, format!("{}sealed", c.urls[0]))
            .header("origin", origin)
            .header("access-control-request-method", "POST")
            .header(
                "access-control-request-headers",
                "content-type,x-calimero-handshake-cookie",
            )
            .send()
    };
    let ok = preflight(ORIGIN).await.unwrap();
    assert_eq!(
        ok.headers().get("access-control-allow-origin").unwrap(),
        ORIGIN
    );
    // The sealed handshake cookie: a page may send it and read it off the answer.
    let allowed = ok.headers()["access-control-allow-headers"]
        .to_str()
        .unwrap();
    assert!(allowed.contains("x-calimero-handshake-cookie"), "{allowed}");
    let other = preflight("https://evil.example").await.unwrap();
    assert!(other.headers().get("access-control-allow-origin").is_none());
    // A simple GET carries the header too.
    let health = http
        .get(format!("{}health", c.urls[0]))
        .header("origin", ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(
        health.headers().get("access-control-allow-origin").unwrap(),
        ORIGIN
    );
    let exposed = health.headers()["access-control-expose-headers"]
        .to_str()
        .unwrap();
    assert!(exposed.contains("x-calimero-handshake-cookie"), "{exposed}");
}

/// Security review: an API key's scope (`apps`, `methods`, `readOnly`) was
/// enforced only by `gate`, so on the routes that read an app's record or
/// change settings a key scoped to one app reached every app its account
/// reaches: it read another app's record and rewrote its metadata, and
/// changed the organization's. Now `within` holds a key to its apps on every
/// route that names one, settings writes refuse a read-only or method-scoped
/// key, and an organization's settings need an unscoped key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_api_keys_scope_holds_on_every_route_not_only_calls() {
    let c = Cluster::start(3).await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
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
    let mut apps = Vec::new();
    for name in ["kept", "other"] {
        apps.push(
            alice
                .apps()
                .create(typed(
                    json!({ "name": name, "bundle": &bundle, "org": org }),
                ))
                .await
                .map(|a| a.app_id)
                .unwrap(),
        );
    }
    let (kept, other) = (&apps[0], &apps[1]);

    let scoped = alice
        .auth()
        .apikey_create(typed(json!({ "apps": [kept] })), Some(&mut apk))
        .await
        .map(|k| k.key)
        .unwrap();
    let agent = c.client(1);
    agent.use_api_key(&scoped).await;

    // Its own app as before.
    let _ok = agent.apps().get(kept).await.unwrap();
    let _ok = agent
        .apps()
        .metadata(kept, json!({ "label": "mine" }))
        .await
        .unwrap();
    // Another app of the same account: neither its record nor its metadata.
    let e = agent.apps().get(other).await.unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let e = agent
        .apps()
        .metadata(other, json!({ "label": "taken" }))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let listed: Value = agent
        .apps()
        .list(None, None, None, None)
        .await
        .map(wire)
        .unwrap();
    let ids: Vec<&str> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["appId"].as_str())
        .collect();
    assert_eq!(ids, [kept.as_str()], "{listed}");
    // Nor the organization's settings.
    let e = agent
        .orgs()
        .metadata(&org, json!({ "label": "taken" }))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let o: Value = alice
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_ne!(o["metadata"]["label"], json!("taken"), "{o}");
    let a: Value = alice.apps().get(other).await.map(wire).unwrap();
    assert_ne!(a["metadata"]["label"], json!("taken"), "{a}");

    // A read-only key reads its app and changes none of its settings.
    let read_only = alice
        .auth()
        .apikey_create(
            typed(json!({ "readOnly": true, "apps": [kept] })),
            Some(&mut apk),
        )
        .await
        .map(|k| k.key)
        .unwrap();
    let reader = c.client(2);
    reader.use_api_key(&read_only).await;
    let _ok = reader.apps().get(kept).await.unwrap();
    let e = reader
        .apps()
        .metadata(kept, json!({ "label": "changed" }))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
}

/// A key asked for with a field the node does not read, such as the `pipelines` scope
/// clients of earlier releases send, is refused: made without it, the key would reach every
/// method of every app the account reaches.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_asked_with_a_scope_the_node_does_not_read_is_refused() {
    let c = Cluster::start(1).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let e = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, "auth/apikeys")
                .json(json!({ "label": "nightly", "pipelines": ["nightly"] })),
            &mut pk,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_REQUEST"), "{e}");
    let keys = alice
        .transport()
        .json(Request::new(Method::GET, "auth/apikeys"))
        .await
        .unwrap();
    assert_eq!(keys["items"], json!([]), "no key made: {keys}");
}
