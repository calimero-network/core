//! Whole-app export and per-ref export ([Exports](https://calimero-network.github.io/core/protocol/blobs/#exports)):
//! the owner and the organization's members take an app's state and files out whatever the app's
//! code does and whatever the egress switch says.
//!
//! Builds the files fixture `apps/fixture-files` from this checkout.

#![allow(clippy::disallowed_methods)]

use calimero_client::visitor::Visitor;
use calimero_client::{Client, Passkey, Request};
use calimero_identity::testing::SoftAuthenticator;
use reqwest::Method;
use serde_json::json;

use crate::common::egress::{
    file_bytes, hold_mirrors, join, lagging, on_own_page, open, open_with, s, set, set_role, Lag,
    PACKAGE, SHORT_READ_WAIT,
};
use crate::common::{code, operator_sign, signed_up, stream, typed, wire, Cluster, UploadBytes};

mod access;
mod contents;
mod level;
mod limits;
mod log;
mod step_up;

const BIG_LEN: usize = 16 * 1024 * 1024 + 1000; // a file of two segments

/// Uploads a file of `len` bytes of `seed`'s stream into `app` and answers its id.
async fn put(client: &Client, app: &str, len: usize, seed: u64) -> String {
    if len <= 16 << 20 {
        let up = client.upload_bytes(app, stream(len, seed)).await.unwrap();
        return s(&up["id"]);
    }
    let args = json!({ "len": len.to_string(), "seed": seed.to_string() });
    let made = client
        .apps()
        .call(app, "putBig", Some(args), None, None, None)
        .await
        .map(|c| c.result)
        .unwrap();
    s(&made["id"])
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn export_ref(
    client: &Client,
    app: &str,
    id: &str,
) -> Result<Vec<u8>, calimero_client::Error> {
    let mut out = Vec::new();
    client.export_ref(app, id, &mut out).await.map(|_| out)
}

/// The whole-app export of `app` into `dir` by `client`, with `pk` answering the step-up.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn export_whole(
    client: &Client,
    app: &str,
    dir: &std::path::Path,
    pk: Option<&mut SoftAuthenticator>,
) -> Result<calimero_sealed::file::ExportManifest, calimero_client::Error> {
    client
        .export_app(app, dir, pk.map(|p| p as &mut dyn Passkey))
        .await
}

/// `resp`, which has `status`; else the test fails with its body.
async fn answered(resp: reqwest::Response, status: u16) -> reqwest::Response {
    let got = resp.status().as_u16();
    if got != status {
        panic!("{got}, not {status}: {}", resp.text().await.unwrap());
    }
    resp
}

/// The `confirm` of `pk` over the step-up `client` is asked for the whole export at `path`.
async fn step_up(client: &Client, pk: &mut SoftAuthenticator, path: &str) -> serde_json::Value {
    step_up_for(client, pk, path, json!({})).await
}

/// The `confirm` of `pk` over the step-up `client` is asked for the POST of `body` to `path`.
async fn step_up_for(
    client: &Client,
    pk: &mut SoftAuthenticator,
    path: &str,
    body: serde_json::Value,
) -> serde_json::Value {
    let asked = client
        .transport()
        .send(Request::new(Method::POST, path.to_owned()).json(body))
        .await
        .unwrap();
    let body: serde_json::Value = answered(asked, 412).await.json().await.unwrap();
    let details = &body["details"];
    let challenge = calimero_identity::from_b64url(details["challenge"].as_str().unwrap()).unwrap();
    json!({ "challengeId": details["challengeId"], "assertion": pk.assert(&challenge) })
}

/// Starts the whole export at `path` as `client` with a step-up and leaves the stream unread.
async fn hold_whole(client: &Client, pk: &mut SoftAuthenticator, path: &str) -> reqwest::Response {
    let confirm = step_up(client, pk, path).await;
    let req = Request::new(Method::POST, path.to_owned()).json(json!({ "confirm": confirm }));
    answered(client.transport().send(req).await.unwrap(), 200).await
}

/// Sets the cluster's export stream caps through node 1 and waits until every node holds them.
async fn set_export_caps(c: &Cluster, caps: serde_json::Value) {
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let _ok = ops
        .ops()
        .quotas_set(typed(caps.clone()), Some(&operator_sign))
        .await
        .unwrap();
    for _ in 0..100 {
        let held = |i: usize| {
            let quotas = c.nodes[i]
                .as_ref()
                .unwrap()
                .node
                .sys(|s| s.fleet.quotas.clone());
            let held = serde_json::to_value(quotas).unwrap();
            caps.as_object().unwrap().iter().all(|(k, v)| &held[k] == v)
        };
        if (0..c.nodes.len()).all(held) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("not every node holds {caps}");
}

/// The calls every node ran for `app`, from its metrics.
async fn calls_run(c: &Cluster, app: &str) -> u64 {
    let mut total = 0;
    for i in 0..c.nodes.len() {
        let ops = c.client(i);
        ops.use_api_key("ops-secret").await;
        let metrics = ops.ops().metrics().await.unwrap();
        total += (metrics.lines())
            .filter(|l| l.starts_with("calimero_app_calls_total{") && l.contains(app))
            .filter_map(|l| l.rsplit(' ').next()?.parse::<f64>().ok())
            .sum::<f64>() as u64;
    }
    total
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
/// The export log of an app: `{ rows, totals }`, as its owner or an admin reads it.
async fn export_log(
    client: &Client,
    app: &str,
) -> Result<serde_json::Value, calimero_client::Error> {
    let req = Request::new(Method::GET, format!("apps/{app}/export/log"));
    client.transport().json(req).await
}

/// The rows of the app's export log.
async fn export_rows(client: &Client, app: &str) -> usize {
    let log = export_log(client, app).await.unwrap();
    log["items"].as_array().unwrap().len()
}
