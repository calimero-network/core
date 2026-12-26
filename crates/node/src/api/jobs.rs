//! `POST /apps/{app}/jobs/{job}/cancel`: the app's owner cancels a running job, as its
//! submitter does with `jobs.cancel`.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use calimero_app_host::{JOB_ENDED, NO_SUCH_JOB};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::apps::hidden_from;
use super::{person, ApiResult};
use crate::app::Status;
use crate::error::ApiError;
use crate::node::Node;
use crate::types::Executor;

/// Cancels a running job: it ends `cancelled` and its active runs stop. The app's owner only,
/// in a passkey session.
pub(super) async fn cancel(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, job)): Path<(String, String)>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let p = person(&node, &headers).await?;
    let account = p.account()?;
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    p.within(&node, &app)?;
    if app.owner != account {
        let refused = ApiError::forbidden("only the app's owner cancels its jobs here");
        return Err(hidden_from(&node, &app, Some(&account), refused));
    }
    let no_such_job = || ApiError::new(404, NO_SUCH_JOB, "no such job");
    if app.executor != Executor::Component {
        return Err(no_such_job());
    }
    let a = node.cancel_job(&app, &job, p.caller, p.sys_index).await?;
    match (a.status, a.error.as_str()) {
        (Status::Ok, _) => Ok(Json(json!(JobCancelled { job }))),
        (_, Some(JOB_ENDED)) => Err(ApiError::new(409, JOB_ENDED, "the job has ended")),
        _ => Err(no_such_job()),
    }
}

/// What `POST /apps/{app}/jobs/{job}/cancel` answers: the job cancelled.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct JobCancelled {
    job: String,
}
