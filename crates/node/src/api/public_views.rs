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
use super::{view_stream, ExportLimits};
use crate::error::ApiError;
use crate::node::{Node, ViewRequest};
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
    let state = node.bytes_egress_strong(app, false).await?;
    if !node.egress_open(&app.app_id, &app.bundle, state.on_under()) {
        return Err(not_found());
    }
    Ok(())
}

/// Tokens of the app's and the node's buckets, for a read that reaches a public view.
fn app_may_run(limits: &ExportLimits, app_id: &str) -> bool {
    limits.take("public:*", MAX_NODE_PUBLIC_READS_PER_MINUTE)
        && limits.take(&format!("public:{app_id}"), MAX_PUBLIC_READS_PER_MINUTE)
}

/// Whether a replica says the switch is on, for a node that holds none: at most
/// [`MAX_NODE_PUBLIC_READS_PER_MINUTE`] such reads a minute per app, so one app's flood leaves
/// the others alone, and a read that cannot be made or completed counts as off.
async fn replica_says_open(node: &Node, limits: &ExportLimits, app: &AppRecord) -> bool {
    limits.take(
        &format!("switch:{}", app.app_id),
        MAX_NODE_PUBLIC_READS_PER_MINUTE,
    ) && require_egress(node, app).await.is_ok()
}

/// Whether `app` declares `bytes.egress` and its release marks `method` a public view: a
/// refusal before this says only `404`, so nothing tells an installed app from a missing one.
async fn marked_view(node: &Node, app_id: &str, method: &str) -> Result<AppRecord, ApiError> {
    let app = node.app(&node.canonical_app_id(app_id)).await?;
    app.require_app_component()?;
    if !node.declares_bytes_egress(&app.app_id, &app.bundle) {
        return Err(not_found());
    }
    let prepared = node.prepared_for(&node.running_bundle(&app)).await?;
    if !prepared
        .abi
        .methods
        .get(method)
        .is_some_and(|m| m.public_view)
    {
        return Err(not_found());
    }
    Ok(app)
}

/// Runs the public view `method` as the anonymous caller and answers its value or its stream.
/// Anything short of a declaring app, a marked method and the switch on is `404` and takes no
/// token: as this node's replica holds it, or, with none here, as a replica says. Only then the
/// leader confirms it, and `429` and `503` can follow.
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
    let app = marked_view(node, app_id, method)
        .await
        .map_err(|_| not_found())?;
    let local = node.egress_open_here(&app);
    if local == Some(false) || (local.is_none() && !replica_says_open(node, limits, &app).await) {
        return Err(not_found());
    }
    if !app_may_run(limits, &app.app_id) {
        return Err(too_many());
    }
    if local.is_some() {
        require_egress(node, &app).await?;
    }
    let (args, min_index) = PublicViewQuery::of(uri).and_then(PublicViewQuery::parts)?;
    let a = node
        .view_streamed(&ViewRequest {
            app_id: app.app_id.clone(),
            method: method.to_owned(),
            args,
            caller: Caller::Public,
            // A strong view is the leader's own and ignores `minIndex`, which a stale read waits for.
            strong: min_index == 0,
            min_index,
            via: None,
            action: None,
            public_view: true,
        })
        .await?;
    node.egress_reads(&app.app_id, &Caller::Public, false, &a.opened, true)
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
            // An app id or a method name never needs escaping, and the router would decode one
            // and answer without this layer's headers: an escaped one is refused here.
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
mod tests {
    use super::*;

    #[test]
    fn only_a_public_views_path_is_taken_in_the_clear() {
        assert_eq!(
            public_path("/apps/a1/public/stream"),
            Some(("a1".to_owned(), "stream".to_owned()))
        );
        for other in [
            "/apps/a1/public",
            "/apps/a1/public/",
            "/apps/a1/public/x/y",
            "/apps/a1/views/x",
            "/apps/a1/files/ab/public",
            "/auth/me",
        ] {
            assert_eq!(public_path(other), None, "{other}");
        }
    }

    #[test]
    fn an_escaped_path_is_this_routes_and_the_layer_refuses_it() {
        for escaped in ["/apps/my%20app/public/x", "/apps/a1/public/public%50arts"] {
            assert!(public_path(escaped).is_some(), "{escaped}");
        }
    }

    #[test]
    fn a_value_at_the_cap_is_served_and_one_byte_over_is_refused() {
        let fits = Value::String("a".repeat(MAX_PUSHED_ANSWER_BYTES - 2));
        assert_eq!(json_value(&fits).unwrap().status(), 200);
        let over = Value::String("a".repeat(MAX_PUSHED_ANSWER_BYTES - 1));
        let e = json_value(&over).unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (413, "TOO_LARGE"));
        assert_eq!(refusal(e).status(), 413);
    }

    fn parsed(q: &str) -> Result<(Value, u64), String> {
        let uri: Uri = format!("/apps/a/public/m{q}").parse().unwrap();
        PublicViewQuery::of(&uri)
            .and_then(PublicViewQuery::parts)
            .map_err(|e| e.code)
    }

    #[test]
    fn the_query_is_json_args_and_a_min_index_and_nothing_else() {
        let got = parsed("?args=%7B%22id%22%3A%22ab%22%7D&minIndex=7").unwrap();
        assert_eq!(got, (serde_json::json!({ "id": "ab" }), 7));
        assert_eq!(parsed("").unwrap(), (Value::Null, 0));
        for bad in [
            "?args=not-json",
            "?args=1&args=2",
            "?minIndex=x",
            "?minIndex=-1",
            "?other=1",
        ] {
            assert_eq!(parsed(bad).unwrap_err(), BAD_QUERY, "{bad}");
        }
        let long = format!("?args=%22{}%22", "a".repeat(MAX_QUERY_BYTES));
        assert_eq!(parsed(&long).unwrap_err(), BAD_QUERY);
    }

    #[test]
    fn every_refusal_carries_the_sandbox_headers() {
        let over = Value::String("a".repeat(MAX_PUSHED_ANSWER_BYTES));
        let too_large = json_value(&over).unwrap_err();
        let too_many = ApiError::new(429, TOO_MANY_READS, "x");
        for e in [too_large, too_many, not_found(), ApiError::unavailable("x")] {
            let mut response = refusal(e);
            mark(&mut response);
            let h = response.headers();
            assert_eq!(
                h[header::CONTENT_SECURITY_POLICY],
                "sandbox; default-src 'none'"
            );
            assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        }
    }

    #[test]
    fn a_refusal_keeps_its_status_only_where_it_says_nothing_about_the_app() {
        for (status, kept) in [
            (400, true),
            (429, true),
            (503, true),
            (404, true),
            (401, false),
        ] {
            let got = refusal(ApiError::new(status, "X", "x")).status().as_u16();
            assert_eq!(got == status, kept, "{status}");
        }
    }
}
