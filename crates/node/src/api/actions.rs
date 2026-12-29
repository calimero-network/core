//! `GET /apps/{app}/actions/{id}/stream`: an action's live text as server-sent events, for
//! whoever started it ([`crate::action_streams`]). Anyone else gets the `404` of an action
//! that does not exist. A node not running the action forwards to the app's leader
//! (`/internal/action-stream`) and keeps judging the credential, as `events` does.

use std::convert::Infallible;
use std::future::ready;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use calimero_log::Group;
use futures_util::future::BoxFuture;
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::json;

use super::calls::{passed_on, stream_slot};
use super::{gate, still_admitted, Principal};
use crate::action_streams::{Frame, Refused, Subscription};
use crate::app::AppMachine;
use crate::error::ApiError;
use crate::node::{Node, FORWARD_TIMEOUT};
use crate::types::AppRecord;

const REJUDGE_EVERY: Duration = Duration::from_secs(1); // how late a revoked credential's stream ends
const NO_SUCH_ACTION: &str = "no such action"; // all a non-starter learns

pub(super) async fn stream(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let app_id = node.canonical_app_id(&app_id);
    let app = node.app(&app_id).await?;
    let p = gate(&node, &headers, &app, "*", false).await?;
    let account = p.account()?;
    let slot = stream_slot(&node, &p, &app_id)?;
    let copy = node.hosted(&app_id);
    match open(&node, copy.as_deref(), &app_id, &id, &account) {
        Ok(sub) => {
            let events = judged(events(sub), admits(node, p, app_id)).map(move |e| {
                let _held = &slot;
                Ok::<_, Infallible>(e)
            });
            Ok(Sse::new(events)
                .keep_alive(KeepAlive::default())
                .into_response())
        }
        Err(Refused::Absent) => {
            let relayed = relay_any(&node, copy.is_some(), &app, &id, &account).await?;
            let body = axum::body::Body::from_stream(
                passed_on(relayed, admits(node, p, app_id)).map(move |b| {
                    let _held = &slot;
                    b
                }),
            );
            Ok(sse_response(body))
        }
        Err(refused) => Err(refusal(&refused)),
    }
}

#[derive(Deserialize)]
pub(super) struct InternalStream {
    pub(super) app: String,
    id: String,
    account: String,
    /// Set by a node that forwarded already: answer here, never forward again.
    #[serde(default)]
    last: bool,
}

/// A peer's forwarded subscription: served here, or once more forwarded to the leader. The
/// peer judged the credential and keeps judging it; this node judges the starter.
pub(super) async fn internal(node: &Arc<Node>, q: InternalStream) -> Result<Response, ApiError> {
    let copy = node.hosted(&q.app);
    match open(node, copy.as_deref(), &q.app, &q.id, &q.account) {
        Ok(sub) => Ok(Sse::new(events(sub).map(Ok::<_, Infallible>))
            .keep_alive(KeepAlive::default())
            .into_response()),
        Err(Refused::Absent) => {
            let app = node.app(&q.app).await?;
            // Without a copy this node cannot say: the one asking goes on to another replica.
            let g = node
                .replica_group_even_empty(&app)
                .filter(|_| copy.is_some())
                .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
            if q.last {
                return Err(refusal(&Refused::Absent));
            }
            let addr = leader_of(node, &g)?;
            let relayed = relay(node, &addr, &q.app, &q.id, &q.account, true).await?;
            Ok(sse_response(axum::body::Body::from_stream(relayed)))
        }
        Err(refused) => Err(refusal(&refused)),
    }
}

/// `account`'s subscription to `app_id`'s action `id` on this node: its stream, or, when
/// none is here yet, one opened for an action pending in this node's `copy`, where it leads.
fn open(
    node: &Node,
    copy: Option<&Group<AppMachine>>,
    app_id: &str,
    id: &str,
    account: &str,
) -> Result<Subscription, Refused> {
    node.action_streams.subscribe(app_id, id, account, || {
        let g = copy?;
        if !g.status().is_leader {
            return None;
        }
        let record = g.read_local(|m, _| m.action_record(id))?;
        Some(record.caller.account().map(str::to_owned))
    })
}

fn refusal(refused: &Refused) -> ApiError {
    match refused {
        Refused::Absent | Refused::NotStarter => ApiError::not_found(NO_SUCH_ACTION),
        Refused::Full => ApiError::at_cap(
            "RATE_LIMITED",
            "this node streams as many actions as it can; try again later",
        ),
    }
}

/// The app's leader as this node's replica `g` knows it. This node leading: no such action.
fn leader_of(node: &Node, g: &Group<AppMachine>) -> Result<String, ApiError> {
    match g.status().leader {
        Some(l) if l == node.config.node_id => Err(ApiError::not_found(NO_SUCH_ACTION)),
        Some(l) => node
            .sys(|s| s.fleet.nodes.get(&l).map(|n| n.addr.clone()))
            .ok_or_else(|| ApiError::unavailable("the app's leader is not known yet; retry")),
        None => Err(ApiError::unavailable("the app has no leader yet; retry")),
    }
}

/// The subscription's stream from the app's leader or, with no copy here as [`open`] looked for
/// one, from the first other replica that answers, which asks its leader.
async fn relay_any(
    node: &Node,
    has_copy: bool,
    app: &AppRecord,
    id: &str,
    account: &str,
) -> Result<impl Stream<Item = reqwest::Result<axum::body::Bytes>>, ApiError> {
    if let Some(g) = node.replica_group_even_empty(app).filter(|_| has_copy) {
        return relay(node, &leader_of(node, &g)?, &app.app_id, id, account, false).await;
    }
    let (mut tried, mut last) = (Vec::new(), ApiError::unavailable("no replica known"));
    for _replica in &app.replicas {
        let Some(addr) = node.next_replica(app, &mut tried) else {
            break;
        };
        match relay(node, &addr, &app.app_id, id, account, false).await {
            Err(e) if e.status == 503 => last = e,
            answer => return answer,
        }
    }
    Err(last)
}

/// The stream `addr` serves for the subscription, as bytes; its refusal as this node's.
async fn relay(
    node: &Node,
    addr: &str,
    app_id: &str,
    id: &str,
    account: &str,
    last: bool,
) -> Result<impl Stream<Item = reqwest::Result<axum::body::Bytes>>, ApiError> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("app", app_id)
        .append_pair("id", id)
        .append_pair("account", account)
        .append_pair("last", if last { "true" } else { "false" })
        .finish();
    let path = format!("internal/action-stream?{query}");
    let resp = tokio::time::timeout(FORWARD_TIMEOUT, node.peer_stream(addr, &path))
        .await
        .map_err(|_| ApiError::unavailable_now("the action's node did not answer in time"))?
        .map_err(|e| ApiError::unavailable_now(&e.to_string()))?;
    match resp.status().as_u16() {
        200 => Ok(resp.bytes_stream()),
        404 => Err(ApiError::not_found(NO_SUCH_ACTION)),
        429 => Err(refusal(&Refused::Full)),
        status => Err(ApiError::unavailable_now(&format!(
            "the action's node answered {status}"
        ))),
    }
}

fn sse_response(body: axum::body::Body) -> Response {
    (
        [
            ("content-type", "text/event-stream"),
            ("cache-control", "no-store"),
        ],
        body,
    )
        .into_response()
}

/// A subscription's frames as events: what was buffered, then what follows.
fn events(sub: Subscription) -> impl Stream<Item = Event> {
    futures_util::stream::iter(sub.buffered)
        .chain(tokio_stream::wrappers::UnboundedReceiverStream::new(
            sub.live,
        ))
        .map(|frame| {
            let (name, data) = match frame {
                Frame::Text(text) => ("delta", json!({ "text": text })),
                Frame::Reset => ("reset", json!({})),
                Frame::End(failed) => ("end", json!({ "failed": failed })),
            };
            Event::default().event(name).data(data.to_string())
        })
}

/// Whether `p` still reaches `app_id` ([`still_admitted`]): judged again on the first call
/// [`REJUDGE_EVERY`] after the last judgment, so a token stream costs no round for each item.
fn admits(node: Arc<Node>, p: Principal, app_id: String) -> impl Fn() -> BoxFuture<'static, bool> {
    let judged_at = Arc::new(Mutex::new(Instant::now()));
    move || {
        let (node, p, app_id) = (Arc::clone(&node), p.clone(), app_id.clone());
        let judged_at = Arc::clone(&judged_at);
        Box::pin(async move {
            let due = judged_at
                .lock()
                .map_or(true, |at| at.elapsed() >= REJUDGE_EVERY);
            if due {
                if !still_admitted(&node, &p, &app_id).await {
                    return false;
                }
                if let Ok(mut at) = judged_at.lock() {
                    *at = Instant::now();
                }
            }
            true
        })
    }
}

/// `items` up to the first that `admits` refuses.
fn judged<T>(
    items: impl Stream<Item = T>,
    admits: impl Fn() -> BoxFuture<'static, bool>,
) -> impl Stream<Item = T> {
    items
        .then(move |item| {
            let admitted = admits();
            async move { admitted.await.then_some(item) }
        })
        .take_while(|item| ready(item.is_some()))
        .filter_map(ready)
}
