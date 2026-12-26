//! Limits: quotas the log enforces, and oversized entries and arguments.

use calimero_client::transport::Body;

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn quotas_are_enforced_by_the_log() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let mut quotas = ops.ops().quotas_get().await.map(wire).unwrap();
    assert_eq!(quotas["maxAppsPerAccount"], json!(100));
    quotas["maxAppsPerAccount"] = json!(1);
    quotas["maxApiKeysPerAccount"] = json!(1);
    let _ok = ops
        .ops()
        .quotas_set(typed(quotas), Some(&common::operator_sign))
        .await
        .unwrap();

    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let _first = alice
        .apps()
        .create(typed(json!({ "name": "one", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let err = alice
        .apps()
        .create(typed(json!({ "name": "two", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap_err();
    assert_eq!(err.code(), Some("QUOTA_EXCEEDED"), "{err}");

    let _key = alice
        .auth()
        .apikey_create(typed(json!({})), Some(&mut pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let err = alice
        .auth()
        .apikey_create(typed(json!({})), Some(&mut pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap_err();
    assert_eq!(err.code(), Some("QUOTA_EXCEEDED"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn oversized_entry_is_host_denied() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    // 1,000 keys of 1,000 bytes, each with its event: within every per-run limit
    // (writes, events, event size), but about 2 MB of diff and events. The write or event
    // that would pass the run's 1 MiB is the typed `RunLimit` the app passes on, not a
    // trap.
    let e = alice
        .apps()
        .call(
            &app,
            "fill",
            Some(json!({ "n": 1000, "size": 1000 })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("APP_ERROR"), "{e}");
    assert_eq!(e.details().unwrap()["code"], "RunLimit", "{e}");
    assert_eq!(e.details().unwrap()["fields"]["limit"], "bytes", "{e}");
    // One value of 900 KiB: within the run's 1 MiB, and its entry within the log's cap too,
    // since the entry carries the bytes as they are (CBOR): it commits.
    let _ok = alice
        .apps()
        .call(
            &app,
            "fillQuiet",
            Some(json!({ "n": 1, "size": 900 * 1024 })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    // The write after the run's 10,000th: the typed `RunLimit` with its number.
    let e = alice
        .apps()
        .call(
            &app,
            "fillQuiet",
            Some(json!({ "n": 10_001, "size": 1 })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("APP_ERROR"), "{e}");
    assert_eq!(
        e.details().unwrap()["fields"],
        json!({ "limit": "writes", "max": "10000", "attempted": "10001" }),
        "{e}"
    );
    let v = alice
        .apps()
        .view(
            &app,
            "len",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    // "a" and the 900 KiB value.
    assert_eq!(v.result, json!(2));
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "b", "value": "2" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
}

/// Args over 512 KiB are refused before anything runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_args_are_refused_before_running() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let first = id_parts(
        &alice
            .apps()
            .call(&app, "newId", Some(json!({})), None, None, None)
            .await
            .unwrap()
            .result,
    );
    let leader = c.app_leader(&app).unwrap();
    let applied = || {
        c.nodes[leader]
            .as_ref()
            .unwrap()
            .node
            .hosted(&app)
            .unwrap()
            .applied()
    };
    let at = applied();
    let e = alice
        .apps()
        .call(
            &app,
            "put",
            Some(json!({ "key": "big", "value": "x".repeat(600 * 1024) })),
            Some("big-1"),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("ARGS_TOO_LARGE"), "{e}");
    assert_eq!(applied(), at, "a refused call was logged");
    // Nothing ran: the next execution takes the next id_seq.
    let next = id_parts(
        &alice
            .apps()
            .call(&app, "newId", Some(json!({})), None, None, None)
            .await
            .unwrap()
            .result,
    );
    assert_eq!(
        (next.0, next.1),
        (first.0, first.1 + 1),
        "{first:?} then {next:?}"
    );
}

/// A view's args over 512 KiB are refused `413 ARGS_TOO_LARGE` before anything
/// runs, as a call's are: by `/views` (strong and stale), by
/// `/intents` and `/methods/{method}` naming a view, and by `Node::view` itself
/// (the path forwarded views and synchronous xcall views take). No node counts a
/// view run for any of them; a view within the limit still runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_view_args_are_refused_before_running() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let big = json!({ "name": "x".repeat(calimero_node::node::MAX_ARGS_BYTES) });
    let refused = |e: calimero_client::Error| {
        assert_eq!(e.code(), Some("ARGS_TOO_LARGE"), "{e}");
    };
    for consistency in [
        ViewsRequestConsistency::Strong,
        ViewsRequestConsistency::Stale,
    ] {
        refused(
            alice
                .apps()
                .view(&app, "linked", Some(big.clone()), Some(consistency), None)
                .await
                .unwrap_err(),
        );
    }
    refused(
        alice
            .apps()
            .call(&app, "linked", Some(big.clone()), None, None, None)
            .await
            .unwrap_err(),
    );
    refused(
        alice
            .apps()
            .method(&app, "linked", typed(json!({ "args": big })), None)
            .await
            .unwrap_err(),
    );
    for r in c.nodes.iter().flatten() {
        let e = r
            .node
            .view(&calimero_node::node::ViewRequest::new(
                app.clone(),
                "linked".to_owned(),
                big.clone(),
                calimero_node::types::Caller::Account {
                    account: alice_id.clone(),
                },
            ))
            .await
            .unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (413, "ARGS_TOO_LARGE"));
    }
    // Within the limit, the same view runs.
    let ok = alice
        .apps()
        .view(&app, "linked", Some(json!({ "name": "x" })), None, None)
        .await
        .unwrap();
    assert_eq!(ok.result, Value::Null);

    // One view ran in all: the one within the limit.
    let http = reqwest::Client::new();
    let mut views = 0.0;
    for r in c.nodes.iter().flatten() {
        let text = http
            .get(format!("http://{}/metrics", r.metrics_addr.unwrap()))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        views += text
            .lines()
            .filter(|l| {
                l.starts_with("calimero_app_calls_total{")
                    && l.contains(&format!("app=\"{app}\""))
                    && l.contains("kind=\"view\"")
            })
            .map(|l| l.rsplit(' ').next().unwrap().parse::<f64>().unwrap())
            .sum::<f64>();
    }
    assert_eq!(views, 1.0, "views ran with args over the limit");
}

/// Args within the limit whose writes push the entry over 1 MiB: the call is
/// logged as `Trap(HostDenied)` "entry too large", and the log moves on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_args_whose_entry_overflows_are_host_denied() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let e = alice
        .apps()
        .call(
            &app,
            "put",
            // The argument and the write it makes, each just under the 512 KiB arguments
            // cap: within every limit, but together (with the entry's own fields) over its
            // 1 MiB.
            Some(json!({ "key": "big", "value": "x".repeat(524_200) })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("TRAP"), "{e}");
    assert_eq!(e.details().unwrap()["kind"], "HostDenied", "{e}");
    assert_eq!(e.details().unwrap()["detail"], "entry too large", "{e}");
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
}

/// A client's JSON body past `MAX_JSON_BODY_BYTES` is refused `413 TOO_LARGE` before any
/// handler parses it, by a caller with no credential and for an app that does not exist: a JSON
/// tree of small values holds tens of bytes per byte sent, so parsing it before knowing the
/// caller let anyone with a sealed session make a node hold gigabytes (before, this body was
/// parsed whole and the request answered `404` only after).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_json_body_is_refused_before_it_is_parsed() {
    let c = Cluster::start(1).await;
    let anon = c.client(0);
    let zeros = vec![0_u8; calimero_node::api::MAX_JSON_BODY_BYTES / 2 + 1];
    let e = anon
        .apps()
        .call("no-such-app", "m", Some(json!(zeros)), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("TOO_LARGE"), "{e}");
    let e = anon
        .apps()
        .view("no-such-app", "m", Some(json!(zeros)), None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("TOO_LARGE"), "{e}");
    // The one cluster route a stranger may ask: a new node's, for the cluster key.
    let (status, code) = post_raw(
        &anon,
        "internal/cluster-key",
        "application/json",
        json!(zeros).to_string(),
    )
    .await;
    assert_eq!((status, code), (413, json!("TOO_LARGE")));
    // Within the cap, the same request reaches its handler.
    let e = anon
        .apps()
        .call("no-such-app", "m", Some(json!([0])), None, None, None)
        .await
        .unwrap_err();
    assert_ne!(e.code(), Some("TOO_LARGE"), "{e}");
}

/// `body` posted to `path` by `client`, as `content_type`: the status and the error code.
async fn post_raw(
    client: &Client,
    path: &str,
    content_type: &'static str,
    body: String,
) -> (u16, Value) {
    let mut req = Request::new(Method::POST, path);
    req.body = Body::Bytes {
        content_type: content_type.into(),
        bytes: body.into(),
    };
    let resp = client.transport().send(req).await.unwrap();
    let status = resp.status().as_u16();
    let answer: Value = resp.json().await.unwrap_or_default();
    (status, answer["error"].clone())
}

/// The cluster's own routes and the operator's, which take JSON bodies past
/// `MAX_JSON_BODY_BYTES`, refuse a stranger before they read the body: one that is not JSON
/// answers `403`, where a handler that parsed it first would answer `400`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stranger_is_refused_before_a_peers_or_the_operators_body_is_parsed() {
    let c = Cluster::start(1).await;
    let anon = c.client(0);
    for path in [
        "internal/usage",
        "internal/usage/today",
        "internal/storage",
        "internal/blob/delete",
        "internal/view",
        "internal/raft",
        "internal/system",
        "internal/consent/result",
        "internal/watches",
        "ops/quotas",
        "ops/recover",
    ] {
        let (status, code) = post_raw(&anon, path, "application/json", "{".into()).await;
        assert_eq!((status, code), (403, json!("FORBIDDEN")), "{path}");
    }
}

/// A client's JSON body of more than `MAX_JSON_VALUES` values is refused before it is parsed,
/// also where the route reads JSON whatever the body's content type; a call's arguments, which
/// stay unparsed until the caller is known, may hold more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_json_body_of_too_many_values_is_refused_before_it_is_parsed() {
    let c = Cluster::start(1).await;
    let anon = c.client(0);
    let zeros = json!(vec![0_u8; calimero_node::api::MAX_JSON_VALUES + 1]);
    let metadata = json!({ "metadata": zeros }).to_string();
    for (path, content_type) in [
        ("orgs/no-such-org/metadata", "application/json"),
        ("apps", "application/json"),
        ("apps", "text/plain"),
    ] {
        let (status, code) = post_raw(&anon, path, content_type, metadata.clone()).await;
        assert_eq!(
            (status, code),
            (413, json!("TOO_LARGE")),
            "{path} as {content_type}"
        );
    }
    // Punctuation inside a string is no value.
    let text = json!({ "metadata": "\\\",[{:".repeat(calimero_node::api::MAX_JSON_VALUES) });
    let (status, _) = post_raw(
        &anon,
        "orgs/no-such-org/metadata",
        "application/json",
        text.to_string(),
    )
    .await;
    assert_eq!(status, 401);
    let e = anon
        .apps()
        .call("no-such-app", "m", Some(zeros), None, None, None)
        .await
        .unwrap_err();
    assert_ne!(e.code(), Some("TOO_LARGE"), "{e}");
}
