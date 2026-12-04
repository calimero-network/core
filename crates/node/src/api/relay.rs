//! A request for an organization this node holds no copy of, passed whole to a node that holds
//! one.
//!
//! Once the cluster version brings `TenantsOnReplicas`, an organization's tenant group lives
//! only on its voters and the nodes that run its apps
//! ([design](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
//! A client may still reach any node. A route naming an organization (`{org}`) or an app
//! (`{app}`), but no `internal/` or `ops/` route, whose organization this node reads remotely (`Node::reads_org_remotely`) is relayed
//! here, before its handler runs: the method, path, query, headers and body go to a node that
//! holds the organization over the peer channel (`Node::peer_relay`), and its answer comes back
//! as it streams, so an event stream passes through. That node judges the caller's credential
//! (a bearer token any node reads) and the request as if the client had reached it; a passkey
//! challenge it begins is taken from it by whichever node the confirmation reaches.
//!
//! An organization's request goes to the leader that last answered for its tenant group, then
//! to its voters (root's `group_voters`); an app's to its replicas, each of which holds its
//! organization. A read (`GET`, `HEAD`) that reaches no holder tries the next; any other
//! request is sent once, so a write that may have applied is never sent twice. A relayed request
//! carries [`RELAYED_HEADER`], and a node that receives one for an organization it holds no copy
//! of answers `503` rather than relaying it on.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{RawPathParams, Request, State};
use axum::http::{HeaderMap, HeaderName, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;

use crate::error::ApiError;
use crate::node::Node;

/// Marks a request one node relayed to another.
pub const RELAYED_HEADER: &str = "x-calimero-relayed";

/// How long a relayed request may wait for the holder's answer to begin: a write a passkey
/// approved, or an upload, takes longer than a forwarded call.
pub const RELAY_TIMEOUT: Duration = Duration::from_secs(120);

/// The headers a relay does not pass on: the connection's own, and the peer headers this node
/// sets itself.
const NOT_RELAYED: &[&str] = &[
    "host",
    "connection",
    "content-length",
    "transfer-encoding",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
    "x-cluster-auth",
    "x-calimero-node",
];

/// The route layer (`api::router`): relays a request for an organization this node holds no
/// copy of, and lets every other request through.
pub(super) async fn relay(
    State(node): State<Arc<Node>>,
    params: RawPathParams,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if path.starts_with("/internal/") || path.starts_with("/ops/") {
        return next.run(req).await;
    }
    let mut org = None;
    let mut app = None;
    for (name, value) in &params {
        match name {
            "org" => org = Some(value.to_owned()),
            "app" => app = Some(value.to_owned()),
            _ => {}
        }
    }
    let Some(holders) = holders_for(&node, org.as_deref(), app.as_deref()) else {
        return next.run(req).await;
    };
    if req.headers().contains_key(RELAYED_HEADER) {
        return ApiError::unavailable("relayed to a node that holds no copy of the organization")
            .into_response();
    }
    match pass_on(&node, &holders, req).await {
        Ok(resp) => resp,
        Err(e) => e.into_response(),
    }
}

/// The nodes to pass a request on to, in order, when this node reads the organization it names
/// remotely; `None` when it answers the request itself.
fn holders_for(node: &Node, org: Option<&str>, app: Option<&str>) -> Option<Vec<u64>> {
    if let Some(org) = org {
        return node
            .reads_org_remotely(org)
            .then(|| node.org_holders(org))
            .filter(|h| !h.is_empty());
    }
    let app = app?;
    let org = node.sys(|s| s.apps.records.get(app).map(|a| a.org.clone()))?;
    if !node.reads_org_remotely(&org) {
        return None;
    }
    let me = node.config.node_id;
    let replicas: Vec<u64> = node.sys(|s| {
        s.apps
            .records
            .get(app)
            .map(|a| a.replicas.iter().copied().filter(|r| *r != me).collect())
            .unwrap_or_default()
    });
    Some(replicas).filter(|h| !h.is_empty())
}

/// Send `req` to the first of `holders` that answers, and answer what it answered.
async fn pass_on(node: &Node, holders: &[u64], req: Request) -> Result<Response, ApiError> {
    let (parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, calimero_sealed::server::MAX_SEALED_BYTES)
        .await
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let path = parts
        .uri
        .path_and_query()
        .map_or_else(|| parts.uri.path(), |p| p.as_str())
        .trim_start_matches('/')
        .to_owned();
    let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let headers = relayed_headers(&parts.headers);
    let retries = parts.method == Method::GET || parts.method == Method::HEAD;
    let mut last = None;
    for id in holders {
        let Some(addr) = node.sys(|s| s.fleet.nodes.get(id).map(|n| n.addr.clone())) else {
            continue;
        };
        let sent = tokio::time::timeout(
            RELAY_TIMEOUT,
            node.peer_relay(&addr, method.clone(), &path, headers.clone(), body.clone()),
        )
        .await;
        match sent {
            Ok(Ok(resp)) => {
                node.note_relayed();
                return Ok(answer(resp));
            }
            Ok(Err(e)) => last = Some(e.to_string()),
            Err(_) => last = Some(format!("no answer within {RELAY_TIMEOUT:?}")),
        }
        if !retries {
            break;
        }
    }
    Err(ApiError::unavailable(&format!(
        "no node that holds the organization answered: {}",
        last.unwrap_or_else(|| "none is known".into())
    )))
}

/// The client's headers a relay passes on, marked as relayed.
fn relayed_headers(from: &HeaderMap) -> reqwest::header::HeaderMap {
    let mut out = reqwest::header::HeaderMap::new();
    for (name, value) in from {
        if NOT_RELAYED.contains(&name.as_str()) || name.as_str() == RELAYED_HEADER {
            continue;
        }
        if let (Ok(n), Ok(v)) = (
            reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()),
            reqwest::header::HeaderValue::from_bytes(value.as_bytes()),
        ) {
            out.append(n, v);
        }
    }
    out.insert(
        reqwest::header::HeaderName::from_static(RELAYED_HEADER),
        reqwest::header::HeaderValue::from_static("1"),
    );
    out
}

/// The holder's response as this node's: its status, its headers but the connection's own, and
/// its body as it streams.
fn answer(resp: reqwest::Response) -> Response {
    let status = axum::http::StatusCode::from_u16(resp.status().as_u16())
        .unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
    let mut headers = HeaderMap::new();
    for (name, value) in resp.headers() {
        if NOT_RELAYED.contains(&name.as_str()) {
            continue;
        }
        if let (Ok(n), Ok(v)) = (
            HeaderName::from_bytes(name.as_str().as_bytes()),
            axum::http::HeaderValue::from_bytes(value.as_bytes()),
        ) {
            headers.append(n, v);
        }
    }
    let body = Body::from_stream(
        resp.bytes_stream()
            .map(|b| b.map_err(std::io::Error::other)),
    );
    let mut out = (status, body).into_response();
    *out.headers_mut() = headers;
    out
}
