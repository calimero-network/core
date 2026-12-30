//! A request for an organization this node holds no copy of, passed whole to a node that holds
//! one.
//!
//! An organization's tenant group lives
//! only on its voters and the nodes that run its apps
//! ([design](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
//! A client may still reach any node. A route naming an organization (`{org}`) or an app
//! (`{app}`), but no `internal/` route, whose organization this node reads remotely
//! (`Node::reads_org_remotely`) is relayed here, before its handler runs: the method, path,
//! query, headers and body go to a node that holds the organization over the peer channel
//! (`Node::peer_relay`), and its answer comes back as it streams, so an event stream passes
//! through. That node judges the caller's credential (a bearer token any node reads) and the
//! request as if the client had reached it; a passkey challenge it begins is taken from it by
//! whichever node the confirmation reaches.
//!
//! The operator's routes (`/ops/*`) relay too, but the ops token is each node's own
//! configuration, so it is judged here, where the operator reached: a request that carries it
//! goes on without it, vouched for by [`OPERATOR_HEADER`], which the holder takes only from an
//! identified peer of this cluster; one without it is answered here, refused as this node's
//! handler refuses it. An `/ops/` route that names an app or organization and acts on this
//! node itself is listed in [`OPS_ANSWERED_HERE`], with why
//! ([An organization a node holds no copy of](https://calimero-network.github.io/core/protocol/reads/#an-organization-a-node-holds-no-copy-of)).
//!
//! An organization's request goes to the leader that last answered for its tenant group, then
//! to its voters (root's `group_voters`); an app's to its replicas, each of which holds its
//! organization. A read (`GET`, `HEAD`, a view) that gets no answer from a holder tries the
//! next; any other request tries the next only past a holder it never reached (no channel, a
//! refused connection), so a write that may have applied is never sent twice. A relayed request
//! carries [`RELAYED_HEADER`], and a node that receives one for an organization it holds no copy
//! of answers `503` rather than relaying it on, marked with the same header while nothing ran, so
//! the relaying node reads the holders again and asks the next, whatever the request.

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

/// Marks a request one node relayed to another, and the refusal of a node that holds no copy.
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

/// On a relayed operator's request (`/ops/*`), that the relaying node checked the operator's
/// token against its own configuration; the token itself is not passed on. A node takes it
/// only from an identified peer of this cluster ([`settle_vouch`]), and then holds this
/// process's own [`vouch_secret`] under it instead, which [`operator_vouched`] compares, so a
/// client's own never counts, whatever route reads it.
pub const OPERATOR_HEADER: &str = "x-calimero-relay-operator";

/// The `/ops/` routes that name an app or organization in their path (`{app}`, `{org}`) and
/// still act on the node the operator reached, never relayed: `(method, path, why)`. The API's
/// test `every_route_naming_an_organization_or_an_app_relays_or_answers_here` checks each is
/// a route.
pub(crate) const OPS_ANSWERED_HERE: &[(&str, &str, &str)] = &[
    (
        "post",
        "/ops/apps/{app}/restore",
        "the restore reads this node's own backup or recovery directory, and this node seeds the \
         restored state; a holder elsewhere holds other files",
    ),
    (
        "post",
        "/ops/apps/{app}/build",
        "the state is built from this node's own backup directory, and lies on this node for the \
         restore sent to it",
    ),
    (
        "get",
        "/ops/apps/{app}/build",
        "it says what was built on this node, which no holder elsewhere knows",
    ),
    (
        "post",
        "/ops/apps/{app}/digest-difference",
        "root's records are on every node, and a difference root does not take is only on the node \
         that found it",
    ),
];

/// The path parameters the route layer ([`relay`]) relays on: a route naming either is passed
/// to a holder of the organization it names, or of the app's.
pub(crate) const SUBJECT_PARAMS: [&str; 2] = ["org", "app"];

/// How a route answers for an organization or app it names where the route layer does not
/// see it (in its body or query, a path parameter other than [`SUBJECT_PARAMS`], or a second
/// one beside them).
#[cfg(test)]
pub(crate) enum Answered {
    /// Its handler relays it ([`for_subject`]).
    Relayed,
    /// Any node answers it: why that never judges on a copy the node may not hold.
    Here(&'static str),
}

/// Each route that names an organization or an app where the route layer does not see it:
/// `(method, path, where it names it, how it answers)`. The name is `{param}`, or a JSON field
/// of the body or query (`body.upgrades.app`). A route left out of this list relays nothing
/// for it, and on a node without a copy of that organization it judges on root's mirror or
/// answers `503` (`Node::org_fresh`); the API's tests fail while a route names one and is not
/// here, or is here and no longer names it
/// ([An organization a node holds no copy of](https://calimero-network.github.io/core/protocol/reads/#an-organization-a-node-holds-no-copy-of)).
#[cfg(test)]
pub(crate) const NOT_SEEN_BY_THE_LAYER: &[(&str, &str, &str, Answered)] = &[
    (
        "post",
        "/auth/account-proof",
        "body.org",
        Answered::Here(
            "the caller's role is read from the organization's leader when this node holds no copy",
        ),
    ),
    (
        "post",
        "/auth/apikeys",
        "body.org",
        Answered::Here(
            "the caller's role is read from the organization's leader when this node holds no copy",
        ),
    ),
    ("post", "/apps", "body.org", Answered::Relayed),
    (
        "post",
        "/apps",
        "body.newOrg",
        Answered::Here("an organization the request makes, held nowhere yet"),
    ),
    (
        "post",
        "/consent/requests",
        "body.scope.org",
        Answered::Relayed,
    ),
    (
        "post",
        "/consent/requests",
        "body.subject.org",
        Answered::Relayed,
    ),
    (
        "post",
        "/consent/requests",
        "body.subject.app",
        Answered::Relayed,
    ),
    (
        "post",
        "/consent/requests",
        "body.subject.newOrg",
        Answered::Here("an organization the request makes, held nowhere yet"),
    ),
    (
        "post",
        "/auth/passkey/login/begin",
        "body.then.approveOutbound.org",
        Answered::Here(
            "the outbound approval judges the account's standing through `Node::standing`, \
             from the organization's leader on a node without a copy, and is kept on root",
        ),
    ),
    (
        "post",
        "/auth/passkey/login/begin",
        "body.then.approveOutbound.newOrg",
        Answered::Here("an organization the sign-in makes, held nowhere yet"),
    ),
    (
        "post",
        "/deployers",
        "body.deployer.org",
        Answered::Here(
            "the operator's grant to an organization, kept on root, which every node holds",
        ),
    ),
    (
        "post",
        "/deployments",
        "body.owner.org",
        Answered::Here(
            "deployments live on root; the actor's standing in the owning organization is read \
             through `Node::standing`, from its leader on a node without a copy",
        ),
    ),
    (
        "post",
        "/deployments/{id}/transfer",
        "body.to.org",
        Answered::Here(
            "deployments live on root; the actor's standing in the organization is read \
             through `Node::standing`, from its leader on a node without a copy",
        ),
    ),
    (
        "post",
        "/deployments/{id}/transfer/accept",
        "body.to.org",
        Answered::Here(
            "deployments live on root; the actor's standing in the organization is read \
             through `Node::standing`, from its leader on a node without a copy",
        ),
    ),
    (
        "post",
        "/apps/{app}/move",
        "body.toOrg",
        Answered::Here(
            "the target's admin is read through `Node::standing`, from the target's leader on a \
             node without a copy, and `MoveApp` is written on its holder (`Node::sys_write`)",
        ),
    ),
    (
        "put",
        "/apps/{app}/links/{name}",
        "body.app",
        Answered::Here(
            "the linked app must be of the path app's organization, which the node answering \
             holds",
        ),
    ),
    (
        "post",
        "/orgs/{org}/app-teams",
        "body.apps",
        Answered::Here("the apps of the path's organization, which the node answering holds"),
    ),
    (
        "get",
        "/attestation",
        "query.app",
        Answered::Here(
            "this node's own quote; the app is judged as an anonymous caller is, on root's \
             directory, which every node holds",
        ),
    ),
    (
        "put",
        "/auth/aliases/{alias}",
        "body.app",
        Answered::Here(
            "the account's alias, kept on root; it only names the app, whose own routes judge \
             each use of it and relay",
        ),
    ),
    (
        "post",
        "/auth/apikeys",
        "body.apps",
        Answered::Here(
            "the key's scope, kept on root; each use of the key is judged on the app's own \
             routes, which relay",
        ),
    ),
    ("post", "/auth/apikeys", "body.then.app", Answered::Relayed),
    (
        "post",
        "/auth/apikeys",
        "body.upgrades.app",
        Answered::Here(
            "the key's upgrade scope, kept on root; the maker's right to upgrade the app is read \
             through `Node::standing`, from the organization's leader on a node without a copy",
        ),
    ),
    (
        "post",
        "/packages",
        "query.org",
        Answered::Here(
            "a release is recorded on root, which every node holds; the installer's membership \
             is read from root's mirror",
        ),
    ),
    (
        "post",
        "/packages/install",
        "body.org",
        Answered::Here(
            "a release is recorded on root, which every node holds; the installer's membership \
             is read from root's mirror",
        ),
    ),
    (
        "post",
        "/invites/{token}/redeem",
        "{token}",
        Answered::Here(
            "the invite's organization is read from root's directory, and `RedeemInvite` is \
             written on its holder (`Node::sys_write`)",
        ),
    ),
    (
        "post",
        "/joint-accounts/{account}/accept",
        "{account}",
        Answered::Here("the joint account is root's, which every node holds"),
    ),
    (
        "post",
        "/joint-accounts/{account}/approve",
        "{account}",
        Answered::Here("the joint account is root's, which every node holds"),
    ),
    (
        "post",
        "/joint-accounts/{account}/withdraw",
        "{account}",
        Answered::Here("the joint account is root's, which every node holds"),
    ),
    (
        "post",
        "/recover/holder",
        "body.apps",
        Answered::Here("the operator's recovery of this node's own slice of the apps' data"),
    ),
    (
        "post",
        "/ops/deployers",
        "body.deployer.org",
        Answered::Here(
            "the operator's grant to an organization, kept on root, which every node holds",
        ),
    ),
    (
        "post",
        "/ops/cluster-owner",
        "body.owner.org",
        Answered::Here("the cluster's owner, kept on root, which every node holds"),
    ),
    (
        "post",
        "/ops/quotas",
        "body.org",
        Answered::Here(
            "an organization's quotas as a payer, kept on root (`fleet.org_quotas`), which \
             every node holds",
        ),
    ),
    (
        "post",
        "/ops/quotas",
        "body.orgs",
        Answered::Here("what `GET /ops/quotas` answers, read back and ignored"),
    ),
    (
        "put",
        "/ops/secrets/{name}/grants/{grantee}",
        "{grantee}",
        Answered::Here(
            "the grant of the operator's secret, kept on root with the secret, which every \
             node holds",
        ),
    ),
    (
        "delete",
        "/ops/secrets/{name}/grants/{grantee}",
        "{grantee}",
        Answered::Here(
            "the grant of the operator's secret, kept on root with the secret, which every \
             node holds",
        ),
    ),
    (
        "post",
        "/deployments/{id}/apps",
        "body.app",
        Answered::Here(
            "the name a deployment offers a release under, not an app instance; deployments \
             live on root",
        ),
    ),
];

/// The `POST` routes (templates) that only read, so the next holder may be asked when one fails.
const READ_ONLY_POSTS: [&str; 1] = ["/apps/{app}/views"];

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
    OPERATOR_HEADER,
];

/// The route layer (`api::router`): relays a request for an organization this node holds no
/// copy of, and lets every other request through.
pub(super) async fn relay(
    State(node): State<Arc<Node>>,
    params: RawPathParams,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if path.starts_with("/internal/") {
        return next.run(req).await;
    }
    let ops = path.starts_with("/ops/");
    if super::is_a_clients(path) {
        if let Err(removed) = node.refuse_clients_once_struck() {
            if node.refuse_once_removed().is_err() {
                return removed.into_response();
            }
            // What a peer passed on is for a group this node may still lead.
            let key = peer_key(&req);
            match from_peer(&node, req.headers(), key).await {
                // Judged again, now that it is known who called.
                Ok(true) if node.refuse_once_removed().is_ok() => {}
                Ok(_) => return removed.into_response(),
                Err(e) => return e.into_response(),
            }
        }
    }
    if let Err(e) = settle_vouch(&node, &mut req).await {
        return e.into_response();
    }
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map_or_else(|| "OTHER".to_owned(), |m| m.as_str().to_owned());
    if passes_through(&req.method().as_str().to_ascii_lowercase(), &route) {
        return next.run(req).await;
    }
    let mut org = None;
    let mut app = None;
    let [org_param, app_param] = SUBJECT_PARAMS;
    for (name, value) in &params {
        if name == org_param {
            org = Some(value.to_owned());
        } else if name == app_param {
            app = Some(value.to_owned());
        }
    }
    let subject = Subject {
        org: org.as_deref(),
        app: app.as_deref(),
        ops,
    };
    let Some(holders) = placed_holders_for(&node, subject).await else {
        return next.run(req).await;
    };
    if req.headers().contains_key(RELAYED_HEADER) {
        return no_copy_here();
    }
    // The operator is judged here, against this node's own token; a request this node would
    // refuse is refused by its handler, never passed on.
    let vouch = ops && super::operator(&node, req.headers()).is_ok();
    if ops && !vouch {
        return next.run(req).await;
    }
    match pass_on(&node, subject, holders, &route, req, vouch).await {
        Ok(resp) => resp,
        Err(e) => e.into_response(),
    }
}

/// The refusal of a relayed request for an organization this node holds no copy of, marked so the
/// relaying node knows nothing ran.
fn no_copy_here() -> Response {
    let refusal = ApiError::unavailable("relayed to a node that holds no copy of the organization");
    ([(RELAYED_HEADER, "1")], refusal).into_response()
}

/// Whether the route layer lets route `path` (its template) with `method` (lower case) through
/// to its handler whatever it names: a peer route, or one of [`OPS_ANSWERED_HERE`]. The API's
/// test `every_route_naming_an_organization_or_an_app_relays_or_answers_here` reads it too, so
/// a route the layer skips while it names `{org}` or `{app}` fails it unless listed with why.
pub(crate) fn passes_through(method: &str, path: &str) -> bool {
    path.starts_with("/internal/")
        || OPS_ANSWERED_HERE
            .iter()
            .any(|(m, p, _)| *m == method && *p == path)
}

/// This process's own value for a vouched operator ([`OPERATOR_HEADER`]): random, never sent
/// to anyone, so only [`settle_vouch`] can have put it on a request.
fn vouch_secret() -> &'static str {
    static SECRET: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| hex::encode(calimero_identity::random::<32>()));
    &SECRET
}

/// The key the caller proved on `req`'s sealed session, if it is an identified one.
fn peer_key(req: &Request) -> Option<axum::Extension<calimero_sealed::PeerKey>> {
    let key = req.extensions().get::<calimero_sealed::PeerKey>();
    key.copied().map(axum::Extension)
}

/// Settle [`OPERATOR_HEADER`] on a request before any handler reads it: from an identified
/// peer of this cluster (a relaying node, over its attested channel and with the cluster
/// secret) it becomes [`vouch_secret`]; from anyone else it is removed.
async fn settle_vouch(node: &Node, req: &mut Request) -> Result<(), ApiError> {
    if !req.headers().contains_key(OPERATOR_HEADER) {
        return Ok(());
    }
    let key = peer_key(req);
    let from_peer = from_peer(node, req.headers(), key).await?;
    let headers = req.headers_mut();
    let _was = headers.remove(OPERATOR_HEADER);
    if from_peer {
        if let Ok(v) = axum::http::HeaderValue::from_str(vouch_secret()) {
            let _prev = headers.insert(OPERATOR_HEADER, v);
        }
    }
    Ok(())
}

/// Whether an identified peer of this cluster sent a request, whose relay headers count then;
/// `503` when that peer cannot be attested now, or this node cannot catch up with root to refuse it.
async fn from_peer(
    node: &Node,
    headers: &HeaderMap,
    key: Option<axum::Extension<calimero_sealed::PeerKey>>,
) -> Result<bool, ApiError> {
    match super::internal::request_peer(node, headers, key).await {
        Ok(_) => Ok(true),
        Err(e) if e.status == 503 => Err(e),
        Err(_) => Ok(false),
    }
}

/// Whether a relaying node vouched for the operator on this request ([`OPERATOR_HEADER`], as
/// [`settle_vouch`] left it): the operator's check (`api::operator`) takes it for the token.
pub(crate) fn operator_vouched(headers: &HeaderMap) -> bool {
    headers
        .get(OPERATOR_HEADER)
        .is_some_and(|v| super::ct_eq(v.as_bytes(), vouch_secret().as_bytes()))
}

/// What a request names, which decides who holds it.
#[derive(Clone, Copy)]
struct Subject<'a> {
    org: Option<&'a str>,
    app: Option<&'a str>,
    /// An operator's request (`/ops/*`).
    ops: bool,
}

/// [`holders_for`] once root names the voters of the organization's tenant group
/// (`Node::await_org_placed`), so a request made right after its organization is not answered
/// here and then judged as held elsewhere.
async fn placed_holders_for(node: &Node, subject: Subject<'_>) -> Option<Vec<u64>> {
    let named = match (subject.org, subject.app) {
        (Some(org), _) => Some(org.to_owned()),
        (None, Some(app)) => node.sys(|s| s.apps.records.get(app).map(|a| a.org.clone())),
        (None, None) => None,
    };
    if let Some(org) = named {
        node.await_org_placed(&org).await;
    }
    holders_for(node, subject)
}

/// The nodes to pass a request on to, in order, when this node reads the organization it names
/// remotely; `None` when it answers the request itself.
fn holders_for(node: &Node, subject: Subject<'_>) -> Option<Vec<u64>> {
    let remote = match (subject.org, subject.app) {
        (Some(org), _) => node.reads_org_remotely(org),
        (None, Some(app)) => {
            let org = node.sys(|s| s.apps.records.get(app).map(|a| a.org.clone()))?;
            node.reads_org_remotely(&org)
        }
        (None, None) => false,
    };
    remote
        .then(|| holders_now(node, subject))
        .filter(|h| !h.is_empty())
}

/// The other nodes that hold what a request names, in the order it goes to them.
fn holders_now(node: &Node, subject: Subject<'_>) -> Vec<u64> {
    if let Some(org) = subject.org {
        return node.org_holders(org);
    }
    let of = |app| {
        node.sys(|s| {
            s.apps
                .records
                .get(app)
                .map(|a| (a.org.clone(), a.replicas.clone()))
        })
    };
    let Some((org, mut holders)) = subject.app.and_then(of) else {
        return Vec::new();
    };
    holders.retain(|r| *r != node.config.node_id);
    // The record of a moved app can name only nodes that are gone: its organization's voters
    // take the operator's request too.
    if subject.ops && !holders.is_empty() {
        for id in node.org_holders(&org) {
            if !holders.contains(&id) {
                holders.push(id);
            }
        }
    }
    holders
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
    let subject = Subject {
        org,
        app,
        ops: false,
    };
    let holders = placed_holders_for(node, subject).await?;
    if headers.contains_key(RELAYED_HEADER) {
        return Some(no_copy_here());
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
        send(node, subject, holders, uri.path(), method, uri, out, body)
            .await
            .unwrap_or_else(IntoResponse::into_response),
    )
}

/// The organization a relaying node chose for this request ([`CHOSEN_ORG_HEADER`]), when an
/// identified peer of this cluster sent it ([`from_peer`]); `None` from anyone else.
pub(crate) async fn chosen_org(
    node: &Node,
    headers: &HeaderMap,
    key: Option<axum::Extension<calimero_sealed::PeerKey>>,
) -> Result<Option<String>, ApiError> {
    let named = headers.get(CHOSEN_ORG_HEADER).and_then(|v| v.to_str().ok());
    let Some(org) = named.map(str::to_owned) else {
        return Ok(None);
    };
    Ok(from_peer(node, headers, key).await?.then_some(org))
}

/// Send `req` to the first of `holders` that answers, and answer what it answered.
///
/// `vouch`: an operator's request this node judged, sent without the ops token and with
/// [`OPERATOR_HEADER`].
async fn pass_on(
    node: &Node,
    subject: Subject<'_>,
    holders: Vec<u64>,
    route: &str,
    req: Request,
    vouch: bool,
) -> Result<Response, ApiError> {
    let (parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, calimero_sealed::server::MAX_SEALED_BYTES)
        .await
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let mut headers = relayed_headers(&parts.headers);
    if vouch {
        let _token = headers.remove(reqwest::header::AUTHORIZATION);
        let _prev = headers.insert(
            reqwest::header::HeaderName::from_static(OPERATOR_HEADER),
            reqwest::header::HeaderValue::from_static("1"),
        );
    }
    send(
        node,
        subject,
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
/// (`GET`, `HEAD`, a `POST` of [`READ_ONLY_POSTS`]) tries the next holder, any other request
/// only the next past holders it never reached (`NotDelivered`: no channel, a refused
/// connection), so a write that may have applied is never sent twice. A holder that answers it has
/// no copy ran nothing: `subject`'s holders are read again, as it may have moved. Each relay is
/// counted under `route`, the request's route template (`calimero_relayed_requests_total`).
#[allow(
    clippy::too_many_arguments,
    reason = "a request's parts, where it goes and how it is counted"
)]
async fn send(
    node: &Node,
    subject: Subject<'_>,
    mut holders: Vec<u64>,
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
    let retries = method == Method::GET
        || method == Method::HEAD
        || (method == Method::POST && READ_ONLY_POSTS.contains(&route));
    let method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let wait = RELAY_TIMEOUT;
    #[cfg(feature = "testing")]
    let wait = crate::testing::relay_timeout_override(&node.config.public_url).unwrap_or(wait);
    let mut last = None;
    let mut tried = Vec::new();
    while let Some(id) = holders.iter().copied().find(|h| !tried.contains(h)) {
        tried.push(id);
        let Some(addr) = node.sys(|s| s.fleet.nodes.get(&id).map(|n| n.addr.clone())) else {
            continue;
        };
        let sent = tokio::time::timeout(
            wait,
            node.peer_relay(&addr, method.clone(), &path, headers.clone(), body.clone()),
        )
        .await;
        match sent {
            Ok(Ok(resp)) if resp.headers().contains_key(RELAYED_HEADER) => {
                node.note_relayed();
                crate::metrics::relayed(route);
                last = Some(format!("node {id} holds no copy of it"));
                let _caught_up = node.sys_fresh().await;
                holders = holders_now(node, subject);
            }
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
                if let Some(v) = holders_hint(node, id, &holders) {
                    let _prev = out.headers_mut().insert(HOLDERS_HEADER, v);
                }
                return Ok(out);
            }
            // A holder that was never reached did not run the request, so even a write goes
            // on to the next: one replica down must not fail every write relayed to its app.
            Ok(Err(e)) => {
                let delivered = e
                    .downcast_ref::<crate::node::peers::NotDelivered>()
                    .is_none();
                last = Some(e.to_string());
                if !retries && delivered {
                    break;
                }
            }
            Err(_) => {
                last = Some(format!("no answer within {wait:?}"));
                if !retries {
                    break;
                }
            }
        }
    }
    Err(ApiError::unavailable_now(&format!(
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
