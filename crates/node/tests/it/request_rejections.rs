//! A request the router or an extractor refuses before any handler runs (a body that is not
//! the JSON its route reads, a bad query or path parameter, a missing content type, a body
//! past the limit, a path or method no route has) answers the API's JSON error, as every
//! other refusal does.
//! [Errors](https://calimero-network.github.io/core/operate/admin-api/#errors)

use calimero_client::{Client, Request};
use reqwest::header::CONTENT_TYPE;
use reqwest::Method;
use serde_json::{json, Value};

use crate::common::{home_org, signed_up, Cluster};

/// The status, content type and body `req` is answered with through the sealed channel.
async fn answer(client: &Client, req: Request) -> (u16, String, Value) {
    let resp = client.transport().send(req).await.unwrap();
    read(resp).await
}

async fn read(resp: reqwest::Response) -> (u16, String, Value) {
    let status = resp.status().as_u16();
    let media = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = resp.bytes().await.unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, media, body)
}

/// `got` is the API's error: `status`, `code`, a message, as JSON.
fn assert_error(case: &str, got: &(u16, String, Value), status: u16, code: &str) {
    let (s, media, body) = got;
    assert_eq!(*s, status, "{case}: {got:?}");
    assert!(media.starts_with("application/json"), "{case}: {got:?}");
    assert_eq!(body["status"], json!(status), "{case}: {got:?}");
    assert_eq!(body["error"], json!(code), "{case}: {got:?}");
    assert!(
        body["message"].as_str().is_some_and(|m| !m.is_empty()),
        "{case}: {got:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn every_extractor_and_router_refusal_answers_the_json_error() {
    let c = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    let teams = format!("orgs/{org}/teams");

    // The JSON body: a value of the wrong type, then bytes that are no JSON at all.
    let wrong_type = Request::new(Method::POST, teams.clone()).json(json!({ "name": 1 }));
    assert_error(
        "a JSON body of the wrong shape",
        &answer(&alice, wrong_type).await,
        400,
        "BAD_REQUEST",
    );
    let malformed =
        Request::new(Method::POST, teams.clone()).bytes("application/json", &b"{\"name\":"[..]);
    assert_error(
        "a body that is no JSON",
        &answer(&alice, malformed).await,
        400,
        "BAD_REQUEST",
    );

    // The headers: a JSON route sent a body with no JSON content type.
    let unlabelled = Request::new(Method::POST, teams).bytes("text/plain", &b"{}"[..]);
    assert_error(
        "a JSON route without its content type",
        &answer(&alice, unlabelled).await,
        415,
        "UNSUPPORTED_MEDIA_TYPE",
    );

    // The query string.
    let query = Request::new(Method::GET, "auth/apps").query("limit", "x");
    assert_error(
        "a bad query",
        &answer(&alice, query).await,
        400,
        "BAD_LIMIT",
    );

    // A path parameter, on a route that refuses all but the operator before it reads one.
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let path = Request::new(Method::GET, "ops/nodes/x/receipt-key");
    assert_error(
        "a bad path parameter",
        &answer(&ops, path).await,
        400,
        "BAD_REQUEST",
    );

    // The router: a path no route has, and a method its route does not take.
    let nowhere = Request::new(Method::GET, "auth/aliases/a/b");
    assert_error(
        "a path no route has",
        &answer(&alice, nowhere).await,
        404,
        "NOT_FOUND",
    );
    let method = Request::new(Method::DELETE, "auth/apps");
    assert_error(
        "a method the route does not take",
        &answer(&alice, method).await,
        405,
        "METHOD_NOT_ALLOWED",
    );
}

/// A body past the router's limit can only arrive plain (the sealed envelope holds less), so
/// this node serves plain requests, as one started with `--dev` does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_body_past_the_routers_limit_answers_the_json_error() {
    let c = Cluster::start_with(1, |config| config.sealed_required = false).await;
    let body = vec![0_u8; calimero_sealed::server::MAX_SEALED_BYTES + 1];
    let resp = reqwest::Client::new()
        .post(format!("{}bundles", c.urls[0]))
        .header(CONTENT_TYPE, "application/wasm")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_error("a body past the limit", &read(resp).await, 413, "TOO_LARGE");
}
