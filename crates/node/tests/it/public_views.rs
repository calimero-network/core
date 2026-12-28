//! Public views ([Public views](https://calimero-network.github.io/core/protocol/blobs/#public-views)):
//! a view the release marks `public_view` is served to anyone, in the clear, as a JSON value or as
//! the bytes of its stream, once the release declares `bytes.egress` and the owner has it on.
//!
//! Builds the files fixture `apps/fixture-files` from this checkout.

use calimero_client::Request;
use calimero_node::proof::{OperatorProof, Statement};
use calimero_node::system::cluster_version::Feature;
use calimero_node::system::{MoveStep, SystemCmd};
use futures_util::StreamExt;
use reqwest::header::HeaderMap;
use reqwest::Method;
use serde_json::{json, Value};

use crate::common::egress::{
    applied_everywhere, big_file, file_bytes, lagging, lagging_behind, log, open, open_in,
    open_with, s, set, set_everywhere, Lag, World, BIG_LEN, BIG_PARTS, FILE_LEN, PACKAGE,
    SHORT_READ_WAIT,
};
use crate::common::{self, drain, sha256_hex, typed, wire};
use crate::harness::poll::{self, EVENTUALLY};

const CSP: &str = "sandbox; default-src 'none'";
const RATE_BURST: usize = 7_000; // past the node's 6,000 reads a minute
const NODE_RATE: usize = 6_000; // reads a minute one node serves across every app
const RESERVED: [&str; 2] = ["__secrets", "__run"]; // views the node answers from its own data
const APP_RATE: usize = 600; // reads a minute one app takes from one node

struct Got {
    status: u16,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Got {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {:?}", self.body))
    }
}

fn url(w: &World, node: usize, app: &str, method: &str, query: &[(&str, String)]) -> reqwest::Url {
    let base = format!("{}apps/{app}/public/{method}", w.c.urls[node]);
    reqwest::Url::parse_with_params(&base, query).unwrap()
}

fn args(value: &Value) -> Vec<(&'static str, String)> {
    vec![("args", value.to_string())]
}

async fn send(client: &reqwest::Client, method: Method, url: reqwest::Url) -> Got {
    let r = client.request(method, url).send().await.unwrap();
    let (status, headers) = (r.status().as_u16(), r.headers().clone());
    Got {
        status,
        headers,
        body: r.bytes().await.unwrap().to_vec(),
    }
}

/// A plain `GET` with no credentials.
async fn get(w: &World, node: usize, method: &str, query: &[(&str, String)]) -> Got {
    let u = url(w, node, &w.app, method, query);
    send(&reqwest::Client::new(), Method::GET, u).await
}

/// The headers every answer of the route carries, an error too.
fn guarded(got: &Got, cache: &str) {
    assert_eq!(got.header("access-control-allow-origin"), Some("*"));
    assert_eq!(got.header("content-security-policy"), Some(CSP));
    assert_eq!(got.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(got.header("cache-control"), Some(cache));
    assert!(!got.headers.contains_key("access-control-allow-credentials"));
    assert!(!got.headers.contains_key("set-cookie"));
}

/// `got` is the `404` of `want` to the byte: status, body and every header but the date.
fn identical(got: &Got, want: &Got, what: &str) {
    let all = |g: &Got| {
        let mut h: Vec<_> = (g.headers.iter())
            .filter(|(n, _)| *n != "date")
            .map(|(n, v)| (n.to_string(), v.to_str().unwrap().to_owned()))
            .collect();
        h.sort();
        h
    };
    assert_eq!(
        (got.status, &got.body, all(got)),
        (404, &want.body, all(want)),
        "{what}"
    );
}

async fn missing_app(w: &World) -> Got {
    let u = url(w, 0, "no-such-app", "publicEcho", &[]);
    send(&reqwest::Client::new(), Method::GET, u).await
}

fn whole(w: &World) -> Vec<(&'static str, String)> {
    args(&json!({ "parts": [{ "id": w.file }] }))
}

/// A second app of the world's package, its switch at the default (off).
async fn another_app(w: &World) -> String {
    s(&w.alice
        .apps()
        .create(typed(json!({
            "name": "files2", "org": w.org, "package": PACKAGE, "version": "1.0.0",
            "grants": [{ "kind": "anyone" }]
        })))
        .await
        .map(wire)
        .unwrap()["appId"])
}

/// A value and a stream reach a plain HTTP client with no credentials on every node, with the
/// route's headers and a stream's stored content type; a stream, or a value that opens a file, is
/// logged as `public`, any other value is not; `HEAD` sends no body and is not logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_public_views_value_and_stream_are_served_in_the_clear() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    for node in 0..3 {
        let echo = get(
            &w,
            node,
            "publicEcho",
            &args(&json!({ "text": "h\u{e9}llo" })),
        )
        .await;
        assert_eq!((echo.status, echo.json()), (200, json!("h\u{e9}llo")));
        assert_eq!(echo.header("content-type"), Some("application/json"));
        guarded(&echo, "public, max-age=60");

        let stream = get(&w, node, "publicParts", &whole(&w)).await;
        assert_eq!((stream.status, &stream.body), (200, &file_bytes()));
        assert_eq!(
            stream.header("content-type"),
            Some("application/octet-stream")
        );
        assert_eq!(
            stream.header("content-length"),
            Some(FILE_LEN.to_string().as_str())
        );
        guarded(&stream, "public, max-age=60");
    }
    let read = get(&w, 0, "publicRead", &args(&json!({ "id": w.file }))).await;
    let want = json!({ "size": FILE_LEN.to_string(), "sha256": sha256_hex(&file_bytes()) });
    assert_eq!(
        (read.status, read.json()),
        (200, want),
        "bytes.open in a public view"
    );

    let u = url(&w, 1, &w.app, "publicParts", &whole(&w));
    let head = send(&reqwest::Client::new(), Method::HEAD, u).await;
    assert_eq!((head.status, head.body.len()), (200, 0));
    assert_eq!(
        head.header("content-length"),
        Some(FILE_LEN.to_string().as_str())
    );
    guarded(&head, "public, max-age=60");
    let u = url(&w, 1, &w.app, "publicEcho", &args(&json!({ "text": "x" })));
    let head = send(&reqwest::Client::new(), Method::HEAD, u).await;
    assert_eq!((head.status, head.body.len()), (200, 0));

    // Range is not supported: the whole answer comes back.
    let u = url(&w, 0, &w.app, "publicParts", &whole(&w));
    let ranged = reqwest::Client::new()
        .get(u)
        .header("range", "bytes=0-9")
        .send()
        .await
        .unwrap();
    assert_eq!(ranged.status().as_u16(), 200);
    assert_eq!(ranged.bytes().await.unwrap().to_vec(), file_bytes());

    // The object's own content type, however active: the sandbox and `nosniff` hold regardless.
    for (kind, len) in [("image/png", 3_000_u64), ("text/html", 2_000)] {
        let put = w
            .alice
            .apps()
            .call(
                &w.app,
                "putTyped",
                Some(json!({ "contentType": kind, "len": len.to_string(), "seed": "7" })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let (id, sha) = (s(&put.result["id"]), s(&put.result["sha256"]));
        applied_everywhere(&w.c, &w.app, put.index).await;
        let typed = get(
            &w,
            2,
            "publicParts",
            &args(&json!({ "parts": [{ "id": id }] })),
        )
        .await;
        assert_eq!(typed.status, 200, "{kind}");
        assert_eq!(typed.header("content-type"), Some(kind));
        assert_eq!(sha256_hex(&typed.body), sha);
        guarded(&typed, "public, max-age=60");
    }

    let rows = log(&w).await;
    // The file's four streams and the `publicRead` that opened it fold into one row.
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.iter().all(|r| r.by == "public"), "{rows:?}");
    assert_eq!(
        (rows[0].refs.clone(), rows[0].bytes, rows[0].count),
        (vec![w.file.clone()], 5 * FILE_LEN as u64, 5)
    );

    let card = w
        .alice
        .packages()
        .capabilities(PACKAGE, "1.0.0", None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        card["publicViews"],
        json!(["publicEcho", "publicParts", "publicRead", "publicSpin"]),
        "the consent page lists the public views"
    );
}

/// Only a view marked `public_view` answers; whatever else is named gets the same `404`, and
/// the route takes no method but `GET` and `HEAD`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_a_marked_view_answers_and_every_refusal_says_the_same() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let id = json!({ "id": w.file });
    let stream = json!({ "parts": [{ "id": w.file }] });
    let marked = get(&w, 0, "publicEcho", &args(&json!({ "text": "ok" }))).await;
    assert_eq!(marked.status, 200);
    let mut bodies = Vec::new();
    for (what, method, a) in [
        ("a view that is not marked", "streamParts", stream),
        ("another unmarked view", "readFile", id.clone()),
        ("a call", "putFile", json!({ "len": "1", "seed": "1" })),
        ("a call marked public", "publicBody", json!({})),
        ("a view marked public", "linkOnly", json!({})),
        ("an unknown method", "nope", json!({})),
        ("a reserved method", "__upgrade", json!({})),
    ] {
        let got = get(&w, 0, method, &args(&a)).await;
        assert_eq!(got.status, 404, "{what}");
        guarded(&got, "no-store");
        bodies.push(got.body);
    }
    let u = url(&w, 0, "no-such-app", "publicEcho", &[]);
    let missing = send(&reqwest::Client::new(), Method::GET, u).await;
    assert_eq!(missing.status, 404, "an unknown app");
    bodies.push(missing.body);
    assert!(
        bodies.windows(2).all(|p| p[0] == p[1]),
        "a refusal does not say which of them it is: {bodies:?}"
    );
    assert!(log(&w).await.is_empty(), "nothing was streamed");

    for method in [Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
        let u = url(&w, 0, &w.app, "publicEcho", &args(&json!({ "text": "x" })));
        let got = send(&reqwest::Client::new(), method.clone(), u).await;
        assert_eq!(got.status, 405, "{method}");
        assert_eq!(got.header("allow"), Some("GET, HEAD"));
        guarded(&got, "no-store");
    }
}

/// A declaration with the switch off is the same `404` as an unknown method;
/// turning the switch on opens it and off closes it, on every node once it applied the entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_switched_off_egress_answers_not_found() {
    let mut w = open(true).await;
    let unknown = get(&w, 0, "nope", &[]).await;
    let echo = args(&json!({ "text": "x" }));
    guarded(&get(&w, 0, "publicEcho", &echo).await, "no-store");
    for node in 0..3 {
        let got = get(&w, node, "publicEcho", &echo).await;
        assert_eq!(
            (got.status, &got.body),
            (404, &unknown.body),
            "declared, off"
        );
        let got = get(&w, node, "publicParts", &whole(&w)).await;
        assert_eq!(got.status, 404, "a stream, declared, off");
    }
    set_everywhere(&mut w, true).await;
    for node in 0..3 {
        assert_eq!(get(&w, node, "publicEcho", &echo).await.status, 200, "on");
    }
    set_everywhere(&mut w, false).await;
    for node in 0..3 {
        let got = get(&w, node, "publicEcho", &echo).await;
        assert_eq!((got.status, &got.body), (404, &unknown.body), "off again");
        assert_eq!(get(&w, node, "publicParts", &whole(&w)).await.status, 404);
    }
    assert!(log(&w).await.is_empty(), "refused streams are not logged");
}

/// Turning egress off cuts a public stream in progress and the next request is `404`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn turning_egress_off_cuts_a_public_stream_in_progress() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let parts = vec![json!({ "id": file }); BIG_PARTS];
    let u = url(
        &w,
        0,
        &w.app,
        "publicParts",
        &args(&json!({ "parts": parts })),
    );
    let mut resp = reqwest::Client::new().get(u).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let first = resp.chunk().await.unwrap().unwrap();
    set(&mut w, false).await;
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let (rest, ended_whole) = drain(resp).await;
    assert!(!ended_whole, "the stream ended whole");
    assert!(
        first.len() + rest < BIG_PARTS * BIG_LEN,
        "{}",
        first.len() + rest
    );
    let again = get(&w, 0, "publicParts", &whole(&w)).await;
    assert_eq!(again.status, 404, "the next request");
    let rows = log(&w).await;
    assert!(rows.iter().all(|r| r.by == "public"), "{rows:?}");
    assert_eq!(rows.len(), 1, "the cut stream was logged once: {rows:?}");
}

/// The answer is never a guess: with no majority to say whether egress is on, `503`; for an app
/// whose switch is off, this node says so itself and the answer stays the plain `404`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn without_a_majority_to_read_the_switch_the_answer_is_unavailable() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    let off = another_app(&w).await;
    let missing = missing_app(&w).await;
    set(&mut w, true).await;
    let echo = args(&json!({ "text": "x" }));
    assert_eq!(get(&w, 0, "publicEcho", &echo).await.status, 200);
    w.c.stop(1).await;
    w.c.stop(2).await;
    // The leader's read lease runs out within seconds; from then on it cannot say.
    let mut got = get(&w, 0, "publicEcho", &echo).await;
    for _ in 0..80 {
        if got.status != 200 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        got = get(&w, 0, "publicEcho", &echo).await;
    }
    assert_eq!(got.status, 503, "{:?}", String::from_utf8_lossy(&got.body));
    guarded(&got, "no-store");
    let u = url(&w, 0, &off, "publicEcho", &echo);
    let switched_off = send(&reqwest::Client::new(), Method::GET, u).await;
    identical(&switched_off, &missing, "switch off, no leader");
    let unmarked = get(&w, 0, "readFile", &echo).await;
    assert_eq!(
        unmarked.status, 404,
        "an unmarked method says nothing of the leader"
    );
    guarded(&unmarked, "no-store");
}

/// Arguments are capped, JSON and nothing else; `minIndex` waits for an entry and a node behind
/// it answers `503`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_query_is_bounded_json_and_min_index_is_honoured() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let bad = |got: &Got| {
        assert_eq!(got.status, 400, "{:?}", String::from_utf8_lossy(&got.body));
        assert_eq!(got.json()["error"], "BAD_QUERY");
        guarded(got, "no-store");
    };
    let long = json!({ "text": "a".repeat(20 << 10) });
    bad(&get(&w, 0, "publicEcho", &args(&long)).await);
    bad(&get(&w, 0, "publicEcho", &[("args", "not json".to_owned())]).await);
    bad(&get(&w, 0, "publicEcho", &[("other", "1".to_owned())]).await);
    let twice = [("args", "1".to_owned()), ("args", "2".to_owned())];
    bad(&get(&w, 0, "publicEcho", &twice).await);
    bad(&get(&w, 0, "publicEcho", &[("minIndex", "x".to_owned())]).await);

    let echo = json!({ "text": "x" });
    let now = w
        .alice
        .apps()
        .view(&w.app, "publicEcho", Some(echo.clone()), None, None)
        .await
        .unwrap()
        .index;
    let mut q = args(&echo);
    q.push(("minIndex", now.to_string()));
    assert_eq!(
        get(&w, 0, "publicEcho", &q).await.status,
        200,
        "an entry it has"
    );
    q[1] = ("minIndex", (now + 1_000).to_string());
    let got = get(&w, 0, "publicEcho", &q).await;
    assert_eq!(got.status, 503, "an entry it has not");
    assert_eq!(got.json()["error"], "NOT_CAUGHT_UP");
}

/// Past the app's reads a minute on one node the answer is `429`; past the node's, any app on it
/// is, while another node still answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn reads_past_the_per_app_and_per_node_caps_are_refused() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let second = another_app(&w).await;
    let _logged = w
        .alice
        .apps()
        .bytes_egress_set(&second, true, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let echo = args(&json!({ "text": "x" }));
    let started = std::time::Instant::now();
    let burst = futures_util::stream::iter(0..RATE_BURST)
        .map(|_| {
            send(
                &client,
                Method::GET,
                url(&w, 0, &w.app, "publicEcho", &echo),
            )
        })
        .buffer_unordered(64)
        .collect::<Vec<_>>()
        .await;
    let took = started.elapsed().as_secs_f64();
    let ok = burst.iter().filter(|g| g.status == 200).count();
    let refused: Vec<_> = burst.iter().filter(|g| g.status == 429).collect();
    assert!(
        ok > 0 && ok as f64 <= APP_RATE as f64 + 10.0 * took + 2.0,
        "{ok} ok in {took}s"
    );
    assert_eq!(ok + refused.len(), RATE_BURST);
    assert_eq!(refused[0].json()["error"], "TOO_MANY_READS");
    guarded(refused[0], "no-store");

    // The node's allowance refills as the burst runs: send until more went than it ever held.
    let mut sent = RATE_BURST;
    while (sent as f64) < NODE_RATE as f64 * (1.0 + started.elapsed().as_secs_f64() / 60.0) + 200.0
    {
        sent += self::burst(&w, 0, 500).await.len();
    }
    let others = futures_util::stream::iter(0..64)
        .map(|_| {
            send(
                &client,
                Method::GET,
                url(&w, 0, &second, "publicEcho", &echo),
            )
        })
        .buffer_unordered(64)
        .collect::<Vec<_>>()
        .await;
    let other = (others.iter().find(|g| g.status == 429))
        .expect("another app of a node that took its cap is refused");
    assert_eq!(other.json()["error"], "TOO_MANY_READS");
    let elsewhere = get(&w, 1, "publicEcho", &echo).await;
    assert_eq!(elsewhere.status, 200, "the cap is the node's own");
}

/// The routes of public files are gone: a file is not readable in the clear and nobody approves
/// one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_public_file_routes_are_gone() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let file = format!("apps/{}/files/{}/public", w.app, w.file);
    for method in [Method::GET, Method::POST, Method::DELETE] {
        let req = Request::new(method.clone(), file.clone());
        let got = w.alice.transport().send(req).await.unwrap();
        assert_eq!(got.status().as_u16(), 404, "{method}");
    }
    let list = Request::new(Method::GET, format!("apps/{}/files/public", w.app));
    let got = w.alice.transport().send(list).await.unwrap();
    assert!(!got.status().is_success(), "{}", got.status());
    let plain = send(
        &reqwest::Client::new(),
        Method::GET,
        format!("{}{file}", w.c.urls[0]).parse().unwrap(),
    )
    .await;
    assert!(!(200..300).contains(&plain.status), "{}", plain.status);
}

/// A public view is served only under `bytes.egress`, a value as much as a stream, so a release
/// marking one without declaring it is refused at upload; one marking none, or declaring it, is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_with_a_public_view_must_declare_egress() {
    let w = open(true).await;
    let wasm = common::component("fixture-files");
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let marked_only = |keep: &str| {
        let mut abi = calimero_app_build::abi_of(&wasm).unwrap().unwrap();
        for (name, m) in abi["methods"].as_object_mut().unwrap() {
            m["publicView"] = json!(name == keep);
        }
        calimero_app_build::with_abi(&wasm, &abi).unwrap()
    };
    let upload = |mpk: Vec<u8>| w.alice.packages().upload(mpk, Some(&w.org));
    let undeclared =
        |wasm: &[u8], v: &str| common::mpk_parts(PACKAGE, v, Some(wasm), None, "0.1.0", &key);
    for (what, wasm) in [
        ("a stream and values", wasm.clone()),
        ("a value", marked_only("publicEcho")),
    ] {
        let e = upload(undeclared(&wasm, "3.0.0")).await;
        assert!(
            matches!(&e, Err(calimero_client::Error::Api { status: 400, code, .. }) if code == "PUBLIC_VIEW_NEEDS_EGRESS"),
            "{what}: {e:?}"
        );
    }
    let none = marked_only("");
    assert!(
        upload(undeclared(&none, "3.0.0")).await.is_ok(),
        "no public view"
    );
    let declared = common::mpk_with_bytes_egress(PACKAGE, "3.1.0", &wasm, &key);
    assert!(upload(declared).await.is_ok(), "declared");
}

/// A release that declares a node-reserved name, public view or not, is refused at upload, so
/// no route can serve the node's own data (`__secrets`, run records) from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_declaring_a_reserved_name_is_refused_at_upload() {
    let w = open(true).await;
    let wasm = common::component("fixture-files");
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    for name in RESERVED {
        for method in [
            json!({ "kind": "view", "publicView": true }),
            json!({ "kind": "view" }),
        ] {
            let mut abi = calimero_app_build::abi_of(&wasm).unwrap().unwrap();
            abi["methods"][name] = method;
            let wasm = calimero_app_build::with_abi(&wasm, &abi).unwrap();
            let mpk = common::mpk_with_bytes_egress(PACKAGE, "2.0.0", &wasm, &key);
            let e = w.alice.packages().upload(mpk, Some(&w.org)).await;
            assert!(
                matches!(&e, Err(calimero_client::Error::Api { status: 400, code, .. }) if code == "BAD_BUNDLE"),
                "{name}: {e:?}"
            );
        }
    }
}

/// `HEAD` of a stream answers the headers of a `GET` from the plan alone: it is not logged, so
/// anonymous clients cannot turn the log over with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_head_of_a_stream_writes_no_egress_row_and_a_get_writes_one() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let client = reqwest::Client::new();
    for _ in 0..5 {
        let u = url(&w, 0, &w.app, "publicParts", &whole(&w));
        let head = send(&client, Method::HEAD, u).await;
        assert_eq!((head.status, head.body.len()), (200, 0));
        assert_eq!(
            head.header("content-length"),
            Some(FILE_LEN.to_string().as_str())
        );
        guarded(&head, "public, max-age=60");
    }
    assert!(log(&w).await.is_empty(), "five HEADs");
    assert_eq!(get(&w, 0, "publicParts", &whole(&w)).await.status, 200);
    assert_eq!(log(&w).await.len(), 1, "a GET");
    let missing = args(&json!({ "parts": [{ "id": "00".repeat(32) }] }));
    let want = get(&w, 0, "publicParts", &missing).await.status;
    let u = url(&w, 0, &w.app, "publicParts", &missing);
    assert_eq!(
        send(&client, Method::HEAD, u).await.status,
        want,
        "a file the app does not hold is refused as a GET refuses it"
    );
    assert!(want >= 400, "{want}");
}

/// Short of an app that declares egress, a marked method and the switch on, every request gets
/// the same `404`, whatever its `args`; past those a bad `args` is `400`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn nothing_before_the_mark_tells_an_installed_app_from_a_missing_one() {
    let bad = [("args", "not json".to_owned())];
    let same = identical;
    let client = reqwest::Client::new();
    let mut w = open(true).await;
    let missing = send(
        &client,
        Method::GET,
        url(&w, 0, "no-such-app", "publicEcho", &bad),
    )
    .await;
    assert_eq!(missing.status, 404);
    for (what, method) in [
        ("unmarked", "readFile"),
        ("unknown", "nope"),
        ("reserved", "__secrets"),
    ] {
        same(&get(&w, 0, method, &bad).await, &missing, what);
    }
    same(
        &get(&w, 0, "publicEcho", &bad).await,
        &missing,
        "marked, switch off",
    );
    for (what, path) in [
        ("escaped method", format!("{}/public/public%45cho", w.app)),
        ("escaped app", format!("%{}/public/publicEcho", w.app)),
    ] {
        let u = format!("{}apps/{path}", w.c.urls[0]).parse().unwrap();
        same(&send(&client, Method::GET, u).await, &missing, what);
    }
    set(&mut w, true).await;
    same(
        &get(&w, 0, "readFile", &bad).await,
        &missing,
        "unmarked, switch on",
    );
    same(
        &get(&w, 0, "__secrets", &bad).await,
        &missing,
        "reserved, switch on",
    );
    assert_eq!(
        get(&w, 0, "publicEcho", &bad).await.status,
        400,
        "marked, on"
    );
}

/// With the owner's switch off, however many reads are asked, every one is the `404` of a missing
/// app and none takes a read token: a `429` would tell an installed app that declares egress.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_switched_off_app_never_answers_too_many_reads() {
    let mut w = open(true).await;
    let missing = missing_app(&w).await;
    let echo = args(&json!({ "text": "x" }));
    let client = reqwest::Client::new();
    let off = futures_util::stream::iter(0..APP_RATE + 50)
        .map(|_| {
            send(
                &client,
                Method::GET,
                url(&w, 0, &w.app, "publicEcho", &echo),
            )
        })
        .buffer_unordered(32)
        .collect::<Vec<_>>()
        .await;
    for got in &off {
        identical(got, &missing, "declared, marked, switch off");
    }
    set(&mut w, true).await;
    for _ in 0..APP_RATE - 20 {
        assert_eq!(get(&w, 0, "publicEcho", &echo).await.status, 200);
    }
}

/// The node of `w`'s cluster that holds no replica of the world's app.
fn without_replica(w: &World) -> usize {
    (0..3)
        .find(|i| {
            w.c.nodes[*i]
                .as_ref()
                .unwrap()
                .node
                .hosted(&w.app)
                .is_none()
        })
        .expect("a node without a replica")
}

/// `n` public reads of the world's app at `node`, in parallel.
async fn burst(w: &World, node: usize, n: usize) -> Vec<Got> {
    let client = reqwest::Client::new();
    let echo = args(&json!({ "text": "x" }));
    futures_util::stream::iter(0..n)
        .map(|_| {
            send(
                &client,
                Method::GET,
                url(w, node, &w.app, "publicEcho", &echo),
            )
        })
        .buffer_unordered(32)
        .collect::<Vec<_>>()
        .await
}

/// A node with no replica of the app cannot read the switch itself, yet with it off the answer
/// is the `404` of a missing app past any number of reads and with every replica unreachable.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_a_replica_answers_a_switched_off_app_with_the_plain_404() {
    let mut w = open_with(true, |cfg| {
        cfg.replicas = 2;
        cfg.read_wait = SHORT_READ_WAIT;
    })
    .await;
    let gateway = without_replica(&w);
    let missing = missing_app(&w).await;
    for got in &burst(&w, gateway, APP_RATE + 50).await {
        identical(got, &missing, "no replica here, switch off");
    }
    for i in (0..3).filter(|i| *i != gateway) {
        w.c.stop(i).await;
    }
    let got = burst(&w, gateway, 1).await.remove(0);
    identical(&got, &missing, "no replica here, switch off, replicas down");
}

/// With the switch on, a node with no replica serves the view and answers `429` past the app's
/// reads a minute.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_a_replica_serves_an_open_app_and_caps_its_reads() {
    let mut w = open_with(true, |cfg| cfg.replicas = 2).await;
    set(&mut w, true).await;
    let gateway = without_replica(&w);
    let started = std::time::Instant::now();
    let got = burst(&w, gateway, APP_RATE + 50).await;
    let took = started.elapsed().as_secs_f64();
    let ok = got.iter().filter(|g| g.status == 200).count();
    let refused = got.iter().filter(|g| g.status == 429).count();
    assert!(
        ok > 0 && ok as f64 <= APP_RATE as f64 + 10.0 * took + 2.0,
        "{ok} ok in {took}s"
    );
    assert_eq!(ok + refused, APP_RATE + 50);
}

/// Requests that fail the checks cost no read token, however many are sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn refused_requests_cost_no_read_token() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let echo = args(&json!({ "text": "x" }));
    let client = reqwest::Client::new();
    let missing = format!("{}x", w.app);
    let refused = futures_util::stream::iter(0..RATE_BURST)
        .map(|n| {
            let u = match n % 3 {
                0 => url(&w, 0, &w.app, "readFile", &[]),
                1 => url(&w, 0, &missing, "publicEcho", &echo),
                _ => url(&w, 0, &w.app, RESERVED[0], &[]),
            };
            send(&client, Method::GET, u)
        })
        .buffer_unordered(32)
        .collect::<Vec<_>>()
        .await;
    assert!(refused.iter().all(|g| g.status == 404));
    let reads = futures_util::stream::iter(0..APP_RATE - 20)
        .map(|_| {
            send(
                &client,
                Method::GET,
                url(&w, 0, &w.app, "publicEcho", &echo),
            )
        })
        .buffer_unordered(32)
        .collect::<Vec<_>>()
        .await;
    assert!(
        reads.iter().all(|g| g.status == 200),
        "the app's and the node's reads are intact"
    );
}

/// A public view is bounded as any view is: a looping one is stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_looping_public_view_is_stopped() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let got = get(&w, 0, "publicSpin", &[]).await;
    assert_eq!(
        (got.status, got.json()["error"].clone()),
        (422, json!("TRAP"))
    );
    assert_eq!(
        get(&w, 0, "publicEcho", &args(&json!({ "text": "x" })))
            .await
            .status,
        200
    );
}

fn node_at(w: &World, i: usize) -> std::sync::Arc<calimero_node::Node> {
    std::sync::Arc::clone(&w.c.nodes[i].as_ref().unwrap().node)
}

/// Makes node `i` read `orgs` as a node that holds no copy of them.
fn without(w: &World, i: usize, orgs: &[&String]) {
    for org in orgs {
        node_at(w, i).read_org_remotely(org, true);
    }
}

/// Hands the lead of the app's group to node `i`.
async fn lead_app(w: &World, i: usize) {
    let id = node_at(w, i).config.node_id;
    let now = w.c.app_leader(&w.app).unwrap();
    if now != i {
        let group = node_at(w, now).hosted(&w.app).unwrap();
        group.hand_lead_to(id).await.unwrap();
    }
    poll::until(EVENTUALLY, "it leads the app", || {
        w.c.app_leader(&w.app) == Some(i)
    })
    .await;
}

/// `503` as no replica could judge the switch: the view itself did not run.
fn not_judged(got: &Got) {
    let error: Value = serde_json::from_slice(&got.body).unwrap();
    assert_eq!((got.status, &error["error"]), (503, &json!("UNAVAILABLE")));
}

async fn move_to(w: &mut World, org: &str) {
    let _moved = w
        .alice
        .apps()
        .app_move(&w.app, org, Some(false), Some(&mut w.alice_pk))
        .await
        .unwrap();
}

/// What node `behind` answers, asked while it takes nothing of `group`: it says nothing until it does.
async fn once_caught_up(w: &World, behind: usize, group: u64) -> Got {
    let echo = args(&json!({ "text": "x" }));
    let mut got = std::pin::pin!(get(w, behind, "publicEcho", &echo));
    // Long enough for an answer that waits for nothing.
    let early = tokio::time::timeout(SHORT_READ_WAIT, &mut got).await;
    calimero_node::testing::hold_raft(&w.c.urls[behind], group, false);
    assert!(early.is_err(), "answered {}", early.unwrap().status);
    got.await
}

/// A node whose copy of the app's organization does not have the app yet serves its public view
/// once the copy has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_public_view_waits_for_the_organizations_copy_to_have_the_app() {
    let mut w = open_with(true, |c| c.read_wait = EVENTUALLY).await;
    let behind = (1..3).find(|i| !node_at(&w, *i).leads_org(&w.org)).unwrap();
    let at = node_at(&w, behind);
    let group = at.sys(|s| s.tenant_groups[&w.org]);
    calimero_node::testing::hold_raft(&w.c.urls[behind], group, true);
    w.app = another_app(&w).await;
    set(&mut w, true).await;
    poll::until(EVENTUALLY, "root's record names the app", || {
        at.sys(|s| s.apps.records.contains_key(&w.app))
    })
    .await;
    assert_eq!(at.tenant_app_org(&w.org, &w.app), None);
    let got = once_caught_up(&w, behind, group).await;
    assert_eq!((got.status, got.json()), (200, json!("x")));
}

/// The switch counts under the epoch the organization's own group has for the app, which a move
/// ends.
async fn a_public_view_is_judged_on_the_epoch_of_the_organizations_group_in(lag: Lag) {
    let mut w = open_with(true, |c| {
        lag.configure(c);
        c.read_wait = EVENTUALLY;
    })
    .await;
    set_everywhere(&mut w, true).await;
    let target = w.alice.orgs().create("Target", None, None).await.unwrap();
    let behind = (1..3).find(|i| !node_at(&w, *i).leads_org(&w.org)).unwrap();
    let group = node_at(&w, behind).sys(|s| s.tenant_groups[&w.org]);
    calimero_node::testing::hold_raft(&w.c.urls[behind], group, true);
    let moving = lagging(&mut w, &target.org_id, lag).await;
    let got = once_caught_up(&w, behind, group).await;
    moving.ends().await;
    assert!(lag.unserved(got.status), "{}", got.status);
    guarded(&got, "no-store");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_public_view_is_judged_on_the_epoch_of_the_organizations_group() {
    a_public_view_is_judged_on_the_epoch_of_the_organizations_group_in(Lag::Landed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_public_view_is_judged_on_the_epoch_of_the_organizations_group_while_it_moves() {
    a_public_view_is_judged_on_the_epoch_of_the_organizations_group_in(Lag::LetGo).await;
}

/// A node that holds no copy of the organization goes by the app's leader, which judges the epoch
/// on the organization's group, whatever root's record says.
async fn a_node_without_the_organization_serves_a_public_view_as_the_apps_leader_judges_it_in(
    lag: Lag,
) {
    let mut w = open_in(
        common::Cluster::start_with(5, |cfg| lag.configure(cfg)).await,
        true,
    )
    .await;
    set_everywhere(&mut w, true).await;
    let outside = |i: &usize| {
        let at = node_at(&w, *i);
        at.reads_org_remotely_for_test(&w.org) && at.hosted(&w.app).is_none()
    };
    poll::until(EVENTUALLY, "a node holds neither", || {
        (0..5).any(|i| outside(&i))
    })
    .await;
    let asked = (0..5).find(outside).unwrap();
    let target = w.alice.orgs().create("Target", None, None).await.unwrap();
    let echo = args(&json!({ "text": "x" }));
    assert_eq!(get(&w, asked, "publicEcho", &echo).await.status, 200);
    let moving = lagging(&mut w, &target.org_id, lag).await;
    let got = get(&w, asked, "publicEcho", &echo).await;
    let mirrored = node_at(&w, asked).sys(|s| s.apps.records[&w.app].org.clone());
    moving.ends().await;
    assert_eq!(mirrored, w.org, "root's record is still the former one");
    assert!(lag.unserved(got.status), "{}", got.status);
    guarded(&got, "no-store");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_the_organization_serves_a_public_view_as_the_apps_leader_judges_it() {
    a_node_without_the_organization_serves_a_public_view_as_the_apps_leader_judges_it_in(
        Lag::Landed,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_the_organization_serves_a_public_view_as_the_apps_leader_judges_it_while_it_moves(
) {
    a_node_without_the_organization_serves_a_public_view_as_the_apps_leader_judges_it_in(
        Lag::LetGo,
    )
    .await;
}

/// A node root no longer names a replica may lead the app's group a moment longer: with no copy
/// of the organization it does not judge the switch on root's record.
async fn an_app_leader_without_the_organization_does_not_judge_the_switch_in(lag: Lag) {
    let mut w = open_with(true, |cfg| lag.configure(cfg)).await;
    set_everywhere(&mut w, true).await;
    let target = w.alice.orgs().create("Target", None, None).await.unwrap();
    let leader = w.c.app_leader(&w.app).unwrap();
    let at = node_at(&w, leader);
    calimero_node::testing::keep_app_groups(&at.config.data_dir, true);
    let id = at.config.node_id;
    let others: Vec<u64> = (1..=3).filter(|other| *other != id).collect();
    let args_signed = json!({ "replicas": others });
    let statement = Statement::new(&w.app, "__set_replicas", &args_signed);
    let signature = hex::encode(common::operator_sign(
        &statement.operator_message(&at.config.cluster),
    ));
    let signed = OperatorProof {
        statement,
        signature,
    };
    let begins = at.sys(|s| MoveStep::Begin {
        org: w.org.clone(),
        epoch: s.apps.records[&w.app].replicas_epoch,
    });
    let steps = at.sys(|s| s.cluster_brings(Feature::ReplicaMoveSteps));
    for (step, replicas) in [(begins, vec![1, 2, 3]), (MoveStep::Finish, others)] {
        let leaves = SystemCmd::SetReplicas {
            app_id: w.app.clone(),
            replicas,
            step: steps.then_some(step),
            proof: json!(signed),
        };
        let _ok = at.sys_write(&leaves).await.unwrap();
    }
    poll::until(EVENTUALLY, "root names it a replica no longer", || {
        at.sys(|s| !s.apps.records[&w.app].replicas.contains(&id))
    })
    .await;
    without(&w, leader, &[&w.org, &target.org_id]);
    let echo = args(&json!({ "text": "x" }));
    let moving = lagging(&mut w, &target.org_id, lag).await;
    assert!(at.hosted(&w.app).unwrap().status().is_leader);
    let got = get(&w, leader, "publicEcho", &echo).await;
    let switch = at.egress_open_for_test(&w.app).await;
    moving.ends().await;
    calimero_node::testing::keep_app_groups(&at.config.data_dir, false);
    assert_eq!(switch.unwrap_err().status, 503, "nobody could be asked");
    // It is no replica any more: a switch nobody confirmed to it is off.
    assert!(lag.unserved(got.status), "{}", got.status);
    guarded(&got, "no-store");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_leader_without_the_organization_does_not_judge_the_switch() {
    an_app_leader_without_the_organization_does_not_judge_the_switch_in(Lag::Landed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_leader_without_the_organization_does_not_judge_the_switch_while_it_moves() {
    an_app_leader_without_the_organization_does_not_judge_the_switch_in(Lag::LetGo).await;
}

/// The app's leader that finds the app in another organization than the one it waited for does
/// not say the switch is on.
async fn an_app_that_moved_while_its_leader_caught_up_is_not_said_to_be_on_in(lag: Lag) {
    let mut w = open_with(true, |c| {
        lag.configure(c);
        c.read_wait = EVENTUALLY;
    })
    .await;
    let second = w.alice.orgs().create("Second", None, None).await.unwrap();
    let third = w.alice.orgs().create("Third", None, None).await.unwrap();
    let (second, third) = (second.org_id, third.org_id);
    // It leads the app and none of the groups the moves write, which wait for root where they lead.
    let leader = 1;
    let at = node_at(&w, leader);
    let first = node_at(&w, 0).config.node_id;
    let mut orgs = Vec::new();
    for org in [&w.org, &second, &third] {
        let has = || {
            at.tenant_replica(org)
                .is_some_and(|g| g.status().leader.is_some())
        };
        poll::until(EVENTUALLY, "it has a copy", has).await;
        orgs.push(at.tenant_replica(org).unwrap());
    }
    for group in orgs.iter().chain([&at.system]) {
        if group.status().is_leader {
            group.hand_lead_to(first).await.unwrap();
        }
        let led = || {
            group
                .status()
                .leader
                .is_some_and(|id| id != at.config.node_id)
        };
        poll::until(EVENTUALLY, "another node leads it", led).await;
    }
    // Another node takes the switch: this one's root is held then.
    lead_app(&w, 2).await;
    let dir = w.c.configs[leader].data_dir.clone();
    without(&w, leader, &[&second, &third]);
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    move_to(&mut w, &second).await;
    set_everywhere(&mut w, true).await;
    lead_app(&w, leader).await;
    poll::until(EVENTUALLY, "root's record names the second", || {
        node_at(&w, 0).sys(|s| s.apps.records[&w.app].org == second)
    })
    .await;
    let moving = lagging_behind(&mut w, &third, lag, 1).await;
    without(&w, 0, &[&w.org, &second, &third]);
    let echo = args(&json!({ "text": "x" }));
    let mut got = std::pin::pin!(get(&w, 0, "publicEcho", &echo));
    let early = tokio::time::timeout(SHORT_READ_WAIT, &mut got).await;
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    assert!(early.is_err(), "answered {}", early.unwrap().status);
    let got = got.await;
    moving.ends().await;
    not_judged(&got);
    guarded(&got, "no-store");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_moved_while_its_leader_caught_up_is_not_said_to_be_on() {
    an_app_that_moved_while_its_leader_caught_up_is_not_said_to_be_on_in(Lag::Landed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_moved_while_its_leader_caught_up_is_not_said_to_be_on_while_it_moves() {
    an_app_that_moved_while_its_leader_caught_up_is_not_said_to_be_on_in(Lag::LetGo).await;
}

/// A view the organization's release does not mark is not served by a replica that still runs the
/// release before, which marks it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_behind_an_upgrade_serves_no_view_the_new_release_does_not_mark() {
    let mut w = open(true).await;
    set_everywhere(&mut w, true).await;
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let bare = common::component_without_public_views("fixture-files");
    let mpk = common::mpk_with_bytes_egress(PACKAGE, "1.1.0", &bare, &key);
    let _ok = w.alice.packages().upload(mpk, Some(&w.org)).await.unwrap();
    let behind = (0..3).find(|i| w.c.app_leader(&w.app) != Some(*i)).unwrap();
    let mut query = args(&json!({ "text": "x" }));
    query.push(("minIndex", "1".to_owned()));
    assert_eq!(get(&w, behind, "publicEcho", &query).await.status, 200);
    let group = node_at(&w, behind).hosted(&w.app).unwrap().id();
    calimero_node::testing::hold_raft(&w.c.urls[behind], group, true);
    let to = typed(json!({ "version": "1.1.0" }));
    let upgraded = w.alice.apps().upgrade(&w.app, to, Some(&mut w.alice_pk));
    assert_eq!(wire(upgraded.await.unwrap())["status"], "ok");
    let got = get(&w, behind, "publicEcho", &query).await;
    calimero_node::testing::hold_raft(&w.c.urls[behind], group, false);
    assert_eq!(got.status, 404);
    guarded(&got, "no-store");
}

/// A node that cannot catch up says what its own copy does: `503` for a view that copy serves,
/// else the `404` of an app nobody has.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_cannot_catch_up_serves_no_public_view() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set_everywhere(&mut w, true).await;
    let missing = missing_app(&w).await;
    let behind = (1..3).find(|i| !node_at(&w, *i).leads_org(&w.org)).unwrap();
    let at = node_at(&w, behind);
    let group = at.sys(|s| s.tenant_groups[&w.org]);
    calimero_node::testing::hold_raft(&w.c.urls[behind], group, true);
    let new = another_app(&w).await;
    poll::until(EVENTUALLY, "root's record names the app", || {
        at.sys(|s| s.apps.records.contains_key(&new))
    })
    .await;
    let echo = args(&json!({ "text": "x" }));
    let served = get(&w, behind, "publicEcho", &echo).await;
    let u = url(&w, behind, &new, "publicEcho", &echo);
    let unknown = send(&reqwest::Client::new(), Method::GET, u).await;
    calimero_node::testing::hold_raft(&w.c.urls[behind], group, false);
    assert_eq!(served.status, 503);
    guarded(&served, "no-store");
    identical(&unknown, &missing, "an app its copy does not have");
}

/// A percent-escaped method or app is refused with the route's headers, never served without them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_escaped_path_never_skips_the_safety_headers() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let client = reqwest::Client::new();
    let escaped = format!("{}apps/{}/public/public%50arts", w.c.urls[0], w.app);
    for method in [Method::GET, Method::HEAD] {
        let got = send(&client, method, escaped.parse().unwrap()).await;
        assert_eq!(got.status, 404);
        guarded(&got, "no-store");
    }
    let app = format!("{}apps/%{}/public/publicEcho", w.c.urls[0], &w.app[..]);
    let got = send(&client, Method::GET, app.parse().unwrap()).await;
    assert_eq!(got.status, 404);
    guarded(&got, "no-store");
}
