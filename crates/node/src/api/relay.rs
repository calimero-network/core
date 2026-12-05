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

/// On a relayed request, the organization the relaying node already chose for it (`POST /apps`
/// with no `org`: the account's only or personal organization, or one made for the instance),
/// so the node that holds it does not choose again. Taken only from an identified peer
/// ([`chosen_org`]); a client's own is never passed on.
pub const CHOSEN_ORG_HEADER: &str = "x-calimero-relay-org";

/// On an answer this node relayed, the nodes that hold what the request named, as the URLs
/// clients reach them at, the one that answered first: where a client may send its next
/// requests about that organization or app instead of paying this relay
/// ([Clients are sent to a holder](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-a-holder)).
pub const HOLDERS_HEADER: &str = "x-calimero-holders";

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
    CHOSEN_ORG_HEADER,
    HOLDERS_HEADER,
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
    let Some(holders) = placed_holders_for(&node, org.as_deref(), app.as_deref()).await else {
        return next.run(req).await;
    };
    if req.headers().contains_key(RELAYED_HEADER) {
        return ApiError::unavailable("relayed to a node that holds no copy of the organization")
            .into_response();
    }
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map_or_else(|| "OTHER".to_owned(), |m| m.as_str().to_owned());
    match pass_on(&node, &holders, &route, req).await {
        Ok(resp) => resp,
        Err(e) => e.into_response(),
    }
}

/// [`holders_for`] once root names the voters of the organization's tenant group
/// (`Node::await_org_placed`), so a request made right after its organization is not answered
/// here and then judged as held elsewhere.
async fn placed_holders_for(node: &Node, org: Option<&str>, app: Option<&str>) -> Option<Vec<u64>> {
    let named = match (org, app) {
        (Some(org), _) => Some(org.to_owned()),
        (None, Some(app)) => node.sys(|s| s.apps.records.get(app).map(|a| a.org.clone())),
        (None, None) => None,
    };
    if let Some(org) = named {
        node.await_org_placed(&org).await;
    }
    holders_for(node, org, app)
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

/// From a handler that found what its request is about in the body (a consent request,
/// `POST /apps`): the request passed whole to a node that holds organization `org`, or to a
/// replica of app `app`, when this node reads that organization remotely; `None` when this node
/// answers it itself. `chosen` names `org` to that node as the one this node chose for the
/// request ([`CHOSEN_ORG_HEADER`]). A request relayed here already is answered `503`, never
/// relayed on.
#[allow(
    clippy::too_many_arguments,
    reason = "a request's parts, as a handler extracted them, and what it is about"
)]
pub(crate) async fn for_subject(
    node: &Node,
    org: Option<&str>,
    app: Option<&str>,
    method: &Method,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    body: axum::body::Bytes,
    chosen: bool,
) -> Option<Response> {
    let holders = placed_holders_for(node, org, app).await?;
    if headers.contains_key(RELAYED_HEADER) {
        return Some(
            ApiError::unavailable("relayed to a node that holds no copy of the organization")
                .into_response(),
        );
    }
    let mut out = relayed_headers(headers);
    if let Some(org) = org.filter(|_| chosen) {
        if let Ok(v) = reqwest::header::HeaderValue::from_str(org) {
            let _prev = out.insert(
                reqwest::header::HeaderName::from_static(CHOSEN_ORG_HEADER),
                v,
            );
        }
    }
    Some(
        // Its callers' routes (`POST /apps`, a consent request) take no path parameter, so the
        // path is the route template.
        send(node, &holders, uri.path(), method, uri, out, body)
            .await
            .unwrap_or_else(IntoResponse::into_response),
    )
}

/// The organization a relaying node chose for this request ([`CHOSEN_ORG_HEADER`]), when an
/// identified peer of this cluster sent it; `None` from anyone else.
pub(crate) async fn chosen_org(
    node: &Node,
    headers: &HeaderMap,
    key: Option<axum::Extension<calimero_sealed::PeerKey>>,
) -> Option<String> {
    let org = headers.get(CHOSEN_ORG_HEADER)?.to_str().ok()?.to_owned();
    super::internal::peer(node, headers, key).await.ok()?;
    Some(org)
}

/// Send `req` to the first of `holders` that answers, and answer what it answered.
async fn pass_on(
    node: &Node,
    holders: &[u64],
    route: &str,
    req: Request,
) -> Result<Response, ApiError> {
    let (parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, calimero_sealed::server::MAX_SEALED_BYTES)
        .await
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let headers = relayed_headers(&parts.headers);
    send(
        node,
        holders,
        route,
        &parts.method,
        &parts.uri,
        headers,
        body,
    )
    .await
}

/// Send a request to the first of `holders` that answers, and answer what it answered: a read
/// (`GET`, `HEAD`) tries the next holder, any other request only the first, so a write that
/// may have applied is never sent twice. Each relay is counted under `route`, the request's
/// route template (`calimero_relayed_requests_total`).
#[allow(
    clippy::too_many_arguments,
    reason = "a request's parts, where it goes and how it is counted"
)]
async fn send(
    node: &Node,
    holders: &[u64],
    route: &str,
    method: &Method,
    uri: &axum::http::Uri,
    headers: reqwest::header::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let path = uri
        .path_and_query()
        .map_or_else(|| uri.path(), |p| p.as_str())
        .trim_start_matches('/')
        .to_owned();
    let retries = method == Method::GET || method == Method::HEAD;
    let method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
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
                crate::metrics::relayed(route);
                // Read-your-writes through the relay: a write the holder made mirrored its change
                // to root before answering, so this node's replica of root takes it before the
                // caller reads here again
                // ([Forwarded system writes are read where they were asked](https://calimero-network.github.io/core/protocol/write-path/#forwarded-system-writes-are-read-where-they-were-asked)).
                if !retries && resp.status().is_success() {
                    let _caught_up = node.sys_fresh().await;
                }
                let mut out = answer(resp);
                if let Some(v) = holders_hint(node, *id, holders) {
                    let _prev = out.headers_mut().insert(HOLDERS_HEADER, v);
                }
                return Ok(out);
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

/// [`HOLDERS_HEADER`]'s value: the address of `answered`, then of every other of `holders`,
/// comma-separated; `None` when no address is known.
fn holders_hint(node: &Node, answered: u64, holders: &[u64]) -> Option<axum::http::HeaderValue> {
    let order = std::iter::once(answered).chain(holders.iter().copied().filter(|h| *h != answered));
    let urls: Vec<String> = node.sys(|s| {
        order
            .filter_map(|id| s.fleet.nodes.get(&id).map(|n| n.addr.clone()))
            .filter(|a| !a.contains(','))
            .collect()
    });
    if urls.is_empty() {
        return None;
    }
    axum::http::HeaderValue::from_str(&urls.join(",")).ok()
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
