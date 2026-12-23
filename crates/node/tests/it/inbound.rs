//! Inbound routes ([Inbound routes](https://calimero-network.github.io/core/protocol/inbound/)):
//! a release's routes reached in plain HTTP on the package's backend host, checked by the
//! node before the handler runs.
//!
//! Builds the inbound fixture `apps/fixture-inbound` from this checkout.

use std::net::SocketAddr;

use calimero_client::Client;
use calimero_identity::testing::SoftAuthenticator;
use serde_json::{json, Value};

use crate::common::egress::{activate, applied_everywhere, s};
use crate::common::{self, signed_up, typed, wire, Cluster};

const PACKAGE: &str = "com.test.inbound";
const SECRET: &str = "whsec_test_secret";

struct World {
    c: Cluster,
    alice: Client,
    alice_pk: SoftAuthenticator,
    app: String,
}

struct Got {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: Vec<u8>,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {:?}", self.body))
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

fn routes() -> Value {
    json!([
        { "route": "stripe", "handler": "stripe", "mode": "call", "methods": ["POST"],
          "headers": ["content-type"],
          "verify": { "scheme": "stripe", "secrets": "webhookSecret" } },
        { "route": "status", "handler": "status", "mode": "view", "methods": ["GET"],
          "verify": "none" },
        { "route": "open", "handler": "open", "mode": "call", "methods": ["POST", "PUT"],
          "headers": ["x-echo"], "verify": "none", "maxBodyBytes": 1024 },
    ])
}

/// A signed `.mpk` of the inbound fixture whose manifest declares `inbound`.
fn mpk(inbound: &Value) -> Vec<u8> {
    use sha2::Digest;
    let wasm = common::component("fixture-inbound");
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let mut manifest = json!({
        "version": "1.0", "package": PACKAGE, "appVersion": "1.0.0",
        "minRuntimeVersion": "0.1.0",
        "wasm": { "path": "app.wasm", "hash": hex::encode(sha2::Sha256::digest(&wasm)), "size": wasm.len() },
        "inbound": inbound,
    });
    calimero_bundle::sign_manifest_json(&mut manifest, &key).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, bytes) in [
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

async fn open() -> World {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    activate(&c).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let _ok = alice
        .packages()
        .upload(mpk(&routes()), Some(&org))
        .await
        .unwrap();
    let app = s(&alice
        .apps()
        .create(typed(json!({
            "name": "pay", "org": org, "package": PACKAGE, "version": "1.0.0",
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    let set = alice
        .apps()
        .call(
            &app,
            "setSecrets",
            Some(json!({ "secrets": [SECRET] })),
            None,
            None,
            Some(&mut alice_pk),
        )
        .await
        .unwrap();
    applied_everywhere(&c, &app, set.index).await;
    World {
        c,
        alice,
        alice_pk,
        app,
    }
}

impl World {
    fn host(&self, package: &str) -> String {
        let node = &self.c.nodes[0].as_ref().unwrap().node;
        node.backend_host(package).unwrap()
    }

    /// `method` on `path` of `package`'s backend host, through node `i`.
    async fn send_to(
        &self,
        i: usize,
        package: &str,
        method: reqwest::Method,
        path: &str,
        headers: &[(&str, String)],
        body: Vec<u8>,
    ) -> Got {
        let node = url::Url::parse(&self.c.urls[i]).unwrap();
        let port = node.port().unwrap();
        let host = self.host(package);
        let client = reqwest::Client::builder()
            .resolve(&host, SocketAddr::from(([127, 0, 0, 1], port)))
            .build()
            .unwrap();
        let mut req = client.request(method, format!("http://{host}:{port}{path}"));
        for (k, v) in headers {
            req = req.header(*k, v);
        }
        let r = req.body(body).send().await.unwrap();
        let (status, headers) = (r.status().as_u16(), r.headers().clone());
        Got {
            status,
            headers,
            body: r.bytes().await.unwrap().to_vec(),
        }
    }

    async fn send(
        &self,
        i: usize,
        method: reqwest::Method,
        route: &str,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> Got {
        let path = format!("/{}/{route}", self.app);
        self.send_to(i, PACKAGE, method, &path, headers, body.to_vec())
            .await
    }

    /// A Stripe event `id` signed at `t` under `secret`, through node `i`.
    async fn stripe(&self, i: usize, id: &str, t: u64, secret: &str) -> Got {
        let body = json!({ "id": id, "type": "checkout.session.completed" }).to_string();
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
        let tag = ring::hmac::sign(&key, format!("{t}.{body}").as_bytes());
        let sig = format!("t={t},v1={}", hex::encode(tag.as_ref()));
        self.send(
            i,
            reqwest::Method::POST,
            "stripe",
            &[
                ("stripe-signature", sig),
                ("content-type", "application/json".to_owned()),
            ],
            body.as_bytes(),
        )
        .await
    }

    async fn status(&self, i: usize) -> String {
        let got = self.send(i, reqwest::Method::GET, "status", &[], b"").await;
        assert_eq!(got.status, 200, "{:?}", String::from_utf8_lossy(&got.body));
        String::from_utf8(got.body).unwrap()
    }
}

fn now() -> u64 {
    calimero_node::types::now_secs()
}

fn refusal(got: &Got) -> (u16, String) {
    (got.status, s(&got.json()["error"]))
}

/// A call route writes once under the sender's retries, answers on every node, and refuses a
/// stale timestamp and a bad signature before the handler runs, with nothing written; a view
/// route answers on every replica; every answer is sandboxed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_signed_webhook_applies_once_and_forged_ones_never_run() {
    let w = open().await;
    let first = w.stripe(1, "evt_1", now(), SECRET).await;
    assert_eq!(
        (first.status, first.json()),
        (200, json!({ "applied": true }))
    );
    assert_eq!(
        first.header("content-security-policy"),
        Some("sandbox; default-src 'none'")
    );
    assert_eq!(first.header("x-content-type-options"), Some("nosniff"));
    assert!(first.header("set-cookie").is_none());
    // The sender retries: a second 2xx, no second write.
    let again = w.stripe(2, "evt_1", now(), SECRET).await;
    assert_eq!(
        (again.status, again.json()),
        (200, json!({ "applied": false }))
    );

    let stale = w.stripe(0, "evt_2", now() - 600, SECRET).await;
    assert_eq!(refusal(&stale), (401, "STALE_TIMESTAMP".to_owned()));
    let forged = w.stripe(0, "evt_3", now(), "whsec_forged").await;
    assert_eq!(refusal(&forged), (401, "BAD_SIGNATURE".to_owned()));
    assert_eq!(
        forged.header("content-security-policy"),
        Some("sandbox; default-src 'none'"),
        "a refusal is sandboxed too"
    );

    for i in 0..3 {
        assert_eq!(w.status(i).await, "1", "node {i}");
    }
    let log = w
        .alice
        .apps()
        .inbound_deliveries(&w.app)
        .await
        .map(wire)
        .unwrap();
    let codes: Vec<Value> = log["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["code"].clone())
        .collect();
    assert!(codes.contains(&json!("STALE_TIMESTAMP")), "{log}");
    assert!(codes.contains(&json!("BAD_SIGNATURE")), "{log}");
    for d in log["items"].as_array().unwrap() {
        let keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
        for k in &keys {
            assert!(
                ["route", "atMs", "status", "code", "bytes", "ms"].contains(k),
                "a delivery holds only what it may: {d}"
            );
        }
    }
}

/// The handler sees the listed headers only, the path after the route, the query and the raw
/// body, as `Caller::Inbound`; the body cap, the HTTP methods and a missing instance or a
/// host of another package are refused before it runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_open_route_sees_what_its_manifest_lets_through() {
    let w = open().await;
    let path = format!("/{}/open/a/b?x=1&y=2", w.app);
    let got = w
        .send_to(
            1,
            PACKAGE,
            reqwest::Method::PUT,
            &path,
            &[
                ("x-echo", "hi".to_owned()),
                ("authorization", "Bearer secret".to_owned()),
                ("cookie", "s=1".to_owned()),
            ],
            b"hello".to_vec(),
        )
        .await;
    assert_eq!(got.status, 200, "{:?}", String::from_utf8_lossy(&got.body));
    let seen = got.json();
    assert_eq!(seen["caller"], "inbound:open");
    assert_eq!(seen["method"], "PUT");
    assert_eq!(seen["path"], "/a/b");
    assert_eq!(seen["query"], "x=1&y=2");
    assert_eq!(seen["headers"], json!([["x-echo", "hi"]]));
    assert_eq!(seen["body"], "hello");
    assert_eq!(seen["verified"], Value::Null);
    assert_eq!(got.header("cache-control"), Some("max-age=5"));

    let big = w
        .send(0, reqwest::Method::POST, "open", &[], &[b'x'; 2048])
        .await;
    assert_eq!(refusal(&big), (413, "TOO_LARGE".to_owned()));
    let get = w.send(0, reqwest::Method::GET, "open", &[], b"").await;
    assert_eq!(refusal(&get), (405, "METHOD_NOT_ALLOWED".to_owned()));
    assert_eq!(get.header("allow"), Some("POST, PUT"));
    let missing = w.send(0, reqwest::Method::POST, "nope", &[], b"").await;
    assert_eq!(missing.status, 404);
    let path = "/no-such-app/open".to_owned();
    let no_app = w
        .send_to(0, PACKAGE, reqwest::Method::POST, &path, &[], Vec::new())
        .await;
    assert_eq!(no_app.status, 404);
    // Another package's host never reaches this package's instance.
    let path = format!("/{}/open", w.app);
    let other = w
        .send_to(
            0,
            "com.test.other",
            reqwest::Method::POST,
            &path,
            &[],
            Vec::new(),
        )
        .await;
    assert_ne!(
        other.status,
        200,
        "{:?}",
        String::from_utf8_lossy(&other.body)
    );
}

/// A route its managers switch off answers `404` at once, as a missing one, and again when
/// switched on; no caller but the inbound layer reaches a handler or the secret method.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_route_switched_off_is_not_found_and_handlers_are_the_layers_alone() {
    let mut w = open().await;
    let routes = w
        .alice
        .apps()
        .inbound_routes(&w.app)
        .await
        .map(wire)
        .unwrap();
    let stripe = &routes["items"].as_array().unwrap()[0];
    assert_eq!(stripe["route"], "stripe");
    assert_eq!(stripe["verify"], "stripe");
    assert_eq!(stripe["on"], true);
    assert!(
        s(&stripe["url"]).ends_with(&format!("/{}/stripe", w.app)),
        "{stripe}"
    );

    let _off = w
        .alice
        .apps()
        .inbound_switch(&w.app, "stripe", false, Some(&mut w.alice_pk))
        .await
        .unwrap();
    for i in 0..3 {
        for _ in 0..50 {
            if w.c.nodes[i]
                .as_ref()
                .unwrap()
                .node
                .sys(|s| s.apps.records[&w.app].inbound_off.contains("stripe"))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let off = w.stripe(i, "evt_9", now(), SECRET).await;
        assert_eq!(off.status, 404, "node {i}");
    }
    let _on = w
        .alice
        .apps()
        .inbound_switch(&w.app, "stripe", true, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let mut back = 0;
    for _ in 0..50 {
        back = w.stripe(0, "evt_9", now(), SECRET).await.status;
        if back == 200 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(back, 200);

    let as_alice = w
        .alice
        .apps()
        .call(&w.app, "open", Some(json!({})), None, None, None)
        .await
        .unwrap_err();
    assert!(format!("{as_alice}").contains("Forbidden"), "{as_alice}");
    let secret = w
        .alice
        .apps()
        .view(&w.app, "webhookSecret", Some(json!({})), None, None)
        .await
        .unwrap_err();
    assert!(format!("{secret}").contains("Forbidden"), "{secret}");
}
