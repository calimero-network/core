//! A call whose body is not JSON: its bytes are the call's byte body, its args and idempotency
//! key travel in headers, and the body is stored on the app's replicas before the method runs.

use super::calls::{component_answer, MethodBody};
use super::files::refuse_full_app;
use super::*;
use calimero_sealed::file::{ARGS_HEADER, KEY_HEADER};

pub(super) const MAX_ARGS_HEADER_BYTES: usize = 8 * 1024; // bounds the args a byte-body call carries

/// Whether a request names a body that is not JSON: its bytes are the call's byte body.
pub(super) fn is_byte_body(headers: &HeaderMap) -> bool {
    let Some(named) = headers.get(axum::http::header::CONTENT_TYPE) else {
        return false;
    };
    let named = named.to_str().unwrap_or_default();
    let mime = named.split(';').next().unwrap_or_default().trim();
    !(mime.eq_ignore_ascii_case("application/json") || mime.to_ascii_lowercase().ends_with("+json"))
}

/// The type a file made of the request's body keeps, as an upload names it: none for the generic
/// `application/octet-stream` or a value no file may carry.
pub(super) fn body_content_type(headers: &HeaderMap) -> Option<String> {
    let named = headers
        .get(axum::http::header::CONTENT_TYPE)?
        .to_str()
        .ok()?;
    (!named.eq_ignore_ascii_case("application/octet-stream")
        && calimero_app_host::is_content_type(named))
    .then(|| named.to_owned())
}

/// The args and idempotency key a byte-body call carries in its headers.
pub(super) fn body_call(headers: &HeaderMap) -> Result<MethodBody, ApiError> {
    let bad = |what: &str| ApiError::bad_request("BAD_ARGS_HEADER", what);
    let args = match headers.get(ARGS_HEADER) {
        None => Value::Null,
        Some(v) if v.len() > MAX_ARGS_HEADER_BYTES => {
            return Err(bad("the args header is too large"))
        }
        Some(v) => {
            let raw = v.to_str().map_err(|_| bad("the args header is not text"))?;
            let json = calimero_identity::from_b64url(raw)
                .map_err(|_| bad("the args header is not base64url"))?;
            serde_json::from_slice(&json).map_err(|_| bad("the args header is not JSON"))?
        }
    };
    let idempotency_key = headers
        .get(KEY_HEADER)
        .map(|k| k.to_str().map(str::to_owned))
        .transpose()
        .map_err(|_| bad("the idempotency key is not text"))?;
    Ok(MethodBody {
        args: super::calls::Args::from_value(&args),
        idempotency_key,
        confirm: None,
        consistency: None,
        min_index: 0,
        max_usage: None,
    })
}

/// A body the route could not read: past the route's limit it is the repo's `TOO_LARGE`.
pub(super) fn refused_body(
    status: axum::http::StatusCode,
    rejection: impl IntoResponse,
) -> Result<Response, ApiError> {
    if status == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
        return Err(crate::node::part_too_large());
    }
    Ok(rejection.into_response())
}

/// The answer a retried body call replays, asked before its body is uploaded, judged on the files
/// its run opened as a first answer is; `409` when the key was spent on another body (`sent` is
/// this one's hash).
pub(super) async fn recorded(
    node: &Node,
    app_id: &str,
    p: &Principal,
    key: Option<&str>,
    (sent, method, args): (&str, &str, &Value),
) -> Result<Option<Response>, ApiError> {
    let Some(key) = key else {
        return Ok(None);
    };
    let Some(spent) = node.recorded_call(app_id, &p.caller, key).await else {
        return Ok(None);
    };
    crate::node::may_replay(&spent, Some(sent), method, args)?;
    if spent.applied.status.carries_app_data() {
        let opened = crate::node::Opened::of_record(&spent);
        node.egress_recheck(app_id, &p.caller, &p.reach(), &opened)
            .await?;
    }
    Ok(Some(component_answer(node, app_id, p, spent.applied)))
}

/// Stores a call's byte body on a majority of the app's voters, unlogged and uncharged: the call's
/// entry records it. A person or an API key sends one to any method that takes a body; a public
/// link's visitor only to a method that takes visitors' bodies, through a link that allows them
/// (`public_links::visitor_body_gate`), recorded and budgeted under the link
/// ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
pub(super) async fn store_body(
    node: &Node,
    app: &crate::types::AppRecord,
    p: &Principal,
    method: Option<&calimero_app_host::MethodAbi>,
    bytes: Body,
    content_type: Option<String>,
) -> Result<(crate::component::CallBody, crate::node::BodyHold), ApiError> {
    let (uploader, visitor) = match &p.caller {
        Caller::Visitor { link, key } => {
            let size = bytes.len() as u64;
            super::public_links::visitor_body_gate(node, (link, key), app, method, size).await?;
            (crate::component::link_uploader(link), Some(key.clone()))
        }
        _ => (
            p.uploader().ok_or_else(|| {
                ApiError::forbidden("a request body is sent by a person, an API key or a visitor")
            })?,
            None,
        ),
    };
    refuse_full_app(node, app).await?;
    let (mark, hold) = node.store_body(app, bytes, &uploader, content_type).await?;
    Ok((
        crate::component::CallBody {
            mark,
            uploader,
            visitor,
            sources: Vec::new(),
            known: false,
        },
        hold,
    ))
}

#[cfg(test)]
mod tests;
