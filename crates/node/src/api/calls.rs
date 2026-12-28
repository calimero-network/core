//! The API's routes for calls, views, events, compute runs and presence.

use super::call_body::{
    body_call, body_content_type, is_byte_body, recorded, refused_body, store_body,
};
#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;
use crate::component::budget::Units;
use crate::event_streams::Full;
use crate::event_streams::StreamSlot;
use crate::idempotency::{FOLLOW_UP_KEY_PREFIX, PAGE_KEY_PREFIX};
use crate::presence::Frame;
use crate::system::cluster_version::Feature;
use crate::system::SystemState;
use axum::extract::FromRequest;
use serde_json::value::RawValue;

/// A page session's key as the leader keeps it: with the page prefix once the cluster version
/// brings its retention class, else as before, so an older API node sends the same key.
fn page_key(node: &Node, key: String) -> String {
    if node.feature_logged(Feature::PageKeyRetention) {
        format!("{PAGE_KEY_PREFIX}{key}")
    } else {
        key
    }
}

const KEEP_ALIVE: &[u8] = b":\n\n"; // what a peer's idle stream writes: it says nothing of the app
const MAX_RELAYED_BATCH: usize = 32; // chunks of a peer's stream one judgement covers, held in memory meanwhile
const MAX_STATED_FUEL: u64 = 1_000_000_000_000_000_000; // a call's maxUsage fuel, 20,000 runs at 10^12 and more
const MAX_STATED_WALL_MS: u64 = 100_000_000_000; // a call's maxUsage wall time, about three years
const MAX_STATED_BUDGET_BYTES: usize = 1024; // a call's maxUsage as sent: two figures and whitespace
/// A request's `args` as the bytes the client sent, read without building a JSON tree: a
/// route parses them only after the caller passed `gate`, and refuses past
/// [`MAX_RAW_ARGS_BYTES`] without parsing them at all. A tree of small values costs tens of
/// bytes per byte of body (`serde_json`'s `preserve_order` map), so parsing a large body
/// before knowing the caller let anyone with a sealed session run a node out of memory.
#[derive(Default, Deserialize)]
#[serde(transparent)]
pub(super) struct Args(Option<Box<RawValue>>);

/// The longest `args` a route reads, as sent: [`crate::node::MAX_ARGS_BYTES`] of compact
/// JSON, with room for a client's whitespace. The compact form is held to the limit itself
/// once parsed.
pub(super) const MAX_RAW_ARGS_BYTES: usize = 2 * crate::node::MAX_ARGS_BYTES;

impl Args {
    /// Args already parsed (a byte-body call's header).
    pub(super) fn from_value(v: &Value) -> Self {
        Self(serde_json::value::to_raw_value(v).ok())
    }

    /// The args as JSON (`null` when absent), refused `413 ARGS_TOO_LARGE` past
    /// [`MAX_RAW_ARGS_BYTES`] before parsing.
    pub(super) fn parse(self) -> Result<Value, ApiError> {
        let Some(raw) = self.0 else {
            return Ok(Value::Null);
        };
        if raw.get().len() > MAX_RAW_ARGS_BYTES {
            return Err(crate::node::args_too_large());
        }
        serde_json::from_str(raw.get())
            .map_err(|_| ApiError::bad_request("BAD_ARGS", "args are not JSON"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct IntentBody {
    method: String,
    #[serde(default)]
    args: Args,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
    #[serde(default)]
    max_usage: Option<Box<RawValue>>,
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
pub(super) fn component_answer(
    node: &Node,
    app_id: &str,
    p: &Principal,
    a: crate::component::Applied,
) -> Response {
    if let Some(e) = applied_refusal(&a) {
        return e.into_response();
    }
    let account = p.caller.account();
    let visitor = match &p.caller {
        Caller::Visitor { key, .. } => Some(key.as_str()),
        _ => None,
    };
    let app = node.authoritative_app(app_id);
    let org = app.as_ref().and_then(|a| node.org_of(&a.org));
    let site = p.site();
    let app = app.filter(|a| admitted_by(node, (a, org.as_ref()), account, site.as_ref()));
    let events: Vec<AppEvent> = node.sys(|s| {
        // A visitor's answer carries what its stream would: the events addressed to it and
        // its own run's `caller` events.
        if let Some(key) = visitor {
            return (a.events.iter())
                .filter(|e| SystemState::visitor_hears(&e.audience, e.visitor.as_deref(), key))
                .map(|e| AppEvent {
                    kind: e.kind.clone(),
                    data: e.data.clone(),
                })
                .collect();
        }
        let Some(app) = &app else {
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
    let receipt = node.receipt(app_id, a.index, &a.result);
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
) -> Result<Response, ApiError> {
    crate::types::require_app_component(app)?;
    let args = std::mem::take(&mut body.args).parse()?;
    if p.bound_app().is_some() {
        body.idempotency_key = (body.idempotency_key.take()).map(|k| page_key(node, k));
    }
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
            .view(&ViewRequest::new(
                app_id.clone(),
                body.method,
                args,
                p.caller.clone(),
            ))
            .await?;
        node.egress_reads(&app_id, &p.caller, &p.reach(), &a.opened, true)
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
        ));
    }
    // Confirm flags come from the running bundle's ABI, never from the app record.
    let consent_value = if method.as_ref().is_some_and(|m| m.confirm) {
        Some(consent(node, &p, &app_id, &body.method, &args, body.confirm).await?)
    } else {
        None
    };
    let unconfirmed = consent_value.is_none();
    let max_usage = stated_budget(body.max_usage.as_deref())?;
    let method_name = body.method.clone();
    let (call_body, _hold) = match body.body.take() {
        Some(bytes) => {
            let sent = hex::encode(calimero_identity::sha256(&bytes));
            let key = body.idempotency_key.as_deref();
            if let Some(done) =
                recorded(node, &app_id, &p, key, (&sent, &body.method, &args)).await?
            {
                return Ok(done);
            }
            let (call_body, hold) =
                store_body(node, app, &p, method.as_ref(), bytes, body.body_type.take()).await?;
            (Some(call_body), Some(hold))
        }
        None => (None, None),
    };
    let (applied, opened) = match node
        .call_component_reading(&CallRequest {
            idempotency_key: body.idempotency_key,
            consent: consent_value,
            sys_index: p.sys_index,
            // Read after `gate` judged the caller, so at or past the copy it was judged on.
            org_index: node.org_index(&app.org),
            site: p.site(),
            body: call_body,
            max_usage,
            ..CallRequest::new(app_id.clone(), body.method, args.clone(), p.caller.clone())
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
    if applied.status.carries_app_data() {
        node.egress_recheck(&app_id, &p.caller, &p.reach(), &opened)
            .await?;
    }
    // A call (never a view, which a replica answers itself) names the app's leader.
    Ok(with_leader_hint(
        node,
        app,
        component_answer(node, &app_id, &p, applied),
    ))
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
    let (a, opened) = node
        .call_component_reading(&CallRequest {
            idempotency_key: Some(if p.bound_app().is_some() {
                page_key(node, idempotency_key)
            } else {
                idempotency_key
            }),
            consent: Some(consent),
            sys_index: p.sys_index,
            org_index: node.org_index_of_app(&follow_up.app),
            site: p.site(),
            ..CallRequest::new(
                follow_up.app.clone(),
                follow_up.method.clone(),
                follow_up.args.clone(),
                p.caller.clone(),
            )
        })
        .await?;
    if a.status.carries_app_data() {
        node.egress_recheck(&follow_up.app, &p.caller, &p.reach(), &opened)
            .await?;
    }
    applied_refusal(&a).map_or(Ok((a.index, a.result)), Err)
}

async fn intents(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<IntentBody>,
) -> Result<Response, ApiError> {
    not_reserved(&body.method)?;
    if (body.idempotency_key.as_deref())
        .is_some_and(|k| k.starts_with(FOLLOW_UP_KEY_PREFIX) || k.starts_with(PAGE_KEY_PREFIX))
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
    component_intents(&node, &app, p, body).await
}

/// The node's commands and the runtime's exports are not an app's methods
/// (`node::reserved_method`): a client naming one would otherwise reach
/// `__upgrade` past the API's authority checks.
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
    args: Args,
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
    let args = body.args.parse()?;
    let a = node
        .view_streamed(&ViewRequest {
            strong: body.consistency.as_deref() != Some("stale"),
            min_index: body.min_index,
            ..ViewRequest::new(app_id.clone(), body.method, args, p.caller.clone())
        })
        .await?;
    node.egress_reads(&app_id, &p.caller, &p.reach(), &a.opened, true)
        .await?;
    Ok(
        match component_failure(a.index, &a.status, &a.error, a.timeout) {
            Some(e) => e.into_response(),
            None if !a.stream.is_empty() => {
                return super::view_stream::serve_session(&node, &app, &p, &a.stream).await;
            }
            None => {
                let receipt = node.receipt(&app_id, a.index, &a.result);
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
/// drops. A caller without an account counts toward the app's and the node's shares only; a
/// visitor also within its own and its link's shares
/// ([`EventStreams::take_visitor`](crate::event_streams::EventStreams::take_visitor)).
pub(super) fn stream_slot(
    node: &Node,
    p: &Principal,
    app_id: &str,
) -> Result<StreamSlot, ApiError> {
    if let Caller::Visitor { link, key } = &p.caller {
        return node
            .event_streams
            .take_visitor(link, key, app_id)
            .map_err(|full| {
                let why = match full {
                    Full::Visitor => {
                        "this visitor, or its link, holds as many streams on this node as it may; close one or try later"
                    }
                    Full::App => {
                        "this app has reached the per-app limit of event streams on this node; try another node or later"
                    }
                    Full::Account | Full::Node => {
                        "this node serves as many streams to callers without an account as it can; try another node or later"
                    }
                };
                ApiError::at_cap("RATE_LIMITED", why)
            });
    }
    node.event_streams
        .take(p.caller.account(), app_id)
        .map_err(|full| {
            let why = match full {
                Full::Account | Full::Visitor => {
                    "this account has reached the per-account limit of event streams on this node; close one or try another node"
                }
                Full::App => {
                    "this app has reached the per-app limit of event streams on this node; try another node or later"
                }
                Full::Node => {
                    "this node serves as many event streams as it can; try another node or later"
                }
            };
            ApiError::at_cap("RATE_LIMITED", why)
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
    let p = gate(&node, &headers, &app, super::EVENTS_GATE, false).await?;
    let subscriber = p.caller.account().map(str::to_owned);
    let visitor = match &p.caller {
        Caller::Visitor { key, .. } => Some(key.clone()),
        _ => None,
    };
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
        visitor.clone(),
        Some(p.clone()),
        false,
    )
    .await?
    {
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
                .find_map(|r| s.fleet.nodes.get(r).map(|n| n.addr.clone()))
        })
        .ok_or_else(|| ApiError::unavailable("no replica known"))?;
    let resp = relayed_events(
        &node,
        &addr,
        &format!(
            "internal/events?app={app_id}&from={}&subscriber={}&reached={}&visitor={}",
            q.from,
            subscriber.unwrap_or_default(),
            p.site().is_some() || visitor.is_some(),
            visitor.unwrap_or_default()
        ),
    )
    .await?;
    // The replica judges each event for the subscriber's account; this node judges the
    // credential that opened the stream before passing on what it sends.
    let judged = passed_on(resp.bytes_stream(), move || {
        let (node, p, app_id) = (Arc::clone(&node), p.clone(), app_id.clone());
        async move {
            let reached = fresh_app_for_events(&node, Some(&p), &app_id).await;
            reached.is_some()
        }
    });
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

/// The event stream `path` of the replica at `addr`; its refusal as this node's.
pub(super) async fn relayed_events(
    node: &Node,
    addr: &str,
    path: &str,
) -> Result<reqwest::Response, ApiError> {
    let resp = (node.peer_stream(addr, path).await)
        .map_err(|e| ApiError::unavailable_now(&e.to_string()))?;
    match resp.status().as_u16() {
        200 => Ok(resp),
        429 => Err(ApiError::at_cap(
            "RATE_LIMITED",
            "the app's node holds as many streams for this caller, or in all, as it can",
        )),
        status => Err(ApiError::unavailable_now(&format!(
            "the app's node answered {status}; retry shortly"
        ))),
    }
}

/// What a peer's event or action stream sends, each batch of chunks that is here already once
/// `judge` admits its reader. Keep-alives and errors carry no data and pass unjudged; the stream
/// ends at the first batch that is refused, passing on only the error in it.
pub(super) fn passed_on<E, J: std::future::Future<Output = bool>>(
    chunks: impl Stream<Item = Result<axum::body::Bytes, E>>,
    judge: impl Fn() -> J,
) -> impl Stream<Item = Result<axum::body::Bytes, E>> {
    chunks
        .ready_chunks(MAX_RELAYED_BATCH)
        .then(move |batch| {
            let no_data = |b: &Result<axum::body::Bytes, E>| {
                b.as_ref().map_or(true, |c| c[..] == *KEEP_ALIVE)
            };
            let judged = (!batch.iter().all(no_data)).then(&judge);
            async move {
                let admitted = match judged {
                    Some(judged) => judged.await,
                    None => true,
                };
                let mut sent: Vec<_> = (batch.into_iter())
                    .filter(|b| admitted || b.is_err())
                    .map(Some)
                    .collect();
                if !admitted {
                    sent.push(None);
                }
                futures_util::stream::iter(sent)
            }
        })
        .flatten()
        .take_while(|b| std::future::ready(b.is_some()))
        .filter_map(std::future::ready)
}

#[derive(Deserialize)]
pub(super) struct PresenceBody {
    seq: u64,
    /// Hex; `null` retracts.
    #[serde(default)]
    state: Option<String>,
    /// The visitors (their keys) a member addresses the entry to, at most
    /// [`crate::presence::MAX_ADDRESSED`].
    #[serde(default)]
    to: Vec<String>,
}

/// The author of a presence update by `p`: its account and device, or a visitor's
/// `(visitor:<key>, link:<link>)`, and whether it is a visitor.
fn presence_author(p: &Principal) -> Result<(String, String, bool), ApiError> {
    if let Caller::Visitor { link, key } = &p.caller {
        return Ok((format!("visitor:{key}"), format!("link:{link}"), true));
    }
    let device = match (&p.session, &p.api_key) {
        (Some(s), _) => s.passkey.clone().unwrap_or_else(|| s.session.clone()),
        (None, Some(k)) => format!("key:{}", k.key_id),
        (None, None) => String::new(),
    };
    Ok((p.account()?, device, false))
}

/// The visitor keys an update from `visitor` (or a member) addresses, checked: none from a
/// visitor, at most [`crate::presence::MAX_ADDRESSED`] distinct visitor keys, and only once the
/// logged cluster version brings `visitorPresence`.
fn addressed(node: &Node, visitor: bool, mut to: Vec<String>) -> Result<Vec<String>, ApiError> {
    if to.is_empty() {
        return Ok(to);
    }
    if visitor {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "a visitor's presence is addressed to no one: members see it",
        ));
    }
    to.sort_unstable();
    to.dedup();
    if to.len() > crate::presence::MAX_ADDRESSED
        || !to.iter().all(|k| {
            k.len() == 64
                && k.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!(
                "to is at most {} visitor keys, each 64 lowercase hex",
                crate::presence::MAX_ADDRESSED
            ),
        ));
    }
    node.require_logged(Feature::VisitorPresence)?;
    Ok(to)
}

/// Who `p` reads presence as: a visitor by its key, anyone else as a member.
fn presence_viewer(p: &Principal) -> crate::presence::Viewer<'_> {
    match &p.caller {
        Caller::Visitor { key, .. } => crate::presence::Viewer::Visitor(key),
        _ => crate::presence::Viewer::Member,
    }
}

/// Publish the caller's presence in an app (`presence-intents`): anyone
/// who reaches the app, one entry per device (the session's passkey, or the
/// API key), and a visitor of one of its public links where its release allows it. Re-send
/// the same `seq`, state and `to` as a heartbeat.
async fn presence_publish(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<PresenceBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = presence_gate(&node, &headers, &app).await?;
    let (account, device, visitor) = presence_author(&p)?;
    if let Some(s) = &body.state {
        if hex::decode(s).is_err() || s.len() > 2 * crate::presence::MAX_STATE_BYTES {
            return Err(ApiError::bad_request(
                "BAD_STATE",
                "state is hex of at most 4 KiB",
            ));
        }
    }
    let to = addressed(&node, visitor, body.to)?;
    node.publish_presence(crate::presence::Update {
        app: app_id,
        account,
        device,
        seq: body.seq,
        state: body.state,
        to,
        visitor,
    });
    Ok(Json(json!({})))
}

/// Who is present in an app now: everyone to a member, to a visitor only the entries addressed
/// to it.
async fn presence_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<PresenceList>> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = presence_gate(&node, &headers, &app).await?;
    Ok(Json(PresenceList {
        present: node.presence.snapshot(&app_id, presence_viewer(&p)),
    }))
}

/// Whether `p` may still read `app_id`'s presence: [`still_admitted`], or for a visitor
/// [`public_links::visitor_still_present`].
async fn still_present(node: &Node, p: &Principal, app_id: &str) -> bool {
    match &p.caller {
        Caller::Visitor { .. } => public_links::visitor_still_present(node, p, app_id).await,
        _ => still_admitted(node, p, app_id).await,
    }
}

/// Presence as a stream: a `snapshot` event, then a `presence` event per change
/// (`state: null` when someone left), and a `snapshot` again after changes it missed, each as the
/// caller may see it ([`presence_viewer`]: a visitor sees only what is addressed to it, and an
/// author leave once it no longer is). Each batch that arrived together (at most
/// [`MAX_EVENT_BATCH`]) is judged again on fresh state ([`still_present`]): a member removed, a key
/// revoked, or a visitor's link revoked, since the stream opened ends it.
async fn presence_stream(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> Result<Response, ApiError> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = presence_gate(&node, &headers, &app).await?;
    let slot = stream_slot(&node, &p, &app_id)?;
    let (now, rx) = node.presence.subscribe(&app_id, presence_viewer(&p));
    // The snapshot is judged on rounds of its own.
    if !still_present(&node, &p, &app_id).await {
        return Err(crate::node::behind());
    }
    let first = futures_util::stream::once(std::future::ready(Frame::Snapshot(now)));
    let source = (Arc::clone(&node), app_id.clone(), p.clone(), rx);
    let live = futures_util::stream::unfold(source, |(node, app_id, p, mut rx)| async move {
        let frame = (node.presence.next(&app_id, presence_viewer(&p), &mut rx)).await?;
        Some((frame, (node, app_id, p, rx)))
    });
    let live = live
        .ready_chunks(MAX_EVENT_BATCH as usize)
        .then(move |batch| {
            let (node, p, app_id) = (Arc::clone(&node), p.clone(), app_id.clone());
            async move { still_present(&node, &p, &app_id).await.then_some(batch) }
        })
        .take_while(|batch| std::future::ready(batch.is_some()))
        .flat_map(|batch| futures_util::stream::iter(batch.unwrap_or_default()));
    let events = first.chain(live).map(move |frame| {
        let _held = &slot;
        let (kind, data) = match &frame {
            Frame::Snapshot(now) => ("snapshot", serde_json::to_string(now)),
            Frame::Change(d) => ("presence", serde_json::to_string(d)),
        };
        Ok::<_, Infallible>(Event::default().event(kind).data(data.unwrap_or_default()))
    });
    Ok(Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response())
}

/// `POST /apps/{app}/methods/{method}`: the body of `/intents` or `/views` without
/// `method`, which the path names.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MethodBody {
    #[serde(default)]
    pub(super) args: Args,
    #[serde(default)]
    pub(super) max_usage: Option<Box<RawValue>>,
    #[serde(default)]
    pub(super) idempotency_key: Option<String>,
    #[serde(default)]
    pub(super) confirm: Option<ConfirmBody>,
    #[serde(default)]
    pub(super) consistency: Option<String>,
    #[serde(default)]
    pub(super) min_index: u64,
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
    let _judged = stated_budget(body.max_usage.as_deref())?;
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
        max_usage: body.max_usage,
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
    let files = may_handle_files(&node, &app, p.caller.account());
    let answer = node
        .view(&ViewRequest::new(
            app_id,
            crate::node::RUN_VIEW.to_owned(),
            json!({ "run": run, "files": files }),
            p.caller,
        ))
        .await?;
    if answer.result.is_null() {
        return Err(ApiError::not_found("no such run"));
    }
    Ok(Json(answer.result))
}

/// A page of an app's compute runs, newest first, each as `app_run` shows it, with the cursor of
/// the next page.
async fn app_runs(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    if app.executor != crate::types::Executor::Component {
        return Err(ApiError::not_found("no such run"));
    }
    let p = gate(&node, &headers, &app, "*", false).await?;
    let files = may_handle_files(&node, &app, p.caller.account());
    let limit = q.limit()?;
    let answer = node
        .view(&ViewRequest::new(
            app_id,
            crate::node::RUN_VIEW.to_owned(),
            json!({ "limit": limit, "cursor": q.cursor, "files": files }),
            p.caller,
        ))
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
        .route("/apps/{app}/jobs/{job}/cancel", post(jobs::cancel))
        .route("/apps/{app}/jobs/{job}/receipt", get(job_receipt::receipt))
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

/// The compute budget a call states, `{ fuel, wallMs }` as decimal strings: each above zero and
/// within its bound, nothing else in the object.
/// At most [`MAX_STATED_BUDGET_BYTES`] as sent.
fn stated_budget(max_usage: Option<&RawValue>) -> Result<Option<Units>, ApiError> {
    let Some(raw) = max_usage else {
        return Ok(None);
    };
    let bad = || {
        ApiError::bad_request(
            "BAD_MAX_USAGE",
            "maxUsage is { fuel, wallMs }, each a decimal string above zero and within its bound",
        )
    };
    if raw.get().len() > MAX_STATED_BUDGET_BYTES {
        return Err(bad());
    }
    let value: Value = serde_json::from_str(raw.get()).map_err(|_| bad())?;
    let fields = value.as_object().filter(|o| o.len() == 2).ok_or_else(bad)?;
    let figure = |name: &str, max: u64| {
        let text = fields
            .get(name)
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()));
        text.and_then(|t| t.parse::<u64>().ok())
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(bad)
    };
    Ok(Some(Units {
        fuel: figure("fuel", MAX_STATED_FUEL)?,
        wall_ms: figure("wallMs", MAX_STATED_WALL_MS)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_states_its_compute_budget_in_decimal_strings_and_any_bad_figure_is_refused() {
        let body: MethodBody =
            serde_json::from_value(json!({ "maxUsage": { "fuel": "5", "wallMs": "2000" } }))
                .unwrap();
        let stated = Units {
            fuel: 5,
            wall_ms: 2000,
        };
        assert_eq!(
            stated_budget(body.max_usage.as_deref()).unwrap(),
            Some(stated)
        );
        let body: IntentBody = serde_json::from_value(
            json!({ "method": "m", "maxUsage": { "fuel": "5", "wallMs": "2000" } }),
        )
        .unwrap();
        assert_eq!(
            stated_budget(body.max_usage.as_deref()).unwrap(),
            Some(stated)
        );
        assert_eq!(stated_budget(None).unwrap(), None);
        let over = (MAX_STATED_FUEL + 1).to_string();
        for bad in [
            json!({ "fuel": "0", "wallMs": "1" }),
            json!({ "fuel": "1", "wallMs": "0" }),
            json!({ "fuel": "-1", "wallMs": "1" }),
            json!({ "fuel": "1.5", "wallMs": "1" }),
            json!({ "fuel": "+1", "wallMs": "1" }),
            json!({ "fuel": " 1", "wallMs": "1" }),
            json!({ "fuel": 5, "wallMs": "1" }),
            json!({ "fuel": over, "wallMs": "1" }),
            json!({ "fuel": "1", "wallMs": (MAX_STATED_WALL_MS + 1).to_string() }),
            json!({ "fuel": "99999999999999999999999", "wallMs": "1" }),
            json!({ "fuel": format!("{}1", "0".repeat(MAX_STATED_BUDGET_BYTES)), "wallMs": "1" }),
            json!({ "fuel": "1" }),
            json!({ "fuel": "1", "wallMs": "1", "cpu": "1" }),
            json!("1,1"),
            json!(null),
        ] {
            let raw = serde_json::value::to_raw_value(&bad).unwrap();
            let e = stated_budget(Some(&raw)).unwrap_err();
            assert_eq!((e.status, e.code.as_str()), (400, "BAD_MAX_USAGE"), "{bad}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_keep_alive_of_a_peers_event_stream_passes_unjudged() {
        let late = futures_util::stream::once(async {
            tokio::time::sleep(Duration::from_secs(20)).await;
            Ok::<_, Infallible>(Event::default().data("said"))
        });
        let peers = Sse::new(late).keep_alive(KeepAlive::default());
        let chunks = peers.into_response().into_body().into_data_stream();
        let mut sent = std::pin::pin!(passed_on(chunks, || async { false }));
        assert_eq!(sent.next().await.unwrap().unwrap().as_ref(), b":\n\n");
        assert!(sent.next().await.is_none(), "the event is judged");
    }

    #[tokio::test]
    async fn chunks_that_are_here_already_are_judged_together() {
        let judged = std::cell::Cell::new(0);
        let said = |text: &'static str| Ok::<_, Infallible>(axum::body::Bytes::from(text));
        let chunks = futures_util::stream::iter(["a", "b", "c"].map(said));
        let judge = || {
            judged.set(judged.get() + 1);
            std::future::ready(true)
        };
        let sent: Vec<_> = passed_on(chunks, judge).map(Result::unwrap).collect().await;
        assert_eq!((sent.concat(), judged.get()), (b"abc".to_vec(), 1));
    }

    #[tokio::test]
    async fn a_refused_batch_passes_on_its_error_and_none_of_its_data() {
        let said = |text: &'static str| Ok(axum::body::Bytes::from(text));
        let batch = futures_util::stream::iter([said("a"), Err("cut"), said("b")]);
        let later = futures_util::stream::once(async {
            tokio::task::yield_now().await;
            Err("later")
        });
        let sent: Vec<_> = passed_on(batch.chain(later), || async { false })
            .collect()
            .await;
        assert_eq!(sent, [Err("cut")]);
    }

    #[tokio::test]
    async fn an_error_of_a_peers_event_stream_passes_unjudged() {
        let judged = std::cell::Cell::new(0);
        let chunks = futures_util::stream::iter([Err::<axum::body::Bytes, _>("cut")]);
        let judge = || {
            judged.set(judged.get() + 1);
            std::future::ready(false)
        };
        let sent: Vec<_> = passed_on(chunks, judge).collect().await;
        assert_eq!((sent, judged.get()), (vec![Err("cut")], 0));
    }
}
