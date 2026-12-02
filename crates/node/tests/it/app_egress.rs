//! Egress per app (`calimero_app_egress_bytes_total`): every body byte a node
//! sends a client on an app's behalf, counted against the app as the client
//! received it. The client here talks to the node over the sealed channel, so
//! each count is the inner answer's plaintext, never the envelope around it.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout.

use std::time::Duration;

use calimero_client::{Client, Request};
use futures_util::StreamExt as _;
use reqwest::Method;
use serde_json::json;

use crate::harness;

use harness::{kv_wasm, signed_up, typed, Cluster};

/// `app`'s `calimero_app_egress_bytes_total` on node 0 for `via` and `status`,
/// as its `/metrics` renders it (`None`: no such series).
async fn egress(c: &Cluster, app: &str, via: &str, status: &str) -> Option<u64> {
    let text = metrics(c).await;
    let wanted = format!("app=\"{app}\",");
    let tail = format!(",via=\"{via}\",status=\"{status}\"}} ");
    text.lines()
        .filter(|l| l.starts_with("calimero_app_egress_bytes_total{"))
        .filter(|l| l.contains(&wanted))
        .find_map(|l| l.split_once(&tail)?.1.parse().ok())
}

async fn metrics(c: &Cluster) -> String {
    let at = c.nodes[0].as_ref().unwrap().metrics_addr.unwrap();
    reqwest::get(format!("http://{at}/metrics"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}

/// Every egress line of `/metrics`, to compare before and after.
async fn egress_lines(c: &Cluster) -> Vec<String> {
    metrics(c)
        .await
        .lines()
        .filter(|l| l.starts_with("calimero_app_egress_bytes_total{"))
        .map(str::to_owned)
        .collect()
}

/// `req`'s status and the body bytes the client got.
async fn raw(client: &Client, req: Request) -> (u16, usize) {
    let resp = client.transport().send(req).await.unwrap();
    let status = resp.status().as_u16();
    (status, resp.bytes().await.unwrap().len())
}

/// A call's answer, a refused call's, a view's, a blob download and an event
/// stream each count exactly the bytes the client received, under their `via`
/// and status class; the node's own routes count nothing for any app, nor does a
/// request for an app the cluster does not know.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_app_answer_counts_the_bytes_its_client_received() {
    let c = Cluster::start_with(1, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let create = |name: &'static str| {
        let alice = &alice;
        let bundle = bundle.clone();
        async move {
            alice
                .apps()
                .create(typed(json!({ "name": name, "bundle": bundle })))
                .await
                .map(|a| a.app_id)
                .unwrap()
        }
    };
    let app = create("kv").await;
    let quiet = create("quiet").await;
    let before = egress_lines(&c).await;

    // The node's own routes: nobody's egress.
    let _me = raw(&alice, Request::new(Method::GET, "auth/me")).await;
    let _apps = raw(&alice, Request::new(Method::GET, "apps")).await;
    let _unknown = raw(
        &alice,
        Request::new(Method::POST, "apps/no-such-app/intents")
            .json(json!({ "method": "set", "args": {} })),
    )
    .await;
    assert_eq!(egress_lines(&c).await, before, "no app's egress moved");

    // api: a call, a refused call (4xx) and a view.
    let (status, call) = raw(
        &alice,
        Request::new(Method::POST, format!("apps/{app}/intents"))
            .json(json!({ "method": "set", "args": { "key": "k", "value": "v" } })),
    )
    .await;
    assert_eq!(status, 200);
    let (status, refused) = raw(
        &alice,
        Request::new(Method::POST, format!("apps/{app}/intents"))
            .json(json!({ "method": "no_such_method", "args": {} })),
    )
    .await;
    assert!((400..500).contains(&status), "{status}");
    let (status, view) = raw(
        &alice,
        Request::new(Method::POST, format!("apps/{app}/views"))
            .json(json!({ "method": "linked", "args": { "name": "x" } })),
    )
    .await;
    assert_eq!(status, 200);
    let api_ok = (call + view) as u64;
    assert!(api_ok > 0 && refused > 0);

    // blobs: a download. Its upload's answer is `api`.
    let blob = vec![7_u8; 3000];
    let resp = alice
        .transport()
        .send(
            Request::new(Method::POST, format!("apps/{app}/blobs"))
                .bytes("application/octet-stream", blob.clone()),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let stored = resp.bytes().await.unwrap();
    let upload_answer = stored.len() as u64;
    let id = serde_json::from_slice::<serde_json::Value>(&stored).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, downloaded) = raw(
        &alice,
        Request::new(Method::GET, format!("apps/{app}/blobs/{id}")),
    )
    .await;
    assert_eq!((status, downloaded), (200, blob.len()));
    assert_eq!(
        egress(&c, &app, "blobs", "2xx").await,
        Some(blob.len() as u64)
    );

    // events: the stream from the log's start, read until the call's event.
    let resp = alice
        .transport()
        .send(Request::new(Method::GET, format!("apps/{app}/events")).query("from", "0"))
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let mut stream = resp.bytes_stream();
    let mut received = Vec::new();
    while !String::from_utf8_lossy(&received).contains("\n\n") {
        let chunk = tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .expect("an event")
            .expect("open")
            .unwrap();
        received.extend_from_slice(&chunk);
    }
    drop(stream);
    let mut events = None;
    for _ in 0..50 {
        events = egress(&c, &app, "events", "2xx").await;
        if events == Some(received.len() as u64) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(events, Some(received.len() as u64));

    assert_eq!(
        egress(&c, &app, "api", "2xx").await,
        Some(api_ok + upload_answer)
    );
    assert_eq!(egress(&c, &app, "api", "4xx").await, Some(refused as u64));
    let lines = egress_lines(&c).await;
    assert!(
        lines.iter().all(|l| l.contains(&format!("app=\"{app}\","))),
        "only the app that sent anything has egress, not {quiet}: {lines:?}"
    );
}
