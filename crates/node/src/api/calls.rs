//! The API's routes for calls, views, events, compute runs and presence.

use super::files::refuse_full_app;
#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::files::{files_gate_p, refuse_pipeline_key};
use super::*;
use crate::event_streams::Full;
use crate::event_streams::StreamSlot;
use axum::extract::FromRequest;

const ARGS_HEADER: &str = "x-calimero-args"; // a byte-body call's args: base64url JSON
const KEY_HEADER: &str = "idempotency-key"; // a byte-body call's idempotency key
const MAX_ARGS_HEADER_BYTES: usize = 8 * 1024; // bounds the args a byte-body call carries

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct IntentBody {
    method: String,
    #[serde(default)]
    args: Value,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
    #[serde(skip)]
    body: Option<Body>,
    /// The body's `Content-Type`, when it is one a file may carry.
    #[serde(skip)]
    body_type: Option<String>,
}

/// The 422/503 of a component's run that did not end `Ok`: `422` for an app error or a
/// trap; a run past its deadline is a retryable `503 TIMEOUT`, not a `422 TRAP`.
pub(super) fn component_failure(
    index: u64,
    status: &Status,
    error: &Value,
    timeout: bool,
) -> Option<ApiError> {
    if timeout {
        return Some(crate::node::timeout_error());
    }
    match status {
        Status::Ok => None,
        Status::AppError => Some(
            ApiError::new(422, "APP_ERROR", "the app refused the call").with_details(json!({
                "index": index,
                "code": error["code"],
                "fields": error["fields"],
            })),
        ),
        Status::Trap => Some(
            ApiError::new(422, "TRAP", "the run trapped").with_details(json!({
                "index": index,
                "kind": error["kind"],
                "detail": error["detail"],
            })),
        ),
    }
}

/// The refusal a component call's outcome answers, if it did not apply.
fn applied_refusal(a: &crate::component::Applied) -> Option<ApiError> {
    if a.conflict {
        return Some(ApiError::unavailable(
            "the call raced a leader change; retry with the same idempotency key",
        ));
    }
    if a.error.as_str() == Some(crate::node::NOT_REACHED) {
        return Some(ApiError::not_found(crate::node::NOT_REACHED));
    }
    if a.error.as_str() == Some(crate::node::READ_ONLY) {
        return Some(ApiError::forbidden(crate::node::READ_ONLY));
    }
    component_failure(a.index, &a.status, &a.error, a.timeout)
}

/// A component call's answer. Its events are the ones the caller is in the
/// audience of (a team or org audience is resolved at delivery).
fn component_answer(
    node: &Node,
    app_id: &str,
    p: &Principal,
    a: crate::component::Applied,
    hybrid: bool,
) -> Response {
    if let Some(e) = applied_refusal(&a) {
        return e.into_response();
    }
    let account = p.caller.account();
    let org = node
        .sys(|s| s.apps.get(app_id).map(|a| a.org.clone()))
        .and_then(|o| node.org_of(&o));
    let events: Vec<AppEvent> = node.sys(|s| {
        let Some(app) = s
            .apps
            .get(app_id)
            .filter(|app| p.reaches(s, app, org.as_ref()))
        else {
            return Vec::new();
        };
        a.events
            .iter()
            .filter(|e| s.hears(app, &e.audience, account, account, org.as_ref()))
            .map(|e| AppEvent {
                kind: e.kind.clone(),
                data: e.data.clone(),
            })
            .collect()
    });
    let receipt = node.receipt(app_id, a.index, &a.result, hybrid);
    Json(IntentResult {
        index: a.index,
        result: a.result,
        events,
        receipt,
    })
    .into_response()
}

/// `/intents` for a component app: the ABI of the bundle the app group runs
/// (not the app record) decides whether it is a view and whether it needs a passkey.
async fn component_intents(
    node: &Node,
    app: &crate::types::AppRecord,
    p: Principal,
    mut body: IntentBody,
    hybrid: bool,
) -> Result<Response, ApiError> {
    app.require_app_component()?;
    let app_id = app.app_id.clone();
    let method = node
        .prepared_for(&node.running_bundle(app))
        .await?
        .abi
        .methods
        .get(&body.method)
        .cloned();
    if body.body.is_some() && !method.as_ref().is_some_and(|m| m.accepts_body) {
        return Err(ApiError::bad_request(
            "NO_BODY_EXPECTED",
            "this method takes no request body",
        ));
    }
    // A declared view runs as one, whichever way it is invoked: it
    // reads the latest state and writes nothing.
    if method
        .as_ref()
        .is_some_and(|m| m.kind == calimero_app_host::MethodKind::View && !m.confirm)
    {
        let a = node
            .view(&ViewRequest {
                app_id: app_id.clone(),
                method: body.method,
                args: body.args,
                caller: p.caller.clone(),
                strong: true,
                min_index: 0,
                via: None,
                action: None,
            })
            .await?;
        return Ok(component_answer(
            node,
            &app_id,
            &p,
            crate::component::Applied {
                index: a.index,
                status: a.status,
                result: a.result,
                error: a.error,
                events: Vec::new(),
                conflict: false,
                timeout: a.timeout,
            },
            hybrid,
        ));
    }
    // Confirm flags come from the running bundle's ABI, never from the app record.
    let consent_value = if method.as_ref().is_some_and(|m| m.confirm) {
        Some(consent(node, &p, &app_id, &body.method, &body.args, body.confirm).await?)
    } else {
        None
    };
    let unconfirmed = consent_value.is_none();
    let (method_name, args) = (body.method.clone(), body.args.clone());
    let (call_body, _hold) = match body.body.take() {
        Some(bytes) => {
            let sent = hex::encode(calimero_identity::sha256(&bytes));
            let key = body.idempotency_key.as_deref();
            if let Some(done) = recorded(node, &app_id, &p, key, &sent, hybrid).await? {
                return Ok(done);
            }
            let (call_body, hold) = store_body(node, app, &p, bytes, body.body_type.take()).await?;
            (Some(call_body), Some(hold))
        }
        None => (None, None),
    };
    let applied = match node
        .call_component(&CallRequest {
            idempotency_key: body.idempotency_key,
            consent: consent_value,
            sys_index: p.sys_index,
            site: p.site(),
            body: call_body,
            ..CallRequest::new(app_id.clone(), body.method, body.args, p.caller.clone())
        })
        .await
    {
        // The replica that runs it found a confirm method this node's ABI did not
        // know (it was stale): the step-up is the usual `412 CONFIRM_REQUIRED` with
        // a challenge (SDK reference).
        Err(e) if unconfirmed && e.details["code"] == "ConfirmRequired" => {
            return Err(consent(node, &p, &app_id, &method_name, &args, None)
                .await
                .err()
                .unwrap_or(e));
        }
        other => other?,
    };
    // A call (never a view, which a replica answers itself) names the app's leader.
    Ok(with_leader_hint(
        node,
        app,
        component_answer(node, &app_id, &p, applied, hybrid),
    ))
}

/// The answer a retried body call replays, asked before its body is uploaded; `409` when the key
/// was spent on another body (`sent` is this one's hash).
async fn recorded(
    node: &Node,
    app_id: &str,
    p: &Principal,
    key: Option<&str>,
    sent: &str,
    hybrid: bool,
) -> Result<Option<Response>, ApiError> {
    let Some(key) = key else {
        return Ok(None);
    };
    let Some((applied, spent_on)) = node.recorded_call(app_id, &p.caller, key).await else {
        return Ok(None);
    };
    if spent_on.as_deref() != Some(sent) {
        return Err(crate::node::key_body_mismatch());
    }
    Ok(Some(component_answer(node, app_id, p, applied, hybrid)))
}

/// Stores a call's byte body on a majority of the app's voters, unlogged and uncharged: the call's
/// entry records it. Only a person or an API key sends one.
async fn store_body(
    node: &Node,
    app: &crate::types::AppRecord,
    p: &Principal,
    bytes: Body,
    content_type: Option<String>,
) -> Result<(crate::component::CallBody, crate::node::BodyHold), ApiError> {
    let uploader = p
        .uploader()
        .ok_or_else(|| ApiError::forbidden("a request body is sent by a person or an API key"))?;
    refuse_full_app(node, app, 0).await?;
    let (mark, hold) = node.store_body(app, bytes, &uploader, content_type).await?;
    Ok((crate::component::CallBody { mark, uploader }, hold))
}

/// A confirm method's call under a consent already verified (an API key's
/// follow-ups): the call [`component_intents`] makes after its step-up.
pub(super) async fn call_consented(
    node: &Node,
    p: &Principal,
    follow_up: &crate::types::KeyFollowUp,
    idempotency_key: String,
    consent: Value,
) -> Result<(u64, Value), ApiError> {
    let a = node
        .call_component(&CallRequest {
            idempotency_key: Some(idempotency_key),
            consent: Some(consent),
            sys_index: p.sys_index,
            site: p.site(),
            ..CallRequest::new(
                follow_up.app.clone(),
                follow_up.method.clone(),
                follow_up.args.clone(),
                p.caller.clone(),
            )
        })
        .await?;
    applied_refusal(&a).map_or(Ok((a.index, a.result)), Err)
}

async fn intents(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<IntentBody>,
) -> Result<Response, ApiError> {
    not_reserved(&body.method)?;
    if body
        .idempotency_key
        .as_deref()
        .is_some_and(|k| k.starts_with(crate::idempotency::FOLLOW_UP_KEY_PREFIX))
    {
        return Err(ApiError::bad_request(
            "RESERVED_IDEMPOTENCY_KEY",
            "this idempotency key is the node's own",
        ));
    }
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, &body.method, true).await?;
    if app.executor != crate::types::Executor::Component {
        return Err(ApiError::unsupported_engine());
    }
    component_intents(&node, &app, p, body, asks_hybrid(&headers)).await
}

/// The node's commands and the runtime's exports are not an app's methods
/// (`node::reserved_method`): a client naming one would otherwise reach
/// `__upgrade` or `__blob` past the API's authority checks.
pub(super) fn not_reserved(method: &str) -> Result<(), ApiError> {
    if crate::node::reserved_method(method) {
        return Err(ApiError::bad_request(
            "RESERVED_METHOD",
            &format!("{method} is not a method of this app"),
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ViewBody {
    method: String,
    #[serde(default)]
    args: Value,
    #[serde(default)]
    consistency: Option<String>,
    #[serde(default)]
    min_index: u64,
}

async fn views(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<ViewBody>,
) -> Result<Response, ApiError> {
    not_reserved(&body.method)?;
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, &body.method, false).await?;
    let account = p.caller.account().map(str::to_owned);
    let a = node
        .view_streamed(&ViewRequest {
            app_id: app_id.clone(),
            method: body.method,
            args: body.args,
            caller: p.caller,
            strong: body.consistency.as_deref() != Some("stale"),
            min_index: body.min_index,
            via: None,
            action: None,
        })
        .await?;
    Ok(
        match component_failure(a.index, &a.status, &a.error, a.timeout) {
            Some(e) => e.into_response(),
            None if !a.stream.is_empty() => {
                return super::view_stream::serve(&node, &app, account.as_deref(), &a.stream).await;
            }
            None => {
                let receipt = node.receipt(&app_id, a.index, &a.result, asks_hybrid(&headers));
                Json(ViewResult {
                    index: a.index,
                    result: a.result,
                    receipt,
                })
                .into_response()
            }
        },
    )
}

#[derive(Deserialize)]
pub(super) struct EventsQuery {
    #[serde(default)]
    from: u64,
    /// A watch stream (`api::watches`) instead of the app's events.
    #[serde(default)]
    watch: bool,
    /// The watch stream to resume.
    #[serde(default)]
    stream: Option<String>,
    /// The index of the last notice seen, for a client that cannot set `Last-Event-ID`.
    #[serde(default)]
    last: Option<u64>,
}

/// A slot for one event or presence stream of `p` on `app_id`, released when the stream
/// drops. A caller without an account counts toward the app's and the node's shares only.
pub(super) fn stream_slot(
    node: &Node,
    p: &Principal,
    app_id: &str,
) -> Result<StreamSlot, ApiError> {
    node.event_streams
        .take(p.caller.account(), app_id)
        .map_err(|full| {
            let why = match full {
                Full::Account => {
                    "this account has reached the per-account limit of event streams on this node; close one or try another node"
                }
                Full::App => {
                    "this app has reached the per-app limit of event streams on this node; try another node or later"
                }
                Full::Node => {
                    "this node serves as many event streams as it can; try another node or later"
                }
            };
            ApiError::new(429, "RATE_LIMITED", why)
        })
}

async fn events(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<EventsQuery>,
) -> Result<Response, ApiError> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, "*", false).await?;
    let subscriber = p.caller.account().map(str::to_owned);
    let slot = stream_slot(&node, &p, &app_id)?;
    if q.watch {
        let last = q
            .last
            .or_else(|| super::watches::last_event_index(&headers));
        return super::watches::watch_events(&node, &app, &p, q.stream.as_deref(), last, slot)
            .await;
    }
    if let Some(stream) = local_events(
        &node,
        &app_id,
        q.from,
        subscriber.clone(),
        Some(p.clone()),
        false,
    ) {
        let stream = stream.map(move |e| {
            let _held = &slot;
            e
        });
        return Ok(Sse::new(stream)
            .keep_alive(KeepAlive::default())
            .into_response());
    }
    let addr = node
        .sys(|s| {
            app.replicas
                .iter()
                .find_map(|r| s.nodes.get(r).map(|n| n.addr.clone()))
        })
        .ok_or_else(|| ApiError::unavailable("no replica known"))?;
    let resp = node
        .peer_stream(
            &addr,
            &format!(
                "internal/events?app={app_id}&from={}&subscriber={}&reached={}",
                q.from,
                subscriber.unwrap_or_default(),
                p.site().is_some()
            ),
        )
        .await
        .map_err(|e| ApiError::unavailable(&e.to_string()))?;
    // The replica judges each event for the subscriber's account; this node judges the
    // credential that opened the stream before passing on what it sends.
    let judged = resp
        .bytes_stream()
        .then(move |b| {
            let (node, p, app_id) = (Arc::clone(&node), p.clone(), app_id.clone());
            async move { still_admitted(&node, &p, &app_id).await.then_some(b) }
        })
        .take_while(|b| std::future::ready(b.is_some()))
        .filter_map(std::future::ready);
    let body = axum::body::Body::from_stream(judged.map(move |b| {
        let _held = &slot;
        b
    }));
    Ok((
        [
            ("content-type", "text/event-stream"),
            ("cache-control", "no-store"),
        ],
        body,
    )
        .into_response())
}

#[derive(Deserialize)]
pub(super) struct PresenceBody {
    seq: u64,
    /// Hex; `null` retracts.
    #[serde(default)]
    state: Option<String>,
}

/// Publish the caller's presence in an app (`presence-intents`): anyone
/// who reaches the app, one entry per device (the session's passkey, or the
/// API key). Re-send the same `seq` and state as a heartbeat.
async fn presence_publish(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<PresenceBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, "*", false).await?;
    let account = p.account()?;
    if let Some(s) = &body.state {
        if hex::decode(s).is_err() || s.len() > 2 * crate::presence::MAX_STATE_BYTES {
            return Err(ApiError::bad_request(
                "BAD_STATE",
                "state is hex of at most 4 KiB",
            ));
        }
    }
    let device = match (&p.session, &p.api_key) {
        (Some(s), _) => s.passkey.clone().unwrap_or_else(|| s.session.clone()),
        (None, Some(k)) => format!("key:{}", k.key_id),
        (None, None) => String::new(),
    };
    node.publish_presence(crate::presence::Update {
        app: app_id,
        account,
        device,
        seq: body.seq,
        state: body.state,
    });
    Ok(Json(json!({})))
}

/// Who is present in an app now.
async fn presence_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<PresenceList>> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let _p = gate(&node, &headers, &app, "*", false).await?;
    Ok(Json(PresenceList {
        present: node.presence.snapshot(&app_id),
    }))
}

/// Presence as a stream: a `snapshot` event, then a `presence` event per change
/// (`state: null` when someone left). Each batch of changes that arrived together (at most
/// [`MAX_EVENT_BATCH`]) is judged again on fresh state ([`still_admitted`]): a member
/// removed, or a key revoked, since the stream opened ends it.
async fn presence_stream(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> Result<Response, ApiError> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, "*", false).await?;
    let slot = stream_slot(&node, &p, &app_id)?;
    let (now, rx) = node.presence.subscribe(&app_id);
    let first = futures_util::stream::once(async move {
        Ok::<_, Infallible>(
            Event::default()
                .event("snapshot")
                .data(serde_json::to_string(&now).unwrap_or_default()),
        )
    });
    let live = tokio_stream::wrappers::BroadcastStream::new(rx)
        .filter_map(|r| async move { r.ok() })
        .ready_chunks(MAX_EVENT_BATCH)
        .then(move |batch| {
            let (node, p, app_id) = (Arc::clone(&node), p.clone(), app_id.clone());
            async move { still_admitted(&node, &p, &app_id).await.then_some(batch) }
        })
        .take_while(|batch| std::future::ready(batch.is_some()))
        .flat_map(|batch| futures_util::stream::iter(batch.unwrap_or_default()))
        .map(move |d| {
            let _held = &slot;
            Ok(Event::default()
                .event("presence")
                .data(serde_json::to_string(&d).unwrap_or_default()))
        });
    Ok(Sse::new(first.chain(live))
        .keep_alive(KeepAlive::default())
        .into_response())
}

/// `POST /apps/{app}/methods/{method}`: the body of `/intents` or `/views` without
/// `method`, which the path names.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MethodBody {
    #[serde(default)]
    args: Value,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
    #[serde(default)]
    consistency: Option<String>,
    #[serde(default)]
    min_index: u64,
}

/// Whether a request names a body that is not JSON: its bytes are the call's byte body.
fn is_byte_body(headers: &HeaderMap) -> bool {
    let Some(named) = headers.get(axum::http::header::CONTENT_TYPE) else {
        return false;
    };
    let named = named.to_str().unwrap_or_default();
    let mime = named.split(';').next().unwrap_or_default().trim();
    !(mime.eq_ignore_ascii_case("application/json") || mime.to_ascii_lowercase().ends_with("+json"))
}

/// The type a file made of the request's body keeps, as an upload names it: none for the generic
/// `application/octet-stream` or a value no file may carry.
fn body_content_type(headers: &HeaderMap) -> Option<String> {
    let named = headers
        .get(axum::http::header::CONTENT_TYPE)?
        .to_str()
        .ok()?;
    (!named.eq_ignore_ascii_case("application/octet-stream")
        && calimero_app_host::is_content_type(named))
    .then(|| named.to_owned())
}

/// The args and idempotency key a byte-body call carries in its headers.
fn body_call(headers: &HeaderMap) -> Result<MethodBody, ApiError> {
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
        args,
        idempotency_key,
        confirm: None,
        consistency: None,
        min_index: 0,
    })
}

/// A body the route could not read: past the route's limit it is the repo's `TOO_LARGE`.
fn refused_body(
    status: axum::http::StatusCode,
    rejection: impl IntoResponse,
) -> Result<Response, ApiError> {
    if status == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
        return Err(crate::node::part_too_large());
    }
    Ok(rejection.into_response())
}

/// One route per method: a view goes to [`views`], anything else to [`intents`], so both
/// spellings of a call behave the same. A body that is not JSON is the call's byte body, with
/// its args and key in headers, and goes to `intents`.
async fn app_method(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, method)): Path<(String, String)>,
    req: axum::extract::Request,
) -> Result<Response, ApiError> {
    let body_type = body_content_type(&headers);
    let (body, bytes) = if is_byte_body(&headers) {
        match Body::from_request(req, &()).await {
            Ok(bytes) => (body_call(&headers)?, Some(bytes)),
            Err(rejection) => return refused_body(rejection.status(), rejection),
        }
    } else {
        match Json::<MethodBody>::from_request(req, &()).await {
            Ok(Json(body)) => (body, None),
            Err(rejection) => return refused_body(rejection.status(), rejection),
        }
    };
    not_reserved(&method)?;
    let app = node.app(&node.canonical_app_id(&app_id)).await?;
    let view = bytes.is_none()
        && app.executor == crate::types::Executor::Component
        && node
            .prepared_for(&node.running_bundle(&app))
            .await
            .is_ok_and(|p| {
                p.abi
                    .methods
                    .get(&method)
                    .is_some_and(|m| m.kind == calimero_app_host::MethodKind::View && !m.confirm)
            });
    if view {
        let body = ViewBody {
            method,
            args: body.args,
            consistency: body.consistency,
            min_index: body.min_index,
        };
        return views(State(node), headers, Path(app_id), Json(body)).await;
    }
    let body = IntentBody {
        method,
        args: body.args,
        idempotency_key: body.idempotency_key,
        confirm: body.confirm,
        body: bytes,
        body_type,
    };
    intents(State(node), headers, Path(app_id), Json(body)).await
}

/// A compute run's record without its arguments or keys: whoever reaches the app may read it, but
/// file sizes, hashes, progress and the failure text only those who may list its files.
async fn app_run(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, run)): Path<(String, String)>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    if app.executor != crate::types::Executor::Component {
        return Err(ApiError::not_found("no such run"));
    }
    let p = gate(&node, &headers, &app, "*", false).await?;
    let files = node.sys(|s| may_handle_files(s, &app, p.caller.account()));
    let answer = node
        .view(&ViewRequest {
            app_id,
            method: crate::node::RUN_VIEW.to_owned(),
            args: json!({ "run": run, "files": files }),
            caller: p.caller,
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?;
    if answer.result.is_null() {
        return Err(ApiError::not_found("no such run"));
    }
    Ok(Json(answer.result))
}

/// Deprecated (`api-deprecations.toml`): `{ logs: [] }` for a run those who may handle the app's
/// files can read. A run keeps no log, as an app's log lines may hold user data, and a log an
/// earlier release kept is answered to no one.
async fn app_run_logs(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, run)): Path<(String, String)>,
) -> ApiResult<Json<RunLogs>> {
    let (app, account, p) = files_gate_p(&node, &headers, &app_id, false).await?;
    refuse_pipeline_key(&p)?;
    let answer = node
        .view(&ViewRequest {
            app_id: app.app_id,
            method: crate::node::RUN_VIEW.to_owned(),
            args: json!({ "run": run, "files": true }),
            caller: Caller::Account { account },
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?;
    if answer.result.is_null() {
        return Err(ApiError::not_found("no such run"));
    }
    Ok(Json(RunLogs { logs: Vec::new() }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RunsQuery {
    #[serde(default)]
    limit: Option<String>,
    #[serde(default)]
    before: Option<String>,
}

/// A page of an app's compute runs, newest first, each as `app_run` shows it, with the cursor of
/// the next page.
async fn app_runs(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<RunsQuery>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    if app.executor != crate::types::Executor::Component {
        return Err(ApiError::not_found("no such run"));
    }
    let p = gate(&node, &headers, &app, "*", false).await?;
    let files = node.sys(|s| may_handle_files(s, &app, p.caller.account()));
    let limit = match q.limit {
        None => Value::Null,
        Some(l) => json!(l
            .parse::<u64>()
            .map_err(|_| { ApiError::bad_request("BAD_LIMIT", "limit is a whole number") })?),
    };
    let answer = node
        .view(&ViewRequest {
            app_id,
            method: crate::node::RUN_VIEW.to_owned(),
            args: json!({ "limit": limit, "before": q.before, "files": files }),
            caller: p.caller,
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?;
    Ok(Json(answer.result))
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route(
            "/apps/{app}/methods/{method}",
            post(app_method).layer(axum::extract::DefaultBodyLimit::max(
                crate::files::PART_BYTES,
            )),
        )
        .route("/apps/{app}/runs", get(app_runs))
        .route("/apps/{app}/runs/{run}", get(app_run))
        .route("/apps/{app}/runs/{run}/logs", get(app_run_logs))
        .route("/pipelines/validate", post(pipelines::validate))
        .route("/apps/{app}/pipelines/{name}/runs", post(pipelines::start))
        .route(
            "/apps/{app}/pipelines/{name}/estimate",
            post(pipelines::estimate_run),
        )
        .route("/apps/{app}/pipeline-runs", get(pipelines::list))
        .route("/apps/{app}/pipeline-runs/{run}", get(pipelines::get))
        .route(
            "/apps/{app}/pipeline-runs/{run}/cancel",
            post(pipelines::cancel),
        )
        .route(
            "/apps/{app}/pipeline-runs/{run}/receipt",
            get(pipeline_receipt::receipt),
        )
        .route(
            "/apps/{app}/pipeline-runs/{run}/events",
            get(pipeline_events::events),
        )
        .route(
            "/apps/{app}/pipeline-runs/{run}/retry",
            post(pipelines::retry),
        )
        .route(
            "/apps/{app}/presence",
            get(presence_get).post(presence_publish),
        )
        .route("/apps/{app}/presence/stream", get(presence_stream))
        .route("/apps/{app}/intents", post(intents))
        .route("/apps/{app}/views", post(views))
        .route("/apps/{app}/events", get(events))
        .route("/apps/{app}/actions/{id}/stream", get(actions::stream))
}

/// An event a call emitted that the caller is in the audience of: its kind and data (the
/// app's own value).
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AppEvent {
    kind: String,
    data: Value,
}

/// What a call (`/intents`) answers: the log index of its entry, the app's result, the events
/// the caller receives, and the answering node's receipt.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct IntentResult {
    index: u64,
    result: Value,
    events: Vec<AppEvent>,
    receipt: calimero_client::attest::Receipt,
}

/// What a view (`/views`) answers: the log index it read at, the app's result, and the
/// answering node's receipt.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ViewResult {
    index: u64,
    result: Value,
    receipt: calimero_client::attest::Receipt,
}

/// What `POST /apps/{app}/methods/{method}` answers: a call's answer, or a view's (no
/// `events`), as the method is. The handler answers one of [`IntentResult`] and [`ViewResult`];
/// this is their schema together, for the API's document.
#[cfg(test)]
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct MethodResult {
    index: u64,
    result: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    events: Option<Vec<AppEvent>>,
    receipt: calimero_client::attest::Receipt,
}

/// `GET /apps/{app}/presence`: who is here, on which device, and their state (`null`: none
/// set).
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PresenceList {
    present: Vec<crate::presence::PresenceDiff>,
}

/// `GET /apps/{app}/runs/{run}/logs` (deprecated): always empty, a run keeps no log.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RunLogs {
    logs: Vec<Value>,
}
