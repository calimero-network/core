//! `/ops/apps/{app}/build`: the state an app had at a minute, built on the node reached
//! ([The state of a minute](https://calimero-network.github.io/core/protocol/operator/#the-state-of-a-minute)).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use super::{operator, ApiResult};
use crate::backup::chain::Want;
use crate::error::ApiError;
use crate::log_safe;
use crate::node::{off_workers, Node};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BuildBody {
    /// In Unix minutes: seconds since the epoch, divided by 60.
    minute: u64,
    #[serde(default)]
    founding: Option<String>,
    #[serde(default)]
    unproven: bool,
}

/// Build the state `app` had at the end of a minute. Answers once it is built.
pub(super) async fn ops_build(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(b): Json<BuildBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    operator(&node, &headers)?;
    // It opens the app's state here, as a restore does, and is judged on the same record.
    let (app, org) = node.app_now(&app_id, &[]).await?;
    let dirs = node.backup_dirs(&app);
    if dirs.is_empty() {
        return Err(ApiError::new(
            409,
            "NO_BACKUP_DIR",
            "this node has no --backup-dir or --restore-from to build from",
        ));
    }
    let release = node.own_release();
    if !node.sys(|s| s.release_may_hold_in(&app, Some(&release), org.as_deref())) {
        return Err(ApiError::forbidden(&format!(
            "this node runs release {release}, which is not approved for this app"
        )));
    }
    let want = Want {
        minute: b.minute,
        founding: b.founding,
        unproven: b.unproven,
    };
    // On a thread of its own: a caller that disconnects, or waits no longer, does not end it.
    tokio::task::spawn_blocking(move || node.build_state(&dirs, &app_id, &want))
        .await
        .map_err(|e| ApiError::internal(&e.to_string()))?
        .map(|built| Json(json!(built)))
}

/// How the last build of `app`'s state on this node went, or that it runs.
pub(super) async fn ops_build_status(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    operator(&node, &headers)?;
    let _known = node.app(&app_id).await?;
    let last = off_workers(|| node.build_status(&app_id))
        .map_err(|e| {
            let kind = log_safe::kind(e.as_ref());
            ApiError::internal(&format!("how the last build went does not read: {kind}"))
        })?
        .ok_or_else(|| {
            ApiError::not_found("no state of this app was asked for on this node in the last day")
        })?;
    Ok(Json(json!(last)))
}
