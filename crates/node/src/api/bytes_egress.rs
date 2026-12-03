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
use crate::component::blobs::{EgressRow, EgressState, EgressSwitch, EgressTotals};
use crate::error::ApiError;
use crate::node::{require_caught_up, CallRequest, Node};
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

/// What `GET /apps/{app}/egress/bytes/log` and `GET /apps/{app}/export/log` answer.
#[derive(Debug, Serialize, Deserialize)]
pub struct BytesEgressLog {
    /// The newest rows, oldest first.
    pub(super) rows: Vec<EgressRow>,
    /// Streams and bytes ever logged, which trimming the rows does not lower.
    pub(super) totals: EgressTotals,
}

/// The caller and the app, when the caller is the app's owner or manages its organization's
/// apps; anyone else is refused as for an app they cannot see. `what` finishes "only the app's
/// owner or an admin of its organization ...".
pub(super) async fn manager(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
    what: &str,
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
    require_caught_up(node.org_fresh(&app.org).await)?;
    p.within(node, &app)?;
    if !manages_app(node, &app, p.caller.account()) {
        let refused = ApiError::forbidden(&format!(
            "only the app's owner or an admin of its organization {what}"
        ));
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
    let (p, app) = manager(&node, &headers, &app_id, "sets its bytes egress").await?;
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
                json!({ "on": body.on, "by": format!("account:{account}"), "epoch": app.egress_epoch }),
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
    let (_p, app) = manager(&node, &headers, &app_id, "reads its bytes egress").await?;
    let state = node.bytes_egress_strong(&app, false).await?;
    Ok(Json(BytesEgress {
        declared: node.declares_bytes_egress(&app.app_id, &app.bundle),
        switch: state.switch.map(|s| EgressSwitch {
            on: s.on && s.epoch == app.egress_epoch,
            ..s
        }),
    }))
}

/// The egress log, for the app's owner and admins.
pub(super) async fn bytes_egress_log(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<BytesEgressLog>> {
    let (_p, app) = manager(&node, &headers, &app_id, "reads its bytes egress log").await?;
    let EgressState { rows, totals, .. } = node.bytes_egress_strong(&app, true).await?;
    Ok(Json(BytesEgressLog { rows, totals }))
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
            Some(s.declares_bytes_egress(app.release.as_ref()))
        })
        .unwrap_or(false)
    }

    /// The app's bytes egress switch and, with `log`, its log, as its leader holds them.
    pub(crate) async fn bytes_egress_strong(
        &self,
        app: &AppRecord,
        log: bool,
    ) -> Result<EgressState, ApiError> {
        if let Some(g) = self.hosted(&app.app_id) {
            if let Ok(state) = g.read_strong(|m, _| m.bytes_egress(log)).await {
                return Ok(state);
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
            if let Ok(state) = serde_json::from_value(v) {
                return Ok(state);
            }
        }
        Err(ApiError::unavailable("no replica answered"))
    }

    /// Whether the release running `bundle` declares `bytes.egress` and the owner's switch is on
    /// under the app's current `egress_epoch` (`on_under`: the one it is on under).
    pub(crate) fn egress_open(&self, app_id: &str, bundle: &str, on_under: Option<u64>) -> bool {
        let current = self.sys(|s| s.apps.get(app_id).map(|a| a.egress_epoch));
        on_under.is_some() && on_under == current && self.declares_bytes_egress(app_id, bundle)
    }

    /// [`Self::egress_open`] as the app's leader and a caught-up system state hold it; closed
    /// when either cannot be read.
    pub(crate) async fn egress_open_now(&self, app: &AppRecord) -> bool {
        if !self.org_fresh_from(None, &app.org).await {
            return false;
        }
        let state = self.bytes_egress_strong(app, false).await.ok();
        self.egress_open(
            &app.app_id,
            &app.bundle,
            state.as_ref().and_then(EgressState::on_under),
        )
    }

    /// Records an export by `account` of `refs` (hex) and `bytes` in the app's export log, as the
    /// app's leader writes it, before any byte leaves: `503` when it was not logged.
    pub(crate) async fn log_export(
        &self,
        app: &AppRecord,
        account: &str,
        refs: Vec<String>,
        bytes: u64,
    ) -> Result<(), ApiError> {
        let by = format!("account:{account}");
        let a = self
            .call(&CallRequest::host(
                app.app_id.clone(),
                "__exported",
                json!({ "refs": refs, "by": by, "bytes": bytes }),
                Caller::System,
            ))
            .await?;
        if a.status != Status::Ok {
            return Err(ApiError::unavailable("the export could not be logged"));
        }
        Ok(())
    }

    /// Lets a stream of `refs` (hex) and `bytes` start to a non-member `caller` once the app's
    /// leader logged it, while egress is open; otherwise `404`, or `503` when it was not logged.
    pub(crate) async fn egress_stream(
        &self,
        app: &AppRecord,
        caller: &Caller,
        refs: Vec<String>,
        bytes: u64,
    ) -> Result<(), ApiError> {
        require_caught_up(self.org_fresh_from(None, &app.org).await)?;
        let state = self.bytes_egress_strong(app, false).await?;
        if !self.egress_open(&app.app_id, &app.bundle, state.on_under()) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_names_anonymous_callers_as_a_visitor_key_or_public() {
        let visitor = Caller::Visitor {
            link: "l".to_owned(),
            key: "ab".to_owned(),
        };
        assert_eq!(named(&visitor), "visitor:ab");
        assert_eq!(named(&Caller::Public), "public");
    }
}
