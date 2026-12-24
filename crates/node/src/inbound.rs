//! Inbound routes: plain HTTPS requests from the internet on the routes an app's release
//! declares, taken on the package's backend host and handed to the route's handler after the
//! node's checks ([Inbound routes](https://calimero-network.github.io/core/protocol/inbound/)).
//!
//! `https://{backend_label}.{apps_domain}/{app}/{route}[/{path}]`: the host names the package
//! (`app_host::backend_label`), the path the instance and the route. The layer answers there
//! before anything of the node's (sealed channel, CORS, the API router), and only there.
//!
//! Checks, cheapest first, none of them running app code or billed: the instance runs a
//! release of the host's package and declares the route, which its managers have not switched
//! off (else `404`, the same answer as for a missing route) → the cluster runs inbound routes
//! (`503`) → the HTTP method (`405`) → the node's, the instance's and the route's rates and
//! the in-flight permits (`429 RATE`) → the headers' and query's size (`431`/`414 TOO_LARGE`)
//! → the body, read within its cap and deadline (`413 TOO_LARGE`, `408`) → with `verify`, the
//! route's failed-check bucket, the secret method's answer (cached [`INBOUND_SECRET_CACHE`];
//! `503 NO_SECRET`) and the signature (`401 BAD_SIGNATURE`, `STALE_TIMESTAMP`). Only then the
//! handler runs as `Caller::Inbound`: a `call` route as a call on the app's leader, a `view`
//! route as a view on a replica, within [`INBOUND_TIMEOUT`].
//!
//! The handler's `InboundResponse` comes back with at most [`MAX_INBOUND_RESPONSE_BYTES`] of
//! body and the headers in [`RESPONSE_HEADERS`]; every answer, a refusal too, is sandboxed
//! (`content-security-policy: sandbox; default-src 'none'`, `nosniff`) and never sets a
//! cookie. Each request is counted (`metrics::inbound`) and logged for the instance's managers
//! ([`Delivery`]) by route, status, size and time: never its path, query, headers or body.

mod state;
mod verify;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use calimero_bundle::inbound::{BundleInbound, InboundMode, VerifyScheme};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use state::{Delivery, InboundState};
use state::{INBOUND_RATE_PER_INSTANCE, INBOUND_RATE_PER_NODE};

use crate::app::Status;
use crate::error::ApiError;
use crate::node::{CallRequest, Node, ViewRequest};
use crate::system::cluster_version::Feature;
use crate::types::{AppRecord, Caller};

/// The most request headers the layer reads before any check.
pub const MAX_INBOUND_HEADERS: usize = 64;
/// The most bytes of request headers, names and values together.
pub const MAX_INBOUND_HEADER_BYTES: usize = 16 * 1024;
/// The longest query.
pub const MAX_INBOUND_QUERY_BYTES: usize = 8 * 1024;
/// The most bytes of a handler's answer.
pub const MAX_INBOUND_RESPONSE_BYTES: usize = 256 * 1024;
/// How long the handler (and the secret method before it) may take, all told; senders give
/// up within seconds and retry.
pub const INBOUND_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the body may take to arrive.
pub const INBOUND_BODY_DEADLINE: Duration = Duration::from_secs(10);
/// How many values the secret method may answer: one, or two while the sender rotates.
pub const MAX_INBOUND_VERIFY_SECRETS: usize = 2;
/// The most bytes of one value the secret method answers.
pub const MAX_INBOUND_SECRET_BYTES: usize = 4 * 1024;
/// How many requests a minute may fail a route's check on one node before the rest are
/// refused unchecked: a flood of forged requests spends this, not the route's own rate.
pub const INBOUND_FAILED_CHECKS_PER_MINUTE: f64 = 60.0;
/// The response headers a handler may set.
pub const RESPONSE_HEADERS: [&str; 5] = [
    "content-type",
    "location",
    "cache-control",
    "www-authenticate",
    "retry-after",
];
pub use state::INBOUND_SECRET_CACHE;

/// A request an inbound route took, as it travels with the call or view that runs its
/// handler (`CallRequest::inbound`, `ViewRequest::inbound`): set only by this layer; peers
/// pass it along on `internal/call` and `internal/view`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InboundCall {
    pub route: String,
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    /// The raw body, base64 on the wire.
    #[serde(with = "b64")]
    pub body: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<String>,
}

mod b64 {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(bytes))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        STANDARD.decode(text).map_err(serde::de::Error::custom)
    }
}

impl InboundCall {
    /// The request as the host core hands it to the guest (`context.inbound`).
    #[must_use]
    pub fn to_host(&self) -> Arc<calimero_app_host::InboundRequest> {
        Arc::new(calimero_app_host::InboundRequest {
            route: self.route.clone(),
            method: self.method.clone(),
            path: self.path.clone(),
            query: self.query.clone(),
            headers: self.headers.clone(),
            body: self.body.clone(),
            verified: self.verified.clone(),
        })
    }
}

/// The install check of a release's routes against its ABI: each handler is an
/// `#[app::inbound]` method of the route's mode, each secret method `#[app::inbound_secret]`.
///
/// # Errors
///
/// What is wrong, naming the route.
pub fn check_marked(routes: &[BundleInbound], abi: &calimero_app_host::Abi) -> Result<(), String> {
    use calimero_app_host::MethodKind;
    for r in routes {
        let handler = abi.methods.get(&r.handler).filter(|m| m.inbound);
        let kind = match r.mode {
            InboundMode::Call => MethodKind::Call,
            InboundMode::View => MethodKind::View,
        };
        match handler {
            None => {
                return Err(format!(
                    "inbound route {:?}: handler {:?} is not an `#[app::inbound]` method",
                    r.route, r.handler
                ))
            }
            Some(m) if m.kind != kind => {
                return Err(format!(
                    "inbound route {:?}: handler {:?} is not a {} method, as the route's mode says",
                    r.route,
                    r.handler,
                    if kind == MethodKind::Call {
                        "call"
                    } else {
                        "view"
                    }
                ))
            }
            Some(_) => {}
        }
        if let Some(s) = r.verify.scheme() {
            if !abi
                .methods
                .get(s.secrets())
                .is_some_and(|m| m.inbound_secret)
            {
                return Err(format!(
                    "inbound route {:?}: verify.secrets {:?} is not an `#[app::inbound_secret]` view",
                    r.route,
                    s.secrets()
                ));
            }
        }
    }
    Ok(())
}

/// A refusal before the handler ran: its status, a stable code and a few words.
struct Refused {
    status: u16,
    code: &'static str,
    message: &'static str,
}

const fn refused(status: u16, code: &'static str, message: &'static str) -> Refused {
    Refused {
        status,
        code,
        message,
    }
}

const NOT_FOUND: Refused = refused(404, "NOT_FOUND", "no such route");

impl Refused {
    fn into_response(self) -> Response {
        ApiError::new(self.status, self.code, self.message).into_response()
    }
}

/// The outermost layer: a request on a package's backend host is answered here and never
/// reaches the node's routes, its frontends, CORS or the sealed channel.
pub async fn layer(State(node): State<Arc<Node>>, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned);
    let Some(package) = host.and_then(|h| node.backend_host_package(&h)) else {
        return next.run(req).await;
    };
    let mut response = serve(&node, &package, req).await;
    mark(&mut response);
    response
}

/// What every answer on the backend host carries: it is the app's answer on a host of the
/// platform's, so it never runs as a page there and never sets a cookie.
fn mark(response: &mut Response) {
    let h = response.headers_mut();
    let _gone = h.remove(header::SET_COOKIE);
    let _ = h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    let _ = h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if !h.contains_key(header::CACHE_CONTROL) {
        let _ = h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
}

/// `/{app}/{route}` and what follows it (empty, or from its `/`).
fn split_path(path: &str) -> Option<(&str, &str, &str)> {
    let rest = path.strip_prefix('/')?;
    let (app, rest) = rest.split_once('/')?;
    let (route, tail) = match rest.find('/') {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let plain = |s: &str| !s.is_empty() && !s.contains('%');
    (plain(app) && plain(route)).then_some((app, route, tail))
}

/// The instance and the route a request names, when the instance runs a release of
/// `package` that declares the route and its managers have it on.
fn route_of(
    node: &Node,
    package: &str,
    app_id: &str,
    route: &str,
) -> Option<(AppRecord, BundleInbound)> {
    let app_id = node.canonical_app_id(app_id);
    node.sys(|s| {
        let app = s.apps.records.get(&app_id)?;
        let at = s.running_release(app)?;
        if at.package != package || app.inbound_off.contains(route) {
            return None;
        }
        let v = s
            .packages
            .records
            .get(&at.package)?
            .versions
            .get(&at.version)?;
        let r = v.inbound.iter().find(|r| r.route == route)?;
        Some((app.clone(), r.clone()))
    })
}

async fn serve(node: &Arc<Node>, package: &str, req: Request) -> Response {
    let started = Instant::now();
    let Some((app_id, route, tail)) = split_path(req.uri().path()) else {
        return NOT_FOUND.into_response();
    };
    let Some((app, r)) = route_of(node, package, app_id, route) else {
        metrics_of(&NOT_FOUND);
        return NOT_FOUND.into_response();
    };
    let tail = tail.to_owned();
    let (answer, bytes) = match take(node, &app, &r, tail, req).await {
        Ok((response, bytes)) => {
            crate::metrics::inbound("ok", response.status().as_u16());
            (Ok(response), bytes)
        }
        Err((refusal, bytes)) => {
            metrics_of(&refusal);
            (Err(refusal), bytes)
        }
    };
    let (status, code) = match &answer {
        Ok(resp) => (resp.status().as_u16(), None),
        Err(refusal) => (refusal.status, Some(refusal.code.to_owned())),
    };
    node.inbound.deliver(
        &app.app_id,
        Delivery {
            route: r.route.clone(),
            at_ms: crate::types::now_ms(),
            status,
            code,
            bytes,
            ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        },
    );
    match answer {
        Ok(response) => response,
        Err(refusal) => {
            let allow = refusal.status == 405;
            let mut response = refusal.into_response();
            if allow {
                if let Ok(v) = HeaderValue::from_str(&r.methods.join(", ")) {
                    let _ = response.headers_mut().insert(header::ALLOW, v);
                }
            }
            response
        }
    }
}

fn metrics_of(r: &Refused) {
    crate::metrics::inbound(r.code, r.status);
}

/// The request's checks, then its handler's run: the answer, or the refusal, with the body's
/// size as far as it was read.
async fn take(
    node: &Arc<Node>,
    app: &AppRecord,
    r: &BundleInbound,
    tail: String,
    req: Request,
) -> Result<(Response, u64), (Refused, u64)> {
    let no_body = |refusal| (refusal, 0);
    if !node.feature_logged(Feature::InboundRoutes) {
        return Err(no_body(refused(
            503,
            "INBOUND_NOT_ACTIVE",
            "the cluster does not run inbound routes yet: retry later",
        )));
    }
    let method = req.method().as_str().to_owned();
    if !r.methods.iter().any(|m| *m == method) {
        return Err(no_body(refused(
            405,
            "METHOD_NOT_ALLOWED",
            "the route does not take this method",
        )));
    }
    let rate = refused(429, "RATE", "too many requests: retry later");
    let route_key = format!("route:{}:{}", app.app_id, r.route);
    let route_rate = r
        .rate
        .as_deref()
        .and_then(calimero_bundle::inbound::rate_per_minute)
        .unwrap_or(INBOUND_RATE_PER_INSTANCE);
    let limits = &node.inbound;
    if !limits.take("node", INBOUND_RATE_PER_NODE)
        || !limits.take(&format!("app:{}", app.app_id), INBOUND_RATE_PER_INSTANCE)
        || !limits.has(&route_key, route_rate)
    {
        return Err(no_body(rate));
    }
    let Some(_permits) = limits.permits(&app.app_id) else {
        return Err(no_body(rate));
    };
    let (parts, body) = req.into_parts();
    let query = parts.uri.query().unwrap_or_default().to_owned();
    if query.len() > MAX_INBOUND_QUERY_BYTES {
        return Err(no_body(refused(414, "TOO_LARGE", "the query is too long")));
    }
    let all_headers = headers_of(&parts.headers)
        .ok_or_else(|| no_body(refused(431, "TOO_LARGE", "the headers are too large")))?;
    let cap = r.body_cap();
    if parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|n| n > cap)
    {
        return Err(no_body(too_large()));
    }
    let body = read_body(body, cap).await.map_err(no_body)?;
    let size = body.len() as u64;
    let with_size = |refusal| (refusal, size);

    let verified = match r.verify.scheme() {
        None => None,
        Some(scheme) => {
            let failed_key = format!("failed:{}:{}", app.app_id, r.route);
            if !limits.has(&failed_key, INBOUND_FAILED_CHECKS_PER_MINUTE) {
                return Err(with_size(rate));
            }
            let secrets = secret(node, app, r, scheme).await.map_err(with_size)?;
            let signed = verify::Signed {
                headers: &all_headers,
                query: &query,
                body: &body,
                now_secs: crate::types::now_secs(),
            };
            if let Err(why) = verify::check(scheme, &signed, &secrets) {
                let _spent = limits.take(&failed_key, INBOUND_FAILED_CHECKS_PER_MINUTE);
                let message = match why {
                    verify::Refusal::BadSignature => "the signature does not check out",
                    verify::Refusal::StaleTimestamp => "the signature's time is too far from now",
                };
                return Err(with_size(refused(401, why.code(), message)));
            }
            Some(scheme.name().to_owned())
        }
    };
    if !limits.take(&route_key, route_rate) {
        return Err(with_size(rate));
    }
    let call = InboundCall {
        route: r.route.clone(),
        method,
        path: tail,
        query,
        // Only the headers the route lists reach the app.
        headers: all_headers
            .into_iter()
            .filter(|(k, _)| r.headers.iter().any(|h| h == k))
            .collect(),
        body,
        verified,
    };
    let ran = tokio::time::timeout(INBOUND_TIMEOUT, run(node, app, r, call)).await;
    let answer = match ran {
        Ok(Ok(value)) => response_of(&value),
        Ok(Err(e)) => return Ok((handler_failed(&e), size)),
        Err(_) => {
            return Err(with_size(refused(
                503,
                "TIMEOUT",
                "the handler did not answer in time: retry later",
            )))
        }
    };
    Ok((answer, size))
}

/// The request's headers as `(lowercase name, value)`, within [`MAX_INBOUND_HEADERS`] and
/// [`MAX_INBOUND_HEADER_BYTES`]; a value that is not text is left out.
fn headers_of(headers: &HeaderMap) -> Option<Vec<(String, String)>> {
    if headers.len() > MAX_INBOUND_HEADERS {
        return None;
    }
    let mut total = 0usize;
    let mut out = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        total = total
            .saturating_add(name.as_str().len())
            .saturating_add(value.len());
        if total > MAX_INBOUND_HEADER_BYTES {
            return None;
        }
        if let Ok(v) = value.to_str() {
            out.push((name.as_str().to_owned(), v.to_owned()));
        }
    }
    Some(out)
}

fn too_large() -> Refused {
    refused(413, "TOO_LARGE", "the body is over the route's cap")
}

/// The body, refused past `cap` bytes as they stream in, or past [`INBOUND_BODY_DEADLINE`].
async fn read_body(body: Body, cap: u64) -> Result<Vec<u8>, Refused> {
    let limit = usize::try_from(cap).unwrap_or(usize::MAX);
    match tokio::time::timeout(INBOUND_BODY_DEADLINE, axum::body::to_bytes(body, limit)).await {
        Ok(Ok(bytes)) => Ok(bytes.to_vec()),
        // Past the cap, or a stream that broke off: either way no request to run.
        Ok(Err(_)) => Err(too_large()),
        Err(_) => Err(refused(
            408,
            "BODY_TIMEOUT",
            "the body took too long to arrive",
        )),
    }
}

/// The route's secrets from its secret method, cached [`INBOUND_SECRET_CACHE`] per instance
/// and route. Any failure, an empty answer, or values past the limits is `503 NO_SECRET`:
/// the sender retries, and a request never passes without a secret.
async fn secret(
    node: &Arc<Node>,
    app: &AppRecord,
    r: &BundleInbound,
    scheme: &VerifyScheme,
) -> Result<Arc<Vec<String>>, Refused> {
    if let Some(cached) = node.inbound.cached_secret(&app.app_id, &r.route) {
        return Ok(cached);
    }
    let no_secret = refused(
        503,
        "NO_SECRET",
        "the app has no secret for this route yet: retry later",
    );
    let req = ViewRequest {
        strong: false,
        inbound: Some(InboundCall {
            route: r.route.clone(),
            method: "POST".to_owned(),
            ..InboundCall::default()
        }),
        ..ViewRequest::new(
            app.app_id.clone(),
            scheme.secrets().to_owned(),
            Value::Null,
            Caller::Inbound {
                route: r.route.clone(),
            },
        )
    };
    let answer = node.view(&req).await.map_err(|_| no_secret.clone_ref())?;
    if answer.status != Status::Ok || answer.timeout {
        return Err(no_secret);
    }
    let values: Vec<String> = match answer.result {
        Value::String(one) => vec![one],
        Value::Array(many) => many
            .into_iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<_>>()
            .ok_or_else(|| no_secret.clone_ref())?,
        _ => return Err(no_secret),
    };
    let fits = !values.is_empty()
        && values.len() <= MAX_INBOUND_VERIFY_SECRETS
        && values
            .iter()
            .all(|v| !v.is_empty() && v.len() <= MAX_INBOUND_SECRET_BYTES);
    if !fits {
        return Err(no_secret);
    }
    let values = Arc::new(values);
    node.inbound
        .cache_secret(&app.app_id, &r.route, Arc::clone(&values));
    Ok(values)
}

impl Refused {
    const fn clone_ref(&self) -> Self {
        refused(self.status, self.code, self.message)
    }
}

/// Runs the route's handler as `Caller::Inbound`: a call on the app's leader, or a view on a
/// replica. Its JSON answer, or why it did not answer.
async fn run(
    node: &Arc<Node>,
    app: &AppRecord,
    r: &BundleInbound,
    call: InboundCall,
) -> Result<Value, ApiError> {
    let caller = Caller::Inbound {
        route: r.route.clone(),
    };
    match r.mode {
        InboundMode::Call => {
            let req = CallRequest {
                inbound: Some(call),
                ..CallRequest::new(app.app_id.clone(), r.handler.clone(), Value::Null, caller)
            };
            let a = node.call_component(&req).await?;
            match a.status {
                Status::Ok => Ok(a.result),
                status => Err(failure(status, &a.error)),
            }
        }
        InboundMode::View => {
            let req = ViewRequest {
                strong: false,
                inbound: Some(call),
                ..ViewRequest::new(app.app_id.clone(), r.handler.clone(), Value::Null, caller)
            };
            let a = node.view(&req).await?;
            if a.timeout {
                return Err(crate::node::timeout_error());
            }
            match a.status {
                Status::Ok => Ok(a.result),
                status => Err(failure(status, &a.error)),
            }
        }
    }
}

fn failure(status: Status, error: &Value) -> ApiError {
    match status {
        Status::AppError => ApiError::new(500, "APP_ERROR", "the handler failed")
            .with_details(serde_json::json!({ "code": error["code"] })),
        _ => ApiError::new(500, "TRAP", "the handler trapped"),
    }
}

/// A handler that did not answer: its error as the node words it; the app's own message
/// and fields stay in the app.
fn handler_failed(e: &ApiError) -> Response {
    ApiError::new(e.status, &e.code, &e.message).into_response()
}

/// The handler's `InboundResponse` (`{"status", "headers": [[name, value]], "body": base64}`)
/// as the answer: a status from 200 to 599, the headers in [`RESPONSE_HEADERS`] only, a body
/// of at most [`MAX_INBOUND_RESPONSE_BYTES`]; anything else is `502 BAD_RESPONSE`.
fn response_of(value: &Value) -> Response {
    let bad = || {
        ApiError::new(
            502,
            "BAD_RESPONSE",
            "the handler's answer is not an InboundResponse within the limits",
        )
        .into_response()
    };
    let Some(status) = value["status"]
        .as_u64()
        .and_then(|s| u16::try_from(s).ok())
        .filter(|s| (200..=599).contains(s))
        .and_then(|s| StatusCode::from_u16(s).ok())
    else {
        return bad();
    };
    let body = match &value["body"] {
        Value::Null => Vec::new(),
        Value::String(b) => match STANDARD.decode(b) {
            Ok(body) if body.len() <= MAX_INBOUND_RESPONSE_BYTES => body,
            _ => return bad(),
        },
        _ => return bad(),
    };
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = value["headers"].as_array().map_or(&[][..], Vec::as_slice);
    for pair in headers {
        let (Some(name), Some(v)) = (pair[0].as_str(), pair[1].as_str()) else {
            return bad();
        };
        let name = name.to_ascii_lowercase();
        if !RESPONSE_HEADERS.contains(&name.as_str()) {
            continue;
        }
        let (Ok(name), Ok(v)) = (
            header::HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(v),
        ) else {
            return bad();
        };
        let _ = response.headers_mut().insert(name, v);
    }
    response
}

#[cfg(test)]
mod tests;
