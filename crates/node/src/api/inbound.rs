//! An instance's inbound routes for its managers
//! ([The per-instance switch](https://calimero-network.github.io/core/protocol/inbound/#the-per-instance-switch)):
//!
//! - `GET /apps/{app}/inbound`: the routes the release it runs declares, each with its URL on
//!   this cluster, mode, methods, who may call it, and whether it is on.
//! - `PUT /apps/{app}/inbound/{route}`: switch a route off (`{ on: false }`) or back on, with a
//!   passkey either way (`SystemCmd::SetInboundRoute`). Off answers `404` at once.
//! - `GET /apps/{app}/inbound/deliveries`: the requests the routes took or refused on this
//!   node, newest kept ([`crate::inbound::Delivery`]): route, time, status, refusal code,
//!   size and duration, never a path, query, header, body or address.
//!
//! The instance's owner or an admin of its organization, as the bytes egress switch.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::bytes_egress::manager;
use super::{consent, ApiResult, ConfirmBody};
use crate::error::ApiError;
use crate::inbound::Delivery;
use crate::node::Node;
use crate::system::cluster_version::Feature;
use crate::system::SystemCmd;
use crate::types::AppRecord;

const MANAGES: &str = "manages its inbound routes"; // finishes "only the app's owner or an admin ..."

pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/apps/{app}/inbound", get(inbound_routes))
        .route("/apps/{app}/inbound/deliveries", get(inbound_deliveries))
        .route("/apps/{app}/inbound/{route}", put(inbound_switch))
}

/// One route of `GET /apps/{app}/inbound`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundRoute {
    /// The route's name.
    route: String,
    /// Where senders reach it on this cluster; none on a node that serves no apps domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// `call` or `view`.
    mode: String,
    /// The HTTP methods it takes.
    methods: Vec<String>,
    /// The scheme the node checks the signature with, `none` without one.
    verify: String,
    /// Who may call it, in words.
    callers: String,
    /// Whether its managers have it on.
    on: bool,
}

/// What `GET /apps/{app}/inbound` answers.
#[derive(Debug, Serialize, Deserialize)]
pub struct InboundRoutes {
    items: Vec<InboundRoute>,
}

/// What `GET /apps/{app}/inbound/deliveries` answers: this node's log, oldest first.
#[derive(Debug, Serialize, Deserialize)]
pub struct InboundDeliveries {
    items: Vec<Delivery>,
}

/// What `PUT /apps/{app}/inbound/{route}` takes.
#[derive(Deserialize)]
#[cfg_attr(test, derive(utoipa::ToSchema), schema(as = InboundSwitchBody))]
#[serde(deny_unknown_fields)]
pub struct SwitchBody {
    /// `false` switches the route off, `true` back on.
    on: bool,
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    confirm: Option<ConfirmBody>,
}

/// The routes the release `app` runs declares.
fn declared(node: &Node, app: &AppRecord) -> Vec<calimero_bundle::BundleInbound> {
    node.sys(|s| {
        let at = s.running_release(app)?;
        let v = s
            .packages
            .records
            .get(&at.package)?
            .versions
            .get(&at.version)?;
        Some(v.inbound.clone())
    })
    .unwrap_or_default()
}

fn package_of(node: &Node, app: &AppRecord) -> Option<String> {
    node.sys(|s| s.running_release(app).map(|at| at.package))
}

async fn inbound_routes(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<InboundRoutes>> {
    let (_p, app) = manager(&node, &headers, &app_id, MANAGES).await?;
    let host = package_of(&node, &app).and_then(|p| node.backend_host(&p));
    let scheme = if node
        .config
        .apps_domain
        .as_deref()
        .is_some_and(|d| d == "localhost" || d.ends_with(".localhost"))
    {
        "http"
    } else {
        "https"
    };
    let port = node
        .config
        .apps_domain
        .as_deref()
        .filter(|d| *d == "localhost" || d.ends_with(".localhost"))
        .and_then(|_| url::Url::parse(&node.config.public_url).ok()?.port())
        .map(|p| format!(":{p}"))
        .unwrap_or_default();
    let items = declared(&node, &app)
        .into_iter()
        .map(|r| InboundRoute {
            url: host
                .as_ref()
                .map(|h| format!("{scheme}://{h}{port}/{}/{}", app.app_id, r.route)),
            mode: match r.mode {
                calimero_bundle::InboundMode::Call => "call".to_owned(),
                calimero_bundle::InboundMode::View => "view".to_owned(),
            },
            methods: r.methods.clone(),
            verify: r.verify.name().to_owned(),
            callers: r.describe(),
            on: !app.inbound_off.contains(&r.route),
            route: r.route,
        })
        .collect();
    Ok(Json(InboundRoutes { items }))
}

async fn inbound_deliveries(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult<Json<InboundDeliveries>> {
    let (_p, app) = manager(&node, &headers, &app_id, MANAGES).await?;
    Ok(Json(InboundDeliveries {
        items: node.inbound.deliveries(&app.app_id),
    }))
}

async fn inbound_switch(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, route)): Path<(String, String)>,
    Json(body): Json<SwitchBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let (p, app) = manager(&node, &headers, &app_id, MANAGES).await?;
    if !declared(&node, &app).iter().any(|r| r.route == route) {
        return Err(ApiError::not_found(
            "the release declares no such inbound route",
        ));
    }
    node.require_features(&[Feature::InboundRoutes]).await?;
    let actor = p.account()?;
    let _consent = consent(
        &node,
        &p,
        &app.app_id,
        "__inbound_route",
        &json!({ "route": route, "on": body.on }),
        body.confirm,
    )
    .await?;
    let org = node.org_of(&app.org).map(Box::new);
    let _ok = node
        .sys_write(&SystemCmd::SetInboundRoute {
            app_id: app.app_id.clone(),
            route,
            on: body.on,
            actor,
            org,
        })
        .await?;
    Ok(Json(json!({})))
}
