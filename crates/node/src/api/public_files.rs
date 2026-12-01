//! Public files: a file an app's run asked to make readable by anyone, which a person (the
//! instance's owner or an admin of its organization) approved with a passkey
//! ([Public files](https://calimero-network.github.io/core/protocol/blobs/#public-files)).
//!
//! - `GET /apps/{app}/files/{id}/public`: anyone reads an approved file, sealed or in the
//!   clear (a browser's `<img>`), with its content type; any other file answers `404`.
//! - `POST /apps/{app}/files/{id}/public`: the owner or an admin approves a pending request,
//!   with a passkey (`412 CONFIRM_REQUIRED` first).
//! - `DELETE /apps/{app}/files/{id}/public`: they make it private again, no passkey.
//! - `GET /apps/{app}/files/public`: they list the requests and the approved files.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::files::Logged;
use super::{consent, holder, manages_app, parse_blob_id, ApiResult, ConfirmOnlyBody};
use crate::app::PublicRow;
use crate::app::Status;
use crate::error::ApiError;
use crate::node::{CallRequest, Node};
use crate::system::cluster_version::Feature;
use crate::types::{AppRecord, Executor};

/// Public reads one app's files may take from one node per minute.
const MAX_PUBLIC_READS_PER_MINUTE: f64 = 600.0;
/// Public reads one node serves per minute across every app.
const MAX_NODE_PUBLIC_READS_PER_MINUTE: f64 = 6_000.0;
/// How long a browser or a cache may keep a public file before asking again: making a file
/// private reaches readers within this.
const PUBLIC_MAX_AGE_SECS: u32 = 60;

const TOO_MANY_READS: &str = "TOO_MANY_READS";
const PUBLIC_NOT_DECLARED: &str = "PUBLIC_NOT_DECLARED";

/// What `GET /apps/{app}/files/public` answers.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PublicFiles {
    files: Vec<PublicRow>,
}

fn not_found() -> ApiError {
    ApiError::not_found("no such public file in this app")
}

/// The app, when it is a component's and the cluster serves public files.
async fn component_app(node: &Node, app_id: &str) -> Result<AppRecord, ApiError> {
    node.require_features(&[Feature::PublicFiles]).await?;
    let app = node.app(&node.canonical_app_id(app_id)).await?;
    if app.executor != Executor::Component {
        return Err(ApiError::new(
            409,
            "NOT_SUPPORTED",
            "only a component app holds files",
        ));
    }
    Ok(app)
}

/// The caller and the app, when the caller is the app's owner or manages its organization's
/// apps; anyone else is refused as for a file they cannot see.
pub(super) async fn manager(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
) -> Result<(super::Principal, AppRecord), ApiError> {
    let app = component_app(node, app_id).await?;
    let p = holder(node, headers).await?;
    let _org_fresh = node.org_fresh(&app.org).await;
    p.within(node, &app)?;
    if !manages_app(node, &app, p.caller.account()) {
        let refused = ApiError::forbidden(
            "only the app's owner or an admin of its organization makes its files public",
        );
        return Err(super::apps::hidden_from(
            node,
            &app,
            p.caller.account(),
            refused,
        ));
    }
    Ok((p, app))
}

/// Approve a run's request to make file `id` public: the owner or an admin, with a passkey
/// over `{ id, size, contentType }`.
pub(super) async fn approve(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id)): Path<(String, String)>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult<Json<Logged>> {
    let raw = parse_blob_id(&id)?;
    let (p, app) = manager(&node, &headers, &app_id).await?;
    if !node.declares_public(&app.app_id, &app.bundle) {
        return Err(ApiError::new(
            409,
            PUBLIC_NOT_DECLARED,
            "the release this app runs does not declare public files",
        ));
    }
    let (size, seal) = match node.file_record_strong(&app, &raw).await {
        Some(Some(record)) => record,
        Some(None) => return Err(ApiError::not_found("no such file in this app")),
        None => return Err(ApiError::unavailable("the app's leader did not answer")),
    };
    if !seal.public.as_ref().is_some_and(|s| !s.approved()) || seal.log {
        return Err(ApiError::not_found("no public request for that file"));
    }
    let account = p.account()?;
    let confirm = body.and_then(|Json(b)| b.confirm);
    let _consent = consent(
        &node,
        &p,
        &app.app_id,
        "__approve_public_file",
        &json!({ "id": hex::encode(raw), "size": size, "contentType": seal.content_type }),
        confirm,
    )
    .await?;
    let a = node
        .call(&CallRequest {
            sys_index: p.sys_index,
            ..CallRequest::host(
                app.app_id.clone(),
                "__file_public",
                json!({ "id": hex::encode(raw), "by": format!("account:{account}") }),
                p.caller,
            )
        })
        .await?;
    if a.status != Status::Ok {
        return Err(ApiError::not_found("no public request for that file"));
    }
    Ok(Json(Logged { index: a.index }))
}

/// Make file `id` private again, or drop its pending request: the owner or an admin, no
/// passkey (it only narrows who reads it).
pub(super) async fn make_private(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id)): Path<(String, String)>,
) -> ApiResult<Json<Logged>> {
    let raw = parse_blob_id(&id)?;
    let (p, app) = manager(&node, &headers, &app_id).await?;
    let a = node
        .call(&CallRequest {
            sys_index: p.sys_index,
            ..CallRequest::host(
                app.app_id.clone(),
                "__file_private",
                json!({ "id": hex::encode(raw) }),
                p.caller,
            )
        })
        .await?;
    if a.status != Status::Ok {
        return Err(ApiError::not_found("no such file in this app"));
    }
    Ok(Json(Logged { index: a.index }))
}

/// The app's public files and pending requests, for its owner and admins.
pub(super) async fn list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<PublicFiles>> {
    let (_p, app) = manager(&node, &headers, &app_id).await?;
    let stats = node.storage_stats_strong(&app).await?;
    Ok(Json(PublicFiles {
        files: stats.public,
    }))
}

/// Read an approved public file: anyone, sealed or not.
pub(super) async fn read(
    State(node): State<Arc<Node>>,
    Path((app_id, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    serve(&node, &app_id, &id).await
}

/// The file's bytes, streamed segment by segment, each checked against its hash.
async fn serve(node: &Arc<Node>, app_id: &str, id: &str) -> Result<Response, ApiError> {
    let raw = parse_blob_id(id).map_err(|_| not_found())?;
    let app = component_app(node, app_id).await?;
    let limits = &node.export_limits;
    if !limits.take("public:*", MAX_NODE_PUBLIC_READS_PER_MINUTE)
        || !limits.take(
            &format!("public:{}", app.app_id),
            MAX_PUBLIC_READS_PER_MINUTE,
        )
    {
        return Err(ApiError::new(
            429,
            TOO_MANY_READS,
            "too many reads of this app's public files; try again in a minute",
        ));
    }
    if !node.declares_public(&app.app_id, &app.bundle) {
        return Err(not_found());
    }
    let (size, seal) = match node.file_standing_strong(&app, &raw).await {
        // While the owner turned the app's file grants off, no public file is served.
        Some(Some((_, _, true))) | Some(None) => return Err(not_found()),
        Some(Some((size, seal, false))) => (size, seal),
        None => return Err(ApiError::unavailable("the app's leader did not answer")),
    };
    if seal.log || !seal.public.as_ref().is_some_and(|s| s.approved()) {
        return Err(not_found());
    }
    // Counted for the export log, logged once a minute
    // ([The export log](https://calimero-network.github.io/core/protocol/blobs/#the-export-log)).
    let _counted = node
        .public_reads
        .count(&app.app_id, raw, node.app_clock().now_ms());
    let content_type = seal
        .content_type
        .clone()
        .and_then(|t| HeaderValue::from_str(&t).ok())
        .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
    let peers = node.other_replicas(&app);
    let node = Arc::clone(node);
    let stream = futures_util::stream::iter(seal.segments).then(move |hash| {
        let (node, peers) = (Arc::clone(&node), peers.clone());
        async move {
            let bytes = node
                .segment_from(&hash, &peers)
                .await
                .map_err(|e| std::io::Error::other(e.message))?;
            if hex::encode(calimero_identity::sha256(&bytes)) != hash {
                return Err(std::io::Error::other(
                    "a segment is not the one the file lists",
                ));
            }
            Ok::<_, std::io::Error>(axum::body::Bytes::from(bytes))
        }
    });
    let mut response = Body::from_stream(stream).into_response();
    let h = response.headers_mut();
    let _ = h.insert(header::CONTENT_TYPE, content_type);
    let _ = h.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    // The bytes are the app's, served on the node's own origin: never run as a page there.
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
    let _ = h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_str(&format!("public, max-age={PUBLIC_MAX_AGE_SECS}"))
            .unwrap_or_else(|_| HeaderValue::from_static("no-cache")),
    );
    Ok(response)
}

/// `/apps/{app}/files/{id}/public`'s app and file, for a path of that shape.
fn public_path(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix("/apps/")?;
    let mut parts = rest.split('/');
    let (app, files, id, public) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if files != "files" || public != "public" || parts.next().is_some() || id == "public" {
        return None;
    }
    // An app id or a file id never needs escaping: one that does is not this route's.
    let plain = |s: &str| !s.is_empty() && !s.contains('%');
    (plain(app) && plain(id)).then(|| (app.to_owned(), id.to_owned()))
}

/// Answers a `GET` or `HEAD` of a public file in the clear, outside the sealed channel and
/// CORS, so a browser's `<img>` or `fetch` reads it; everything else goes on.
pub async fn layer(State(node): State<Arc<Node>>, req: Request, next: Next) -> Response {
    let readable = matches!(*req.method(), Method::GET | Method::HEAD);
    let Some((app, id)) = readable.then(|| public_path(req.uri().path())).flatten() else {
        return next.run(req).await;
    };
    let head = req.method() == Method::HEAD;
    match serve(&node, &app, &id).await {
        Ok(mut response) if head => {
            *response.body_mut() = Body::empty();
            response
        }
        Ok(response) => response,
        // A refusal carries no detail a reader could use: whether the app or file exists is
        // not said.
        Err(e) if e.status == StatusCode::TOO_MANY_REQUESTS.as_u16() => e.into_response(),
        Err(e) if e.status == StatusCode::SERVICE_UNAVAILABLE.as_u16() => e.into_response(),
        Err(_) => not_found().into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::public_path;

    #[test]
    fn only_a_public_files_path_is_taken_in_the_clear() {
        assert_eq!(
            public_path("/apps/a1/files/ab/public"),
            Some(("a1".to_owned(), "ab".to_owned()))
        );
        for other in [
            "/apps/a1/files/public",
            "/apps/a1/files/ab",
            "/apps/a1/files/ab/public/x",
            "/apps/a1/blobs/ab/public",
            "/apps/a1/files/ab/export",
            "/apps/my%20app/files/ab/public",
            "/auth/me",
        ] {
            assert_eq!(public_path(other), None, "{other}");
        }
    }
}
