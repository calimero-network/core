//! The owner's switch of an app's bytes egress, and its log
//! ([Bytes egress](https://calimero-network.github.io/core/protocol/blobs/#bytes-egress)).
//!
//! - `POST /apps/{app}/egress/bytes`: the instance's owner or an admin of its organization
//!   turns it on (`{ on: true }`) or off, with a passkey either way. A new install starts off.
//! - `GET /apps/{app}/egress/bytes`: they read the switch and whether the release declares it.
//! - `GET /apps/{app}/egress/bytes/log`: they read the log of every stream to a caller outside
//!   the owner and the organization's members.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::files::Logged;
use super::{consent, holder, manages_app, ApiResult};
use crate::app::Status;
use crate::component::blobs::{EgressRow, EgressSwitch};
use crate::error::ApiError;
use crate::node::{CallRequest, Node};
use crate::types::{AppRecord, Caller, Executor};

const NOT_DECLARED: &str = "BYTES_EGRESS_NOT_DECLARED";

pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route(
            "/apps/{app}/egress/bytes",
            get(bytes_egress_read).post(bytes_egress_set),
        )
        .route("/apps/{app}/egress/bytes/log", get(bytes_egress_log))
}

/// What `POST /apps/{app}/egress/bytes` takes.
#[derive(Deserialize)]
#[cfg_attr(test, derive(utoipa::ToSchema), schema(as = BytesEgressBody))]
#[serde(deny_unknown_fields)]
pub struct EgressBody {
    /// `true` to turn the app's bytes egress on, `false` to turn it off.
    on: bool,
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    confirm: Option<super::ConfirmBody>,
}

/// What `GET /apps/{app}/egress/bytes` answers.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BytesEgress {
    /// Whether the app's release declares `bytes.egress`.
    declared: bool,
    /// The switch as last set; none while it never was (off).
    switch: Option<EgressSwitch>,
}

/// What `GET /apps/{app}/egress/bytes/log` answers.
#[derive(Debug, Serialize, Deserialize)]
pub struct BytesEgressLog {
    /// The log, oldest first.
    rows: Vec<EgressRow>,
}

/// The caller and the app, when the caller is the app's owner or manages its organization's
/// apps; anyone else is refused as for an app they cannot see.
async fn manager(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
) -> Result<(super::Principal, AppRecord), ApiError> {
    let app = node.app(&node.canonical_app_id(app_id)).await?;
    if app.executor != Executor::Component {
        return Err(ApiError::new(
            409,
            "NOT_SUPPORTED",
            "only a component app holds files",
        ));
    }
    let p = holder(node, headers).await?;
    let _org_fresh = node.org_fresh(&app.org).await;
    p.within(node, &app)?;
    if !manages_app(node, &app, p.caller.account()) {
        let refused = ApiError::forbidden(
            "only the app's owner or an admin of its organization sets its bytes egress",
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

/// Turn the app's bytes egress on or off: its owner or an admin, with a passkey over `{ on }`.
pub(super) async fn bytes_egress_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(body): Json<EgressBody>,
) -> ApiResult<Json<Logged>> {
    let (p, app) = manager(&node, &headers, &app_id).await?;
    if body.on && !node.declares_bytes_egress(&app.app_id, &app.bundle) {
        return Err(ApiError::new(
            409,
            NOT_DECLARED,
            "the app's release does not declare bytes.egress",
        ));
    }
    let account = p.account()?;
    let _consent = consent(
        &node,
        &p,
        &app.app_id,
        "__bytes_egress",
        &json!({ "on": body.on }),
        body.confirm,
    )
    .await?;
    let a = node
        .call(&CallRequest {
            sys_index: p.sys_index,
            ..CallRequest::host(
                app.app_id.clone(),
                "__bytes_egress",
                json!({ "on": body.on, "by": format!("account:{account}") }),
                p.caller,
            )
        })
        .await?;
    if a.status != Status::Ok {
        return Err(ApiError::unavailable("the switch could not be logged"));
    }
    Ok(Json(Logged { index: a.index }))
}

/// The switch and whether the release declares egress, for the app's owner and admins.
pub(super) async fn bytes_egress_read(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<BytesEgress>> {
    let (_p, app) = manager(&node, &headers, &app_id).await?;
    let (switch, _log) = node.bytes_egress_strong(&app, false).await?;
    Ok(Json(BytesEgress {
        declared: node.declares_bytes_egress(&app.app_id, &app.bundle),
        switch,
    }))
}

/// The egress log, for the app's owner and admins.
pub(super) async fn bytes_egress_log(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<BytesEgressLog>> {
    let (_p, app) = manager(&node, &headers, &app_id).await?;
    let (_switch, rows) = node.bytes_egress_strong(&app, true).await?;
    Ok(Json(BytesEgressLog { rows }))
}

/// How a row names `caller`.
fn named(caller: &Caller) -> String {
    match caller {
        Caller::Account { account } => format!("account:{account}"),
        Caller::ApiKey { key, .. } => format!("key:{key}"),
        Caller::Visitor { key, .. } => format!("visitor:{key}"),
        Caller::Public => "public".to_owned(),
        Caller::App { .. } | Caller::System => "app".to_owned(),
    }
}

impl Node {
    /// Whether the release `app_id` runs from `bundle` declares `bytes.egress`.
    pub(crate) fn declares_bytes_egress(&self, app_id: &str, bundle: &str) -> bool {
        self.sys(|s| {
            let app = s.apps.get(app_id).filter(|a| a.bundle == bundle)?;
            let at = app.release.as_ref()?;
            Some(
                s.packages
                    .get(&at.package)?
                    .versions
                    .get(&at.version)?
                    .bytes_egress,
            )
        })
        .unwrap_or(false)
    }

    /// The app's bytes egress switch and, with `log`, its egress log, as its leader holds them.
    pub(crate) async fn bytes_egress_strong(
        &self,
        app: &AppRecord,
        log: bool,
    ) -> Result<(Option<EgressSwitch>, Vec<EgressRow>), ApiError> {
        type Answer = (Option<EgressSwitch>, Vec<EgressRow>);
        if let Some(g) = self.hosted(&app.app_id) {
            if let Ok(answer) = g.read_strong(|m, _| m.bytes_egress(log)).await {
                return Ok(answer);
            }
        }
        let body = json!({ "app": app.app_id, "strong": true, "egress": true, "log": log });
        for id in &app.replicas {
            let Some(addr) = self.sys(|s| s.replica_node(id).map(|n| n.addr.clone())) else {
                continue;
            };
            let Ok(v) = self.peer_forward(&addr, "internal/storage", &body).await else {
                continue;
            };
            let parsed = serde_json::from_value::<Option<EgressSwitch>>(v["switch"].clone())
                .and_then(|g| Ok((g, serde_json::from_value(v["rows"].clone())?)));
            if let Ok(answer) = parsed {
                return Ok::<Answer, ApiError>(answer);
            }
        }
        Err(ApiError::unavailable("no replica answered"))
    }

    /// Lets a stream of `refs` (hex) and `bytes` start to `caller`, who is outside the owner
    /// and the organization's members: only while the owner has the switch on, and after the
    /// app's leader logged it. Otherwise `404`, or `503` when it could not be logged.
    pub(crate) async fn egress_stream(
        &self,
        app: &AppRecord,
        caller: &Caller,
        refs: Vec<String>,
        bytes: u64,
    ) -> Result<(), ApiError> {
        let (switch, _log) = self.bytes_egress_strong(app, false).await?;
        if !switch.is_some_and(|s| s.on) {
            return Err(ApiError::not_found("no such stream"));
        }
        let a = self
            .call(&CallRequest::host(
                app.app_id.clone(),
                "__egressed",
                json!({ "refs": refs, "by": named(caller), "bytes": bytes }),
                Caller::System,
            ))
            .await?;
        if a.status != Status::Ok {
            return Err(ApiError::unavailable("the stream could not be logged"));
        }
        Ok(())
    }
}
