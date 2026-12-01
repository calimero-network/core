//! `POST /apps/{app}/pipelines/{name}/runs`, `GET /apps/{app}/pipeline-runs[/{run}]` and
//! `POST /apps/{app}/pipeline-runs/{run}/cancel`: starting, reading and cancelling a pipeline
//! run of the release the app runs. Those who may handle the app's files start, cancel and
//! retry; who may reach it reads. A start is judged against the pinned pipeline first.
//! A linked app starts, reads and cancels runs of its own through a cross-app call
//! ([Runs an app starts](https://calimero-network.github.io/core/protocol/compute-actions/#runs-an-app-starts)).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use calimero_identity::sha256;
use calimero_pipeline::{
    estimate, worst_case_cost, Caps, Env, InputKind, Limits, Param, ParamType, Pipeline,
    PriceTable, MAX_RUN_FILES,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::files::key_files;
use super::{
    may_handle_files, pipeline_gate, read_only_in, signed_in, typed_id, ApiResult, Principal,
};
use crate::app::Status;
use crate::component::run_keys::{
    valid_run_id, RunKeyGrant, SecretKey, NOT_PREPARED, NOT_YOUR_PREPARED_RUN, PREPARED_RUN_TTL_MS,
    TOO_MANY_PREPARED,
};
use crate::component::{
    idem_key, parse_hex32, CostCap, FanOut, PipelineStartEntry, PipelineState, Retention,
    RunInputRef, StepStatus, INPUT_NOT_HELD, KEY_TAKEN, TOO_MANY_PIPELINE_RUNS,
};
use crate::error::ApiError;
use crate::node::{Node, PIPELINE_VIEW};
use crate::packages::pipelines::SELF_MODULE;
use crate::system::cluster_version::Feature;
use crate::types::{AppRecord, Caller, Executor};

const MAX_PARAM_STRING_BYTES: usize = 4096; // a string param's value

/// The refusal for a pipeline the app's release does not register.
pub const NO_SUCH_PIPELINE: &str = "NO_SUCH_PIPELINE";
const BAD_INPUTS: &str = "BAD_INPUTS";
const BAD_RUN: &str = "BAD_RUN";
const NOT_PREPARED_CODE: &str = "NOT_PREPARED";
const INPUT_EXPIRED: &str = "INPUT_EXPIRED";
const BAD_PARAMS: &str = "BAD_PARAMS";
const ONE_SERVICE: &str = "PIPELINES_NEED_ONE_SERVICE";
const NO_PRICE_TABLE: &str = "NO_PRICE_TABLE";
const BAD_MAX_COST: &str = "BAD_MAX_COST";
const BAD_LIMITS: &str = "BAD_LIMITS";
const LIMIT_EXCEEDS_CAP: &str = "LIMIT_EXCEEDS_CAP";
const STILL_RUNNING: &str = "STILL_RUNNING";
const KEY_REUSED: &str = "IDEMPOTENCY_KEY_REUSED";
const BAD_KEY: &str = "BAD_IDEMPOTENCY_KEY";
const BAD_APP_CALL: &str = "BAD_PIPELINE_CALL"; // an app's pipeline call of the wrong kind or shape
const MAX_COST_REQUIRED: &str = "MAX_COST_REQUIRED"; // a start by no person without `maxCost`
const MAX_IDEMPOTENCY_KEY_BYTES: usize = 256; // a CI job or request id fits; the key is only hashed

/// An input that is a file id the app does not hold: a file is forgotten once nothing refers to
/// it, so this cannot tell one that was never there from one that expired.
fn expired(caller: &Caller) -> ApiError {
    let message = match caller {
        Caller::App { .. } => {
            "an input is not a file the pipeline app holds; an app cannot pass its own files"
        }
        _ => "an input is not a file this app holds; it may have expired",
    };
    ApiError::new(410, INPUT_EXPIRED, message)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StartBody {
    #[serde(default)]
    inputs: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    params: BTreeMap<String, Value>,
    /// Micro-units, a decimal string: the run starts no step run that could take it past this.
    #[serde(default)]
    max_cost: Option<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
    /// A run prepared ahead (`POST /apps/{app}/pipeline-runs/prepare`): the run starts under its id.
    #[serde(default)]
    run: Option<String>,
}

/// The compute methods of each module a pipeline names, by the name as written.
type Methods = BTreeMap<String, BTreeMap<String, Caps>>;

/// `self` (the run's own compute component) and every pinned module with their methods.
async fn module_methods(
    node: &Node,
    compute_bundle: &str,
    modules: &BTreeMap<String, String>,
) -> Result<Methods, ApiError> {
    let mut out = Methods::new();
    let own = (SELF_MODULE, compute_bundle);
    for (name, hash) in
        std::iter::once(own).chain(modules.iter().map(|(n, h)| (n.as_str(), h.as_str())))
    {
        let methods = node.caps_of_component(hash).await?;
        let _prev = out.insert(name.to_owned(), (*methods).clone());
    }
    Ok(out)
}

/// The cost cap of a start: the operator's price table read fresh, the pipeline's worst case
/// under it, and the cap. A cap with no table is refused.
async fn cost_cap(
    node: &Node,
    pipeline: &Pipeline,
    modules: &Methods,
    max_cost: Option<&str>,
) -> Result<Option<CostCap>, ApiError> {
    let Some(max) = max_cost else { return Ok(None) };
    let max_cost = max.parse::<u64>().map_err(|_| {
        ApiError::bad_request(BAD_MAX_COST, "maxCost is a whole number of micro-units")
    })?;
    let _caught_up = node.sys_fresh().await;
    let Some(table) = node.sys(|s| s.price_table) else {
        return Err(ApiError::new(
            409,
            NO_PRICE_TABLE,
            "the operator has not set a price table, so a cost cap cannot be priced",
        ));
    };
    let env = Env {
        default_module: Some(SELF_MODULE.to_owned()),
        modules: modules.clone(),
        pools: BTreeMap::new(),
    };
    let worst = worst_case_cost(pipeline, &env, &table);
    Ok(Some(CostCap {
        max_cost,
        price_version: table.version,
        table,
        worst_case: u64::try_from(worst).unwrap_or(u64::MAX),
    }))
}

/// The bound inputs of a start, each within its declaration; an input left unbound must have a
/// default. Whether a file is held is the leader's to judge, not this function's.
pub fn check_inputs(
    pipeline: &Pipeline,
    given: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeMap<String, Vec<String>>, ApiError> {
    let bad = |message: String| ApiError::bad_request(BAD_INPUTS, &message);
    if let Some(name) = given.keys().find(|n| !pipeline.inputs.contains_key(*n)) {
        return Err(bad(format!("`{name}` is not an input of the pipeline")));
    }
    let mut bound = BTreeMap::new();
    for (name, input) in &pipeline.inputs {
        let files = given.get(name).cloned().unwrap_or_default();
        if files.is_empty() && input.default.is_none() {
            return Err(bad(format!("input `{name}` needs at least one file")));
        }
        let most = match input.kind {
            InputKind::Files => input.max_items.map(|n| n as usize),
            InputKind::Artifact | InputKind::Table => Some(1),
        };
        if most.is_some_and(|m| files.len() > m) {
            return Err(bad(format!(
                "input `{name}` takes at most {} file(s)",
                most.unwrap_or(0)
            )));
        }
        let _prev = bound.insert(name.clone(), files);
    }
    if bound.values().map(Vec::len).sum::<usize>() > MAX_RUN_FILES {
        return Err(bad(format!("a run takes at most {MAX_RUN_FILES} files")));
    }
    Ok(bound)
}

fn param_fits(name: &str, param: &Param, value: &Value) -> Result<(), String> {
    let wrong = || format!("param `{name}` is not within its declaration");
    match (param.ty, value) {
        (ParamType::Number, Value::Number(n)) => {
            let x = n.as_f64().ok_or_else(wrong)?;
            if param.min.is_some_and(|m| x < m) || param.max.is_some_and(|m| x > m) {
                return Err(wrong());
            }
        }
        (ParamType::String, Value::String(s)) if s.len() <= MAX_PARAM_STRING_BYTES => {}
        (ParamType::Boolean, Value::Bool(_)) => {}
        _ => return Err(format!("param `{name}` has the wrong type")),
    }
    let same = |a: &Value, b: &Value| match (a.as_f64(), b.as_f64()) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    };
    match &param.values {
        Some(allowed) if !allowed.iter().any(|a| same(a, value)) => Err(wrong()),
        _ => Ok(()),
    }
}

/// The params of a start: each declared one given and within its declaration, or its default.
pub fn check_params(
    pipeline: &Pipeline,
    given: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>, ApiError> {
    let bad = |message: String| ApiError::bad_request(BAD_PARAMS, &message);
    if let Some(name) = given.keys().find(|n| !pipeline.params.contains_key(*n)) {
        return Err(bad(format!("`{name}` is not a param of the pipeline")));
    }
    let mut out = BTreeMap::new();
    for (name, param) in &pipeline.params {
        let value = match given.get(name).or(param.default.as_ref()) {
            Some(v) => v.clone(),
            None => return Err(bad(format!("param `{name}` needs a value"))),
        };
        param_fits(name, param, &value).map_err(bad)?;
        let _prev = out.insert(name.clone(), value);
    }
    Ok(out)
}

/// A run reads the app's sealed files and spends its payer's compute: only those who may handle
/// the app's files start, cancel or retry one, and never from a read-only team row.
async fn may_run(
    node: &Node,
    app: &crate::types::AppRecord,
    account: &str,
    sys_index: Option<u64>,
) -> Result<(), ApiError> {
    if !node.sys(|s| may_handle_files(s, app, Some(account))) {
        return Err(ApiError::forbidden(
            "only the app's owner and its organization's members run its pipelines",
        ));
    }
    if read_only_in(node, app, Some(account), sys_index).await {
        return Err(ApiError::forbidden("read-only in this team"));
    }
    Ok(())
}

/// The app and caller of a request that runs pipelines: signed in and allowed to handle files.
async fn runner(
    node: &Node,
    headers: &HeaderMap,
    app_id: &str,
    action: &str,
) -> Result<(AppRecord, Principal), ApiError> {
    let app = component_app(node, app_id).await?;
    let p = pipeline_gate(node, headers, &app, true).await?;
    let Some(account) = p.caller.account() else {
        return Err(ApiError::unauthenticated(&format!(
            "sign in to {action} a pipeline run"
        )));
    };
    may_run(node, &app, account, p.sys_index).await?;
    Ok((app, p))
}

/// Refuses a pipeline key a pipeline it does not name.
fn named(p: &Principal, pipeline: &str) -> Result<(), ApiError> {
    if p.runs_pipeline(pipeline) {
        return Ok(());
    }
    Err(ApiError::forbidden(
        "this API key is not scoped to this pipeline",
    ))
}

/// Whether the run `view` shows is one `p` reaches ([`named`] for a run that already is).
fn shows(p: &Principal, view: &Value) -> bool {
    view["pipeline"]
        .as_str()
        .is_some_and(|name| p.runs_pipeline(name))
}

pub(super) async fn component_app(
    node: &Node,
    app_id: &str,
) -> Result<crate::types::AppRecord, ApiError> {
    let app = node.app(app_id).await?;
    if app.executor != Executor::Component {
        return Err(ApiError::not_found("no such pipeline run"));
    }
    Ok(app)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ValidateBody {
    source: String,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

/// `POST /pipelines/validate`: every problem of `source`, structural, or with a release the
/// caller sees also against that release's compute methods, modules and the cluster's pools.
pub(super) async fn validate(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<ValidateBody>,
) -> ApiResult<Json<crate::packages::pipelines::PipelineValidation>> {
    let principal = signed_in(&node, &headers).await?;
    let account = principal.account()?;
    let release = match (&body.package, &body.version) {
        (None, None) => None,
        (Some(package), Some(version)) => {
            node.sys_fresh_from(principal.sys_index).await;
            let found = node.sys(|s| {
                let v = s.release_used(package, version, &account)?;
                let p = s.package_used(package, &account, false)?;
                Some((p.signer_id.clone(), v.clone()))
            });
            Some(found.ok_or_else(|| ApiError::not_found("no such package version"))?)
        }
        _ => {
            return Err(ApiError::bad_request(
                "BAD_RELEASE",
                "give both package and version, or neither",
            ))
        }
    };
    let answer = node
        .validate_pipeline(
            body.source.as_bytes(),
            release.as_ref().map(|(signer, v)| (signer.as_str(), v)),
            &account,
        )
        .await?;
    Ok(Json(answer))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct EstimateBody {
    /// File ids per input; only counted, never checked for being held.
    #[serde(default)]
    inputs: Option<BTreeMap<String, Vec<String>>>,
    /// File counts per input, instead of ids.
    #[serde(default)]
    counts: Option<BTreeMap<String, u32>>,
    #[serde(default)]
    params: BTreeMap<String, Value>,
}

/// File counts per input from either form of the body; an input not given counts as `maxItems`.
fn input_counts(
    pipeline: &Pipeline,
    body: &EstimateBody,
) -> Result<BTreeMap<String, u32>, ApiError> {
    let bad = |message: String| ApiError::bad_request(BAD_INPUTS, &message);
    let counts: BTreeMap<String, u32> = match (&body.inputs, &body.counts) {
        (Some(_), Some(_)) => return Err(bad("give inputs or counts, not both".into())),
        (Some(given), None) => {
            if given.values().map(Vec::len).sum::<usize>() > MAX_RUN_FILES {
                return Err(bad(format!("a run takes at most {MAX_RUN_FILES} files")));
            }
            given
                .iter()
                .map(|(n, ids)| (n.clone(), u32::try_from(ids.len()).unwrap_or(u32::MAX)))
                .collect()
        }
        (None, Some(counts)) => counts.clone(),
        (None, None) => BTreeMap::new(),
    };
    match counts.keys().find(|n| !pipeline.inputs.contains_key(*n)) {
        Some(name) => Err(bad(format!("`{name}` is not an input of the pipeline"))),
        None => Ok(counts),
    }
}

/// `POST /apps/{app}/pipelines/{name}/estimate`: runs, fuel and cost of a run of the pinned
/// pipeline for the given input counts. Reads only; a start's gate applies.
pub(super) async fn estimate_run(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, name)): Path<(String, String)>,
    Json(body): Json<EstimateBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let (app, p) = runner(&node, &headers, &app_id, "estimate").await?;
    named(&p, &name)?;
    let no_pipeline = || {
        ApiError::new(
            404,
            NO_SUCH_PIPELINE,
            "the app's release has no such pipeline",
        )
    };
    let release = node.release_of_app(&app).ok_or_else(no_pipeline)?;
    let registered = release
        .version
        .pipelines
        .get(&name)
        .ok_or_else(no_pipeline)?;
    let Some(compute_bundle) = release.version.compute.get("").cloned() else {
        return Err(no_pipeline());
    };
    let modules = registered
        .modules
        .iter()
        .map(|(name, pin)| (name.clone(), pin.compute.clone()))
        .collect();
    let pipeline = node.pipeline_by_hash(&registered.hash).await?;
    let _params = check_params(&pipeline, &body.params)?;
    let counts = input_counts(&pipeline, &body)?;
    let env = Env {
        default_module: Some(SELF_MODULE.to_owned()),
        modules: module_methods(&node, &compute_bundle, &modules).await?,
        pools: BTreeMap::new(),
    };
    let _caught_up = node.sys_fresh().await;
    let table = node.sys(|s| s.price_table);
    let e = estimate(&pipeline, &env, &counts, table.as_ref());
    let steps: BTreeMap<String, StepEstimate> = e
        .steps
        .iter()
        .map(|(step, s)| {
            (
                step.clone(),
                StepEstimate {
                    runs: s.runs.to_string(),
                    fuel: s.fuel.to_string(),
                    cost: s.cost.map(|c| c.to_string()),
                },
            )
        })
        .collect();
    let priced = e.cost.zip(table);
    Ok(Json(json!(RunEstimate {
        steps,
        fuel: e.fuel.to_string(),
        cost: priced.map(|(cost, _)| cost.to_string()),
        price_version: priced.map(|(_, t)| t.version),
    })))
}

/// A pipeline key starts a run only over files its pipelines' runs already took in or made, or
/// that it uploaded: another file is answered as one the app does not hold.
async fn key_takes_in(
    node: &Node,
    app: &AppRecord,
    p: &Principal,
    inputs: &BTreeMap<String, Vec<String>>,
) -> Result<(), ApiError> {
    let Some(held) = key_files(node, app, p).await? else {
        return Ok(());
    };
    let own = p.uploader();
    for raw in inputs.values().flatten().filter_map(|id| parse_hex32(id)) {
        if held.contains(&raw) {
            continue;
        }
        match node.file_record_strong(app, &raw).await {
            Some(Some((_, seal))) if own.is_some() && seal.uploader == own => {}
            Some(_) => return Err(expired(&p.caller)),
            None => return Err(ApiError::unavailable("the app's leader did not answer")),
        }
    }
    Ok(())
}

/// `410 NOT_PREPARED` unless the caller prepared the run, and it
/// still waits for its start (read from the app's leader).
async fn check_prepared(
    node: &Node,
    app: &AppRecord,
    caller: &Caller,
    uploader: Option<&str>,
    run: &str,
) -> Result<(), ApiError> {
    let held = node
        .view(&crate::node::ViewRequest {
            app_id: app.app_id.clone(),
            method: crate::node::PREPARED_RUN_VIEW.to_owned(),
            args: json!({ "run": run }),
            caller: caller.clone(),
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?
        .result;
    match (held["uploader"].as_str(), uploader) {
        (Some(held), Some(own)) if held == own => Ok(()),
        _ => Err(not_prepared()),
    }
}

fn not_prepared() -> ApiError {
    ApiError::new(
        410,
        NOT_PREPARED_CODE,
        "no such run is prepared by this caller: it may have started, expired or never been prepared",
    )
}

/// Release a run prepared and not started, which frees its place and shreds its key.
pub(super) async fn discard(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, run)): Path<(String, String)>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let (app, p) = runner(&node, &headers, &app_id, "start").await?;
    node.require_features(&[Feature::PreparedRuns]).await?;
    let Some(uploader) = p.uploader() else {
        return Err(ApiError::forbidden(
            "only an account releases a prepared run",
        ));
    };
    if !valid_run_id(&run) {
        return Err(ApiError::bad_request(BAD_RUN, "not a run id"));
    }
    let a = node
        .discard_prepared_run(&app, &run, &uploader, p.caller.clone(), p.sys_index)
        .await?;
    match (a.status, a.error.as_str()) {
        (Status::Ok, _) => Ok(Json(json!({}))),
        (_, Some(NOT_YOUR_PREPARED_RUN)) => {
            Err(ApiError::not_found("no such prepared run of yours"))
        }
        _ => Err(ApiError::internal("the run was not released")),
    }
}

/// What `POST /apps/{app}/pipeline-runs/prepare` answers: the run reserved, and how long it waits.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PipelinePrepared {
    run: String,
    expires_in_secs: u64,
}

/// Reserve a run: its inputs are uploaded into it (`?run=` on a file upload) sealed under its own
/// key from the first byte, then it is started under its id (`run` on the start). A run not
/// started in time is dropped and its key shredded.
pub(super) async fn prepare(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let (app, p) = runner(&node, &headers, &app_id, "start").await?;
    node.require_upgraded_nodes().await?;
    node.require_features(&[Feature::RunScopedFiles, Feature::PreparedRuns])
        .await?;
    let Some(uploader) = p.uploader() else {
        return Err(ApiError::forbidden("only an account prepares a run"));
    };
    let run = typed_id::<12>();
    let a = node
        .prepare_pipeline_run(&app, &run, &uploader, p.caller.clone(), p.sys_index)
        .await?;
    match (a.status, a.error.as_str()) {
        (Status::Ok, _) => Ok(Json(json!(PipelinePrepared {
            run,
            expires_in_secs: PREPARED_RUN_TTL_MS / 1000,
        }))),
        (_, Some(TOO_MANY_PREPARED)) => Err(ApiError::new(
            429,
            "TOO_MANY_PREPARED_RUNS",
            "the app holds as many prepared runs as it may; start or let one expire",
        )),
        _ => Err(ApiError::internal("the run was not prepared")),
    }
}

/// Starts a run of the named pipeline of the release the app runs.
pub(super) async fn start(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, name)): Path<(String, String)>,
    Json(body): Json<StartBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let app_id = node.canonical_app_id(&app_id);
    let (app, p) = runner(&node, &headers, &app_id, "start").await?;
    named(&p, &name)?;
    node.require_upgraded_nodes().await?;
    if let Some(run) = &body.run {
        node.require_features(&[Feature::PreparedRuns]).await?;
        if !valid_run_id(run) {
            return Err(ApiError::bad_request(BAD_RUN, "not a run id"));
        }
    }
    let key = body.idempotency_key.clone();
    let launch = launch_of(&node, &app, name, body).await?;
    key_takes_in(&node, &app, &p, &launch.inputs).await?;
    start_launch(
        &node,
        &app,
        p.caller.clone(),
        p.uploader(),
        p.sys_index,
        key.as_deref(),
        launch,
    )
    .await
}

/// A start of the pipeline `name` of the release `app` runs, checked against its declarations.
async fn launch_of(
    node: &Node,
    app: &AppRecord,
    name: String,
    body: StartBody,
) -> Result<Launch, ApiError> {
    let no_pipeline = || {
        ApiError::new(
            404,
            NO_SUCH_PIPELINE,
            "the app's release has no such pipeline",
        )
    };
    let release = node.release_of_app(app).ok_or_else(no_pipeline)?;
    let registered = release
        .version
        .pipelines
        .get(&name)
        .ok_or_else(no_pipeline)?;
    let compute_bundle = match (
        release.version.compute.len(),
        release.version.compute.get(""),
    ) {
        (1, Some(hash)) => hash.clone(),
        _ => {
            return Err(ApiError::new(
                422,
                ONE_SERVICE,
                "pipelines run on a package with one service",
            ))
        }
    };
    let modules = registered
        .modules
        .iter()
        .map(|(name, pin)| (name.clone(), pin.compute.clone()))
        .collect();
    let pipeline = node.pipeline_by_hash(&registered.hash).await?;
    let inputs = check_inputs(&pipeline, &body.inputs)?;
    let params = check_params(&pipeline, &body.params)?;
    Ok(Launch {
        name,
        version: release.at.version.clone(),
        hash: registered.hash.clone(),
        compute_bundle,
        modules,
        pipeline,
        inputs,
        params,
        limits: BTreeMap::new(),
        retry_of: None,
        prepared: body.run,
        max_cost: body.max_cost,
    })
}

/// Everything a new pipeline run is made of: what a start takes from the request and the pinned
/// release, or a retry from the run it repeats.
#[derive(Clone)]
struct Launch {
    name: String,
    version: String,
    hash: String,
    compute_bundle: String,
    modules: BTreeMap<String, String>,
    pipeline: Arc<Pipeline>,
    inputs: BTreeMap<String, Vec<String>>,
    params: BTreeMap<String, Value>,
    limits: BTreeMap<String, Limits>,
    retry_of: Option<String>,
    /// The run a start takes over from `prepare`.
    prepared: Option<String>,
    max_cost: Option<String>,
}

/// Checks the inputs are held, prices the cost cap and logs the start on the app's leader. A
/// run an idempotency key already started is answered again while the app keeps it.
async fn start_launch(
    node: &Node,
    app: &AppRecord,
    caller: Caller,
    uploader: Option<String>,
    sys_index: Option<u64>,
    key: Option<&str>,
    launch: Launch,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if launch.max_cost.is_none() && !matches!(caller, Caller::Account { .. }) {
        return Err(ApiError::bad_request(
            MAX_COST_REQUIRED,
            "a pipeline run started by an API key or an app needs maxCost",
        ));
    }
    if key.is_some_and(|k| k.is_empty() || k.len() > MAX_IDEMPOTENCY_KEY_BYTES) {
        return Err(ApiError::bad_request(
            BAD_KEY,
            "an idempotency key is 1 to 256 bytes",
        ));
    }
    let key = key.map(|k| hex::encode(sha256(idem_key(&caller, k).as_bytes())));
    if let Some(key) = &key {
        if let Some(answer) = started_before(node, app, &caller, key, &launch).await? {
            return Ok((StatusCode::OK, Json(json!(answer))));
        }
    }
    // After the idempotency answer: a retry of a start that succeeded finds its run, not a refusal.
    if let Some(run) = &launch.prepared {
        check_prepared(node, app, &caller, uploader.as_deref(), run).await?;
    }
    let run = launch.prepared.clone().unwrap_or_else(typed_id::<12>);
    let names: Vec<&str> = uploader.as_deref().into_iter().collect();
    for id in launch.inputs.values().flatten() {
        let raw = parse_hex32(id)
            .ok_or_else(|| ApiError::bad_request(BAD_INPUTS, "an input is not a file id"))?;
        match node.file_record_strong(app, &raw).await {
            Some(Some((_, seal))) if !seal.log && seal.named_by(&names) => {}
            Some(_) => return Err(expired(&caller)),
            None => return Err(ApiError::unavailable("the app's leader did not answer")),
        }
    }
    let priced = with_limits(&launch.pipeline, &launch.limits);
    let methods = module_methods(node, &launch.compute_bundle, &launch.modules).await?;
    let cost = cost_cap(node, &priced, &methods, launch.max_cost.as_deref()).await?;
    let retry_of = launch.retry_of.clone();
    // A keyed start that loses a race is answered against the same request.
    let raced = key.is_some().then(|| launch.clone());
    let entry = PipelineStartEntry {
        id: run.clone(),
        pipeline: launch.name,
        version: launch.version,
        hash: launch.hash,
        compute_bundle: launch.compute_bundle,
        modules: launch.modules,
        owner: app.owner.clone(),
        steps: launch.pipeline.steps.keys().cloned().collect(),
        inputs: launch.inputs,
        params: launch.params,
        caller: caller.clone(),
        payer: crate::usage::payer(app),
        fail_fast: launch.pipeline.fail_fast,
        cost,
        retry_of: launch.retry_of,
        limits: launch.limits,
        key: key.clone(),
        retention: Some(Retention::default()),
        secret_params: launch
            .pipeline
            .params
            .iter()
            .filter(|(_, p)| p.secret)
            .map(|(name, _)| name.clone())
            .collect(),
        final_steps: Some(launch.pipeline.final_steps()),
        run_key: launch.prepared.as_ref().map(|_| RunKeyGrant {
            key: SecretKey::new(Vec::new()),
            prepared: true,
            uploader: uploader.clone(),
            inputs: BTreeMap::new(),
        }),
        ts_ms: 0,
    };
    let a = node
        .start_pipeline_run(app, entry, caller.clone(), sys_index)
        .await?;
    match (a.status, a.error.as_str()) {
        (Status::Ok, _) => {
            let answer = PipelineStarted {
                run,
                worst_case: cost.map(|cap| cap.worst_case.to_string()),
                retry_of,
            };
            Ok((StatusCode::OK, Json(json!(answer))))
        }
        (_, Some(TOO_MANY_PIPELINE_RUNS)) => Err(ApiError::new(
            429,
            TOO_MANY_PIPELINE_RUNS,
            "this app has too many pipeline runs going; wait for one to end",
        )),
        (_, Some(NOT_PREPARED)) => Err(not_prepared()),
        (_, Some(INPUT_NOT_HELD)) => Err(expired(&caller)),
        // Another start with this key was applied first: answer its run.
        (_, Some(KEY_TAKEN)) => {
            let (Some(key), Some(launch)) = (key.as_deref(), raced.as_ref()) else {
                return Err(ApiError::conflict(KEY_TAKEN));
            };
            match started_before(node, app, &caller, key, launch).await? {
                Some(answer) => Ok((StatusCode::OK, Json(json!(answer)))),
                None => Err(ApiError::unavailable("retry with the same idempotency key")),
            }
        }
        (status, why) => Err(ApiError::conflict(&format!(
            "the pipeline run was not started ({status:?}: {})",
            why.unwrap_or("no reason")
        ))),
    }
}

fn key_reused() -> ApiError {
    ApiError::new(
        409,
        KEY_REUSED,
        "this idempotency key started a different pipeline run",
    )
}

/// The answer of the run the key (its hash, [`PipelineStartEntry::key`]) started while the app
/// keeps it: its start again when the request matches the run's, a refusal when it does not.
async fn started_before(
    node: &Node,
    app: &AppRecord,
    caller: &Caller,
    key: &str,
    launch: &Launch,
) -> Result<Option<PipelineStarted>, ApiError> {
    let known = node
        .view(&crate::node::ViewRequest {
            app_id: app.app_id.clone(),
            method: PIPELINE_VIEW.to_owned(),
            args: json!({ "key": key, "files": false, "items": false, "secrets": true }),
            caller: caller.clone(),
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?
        .result;
    if known.is_null() {
        return Ok(None);
    }
    let limits: BTreeMap<String, Limits> =
        serde_json::from_value(known["limits"].clone()).unwrap_or_default();
    let max_cost = known["cost"]["maxCost"].as_str();
    let same = known["pipeline"] == launch.name.as_str()
        && known["inputs"] == json!(launch.inputs)
        && known["params"] == json!(launch.params)
        && known["retryOf"].as_str() == launch.retry_of.as_deref()
        && limits == launch.limits
        && max_cost.and_then(|m| m.parse::<u64>().ok())
            == launch.max_cost.as_deref().and_then(|m| m.parse().ok());
    if !same {
        return Err(key_reused());
    }
    Ok(Some(PipelineStarted {
        run: known["id"].as_str().unwrap_or_default().to_owned(),
        worst_case: known["cost"]["worstCase"].as_str().map(str::to_owned),
        retry_of: launch.retry_of.clone(),
    }))
}

/// The pipeline with each step's limits overridden, for pricing what a retry may cost.
fn with_limits(pipeline: &Pipeline, limits: &BTreeMap<String, Limits>) -> Pipeline {
    let mut priced = pipeline.clone();
    for (name, over) in limits {
        if let Some(step) = priced.steps.get_mut(name) {
            step.limits = Some(step.limits.unwrap_or_default().overridden_by(*over));
        }
    }
    priced
}

/// The limits of a retry: only steps of the pipeline, each field above zero and within the
/// method's caps.
fn check_limits(
    pipeline: &Pipeline,
    modules: &Methods,
    limits: &BTreeMap<String, Limits>,
) -> Result<(), ApiError> {
    let bad = |message: String| ApiError::bad_request(BAD_LIMITS, &message);
    for (name, l) in limits {
        let step = pipeline
            .steps
            .get(name)
            .ok_or_else(|| bad(format!("`{name}` is not a step of the pipeline")))?;
        let module = step.module.as_deref().or(pipeline.module.as_deref());
        let cap = modules
            .get(module.unwrap_or(SELF_MODULE))
            .and_then(|methods| methods.get(&step.method))
            .ok_or_else(|| bad(format!("step `{name}` runs a method the component lacks")))?;
        let given = [
            ("fuel", l.fuel.map(u128::from), u128::from(cap.fuel)),
            (
                "memoryMib",
                l.memory_mib.map(u128::from),
                u128::from(cap.memory_mib),
            ),
            (
                "wallSecs",
                l.wall_secs.map(u128::from),
                u128::from(cap.wall_secs),
            ),
        ];
        for (field, value, most) in given {
            match value {
                Some(0) => return Err(bad(format!("`{name}.{field}` must be above zero"))),
                Some(v) if v > most => {
                    return Err(ApiError::bad_request(
                        LIMIT_EXCEEDS_CAP,
                        &format!("`{name}.{field}` is above the method's cap of {most}"),
                    ))
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// What an app's cross-app call asks of a linked pipeline app. An ABI method name holds no
/// dot, so none of these is a method of the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppMethod {
    Start,
    Get,
    Cancel,
}

impl AppMethod {
    pub(crate) fn named(method: &str) -> Option<Self> {
        match method {
            "pipeline.start" => Some(Self::Start),
            "pipeline.get" => Some(Self::Get),
            "pipeline.cancel" => Some(Self::Cancel),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppStart {
    pipeline: String,
    start: StartBody,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppRun {
    run: String,
}

fn app_args<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, ApiError> {
    serde_json::from_value(args).map_err(|e| ApiError::bad_request(BAD_APP_CALL, &e.to_string()))
}

/// The pipeline app `source` may use: linked under one of its references and in its
/// organization, on the cluster's latest system state, whose index is answered with it.
async fn linked_app(
    node: &Node,
    source: &str,
    target: &str,
) -> Result<(AppRecord, Option<u64>), ApiError> {
    let sys_index = node.sys_fresh_index().await.0;
    let app = component_app(node, target).await?;
    let linked = node.sys(|s| {
        let held = s.apps.get(target)?;
        s.apps.get(source).map(|from| {
            from.org == held.org
                && from
                    .links
                    .values()
                    .chain(from.attached.values())
                    .any(|l| l == target)
        })
    });
    if linked != Some(true) {
        return Err(ApiError::forbidden(
            "only an app linked to this pipeline app, in its organization, uses its pipelines",
        ));
    }
    Ok((app, sys_index))
}

/// The run `run` of `app` as its leader shows it now; `null` when it keeps none.
async fn run_view(
    node: &Node,
    app: &AppRecord,
    caller: &Caller,
    run: &str,
    files: bool,
) -> Result<Value, ApiError> {
    let answer = node
        .view(&crate::node::ViewRequest {
            app_id: app.app_id.clone(),
            method: PIPELINE_VIEW.to_owned(),
            args: json!({ "run": run, "files": files }),
            caller: caller.clone(),
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?;
    Ok(answer.result)
}

/// The run `run` of `app` as `caller` sees it: only one `caller` itself started.
async fn own_run(
    node: &Node,
    app: &AppRecord,
    caller: &Caller,
    run: &str,
) -> Result<Value, ApiError> {
    let seen = run_view(node, app, caller, run, true).await?;
    if seen["caller"] != json!(caller) {
        return Err(ApiError::not_found("no such pipeline run"));
    }
    Ok(seen)
}

/// `source`'s start, read or cancel of a run of the pipeline app `target`, as `Caller::App`.
/// `key` is a call's own idempotency key, and none for a view.
pub(crate) async fn for_app(
    node: &Node,
    source: &str,
    target: &str,
    method: AppMethod,
    args: Value,
    key: Option<&str>,
) -> Result<Value, ApiError> {
    if (method == AppMethod::Get) != key.is_none() {
        return Err(ApiError::bad_request(
            BAD_APP_CALL,
            "pipeline.start and pipeline.cancel are calls, and pipeline.get is a view",
        ));
    }
    let (app, sys_index) = linked_app(node, source, target).await?;
    let caller = Caller::App {
        app: source.to_owned(),
    };
    match method {
        AppMethod::Start => {
            let AppStart {
                pipeline,
                start: mut body,
            } = app_args(args)?;
            node.require_features(&[Feature::PipelineAppCaller]).await?;
            node.require_upgraded_nodes().await?;
            let key = body.idempotency_key.take().or(key.map(str::to_owned));
            let launch = launch_of(node, &app, pipeline, body).await?;
            let started =
                start_launch(node, &app, caller, None, sys_index, key.as_deref(), launch).await?;
            Ok(started.1 .0)
        }
        AppMethod::Get => {
            let AppRun { run } = app_args(args)?;
            own_run(node, &app, &caller, &run).await
        }
        AppMethod::Cancel => {
            let AppRun { run } = app_args(args)?;
            let _mine = own_run(node, &app, &caller, &run).await?;
            let a = node
                .cancel_pipeline_run(&app, &run, caller, sys_index)
                .await?;
            if a.status != Status::Ok {
                return Err(ApiError::not_found("no pipeline run is going by that id"));
            }
            Ok(Value::Null)
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RetryBody {
    #[serde(default)]
    limits: BTreeMap<String, Limits>,
    #[serde(default)]
    max_cost: Option<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
}

/// Starts a new run of the same pipeline, release, inputs and params as an ended run, with the
/// given limits raised; the step cache answers what already succeeded.
pub(super) async fn retry(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, run)): Path<(String, String)>,
    Json(body): Json<RetryBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let app_id = node.canonical_app_id(&app_id);
    let (app, p) = runner(&node, &headers, &app_id, "retry").await?;
    node.require_upgraded_nodes().await?;
    let answer = node
        .view(&crate::node::ViewRequest {
            app_id,
            method: PIPELINE_VIEW.to_owned(),
            args: json!({ "run": run, "files": false, "items": false, "secrets": true }),
            caller: p.caller.clone(),
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?;
    let original = answer.result;
    if original.is_null() || !shows(&p, &original) {
        return Err(ApiError::not_found("no such pipeline run"));
    }
    if original["state"] == "running" {
        return Err(ApiError::new(
            409,
            STILL_RUNNING,
            "the pipeline run is still running; cancel it or wait",
        ));
    }
    let field = |name: &str| -> Result<String, ApiError> {
        original[name]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ApiError::internal("the pipeline run's record is not readable"))
    };
    let unreadable = |_| ApiError::internal("the pipeline run's record is not readable");
    let hash = field("hash")?;
    let compute_bundle = field("computeBundle")?;
    let pipeline = node.pipeline_by_hash(&hash).await?;
    let modules: BTreeMap<String, String> = match &original["modules"] {
        Value::Null => BTreeMap::new(),
        v => serde_json::from_value(v.clone()).map_err(unreadable)?,
    };
    let methods = module_methods(&node, &compute_bundle, &modules).await?;
    check_limits(&pipeline, &methods, &body.limits)?;
    let launch = Launch {
        name: field("pipeline")?,
        version: field("version")?,
        hash,
        compute_bundle,
        modules,
        pipeline,
        inputs: serde_json::from_value(original["inputs"].clone()).map_err(unreadable)?,
        params: serde_json::from_value(original["params"].clone()).map_err(unreadable)?,
        limits: body.limits,
        retry_of: Some(run),
        prepared: None,
        max_cost: body.max_cost,
    };
    let key = body.idempotency_key.as_deref();
    start_launch(
        &node,
        &app,
        p.caller.clone(),
        p.uploader(),
        p.sys_index,
        key,
        launch,
    )
    .await
}

/// One pipeline run's record, as the leader holds it.
pub(super) async fn get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, run)): Path<(String, String)>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = component_app(&node, &app_id).await?;
    let p = pipeline_gate(&node, &headers, &app, false).await?;
    let files = node.sys(|s| may_handle_files(s, &app, p.caller.account()));
    let answer = node
        .view(&crate::node::ViewRequest {
            app_id,
            method: PIPELINE_VIEW.to_owned(),
            args: json!({ "run": run, "files": files }),
            caller: p.caller.clone(),
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?;
    match answer.result {
        view if view.is_object() && shows(&p, &view) => Ok(Json(view)),
        _ => Err(ApiError::not_found("no such pipeline run")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListQuery {
    #[serde(default)]
    limit: Option<String>,
}

/// The app's recent pipeline runs, newest first.
pub(super) async fn list(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(q): Query<ListQuery>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let app = component_app(&node, &app_id).await?;
    let p = pipeline_gate(&node, &headers, &app, false).await?;
    let files = node.sys(|s| may_handle_files(s, &app, p.caller.account()));
    let pipelines = p.api_key.as_ref().and_then(|k| k.pipelines.clone());
    let limit = match q.limit {
        None => Value::Null,
        Some(l) => json!(l
            .parse::<u64>()
            .map_err(|_| ApiError::bad_request("BAD_LIMIT", "limit is a whole number"))?),
    };
    let answer = node
        .view(&crate::node::ViewRequest {
            app_id,
            method: PIPELINE_VIEW.to_owned(),
            args: json!({ "limit": limit, "files": files, "pipelines": pipelines }),
            caller: p.caller.clone(),
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?;
    let mut result = answer.result;
    keep_shown(&p, &mut result);
    Ok(Json(result))
}

/// Drops the runs of a list answer that a pipeline key does not reach, whatever the leader sent.
fn keep_shown(p: &Principal, answer: &mut Value) {
    if let Some(runs) = answer["runs"].as_array_mut().filter(|_| p.pipeline_key()) {
        runs.retain(|run| shows(p, run));
    }
}

/// Cancels a pipeline run: its pending steps end cancelled and its running steps' runs stop.
pub(super) async fn cancel(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((app_id, run)): Path<(String, String)>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    let (app, p) = runner(&node, &headers, &app_id, "cancel").await?;
    if p.pipeline_key() {
        let view = run_view(&node, &app, &p.caller, &run, false).await?;
        if !shows(&p, &view) {
            return Err(ApiError::not_found("no such pipeline run"));
        }
    }
    let a = node
        .cancel_pipeline_run(&app, &run, p.caller, p.sys_index)
        .await?;
    if a.status != Status::Ok {
        return Err(ApiError::not_found("no pipeline run is going by that id"));
    }
    Ok(Json(json!(PipelineCancelled { run })))
}

/// What `POST /apps/{app}/pipelines/{name}/estimate` answers: per step its runs and fuel, the
/// whole run's fuel, and its cost and the price table's version when the cluster has one; every
/// figure a decimal string.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunEstimate {
    steps: BTreeMap<String, StepEstimate>,
    fuel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    price_version: Option<u64>,
}

/// One step's estimate: its runs, fuel and (with a price table) cost, as decimal strings.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct StepEstimate {
    runs: String,
    fuel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost: Option<String>,
}

/// What a pipeline run's start (and retry) answers: its id, its worst-case cost under a cap,
/// and the run it retries.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PipelineStarted {
    run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worst_case: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry_of: Option<String>,
}

/// A pipeline run as the app's leader shows it: its stored record (`PipelineRun`), reshaped
/// for the reader (results and file hashes only to those who handle the app's files).
/// The routes answer the leader's JSON as it is; this type is what the document describes
/// and what a test holds the leader's JSON to.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)] // read only as a schema and by tests
pub(crate) struct PipelineRunView {
    id: String,
    pipeline: String,
    version: String,
    hash: String,
    compute_bundle: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    modules: BTreeMap<String, String>,
    owner: String,
    inputs: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    input_files: BTreeMap<String, RunInputRef>,
    params: BTreeMap<String, Value>,
    caller: Caller,
    payer: String,
    start_ts_ms: u64,
    state: PipelineState,
    cancel_requested: bool,
    fail_fast: bool,
    stopping: bool,
    steps: BTreeMap<String, PipelineStepView>,
    end_ts_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost: Option<PipelineCostView>,
    /// A decimal string, only under a cost cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost_so_far: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry_of: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    limits: BTreeMap<String, Limits>,
    /// The params declared `secret`: each shown in `params` as `{ hmacSha256 }`, never its value.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    secret_params: BTreeSet<String>,
}

/// The cost cap of a [`PipelineRunView`], its figures decimal strings.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)] // read only as a schema and by tests
pub(crate) struct PipelineCostView {
    max_cost: String,
    price_version: u64,
    table: PriceTable,
    worst_case: String,
}

/// One step of a [`PipelineRunView`]; `runs`, `outputs`, `result` and `results` only when the
/// answer is for one run, not a list.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(dead_code)] // read only as a schema and by tests
pub(crate) struct PipelineStepView {
    status: StepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runs: Option<Vec<String>>,
    results_too_large: bool,
    reason: Option<String>,
    fan: FanOut,
    finished: u32,
    failed_items: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cached_count: Option<u32>,
    cached_items: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    cached_keys: BTreeMap<String, String>,
    /// A decimal string, under a cost cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cost: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_items: Option<u32>,
    cached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outputs: Option<Vec<PipelineOutputView>>,
    /// Null to those who may not list the app's files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    results: Option<Vec<Value>>,
}

/// A file a step made: its size and hash only to those who may list the app's files.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)] // read only as a schema and by tests
pub(crate) struct PipelineOutputView {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

/// `GET /apps/{app}/pipeline-runs`: the app's recent pipeline runs, newest first.
#[derive(Debug, Serialize, Deserialize)]
#[allow(dead_code)] // read only as a schema and by tests
pub(crate) struct PipelineRunList {
    runs: Vec<PipelineRunView>,
}

/// What `POST /apps/{app}/pipeline-runs/{run}/cancel` answers: the run cancelled.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PipelineCancelled {
    run: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pipeline() -> Pipeline {
        let source = r#"
apiVersion: compute.calimero.network/v1
kind: Pipeline
name: demo
params:
  threshold: { type: number, default: 0.5, min: 0, max: 1 }
  mode: { type: string, enum: [fast, slow], default: fast }
  flag: { type: boolean }
inputs:
  docs: { kind: files, maxItems: 2 }
  model: { kind: artifact, default: m@1 }
steps:
  one: { method: m, inputs: [inputs.docs] }
"#;
        calimero_pipeline::compile(source).unwrap()
    }

    #[test]
    fn a_pipeline_key_is_shown_only_its_pipelines_runs() {
        let key = |pipelines: Option<Vec<String>>| Principal {
            caller: Caller::Public,
            session: None,
            api_key: Some(crate::types::ApiKeyRecord {
                key_id: "k".to_owned(),
                account: "a".to_owned(),
                label: String::new(),
                apps: Some(vec!["app".to_owned()]),
                methods: None,
                pipelines,
                read_only: false,
                allow_confirm: false,
                expires_at: 1,
                upgrades: None,
            }),
            issuer_release: None,
            consent_page: false,
            sys_index: None,
        };
        let answer = || json!({ "runs": [{ "pipeline": "mine" }, { "pipeline": "theirs" }] });
        let mut scoped = answer();
        keep_shown(&key(Some(vec!["mine".to_owned()])), &mut scoped);
        assert_eq!(scoped, json!({ "runs": [{ "pipeline": "mine" }] }));
        let mut unscoped = answer();
        keep_shown(&key(None), &mut unscoped);
        assert_eq!(unscoped, answer(), "an unscoped key is shown them all");
    }

    fn files(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("{i:064x}")).collect()
    }

    #[test]
    fn inputs_must_be_declared_bound_and_within_their_limits() {
        let p = pipeline();
        let given = |docs: usize| BTreeMap::from([("docs".to_owned(), files(docs))]);
        let ok = check_inputs(&p, &given(2)).unwrap();
        assert_eq!(ok["docs"].len(), 2);
        assert_eq!(
            ok["model"].len(),
            0,
            "an input with a default may stay unbound"
        );
        for (name, bad) in [
            ("unbound", BTreeMap::new()),
            ("too many", given(3)),
            ("unknown", BTreeMap::from([("nope".to_owned(), files(1))])),
            (
                "an artifact takes one",
                BTreeMap::from([
                    ("docs".to_owned(), files(1)),
                    ("model".to_owned(), files(2)),
                ]),
            ),
        ] {
            assert_eq!(
                check_inputs(&p, &bad).unwrap_err().code,
                BAD_INPUTS,
                "{name}"
            );
        }
    }

    #[test]
    fn limits_are_for_steps_above_zero_and_within_the_methods_caps() {
        let p = pipeline();
        let methods = Methods::from([(
            SELF_MODULE.to_owned(),
            BTreeMap::from([(
                "m".to_owned(),
                Caps {
                    fuel: 100,
                    memory_mib: 64,
                    wall_secs: 30,
                },
            )]),
        )]);
        let of = |step: &str, l: Limits| BTreeMap::from([(step.to_owned(), l)]);
        let fuel = |n| Limits {
            fuel: Some(n),
            ..Limits::default()
        };
        assert!(
            check_limits(&p, &methods, &of("one", fuel(100))).is_ok(),
            "at the cap"
        );
        assert!(check_limits(&p, &methods, &BTreeMap::new()).is_ok());
        for (name, limits, code) in [
            ("over the cap", of("one", fuel(101)), LIMIT_EXCEEDS_CAP),
            ("zero", of("one", fuel(0)), BAD_LIMITS),
            ("not a step", of("two", fuel(1)), BAD_LIMITS),
            (
                "memory over",
                of(
                    "one",
                    Limits {
                        memory_mib: Some(65),
                        ..Limits::default()
                    },
                ),
                LIMIT_EXCEEDS_CAP,
            ),
            (
                "wall over",
                of(
                    "one",
                    Limits {
                        wall_secs: Some(31),
                        ..Limits::default()
                    },
                ),
                LIMIT_EXCEEDS_CAP,
            ),
        ] {
            let err = check_limits(&p, &methods, &limits).unwrap_err();
            assert_eq!((err.status, err.code.as_str()), (400, code), "{name}");
        }
    }

    #[test]
    fn a_retrys_worst_case_is_priced_with_its_raised_limits() {
        let mut p = pipeline();
        let step = p.steps.get_mut("one").unwrap();
        step.limits = Some(Limits {
            fuel: Some(10),
            wall_secs: Some(5),
            ..Limits::default()
        });
        let raised = BTreeMap::from([(
            "one".to_owned(),
            Limits {
                fuel: Some(50),
                ..Limits::default()
            },
        )]);
        let priced = with_limits(&p, &raised);
        let l = priced.steps["one"].limits.unwrap();
        assert_eq!(
            (l.fuel, l.wall_secs),
            (Some(50), Some(5)),
            "only the named field moves"
        );
    }

    #[test]
    fn params_are_typed_bounded_and_defaulted() {
        let p = pipeline();
        let run = |given: &[(&str, Value)]| {
            let mut map: BTreeMap<String, Value> = given
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect();
            let _ = map.entry("flag".to_owned()).or_insert(json!(true));
            check_params(&p, &map)
        };
        let ok = run(&[]).unwrap();
        assert_eq!(ok["threshold"], json!(0.5));
        assert_eq!(ok["mode"], json!("fast"));
        assert_eq!(
            run(&[("threshold", json!(1))]).unwrap()["threshold"],
            json!(1)
        );
        for (name, bad) in [
            ("above max", run(&[("threshold", json!(1.5))])),
            ("below min", run(&[("threshold", json!(-1))])),
            ("wrong type", run(&[("threshold", json!("high"))])),
            ("not in enum", run(&[("mode", json!("medium"))])),
            ("unknown", run(&[("zzz", json!(1))])),
            (
                "no value and no default",
                check_params(&p, &BTreeMap::new()),
            ),
        ] {
            assert_eq!(bad.unwrap_err().code, BAD_PARAMS, "{name}");
        }
    }
}
