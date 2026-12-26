//! `GET /apps/{app}/jobs/{job}/receipt`: the node's signed statement of which code ran on which
//! job nodes over which inputs, and which files it delivered ([`calimero_client::receipt::JobReceipt`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use calimero_client::receipt::{
    JobReceipt, JobUsage, RECEIPT_VERSION_JOBS, RECEIPT_VERSION_SIGNED,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::apps::hidden_from;
use super::{person, ApiResult};
use crate::component::job_receipts::JobReceiptSource;
use crate::error::ApiError;
use crate::job_wire::caller_bytes;
use crate::node::{Node, JOB_RECEIPT_VIEW};
use crate::types::Executor;

const BAD_VERSION: &str = "BAD_VERSION";
/// The module name a receipt gives the job's own compute component.
const SELF_MODULE: &str = "self";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReceiptQuery {
    version: Option<u64>,
}

/// The name a unit enum serializes to.
fn name_of<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The receipt of an ended job of `app`, made by the cluster `cluster` (hex identity); `source`
/// carries what each job signed and the attestations only when it was read for them (version 2).
#[must_use]
pub fn build_job_receipt(
    version: u32,
    cluster: &str,
    app: &str,
    source: &JobReceiptSource,
) -> JobReceipt {
    let job = &source.job;
    let mut modules: BTreeMap<String, String> = (source.pins.iter())
        .filter(|p| !p.refused)
        .map(|p| (format!("{}@{}", p.package, p.version), p.compute.clone()))
        .collect();
    if let Some(own) = &job.compute_bundle {
        let _prev = modules.insert(SELF_MODULE.to_owned(), own.clone());
    }
    let (submitter, owner) = match version {
        RECEIPT_VERSION_JOBS => (
            caller_bytes(&job.principal)
                .map(hex::encode)
                .unwrap_or_default(),
            job.owner.clone(),
        ),
        _ => Default::default(),
    };
    JobReceipt {
        version,
        cluster: cluster.to_owned(),
        app: app.to_owned(),
        job: job.id.clone(),
        release: job.release.clone(),
        runner: job.runner.clone(),
        state: name_of(&job.state),
        reason: job.reason.clone(),
        created_ts_ms: job.created_ts_ms,
        submitter,
        owner,
        yaml: source.yaml.clone(),
        inputs: source.inputs.clone(),
        modules,
        deliveries: source.deliveries.clone(),
        runs: source.runs.clone(),
        resumed_from: job.resumed_from.clone(),
        inherited: source.inherited.clone(),
        usage: JobUsage {
            fuel: job.budget.used.fuel.to_string(),
            wall_ms: job.budget.used.wall_ms.to_string(),
        },
        job_attestations: source.attestations.clone(),
    }
}

/// The signed receipt of a job that has ended and whose runs all have. The app's owner only, in a
/// passkey session: it names every file, run and job node of the job.
pub(super) async fn receipt(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, job)): Path<(String, String)>,
    Query(q): Query<ReceiptQuery>,
) -> ApiResult<Json<crate::node::SignedJobReceipt>> {
    let version = match q.version.map(u32::try_from) {
        None => RECEIPT_VERSION_SIGNED,
        Some(Ok(v)) if [RECEIPT_VERSION_SIGNED, RECEIPT_VERSION_JOBS].contains(&v) => v,
        Some(_) => {
            return Err(ApiError::bad_request(
                BAD_VERSION,
                &format!("a receipt is version {RECEIPT_VERSION_SIGNED} or {RECEIPT_VERSION_JOBS}"),
            ))
        }
    };
    let app_id = node.canonical_app_id(&app_id);
    let p = person(&node, &headers).await?;
    let account = p.account()?;
    let app = node.app_caught_up(&app_id, p.sys_index).await?;
    p.within(&node, &app)?;
    if app.owner != account {
        let refused = ApiError::forbidden("only the app's owner reads a job's receipt here");
        return Err(hidden_from(&node, &app, Some(&account), refused));
    }
    if app.executor != Executor::Component {
        return Err(ApiError::not_found("no such job"));
    }
    let answer = node
        .view(&crate::node::ViewRequest::new(
            app_id.clone(),
            JOB_RECEIPT_VIEW.to_owned(),
            json!({ "job": job, "evidence": version == RECEIPT_VERSION_JOBS }),
            p.caller.clone(),
        ))
        .await?;
    let source: JobReceiptSource =
        serde_json::from_value(answer.result).map_err(|e| ApiError::internal(&e.to_string()))?;
    Ok(Json(node.signed_job_receipt(&app_id, version, &source)?))
}
