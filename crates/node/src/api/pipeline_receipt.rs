//! `GET /apps/{app}/pipeline-runs/{run}/receipt`: the node's signed statement of which code ran
//! on which job nodes over which inputs, and which files came out
//! ([`calimero_client::receipt`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use calimero_client::receipt::{
    CachedRun, FileRef, PipelineReceipt, RunEntry, StepReceipt, StepRunProof, RECEIPT_VERSION_JOBS,
    RECEIPT_VERSION_SIGNED,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::pipeline_access::{clean, reader, reads};
use super::{pipeline_gate, ApiResult, Principal};
use crate::attest::AttestationDoc;
use crate::component::{PipelineRun, PipelineState, RunInputRef, StepState};
use crate::error::ApiError;
use crate::node::{secret_params_key, shown_params, Node, PIPELINE_VIEW};
use crate::packages::pipelines::SELF_MODULE;

const RUN_NOT_ENDED: &str = "RUN_NOT_ENDED";
const BAD_VERSION: &str = "BAD_VERSION";

/// What the reserved view answers for a receipt: the record, the proof of each run it started
/// and, when asked for evidence, the attestation of each job key they name. Without it a proof
/// leaves out `job`, so a node on the release before reads the answer.
#[derive(Serialize, Deserialize)]
pub struct ReceiptSource {
    pub run: PipelineRun,
    pub proofs: BTreeMap<String, StepRunProof>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub jobs: BTreeMap<String, AttestationDoc>,
}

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

fn file_ref(f: &RunInputRef) -> FileRef {
    FileRef {
        id: f.id.clone(),
        size: f.size,
        sha256: f.sha256.clone(),
    }
}

/// A step's runs by index: the proof of each that ran, and the cache key of each that was
/// answered from the cache.
fn step_runs(step: &StepState, proofs: &BTreeMap<String, StepRunProof>) -> Vec<RunEntry> {
    let mut runs: Vec<RunEntry> = step
        .runs
        .iter()
        .filter_map(|id| proofs.get(id).cloned().map(|p| RunEntry::Ran(Box::new(p))))
        .collect();
    runs.extend(step.cached_keys.iter().map(|(index, key)| {
        RunEntry::Cached(CachedRun {
            index: *index,
            cached: true,
            cache_key: key.clone(),
        })
    }));
    runs.sort_by_key(|r| match r {
        RunEntry::Ran(p) => p.index,
        RunEntry::Cached(c) => c.index,
    });
    runs
}

/// The receipt of an ended pipeline run of `app`, made by the cluster `cluster` (hex identity);
/// `source` carries job evidence only when the view was asked for it (version 2). A secret param
/// is shown hashed under `secrets` (`secret_params_key`).
#[must_use]
pub fn build_receipt(
    version: u32,
    cluster: &str,
    app: &str,
    source: &ReceiptSource,
    secrets: &[u8; 32],
) -> PipelineReceipt {
    let run = &source.run;
    let proofs = &source.proofs;
    let mut modules = run.modules.clone();
    let _prev = modules.insert(SELF_MODULE.to_owned(), run.compute_bundle.clone());
    PipelineReceipt {
        version,
        cluster: cluster.to_owned(),
        app: app.to_owned(),
        run: run.id.clone(),
        pipeline: run.pipeline.clone(),
        release: run.version.clone(),
        pipeline_hash: run.hash.clone(),
        modules,
        inputs: run
            .inputs
            .iter()
            .map(|(name, ids)| {
                let files = ids
                    .iter()
                    .filter_map(|id| run.input_files.get(id))
                    .map(file_ref)
                    .collect();
                (name.clone(), files)
            })
            .collect(),
        params: shown_params(run, app, secrets),
        state: name_of(&run.state),
        start_ts_ms: run.start_ts_ms,
        end_ts_ms: run.end_ts_ms.unwrap_or_default(),
        steps: run
            .steps
            .iter()
            .map(|(name, step)| {
                (
                    name.clone(),
                    StepReceipt {
                        status: name_of(&step.status),
                        reason: step.reason.as_deref().map(clean),
                        runs: step_runs(step, proofs),
                    },
                )
            })
            .collect(),
        cost_so_far: run.cost.map(|_| run.cost_so_far.to_string()),
        job_attestations: source.jobs.clone(),
    }
}

/// The record of `app_id`'s ended pipeline run `run` as the app's leader holds it, with the
/// proof of each run it started (and, with `evidence`, of each job); `409 RUN_NOT_ENDED` while
/// it is running.
pub(super) async fn ended_run(
    node: &Node,
    app: &crate::types::AppRecord,
    run: &str,
    p: &Principal,
    evidence: bool,
) -> Result<ReceiptSource, ApiError> {
    let answer = node
        .view(&crate::node::ViewRequest {
            app_id: app.app_id.clone(),
            method: PIPELINE_VIEW.to_owned(),
            args: json!({ "run": run, "files": true, "receipt": true, "evidence": evidence }),
            caller: p.caller.clone(),
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?;
    if answer.result.is_null() {
        return Err(ApiError::not_found("no such pipeline run"));
    }
    let source: ReceiptSource =
        serde_json::from_value(answer.result).map_err(|e| ApiError::internal(&e.to_string()))?;
    if !p.runs_pipeline(&source.run.pipeline) {
        return Err(ApiError::not_found("no such pipeline run"));
    }
    let (started_by, readers) = (&source.run.caller, &source.run.readers);
    if !reads(node, app, &reader(p), started_by, readers) {
        return Err(ApiError::forbidden(
            "only a run's starter, its organization's owners and those granted it read its receipt or export its files",
        ));
    }
    if source.run.state == PipelineState::Running {
        return Err(ApiError::new(
            409,
            RUN_NOT_ENDED,
            "the pipeline run is still running; only a finished run has a receipt or an export",
        ));
    }
    Ok(source)
}

/// The signed receipt of a pipeline run that has ended. Only those who read the run in full read
/// it: it names every file's size and hash.
pub(super) async fn receipt(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, run)): Path<(String, String)>,
    Query(q): Query<ReceiptQuery>,
) -> ApiResult<Json<crate::node::SignedPipelineReceipt>> {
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
    let app = super::pipelines::component_app(&node, &app_id).await?;
    let p = pipeline_gate(&node, &headers, &app, false).await?;
    let evidence = version == RECEIPT_VERSION_JOBS;
    let source = ended_run(&node, &app, &run, &p, evidence).await?;
    let receipt = build_receipt(
        version,
        &hex::encode(node.cluster_identity()),
        &app_id,
        &source,
        &secret_params_key(node.cluster_key()),
    );
    let receipt: Value =
        serde_json::to_value(&receipt).map_err(|e| ApiError::internal(&e.to_string()))?;
    Ok(Json(node.sign_pipeline_receipt(receipt)))
}
