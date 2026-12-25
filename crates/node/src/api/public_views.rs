//! Public views: a view the app's release marks `public_view`, run for anyone with no credentials
//! and served in the clear, outside the sealed channel and CORS, so a browser's `<img>` or a
//! download link works ([Public views](https://calimero-network.github.io/core/protocol/blobs/#public-views)).
//!
//! - `GET /apps/{app}/public/{method}?args=<url-encoded JSON>&minIndex=<n>`: a value answers as
//!   JSON, a stream as its bytes with the first file's content type. Egress either way: the
//!   release declares `bytes.egress` and the owner has it on, else `404`.
//! - Only `GET` and `HEAD`; any other method is `405`.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, Method, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde::Deserialize;
use serde_json::Value;

use super::calls::{component_failure, not_reserved};
use super::{view_stream, ExportLimits, Reach};
use crate::error::ApiError;
use crate::node::{require_caught_up, Node, ViewRequest};
use crate::types::{AppRecord, Caller};
use crate::watch::MAX_PUSHED_ANSWER_BYTES;

const MAX_PUBLIC_READS_PER_MINUTE: f64 = 600.0; // public reads one app takes from one node
const MAX_NODE_PUBLIC_READS_PER_MINUTE: f64 = 6_000.0; // public reads one node serves across every app
const PUBLIC_MAX_AGE_SECS: u32 = 60; // how long a cache may keep an answer: a switch-off reaches readers within this
const MAX_QUERY_BYTES: usize = 16 << 10; // the raw query, `args` included

const TOO_MANY_READS: &str = "TOO_MANY_READS";
const BAD_QUERY: &str = "BAD_QUERY";

/// This area's route, merged into [`super::router`]: the same answer over the sealed channel.
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new().route("/apps/{app}/public/{method}", get(public_view_read))
}

async fn public_view_read(
    State(node): State<Arc<Node>>,
    Path((app, method)): Path<(String, String)>,
    // Read from the request itself, after the checks that say nothing of the app.
    _query: Result<Query<PublicViewQuery>, QueryRejection>,
    req: Request,
) -> Result<Response, ApiError> {
    let head = req.method() == Method::HEAD;
    serve(&node, &app, &method, req.uri(), head).await
}

fn not_found() -> ApiError {
    ApiError::not_found("no such public view")
}

/// `?args=` (the view's arguments, JSON) and `?minIndex=` (an entry the view waits for) of a public view.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublicViewQuery {
    args: Option<String>,
    min_index: Option<u64>,
}

impl PublicViewQuery {
    /// The query of `uri`: at most [`MAX_QUERY_BYTES`], `args` and `minIndex` each once.
    fn of(uri: &Uri) -> Result<Self, ApiError> {
        let bad = || {
            ApiError::bad_request(
                BAD_QUERY,
                "the query is at most 16 KiB and takes args (JSON) and minIndex (a number), each once",
            )
        };
        if uri.query().is_some_and(|q| q.len() > MAX_QUERY_BYTES) {
            return Err(bad());
        }
        Query::try_from_uri(uri)
            .map(|Query(q)| q)
            .map_err(|_| bad())
    }

    /// The view's arguments and the `minIndex` it waits for.
    fn parts(self) -> Result<(Value, u64), ApiError> {
        let args = match self.args {
            Some(text) => serde_json::from_str(&text)
                .map_err(|_| ApiError::bad_request(BAD_QUERY, "args is not valid JSON"))?,
            None => Value::Null,
        };
        Ok((args, self.min_index.unwrap_or(0)))
    }
}

/// `404` unless the release declares `bytes.egress` and the owner's switch is on; `503` when the
/// app's leader cannot say, never a guess.
async fn require_egress(node: &Node, app: &AppRecord) -> Result<(), ApiError> {
    if !node.declares_bytes_egress(&app.app_id, &app.bundle) {
        return Err(not_found());
    }
    if !node.egress_open_strong(app).await? {
        return Err(not_found());
    }
    Ok(())
}

/// Tokens of the app's and the node's buckets, for a read that reaches a public view.
fn app_may_run(limits: &ExportLimits, app_id: &str) -> bool {
    limits.take("public:*", MAX_NODE_PUBLIC_READS_PER_MINUTE)
        && limits.take(&format!("public:{app_id}"), MAX_PUBLIC_READS_PER_MINUTE)
}

/// Whether a replica says the switch is on, for a node that holds none: rate-limited per app,
/// and a read that cannot be made or completed counts as off.
async fn replica_says_open(node: &Node, limits: &ExportLimits, app: &AppRecord) -> bool {
    limits.take(
        &format!("switch:{}", app.app_id),
        MAX_NODE_PUBLIC_READS_PER_MINUTE,
    ) && require_egress(node, app).await.is_ok()
}

/// The app `app_id` once this node caught up with root and the app's organization, if its release
/// declares `bytes.egress`. A node that holds no copy of the organization judges root's record.
async fn declaring(node: &Node, app_id: &str) -> Result<AppRecord, ApiError> {
    let org = node.app(app_id).await?.org;
    node.await_org_placed(&org).await;
    let app = if node.reads_org_remotely(&org) {
        require_caught_up(node.sys_fresh().await)?;
        node.app(app_id).await?
    } else {
        node.app_caught_up(app_id, None).await?
    };
    declared(node, app)
}

fn declared(node: &Node, app: AppRecord) -> Result<AppRecord, ApiError> {
    if !node.declares_bytes_egress(&app.app_id, &app.bundle) {
        return Err(not_found());
    }
    Ok(app)
}

/// Whether `app` declares `bytes.egress` and its release marks `method` a public view: a
/// refusal before this says only `404`, so no answer tells an installed app from a missing one
/// (how long it takes may, while the organization's group has no leader).
/// And whether this node caught up: one that did not says what its own copy does.
async fn marked_view(
    node: &Node,
    app_id: &str,
    method: &str,
) -> Result<(AppRecord, bool), ApiError> {
    // An app nobody has is refused here, so it costs one shared round.
    let app_id = node.app(&node.canonical_app_id(app_id)).await?.app_id;
    let (app, caught_up) = match node.gated(|| declaring(node, &app_id)).await {
        Ok(app) => (app, true),
        Err(e) if e.status == 503 => (declared(node, node.app(&app_id).await?)?, false),
        Err(e) => return Err(e),
    };
    crate::types::require_app_component(&app)?;
    // This replica may still run the release before the one the organization names.
    for bundle in [&app.bundle, &node.running_bundle(&app)] {
        let prepared = node.prepared_for(bundle).await?;
        let marked = prepared.abi.methods.get(method);
        if !marked.is_some_and(|m| m.public_view) {
            return Err(not_found());
        }
    }
    Ok((app, caught_up))
}

/// Runs the public view `method` as the anonymous caller and answers its value or its stream.
/// A refusal before the switch reads on takes no token; only then `429` and `503` can follow.
async fn serve(
    node: &Arc<Node>,
    app_id: &str,
    method: &str,
    uri: &Uri,
    head: bool,
) -> Result<Response, ApiError> {
    let too_many = || {
        ApiError::new(
            429,
            TOO_MANY_READS,
            "too many reads of public views; try again in a minute",
        )
    };
    let limits = node.api_limits.exports();
    not_reserved(method).map_err(|_| not_found())?;
    let (app, caught_up) = marked_view(node, app_id, method)
        .await
        .map_err(|_| not_found())?;
    let local = node.egress_open_here(&app);
    if local == Some(false) || (local.is_none() && !replica_says_open(node, limits, &app).await) {
        return Err(not_found());
    }
    if !app_may_run(limits, &app.app_id) {
        return Err(too_many());
    }
    require_caught_up(caught_up)?;
    if local.is_some() {
        require_egress(node, &app).await?;
    }
    let (args, min_index) = PublicViewQuery::of(uri).and_then(PublicViewQuery::parts)?;
    let a = node
        .view_streamed(&ViewRequest {
            // A strong view is the leader's own and ignores `minIndex`, which a stale read waits for.
            strong: min_index == 0,
            min_index,
            public_view: true,
            ..ViewRequest::new(app.app_id.clone(), method.to_owned(), args, Caller::Public)
        })
        .await?;
    node.egress_reads(
        &app.app_id,
        &Caller::Public,
        &Reach::default(),
        &a.opened,
        true,
    )
    .await?;
    if let Some(e) = component_failure(a.index, &a.status, &a.error, a.timeout) {
        return Err(e);
    }
    if a.stream.is_empty() {
        return json_value(&a.result);
    }
    if head {
        return view_stream::head(node, &app, &a.stream).await;
    }
    view_stream::serve(node, &app, &Caller::Public, &a.stream, true).await
}

/// A public view's value as JSON, at most [`MAX_PUSHED_ANSWER_BYTES`]; `413` over it.
fn json_value(value: &Value) -> Result<Response, ApiError> {
    let body = serde_json::to_vec(value).map_err(|_| ApiError::internal("unencodable value"))?;
    if body.len() > MAX_PUSHED_ANSWER_BYTES {
        return Err(ApiError::new(
            413,
            "TOO_LARGE",
            "the view's value is over 64 KiB",
        ));
    }
    let mut response = Body::from(body).into_response();
    let _ = response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

/// `/apps/{app}/public/{method}`'s app and method, for a path of that shape.
fn public_path(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix("/apps/")?;
    let mut parts = rest.split('/');
    let (app, public, method) = (parts.next()?, parts.next()?, parts.next()?);
    if public != "public" || parts.next().is_some() {
        return None;
    }
    (!app.is_empty() && !method.is_empty()).then(|| (app.to_owned(), method.to_owned()))
}

/// A refusal says no more than its status: whether the app or method exists is not said.
fn refusal(e: ApiError) -> Response {
    let open = [400, 413, 422, 429, 503];
    if open.contains(&e.status) {
        e.into_response()
    } else {
        not_found().into_response()
    }
}

/// What every answer on this route carries, an error too: the bytes are the app's, served on the
/// node's own origin, so never run as a page there.
fn mark(response: &mut Response) {
    let cache = if response.status().is_success() {
        HeaderValue::from_str(&format!("public, max-age={PUBLIC_MAX_AGE_SECS}"))
            .unwrap_or_else(|_| HeaderValue::from_static("no-store"))
    } else {
        HeaderValue::from_static("no-store")
    };
    let h = response.headers_mut();
    let _ = h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    let _ = h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    let _ = h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    let _ = h.insert(header::CACHE_CONTROL, cache);
}

/// Answers a `GET` or `HEAD` of a public view in the clear, outside the sealed channel and CORS;
/// a request for any other path goes on.
pub async fn layer(State(node): State<Arc<Node>>, req: Request, next: Next) -> Response {
    let Some((app, method)) = public_path(req.uri().path()) else {
        return next.run(req).await;
    };
    let mut response = match *req.method() {
        Method::GET | Method::HEAD => {
            let head = req.method() == Method::HEAD;
            // An escaped id would be decoded by the router and answered without this layer's headers.
            let served = if app.contains('%') || method.contains('%') {
                Err(not_found())
            } else {
                serve(&node, &app, &method, req.uri(), head).await
            };
            match served {
                Ok(mut response) if head => {
                    *response.body_mut() = Body::empty();
                    response
                }
                Ok(response) => response,
                Err(e) => refusal(e),
            }
        }
        _ => {
            let mut refused = ApiError::new(
                405,
                "METHOD_NOT_ALLOWED",
                "a public view is read with GET or HEAD",
            )
            .into_response();
            let _ = refused
                .headers_mut()
                .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
            refused
        }
    };
    mark(&mut response);
    response
}

#[cfg(test)]
mod tests;
