//! Egress per app: the bytes this node sends on an app's behalf, for billing
//! (`calimero_app_egress_bytes_total`, `calimero_app_outbound_bytes_total`).
//!
//! `calimero_app_egress_bytes_total{via,status}` counts response body bytes as
//! the node hands them to the connection (a body's frames as they are polled,
//! never a declared length; a large frame in slices of 64 KiB (`MAX_SLICE`), so an
//! abandoned download counts about what was written), error responses included
//! (an unauthenticated caller's `4xx` too: the layer runs before auth), by the
//! class of the response's status (`2xx`, `3xx`, `4xx`, `5xx`; an informational
//! status counts as `2xx`, one past 599 as `5xx`), so billing can exclude error
//! answers. `via` is where they went:
//!
//! - `api`: answers on the app's routes, `/apps/{app}` and below ([`via_of`]),
//!   that are not one of the others: calls, views, runs, settings.
//! - `events`: the app's event streams (`/apps/{app}/events`, its presence stream,
//!   a pipeline run's events), counted as each event goes out.
//! - `blobs`: downloads of the app's blobs and sealed files (`GET` of
//!   `/apps/{app}/blobs/{id}` and `/apps/{app}/files/{id}/segments/{k}`); a
//!   file's metadata, an upload's or a deletion's answer is `api`.
//! - `frontend`: the pages the node serves on an app host (`app_host`), under the
//!   instance, deployment or package [`frontend_payer`] finds in the request. What
//!   that amounts to, as browsers load the pages (`/d/{id}/` redirects to the
//!   entry page with `?deployment=`):
//!   - on a deployment's own host every page counts to the deployment (`app` = the
//!     deployment's id, `org` empty, `developer` the deployment's owner);
//!   - on the package's shared host the entry page reached with `?deployment=`
//!     counts to the deployment, and the rest counts to the package (`app` =
//!     `package:{name}`, `org` empty, `developer` the account that installed it):
//!     that page's assets (no query, and `Referrer-Policy: no-referrer`), and every
//!     page of an instance link after its redirect;
//!   - the `/app/{app}/` and `/d/{id}/` links themselves only answer a redirect
//!     (or a 404), whose empty body counts to the instance or deployment they
//!     name; the redirect to `/{version}/...` does not carry the instance, so an
//!     instance's series only ever holds those redirects.
//! - `outbound`: the request bodies the app's runs sent out to the internet, by
//!   the class of the host's answer; one the host never answered counts as `5xx`.
//!   A run of an app this node's state does not know is not metered.
//!
//! The layer sits on the router, inside the sealed envelope: a sealed request
//! counts its answer's plaintext once, never the envelope around it, which the
//! router does not see. Only the node a client asked counts: what peers send each
//! other for it (`/internal/*`: forwarded calls, views, event streams, blobs,
//! Raft) is not the app's egress, nor are the node's own routes (attestation,
//! health, ops). A request for an app this node's system state does not know is
//! not counted.
//!
//! `calimero_app_outbound_bytes_total{direction}` counts the body bytes of the
//! app's outbound requests, `sent` (all, answered or not) and `received` (before
//! redaction): `calimero_outbound::OutboundBytes`.
//!
//! An app's series last while the cluster knows the app (a deployment's, a
//! package's, while it exists), not only while this node hosts it: a node that
//! hosts no replica of an app still answers its clients ([`Usage::retain_egress`]).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{MatchedPath, RawPathParams, Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use calimero_outbound::OutboundBytes;

use super::{escape, lock, Billed, Usage};
use crate::node::Node;
use crate::system::{Deployer, Deployment, SystemState};

/// Where an app's response bytes went, for `calimero_app_egress_bytes_total{via}`
/// (`outbound` is counted apart, by the outbound transport).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    Api,
    Events,
    Blobs,
    Frontend,
}

impl Via {
    const ALL: [Self; 4] = [Self::Api, Self::Events, Self::Blobs, Self::Frontend];

    const fn label(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Events => "events",
            Self::Blobs => "blobs",
            Self::Frontend => "frontend",
        }
    }
}

/// The status classes, in the order a series' cells are kept.
const CLASSES: [&str; 4] = ["2xx", "3xx", "4xx", "5xx"];

/// `status`'s place in [`CLASSES`].
const fn class(status: u16) -> usize {
    match status {
        0..=299 => 0,
        300..=399 => 1,
        400..=499 => 2,
        _ => 3,
    }
}

/// One app's (or deployment's, or package's) egress on this node.
#[derive(Default)]
pub(super) struct AppEgress {
    billed: Billed,
    /// Response body bytes by [`Via`] and status class; a cell exists once a
    /// response was counted in it, so a series shows a `0` for an empty one.
    http: [[Option<Arc<AtomicU64>>; CLASSES.len()]; Via::ALL.len()],
    /// The bytes its runs' outbound requests sent and received.
    outbound: Option<Arc<OutboundBytes>>,
}

impl Usage {
    /// `key`'s egress under `billed`; a payer or developer change starts over,
    /// as `Usage::entry` does.
    fn egress_entry<'a>(
        apps: &'a mut HashMap<String, AppEgress>,
        key: &str,
        billed: &Billed,
    ) -> &'a mut AppEgress {
        let egress = apps.entry(key.to_owned()).or_default();
        if egress.billed != *billed {
            *egress = AppEgress {
                billed: billed.clone(),
                ..AppEgress::default()
            };
        }
        egress
    }

    /// The counter of the response bytes `app` sends `via`, answered `status`.
    #[must_use]
    pub fn egress(&self, app: &str, billed: &Billed, via: Via, status: u16) -> Arc<AtomicU64> {
        let mut apps = lock(&self.egress);
        let cell =
            &mut Self::egress_entry(&mut apps, app, billed).http[via as usize][class(status)];
        Arc::clone(cell.get_or_insert_with(Arc::default))
    }

    /// The counters of `app`'s outbound bytes, for its run's client.
    #[must_use]
    pub fn outbound_bytes(&self, app: &str, billed: &Billed) -> Arc<OutboundBytes> {
        let mut apps = lock(&self.egress);
        let entry = Self::egress_entry(&mut apps, app, billed);
        Arc::clone(entry.outbound.get_or_insert_with(Arc::default))
    }

    /// Drop the egress series of every key `known` does not name.
    pub fn retain_egress(&self, known: impl Fn(&str) -> bool) {
        lock(&self.egress).retain(|key, _| known(key));
    }

    /// Append `calimero_app_egress_bytes_total` and
    /// `calimero_app_outbound_bytes_total`.
    pub fn render_egress(&self, out: &mut String) {
        let apps = lock(&self.egress);
        let mut rows: Vec<(&String, &AppEgress)> = apps.iter().collect();
        rows.sort_unstable_by(|a, b| a.0.cmp(b.0));
        let labels = |app: &str, e: &AppEgress| {
            format!(
                "app=\"{}\",org=\"{}\",developer=\"{}\"",
                escape(app),
                escape(&e.billed.payer),
                escape(&e.billed.developer)
            )
        };
        let name = "calimero_app_egress_bytes_total";
        let _r = writeln!(
            out,
            "# HELP {name} Body bytes this node sent for an app, by where they went (api, events, blobs, frontend, outbound) and status class.\n# TYPE {name} counter"
        );
        for (app, e) in &rows {
            let labels = labels(app, e);
            for via in Via::ALL {
                for (i, cell) in e.http[via as usize].iter().enumerate() {
                    if let Some(n) = cell {
                        let _r = writeln!(
                            out,
                            "{name}{{{labels},via=\"{}\",status=\"{}\"}} {}",
                            via.label(),
                            CLASSES[i],
                            n.load(Ordering::Relaxed)
                        );
                    }
                }
            }
            let Some(o) = &e.outbound else { continue };
            let mut sent = o.sent_answered();
            sent[3] = sent[3].saturating_add(o.sent_unanswered());
            for (i, n) in sent.iter().enumerate().filter(|(_, n)| **n > 0) {
                let _r = writeln!(
                    out,
                    "{name}{{{labels},via=\"outbound\",status=\"{}\"}} {n}",
                    CLASSES[i]
                );
            }
        }
        let name = "calimero_app_outbound_bytes_total";
        let _r = writeln!(
            out,
            "# HELP {name} Body bytes of an app's outbound HTTPS requests on this node: sent, and received before redaction.\n# TYPE {name} counter"
        );
        for (app, e) in &rows {
            let Some(o) = &e.outbound else { continue };
            let sent = o
                .sent_answered()
                .iter()
                .fold(o.sent_unanswered(), |a, n| a.saturating_add(*n));
            for (direction, n) in [("sent", sent), ("received", o.received())] {
                if n > 0 {
                    let _r = writeln!(
                        out,
                        "{name}{{{},direction=\"{direction}\"}} {n}",
                        labels(app, e)
                    );
                }
            }
        }
    }
}

/// Whether `key` is an egress series the cluster still knows: an app, a
/// deployment, or `package:{name}` of an installed package.
#[must_use]
pub fn known(s: &SystemState, key: &str) -> bool {
    match key.strip_prefix(PACKAGE) {
        Some(package) => s.packages.contains_key(package),
        None => s.apps.contains_key(key) || s.deployments.contains_key(key),
    }
}

/// The prefix of a package's frontend series: `:` is in no app or deployment id.
const PACKAGE: &str = "package:";

/// Where an answer on the app route `route` (a template, `/apps/{app}/...`) to a
/// `method` request goes; `None` off the app's routes.
#[must_use]
pub fn via_of(method: &Method, route: &str) -> Option<Via> {
    let tail = route.strip_prefix("/apps/{app}")?;
    if !tail.is_empty() && !tail.starts_with('/') {
        return None;
    }
    let download = method == Method::GET || method == Method::HEAD;
    Some(match tail {
        "/events" | "/presence/stream" | "/pipeline-runs/{run}/events" => Via::Events,
        "/blobs/{id}" | "/files/{id}/segments/{k}" if download => Via::Blobs,
        _ => Via::Api,
    })
}

/// The most a [`Counted`] body hands out at once: a larger data frame goes out in
/// slices of this size, each counted as hyper polls it, so a download the client
/// abandons counts about what was written for it, not the whole blob a handler
/// answered in one frame.
const MAX_SLICE: usize = 64 * 1024;

/// A response body that adds each data frame's length to a counter as it goes
/// out, in slices of at most [`MAX_SLICE`], and says what its inner body says of
/// its size (plus the slices it holds).
struct Counted {
    inner: Body,
    /// What is left of the data frame being handed out.
    rest: Bytes,
    bytes: Arc<AtomicU64>,
}

impl HttpBody for Counted {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        if this.rest.is_empty() {
            match Pin::new(&mut this.inner).poll_frame(cx) {
                Poll::Ready(Some(Ok(frame))) => match frame.into_data() {
                    Ok(data) => this.rest = data,
                    Err(frame) => return Poll::Ready(Some(Ok(frame))),
                },
                other => return other,
            }
        }
        // Zero-copy: the slice and the rest share the frame's buffer.
        let slice = this.rest.split_to(this.rest.len().min(MAX_SLICE));
        let _before = this.bytes.fetch_add(slice.len() as u64, Ordering::Relaxed);
        Poll::Ready(Some(Ok(http_body::Frame::data(slice))))
    }

    fn is_end_stream(&self) -> bool {
        self.rest.is_empty() && self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        let inner = self.inner.size_hint();
        let rest = self.rest.len() as u64;
        let mut hint = http_body::SizeHint::new();
        hint.set_lower(inner.lower().saturating_add(rest));
        if let Some(upper) = inner.upper() {
            hint.set_upper(upper.saturating_add(rest));
        }
        hint
    }
}

/// `response`, its body's bytes counted in `bytes` as they go out.
#[must_use]
pub fn counted(response: Response, bytes: Arc<AtomicU64>) -> Response {
    response.map(|inner| {
        Body::new(Counted {
            inner,
            rest: Bytes::new(),
            bytes,
        })
    })
}

/// The layer on the router's app routes: count each answer's body bytes for the
/// app its path names ([`via_of`]).
pub async fn meter(
    State(node): State<Arc<Node>>,
    route: MatchedPath,
    params: RawPathParams,
    request: Request,
    next: Next,
) -> Response {
    let via = via_of(request.method(), route.as_str());
    let named = params
        .iter()
        .find(|(name, _)| *name == "app")
        .map(|(_, value)| value.to_owned());
    let (Some(via), Some(named)) = (via, named) else {
        return next.run(request).await;
    };
    let app = node.canonical_app_id(&named);
    let Some(billed) = node.sys(|s| s.apps.get(&app).map(|a| Billed::of(s, a))) else {
        return next.run(request).await;
    };
    let response = next.run(request).await;
    let bytes = node
        .usage
        .egress(&app, &billed, via, response.status().as_u16());
    counted(response, bytes)
}

/// Who a page served for `package` (on a deployment's host when `deployment`) at
/// `path` with `query` is counted under: the series key and who it is billed to.
/// The instance a `/app/{app}/` path names; else the deployment the host names,
/// a `/d/{id}/` path names, or a `deployment` query names (the entry a deployment
/// link lands on), when it offers the package; else the package. `None` for a
/// package the state no longer has.
#[must_use]
pub fn frontend_payer(
    node: &Node,
    package: &str,
    deployment: Option<&str>,
    path: &str,
    query: &str,
) -> Option<(String, Billed)> {
    let rest = path.trim_start_matches('/');
    let instance = rest
        .strip_prefix("app/")
        .map(|t| node.canonical_app_id(t.split('/').next().unwrap_or(t)));
    let named = deployment
        .map(str::to_owned)
        .or_else(|| {
            rest.strip_prefix("d/")
                .and_then(|t| t.split('/').next())
                .map(str::to_owned)
        })
        .or_else(|| {
            query
                .split('&')
                .find_map(|kv| kv.strip_prefix("deployment="))
                .map(str::to_owned)
        });
    node.sys(|s| {
        if let Some(a) = instance.as_deref().and_then(|i| s.apps.get(i)) {
            return Some((a.app_id.clone(), Billed::of(s, a)));
        }
        let offering = named
            .as_deref()
            .and_then(|id| s.deployments.get(id))
            .filter(|d| d.apps.values().any(|o| o.package == package));
        if let Some(d) = offering {
            return Some((
                d.id.clone(),
                Billed {
                    payer: String::new(),
                    developer: deployer(d),
                },
            ));
        }
        let p = s.packages.get(package)?;
        Some((
            format!("{PACKAGE}{package}"),
            Billed {
                payer: String::new(),
                developer: super::account_payer(&p.owner),
            },
        ))
    })
}

/// A deployment's owner, as `usage::developer` names one.
fn deployer(d: &Deployment) -> String {
    match &d.owner {
        Deployer::Org(org) => org.clone(),
        Deployer::Account(account) => super::account_payer(account),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn billed(payer: &str, developer: &str) -> Billed {
        Billed {
            payer: payer.to_owned(),
            developer: developer.to_owned(),
        }
    }

    fn rendered(u: &Usage) -> String {
        let mut out = String::new();
        u.render_egress(&mut out);
        out
    }

    #[test]
    fn app_routes_are_metered_by_where_their_answer_goes_and_others_are_not() {
        let get = Method::GET;
        assert_eq!(via_of(&Method::POST, "/apps/{app}/intents"), Some(Via::Api));
        assert_eq!(via_of(&Method::POST, "/apps/{app}/views"), Some(Via::Api));
        assert_eq!(via_of(&get, "/apps/{app}"), Some(Via::Api));
        assert_eq!(via_of(&get, "/apps/{app}/events"), Some(Via::Events));
        assert_eq!(
            via_of(&get, "/apps/{app}/presence/stream"),
            Some(Via::Events)
        );
        assert_eq!(
            via_of(&get, "/apps/{app}/pipeline-runs/{run}/events"),
            Some(Via::Events)
        );
        assert_eq!(via_of(&get, "/apps/{app}/blobs/{id}"), Some(Via::Blobs));
        assert_eq!(
            via_of(&get, "/apps/{app}/files/{id}/segments/{k}"),
            Some(Via::Blobs)
        );
        assert_eq!(via_of(&get, "/apps/{app}/files/{id}"), Some(Via::Api));
        // Forgetting a blob or uploading one sends a small answer, not the blob.
        assert_eq!(
            via_of(&Method::DELETE, "/apps/{app}/blobs/{id}"),
            Some(Via::Api)
        );
        assert_eq!(via_of(&Method::POST, "/apps/{app}/blobs"), Some(Via::Api));
        for route in [
            "/apps",
            "/apps/{app}x",
            "/internal/events",
            "/internal/blob/get",
            "/internal/view",
            "/internal/raft",
            "/ops/apps/{app}/replicas",
            "/attestation",
            "/health",
            "/deployments/{id}/apps/{app}",
        ] {
            assert_eq!(via_of(&get, route), None, "{route}");
        }
    }

    #[test]
    fn every_app_route_the_router_serves_is_metered() {
        let source = include_str!("../api.rs");
        let router = &source[source.find("pub fn router(").unwrap_or(0)..];
        let areas = crate::api::AREA_SOURCES
            .iter()
            .map(|(_, src)| &src[src.find("fn routes()").unwrap_or(0)..]);
        let templates: Vec<&str> = std::iter::once(router)
            .chain(areas)
            .flat_map(|r| r.split(".route(").skip(1))
            .filter_map(|r| r.trim_start().strip_prefix('"')?.split('"').next())
            .collect();
        let app_routes: Vec<_> = templates
            .iter()
            .filter(|t| t.starts_with("/apps/{app}"))
            .collect();
        assert!(app_routes.len() > 30, "{app_routes:?}");
        for t in app_routes {
            assert!(via_of(&Method::GET, t).is_some(), "{t}");
        }
    }

    #[test]
    fn egress_renders_per_via_and_status_and_outbound_per_direction() {
        let u = Usage::default();
        let b = billed("org1", "dev1");
        let _a = u
            .egress("app1", &b, Via::Api, 200)
            .fetch_add(120, Ordering::Relaxed);
        let _e = u
            .egress("app1", &b, Via::Api, 404)
            .fetch_add(30, Ordering::Relaxed);
        // A response with no body still shows its series.
        let _f = u.egress("app1", &b, Via::Frontend, 304);
        let o = u.outbound_bytes("app1", &b);
        let text = rendered(&u);
        for line in [
            "calimero_app_egress_bytes_total{app=\"app1\",org=\"org1\",developer=\"dev1\",via=\"api\",status=\"2xx\"} 120",
            "calimero_app_egress_bytes_total{app=\"app1\",org=\"org1\",developer=\"dev1\",via=\"api\",status=\"4xx\"} 30",
            "calimero_app_egress_bytes_total{app=\"app1\",org=\"org1\",developer=\"dev1\",via=\"frontend\",status=\"3xx\"} 0",
            "# TYPE calimero_app_outbound_bytes_total counter",
        ] {
            assert!(text.lines().any(|l| l == line), "no `{line}` in\n{text}");
        }
        assert!(
            !text.contains("via=\"outbound\""),
            "nothing sent yet\n{text}"
        );
        assert!(!text.contains("direction="), "{text}");
        drop(o);
    }

    #[test]
    fn a_new_payer_starts_the_egress_from_zero_and_unknown_keys_go() {
        let u = Usage::default();
        let _a = u
            .egress("app1", &billed("alice", "alice"), Via::Api, 200)
            .fetch_add(5, Ordering::Relaxed);
        let _b = u
            .egress("app1", &billed("bob", "bob"), Via::Api, 200)
            .fetch_add(7, Ordering::Relaxed);
        let _c = u.egress("gone", &billed("o", "o"), Via::Blobs, 200);
        u.retain_egress(|k| k == "app1");
        let text = rendered(&u);
        assert!(text.contains(
            "calimero_app_egress_bytes_total{app=\"app1\",org=\"bob\",developer=\"bob\",via=\"api\",status=\"2xx\"} 7"
        ), "{text}");
        assert!(!text.contains("alice"), "{text}");
        assert!(!text.contains("gone"), "{text}");
    }

    #[test]
    fn statuses_fall_in_their_class() {
        assert_eq!(CLASSES[class(101)], "2xx");
        assert_eq!(CLASSES[class(204)], "2xx");
        assert_eq!(CLASSES[class(302)], "3xx");
        assert_eq!(CLASSES[class(429)], "4xx");
        assert_eq!(CLASSES[class(503)], "5xx");
        assert_eq!(CLASSES[class(999)], "5xx");
    }

    /// The body counts what goes out, not what it declares, and keeps its size
    /// hint (the route metrics read it).
    #[tokio::test]
    async fn a_counted_body_counts_the_frames_it_hands_out() {
        use futures_util::stream;
        let bytes = Arc::new(AtomicU64::new(0));
        let sized = counted(Response::new(Body::from("hello")), Arc::clone(&bytes));
        assert_eq!(sized.body().size_hint().exact(), Some(5));
        assert_eq!(bytes.load(Ordering::Relaxed), 0, "nothing went out yet");
        let _all = axum::body::to_bytes(sized.into_body(), usize::MAX).await;
        assert_eq!(bytes.load(Ordering::Relaxed), 5);
        let frames: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"data: 1\n\n")),
            Ok(Bytes::from_static(b"data: 22\n\n")),
        ];
        let streamed = counted(
            Response::new(Body::from_stream(stream::iter(frames))),
            Arc::clone(&bytes),
        );
        let _all = axum::body::to_bytes(streamed.into_body(), usize::MAX).await;
        assert_eq!(bytes.load(Ordering::Relaxed), 5 + 9 + 10);
    }

    /// A blob answered in one frame goes out in slices, each counted as it is
    /// handed out: a client gone after the first slice was billed for that one, not
    /// the blob. The size hint still says the whole length until it is out.
    #[tokio::test]
    async fn a_large_frame_is_counted_slice_by_slice() {
        const MIB: usize = 1024 * 1024;
        let bytes = Arc::new(AtomicU64::new(0));
        let mut body = counted(
            Response::new(Body::from(vec![7_u8; MIB])),
            Arc::clone(&bytes),
        )
        .into_body();
        assert_eq!(body.size_hint().exact(), Some(MIB as u64));
        let first = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
        let first = first
            .and_then(Result::ok)
            .and_then(|f| f.into_data().ok())
            .map(|d| d.len());
        assert_eq!(first, Some(MAX_SLICE));
        assert_eq!(bytes.load(Ordering::Relaxed), MAX_SLICE as u64);
        assert_eq!(body.size_hint().exact(), Some((MIB - MAX_SLICE) as u64));
        assert!(!body.is_end_stream());
        let rest = axum::body::to_bytes(body, usize::MAX)
            .await
            .map(|b| b.len());
        assert_eq!(rest.ok(), Some(MIB - MAX_SLICE));
        assert_eq!(bytes.load(Ordering::Relaxed), MIB as u64);
    }
}
